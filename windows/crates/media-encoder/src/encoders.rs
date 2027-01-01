//! H.264 encoder inventory — single source of truth for CLSID→name/hw
//! mapping. Consumed by media-encoder (identity verify), hardware-probe
//! (benchmark labeling) and diagnostics.

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

pub struct EncEntry {
    pub name: String,
    pub clsid: Option<windows::core::GUID>,
    pub hw: bool,
}

/// Enumerate registered H264 video encoders with CLSID + HW flag.
/// HW classification reads MF_TRANSFORM_FLAGS_Attribute on each activate —
/// MFT_ENUM_FLAG_HARDWARE only *includes* HW MFTs, it doesn't filter.
pub fn encoder_table() -> Vec<EncEntry> {
    (|| -> Result<Vec<EncEntry>, String> {
        unsafe {
            let out_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_H264,
            };
            let mut acts: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut n = 0u32;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_ALL,
                None,
                Some(&out_info),
                &mut acts,
                &mut n,
            )
            .map_err(|e| format!("MFTEnumEx: {e}"))?;
            let mut v = Vec::new();
            for i in 0..n {
                let Some(act) = &*acts.add(i as usize) else {
                    continue;
                };
                if let Some(name) = friendly_name(act) {
                    v.push(EncEntry {
                        name,
                        clsid: act.GetGUID(&MFT_TRANSFORM_CLSID_Attribute).ok(),
                        hw: act.GetUINT32(&MF_TRANSFORM_FLAGS_Attribute).unwrap_or(0)
                            & MFT_ENUM_FLAG_HARDWARE.0 as u32
                            != 0,
                    });
                }
            }
            CoTaskMemFree(Some(acts as *const core::ffi::c_void));
            Ok(v)
        }
    })()
    .unwrap_or_else(|e| {
        vec![EncEntry {
            name: format!("ERR {e}"),
            clsid: None,
            hw: false,
        }]
    })
}

/// MFT_FRIENDLY_NAME_Attribute via IMFAttributes::GetAllocatedString.
pub fn friendly_name(attrs: &IMFAttributes) -> Option<String> {
    unsafe {
        let mut pwstr = windows::core::PWSTR::null();
        let mut len = 0u32;
        attrs
            .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut pwstr, &mut len)
            .ok()?;
        if len == 0 || pwstr.0.is_null() {
            return None;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(pwstr.0, (len - 1) as usize));
        CoTaskMemFree(Some(pwstr.0 as *const core::ffi::c_void));
        Some(s)
    }
}
