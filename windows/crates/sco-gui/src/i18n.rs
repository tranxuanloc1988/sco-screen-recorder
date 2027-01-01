//! F5: minimal VI/EN localization — flat static table, no external
//! i18n crate. `t()` falls back to the English string (then to the key
//! itself) so a missing Vietnamese entry never renders blank.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En,
    Vi,
}

impl Lang {
    pub fn from_name(s: &str) -> Lang {
        match s {
            "vi" => Lang::Vi,
            _ => Lang::En,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Vi => "vi",
        }
    }
}

/// (key, english, vietnamese). Empty vietnamese = fall back to English.
static STRINGS: &[(&str, &str, &str)] = &[
    (
        "app_title",
        "SCO Screen Recorder V3",
        "SCO Screen Recorder V3",
    ),
    ("mode", "Mode:", "Chế độ:"),
    ("mode_monitor", "Monitor", "Màn hình"),
    ("mode_window", "Window", "Cửa sổ"),
    ("mode_region", "Region", "Vùng chọn"),
    ("monitor", "Monitor", "Màn hình"),
    ("window", "Window", "Cửa sổ"),
    ("refresh", "Refresh", "Làm mới"),
    ("profile", "Profile", "Chất lượng"),
    ("phys_px", "(physical px)", "(px vật lý)"),
    ("audio", "Audio", "Âm thanh"),
    ("mic", "Microphone", "Microphone"),
    ("mic_device", "Mic device", "Thiết bị mic"),
    ("mic_gain", "Mic gain", "Âm lượng mic"),
    (
        "mic2",
        "Backup mic (separate .m4a)",
        "Mic phụ (file .m4a riêng)",
    ),
    ("mic2_device", "Backup mic device", "Thiết bị mic phụ"),
    ("mic2_gain", "Backup mic gain", "Âm lượng mic phụ"),
    (
        "mic2_note",
        "Saves a separate .mic2.m4a (AAC) next to the video (not mixed into the mp4).",
        "Lưu file .mic2.m4a (AAC) riêng cạnh video (không trộn vào mp4).",
    ),
    ("sys_audio", "System audio", "Âm thanh hệ thống"),
    ("sys_device", "Render device", "Thiết bị phát"),
    ("sys_gain", "System gain", "Âm lượng hệ thống"),
    ("webcam", "Webcam", "Webcam"),
    ("camera", "Camera", "Camera"),
    ("no_camera", "(no camera found)", "(không tìm thấy camera)"),
    ("position", "Position", "Vị trí"),
    ("pos_br", "Bottom-right", "Dưới-phải"),
    ("pos_tr", "Top-right", "Trên-phải"),
    ("pos_bl", "Bottom-left", "Dưới-trái"),
    ("pos_tl", "Top-left", "Trên-trái"),
    ("pos_tc", "Top-center", "Trên-giữa"),
    ("pos_ml", "Middle-left", "Giữa-trái"),
    ("pos_c", "Center", "Chính giữa"),
    ("pos_mr", "Middle-right", "Giữa-phải"),
    ("pos_bc", "Bottom-center", "Dưới-giữa"),
    ("pos_custom", "Custom", "Tùy chỉnh"),
    ("cam_shape", "Shape", "Kiểu dáng"),
    ("shape_rect", "Rectangle", "Chữ nhật"),
    ("shape_roundrect", "Rounded", "Bo góc"),
    ("shape_circle", "Circle", "Tròn"),
    ("shape_square", "Square", "Vuông"),
    ("shape_roundsquare", "Rounded square", "Vuông bo góc"),
    ("cam_size", "Size %", "Kích thước %"),
    ("cam_lock", "Lock aspect", "Khóa tỷ lệ"),
    ("cam_margin", "Margin", "Lề"),
    ("cam_radius", "Radius", "Bán kính góc"),
    ("cam_border", "Border", "Viền"),
    ("cam_border_w", "Border px", "Độ dày viền"),
    ("cam_mirror", "Mirror", "Lật gương"),
    (
        "cam_preview_title",
        "SCO Camera Preview",
        "SCO Camera Preview",
    ),
    (
        "cam_drag_hint",
        "drag preview to move",
        "kéo xem trước để di chuyển",
    ),
    ("out_px", "(output px)", "(px đầu ra)"),
    ("cam_preview", "Preview", "Xem trước"),
    ("cam_preview_out", "output", "đầu ra"),
    ("cam_preview_opening", "opening camera…", "đang mở camera…"),
    (
        "cam_preview_err",
        "camera preview failed: {}",
        "xem trước camera lỗi: {}",
    ),
    (
        "cam_preview_rec",
        "(preview paused while recording)",
        "(tạm dừng xem trước khi đang ghi)",
    ),
    ("pv_close_tip", "Close preview", "Đóng xem trước"),
    ("pv_pin_tip", "Pin on top", "Ghim luôn trên cùng"),
    ("countdown_s", "Countdown (s):", "Đếm ngược (s):"),
    ("show_cursor", "Show cursor", "Hiện con trỏ"),
    ("output_dir", "Output:", "Thư mục:"),
    ("out_prefix", "File prefix:", "Tiền tố tệp:"),
    ("out_browse", "Browse…", "Chọn…"),
    (
        "out_browse_tip",
        "Choose output folder",
        "Chọn thư mục lưu video",
    ),
    (
        "status_bad_out_dir",
        "Output folder not writable: {}",
        "Thư mục lưu video không ghi được: {}",
    ),
    (
        "out_prefix_hint",
        "Letters, digits, - _ only (max 32). SCOVN → SCOVN-rec-….mp4; blank = rec-….mp4",
        "Chỉ chữ, số, - _ (tối đa 32). SCOVN → SCOVN-rec-….mp4; trống = rec-….mp4",
    ),
    (
        "out_prefix_warn",
        "invalid characters — saved as \"{}\"",
        "ký tự không hợp lệ — sẽ lưu là \"{}\"",
    ),
    ("language", "Language:", "Ngôn ngữ:"),
    (
        "close_to_tray",
        "Close button hides to tray",
        "Nút đóng thu nhỏ xuống khay",
    ),
    (
        "hide_on_record",
        "Hide window to tray when recording starts",
        "Ẩn cửa sổ xuống khay khi bắt đầu ghi",
    ),
    ("btn_start", "Start  (Ctrl+Alt+R)", "Bắt đầu  (Ctrl+Alt+R)"),
    ("btn_pause", "Pause  (Ctrl+Alt+P)", "Tạm dừng  (Ctrl+Alt+P)"),
    (
        "btn_resume",
        "Resume  (Ctrl+Alt+P)",
        "Tiếp tục  (Ctrl+Alt+P)",
    ),
    ("btn_stop", "Stop", "Dừng"),
    ("default_device", "Default", "Mặc định"),
    ("status_ready", "Ready", "Sẵn sàng"),
    (
        "status_preparing",
        "Preparing devices…",
        "Đang khởi tạo thiết bị…",
    ),
    ("status_stopping", "Stopping…", "Đang dừng…"),
    ("status_saving", "Saving…", "Đang lưu…"),
    ("status_resumed", "Resumed", "Tiếp tục"),
    ("status_paused", "Paused", "Đã tạm dừng"),
    // fmt templates: {} placeholders
    ("status_recording", "Recording → {}", "Đang ghi → {}"),
    ("status_countdown", "Countdown: {}…", "Đếm ngược: {}…"),
    ("status_error", "Error: {}", "Lỗi: {}"),
    (
        "status_bad_video_cfg",
        "Invalid video config: {}",
        "Cấu hình video sai: {}",
    ),
    (
        "status_bad_cam_rect",
        "Invalid camera rect: {}",
        "Vùng camera sai: {}",
    ),
    (
        "status_auto_profile",
        "Auto profile: {}",
        "Cấu hình tự động: {}",
    ),
    (
        "status_done",
        "{} — {} | {} samples, {}ms",
        "{} — {} | {} samples, {}ms",
    ),
    ("history", "Recording history", "Lịch sử ghi"),
    ("history_empty", "(no recordings yet)", "(chưa có bản ghi)"),
    ("open_folder", "Open folder", "Mở thư mục"),
    ("adv_log_dir", "Log folder:", "Thư mục log:"),
    ("col_file", "File", "Tệp"),
    ("col_when", "Recorded (UTC)", "Thời điểm (UTC)"),
    ("col_dur", "Dur", "Dài"),
    ("col_profile", "Profile", "Cấu hình"),
    ("col_status", "Status", "Trạng thái"),
    ("repair", "Repair", "Sửa"),
    (
        "repair_tip",
        "Remux fragmented mp4 → regular mp4 (.fixed.mp4)",
        "Chuyển mp4 phân mảnh → mp4 thường (.fixed.mp4)",
    ),
    ("repairing", "Repairing…", "Đang sửa…"),
    (
        "status_repairing",
        "Repairing → {}",
        "Đang sửa → {}",
    ),
    (
        "status_repair_ok",
        "Repair done → {}",
        "Sửa xong → {}",
    ),
    (
        "status_repair_fail",
        "Repair failed: {}",
        "Sửa thất bại: {}",
    ),
    ("status_ok", "OK", "OK"),
    ("status_err", "ERROR", "LỖI"),
    ("file_missing", "(file missing)", "(tệp đã xóa)"),
    ("tb_pause", "Pause", "Tạm dừng"),
    ("tb_resume", "Resume", "Tiếp tục"),
    ("tb_stop", "Stop recording", "Dừng ghi"),
    ("tb_drag", "Drag to move", "Kéo để di chuyển"),
    // GUI/UX Phase 2: idle bar + live face of the floating toolbar.
    ("tb_rec", "REC", "REC"),
    ("tb_mic", "Mic", "Mic"),
    ("tb_audio", "Audio", "Audio"),
    ("tb_open_out", "Out", "Mở"),
    ("tb_locked", "Locked while recording", "Khóa khi đang ghi"),
    ("tray_show", "Show", "Hiện cửa sổ"),
    ("tray_open", "Open app", "Mở ứng dụng"),
    ("tray_start", "Start recording", "Bắt đầu ghi"),
    ("tray_stop", "Stop recording", "Dừng ghi"),
    ("tray_pause", "Pause", "Tạm dừng"),
    ("tray_resume", "Resume", "Tiếp tục"),
    ("tray_toggle_preview", "Camera preview", "Xem trước camera"),
    ("tray_toggle_mic", "Microphone", "Microphone"),
    (
        "tray_open_output",
        "Open output folder",
        "Mở thư mục đầu ra",
    ),
    ("tray_settings", "Settings", "Cài đặt"),
    ("tray_about", "About", "Giới thiệu"),
    ("tray_exit", "Exit", "Thoát"),
    (
        "tray_tip_idle",
        "SCO Screen Recorder V3",
        "SCO Screen Recorder V3",
    ),
    ("tray_tip_rec", "SCO REC {:02}:{:02}", "SCO REC {:02}:{:02}"),
    ("tray_tip_paused", "SCO ⏸ {:02}:{:02}", "SCO ⏸ {:02}:{:02}"),
    (
        "tray_tip_preparing",
        "SCO — Preparing…",
        "SCO — Đang khởi tạo…",
    ),
    (
        "tray_tip_finalizing",
        "SCO — Finalizing…",
        "SCO — Đang kết thúc…",
    ),
    ("tray_tip_error", "SCO — Error", "SCO — Lỗi"),
    // --- GUI/UX Phase 1: settings sidebar, footer, theme, hotkeys ---
    ("sec_general", "General", "Chung"),
    ("sec_video", "Video", "Video"),
    ("sec_audio", "Audio", "Âm thanh"),
    ("sec_webcam", "Webcam", "Webcam"),
    ("sec_output", "Output", "Đầu ra"),
    ("sec_hotkeys", "Hotkeys", "Phím tắt"),
    ("sec_advanced", "Advanced", "Nâng cao"),
    ("theme_label", "Theme:", "Giao diện:"),
    ("theme_light", "Light", "Sáng"),
    ("theme_dark", "Dark", "Tối"),
    ("theme_system", "System", "Theo hệ thống"),
    (
        "btn_restore_defaults",
        "Restore defaults",
        "Khôi phục mặc định",
    ),
    ("btn_rec_view", "◄ Recording", "◄ Đang ghi"),
    ("rec_hide", "Hide", "Ẩn"),
    ("btn_cancel", "Cancel", "Hủy"),
    ("btn_apply", "Apply", "Áp dụng"),
    ("btn_save", "Save", "Lưu"),
    ("status_saved", "Saved", "Đã lưu"),
    ("status_unsaved", "Unsaved changes", "Chưa lưu thay đổi"),
    (
        "status_bad_region",
        "Invalid region: need x,y,w,h with w,h > 0",
        "Vùng chọn sai: cần x,y,w,h với w,h > 0",
    ),
    (
        "hk_start_stop",
        "Start / Stop recording",
        "Bắt đầu / Dừng ghi",
    ),
    ("hk_pause_resume", "Pause / Resume", "Tạm dừng / Tiếp tục"),
    (
        "hk_note",
        "Hotkey reassignment is not configurable yet.",
        "Chưa hỗ trợ đổi phím tắt.",
    ),
    ("adv_status", "Status", "Trạng thái"),
    ("adv_about", "About", "Giới thiệu"),
    ("adv_settings_file", "Settings file", "Tệp cài đặt"),
    // --- GUI: Mouse + Branding tabs, toolbar compact chips ---
    ("sec_mouse", "Mouse", "Chuột"),
    ("sec_branding", "Branding", "Nhận diện"),
    // Toolbar compact chips + hover tooltips
    ("tb_cam", "Cam", "Cam"),
    ("tb_mic_tip", "Microphone", "Microphone"),
    ("tb_audio_tip", "System audio", "Âm thanh hệ thống"),
    ("tb_cam_tip", "Camera", "Camera"),
    ("tb_out_tip", "Open output folder", "Mở thư mục đầu ra"),
    ("tb_set_tip", "Settings", "Cài đặt"),
    (
        "tb_quit_tip",
        "Exit app — right-click the bar for menu",
        "Thoát — chuột phải để mở menu",
    ),
    // Mouse tab
    ("mouse_scale", "Cursor scale %", "Kích thước con trỏ %"),
    ("mouse_tint", "Cursor tint", "Tô màu con trỏ"),
    ("mouse_hl", "Highlight halo", "Vòng sáng con trỏ"),
    ("hl_radius", "Radius px", "Bán kính px"),
    ("hl_opacity", "Opacity %", "Độ mờ %"),
    ("mouse_clicks", "Click ripples", "Gợn sóng khi nhấn"),
    ("click_left", "Left click", "Nhấn trái"),
    ("click_right", "Right click", "Nhấn phải"),
    ("click_size", "Ripple size %", "Kích thước gợn %"),
    ("click_duration", "Duration ms", "Thời gian ms"),
    ("mouse_preview", "Live preview", "Xem trước trực tiếp"),
    (
        "mouse_sound_note",
        "Click sound: not included in this version.",
        "Âm thanh nhấn: phiên bản này chưa có.",
    ),
    // Branding tab
    ("brand_profile", "Profile", "Mẫu"),
    ("brand_none", "None (off)", "Không (tắt)"),
    ("brand_new", "New", "Tạo mới"),
    ("brand_dup", "Duplicate", "Nhân bản"),
    ("brand_del", "Delete", "Xóa"),
    ("brand_name", "Name", "Tên"),
    ("brand_header", "Header banner", "Banner đầu"),
    ("brand_footer", "Footer banner", "Banner cuối"),
    ("brand_file", "Image", "Hình"),
    ("brand_browse", "Browse…", "Chọn…"),
    (
        "brand_height",
        "Height px (blank = auto)",
        "Cao px (bỏ trống = tự động)",
    ),
    ("brand_opacity", "Opacity %", "Độ mờ %"),
    ("brand_keep_aspect", "Keep aspect", "Giữ tỷ lệ"),
    ("brand_halign", "Align", "Canh"),
    ("halign_l", "Left", "Trái"),
    ("halign_c", "Center", "Giữa"),
    ("halign_r", "Right", "Phải"),
    ("brand_layout", "Layout", "Bố cục"),
    ("layout_reserve", "Reserve space", "Chừa chỗ"),
    ("layout_overlay", "Overlay", "Phủ lên"),
    ("brand_preview", "Layout preview", "Xem trước bố cục"),
    ("brand_content", "screen content", "nội dung màn hình"),
    ("brand_no_file", "(no file)", "(chưa chọn tệp)"),
    ("status_bad_brand", "Branding: {}", "Hình nhận diện: {}"),
    // License section + activation dialog
    ("sec_license", "License", "Bản quyền"),
    ("lic_licensed_to", "Licensed to {}", "Đã kích hoạt cho {}"),
    ("lic_plan", "Plan: {}", "Gói: {}"),
    ("lic_expires", "Valid until: {}", "Có hiệu lực đến: {}"),
    (
        "lic_grace",
        "(offline — will re-verify when the server is reachable)",
        "(offline — sẽ xác minh lại khi có mạng)",
    ),
    ("lic_not_activated", "Not activated", "Chưa kích hoạt"),
    (
        "lic_r_none",
        "No license on this device.",
        "Thiết bị chưa có bản quyền.",
    ),
    (
        "lic_r_badtoken",
        "The stored license token is invalid.",
        "Token bản quyền không hợp lệ.",
    ),
    (
        "lic_r_machine",
        "This license is bound to another device.",
        "Bản quyền này gắn với thiết bị khác.",
    ),
    (
        "lic_r_expired",
        "The license has expired.",
        "Bản quyền đã hết hạn.",
    ),
    (
        "lic_r_revoked",
        "The server revoked this license.",
        "Máy chủ đã thu hồi bản quyền.",
    ),
    (
        "lic_r_reverify",
        "Re-verification required — connect to the internet once.",
        "Cần xác minh lại — hãy kết nối internet một lần.",
    ),
    (
        "lic_required",
        "Activation required — open the License tab and enter your email + key.",
        "Cần kích hoạt — mở mục Bản quyền và nhập email + mã.",
    ),
    (
        "lic_note",
        "One activation key works on one device. Recording requires an activated license.",
        "Một mã kích hoạt chỉ dùng cho một thiết bị. Cần kích hoạt để ghi màn hình.",
    ),
    ("lic_activate", "Activate…", "Kích hoạt…"),
    ("lic_deactivate", "Deactivate", "Hủy kích hoạt"),
    (
        "lic_dialog_title",
        "Activate license",
        "Kích hoạt bản quyền",
    ),
    ("lic_email", "Email", "Email"),
    ("lic_key", "Activation key", "Mã kích hoạt"),
    ("lic_key_hint", "SCO-XXXX-XXXX-XXXX", "SCO-XXXX-XXXX-XXXX"),
    (
        "lic_working",
        "Contacting license server…",
        "Đang liên hệ máy chủ…",
    ),
    ("lic_machine", "Device ID:", "Mã thiết bị:"),
    ("lic_copy", "Copy", "Sao chép"),
    (
        "status_lic_ok",
        "License activated for {}",
        "Đã kích hoạt cho {}",
    ),
    (
        "status_lic_fail",
        "Activation failed: {}",
        "Kích hoạt thất bại: {}",
    ),
    (
        "status_lic_deactivated",
        "License deactivated",
        "Đã hủy kích hoạt",
    ),
    (
        "status_lic_deact_offline",
        "Deactivated locally (server unreachable — release it online later)",
        "Đã hủy trên máy (máy chủ không liên lạc được — hủy online sau)",
    ),
    // Output tab — Bandicam-style auto-complete / segment rollover
    ("ac_title", "Auto complete", "Tự động kết thúc"),
    (
        "ac_enable",
        "Stop recording at the limit",
        "Dừng ghi khi đạt giới hạn",
    ),
    ("ac_mode", "Limit:", "Giới hạn:"),
    ("ac_mode_time", "By time", "Theo thời gian"),
    ("ac_mode_size", "By file size", "Theo dung lượng"),
    ("ac_min", "minutes", "phút"),
    ("ac_mb", "MB", "MB"),
    ("ac_after", "Then:", "Sau đó:"),
    (
        "ac_after_new",
        "Start a new recording",
        "Ghi tiếp file mới",
    ),
    ("ac_after_stop", "Stop only", "Chỉ dừng"),
    ("ac_after_exit", "Stop & exit app", "Dừng & thoát"),
    (
        "ac_note",
        "Rollover writes separate mp4 segments (~1–2 s gap between files); the size limit counts the .mp4 only.",
        "Ghi tiếp tạo các file mp4 riêng (gián đoạn ~1–2 s giữa các file); giới hạn dung lượng chỉ tính file .mp4.",
    ),
    (
        "ac_armed",
        "auto-stop @ {}",
        "tự dừng @ {}",
    ),
    (
        "status_ac_fired",
        "Auto-complete limit reached — saving segment",
        "Đạt giới hạn — đang lưu đoạn",
    ),
    (
        "status_bad_ac_limit",
        "Auto-complete limit must be a positive number",
        "Giới hạn tự động kết thúc phải là số dương",
    ),
];

