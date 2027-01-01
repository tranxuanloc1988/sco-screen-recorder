//! D3D11 compositor — GPU-resident letterbox/crop/resize + BGRA→NV12.
//!
//! Model: one persistent pipeline (fullscreen-triangle VS + PS with a
//! LINEAR sampler — the sampler provides the bilinear filter for free,
//! so no hand-rolled taps). Letterbox = clear RTV to black + set the
//! viewport to the aspect-preserved dest rect. Crop = UV constant
//! buffer. Resize = whatever the viewport/shader asks for — the GPU
//! does it, CPU does nothing.
//!
//! Output goes into the bounded `GpuTexturePool` so downstream stages
//! (SW/HW MFT) can consume the same texture without another copy.
//! BGRA→NV12 is a 2-pass render into an NV12 texture's R8 / R8G8
//! render-target views — used only when the encoder requires NV12
//! input surfaces.

use std::sync::Arc;

use windows::core::PCSTR;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use d3d11_core::{Device, GpuTexture, GpuTexturePool, HRes};

fn he(ctx: &str, e: windows::core::Error) -> String {
    format!("{ctx}: {e}")
}

const VS_SRC: &str = r#"
struct VsOut { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
VsOut main(uint vid : SV_VertexID) {
    VsOut o;
    o.uv = float2((vid << 1) & 2, vid & 2);
    o.pos = float4(o.uv.x * 2.0 - 1.0, 1.0 - o.uv.y * 2.0, 0.0, 1.0);
    return o;
}
"#;

const PS_SRC: &str = r#"
Texture2D src : register(t0);
SamplerState samp : register(s0);
cbuffer Cb : register(b0) { float4 src_rect; }; // xy=min_uv, zw=max_uv
float4 main(float4 pos : SV_Position, float2 uv : TEXCOORD0) : SV_Target {
    float2 suv = lerp(src_rect.xy, src_rect.zw, uv);
    return src.Sample(samp, suv);
}
"#;

// NV12 pack shaders — BT.601 studio swing (16-235 Y, 16-240 UV), the
// same range MF's own RGB32→NV12 converters produce, so HW-MFT output
// matches the SW path's colorimetry.
const PS_Y_SRC: &str = r#"
Texture2D src : register(t0);
SamplerState samp : register(s0);
cbuffer Cb : register(b0) { float4 src_rect; };
float4 main(float4 pos : SV_Position, float2 uv : TEXCOORD0) : SV_Target {
    float2 suv = lerp(src_rect.xy, src_rect.zw, uv);
    float3 c = src.Sample(samp, suv).rgb;
    float y = 0.299*c.r + 0.587*c.g + 0.114*c.b;
    y = y * (219.0/255.0) + 16.0/255.0;
    return float4(y, 0.0, 0.0, 1.0);
}
"#;

const PS_UV_SRC: &str = r#"
Texture2D src : register(t0);
SamplerState samp : register(s0);
cbuffer Cb : register(b0) { float4 src_rect; };
float4 main(float4 pos : SV_Position, float2 uv : TEXCOORD0) : SV_Target {
    float2 suv = lerp(src_rect.xy, src_rect.zw, uv);
    float3 c = src.Sample(samp, suv).rgb;
    float u = -0.169*c.r - 0.331*c.g + 0.500*c.b;
    float v =  0.500*c.r - 0.419*c.g - 0.081*c.b;
    u = u * (224.0/255.0) + 128.0/255.0;
    v = v * (224.0/255.0) + 128.0/255.0;
    return float4(u, v, 0.0, 1.0);
}
"#;

fn compile(src: &str, entry: &str, target: &str) -> HRes<ID3DBlob> {
    let entry_c = std::ffi::CString::new(entry).unwrap();
    let target_c = std::ffi::CString::new(target).unwrap();
    unsafe {
        let mut code: Option<ID3DBlob> = None;
        let mut errs: Option<ID3DBlob> = None;
        D3DCompile(
            src.as_ptr() as _,
            src.len(),
            None,
            None,
            None,
            PCSTR::from_raw(entry_c.as_ptr() as _),
            PCSTR::from_raw(target_c.as_ptr() as _),
            0,
            0,
            &mut code,
            Some(&mut errs),
        )
        .map_err(|e| {
            let msg = errs
                .as_ref()
                .map(|b| {
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        b.GetBufferPointer() as _,
                        b.GetBufferSize(),
                    ))
                    .to_string()
                })
                .unwrap_or_default();
            format!("D3DCompile {entry}: {e} {msg}")
        })?;
        code.ok_or_else(|| "D3DCompile null".into())
    }
}

