#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use arcbit_gui::ArcBitApp;

fn main() -> eframe::Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .try_init();

    let initial_arg = std::env::args().nth(1);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ArcBit — Fast, Ad-Free BitTorrent Client")
            .with_inner_size([1240.0, 780.0])
            .with_min_inner_size([880.0, 560.0])
            .with_drag_and_drop(true),
        // Smooth fallback for PCs without a dedicated GPU (uses integrated GPU or software OpenGL)
        hardware_acceleration: eframe::HardwareAcceleration::Preferred,
        vsync: true,
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        ..Default::default()
    };

    eframe::run_native(
        "ArcBit",
        options,
        Box::new(move |cc| Ok(Box::new(ArcBitApp::new(&cc.egui_ctx, None, None, initial_arg)))),
    )
}
