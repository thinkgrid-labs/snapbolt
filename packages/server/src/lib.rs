//! snapbolt-server: an HTTP image optimization service.
//!
//! `GET /image?url=&w=&h=&q=&fmt=` fetches a remote image (subject to the
//! [`net`] policy and [`config::Config`] limits), resizes and re-encodes it with
//! `snapbolt-core`, and caches the result in memory.

pub mod cache;
pub mod config;
pub mod error;
pub mod fetch;
pub mod handler;
pub mod net;

use axum::http::{header, HeaderValue, Method};
use axum::{routing::get, Router};
use std::sync::Arc;
use tokio::sync::Semaphore;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::trace::TraceLayer;

/// Builds the router with all shared state. Used by `main` and the integration tests.
pub fn build_app(config: config::Config) -> anyhow::Result<Router> {
    config.validate()?;
    let config = Arc::new(config);
    let state = handler::AppState {
        cache: cache::build_cache(config.cache_max_bytes, config.cache_ttl),
        http_client: net::build_client(config.clone())?,
        jobs: Arc::new(Semaphore::new(config.max_concurrent_jobs)),
        memory: config.memory_budget_bytes.map(handler::MemoryBudget::new),
        config: config.clone(),
    };

    let origins = if config.cors_allowed_origins.is_empty() {
        AllowOrigin::any()
    } else {
        let list = config
            .cors_allowed_origins
            .iter()
            .map(|o| HeaderValue::from_str(o))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| anyhow::anyhow!("invalid CORS_ALLOWED_ORIGINS: {e}"))?;
        AllowOrigin::list(list)
    };
    let cors = CorsLayer::new()
        .allow_origin(origins)
        .allow_methods([Method::GET, Method::HEAD])
        .allow_headers([header::ACCEPT, header::IF_NONE_MATCH])
        .expose_headers([header::ETAG, header::HeaderName::from_static("x-cache")]);

    Ok(Router::new()
        .route("/image", get(handler::image_handler))
        .route("/health", get(handler::health_handler))
        .with_state(state)
        .layer(cors)
        .layer(TraceLayer::new_for_http()))
}
