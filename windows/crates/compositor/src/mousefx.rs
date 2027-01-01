//! Mouse effects — cursor highlight halo, click ripple rings and a
//! compositor-drawn cursor (scale + tint), all pure BGRA CPU drawing.
//!
//! One implementation serves every capture backend: the session
//! routes frames through the CPU output buffer whenever effects are
//! enabled (GPU sessions use the measured readback path). Mapping a
//! live cursor position into output pixels goes through
//! `map_screen_to_output` — the same transform the compositor applied
//! to the screen pixels (source origin → region crop → letterboxed
//! content rect), so highlight/rings/cursor always land where the
//! pointer visually is, and draw nothing outside the capture area.

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
}

/// Filled halo around the cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HighlightCfg {
    /// R,G,B.
    pub rgb: [u8; 3],
    /// Halo radius in output px.
    pub radius_px: u32,
    /// Fill opacity 0..=100.
    pub opacity_pct: u32,
}

/// Click ripple: expanding, fading ring per button-down event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClickFxConfig {
    /// Ring color for left button (None = no fx on left clicks).
    pub left: Option<[u8; 3]>,
    /// Ring color for right button.
    pub right: Option<[u8; 3]>,
    /// Ripple size vs the 30px reference max radius, 50..=200.
    pub size_pct: u32,
    /// Ripple lifetime, 100..=1000 ms.
    pub duration_ms: u32,
}

impl Default for ClickFxConfig {
    fn default() -> Self {
        Self {
            left: Some([0, 120, 255]),
            right: Some([255, 60, 60]),
            size_pct: 100,
            duration_ms: 500,
        }
    }
}

impl ClickFxConfig {
    pub fn enabled(&self) -> bool {
        self.left.is_some() || self.right.is_some()
    }
    pub fn color(&self, b: MouseButton) -> Option<[u8; 3]> {
        match b {
            MouseButton::Left => self.left,
            MouseButton::Right => self.right,
        }
    }
    /// Clamped for drawing (defense-in-depth: callers already clamp,
    /// a hand-built config still can't produce absurd geometry).
    pub fn max_radius_px(&self) -> u32 {
        30 * self.size_pct.clamp(50, 200) / 100
    }
    pub fn duration(&self) -> Duration {
        Duration::from_millis(self.duration_ms.clamp(100, 1000) as u64)
    }
}

/// Full mouse-effects contract (`SessionExtras::mouse_fx`).
#[derive(Clone, Debug, PartialEq)]
pub struct MouseFxConfig {
    /// Draw the system cursor in the compositor (replaces the native
    /// capture-path cursor: WGC `SetIsCursorCaptureEnabled` is turned
    /// OFF and the GDI in-frame cursor is skipped — no double-draw).
    pub show_cursor: bool,
    /// Cursor bitmap scale, 50..=250 (%).
    pub cursor_scale_pct: u32,
    /// Optional tint colorized over the cursor's own shading (R,G,B;
    /// alpha mask + luminance preserved).
    pub cursor_color: Option<[u8; 3]>,
    pub highlight: Option<HighlightCfg>,
    pub click_fx: ClickFxConfig,
}

impl Default for MouseFxConfig {
    fn default() -> Self {
        Self {
            show_cursor: true,
            cursor_scale_pct: 100,
            cursor_color: None,
            highlight: Some(HighlightCfg {
                rgb: [255, 220, 0],
                radius_px: 28,
                opacity_pct: 35,
            }),
            click_fx: ClickFxConfig::default(),
        }
    }
}