/// Translate `key` for `lang`. Vietnamese falls back to English; an
/// unknown key renders as the key itself (visible, never blank).
pub fn t(lang: Lang, key: &'static str) -> &'static str {
    match STRINGS.iter().find(|(k, _, _)| *k == key) {
        Some((_, en, vi)) => match lang {
            Lang::Vi if !vi.is_empty() => vi,
            _ => en,
        },
        None => key,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vi_overrides_en() {
        assert_eq!(t(Lang::Vi, "btn_stop"), "Dừng");
        assert_eq!(t(Lang::En, "btn_stop"), "Stop");
    }

    #[test]
    fn vi_falls_back_to_en_when_empty() {
        // An entry with an empty VI cell must yield the EN string.
        for (key, en, vi) in STRINGS {
            if vi.is_empty() {
                assert_eq!(t(Lang::Vi, key), *en, "key {key}");
            }
        }
    }

    #[test]
    fn unknown_key_returns_key() {
        assert_eq!(t(Lang::En, "nonexistent_key"), "nonexistent_key");
        assert_eq!(t(Lang::Vi, "nonexistent_key"), "nonexistent_key");
    }

    #[test]
    fn every_key_has_english() {
        for (key, en, _) in STRINGS {
            assert!(!en.is_empty(), "missing EN for {key}");
        }
    }

    #[test]
    fn lang_name_roundtrip() {
        assert_eq!(Lang::from_name(Lang::En.name()), Lang::En);
        assert_eq!(Lang::from_name(Lang::Vi.name()), Lang::Vi);
        assert_eq!(Lang::from_name("fr"), Lang::En); // unknown → en
    }
}
