//! Video branding — header/footer banner compositing (CPU BGRA).
//!
//! One implementation covers both capture backends: the screen is
//! always composited into a CPU output frame before banners draw (GPU
//! sessions go through the measured readback path, same as the camera
//! overlay).
//!
//! Two layouts:
//! - `Overlay` — header pinned to the top edge, footer to the bottom
//!   edge of the output canvas, drawn OVER the screen content.
//! - `ReserveSpace` — the canvas is split into [header band | content
//!   band | footer band]; the screen is letterboxed into the middle
//!   band (the compositor's `content_rect`), so banners never cover
//!   content. This is the default when branding is on.
//!
//! Images are decoded ONCE at session PREPARING (`load_banner` — PNG /
//! JPEG / WebP via the `image` crate, converted to BGRA at load so the
//! per-frame draw is a pure blit with zero allocation).

use std::path::Path;

/// Horizontal alignment inside the canvas width. Only observable when
/// the banner is narrower than the output (height-override +
/// keep-aspect); full-width banners ignore it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HAlign {
    Left,
    #[default]
    Center,
    Right,
}

/// How banners coexist with the screen content.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BrandingLayout {
    /// Banners drawn over the top/bottom of the full-screen canvas.
    Overlay,
    /// Canvas split into bands; screen letterboxed into the middle.
    /// Default when branding is enabled (banners never cover content).
    #[default]
    ReserveSpace,
}

impl BrandingLayout {
    pub fn name(self) -> &'static str {
        match self {
            BrandingLayout::Overlay => "overlay",
            BrandingLayout::ReserveSpace => "reserve",
        }
    }
    pub fn from_name(s: &str) -> Option<BrandingLayout> {
        match s.to_ascii_lowercase().as_str() {
            "overlay" => Some(BrandingLayout::Overlay),
            "reserve" | "reservespace" | "reserve-space" => Some(BrandingLayout::ReserveSpace),
            _ => None,
        }
    }
}

/// A decoded banner image (top-down BGRA) + its draw parameters.
#[derive(Clone, Debug)]
pub struct BrandingImage {
    /// Top-down BGRA8 pixels, `w*h*4` bytes.
    pub bgra: Vec<u8>,
    pub w: u32,
    pub h: u32,
    /// Banner opacity 0..=100 (combined with the image's own alpha).
    pub opacity_pct: u32,
    /// Fixed output-pixel height; None = scaled-to-width aspect height.
    pub height_override_px: Option<u32>,
    /// true = preserve aspect (letterbox the width when a height
    /// override is set); false = stretch to canvas width.
    pub keep_aspect: bool,
    pub h_align: HAlign,
}

/// Session-level branding state — decoded once, blitted per frame.
#[derive(Clone, Debug, Default)]
pub struct BrandingConfig {
    pub header: Option<BrandingImage>,
    pub footer: Option<BrandingImage>,
    pub layout: BrandingLayout,
}

/// Decode a PNG/JPEG/WebP file to BGRA + params. Every failure names
/// the file — a missing/corrupt banner is a hard PREPARING error
/// (explicitly configured branding is never silently dropped).
pub fn load_banner(
    path: &Path,
    opacity_pct: u32,
    height_override_px: Option<u32>,
    keep_aspect: bool,
    h_align: HAlign,
) -> Result<BrandingImage, String> {
    let img = image::open(path).map_err(|e| format!("branding image '{}': {e}", path.display()))?;
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    if w == 0 || h == 0 {
        return Err(format!("branding image '{}': empty image", path.display()));
    }
    let mut bgra = rgba.into_raw();
    for px in bgra.as_chunks_mut::<4>().0.iter_mut() {
        px.swap(0, 2); // RGBA -> BGRA
    }
    Ok(BrandingImage {
        bgra,
        w,
        h,
        opacity_pct: opacity_pct.clamp(0, 100),
        height_override_px,
        keep_aspect,
        h_align,
    })
}