impl MouseFxConfig {
    /// Any visible effect at all — a config with everything off is
    /// equivalent to None (keeps the legacy native-cursor path).
    pub fn enabled(&self) -> bool {
        self.show_cursor || self.highlight.is_some() || self.click_fx.enabled()
    }
    pub fn wants_clicks(&self) -> bool {
        self.click_fx.enabled()
    }
    /// One-line diagnostic for the session report.
    pub fn describe(&self) -> String {
        let mut s = format!("cursor={}@{}%", self.show_cursor, self.cursor_scale_pct);
        if let Some(c) = self.cursor_color {
            s.push_str(&format!(" tint#{:02x}{:02x}{:02x}", c[0], c[1], c[2]));
        }
        if let Some(h) = self.highlight {
            s.push_str(&format!(
                " highlight={}px#{:02x}{:02x}{:02x}@{}%",
                h.radius_px, h.rgb[0], h.rgb[1], h.rgb[2], h.opacity_pct
            ));
        }
        if self.click_fx.enabled() {
            s.push_str(&format!(
                " clicks(l={:?} r={:?} {}% {}ms)",
                self.click_fx.left,
                self.click_fx.right,
                self.click_fx.size_pct,
                self.click_fx.duration_ms
            ));
        }
        s
    }
}

/// Map a virtual-desktop screen point into output-frame pixels using
/// the same transform the compositor applied to the screen content:
///   screen px → source px (− `src_origin`) → region crop → letterbox
///   scale into `content` (the `CpuCompositor::content_rect`).
/// Returns None when the point is outside the captured area — callers
/// skip drawing entirely (cursor/highlight/clicks outside the capture
/// never smear over letterbox bars or branding bands).
/// `crop` is in SOURCE pixels (the same rect `SessionConfig::region`
/// and the compositor use); `src_dims` = this frame's source dims.
pub fn map_screen_to_output(
    pt: (i32, i32),
    src_origin: (i32, i32),
    src_dims: (u32, u32),
    crop: Option<(u32, u32, u32, u32)>,
    content: (u32, u32, u32, u32),
) -> Option<(i32, i32)> {
    // Clamp the crop the same way CpuCompositor::new_cropped does.
    let (cx, cy, cw, ch) = match crop {
        Some((x, y, w, h)) => {
            let x = x.min(src_dims.0.saturating_sub(1));
            let y = y.min(src_dims.1.saturating_sub(1));
            (
                x,
                y,
                w.min(src_dims.0 - x).max(1),
                h.min(src_dims.1 - y).max(1),
            )
        }
        None => (0, 0, src_dims.0.max(1), src_dims.1.max(1)),
    };
    let sx = pt.0 - src_origin.0;
    let sy = pt.1 - src_origin.1;
    if sx < cx as i32 || sx >= (cx + cw) as i32 || sy < cy as i32 || sy >= (cy + ch) as i32 {
        return None;
    }
    let rx = (sx - cx as i32) as u64;
    let ry = (sy - cy as i32) as u64;
    let ox = content.0 as i64 + rx as i64 * content.2 as i64 / cw as i64;
    let oy = content.1 as i64 + ry as i64 * content.3 as i64 / ch as i64;
    Some((ox as i32, oy as i32))
}

