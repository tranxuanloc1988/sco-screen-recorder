//! GUI/UX modernization Phase 1 — the SCO design system.
//!
//! Owner-approved design tokens (light primary; the dark palette is the
//! same token set re-anchored on the gray-900 ramp). All widgets keep
//! visibly distinct normal/hover/pressed/focused/selected/disabled
//! states — the button helpers below tweak `visuals.widgets` inside a
//! scoped Ui so egui keeps painting real state transitions (a plain
//! `Button::fill()` would suppress the hover/pressed feedback).

use eframe::egui;
use egui::style::WidgetVisuals;
use egui::{Color32, CornerRadius, FontId, Margin, Stroke, TextStyle, Vec2};

// ------------------------------------------------------------------
// Color tokens — light palette (owner spec)
// ------------------------------------------------------------------
pub const PRIMARY: Color32 = Color32::from_rgb(0x00, 0x78, 0xD4);
pub const PRIMARY_HOVER: Color32 = Color32::from_rgb(0x10, 0x6E, 0xBE);
pub const PRIMARY_PRESSED: Color32 = Color32::from_rgb(0x00, 0x5A, 0x9E);
/// Light primary wash — selected rows, hovered control fills.
pub const PRIMARY_TINT: Color32 = Color32::from_rgb(0xE5, 0xF1, 0xFB);
/// Deeper tint for the pressed state of generic widgets.
pub const PRIMARY_TINT_PRESSED: Color32 = Color32::from_rgb(0xD0, 0xE7, 0xF8);
pub const DANGER: Color32 = Color32::from_rgb(0xDC, 0x26, 0x26);
pub const DANGER_HOVER: Color32 = Color32::from_rgb(0xB9, 0x1C, 0x1C);
pub const DANGER_PRESSED: Color32 = Color32::from_rgb(0x99, 0x1B, 0x1B);
pub const SUCCESS: Color32 = Color32::from_rgb(0x16, 0xA3, 0x4A);
pub const WARNING: Color32 = Color32::from_rgb(0xD9, 0x77, 0x06);
pub const BG: Color32 = Color32::from_rgb(0xF3, 0xF4, 0xF6);
pub const SURFACE: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
pub const BORDER: Color32 = Color32::from_rgb(0xD1, 0xD5, 0xDB);
pub const TEXT: Color32 = Color32::from_rgb(0x1F, 0x29, 0x37);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(0x6B, 0x72, 0x80);
pub const DISABLED_BG: Color32 = Color32::from_rgb(0xE5, 0xE7, 0xEB);

// ------------------------------------------------------------------
// Color tokens — dark palette (approximations of the same ramp)
// ------------------------------------------------------------------
pub const DARK_BG: Color32 = Color32::from_rgb(0x11, 0x18, 0x27);
pub const DARK_SURFACE: Color32 = Color32::from_rgb(0x1F, 0x29, 0x37);
/// Inset areas (text edits, scroll tracks) — darker than the bg.
pub const DARK_INSET: Color32 = Color32::from_rgb(0x0B, 0x11, 0x1F);
pub const DARK_BORDER: Color32 = Color32::from_rgb(0x4B, 0x55, 0x63);
pub const DARK_TEXT: Color32 = Color32::from_rgb(0xF9, 0xFA, 0xFB);
pub const DARK_TEXT_SECONDARY: Color32 = Color32::from_rgb(0x9C, 0xA3, 0xAF);
pub const DARK_DISABLED_BG: Color32 = Color32::from_rgb(0x37, 0x41, 0x51);
/// Selected/hover wash on dark surfaces.
pub const DARK_PRIMARY_TINT: Color32 = Color32::from_rgb(0x1E, 0x3A, 0x5F);
pub const DARK_TINT_PRESSED: Color32 = Color32::from_rgb(0x28, 0x45, 0x70);

// ------------------------------------------------------------------
// Size tokens
// ------------------------------------------------------------------
pub const FONT_BODY: f32 = 14.0;
pub const FONT_SMALL: f32 = 12.5;
pub const FONT_SECTION: f32 = 16.0;
pub const FONT_TITLE: f32 = 21.0; // 20-22 spec
pub const BUTTON_H: f32 = 38.0; // 36-40 spec
pub const INPUT_H: f32 = 36.0;
pub const CHECKBOX_SIZE: f32 = 20.0; // 18-20 spec
pub const RADIUS: u8 = 7; // 6-8 spec
pub const FIELD_GAP: f32 = 12.0;
pub const GROUP_PAD: i8 = 16;
pub const SIDEBAR_W: f32 = 160.0;
pub const FOOTER_H: f32 = 56.0;
/// Sidebar nav row height.
pub const NAV_ROW_H: f32 = 32.0;

