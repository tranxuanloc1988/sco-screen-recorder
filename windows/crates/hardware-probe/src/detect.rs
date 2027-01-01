// Static capability detection — safe for the quick probe at app startup.

use std::time::Instant;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::SystemInformation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct GpuInfo {
    pub name: String,
    pub vram_mb: u64,
    pub vendor_id: u32,
    pub software: bool,
}

/// (brand, physical cores, logical cores).
pub fn cpu() -> (String, usize, usize) {
    (cpu_brand(), physical_cores(), logical_cores())
}

fn cpu_brand() -> String {
    #[cfg(target_arch = "x86_64")]
    {
        use core::arch::x86_64::__cpuid;
        let mut bytes = Vec::with_capacity(48);
        for leaf in 0x8000_0002u32..=0x8000_0004 {
            let r = __cpuid(leaf);
            for v in [r.eax, r.ebx, r.ecx, r.edx] {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        String::from_utf8_lossy(&bytes)
            .trim_end_matches('\0')
            .trim()
            .to_string()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        "unknown".to_string()
    }
}

/// Count RelationProcessorCore groups — distinct physical cores.
fn physical_cores() -> usize {
    unsafe {
        let mut len = 0u32;
        let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len);
        if len == 0 {
            return 0;
        }
        let mut buf = vec![0u8; len as usize];
        if GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            Some(buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX),
            &mut len,
        )
        .is_err()
        {
            return 0;
        }
        let mut count = 0usize;
        let mut off = 0usize;
        while off < len as usize {
            let info = &*(buf.as_ptr().add(off) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX);
            count += 1;
            let size = info.Size as usize;
            if size == 0 {
                break;
            }
            off += size;
        }
        count
    }
}

fn logical_cores() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(0)
}

pub fn simd_caps() -> Vec<String> {
    let mut v = Vec::new();
    for (name, ok) in [
        ("SSE2", is_x86_feature_detected!("sse2")),
        ("SSSE3", is_x86_feature_detected!("ssse3")),
        ("SSE4.1", is_x86_feature_detected!("sse4.1")),
        ("SSE4.2", is_x86_feature_detected!("sse4.2")),
        ("AVX", is_x86_feature_detected!("avx")),
        ("AVX2", is_x86_feature_detected!("avx2")),
    ] {
        if ok {
            v.push(name.to_string());
        }
    }
    v
}

/// (total MB, available MB).
pub fn ram() -> (u64, u64) {
    unsafe {
        let mut ms = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if GlobalMemoryStatusEx(&mut ms).is_ok() {
            (ms.ullTotalPhys / 1_048_576, ms.ullAvailPhys / 1_048_576)
        } else {
            (0, 0)
        }
    }
}

pub fn gpus() -> Vec<GpuInfo> {
    let mut out = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return out;
        };
        for i in 0..16u32 {
            let Ok(adapter) = factory.EnumAdapters1(i) else {
                break;
            };
            let Ok(d) = adapter.GetDesc1() else { continue };
            let end = d.Description.iter().position(|&c| c == 0).unwrap_or(128);
            out.push(GpuInfo {
                name: String::from_utf16_lossy(&d.Description[..end]),
                vram_mb: (d.DedicatedVideoMemory / 1_048_576) as u64,
                vendor_id: d.VendorId,
                software: d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
            });
        }
    }
    out
}

pub fn d3d11_level() -> String {
    unsafe {
        let mut level = D3D_FEATURE_LEVEL(0);
        let mut dev: Option<ID3D11Device> = None;
        match D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            Some(&mut level),
            None,
        ) {
            Ok(()) => format!("{:#06x}", level.0),
            Err(e) => format!("unavailable ({e})"),
        }
    }
}

pub fn wgc_supported() -> Result<bool, String> {
    windows::Graphics::Capture::GraphicsCaptureSession::IsSupported().map_err(|e| e.to_string())
}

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

/// Avg ms/frame for `iters` GDI BitBlt grabs of the primary screen.
pub fn gdi_capture_bench(iters: u32) -> Result<f64, String> {
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN);
        let h = GetSystemMetrics(SM_CYSCREEN);
        let src = GetDC(None);
        if src.0.is_null() {
            return Err("GetDC failed".into());
        }
        let dc = CreateCompatibleDC(Some(src));
        let bmp = CreateCompatibleBitmap(src, w, h);
        SelectObject(dc, bmp.into());
        let t0 = Instant::now();
        for _ in 0..iters {
            let _ = BitBlt(dc, 0, 0, w, h, Some(src), 0, 0, SRCCOPY);
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, src);
        Ok(ms)
    }
}
