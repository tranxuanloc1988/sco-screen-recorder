//! Camera overlay: shapes, positioning and styled CPU blit.
//!
//! One implementation serves BOTH the recording compositor
//! (`draw_overlay_ex` in the encoder pipeline) and the GUI preview —
//! the pure helpers (`center_crop_square`, `fit_rect`, `resolve`) are
//! shared so the preview draws exactly what the encoder writes.
//!
//! Mask model: for a resolved overlay rect of `w`×`h` the shape mask
//! caches two `w*h` u8 LUTs — `alpha` (coverage, 0 = fully outside,
//! 255 = fully inside, ~1px antialiased edge) and `border` (255 where
//! the border ring shows). Both are rebuilt ONLY when the mask key
//! (dims + shape + radius + border) changes — zero per-frame
//! allocation in the hot loop (`OverlayMaskCache` is reused).

/// PiP shape. `Circle`/`Square`/`RoundedSquare` always force a 1:1
/// overlay and center-CROP the source (never stretch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraShape {
    Rectangle,
    RoundedRectangle,
    Circle,
    Square,
    RoundedSquare,
}

impl CameraShape {
    pub const ALL: [CameraShape; 5] = [
        CameraShape::Rectangle,
        CameraShape::RoundedRectangle,
        CameraShape::Circle,
        CameraShape::Square,
        CameraShape::RoundedSquare,
    ];
    /// 1:1 shapes center-crop the source to a square.
    pub fn is_square(self) -> bool {
        matches!(
            self,
            CameraShape::Circle | CameraShape::Square | CameraShape::RoundedSquare
        )
    }
    pub fn name(self) -> &'static str {
        match self {
            CameraShape::Rectangle => "rect",
            CameraShape::RoundedRectangle => "roundrect",
            CameraShape::Circle => "circle",
            CameraShape::Square => "square",
            CameraShape::RoundedSquare => "roundsquare",
        }
    }
    pub fn from_name(s: &str) -> Option<CameraShape> {
        Some(match s.to_ascii_lowercase().as_str() {
            "rect" | "rectangle" => CameraShape::Rectangle,
            "roundrect" | "rounded" | "round-rect" | "roundedrect" | "rounded-rectangle" => {
                CameraShape::RoundedRectangle
            }
            "circle" => CameraShape::Circle,
            "square" => CameraShape::Square,
            "roundsquare" | "round-square" | "roundedsquare" | "rounded-square" => {
                CameraShape::RoundedSquare
            }
            _ => return None,
        })
    }
}

/// Anchor inside the output frame, or a free rect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraPosition {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
    Custom,
}

impl CameraPosition {
    /// 3x3 grid order (row-major).
    pub const GRID: [CameraPosition; 9] = [
        CameraPosition::TopLeft,
        CameraPosition::TopCenter,
        CameraPosition::TopRight,
        CameraPosition::MiddleLeft,
        CameraPosition::Center,
        CameraPosition::MiddleRight,
        CameraPosition::BottomLeft,
        CameraPosition::BottomCenter,
        CameraPosition::BottomRight,
    ];
    pub fn name(self) -> &'static str {
        match self {
            CameraPosition::TopLeft => "tl",
            CameraPosition::TopCenter => "tc",
            CameraPosition::TopRight => "tr",
            CameraPosition::MiddleLeft => "ml",
            CameraPosition::Center => "c",
            CameraPosition::MiddleRight => "mr",
            CameraPosition::BottomLeft => "bl",
            CameraPosition::BottomCenter => "bc",
            CameraPosition::BottomRight => "br",
            CameraPosition::Custom => "custom",
        }
    }
    /// Grid index 0..8, or 9 for Custom.
    pub fn grid_index(self) -> usize {
        Self::GRID.iter().position(|p| *p == self).unwrap_or(9)
    }
    pub fn from_name(s: &str) -> Option<CameraPosition> {
        Some(
            match s.to_ascii_lowercase().replace(['-', '_'], "").as_str() {
                "tl" | "topleft" => CameraPosition::TopLeft,
                "tc" | "topcenter" | "top" => CameraPosition::TopCenter,
                "tr" | "topright" => CameraPosition::TopRight,
                "ml" | "middleleft" | "left" => CameraPosition::MiddleLeft,
                "c" | "center" | "middle" => CameraPosition::Center,
                "mr" | "middleright" | "right" => CameraPosition::MiddleRight,
                "bl" | "bottomleft" => CameraPosition::BottomLeft,
                "bc" | "bottomcenter" | "bottom" => CameraPosition::BottomCenter,
                "br" | "bottomright" => CameraPosition::BottomRight,
                "custom" => CameraPosition::Custom,
                _ => return None,
            },
        )
    }
}