// ------------------------------------------------------------------
// Theme preference — persisted as a name string in GuiSettings
// ------------------------------------------------------------------
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Theme {
    Light,
    Dark,
    /// Follow the OS theme (`ctx.system_theme()`); falls back to Light
    /// when the OS doesn't report one.
    #[default]
    System,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::System, Theme::Light, Theme::Dark];

    pub fn name(self) -> &'static str {
        match self {
            Theme::Light => "light",
            Theme::Dark => "dark",
            Theme::System => "system",
        }
    }

    pub fn from_name(s: &str) -> Theme {
        match s {
            "light" => Theme::Light,
            "dark" => Theme::Dark,
            _ => Theme::System,
        }
    }

    /// i18n key for the picker label.
    pub fn i18n_key(self) -> &'static str {
        match self {
            Theme::Light => "theme_light",
            Theme::Dark => "theme_dark",
            Theme::System => "theme_system",
        }
    }

    fn preference(self) -> egui::ThemePreference {
        match self {
            Theme::Light => egui::ThemePreference::Light,
            Theme::Dark => egui::ThemePreference::Dark,
            Theme::System => egui::ThemePreference::System,
        }
    }
}

/// One WidgetVisuals recipe — all fields explicit so a state can never
/// accidentally inherit a mismatched fill/stroke pair.
fn wv(bg: Color32, stroke_col: Color32, fg: Color32) -> WidgetVisuals {
    WidgetVisuals {
        bg_fill: bg,
        weak_bg_fill: bg,
        bg_stroke: Stroke::new(1.0f32, stroke_col),
        corner_radius: CornerRadius::same(RADIUS),
        fg_stroke: Stroke::new(1.0f32, fg),
        expansion: 0.0,
    }
}

fn light_visuals() -> egui::Visuals {
    let mut v = egui::Visuals::light();
    v.dark_mode = false;
    v.panel_fill = BG;
    v.window_fill = SURFACE;
    v.window_corner_radius = CornerRadius::same(8);
    v.window_stroke = Stroke::new(1.0f32, BORDER);
    v.menu_corner_radius = CornerRadius::same(6);
    v.faint_bg_color = DISABLED_BG;
    v.extreme_bg_color = SURFACE;
    v.code_bg_color = DISABLED_BG;
    v.hyperlink_color = PRIMARY;
    v.warn_fg_color = WARNING;
    v.error_fg_color = DANGER;
    v.selection.bg_fill = PRIMARY_TINT;
    v.selection.stroke = Stroke::new(1.0f32, TEXT);
    v.weak_text_color = Some(TEXT_SECONDARY);
    v.widgets.noninteractive = wv(SURFACE, BORDER, TEXT);
    v.widgets.inactive = wv(SURFACE, BORDER, TEXT);
    v.widgets.hovered = wv(PRIMARY_TINT, PRIMARY, TEXT);
    v.widgets.active = wv(PRIMARY_TINT_PRESSED, PRIMARY_PRESSED, TEXT);
    v.widgets.open = wv(SURFACE, PRIMARY, TEXT);
    v
}

fn dark_visuals() -> egui::Visuals {
    let mut v = egui::Visuals::dark();
    v.dark_mode = true;
    v.panel_fill = DARK_BG;
    v.window_fill = DARK_SURFACE;
    v.window_corner_radius = CornerRadius::same(8);
    v.window_stroke = Stroke::new(1.0f32, DARK_BORDER);
    v.menu_corner_radius = CornerRadius::same(6);
    v.faint_bg_color = DARK_DISABLED_BG;
    v.extreme_bg_color = DARK_INSET;
    v.code_bg_color = DARK_INSET;
    v.hyperlink_color = PRIMARY_HOVER;
    v.warn_fg_color = WARNING;
    v.error_fg_color = DANGER;
    v.selection.bg_fill = DARK_PRIMARY_TINT;
    v.selection.stroke = Stroke::new(1.0f32, DARK_TEXT);
    v.weak_text_color = Some(DARK_TEXT_SECONDARY);
    v.widgets.noninteractive = wv(DARK_SURFACE, DARK_BORDER, DARK_TEXT);
    v.widgets.inactive = wv(DARK_SURFACE, DARK_BORDER, DARK_TEXT);
    v.widgets.hovered = wv(DARK_PRIMARY_TINT, PRIMARY_HOVER, DARK_TEXT);
    v.widgets.active = wv(DARK_TINT_PRESSED, PRIMARY, DARK_TEXT);
    v.widgets.open = wv(DARK_SURFACE, PRIMARY_HOVER, DARK_TEXT);
    v
}

