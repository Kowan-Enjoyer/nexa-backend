use std::{net::SocketAddr, sync::Arc};

use anyhow::Context;
use nexa_backend::{build_app, config::Config, db, state::AppState, telemetry};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // `.env` is a development convenience; production sets real env vars.
    if let Err(err) = dotenvy::dotenv()
        && !err.not_found()
    {
        return Err(err).context("could not read .env");
    }

    let config = Config::from_env()?;
    telemetry::init(config.log_format);

    let db = db::connect(&config.database_url).await?;
    db::migrate(&db).await?;

    let addr = config.bind_addr();
    let app = build_app(AppState {
        config: Arc::new(config),
        db,
    });

    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("could not bind {addr}"))?;
    tracing::info!(%addr, "nexa-backend listening");

    axum::serve(
        listener,
        // The per-IP rate limiter reads the client address from ConnectInfo.
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .context("server error")?;

    tracing::info!("shut down cleanly");
    Ok(())
}

/// Resolves on Ctrl+C or SIGTERM (what container hosts send on deploy), letting
/// in-flight requests finish.
async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to listen for Ctrl+C");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to listen for SIGTERM")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutdown signal received");
}