/// Alpha-blend `src` (top-down BGRA `sw`×`sh`) into `dst` at (x, y),
/// clipped to dst bounds. `tint` colorizes while preserving shading:
/// each channel becomes `tint·luminance/255` where luminance is the
/// source's max RGB channel (white stays `tint`, black stays black).
#[allow(clippy::too_many_arguments)] // mirrors the draw_* signature style
pub fn blit_bgra(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    src: &[u8],
    src_w: u32,
    src_h: u32,
    x: i32,
    y: i32,
    tint: Option<[u8; 3]>,
) {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return;
    }
    if src.len() < (src_w * src_h * 4) as usize || dst.len() < (dst_w * dst_h * 4) as usize {
        return;
    }
    // Clip dst rect [x0,x1)×[y0,y1); sx0/sy0 = source offset of the
    // clipped corner.
    let x0 = x.max(0) as u32;
    let y0 = y.max(0) as u32;
    let (sx0, sy0) = ((x0 as i32 - x).max(0) as u32, (y0 as i32 - y).max(0) as u32);
    let x1 = (x as i64 + src_w as i64).min(dst_w as i64).max(0) as u32;
    let y1 = (y as i64 + src_h as i64).min(dst_h as i64).max(0) as u32;
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let (ss, ds) = (src_w as usize * 4, dst_w as usize * 4);
    for dy in y0..y1 {
        let sy = sy0 + (dy - y0);
        let (srow, drow) = (sy as usize * ss, dy as usize * ds);
        for dx in x0..x1 {
            let sx = sx0 + (dx - x0);
            let (s, o) = (srow + sx as usize * 4, drow + dx as usize * 4);
            let a = src[s + 3] as u32;
            if a == 0 {
                continue;
            }
            let (mut b, mut g, mut r) = (src[s] as u32, src[s + 1] as u32, src[s + 2] as u32);
            if let Some(t) = tint {
                let lum = b.max(g).max(r);
                b = t[2] as u32 * lum / 255;
                g = t[1] as u32 * lum / 255;
                r = t[0] as u32 * lum / 255;
            }
            if a >= 255 {
                dst[o] = b as u8;
                dst[o + 1] = g as u8;
                dst[o + 2] = r as u8;
                dst[o + 3] = 255;
            } else {
                let inv = 255 - a;
                dst[o] = ((b * a + dst[o] as u32 * inv + 127) / 255) as u8;
                dst[o + 1] = ((g * a + dst[o + 1] as u32 * inv + 127) / 255) as u8;
                dst[o + 2] = ((r * a + dst[o + 2] as u32 * inv + 127) / 255) as u8;
                dst[o + 3] = dst[o + 3].max(a as u8);
            }
        }
    }
}

/// Filled disc centered at (cx,cy) — ~1px antialiased edge. `alpha`
/// is the peak coverage (0..=255); center pixels get it fully.
#[allow(clippy::too_many_arguments)] // mirrors the draw_* signature style
pub fn draw_disc(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    cx: i32,
    cy: i32,
    radius: u32,
    rgb: [u8; 3],
    alpha: u32,
) {
    let r = radius as f32;
    if r <= 0.0 || alpha == 0 {
        return;
    }
    let (x0, y0) = (
        (cx as f32 - r - 1.0).max(0.0) as u32,
        (cy as f32 - r - 1.0).max(0.0) as u32,
    );
    let (x1, y1) = (
        ((cx as f32 + r + 1.0).ceil() as u32).min(dst_w),
        ((cy as f32 + r + 1.0).ceil() as u32).min(dst_h),
    );
    let ds = dst_w as usize * 4;
    for dy in y0..y1 {
        for dx in x0..x1 {
            let px = dx as f32 + 0.5 - cx as f32;
            let py = dy as f32 + 0.5 - cy as f32;
            let d = (px * px + py * py).sqrt();
            let cov = (r - d + 0.5).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let a = (alpha.min(255) as f32 * cov) as u32;
            let o = dy as usize * ds + dx as usize * 4;
            let inv = 255 - a;
            dst[o] = ((rgb[2] as u32 * a + dst[o] as u32 * inv + 127) / 255) as u8;
            dst[o + 1] = ((rgb[1] as u32 * a + dst[o + 1] as u32 * inv + 127) / 255) as u8;
            dst[o + 2] = ((rgb[0] as u32 * a + dst[o + 2] as u32 * inv + 127) / 255) as u8;
            dst[o + 3] = dst[o + 3].max(a as u8);
        }
    }
}