/// Apply the design system. Installs the token-tuned visuals into BOTH
/// style slots and points `ThemePreference` at the requested mode, so
/// `System` tracks the OS live (winit feeds `ctx.system_theme()`).
/// Cheap enough to call every frame.
pub fn apply(ctx: &egui::Context, pref: Theme) {
    ctx.set_theme(pref.preference());
    ctx.set_visuals_of(egui::Theme::Light, light_visuals());
    ctx.set_visuals_of(egui::Theme::Dark, dark_visuals());
    ctx.all_styles_mut(|style| {
        let sp = &mut style.spacing;
        sp.item_spacing = Vec2::new(FIELD_GAP, 8.0);
        sp.button_padding = Vec2::new(14.0, 8.0);
        sp.interact_size = Vec2::new(20.0, 28.0);
        sp.icon_width = CHECKBOX_SIZE;
        sp.icon_width_inner = CHECKBOX_SIZE * 0.6;
        sp.icon_spacing = 8.0;
        sp.window_margin = Margin::same(GROUP_PAD);
        sp.menu_margin = Margin::same(10);
        sp.slider_width = 170.0;
        sp.slider_rail_height = 4.0;
        sp.text_edit_width = 260.0;
        sp.combo_width = 220.0;
        let ts = &mut style.text_styles;
        ts.insert(TextStyle::Body, FontId::proportional(FONT_BODY));
        ts.insert(TextStyle::Button, FontId::proportional(FONT_BODY));
        ts.insert(TextStyle::Heading, FontId::proportional(FONT_TITLE));
        ts.insert(TextStyle::Small, FontId::proportional(FONT_SMALL));
        ts.insert(TextStyle::Monospace, FontId::monospace(13.0));
    });
}

/// Build the font table around Segoe UI bytes (pure — testable
/// without a GUI context or the OS font dir).
///
/// - Proportional: Segoe UI FIRST — all body/label/button/heading
///   text uses it (TextStyle::Heading maps to a proportional FontId
///   in `apply`, so headings inherit the Vietnamese-capable font;
///   egui's FontFamily has no Heading variant — the old "heading
///   falls back to egui default" bug was actually Monospace text).
/// - Monospace: Segoe UI appended at the END — digits/ascii keep the
///   bundled mono font's metrics and alignment for timers, while
///   Vietnamese codepoints the bundled mono font lacks fall through
///   the family list and resolve via Segoe UI instead of tofu.
fn defs_with_segoe(bytes: Vec<u8>) -> egui::FontDefinitions {
    let mut defs = egui::FontDefinitions::default();
    defs.font_data
        .insert("segoe_ui".into(), egui::FontData::from_owned(bytes).into());
    defs.families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "segoe_ui".into());
    defs.families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .push("segoe_ui".into());
    defs
}

/// Preferred UI font per spec: Segoe UI, loaded from the OS Fonts
/// folder (it's not a bundled font). Missing file → egui's default
/// fonts, no panic.
pub fn install_fonts(ctx: &egui::Context) {
    let Some(fonts_dir) = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .map(|d| d.join("Fonts"))
    else {
        return;
    };
    let Ok(bytes) = std::fs::read(fonts_dir.join("segoeui.ttf")) else {
        return;
    };
    ctx.set_fonts(defs_with_segoe(bytes));
}

// ------------------------------------------------------------------
// Themed buttons — scoped widget-visual overrides so the REAL
// hover/pressed/focus states render (see module doc).
// ------------------------------------------------------------------

/// (inactive, hovered, pressed) fill + border per state.
struct ButtonColors {
    fill: [Color32; 3],
    stroke: [Option<Stroke>; 3],
    fg: Color32,
}

