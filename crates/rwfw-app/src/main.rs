use rwfw_core::config::AppConfig;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = AppConfig::load()?;
    init_logging(&config);

    // `rwfw migrate`, `rwfw migrate status` and `rwfw migrate rollback` run here
    // (`rwfw_core::command`).
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("__rwfw") {
        let args: Vec<String> = args.collect();
        return rwfw_core::command::run(
            &args,
            &config,
            rwfw_app::run_migrations,
            rwfw_app::registered_modules,
        )
        .await;
    }

    serve(config).await
}

fn init_logging(config: &AppConfig) {
    if let Ok(logging_config) = config.logging() {
        rwfw_core::logging::init(&logging_config);
    } else {
        rwfw_core::logging::init_default();
    }
}

async fn serve(config: AppConfig) -> anyhow::Result<()> {
    tracing::info!("Starting RWFW application");

    let router = rwfw_app::build_router(config.clone()).await?;

    // Get server config
    let server_config = config
        .server()
        .unwrap_or_else(|_| rwfw_core::config::ServerConfig {
            host: "0.0.0.0".to_string(),
            port: 3000,
        });

    let addr = format!("{}:{}", server_config.host, server_config.port);
    tracing::info!(addr = %addr, "Server listening");

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, router).await?;

    Ok(())
}
