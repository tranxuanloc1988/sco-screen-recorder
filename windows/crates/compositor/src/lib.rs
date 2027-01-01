//! CPU compositor backend of the unified engine.
//!
//! D4 scope: letterboxed BGRA→BGRA resize (downscale) from the capture
//! frame to the encoder frame, plus a copy fast path when dims match.
//! F3: `draw_overlay` blits the camera PiP into the composed output
//! frame (same crate — CPU compositing lives here).
//!
//! Scalar implementation for now. SIMD only after profiling shows this
//! is a bottleneck on Tier-1 hardware (PERFORMANCE_POLICY: no blind
//! optimization). A ~10ms/frame budget at 15fps leaves large headroom.

use frame_pool::Frame;
use std::time::Instant;

pub mod branding;
pub mod mousefx;
mod overlay;
pub use branding::{
    content_band, draw_banner, draw_branding, load_banner, BrandingConfig, BrandingImage,
    BrandingLayout, HAlign,
};
pub use mousefx::{
    blit_bgra, draw_disc, draw_ring, map_screen_to_output, ring_progress, ClickFxConfig,
    ClickTracker, HighlightCfg, MouseButton, MouseFxConfig,
};
pub use overlay::{
    center_crop_square, draw_overlay_ex, fit_rect, CameraOverlayConfig, CameraPosition,
    CameraShape, OverlayMaskCache, OverlayStyle,
};

pub struct CompositeStats {
    pub frames: u64,
    pub total_ms: u64,
    pub max_ms: u64,
}