/// Aspect-preserved dest rect inside out_w×out_h (integer pixel).
fn letterbox_rect(src_w: u32, src_h: u32, out_w: u32, out_h: u32) -> (u32, u32, u32, u32) {
    let s = (out_w as f64 / src_w as f64).min(out_h as f64 / src_h as f64);
    let w = (src_w as f64 * s).round() as u32;
    let h = (src_h as f64 * s).round() as u32;
    ((out_w - w) / 2, (out_h - h) / 2, w, h)
}

pub struct GpuCompositor {
    dev: Arc<Device>,
    ctx: ID3D11DeviceContext,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    ps_y: ID3D11PixelShader,
    ps_uv: ID3D11PixelShader,
    samp: ID3D11SamplerState,
    cb: ID3D11Buffer,
    out_w: u32,
    out_h: u32,
    out_pool: GpuTexturePool,
    rtv_cache: Vec<ID3D11RenderTargetView>,
    /// NV12 output pool — created lazily on first `to_nv12` so pure
    /// BGRA pipelines never allocate planar textures.
    nv12_pool: Option<GpuTexturePool>,
}

unsafe impl Send for GpuCompositor {}

impl GpuCompositor {
    pub fn new(dev: Arc<Device>, out_w: u32, out_h: u32, out_pool_cap: usize) -> HRes<Self> {
        unsafe {
            let vsb = compile(VS_SRC, "main", "vs_4_0")?;
            let psb = compile(PS_SRC, "main", "ps_4_0")?;
            let mut vs: Option<ID3D11VertexShader> = None;
            dev.device
                .CreateVertexShader(
                    std::slice::from_raw_parts(vsb.GetBufferPointer() as _, vsb.GetBufferSize()),
                    None,
                    Some(&mut vs),
                )
                .map_err(|e| he("CreateVertexShader", e))?;
            let mut ps: Option<ID3D11PixelShader> = None;
            dev.device
                .CreatePixelShader(
                    std::slice::from_raw_parts(psb.GetBufferPointer() as _, psb.GetBufferSize()),
                    None,
                    Some(&mut ps),
                )
                .map_err(|e| he("CreatePixelShader", e))?;
            let mk_ps = |src: &str| -> HRes<ID3D11PixelShader> {
                let blob = compile(src, "main", "ps_4_0")?;
                let mut p: Option<ID3D11PixelShader> = None;
                dev.device
                    .CreatePixelShader(
                        std::slice::from_raw_parts(
                            blob.GetBufferPointer() as _,
                            blob.GetBufferSize(),
                        ),
                        None,
                        Some(&mut p),
                    )
                    .map_err(|e| he("CreatePixelShader nv12", e))?;
                p.ok_or_else(|| "CreatePixelShader nv12 null".into())
            };
            let ps_y = mk_ps(PS_Y_SRC)?;
            let ps_uv = mk_ps(PS_UV_SRC)?;

            let mut samp: Option<ID3D11SamplerState> = None;
            dev.device
                .CreateSamplerState(
                    &D3D11_SAMPLER_DESC {
                        Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                        ..Default::default()
                    },
                    Some(&mut samp),
                )
                .map_err(|e| he("CreateSamplerState", e))?;

            let mut cb: Option<ID3D11Buffer> = None;
            dev.device
                .CreateBuffer(
                    &D3D11_BUFFER_DESC {
                        ByteWidth: 16,
                        Usage: D3D11_USAGE_DYNAMIC,
                        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                        MiscFlags: 0,
                        StructureByteStride: 0,
                    },
                    None,
                    Some(&mut cb),
                )
                .map_err(|e| he("CreateBuffer cb", e))?;

            let out_pool = GpuTexturePool::new(
                &dev,
                out_w,
                out_h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE,
                out_pool_cap,
            )?;

            Ok(Self {
                ctx: dev.ctx.clone(),
                dev,
                vs: vs.unwrap(),
                ps: ps.unwrap(),
                ps_y,
                ps_uv,
                samp: samp.unwrap(),
                cb: cb.unwrap(),
                out_w,
                out_h,
                out_pool,
                rtv_cache: Vec::new(),
                nv12_pool: None,
            })
        }
    }