/// Ring stroke at radius `radius` with `thickness` px — the click
/// ripple's expanding stroke.
#[allow(clippy::too_many_arguments)] // mirrors the draw_* signature style
pub fn draw_ring(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    cx: i32,
    cy: i32,
    radius: f32,
    thickness: f32,
    rgb: [u8; 3],
    alpha: u32,
) {
    if radius <= 0.0 || alpha == 0 {
        return;
    }
    let ext = radius + thickness / 2.0 + 1.0;
    let (x0, y0) = (
        (cx as f32 - ext).max(0.0) as u32,
        (cy as f32 - ext).max(0.0) as u32,
    );
    let (x1, y1) = (
        ((cx as f32 + ext).ceil() as u32).min(dst_w),
        ((cy as f32 + ext).ceil() as u32).min(dst_h),
    );
    let ds = dst_w as usize * 4;
    for dy in y0..y1 {
        for dx in x0..x1 {
            let px = dx as f32 + 0.5 - cx as f32;
            let py = dy as f32 + 0.5 - cy as f32;
            let d = (px * px + py * py).sqrt();
            let cov = (thickness / 2.0 - (d - radius).abs() + 0.5).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let a = (alpha.min(255) as f32 * cov) as u32;
            let o = dy as usize * ds + dx as usize * 4;
            let inv = 255 - a;
            dst[o] = ((rgb[2] as u32 * a + dst[o] as u32 * inv + 127) / 255) as u8;
            dst[o + 1] = ((rgb[1] as u32 * a + dst[o + 1] as u32 * inv + 127) / 255) as u8;
            dst[o + 2] = ((rgb[0] as u32 * a + dst[o + 2] as u32 * inv + 127) / 255) as u8;
            dst[o + 3] = dst[o + 3].max(a as u8);
        }
    }
}

/// Ripple geometry at a point in the animation: radius factor and
/// alpha (0..=255). Starts small+opaque, ends at 1.0×max + invisible.
/// None = expired (caller evicts).
pub fn ring_progress(elapsed: Duration, duration: Duration) -> Option<(f32, u32)> {
    let d = duration.as_secs_f32();
    if d <= 0.0 {
        return None;
    }
    let p = (elapsed.as_secs_f32() / d).clamp(0.0, 1.0);
    if p >= 1.0 {
        return None;
    }
    Some((0.15 + 0.85 * p, ((1.0 - p) * 230.0) as u32))
}

struct ActiveClick {
    x: i32,
    y: i32,
    rgb: [u8; 3],
    start: Instant,
}

/// Live ripples for one session — bounded (64) list of un-expired
/// clicks; evicted lazily on draw, zero allocation in steady state.
#[derive(Default)]
pub struct ClickTracker {
    active: Vec<ActiveClick>,
}

