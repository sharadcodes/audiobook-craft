#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod parser;
mod tts;

use app::AudiobookApp;

fn log_dir() -> std::path::PathBuf {
    if let Some(proj) = directories::ProjectDirs::from("in", "sharadraj", "AudiobookCraft") {
        let dir = proj.data_local_dir().join("logs");
        let _ = std::fs::create_dir_all(&dir);
        return dir;
    }
    std::path::PathBuf::from("logs")
}

fn main() -> eframe::Result<()> {
    let logs_path = log_dir();
    let file_appender = tracing_appender::rolling::daily(&logs_path, "audiobook-craft.log");
    let (non_blocking, _guard) = tracing_appender::non_blocking(file_appender);
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("audiobook_craft=info,warn")),
        )
        .with_writer(non_blocking)
        .with_ansi(false)
        .init();

    tracing::info!("Starting AudiobookCraft");

    let mut viewport = eframe::egui::ViewportBuilder::default().with_inner_size([1100.0, 720.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/logo.png")) {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "AudiobookCraft",
        options,
        Box::new(|cc| Ok(Box::new(AudiobookApp::new(cc)))),
    )
}
