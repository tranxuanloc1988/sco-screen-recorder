//! Shared D3D11 device + DXGI plumbing for the unified engine's GPU
//! backends (capture-wgc, compositor-d3d11, hw-MFT input).
//!
//! One `Device` per recording session; it owns the immediate context,
//! an optional MF DXGI device manager (needed so a hardware MFT can
//! accept D3D11 surfaces) and a cached WinRT `IDirect3DDevice` for the
//! WGC frame pool. Every API consumer checks `removed_reason()` after
//! failures so GPU device-lost maps to a deterministic ERROR, never a
//! silent fallback.
//!
//! Bounded GPU texture pool: textures are preallocated BGRA render
//! targets; `acquire` fails when the pool is empty (counted by the
//! caller as a pool-exhaustion drop — same policy as frame-pool).

use std::sync::{Arc, Mutex};

use windows::core::{IInspectable, Interface};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;

pub type HRes<T> = Result<T, String>;

fn he(ctx: &str, e: windows::core::Error) -> String {
    format!("{ctx}: {e}")
}

/// One D3D11 device + immediate context for the whole session.
/// Sharing one device between capture, compositor and encoder is what
/// makes the P5 zero-copy path possible.
pub struct Device {
    pub device: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    /// MF DXGI device manager bound to `device` (for HW-MFT input).
    pub dxgi_manager: Option<IMFDXGIDeviceManager>,
    dxgi_handle: Option<windows::Win32::Foundation::HANDLE>,
    winrt: Mutex<Option<IInspectable>>,
}

impl Device {
    /// Create a hardware D3D11 device (BGRA required for capture +
    /// encoder input). `with_manager` also creates the MF DXGI device
    /// manager — needed before a hardware MFT accepts our surfaces.
    pub fn new(with_manager: bool) -> HRes<Arc<Self>> {
        unsafe {
            let mut dev: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )
            .map_err(|e| he("D3D11CreateDevice", e))?;
            let device = dev.ok_or("D3D11CreateDevice returned no device")?;
            let ctx = ctx.ok_or("D3D11CreateDevice returned no context")?;

            let (dxgi_manager, dxgi_handle) = if with_manager {
                let mut token = 0u32;
                let mut mgr: Option<IMFDXGIDeviceManager> = None;
                MFCreateDXGIDeviceManager(&mut token, &mut mgr)
                    .map_err(|e| he("MFCreateDXGIDeviceManager", e))?;
                let mgr = mgr.ok_or("no IMFDXGIDeviceManager")?;
                // ResetDevice must come first — OpenDeviceHandle on an
                // uninitialized manager fails MF_E_DXGI_DEVICE_NOT_INITIALIZED.
                mgr.ResetDevice(&device, token)
                    .map_err(|e| he("ResetDevice", e))?;
                let handle = mgr
                    .OpenDeviceHandle()
                    .map_err(|e| he("OpenDeviceHandle", e))?;
                (Some(mgr), Some(handle))
            } else {
                (None, None)
            };

            Ok(Arc::new(Self {
                device,
                ctx,
                dxgi_manager,
                dxgi_handle,
                winrt: Mutex::new(None),
            }))
        }
    }

    /// Cached WinRT device for the WGC frame pool (one per session).
    pub fn winrt_device(self: &Arc<Self>) -> HRes<IInspectable> {
        if let Some(d) = self.winrt.lock().unwrap().as_ref() {
            return Ok(d.clone());
        }
        unsafe {
            let dxgi: IDXGIDevice = self.device.cast().map_err(|e| he("cast IDXGIDevice", e))?;
            let winrt = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)
                .map_err(|e| he("CreateDirect3D11DeviceFromDXGIDevice", e))?;
            *self.winrt.lock().unwrap() = Some(winrt.clone());
            Ok(winrt)
        }
    }

    /// 0 when healthy; otherwise the device-lost/removed reason.
    pub fn removed_reason(&self) -> Option<windows::core::Error> {
        unsafe { self.device.GetDeviceRemovedReason().err() }
    }

    /// Describe the GPU (for diagnostics).
    pub fn adapter_name(&self) -> String {
        unsafe {
            let dxgi: Result<IDXGIDevice, _> = self.device.cast();
            let Ok(dxgi) = dxgi else { return "?".into() };
            let Ok(adapter) = dxgi.GetAdapter() else {
                return "?".into();
            };
            let Ok(desc) = adapter.GetDesc() else {
                return "?".into();
            };
            String::from_utf16_lossy(&desc.Description)
                .trim_end_matches('\0')
                .to_string()
        }
    }

    /// Dedicated GPU video memory reported by the adapter (bytes).
    pub fn dedicated_video_mem(&self) -> u64 {
        unsafe {
            let dxgi: Result<IDXGIDevice, _> = self.device.cast();
            let Ok(dxgi) = dxgi else { return 0 };
            let Ok(adapter) = dxgi.GetAdapter() else {
                return 0;
            };
            let Ok(desc) = adapter.GetDesc() else {
                return 0;
            };
            desc.DedicatedVideoMemory as u64
        }
    }

    /// Live adapter memory counters — the real "GPU memory usage"
    /// metric (driver-side allocations visible via DXGI, per process +
    /// system). None if the adapter predates IDXGIAdapter3.
    pub fn video_mem_info(&self) -> Option<(u64, u64, u64, u64)> {
        unsafe {
            let dxgi: IDXGIDevice = self.device.cast().ok()?;
            let adapter = dxgi.GetAdapter().ok()?;
            let a3: IDXGIAdapter3 = adapter.cast().ok()?;
            let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            a3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local)
                .ok()?;
            let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            a3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared)
                .ok()?;
            Some((
                local.CurrentUsage,
                local.Budget,
                shared.CurrentUsage,
                shared.Budget,
            ))
        }
    }

    /// Create a texture. `usage`: Default for GPU-resident work,
    /// Staging for readback, Dynamic for CPU upload.
    pub fn create_texture(
        &self,
        w: u32,
        h: u32,
        format: DXGI_FORMAT,
        bind: D3D11_BIND_FLAG,
        usage: D3D11_USAGE,
        cpu_access: D3D11_CPU_ACCESS_FLAG,
    ) -> HRes<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: usage,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: cpu_access.0 as u32,
            MiscFlags: 0,
        };
        unsafe {
            let mut tex: Option<ID3D11Texture2D> = None;
            self.device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .map_err(|e| he("CreateTexture2D", e))?;
            tex.ok_or_else(|| "CreateTexture2D null".into())
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        if let (Some(m), Some(h)) = (&self.dxgi_manager, self.dxgi_handle) {
            let _ = unsafe { m.CloseDeviceHandle(h) };
        }
    }
}