/// Full overlay appearance + placement contract shared by the
/// recording session (`SessionConfig.camera_overlay`) and the GUI
/// preview. All pixel units are OUTPUT pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraOverlayConfig {
    pub shape: CameraShape,
    pub position: CameraPosition,
    /// Overlay width as % of output width (typ. 10..=50).
    pub size_pct: u32,
    /// Free rect (x,y,w,h) in output px — used when
    /// `position == Custom`. None = preset default.
    pub custom: Option<(u32, u32, u32, u32)>,
    /// true = box height follows the camera aspect and the source is
    /// aspect-fit inside the box (never distorted); false = box takes
    /// the output aspect and the source is stretched to fill it.
    /// 1:1 shapes ignore this (always center-crop to the square).
    pub aspect_lock: bool,
    /// Distance from the output edge for preset anchors, output px.
    pub margin: u32,
    /// Corner radius in output px (Rounded* shapes; clamped to half
    /// the smaller overlay side at mask build).
    pub corner_radius: u32,
    /// Border ring ON/OFF. The ring is drawn INSIDE the shape edge.
    pub border: bool,
    /// Border color, R,G,B.
    pub border_rgb: [u8; 3],
    /// Border ring thickness in output px.
    pub border_width: u32,
    /// Horizontal flip of the camera image.
    pub mirror: bool,
}

impl Default for CameraOverlayConfig {
    fn default() -> Self {
        Self {
            shape: CameraShape::Rectangle,
            position: CameraPosition::BottomRight,
            size_pct: 25,
            custom: None,
            aspect_lock: true,
            margin: 16,
            corner_radius: 0,
            border: false,
            border_rgb: [255, 255, 255],
            border_width: 3,
            mirror: false,
        }
    }
}

/// Resolved draw-time style — everything `draw_overlay_ex` needs on
/// top of the resolved rect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayStyle {
    pub shape: CameraShape,
    pub aspect_lock: bool,
    pub corner_radius: u32,
    pub border: bool,
    pub border_rgb: [u8; 3],
    pub border_width: u32,
    pub mirror: bool,
}

impl CameraOverlayConfig {
    pub fn style(&self) -> OverlayStyle {
        OverlayStyle {
            shape: self.shape,
            aspect_lock: self.aspect_lock,
            corner_radius: self.corner_radius,
            border: self.border,
            border_rgb: self.border_rgb,
            border_width: self.border_width,
            mirror: self.mirror,
        }
    }

    /// (w,h) box to request from the camera decoder — a guess only
    /// (real cam dims are unknown pre-init); the MF video processor
    /// rescales toward it.
    pub fn request_size(&self, out_w: u32, out_h: u32) -> (u32, u32) {
        let r = self.resolve(out_w, out_h, 4, 3);
        (r.2, r.3)
    }