fn styled_button_min(
    ui: &mut egui::Ui,
    text: impl Into<egui::WidgetText>,
    c: &ButtonColors,
    min_w: f32,
    min_h: f32,
) -> egui::Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        let set = |wv: &mut WidgetVisuals, fill: Color32, stroke: Option<Stroke>| {
            wv.bg_fill = fill;
            wv.weak_bg_fill = fill;
            wv.bg_stroke = stroke.unwrap_or(Stroke::NONE);
            wv.fg_stroke.color = c.fg;
            wv.corner_radius = CornerRadius::same(RADIUS);
        };
        set(&mut w.inactive, c.fill[0], c.stroke[0]);
        set(&mut w.hovered, c.fill[1], c.stroke[1].or(c.stroke[0]));
        set(&mut w.active, c.fill[2], c.stroke[2].or(c.stroke[0]));
        ui.add(egui::Button::new(text).min_size(Vec2::new(min_w, min_h)))
    })
    .inner
}

fn styled_button(
    ui: &mut egui::Ui,
    text: impl Into<egui::WidgetText>,
    c: &ButtonColors,
    min_w: f32,
) -> egui::Response {
    styled_button_min(ui, text, c, min_w, BUTTON_H)
}

/// Primary action — solid primary fill, white text.
pub fn primary_button(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) -> egui::Response {
    styled_button(
        ui,
        text,
        &ButtonColors {
            fill: [PRIMARY, PRIMARY_HOVER, PRIMARY_PRESSED],
            stroke: [None; 3],
            fg: Color32::WHITE,
        },
        96.0,
    )
}

/// Destructive/Stop action — solid danger fill, white text.
pub fn danger_button(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) -> egui::Response {
    styled_button(
        ui,
        text,
        &ButtonColors {
            fill: [DANGER, DANGER_HOVER, DANGER_PRESSED],
            stroke: [None; 3],
            fg: Color32::WHITE,
        },
        96.0,
    )
}

/// Secondary action — surface fill, border stroke, text-colored label.
/// Hover keeps the surface ramp but picks up the primary border.
pub fn secondary_button(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) -> egui::Response {
    let (surface, bg, border, text_c) = if ui.visuals().dark_mode {
        (DARK_SURFACE, DARK_BG, DARK_BORDER, DARK_TEXT)
    } else {
        (SURFACE, BG, BORDER, TEXT)
    };
    styled_button(
        ui,
        text,
        &ButtonColors {
            fill: [surface, bg, DISABLED_BG],
            stroke: [
                Some(Stroke::new(1.0f32, border)),
                Some(Stroke::new(1.0f32, PRIMARY)),
                Some(Stroke::new(1.0f32, PRIMARY_PRESSED)),
            ],
            fg: text_c,
        },
        80.0,
    )
}

// ------------------------------------------------------------------
// Floating toolbar (Phase 2) — the capsule is ALWAYS dark regardless
// of the app theme, so these recipes hardcode the dark ramp.
// ------------------------------------------------------------------

/// Toolbar chip height — compact capsule (~34pt outer: 24pt chip +
/// 2×5pt frame margin).
pub const TOOLBAR_BTN_H: f32 = 24.0;

/// Ghost chip on the dark capsule — transparent fill, thin border,
/// white text; tint fill on hover/press.
pub fn toolbar_button(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) -> egui::Response {
    styled_button_min(
        ui,
        text,
        &ButtonColors {
            fill: [Color32::TRANSPARENT, DARK_PRIMARY_TINT, DARK_TINT_PRESSED],
            stroke: [
                Some(Stroke::new(1.0f32, DARK_BORDER)),
                Some(Stroke::new(1.0f32, PRIMARY_HOVER)),
                Some(Stroke::new(1.0f32, PRIMARY)),
            ],
            fg: DARK_TEXT,
        },
        0.0,
        TOOLBAR_BTN_H,
    )
}

/// Solid danger chip — REC (idle start) and Dừng (live stop).
pub fn toolbar_danger_button(
    ui: &mut egui::Ui,
    text: impl Into<egui::WidgetText>,
) -> egui::Response {
    styled_button_min(
        ui,
        text,
        &ButtonColors {
            fill: [DANGER, DANGER_HOVER, DANGER_PRESSED],
            stroke: [None; 3],
            fg: Color32::WHITE,
        },
        0.0,
        TOOLBAR_BTN_H,
    )
}