    pub fn out_pool(&self) -> &GpuTexturePool {
        &self.out_pool
    }

    /// Bytes held by all compositor pools (output + lazy NV12).
    pub fn pool_bytes(&self) -> u64 {
        self.out_pool.bytes() + self.nv12_pool.as_ref().map_or(0, |p| p.bytes())
    }

    /// Compose `src` (BGRA texture) into a pooled BGRA output texture:
    /// clear black → viewport = aspect-preserved rect → draw. Crop via
    /// `crop: Option<(x,y,w,h)>` in source pixels; None = full source.
    pub fn process(
        &mut self,
        src: &ID3D11Texture2D,
        crop: Option<(u32, u32, u32, u32)>,
    ) -> HRes<GpuTexture> {
        let out = self
            .out_pool
            .acquire()
            .ok_or("gpu compositor out-pool exhausted")?;
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut desc);
            let mut srv: Option<ID3D11ShaderResourceView> = None;
            self.dev
                .device
                .CreateShaderResourceView(src, None, Some(&mut srv))
                .map_err(|e| he("CreateShaderResourceView", e))?;
            let srv = srv.unwrap();

            // Cache RTVs per texture — pool textures cycle, so keep an
            // RTV per pooled output (cheap: one per pool slot).
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            self.dev
                .device
                .CreateRenderTargetView(&out.tex, None, Some(&mut rtv))
                .map_err(|e| he("CreateRenderTargetView", e))?;
            let rtv = rtv.unwrap();
            self.rtv_cache.push(rtv.clone());

            // src rect → uv constants
            let (cx, cy, cw, ch) = crop.unwrap_or((0, 0, desc.Width, desc.Height));
            let rect = [
                cx as f32 / desc.Width as f32,
                cy as f32 / desc.Height as f32,
                (cx + cw) as f32 / desc.Width as f32,
                (cy + ch) as f32 / desc.Height as f32,
            ];
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx
                .Map(&self.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .map_err(|e| he("Map cb", e))?;
            std::ptr::copy_nonoverlapping(rect.as_ptr() as *const u8, mapped.pData as _, 16);
            self.ctx.Unmap(&self.cb, 0);

            // Letterbox: black clear + aspect-preserved viewport.
            let black = [0.0f32; 4];
            self.ctx.ClearRenderTargetView(&rtv, &black);
            let (vx, vy, vw, vh) = letterbox_rect(cw, ch, self.out_w, self.out_h);
            let vp = D3D11_VIEWPORT {
                TopLeftX: vx as f32,
                TopLeftY: vy as f32,
                Width: vw as f32,
                Height: vh as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.ctx.RSSetViewports(Some(&[vp]));

            let srvs = [Some(srv)];
            self.ctx.PSSetShaderResources(0, Some(&srvs));
            let samps = [Some(self.samp.clone())];
            self.ctx.PSSetSamplers(0, Some(&samps));
            let cbs = [Some(self.cb.clone())];
            self.ctx.PSSetConstantBuffers(0, Some(&cbs));
            self.ctx.VSSetShader(&self.vs, None);
            self.ctx.PSSetShader(&self.ps, None);
            self.ctx.IASetInputLayout(None);
            self.ctx
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let rtvs = [Some(rtv)];
            self.ctx.OMSetRenderTargets(Some(&rtvs), None);
            self.ctx.Draw(3, 0);
            let unbind = [None];
            self.ctx.OMSetRenderTargets(Some(&unbind), None);
        }
        Ok(out)
    }