    /// Resolve the overlay rect in OUTPUT pixels.
    /// `src_w`,`src_h` = camera frame dims (needed for aspect-locked
    /// height); pass (4,3) when unknown. The result is clamped inside
    /// `0..out` and forced 1:1 for square shapes.
    pub fn resolve(&self, out_w: u32, out_h: u32, src_w: u32, src_h: u32) -> (u32, u32, u32, u32) {
        let square = self.shape.is_square();
        // Custom without a rect falls back to the bottom-right preset.
        let pos = if self.position == CameraPosition::Custom && self.custom.is_none() {
            CameraPosition::BottomRight
        } else {
            self.position
        };
        let mut rect = if pos == CameraPosition::Custom {
            self.custom.unwrap()
        } else {
            // Box width from size_pct; height per aspect rule.
            let w = ((out_w as u64 * self.size_pct.clamp(1, 100) as u64) / 100)
                .clamp(8, out_w.max(8) as u64) as u32;
            let h = if square {
                w
            } else if self.aspect_lock && src_w > 0 && src_h > 0 {
                ((w as u64 * src_h as u64) / src_w as u64).max(1) as u32
            } else {
                ((w as u64 * out_h as u64) / out_w.max(1) as u64).max(1) as u32
            };
            let m = self.margin;
            let w = w.min(out_w.saturating_sub(2 * m).max(1));
            let h = h.min(out_h.saturating_sub(2 * m).max(1));
            let x = match pos {
                CameraPosition::TopLeft
                | CameraPosition::MiddleLeft
                | CameraPosition::BottomLeft => m,
                CameraPosition::TopCenter
                | CameraPosition::Center
                | CameraPosition::BottomCenter => out_w.saturating_sub(w) / 2,
                CameraPosition::TopRight
                | CameraPosition::MiddleRight
                | CameraPosition::BottomRight => out_w.saturating_sub(w + m),
                CameraPosition::Custom => unreachable!(),
            };
            let y = match pos {
                CameraPosition::TopLeft | CameraPosition::TopCenter | CameraPosition::TopRight => m,
                CameraPosition::MiddleLeft
                | CameraPosition::Center
                | CameraPosition::MiddleRight => out_h.saturating_sub(h) / 2,
                CameraPosition::BottomLeft
                | CameraPosition::BottomCenter
                | CameraPosition::BottomRight => out_h.saturating_sub(h + m),
                CameraPosition::Custom => unreachable!(),
            };
            (x, y, w, h)
        };
        // 1:1 shapes: force a square box (never stretch).
        if square && rect.2 != rect.3 {
            let s = rect.2.min(rect.3).max(1);
            rect.2 = s;
            rect.3 = s;
        }
        // Clamp inside the output frame.
        rect.2 = rect.2.clamp(1, out_w.max(1));
        rect.3 = rect.3.clamp(1, out_h.max(1));
        rect.0 = rect.0.min(out_w.saturating_sub(rect.2));
        rect.1 = rect.1.min(out_h.saturating_sub(rect.3));
        rect
    }

    /// One-line diagnostic for the session report.
    pub fn describe(&self) -> String {
        let mut s = format!(
            "{}@{} {}% lock={} margin={}px radius={}px",
            self.shape.name(),
            self.position.name(),
            self.size_pct,
            self.aspect_lock,
            self.margin,
            self.corner_radius
        );
        if self.position == CameraPosition::Custom {
            if let Some((x, y, w, h)) = self.custom {
                s.push_str(&format!(" custom={x},{y},{w}x{h}"));
            }
        }
        if self.border {
            s.push_str(&format!(
                " border={}px#{:02x}{:02x}{:02x}",
                self.border_width, self.border_rgb[0], self.border_rgb[1], self.border_rgb[2]
            ));
        }
        if self.mirror {
            s.push_str(" mirror");
        }
        s
    }
}

/// Largest centered square inside `w`×`h` — the 1:1 crop region, in
/// source pixels: returns (x, y, side).
pub fn center_crop_square(w: u32, h: u32) -> (u32, u32, u32) {
    let side = w.min(h);
    ((w - side) / 2, (h - side) / 2, side.max(1))
}

/// Aspect-fit `src` inside `rect`, centered — the image region the
/// fit mode draws (letterbox margins stay transparent).
pub fn fit_rect(rect: (u32, u32, u32, u32), src_w: u32, src_h: u32) -> (u32, u32, u32, u32) {
    let (rx, ry, rw, rh) = rect;
    if src_w == 0 || src_h == 0 {
        return (rx, ry, rw.min(1), rh.min(1));
    }
    let scale = (rw as f64 / src_w as f64).min(rh as f64 / src_h as f64);
    let fw = ((src_w as f64 * scale).round() as u32).max(1).min(rw);
    let fh = ((src_h as f64 * scale).round() as u32).max(1).min(rh);
    (rx + (rw - fw) / 2, ry + (rh - fh) / 2, fw, fh)
}