/// Resolved (x, y_unused, w, h) the banner occupies across the canvas
/// width. `y` is meaningless here — callers pin to top or bottom edge.
fn banner_rect(img: &BrandingImage, out_w: u32, out_h: u32) -> (u32, u32) {
    let (mut w, mut h) = match img.height_override_px {
        Some(oh) => {
            let oh = oh.max(1);
            if img.keep_aspect {
                // Scale to the requested height; keep aspect for width.
                (
                    (img.w as u64 * oh as u64 / img.h.max(1) as u64).max(1) as u32,
                    oh,
                )
            } else {
                (out_w.max(1), oh)
            }
        }
        None => {
            // Scale to canvas width; height follows the image aspect
            // (or the natural height for a non-aspect banner).
            let w = out_w.max(1);
            let h = if img.keep_aspect {
                (img.h as u64 * w as u64 / img.w.max(1) as u64).max(1) as u32
            } else {
                img.h
            };
            (w, h)
        }
    };
    // Safety clamp — never taller than half the canvas; re-fit width
    // so a clamped aspect banner still looks sane.
    if h > out_h / 2 {
        h = (out_h / 2).max(1);
        if img.keep_aspect && img.height_override_px.is_none() {
            // width-pinned: nothing to re-fit
        } else if img.keep_aspect {
            w = (img.w as u64 * h as u64 / img.h.max(1) as u64)
                .max(1)
                .min(out_w as u64) as u32;
        } else {
            w = w.min(out_w.max(1));
        }
    }
    (w.min(out_w.max(1)), h)
}

/// The screen-content band for `ReserveSpace` layout: the rect between
/// the header and footer bands. Always ≥1px high — degenerate configs
/// degrade to a sliver instead of dividing by zero.
pub fn content_band(out_w: u32, out_h: u32, cfg: &BrandingConfig) -> (u32, u32, u32, u32) {
    let hh = cfg
        .header
        .as_ref()
        .map(|i| banner_rect(i, out_w, out_h).1)
        .unwrap_or(0)
        .min(out_h.saturating_sub(1));
    let fh = cfg
        .footer
        .as_ref()
        .map(|i| banner_rect(i, out_w, out_h).1)
        .unwrap_or(0)
        .min(out_h.saturating_sub(hh).saturating_sub(1));
    (0, hh, out_w.max(1), (out_h - hh - fh).max(1))
}

/// Blit a banner at the top (`top=true`) or bottom edge of `dst`.
/// Scaled nearest-neighbor; per-pixel alpha = image alpha × opacity.
/// Pixels outside the resolved rect are left untouched (the banner
/// band's letterbox stays whatever the compositor wrote — normally
/// black or the screen frame for Overlay layout).
pub fn draw_banner(dst: &mut [u8], dst_w: u32, dst_h: u32, img: &BrandingImage, top: bool) {
    if img.w == 0 || img.h == 0 || dst_w == 0 || dst_h == 0 {
        return;
    }
    if img.bgra.len() < (img.w * img.h * 4) as usize || dst.len() < (dst_w * dst_h * 4) as usize {
        return;
    }
    let (rw, rh) = banner_rect(img, dst_w, dst_h);
    if rw == 0 || rh == 0 {
        return;
    }
    let rx = match img.h_align {
        HAlign::Left => 0,
        HAlign::Center => dst_w.saturating_sub(rw) / 2,
        HAlign::Right => dst_w.saturating_sub(rw),
    };
    let ry = if top { 0 } else { dst_h.saturating_sub(rh) };
    let op = img.opacity_pct.min(100) as u64;
    let ds = dst_w as usize * 4;
    for dy in 0..rh {
        let sy = (dy as u64 * img.h as u64 / rh as u64).min(img.h as u64 - 1) as usize;
        let srow = sy * img.w as usize * 4;
        let drow = (ry + dy) as usize * ds;
        for dx in 0..rw {
            let sx = (dx as u64 * img.w as u64 / rw as u64).min(img.w as u64 - 1) as usize;
            let s = srow + sx * 4;
            let a = (img.bgra[s + 3] as u64 * op + 50) / 100; // rounded %
            if a == 0 {
                continue;
            }
            let o = drow + (rx + dx) as usize * 4;
            if a >= 255 {
                dst[o] = img.bgra[s];
                dst[o + 1] = img.bgra[s + 1];
                dst[o + 2] = img.bgra[s + 2];
                dst[o + 3] = 255;
            } else {
                let inv = 255 - a;
                dst[o] = ((img.bgra[s] as u64 * a + dst[o] as u64 * inv + 127) / 255) as u8;
                dst[o + 1] =
                    ((img.bgra[s + 1] as u64 * a + dst[o + 1] as u64 * inv + 127) / 255) as u8;
                dst[o + 2] =
                    ((img.bgra[s + 2] as u64 * a + dst[o + 2] as u64 * inv + 127) / 255) as u8;
                dst[o + 3] = dst[o + 3].max(a as u8);
            }
        }
    }
}

