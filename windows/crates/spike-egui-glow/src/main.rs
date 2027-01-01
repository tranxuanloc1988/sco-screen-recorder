// D2 GUI spike — egui/eframe + Glow (OpenGL) backend.
// Prints startup_ms on first frame, then idles (event-driven repaint).

use eframe::egui;

struct App;

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("SCO V3 — GUI spike");
            ui.label("backend: egui + glow (OpenGL)");
            ui.separator();
            ui.label("Màn hình · Cửa sổ · Vùng chọn");
            ui.add(egui::ProgressBar::new(0.62).show_percentage());
            let _ = ui.button("Bắt đầu quay");
        });
    }
}

fn main() -> eframe::Result<()> {
    let t0 = std::time::Instant::now();
    let opts = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_title("SCO V3 spike — egui/glow")
            .with_inner_size([800.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native(
        "sco-v3-spike",
        opts,
        Box::new(move |_cc| {
            println!("startup_ms={}", t0.elapsed().as_millis());
            Ok(Box::new(App))
        }),
    )
}