impl ClickTracker {
    pub fn new() -> Self {
        Self::default()
    }
    /// Record a click at OUTPUT-frame coords.
    pub fn push(&mut self, x: i32, y: i32, rgb: [u8; 3]) {
        if self.active.len() >= 64 {
            self.active.remove(0); // drop oldest — bounded
        }
        self.active.push(ActiveClick {
            x,
            y,
            rgb,
            start: Instant::now(),
        });
    }
    pub fn len(&self) -> usize {
        self.active.len()
    }
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }
    /// Draw every live ripple into `dst`; expired ones are evicted.
    /// `max_r` = `ClickFxConfig::max_radius_px()`, `dur` = `duration()`.
    pub fn draw(&mut self, dst: &mut [u8], w: u32, h: u32, max_r: u32, dur: Duration) {
        let now = Instant::now();
        let mr = max_r as f32;
        for c in &self.active {
            if let Some((rf, a)) = ring_progress(now.duration_since(c.start), dur) {
                draw_ring(dst, w, h, c.x, c.y, mr * rf, 3.0, c.rgb, a);
            }
        }
        self.active.retain(|c| now.duration_since(c.start) < dur);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(dst: &[u8], w: usize, x: usize, y: usize) -> [u8; 4] {
        let o = (y * w + x) * 4;
        [dst[o], dst[o + 1], dst[o + 2], dst[o + 3]]
    }

    #[test]
    fn map_full_frame_and_crop() {
        // Monitor origin (100,50); 1920x1080 source into 960x540
        // content at (0,0). Point at monitor center → output center.
        let p = map_screen_to_output(
            (100 + 960, 50 + 540),
            (100, 50),
            (1920, 1080),
            None,
            (0, 0, 960, 540),
        );
        assert_eq!(p, Some((480, 270)));
        // Outside the source → None.
        assert_eq!(
            map_screen_to_output((99, 60), (100, 50), (1920, 1080), None, (0, 0, 960, 540)),
            None
        );
        // Region crop 480,270,960x540 → same point maps to corner (0,0)?
        // (960,540) in source is the crop center → output center.
        let p2 = map_screen_to_output(
            (100 + 960, 50 + 540),
            (100, 50),
            (1920, 1080),
            Some((480, 270, 960, 540)),
            (0, 0, 960, 540),
        );
        assert_eq!(p2, Some((480, 270)));
        // Point above the crop → outside.
        assert_eq!(
            map_screen_to_output(
                (100 + 100, 50 + 100),
                (100, 50),
                (1920, 1080),
                Some((480, 270, 960, 540)),
                (0, 0, 960, 540)
            ),
            None
        );
        // Letterboxed content rect (offset bands) — point lands inside band.
        let p3 = map_screen_to_output(
            (100, 50), // source (0,0) corner
            (100, 50),
            (1920, 1080),
            None,
            (0, 100, 960, 270),
        );
        assert_eq!(p3, Some((0, 100)));
    }

    #[test]
    fn disc_blend_and_clip() {
        let mut dst = vec![0u8; 16 * 16 * 4];
        draw_disc(&mut dst, 16, 16, 8, 8, 4, [255, 0, 0], 128);
        let c = px(&dst, 16, 8, 8);
        assert!((120..=135).contains(&c[2]), "center ~50% red: {c:?}");
        assert_eq!(px(&dst, 16, 0, 0)[3], 0); // corner untouched
        draw_disc(&mut dst, 16, 16, -50, -50, 4, [255, 0, 0], 255); // fully off → no panic
        draw_disc(&mut dst, 16, 16, 15, 15, 6, [0, 255, 0], 200); // clipped at edge
    }

    #[test]
    fn ring_progress_lifecycle() {
        let dur = Duration::from_millis(500);
        let (r0, a0) = ring_progress(Duration::ZERO, dur).unwrap();
        assert!(r0 < 0.2 && a0 > 220);
        let (r1, a1) = ring_progress(Duration::from_millis(250), dur).unwrap();
        assert!((0.5..0.7).contains(&r1) && a1 < a0);
        assert!(ring_progress(Duration::from_millis(500), dur).is_none());
        assert!(ring_progress(Duration::from_secs(2), dur).is_none());
    }

    #[test]
    fn click_tracker_evicts_and_draws() {
        let mut t = ClickTracker::new();
        t.push(8, 8, [0, 0, 255]);
        assert_eq!(t.len(), 1);
        let mut dst = vec![0u8; 32 * 32 * 4];
        t.draw(&mut dst, 32, 32, 30, Duration::from_millis(500));
        assert!(dst.iter().any(|&b| b > 0), "ring pixels drawn");
        // Force expiry: rewrite the start to the past.
        t.active[0].start = Instant::now() - Duration::from_secs(2);
        t.draw(&mut dst, 32, 32, 30, Duration::from_millis(500));
        assert_eq!(t.len(), 0);
    }

    #[test]
    fn blit_bgra_alpha_and_tint() {
        // 2x1 src: opaque red-ish px, half-alpha px.
        let src = [0, 0, 200, 255, 0, 0, 200, 128];
        let mut dst = vec![0u8; 8 * 8 * 4];
        blit_bgra(&mut dst, 8, 8, &src, 2, 1, 3, 4, None);
        assert_eq!(px(&dst, 8, 3, 4), [0, 0, 200, 255]);
        let p = px(&dst, 8, 4, 4);
        assert!((95..=110).contains(&p[2]), "half alpha blend {p:?}");
        // Tint: white source colorized toward green tint.
        let white = [255, 255, 255, 255];
        blit_bgra(&mut dst, 8, 8, &white, 1, 1, 0, 0, Some([0, 255, 0]));
        assert_eq!(&px(&dst, 8, 0, 0)[..3], &[0, 255, 0]);
        // Off-canvas positions clip safely.
        blit_bgra(&mut dst, 8, 8, &src, 2, 1, -5, -5, None);
        blit_bgra(&mut dst, 8, 8, &src, 2, 1, 100, 100, None);
    }
}