/// Aspect-preserved centered rect: `src` fitted inside `dst` —
/// returns (x, y, w, h) in dst pixels. Shared letterbox math so the
/// CPU compositor, mouse-fx mapping and callers agree on where the
/// screen content lands.
pub fn letterbox_rect(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (u32, u32, u32, u32) {
    let scale = (dst_w as f64 / src_w.max(1) as f64).min(dst_h as f64 / src_h.max(1) as f64);
    let sw = ((src_w as f64 * scale).round() as u32)
        .max(1)
        .min(dst_w.max(1));
    let sh = ((src_h as f64 * scale).round() as u32)
        .max(1)
        .min(dst_h.max(1));
    (
        dst_w.saturating_sub(sw) / 2,
        dst_h.saturating_sub(sh) / 2,
        sw,
        sh,
    )
}

/// CPU resize path. Precomputes the source mapping at init; per frame it
/// does one bilinear pass writing `out` exactly once.
pub struct CpuCompositor {
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    // Scaled-source rect inside the output frame (letterbox), in dst px.
    ox: u32,
    oy: u32,
    sw: u32,
    sh: u32,
    // Source crop rect: origin (x,y) + dims (cw,ch) — region capture.
    // (0,0)+full dims = no crop.
    crop: (u32, u32),
    cw: u32,
    ch: u32,
    crop_active: bool,
    /// Optional sub-rect of the output the screen content is drawn
    /// into (branding ReserveSpace bands). None = whole output frame.
    viewport: Option<(u32, u32, u32, u32)>,
    // Precomputed fixed-point (16.16) source coordinates per dst row/col.
    xmap: Vec<u32>,
    ymap: Vec<u32>,
    pub stats: CompositeStats,
}

impl CpuCompositor {
    /// `src` = capture dims, `dst` = encoder dims. Aspect is preserved —
    /// output is letterboxed (black bars) when aspects differ.
    /// Source dims this compositor was built for (WGC sources can
    /// change size — callers recreate on mismatch).
    pub fn src_dims(&self) -> (u32, u32) {
        (self.src_w, self.src_h)
    }

    /// Where the screen content actually lands in the output frame:
    /// `(x, y, w, h)` of the letterboxed image — inside `viewport`
    /// when branding reserves space, else the whole-frame letterbox.
    /// Mouse effects and the camera overlay map into this rect.
    pub fn content_rect(&self) -> (u32, u32, u32, u32) {
        (self.ox, self.oy, self.sw, self.sh)
    }

    /// The viewport this compositor was configured with (None = whole
    /// output frame) — needed when callers recreate it on source
    /// resize.
    pub fn viewport(&self) -> Option<(u32, u32, u32, u32)> {
        self.viewport
    }

    /// The clamped source crop rect actually in use.
    pub fn crop_rect(&self) -> (u32, u32, u32, u32) {
        (self.crop.0, self.crop.1, self.cw, self.ch)
    }

    pub fn new(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Self {
        Self::new_cropped(src_w, src_h, dst_w, dst_h, None)
    }

    /// `crop` = source rect (x,y,w,h) in source pixels (F1 region
    /// capture); clamped to source bounds. The letterbox/mapping treats
    /// the crop rect as the source image.
    pub fn new_cropped(
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        crop: Option<(u32, u32, u32, u32)>,
    ) -> Self {
        Self::new_viewport(src_w, src_h, dst_w, dst_h, crop, None)
    }

    /// `viewport` = sub-rect of the output frame the (possibly cropped)
    /// source is letterboxed into — the branding `ReserveSpace` content
    /// band. `content_rect()` reports where the screen pixels land.
    pub fn new_viewport(
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        crop: Option<(u32, u32, u32, u32)>,
        viewport: Option<(u32, u32, u32, u32)>,
    ) -> Self {
        let (cx, cy, cw, ch) = match crop {
            Some((x, y, w, h)) => {
                let x = x.min(src_w.saturating_sub(1));
                let y = y.min(src_h.saturating_sub(1));
                (x, y, w.min(src_w - x).max(1), h.min(src_h - y).max(1))
            }
            None => (0, 0, src_w, src_h),
        };
        // Viewport clamped inside the output; degenerate → full frame.
        let vp = viewport
            .filter(|(_, _, w, h)| *w > 0 && *h > 0)
            .map(|(x, y, w, h)| {
                let w = w.min(dst_w);
                let h = h.min(dst_h);
                (
                    x.min(dst_w.saturating_sub(w)),
                    y.min(dst_h.saturating_sub(h)),
                    w,
                    h,
                )
            });
        let (vx, vy, vw, vh) = vp.unwrap_or((0, 0, dst_w, dst_h));
        let (ox, oy, sw, sh) = letterbox_rect(cw, ch, vw, vh);
        let ox = ox + vx;
        let oy = oy + vy;
        let mut xmap = Vec::with_capacity(sw as usize);
        let mut ymap = Vec::with_capacity(sh as usize);
        for x in 0..sw {
            // Center-aligned mapping within the crop rect, 16.16 fixed.
            let sx = (x as f64 + 0.5) * cw as f64 / sw as f64 - 0.5;
            xmap.push((sx.max(0.0) * 65536.0) as u32);
        }
        for y in 0..sh {
            let sy = (y as f64 + 0.5) * ch as f64 / sh as f64 - 0.5;
            ymap.push((sy.max(0.0) * 65536.0) as u32);
        }
        Self {
            src_w,
            src_h,
            crop: (cx, cy),
            cw,
            ch,
            crop_active: crop.is_some() && (cx, cy, cw, ch) != (0, 0, src_w, src_h),
            viewport: vp,
            dst_w,
            dst_h,
            ox,
            oy,
            sw,
            sh,
            xmap,
            ymap,
            stats: CompositeStats {
                frames: 0,
                total_ms: 0,
                max_ms: 0,
            },
        }
    }

    /// Composite `src` into `out` (full-frame write; `out` is cleared to
    /// black where letterboxing applies). Returns wall ms.
    pub fn process(&mut self, src: &Frame, out: &mut Frame) -> Result<u64, String> {
        let t0 = Instant::now();
        if src.width != self.src_w || src.height != self.src_h {
            return Err(format!(
                "src {}x{} != configured {}x{}",
                src.width, src.height, self.src_w, self.src_h
            ));
        }
        let need = (self.dst_w * self.dst_h * 4) as usize;
        if out.data.len() < need {
            return Err("out frame too small".into());
        }
        if !self.crop_active
            && self.sw == self.src_w
            && self.sh == self.src_h
            && self.ox == 0
            && self.oy == 0
        {
            out.data[..need].copy_from_slice(&src.data[..need]);
        } else {
            self.resize_bilinear(&src.data, &mut out.data);
        }
        let ms = t0.elapsed().as_millis() as u64;
        self.stats.frames += 1;
        self.stats.total_ms += ms;
        self.stats.max_ms = self.stats.max_ms.max(ms);
        Ok(ms)
    }

    /// Bilinear downscale, 16.16 fixed point, one write per dst pixel.
    /// Skip when the tap area maps to a single source row/column run
    /// (integer 2:1 box) — handled naturally by the same loop.
    fn resize_bilinear(&self, src: &[u8], dst: &mut [u8]) {
        let (ss, ds) = (self.src_w as usize * 4, self.dst_w as usize * 4);
        // Clear output once (letterbox bars + any padding).
        for b in dst.iter_mut() {
            *b = 0;
        }
        let (max_x, max_y) = (self.src_w - 1, self.src_h - 1);
        for dy in 0..self.sh {
            let fy = self.ymap[dy as usize];
            let (y0, wy) = (fy >> 16, (fy & 0xFFFF) as u64);
            let (y0, y1) = (
                (y0 + self.crop.1).min(max_y),
                (y0 + self.crop.1 + 1).min(max_y),
            );
            let row_base = ((self.oy + dy) as usize) * ds + self.ox as usize * 4;
            let (r0, r1) = (y0 as usize * ss, y1 as usize * ss);
            for dx in 0..self.sw {
                let fx = self.xmap[dx as usize];
                let (x0, wx) = (fx >> 16, (fx & 0xFFFF) as u64);
                let (x0, x1) = (
                    (x0 + self.crop.0).min(max_x),
                    (x0 + self.crop.0 + 1).min(max_x),
                );
                let (p00, p10) = (x0 as usize * 4, x1 as usize * 4);
                let o = row_base + dx as usize * 4;
                let w00 = (65536 - wx) * (65536 - wy);
                let w10 = wx * (65536 - wy);
                let w01 = (65536 - wx) * wy;
                let w11 = wx * wy;
                for c in 0..4 {
                    let v = src[r0 + p00 + c] as u64 * w00
                        + src[r0 + p10 + c] as u64 * w10
                        + src[r1 + p00 + c] as u64 * w01
                        + src[r1 + p10 + c] as u64 * w11;
                    dst[o + c] = (v >> 32) as u8;
                }
            }
        }
    }
}

/// F3: draw `src` (top-down BGRA, `src_w`×`src_h`) into `rect` of the
/// output frame `dst` (BGRA, `dst_w`×`dst_h` output pixels). The image
/// is aspect-fit INSIDE the rect and centered; clipped to `dst` bounds.
/// Nearest-neighbor — the PiP rect is small; a row-copy fast path
/// covers the common case where the source already matches the fit
/// size (e.g. the MF source reader rescaled it for us).
pub fn draw_overlay(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    src: &[u8],
    src_w: u32,
    src_h: u32,
    rect: (u32, u32, u32, u32),
) {
    let (rx, ry, rw, rh) = rect;
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 || rw == 0 || rh == 0 {
        return;
    }
    if src.len() < (src_w * src_h * 4) as usize || dst.len() < (dst_w * dst_h * 4) as usize {
        return;
    }
    // Aspect-fit the source inside the rect, centered.
    let scale = (rw as f64 / src_w as f64).min(rh as f64 / src_h as f64);
    let fw = ((src_w as f64 * scale).round() as u32).max(1).min(rw);
    let fh = ((src_h as f64 * scale).round() as u32).max(1).min(rh);
    let ox = rx + (rw - fw) / 2;
    let oy = ry + (rh - fh) / 2;
    let x0 = ox.min(dst_w);
    let y0 = oy.min(dst_h);
    let x1 = (ox + fw).min(dst_w);
    let y1 = (oy + fh).min(dst_h);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let (ss, ds) = (src_w as usize * 4, dst_w as usize * 4);
    if fw == src_w && fh == src_h && x0 == ox && x1 == ox + fw && y0 == oy && y1 == oy + fh {
        // Identity size, fully on-screen: copy contiguous rows.
        for dy in y0..y1 {
            let srow = (dy - oy) as usize * ss;
            let drow = dy as usize * ds + x0 as usize * 4;
            dst[drow..drow + fw as usize * 4].copy_from_slice(&src[srow..srow + fw as usize * 4]);
        }
        return;
    }
    for dy in y0..y1 {
        let sy = ((dy - oy) as u64 * src_h as u64 / fh as u64) as usize;
        let srow = sy * ss;
        let drow = dy as usize * ds;
        for dx in x0..x1 {
            let sx = ((dx - ox) as u64 * src_w as u64 / fw as u64) as usize;
            let (s, d) = (srow + sx * 4, drow + dx as usize * 4);
            dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use frame_pool::FramePool;

    #[test]
    fn passthrough_when_same_dims() {
        let pool = FramePool::new(8, 8, 2);
        let mut src = pool.acquire().unwrap();
        let mut out = pool.acquire().unwrap();
        src.data
            .iter_mut()
            .enumerate()
            .for_each(|(i, b)| *b = (i % 251) as u8);
        let mut c = CpuCompositor::new(8, 8, 8, 8);
        c.process(&src, &mut out).unwrap();
        assert_eq!(src.data, out.data);
    }

    #[test]
    fn downscale_2x_solid_color_stays_solid() {
        let pool = FramePool::new(16, 16, 1);
        let opool = FramePool::new(8, 8, 1);
        let mut src = pool.acquire().unwrap();
        let mut out = opool.acquire().unwrap();
        for i in (0..src.data.len()).step_by(4) {
            src.data[i..i + 4].copy_from_slice(&[200, 100, 50, 255]);
        }
        let mut c = CpuCompositor::new(16, 16, 8, 8);
        c.process(&src, &mut out).unwrap();
        // Interior pixels must equal the source color exactly.
        for i in (0..out.data.len()).step_by(4) {
            assert_eq!(&out.data[i..i + 4], &[200, 100, 50, 255]);
        }
    }

    #[test]
    fn overlay_identity_size_copies_rows() {
        let mut dst = vec![0u8; 16 * 16 * 4];
        let mut src = vec![0u8; 4 * 4 * 4];
        for i in (0..src.len()).step_by(4) {
            src[i..i + 4].copy_from_slice(&[10, 20, 30, 255]);
        }
        draw_overlay(&mut dst, 16, 16, &src, 4, 4, (8, 8, 4, 4));
        let p = (10usize * 16 + 10) * 4; // inside rect
        assert_eq!(&dst[p..p + 4], &[10, 20, 30, 255]);
        let q = (5usize * 16 + 5) * 4; // outside rect stays black
        assert_eq!(&dst[q..q + 4], &[0, 0, 0, 0]);
    }

    #[test]
    fn overlay_fits_aspect_and_clips() {
        let mut dst = vec![0u8; 8 * 8 * 4];
        let src = vec![255u8; 4 * 2 * 4]; // 2:1 source into 4x4 box
        draw_overlay(&mut dst, 8, 8, &src, 4, 2, (0, 0, 4, 4));
        // Fit = 4x2 centered → rows 1..3 covered, row 0 untouched.
        let top = 0;
        let mid = (2 * 8 + 2) * 4;
        assert_eq!(&dst[top..top + 4], &[0, 0, 0, 0]);
        assert_eq!(&dst[mid..mid + 4], &[255, 255, 255, 255]);
        // Fully off-screen rect is a no-op.
        draw_overlay(&mut dst, 8, 8, &src, 4, 2, (100, 100, 4, 4));
    }

    // ---- F3+ overlay shapes (draw_overlay_ex) ----

    fn px(dst: &[u8], w: usize, x: usize, y: usize) -> [u8; 4] {
        let o = (y * w + x) * 4;
        [dst[o], dst[o + 1], dst[o + 2], dst[o + 3]]
    }

    /// 16x16 BGRA frame pre-filled with a scene color; overlay source
    /// is a solid distinguishable color.
    fn scene(w: usize, h: usize, c: [u8; 4]) -> Vec<u8> {
        let mut v = vec![0u8; w * h * 4];
        for i in (0..v.len()).step_by(4) {
            v[i..i + 4].copy_from_slice(&c);
        }
        v
    }

    fn style(shape: CameraShape) -> OverlayStyle {
        OverlayStyle {
            shape,
            aspect_lock: true,
            corner_radius: 0,
            border: false,
            border_rgb: [255, 255, 255],
            border_width: 2,
            mirror: false,
        }
    }

    #[test]
    fn circle_mask_transparent_corners() {
        // Scene = opaque gray; cam = solid red-ish. Circle mask must
        // leave corners 100% scene (no black box).
        let scene_c = [30, 60, 90, 255];
        let cam_c = [10, 20, 200, 255];
        let mut dst = scene(16, 16, scene_c);
        let src = scene(8, 8, cam_c);
        let mut cache = OverlayMaskCache::default();
        draw_overlay_ex(
            &mut dst,
            16,
            16,
            &src,
            8,
            8,
            (0, 0, 16, 16),
            &style(CameraShape::Circle),
            &mut cache,
        );
        // Corners untouched by the mask.
        for (x, y) in [(0, 0), (15, 0), (0, 15), (15, 15)] {
            assert_eq!(px(&dst, 16, x, y), scene_c, "corner {x},{y}");
        }
        // Center fully covered.
        assert_eq!(&px(&dst, 16, 8, 8)[..3], &cam_c[..3]);
    }

    #[test]
    fn square_center_crops_source() {
        // 4x2 source: left half green, right half blue. Square shape
        // must sample the CENTERED square (x 1..3) — a gradient of
        // green→blue, not a full-width stretch.
        let mut src = vec![0u8; 4 * 2 * 4];
        for y in 0..2 {
            for x in 0..4 {
                let c = if x < 2 {
                    [0, 200, 0, 255]
                } else {
                    [0, 0, 200, 255]
                };
                src[(y * 4 + x) * 4..(y * 4 + x) * 4 + 4].copy_from_slice(&c);
            }
        }
        let (cx, cy, side) = center_crop_square(4, 2);
        assert_eq!((cx, cy, side), (1, 0, 2));
        let mut dst = scene(8, 8, [9, 9, 9, 255]);
        let mut cache = OverlayMaskCache::default();
        draw_overlay_ex(
            &mut dst,
            8,
            8,
            &src,
            4,
            2,
            (0, 0, 8, 8),
            &style(CameraShape::Square),
            &mut cache,
        );
        // The square samples source x 1..3 → left half of the crop
        // (src x=1) is green, right half (src x=2) is blue.
        assert_eq!(&px(&dst, 8, 1, 4)[..3], &[0, 200, 0]);
        assert_eq!(&px(&dst, 8, 6, 4)[..3], &[0, 0, 200]);
    }

    #[test]
    fn mirror_flips_source() {
        let mut src = vec![0u8; 2 * 4];
        src[0..4].copy_from_slice(&[1, 2, 3, 255]); // left px
        src[4..8].copy_from_slice(&[9, 8, 7, 255]); // right px
        let mut dst = scene(4, 4, [0, 0, 0, 255]);
        let mut cache = OverlayMaskCache::default();
        let mut st = style(CameraShape::Rectangle);
        st.aspect_lock = false; // stretch to fill
        st.mirror = true;
        draw_overlay_ex(&mut dst, 4, 4, &src, 2, 1, (0, 0, 4, 4), &st, &mut cache);
        // Mirrored: the right-side source color lands on the left.
        assert_eq!(&px(&dst, 4, 0, 0)[..3], &[9, 8, 7]);
        assert_eq!(&px(&dst, 4, 3, 0)[..3], &[1, 2, 3]);
    }

    #[test]
    fn border_ring_color_and_width() {
        let mut dst = scene(16, 16, [5, 5, 5, 255]);
        let src = scene(8, 8, [10, 10, 10, 255]);
        let mut cache = OverlayMaskCache::default();
        let mut st = style(CameraShape::Rectangle);
        st.aspect_lock = false;
        st.border = true;
        st.border_rgb = [250, 0, 0];
        st.border_width = 2;
        draw_overlay_ex(
            &mut dst,
            16,
            16,
            &src,
            8,
            8,
            (0, 0, 16, 16),
            &st,
            &mut cache,
        );
        // Outer 2px ring = border color (BGR in memory).
        assert_eq!(&px(&dst, 16, 0, 0)[..3], &[0, 0, 250]);
        assert_eq!(&px(&dst, 16, 15, 15)[..3], &[0, 0, 250]);
        assert_eq!(&px(&dst, 16, 1, 8)[..3], &[0, 0, 250]);
        // Inside the ring = camera pixels.
        assert_eq!(&px(&dst, 16, 8, 8)[..3], &[10, 10, 10]);
    }

    #[test]
    fn rounded_rect_mask_edges() {
        let scene_c = [40, 40, 40, 255];
        let mut dst = scene(16, 16, scene_c);
        let src = scene(8, 8, [200, 100, 50, 255]);
        let mut cache = OverlayMaskCache::default();
        let mut st = style(CameraShape::RoundedRectangle);
        st.aspect_lock = false;
        st.corner_radius = 6;
        draw_overlay_ex(
            &mut dst,
            16,
            16,
            &src,
            8,
            8,
            (0, 0, 16, 16),
            &st,
            &mut cache,
        );
        // Corner pixel of a rounded rect is outside the mask.
        assert_eq!(px(&dst, 16, 0, 0), scene_c);
        // Edge-midpoint is inside (rounded corners only bite corners).
        assert_eq!(&px(&dst, 16, 8, 0)[..3], &[200, 100, 50]);
        assert_eq!(&px(&dst, 16, 8, 8)[..3], &[200, 100, 50]);
    }

    #[test]
    fn mask_cache_reuses_lut() {
        let mut dst = scene(8, 8, [0, 0, 0, 255]);
        let src = scene(4, 4, [1, 2, 3, 255]);
        let mut cache = OverlayMaskCache::default();
        let st = style(CameraShape::Circle);
        draw_overlay_ex(&mut dst, 8, 8, &src, 4, 4, (0, 0, 8, 8), &st, &mut cache);
        let alpha_ptr = cache.alpha.as_ptr();
        draw_overlay_ex(&mut dst, 8, 8, &src, 4, 4, (0, 0, 8, 8), &st, &mut cache);
        // Same geometry → same allocation (no per-frame rebuild).
        assert_eq!(alpha_ptr, cache.alpha.as_ptr());
    }

    #[test]
    fn resolve_presets_and_square() {
        let cfg = CameraOverlayConfig {
            position: CameraPosition::TopCenter,
            size_pct: 25,
            margin: 16,
            ..Default::default()
        };
        let (x, y, w, h) = cfg.resolve(1920, 1080, 16, 9);
        assert_eq!(w, 480);
        assert_eq!(h, 270); // aspect-locked 16:9
        assert_eq!(x, (1920 - 480) / 2);
        assert_eq!(y, 16);
        // Circle forces 1:1.
        let c2 = CameraOverlayConfig {
            shape: CameraShape::Circle,
            ..cfg
        };
        let (_, _, w2, h2) = c2.resolve(1920, 1080, 16, 9);
        assert_eq!(w2, h2);
        // Custom rect clamped to output bounds.
        let c3 = CameraOverlayConfig {
            position: CameraPosition::Custom,
            custom: Some((1900, 1000, 200, 200)),
            ..cfg
        };
        let (x, y, w, h) = c3.resolve(1920, 1080, 16, 9);
        assert_eq!((x, y, w, h), (1720, 880, 200, 200));
    }

    #[test]
    fn position_names_roundtrip() {
        for p in CameraPosition::GRID.iter().chain(&[CameraPosition::Custom]) {
            assert_eq!(CameraPosition::from_name(p.name()), Some(*p));
        }
        for s in CameraShape::ALL {
            assert_eq!(CameraShape::from_name(s.name()), Some(s));
        }
    }
}