// COM objects are only touched on the threads that own them; the
// session pipeline keeps capture→compositor→encoder ordering.
unsafe impl Send for Device {}
unsafe impl Sync for Device {}

/// A texture checked out of `GpuTexturePool`; returns on Drop.
pub struct GpuTexture {
    pub tex: ID3D11Texture2D,
    pool: Arc<Mutex<Vec<ID3D11Texture2D>>>,
}

impl std::ops::Deref for GpuTexture {
    type Target = ID3D11Texture2D;
    fn deref(&self) -> &Self::Target {
        &self.tex
    }
}

impl Drop for GpuTexture {
    fn drop(&mut self) {
        self.pool.lock().unwrap().push(self.tex.clone());
    }
}

/// Bounded pool of preallocated output textures (compositor target,
/// encoder input). Never grows — `acquire` returns None when empty.
pub struct GpuTexturePool {
    avail: Arc<Mutex<Vec<ID3D11Texture2D>>>,
    pub capacity: usize,
    /// Bytes per texture (w*h*bpp estimate) — for memory accounting.
    tex_bytes: u64,
}

impl GpuTexturePool {
    pub fn new(
        dev: &Device,
        w: u32,
        h: u32,
        format: DXGI_FORMAT,
        bind: D3D11_BIND_FLAG,
        capacity: usize,
    ) -> HRes<Self> {
        let mut v = Vec::with_capacity(capacity);
        for _ in 0..capacity {
            v.push(dev.create_texture(
                w,
                h,
                format,
                bind,
                D3D11_USAGE_DEFAULT,
                D3D11_CPU_ACCESS_FLAG(0),
            )?);
        }
        // Conservative byte estimate: BGRA4 / NV12 1.5 / R8 1 / R8G8 2.
        let bpp = match format {
            DXGI_FORMAT_NV12 => 3,
            DXGI_FORMAT_R8_UNORM => 2,
            DXGI_FORMAT_R8G8_UNORM => 4,
            _ => 8,
        } / 2;
        Ok(Self {
            avail: Arc::new(Mutex::new(v)),
            capacity,
            tex_bytes: w as u64 * h as u64 * bpp,
        })
    }

    /// Total bytes allocated by this pool (driver-side estimate).
    pub fn bytes(&self) -> u64 {
        self.tex_bytes * self.capacity as u64
    }

    pub fn acquire(&self) -> Option<GpuTexture> {
        let tex = self.avail.lock().unwrap().pop()?;
        Some(GpuTexture {
            tex,
            pool: Arc::clone(&self.avail),
        })
    }

    pub fn occupancy(&self) -> (usize, usize) {
        let n = self.avail.lock().unwrap().len();
        (self.capacity - n, self.capacity)
    }
}

/// CPU→GPU upload into a shader-resource texture.
pub fn upload_frame(dev: &Device, bgra: &[u8], w: u32, h: u32) -> HRes<ID3D11Texture2D> {
    let tex = dev.create_texture(
        w,
        h,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        D3D11_BIND_SHADER_RESOURCE,
        D3D11_USAGE_DEFAULT,
        D3D11_CPU_ACCESS_FLAG(0),
    )?;
    unsafe {
        dev.ctx
            .UpdateSubresource(&tex, 0, None, bgra.as_ptr() as _, w * 4, w * 4 * h);
    }
    Ok(tex)
}

/// GPU→CPU readback into `dst` (must be w*h*4 bytes). Staging texture
/// is reused via `staging` slot — pass a persistent Option to avoid
/// per-frame allocation.
pub fn readback_frame(
    dev: &Device,
    src: &ID3D11Texture2D,
    dst: &mut [u8],
    staging: &mut Option<ID3D11Texture2D>,
) -> HRes<u64> {
    let t = std::time::Instant::now();
    unsafe {
        let mut d = D3D11_TEXTURE2D_DESC::default();
        src.GetDesc(&mut d);
        if staging.is_none() {
            *staging = Some(dev.create_texture(
                d.Width,
                d.Height,
                d.Format,
                D3D11_BIND_FLAG(0),
                D3D11_USAGE_STAGING,
                D3D11_CPU_ACCESS_READ,
            )?);
        }
        let stg = staging.as_ref().unwrap();
        dev.ctx.CopyResource(stg, src);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        dev.ctx
            .Map(stg, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|e| he("Map staging", e))?;
        let row_bytes = (d.Width * 4) as usize;
        let src_pitch = mapped.RowPitch as usize;
        for y in 0..d.Height as usize {
            let s = mapped.pData as *const u8;
            std::ptr::copy_nonoverlapping(
                s.add(y * src_pitch),
                dst[y * row_bytes..].as_mut_ptr(),
                row_bytes,
            );
        }
        dev.ctx.Unmap(stg, 0);
    }
    Ok(t.elapsed().as_micros() as u64)
}
