mod app;
mod parser;
mod tts;

use app::AudiobookApp;

fn main() -> eframe::Result<()> {
    let file_appender = tracing_appender::rolling::daily("logs", "audiobook-craft.log");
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

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default().with_inner_size([1100.0, 720.0]),
        ..Default::default()
    };
    eframe::run_native(
        "AudiobookCraft",
        options,
        Box::new(|cc| Ok(Box::new(AudiobookApp::new(cc)))),
    )
}
