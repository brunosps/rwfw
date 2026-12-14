use crate::config::LoggingConfig;
use tracing_subscriber::{EnvFilter, fmt};

pub fn init(config: &LoggingConfig) {
    let filter = EnvFilter::try_new(&config.level).unwrap_or_else(|_| EnvFilter::new("info"));
    let filter = quiet_lettre(filter, &config.level);

    match config.format.as_str() {
        "json" => {
            fmt()
                .json()
                .with_env_filter(filter)
                .with_target(true)
                .with_thread_ids(true)
                .init();
        }
        _ => {
            fmt()
                .pretty()
                .with_env_filter(filter)
                .with_target(true)
                .init();
        }
    }
}

/// Initialize logging with sensible defaults (for use before config is loaded)
pub fn init_default() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let level = std::env::var(EnvFilter::DEFAULT_ENV).unwrap_or_default();
    let filter = quiet_lettre(filter, &level);

    fmt()
        .pretty()
        .with_env_filter(filter)
        .with_target(true)
        .init();
}

/// `lettre=error`, unless the level already speaks of `lettre`: with its feature `tracing`
/// (turned on by another crate of the app), lettre logs each SMTP command in `debug`, the
/// `AUTH PLAIN` with the password among them.
fn quiet_lettre(filter: EnvFilter, level: &str) -> EnvFilter {
    if level.contains("lettre") {
        return filter;
    }
    match "lettre=error".parse() {
        Ok(directive) => filter.add_directive(directive),
        Err(_) => filter,
    }
}