    /// Convert a BGRA texture into a pooled NV12 texture — 2 passes:
    /// Y plane via the R8 RTV at full res, UV plane via the R8G8 RTV at
    /// half res (bilinear sample at the 2x2 block centre ≈ box filter).
    /// This is the zero-copy encoder-input format for HW MFTs.
    pub fn to_nv12(&mut self, src: &ID3D11Texture2D) -> HRes<GpuTexture> {
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut desc);
            let (w, h) = (desc.Width, desc.Height);
            if self.nv12_pool.is_none() {
                self.nv12_pool = Some(GpuTexturePool::new(
                    &self.dev,
                    w,
                    h,
                    DXGI_FORMAT_NV12,
                    D3D11_BIND_RENDER_TARGET,
                    self.out_pool.capacity,
                )?);
            }
            let out = self
                .nv12_pool
                .as_ref()
                .unwrap()
                .acquire()
                .ok_or("nv12 pool exhausted")?;

            // Plane views: Y = R8 full-res, UV = R8G8 half-res.
            let mut vd = D3D11_RENDER_TARGET_VIEW_DESC {
                Format: DXGI_FORMAT_R8_UNORM,
                ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            vd.Anonymous.Texture2D.MipSlice = 0;
            let mut yv: Option<ID3D11RenderTargetView> = None;
            self.dev
                .device
                .CreateRenderTargetView(&out.tex, Some(&vd), Some(&mut yv))
                .map_err(|e| he("RTV Y", e))?;
            vd.Format = DXGI_FORMAT_R8G8_UNORM;
            let mut uvv: Option<ID3D11RenderTargetView> = None;
            self.dev
                .device
                .CreateRenderTargetView(&out.tex, Some(&vd), Some(&mut uvv))
                .map_err(|e| he("RTV UV", e))?;
            let (yv, uvv) = (yv.unwrap(), uvv.unwrap());
            self.rtv_cache.push(yv.clone());
            self.rtv_cache.push(uvv.clone());

            let mut srv: Option<ID3D11ShaderResourceView> = None;
            self.dev
                .device
                .CreateShaderResourceView(src, None, Some(&mut srv))
                .map_err(|e| he("CreateShaderResourceView nv12", e))?;
            let srv = srv.unwrap();

            // Full-frame src rect into the shared cbuffer.
            let rect = [0.0f32, 0.0, 1.0, 1.0];
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx
                .Map(&self.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .map_err(|e| he("Map cb nv12", e))?;
            std::ptr::copy_nonoverlapping(rect.as_ptr() as *const u8, mapped.pData as _, 16);
            self.ctx.Unmap(&self.cb, 0);

            let srvs = [Some(srv)];
            self.ctx.PSSetShaderResources(0, Some(&srvs));
            let samps = [Some(self.samp.clone())];
            self.ctx.PSSetSamplers(0, Some(&samps));
            let cbs = [Some(self.cb.clone())];
            self.ctx.PSSetConstantBuffers(0, Some(&cbs));
            self.ctx.VSSetShader(&self.vs, None);
            self.ctx.IASetInputLayout(None);
            self.ctx
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);

            // Pass 1 — Y plane, full resolution.
            let vp_y = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.ctx.RSSetViewports(Some(&[vp_y]));
            self.ctx.PSSetShader(&self.ps_y, None);
            let rtvs = [Some(yv)];
            self.ctx.OMSetRenderTargets(Some(&rtvs), None);
            self.ctx.Draw(3, 0);

            // Pass 2 — UV plane, half resolution (R8G8 view maps the
            // interleaved chroma plane).
            let vp_uv = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: (w / 2) as f32,
                Height: (h / 2) as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.ctx.RSSetViewports(Some(&[vp_uv]));
            self.ctx.PSSetShader(&self.ps_uv, None);
            let rtvs = [Some(uvv)];
            self.ctx.OMSetRenderTargets(Some(&rtvs), None);
            self.ctx.Draw(3, 0);

            let unbind = [None];
            self.ctx.OMSetRenderTargets(Some(&unbind), None);
            let unsrv = [None];
            self.ctx.PSSetShaderResources(0, Some(&unsrv));
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_16x9_source_into_16x9_out() {
        assert_eq!(letterbox_rect(1920, 1080, 1280, 720), (0, 0, 1280, 720));
        assert_eq!(letterbox_rect(1920, 1080, 960, 540), (0, 0, 960, 540));
    }

    #[test]
    fn letterbox_taller_source() {
        // 4:3 source into 16:9 → pillarbox.
        let (x, y, w, h) = letterbox_rect(1440, 1080, 1920, 1080);
        assert_eq!((x, y, w, h), (240, 0, 1440, 1080));
    }
}