/// Signed INSIDE distance (pixels) to the shape edge — positive
/// inside, negative outside. Pixel-center sampling: `px`,`py` are the
/// pixel center coordinates inside a `w`×`h` rect.
fn inside_dist(shape: CameraShape, px: f32, py: f32, w: u32, h: u32, radius: f32) -> f32 {
    let (wf, hf) = (w as f32, h as f32);
    match shape {
        CameraShape::Rectangle | CameraShape::Square => px.min(wf - px).min(py).min(hf - py),
        CameraShape::Circle => {
            let r = wf.min(hf) / 2.0;
            let dx = px - wf / 2.0;
            let dy = py - hf / 2.0;
            r - (dx * dx + dy * dy).sqrt()
        }
        CameraShape::RoundedRectangle | CameraShape::RoundedSquare => {
            let r = radius.clamp(0.0, wf.min(hf) / 2.0);
            let (hx, hy) = (wf / 2.0, hf / 2.0);
            let qx = (px - hx).abs() - (hx - r);
            let qy = (py - hy).abs() - (hy - r);
            let (ox, oy) = (qx.max(0.0), qy.max(0.0));
            let sdf = (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r;
            -sdf
        }
    }
}

/// Key identifying a built mask — rebuild only when any field
/// changes (w, h, shape, corner_radius, border_width, border_on).
#[derive(Clone, Copy, PartialEq, Eq)]
struct MaskKey {
    w: u32,
    h: u32,
    shape: u8,
    radius: u32,
    border_w: u32,
    border_on: bool,
}

/// Reusable mask LUTs for `draw_overlay_ex`. Allocate once per
/// pipeline; the LUTs are (re)built ONLY on a key change, so the
/// per-frame overlay does zero allocation.
#[derive(Default)]
pub struct OverlayMaskCache {
    key: Option<MaskKey>,
    /// Per-pixel coverage 0..=255 (0 = outside the shape).
    pub(crate) alpha: Vec<u8>,
    /// 255 where the border ring draws (inside edge band).
    pub(crate) border: Vec<u8>,
}

impl OverlayMaskCache {
    fn ensure(
        &mut self,
        w: u32,
        h: u32,
        shape: CameraShape,
        radius: u32,
        border_on: bool,
        border_w: u32,
    ) {
        let key = MaskKey {
            w,
            h,
            shape: shape as u8,
            radius,
            border_w,
            border_on,
        };
        if self.key == Some(key) {
            return;
        }
        let n = (w as usize) * (h as usize);
        self.alpha.clear();
        self.alpha.resize(n, 0);
        self.border.clear();
        self.border.resize(n, 0);
        let bw = border_w as f32;
        for py in 0..h {
            for px in 0..w {
                let d = inside_dist(shape, px as f32 + 0.5, py as f32 + 0.5, w, h, radius as f32);
                let i = (py * w + px) as usize;
                self.alpha[i] = ((d + 0.5).clamp(0.0, 1.0) * 255.0) as u8;
                if border_on && self.alpha[i] > 0 && d < bw {
                    self.border[i] = 255;
                }
            }
        }
        self.key = Some(key);
    }
}

type Rect4 = (u32, u32, u32, u32);

/// Draw `src` (top-down BGRA, `src_w`×`src_h`) into `rect` of the
/// output frame `dst` (BGRA, `dst_w`×`dst_h`) honoring `style`:
/// shape mask (transparent outside — never black corners), 1:1
/// center-crop for square shapes, aspect-fit or stretch fill for
/// rectangles, corner radius, border ring and mirror flip.
///
/// `cache` carries the shape/border LUTs across frames — rebuilt only
/// when geometry changes. Pixels under the mask but outside the
/// aspect-fit image region keep the scene (transparent letterbox).
#[allow(clippy::too_many_arguments)] // mirrors the draw_overlay shape
pub fn draw_overlay_ex(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    src: &[u8],
    src_w: u32,
    src_h: u32,
    rect: (u32, u32, u32, u32),
    style: &OverlayStyle,
    cache: &mut OverlayMaskCache,
) {
    let (rx, ry, rw, rh) = rect;
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 || rw == 0 || rh == 0 {
        return;
    }
    if src.len() < (src_w * src_h * 4) as usize || dst.len() < (dst_w * dst_h * 4) as usize {
        return;
    }
    cache.ensure(
        rw,
        rh,
        style.shape,
        style.corner_radius,
        style.border,
        style.border_width.max(1),
    );
    // Source → image-region mapping. `img` = the sub-rect of the
    // overlay box the source actually covers; `crop` = the source
    // sub-rect sampled into it.
    let (img, crop): (Rect4, Rect4) = if style.shape.is_square() {
        let (cx, cy, side) = center_crop_square(src_w, src_h);
        ((rx, ry, rw, rh), (cx, cy, side, side))
    } else if style.aspect_lock {
        (fit_rect(rect, src_w, src_h), (0, 0, src_w, src_h))
    } else {
        ((rx, ry, rw, rh), (0, 0, src_w, src_h))
    };
    let (ix, iy, iw, ih) = img;
    let (cx, cy, cw, ch) = crop;
    let x0 = rx.min(dst_w);
    let y0 = ry.min(dst_h);
    let x1 = rx.saturating_add(rw).min(dst_w);
    let y1 = ry.saturating_add(rh).min(dst_h);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let (ss, ds) = (src_w as usize * 4, dst_w as usize * 4);
    let (br, bg, bb) = (
        style.border_rgb[0],
        style.border_rgb[1],
        style.border_rgb[2],
    );
    for dy in y0..y1 {
        let mrow = ((dy - ry) * rw) as usize;
        let drow = dy as usize * ds;
        // Source row is constant per dst row (nearest-neighbor map).
        let in_y = dy >= iy && dy < iy.saturating_add(ih);
        let sy = if in_y {
            (cy + ((dy - iy) as u64 * ch as u64 / ih as u64) as u32).min(src_h.saturating_sub(1))
        } else {
            0 // unused
        };
        let srow = sy as usize * ss;
        for dx in x0..x1 {
            let mi = mrow + (dx - rx) as usize;
            let a = cache.alpha[mi] as u32;
            if a == 0 {
                continue;
            }
            let o = drow + dx as usize * 4;
            let (px_b, px_g, px_r) = if cache.border[mi] != 0 {
                (bb, bg, br)
            } else {
                if !(in_y && dx >= ix && dx < ix.saturating_add(iw)) {
                    continue; // transparent letterbox inside the shape
                }
                let mut sx = if iw > 1 {
                    (cx + ((dx - ix) as u64 * cw as u64 / iw as u64) as u32)
                        .min(cx + cw.saturating_sub(1))
                } else {
                    cx
                };
                if style.mirror {
                    sx = cx + cw.saturating_sub(1).saturating_sub(sx - cx);
                }
                let s = srow + sx.min(src_w.saturating_sub(1)) as usize * 4;
                (src[s], src[s + 1], src[s + 2])
            };
            if a >= 255 {
                dst[o] = px_b;
                dst[o + 1] = px_g;
                dst[o + 2] = px_r;
                dst[o + 3] = 255;
            } else {
                let inv = 255 - a;
                dst[o] = ((px_b as u32 * a + dst[o] as u32 * inv + 127) / 255) as u8;
                dst[o + 1] = ((px_g as u32 * a + dst[o + 1] as u32 * inv + 127) / 255) as u8;
                dst[o + 2] = ((px_r as u32 * a + dst[o + 2] as u32 * inv + 127) / 255) as u8;
                dst[o + 3] = dst[o + 3].max(a as u8);
            }
        }
    }
}
