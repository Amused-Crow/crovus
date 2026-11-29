//! Eigenaar: BE1. Logging naar <data_dir>/logs/crovus.log.<datum> met dagrotatie en `log.keep_days`; optioneel ook stdout.
use crate::config::Config;
use tracing_appender::{non_blocking::WorkerGuard, rolling};

/// De guard moet blijven leven tot het einde van het proces, anders gaan de laatste regels verloren.
pub fn init(cfg: &Config, also_stdout: bool) -> Option<WorkerGuard> {
    use tracing_subscriber::{EnvFilter, Layer, layer::SubscriberExt, util::SubscriberInitExt};
    let dir = cfg.paths.data_dir.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let file = rolling::Builder::new()
        .rotation(rolling::Rotation::DAILY)
        .filename_prefix("crovus.log")
        .max_log_files(cfg.log.keep_days.max(1))
        .build(&dir);
    let filter = || EnvFilter::try_new(&cfg.log.level).unwrap_or_else(|_| EnvFilter::new("info"));
    let (writer, guard) = match file {
        Ok(f) => {
            let (w, g) = tracing_appender::non_blocking(f);
            (Some(w), Some(g))
        }
        Err(_) => (None, None), // ponytail: geen logmap beschikbaar → alleen stdout
    };
    let file_layer = writer.map(|w| tracing_subscriber::fmt::layer().with_ansi(false).with_writer(w).with_filter(filter()));
    let out_layer = (also_stdout || file_layer.is_none()).then(|| tracing_subscriber::fmt::layer().with_filter(filter()));
    let _ = tracing_subscriber::registry().with(file_layer).with(out_layer).try_init();
    guard
}