/// Solid success chip — "Tiếp tục" (Resume) on the paused face.
pub fn toolbar_success_button(
    ui: &mut egui::Ui,
    text: impl Into<egui::WidgetText>,
) -> egui::Response {
    let hover = Color32::from_rgb(0x15, 0x80, 0x3D);
    let pressed = Color32::from_rgb(0x16, 0x65, 0x34);
    styled_button_min(
        ui,
        text,
        &ButtonColors {
            fill: [SUCCESS, hover, pressed],
            stroke: [None; 3],
            fg: Color32::WHITE,
        },
        0.0,
        TOOLBAR_BTN_H,
    )
}

/// Page title (20-22pt) for the top of a settings section.
pub fn page_title(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(egui::RichText::new(text.into()).size(FONT_TITLE).strong());
}

/// Section head (16pt) inside a page.
pub fn section_head(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(egui::RichText::new(text.into()).size(FONT_SECTION).strong());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_name_roundtrip() {
        for th in Theme::ALL {
            assert_eq!(Theme::from_name(th.name()), th);
        }
        assert_eq!(Theme::from_name(""), Theme::System);
        assert_eq!(Theme::from_name("blue"), Theme::System);
    }

    #[test]
    fn state_ramps_are_distinct() {
        // A single-color ramp would render hover/pressed invisible.
        assert_ne!(PRIMARY, PRIMARY_HOVER);
        assert_ne!(PRIMARY_HOVER, PRIMARY_PRESSED);
        assert_ne!(DANGER, DANGER_HOVER);
        assert_ne!(DANGER_HOVER, DANGER_PRESSED);
    }

    #[test]
    fn owner_tokens_exact() {
        assert_eq!(PRIMARY, Color32::from_rgb(0x00, 0x78, 0xD4));
        assert_eq!(DANGER, Color32::from_rgb(0xDC, 0x26, 0x26));
        assert_eq!(SUCCESS, Color32::from_rgb(0x16, 0xA3, 0x4A));
        assert_eq!(WARNING, Color32::from_rgb(0xD9, 0x77, 0x06));
        assert_eq!(BG, Color32::from_rgb(0xF3, 0xF4, 0xF6));
        assert_eq!(SURFACE, Color32::WHITE);
        assert_eq!(BORDER, Color32::from_rgb(0xD1, 0xD5, 0xDB));
        assert_eq!(TEXT, Color32::from_rgb(0x1F, 0x29, 0x37));
        assert_eq!(TEXT_SECONDARY, Color32::from_rgb(0x6B, 0x72, 0x80));
        assert_eq!(DISABLED_BG, Color32::from_rgb(0xE5, 0xE7, 0xEB));
    }

    #[test]
    fn both_palettes_build() {
        let l = light_visuals();
        let d = dark_visuals();
        assert!(!l.dark_mode);
        assert!(d.dark_mode);
        assert_eq!(l.panel_fill, BG);
        assert_eq!(d.panel_fill, DARK_BG);
    }

    #[test]
    fn segoe_covers_proportional_and_monospace() {
        // Vietnamese glyph coverage regression test: Segoe UI must
        // lead the Proportional family AND sit in the Monospace
        // family as a glyph fallback — the bundled egui mono font has
        // no ă/â/đ/ê/ô/ơ/ư coverage, so localized text rendered with
        // .monospace() used to tofu while small proportional text was
        // fine.
        let defs = defs_with_segoe(vec![0, 1, 2]);
        let prop = &defs.families[&egui::FontFamily::Proportional];
        assert_eq!(prop.first().map(String::as_str), Some("segoe_ui"));
        let mono = &defs.families[&egui::FontFamily::Monospace];
        assert!(mono.iter().any(|f| f == "segoe_ui"));
        // …but not FIRST — the real mono font keeps timer alignment.
        assert_ne!(mono.first().map(String::as_str), Some("segoe_ui"));
        assert!(defs.font_data.contains_key("segoe_ui"));
    }

    #[test]
    fn heading_text_style_resolves_to_proportional() {
        // egui has no FontFamily::Heading — TextStyle::Heading must
        // map onto the proportional family so headings pick up
        // Segoe UI (Vietnamese glyphs) instead of an egui default.
        let ctx = egui::Context::default();
        apply(&ctx, Theme::Dark);
        let fid = ctx.style().text_styles[&TextStyle::Heading].clone();
        assert_eq!(fid.family, egui::FontFamily::Proportional);
    }
}
