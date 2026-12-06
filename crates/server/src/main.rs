use std::{net::SocketAddr, sync::Arc};

use anyhow::Result;
use server::{app, config::Config};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .init();
    let cfg = Config::load()?;
    let state = Arc::new(app::AppState::from_config(&cfg)?);
    tracing::info!(
        listen = %cfg.listen,
        engine = state.tts.name(),
        home_assistant = state.ha.is_some(),
        stories = state.stories.len(),
        "yoto-stream starting"
    );
    let listener = tokio::net::TcpListener::bind(cfg.listen).await?;
    axum::serve(
        listener,
        app::router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
}