/// Draw both banners of a branding config (header top, footer bottom).
/// No-op when `cfg` is None or both images are None.
pub fn draw_branding(dst: &mut [u8], dst_w: u32, dst_h: u32, cfg: &BrandingConfig) {
    if let Some(h) = &cfg.header {
        draw_banner(dst, dst_w, dst_h, h, true);
    }
    if let Some(f) = &cfg.footer {
        draw_banner(dst, dst_w, dst_h, f, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(w: u32, h: u32, px: [u8; 4]) -> BrandingImage {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for i in (0..bgra.len()).step_by(4) {
            bgra[i..i + 4].copy_from_slice(&px);
        }
        BrandingImage {
            bgra,
            w,
            h,
            opacity_pct: 100,
            height_override_px: None,
            keep_aspect: true,
            h_align: HAlign::Center,
        }
    }

    fn px_at(dst: &[u8], w: usize, x: usize, y: usize) -> [u8; 4] {
        let o = (y * w + x) * 4;
        [dst[o], dst[o + 1], dst[o + 2], dst[o + 3]]
    }

    #[test]
    fn reserve_space_band_math() {
        // Header 2:1, footer 4:1 on a 100x100 canvas.
        let cfg = BrandingConfig {
            header: Some(img(200, 100, [0, 0, 0, 255])), // → 100w x 50h
            footer: Some(img(400, 100, [0, 0, 0, 255])), // → 100w x 25h
            layout: BrandingLayout::ReserveSpace,
        };
        assert_eq!(content_band(100, 100, &cfg), (0, 50, 100, 25));
        // No header → band starts at 0.
        let cfg2 = BrandingConfig {
            header: None,
            footer: cfg.footer.clone(),
            layout: BrandingLayout::ReserveSpace,
        };
        assert_eq!(content_band(100, 100, &cfg2), (0, 0, 100, 75));
    }

    #[test]
    fn band_never_zero_height() {
        let huge = img(100, 100, [0, 0, 0, 255]); // 100x100 on 100w → 50h (clamped)
        let cfg = BrandingConfig {
            header: Some(huge.clone()),
            footer: Some(huge),
            layout: BrandingLayout::ReserveSpace,
        };
        let (_, _, _, bh) = content_band(100, 100, &cfg);
        assert!(bh >= 1);
    }

    #[test]
    fn draw_top_and_bottom_and_opacity() {
        // 8x8 canvas; 2x1 opaque red header, 2x1 blue footer @50%.
        let mut dst = vec![0u8; 8 * 8 * 4];
        draw_banner(&mut dst, 8, 8, &img(2, 1, [0, 0, 200, 255]), true);
        assert_eq!(px_at(&dst, 8, 0, 0), [0, 0, 200, 255]);
        assert_eq!(px_at(&dst, 8, 0, 1), [0, 0, 200, 255]); // 8w x 4h scaled
        assert_eq!(px_at(&dst, 8, 4, 6), [0, 0, 0, 0]); // below band
        let mut f = img(2, 1, [200, 0, 0, 255]);
        f.opacity_pct = 50;
        draw_banner(&mut dst, 8, 8, &f, false);
        // Footer band = last 4 rows; ~50% blend over black.
        let p = px_at(&dst, 8, 0, 7);
        assert!((95..=105).contains(&p[0]), "footer alpha blend {p:?}");
    }

    #[test]
    fn height_override_aligns() {
        // 4x1 image, override h=2 keep_aspect → w=8 centered on 16w → x=4.
        let mut im = img(4, 1, [9, 9, 9, 255]);
        im.height_override_px = Some(2);
        let mut dst = vec![0u8; 16 * 4 * 4];
        draw_banner(&mut dst, 16, 4, &im, true);
        assert_eq!(px_at(&dst, 16, 0, 0), [0, 0, 0, 0]); // left of banner
        assert_eq!(px_at(&dst, 16, 5, 0), [9, 9, 9, 255]); // banner
        im.h_align = HAlign::Right;
        let mut dst = vec![0u8; 16 * 4 * 4];
        draw_banner(&mut dst, 16, 4, &im, true);
        assert_eq!(px_at(&dst, 16, 15, 0), [9, 9, 9, 255]);
        assert_eq!(px_at(&dst, 16, 7, 0), [0, 0, 0, 0]);
    }
}
