use snapbolt_server::{build_app, config};
use tracing_subscriber::{fmt, EnvFilter};

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    fmt()
        .with_env_filter(
            EnvFilter::from_default_env()
                .add_directive("snapbolt_server=info".parse()?)
                .add_directive("tower_http=info".parse()?),
        )
        .init();

    let config = config::Config::from_env()?;
    if config.allowed_domains.is_empty() {
        tracing::warn!(
            "ALLOWED_DOMAINS is not set: any public host can be fetched. \
             Set ALLOWED_DOMAINS in production."
        );
    } else {
        tracing::info!(domains = ?config.allowed_domains, "domain allowlist loaded");
    }
    if config.allow_private_networks {
        tracing::warn!(
            "ALLOW_PRIVATE_NETWORKS=true: loopback and private addresses can be fetched"
        );
    }

    let port = config.port;
    let app = build_app(config)?;
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    tracing::info!("snapbolt-server listening on http://0.0.0.0:{port}");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}
