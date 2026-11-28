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

    const MIB: u64 = 1024 * 1024;
    tracing::info!(
        memory_limit_mib = config.memory_limit_bytes.map(|b| b / MIB),
        cache_max_mib = config.cache_max_bytes / MIB,
        memory_budget_mib = config.memory_budget_bytes.map(|b| b / MIB),
        max_concurrent_jobs = config.max_concurrent_jobs,
        max_concurrent_avif_jobs = config.max_concurrent_avif_jobs,
        max_queued_avif_jobs = config.max_queued_avif_jobs,
        max_avif_output_pixels = config.limits.max_avif_output_pixels,
        "resource limits"
    );
    if let Some(limit) = config.memory_limit_bytes {
        let committed = config
            .cache_max_bytes
            .saturating_add(config.memory_budget_bytes.unwrap_or(0));
        if committed > limit {
            tracing::warn!(
                "CACHE_MAX_BYTES + MEMORY_BUDGET_BYTES exceed the container memory limit: \
                 the process can be OOM-killed under load"
            );
        }
        if config.memory_budget_bytes.is_none() {
            tracing::warn!(
                "MEMORY_BUDGET_BYTES=0 in a memory-limited container: concurrent large \
                 images are bounded only by MAX_CONCURRENT_JOBS"
            );
        }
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
