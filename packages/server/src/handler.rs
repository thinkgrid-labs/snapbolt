use axum::{
    body::Body,
    extract::{rejection::QueryRejection, Query, State},
    http::{header, HeaderMap, HeaderValue, Response, StatusCode},
    response::IntoResponse,
    Json,
};
use sha2::{Digest, Sha256};
use snapbolt_core::{Fit, Limits, OptimizeOptions, OptimizerError, OutputFormat};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::cache::{CacheKey, CachedImage, ImageCache};
use crate::config::Config;
use crate::error::AppError;
use crate::fetch::fetch_source;
use crate::net::validate_url;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub cache: ImageCache,
    pub http_client: reqwest::Client,
    /// Bounds concurrent fetch+encode jobs other than AVIF (backpressure).
    pub jobs: Arc<Semaphore>,
    /// Separate, smaller lane for AVIF jobs, so slow AVIF encodes never hold
    /// the slots that other requests need.
    pub avif: AvifLane,
    /// Job memory budget in KiB permits (`Config::memory_budget_bytes`). Shared by
    /// both lanes.
    pub memory: Option<MemoryBudget>,
    /// The image functions jobs call. [`Pipeline::default`] is snapbolt-core;
    /// tests replace it to hold a job at a known point.
    pub pipeline: Pipeline,
}

/// `estimate_memory`-shaped function (see [`snapbolt_core::estimate_memory`]).
pub type EstimateFn =
    dyn Fn(&[u8], &OptimizeOptions, &Limits) -> Result<u64, OptimizerError> + Send + Sync;
/// `optimize_buffer_with_limits`-shaped function.
pub type OptimizeFn = dyn Fn(&[u8], &OptimizeOptions, &Limits) -> Result<(Vec<u8>, &'static str), OptimizerError>
    + Send
    + Sync;

/// The CPU-bound functions a job runs on the blocking pool.
#[derive(Clone)]
pub struct Pipeline {
    pub estimate: Arc<EstimateFn>,
    pub optimize: Arc<OptimizeFn>,
}

impl Default for Pipeline {
    fn default() -> Self {
        Self {
            estimate: Arc::new(snapbolt_core::estimate_memory),
            optimize: Arc::new(snapbolt_core::optimize_buffer_with_limits),
        }
    }
}

/// Concurrency lane for AVIF jobs: `permits` running jobs, and at most
/// `max_queued` requests waiting for one (more get 503 at once).
#[derive(Clone)]
pub struct AvifLane {
    pub permits: Arc<Semaphore>,
    pub queued: Arc<AtomicUsize>,
    pub max_queued: usize,
}

impl AvifLane {
    pub fn new(concurrent: usize, max_queued: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(concurrent)),
            queued: Arc::new(AtomicUsize::new(0)),
            max_queued,
        }
    }
}

/// A place in the AVIF wait queue; leaving it (by any path) frees it.
struct QueuePlace(Arc<AtomicUsize>);

impl Drop for QueuePlace {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Total estimated job memory, as a semaphore of KiB permits.
#[derive(Clone)]
pub struct MemoryBudget {
    pub permits: Arc<Semaphore>,
    pub total_kib: u32,
}

impl MemoryBudget {
    pub fn new(bytes: u64) -> Self {
        let total_kib = u32::try_from(bytes / 1024)
            .unwrap_or(u32::MAX)
            .min(u32::try_from(Semaphore::MAX_PERMITS).unwrap_or(u32::MAX));
        Self {
            permits: Arc::new(Semaphore::new(total_kib as usize)),
            total_kib,
        }
    }
}

/// Raw query parameters; parsed and validated in [`parse_request`] so every
/// problem produces a clear JSON 400 instead of a framework rejection.
#[derive(serde::Deserialize, Debug, Clone, Default)]
pub struct ImageQuery {
    pub url: Option<String>,
    pub w: Option<String>,
    pub h: Option<String>,
    pub q: Option<String>,
    pub fmt: Option<String>,
    pub fit: Option<String>,
}

#[derive(Debug)]
struct ImageRequest {
    url: url::Url,
    width: Option<u32>,
    height: Option<u32>,
    quality: u8,
    format: OutputFormat,
    fit: Fit,
    /// Format was negotiated from `Accept`, so responses must carry `Vary: Accept`.
    negotiated: bool,
}

/// True if `Accept` lists `image/avif` with a non-zero q-value.
pub fn accepts_avif(accept: &str) -> bool {
    accept.split(',').any(|part| {
        let mut params = part.split(';').map(str::trim);
        let media = params.next().unwrap_or_default();
        if !media.eq_ignore_ascii_case("image/avif") {
            return false;
        }
        !params.any(|p| {
            p.strip_prefix("q=")
                .and_then(|q| q.trim().parse::<f32>().ok())
                .is_some_and(|q| q <= 0.0)
        })
    })
}

/// Resolves the output format. `auto`/absent negotiates AVIF vs WebP from `Accept`.
pub fn resolve_format(
    fmt_param: Option<&str>,
    accept_header: Option<&str>,
) -> Result<(OutputFormat, bool), AppError> {
    match fmt_param.map(str::to_ascii_lowercase).as_deref() {
        None | Some("") | Some("auto") => {
            let avif = accept_header.is_some_and(accepts_avif);
            Ok((
                if avif {
                    OutputFormat::Avif
                } else {
                    OutputFormat::WebP
                },
                true,
            ))
        }
        Some("avif") => Ok((OutputFormat::Avif, false)),
        Some("webp") => Ok((OutputFormat::WebP, false)),
        Some("jpeg") | Some("jpg") => Ok((OutputFormat::Jpeg, false)),
        Some("png") => Ok((OutputFormat::Png, false)),
        Some(_) => Err(AppError::BadRequest(
            "fmt must be one of auto, webp, avif, jpeg, png".into(),
        )),
    }
}

fn parse_dimension(name: &str, raw: Option<&str>, max: u32) -> Result<Option<u32>, AppError> {
    match raw {
        None | Some("") => Ok(None),
        Some(v) => match v.parse::<u32>() {
            Ok(n) if (1..=max).contains(&n) => Ok(Some(n)),
            _ => Err(AppError::BadRequest(format!(
                "{name} must be an integer from 1 to {max}"
            ))),
        },
    }
}

fn parse_request(
    q: &ImageQuery,
    headers: &HeaderMap,
    config: &Config,
) -> Result<ImageRequest, AppError> {
    let raw_url = q
        .url
        .as_deref()
        .filter(|u| !u.is_empty())
        .ok_or_else(|| AppError::BadRequest("url is required".into()))?;
    let url = if raw_url.starts_with('/') {
        config
            .resolve_relative(raw_url)
            .map_err(|why| AppError::BadRequest(why.into()))?
    } else {
        url::Url::parse(raw_url).map_err(|_| {
            AppError::BadRequest("url must be an absolute http(s) URL or a /path".into())
        })?
    };
    validate_url(&url, config).map_err(AppError::Policy)?;

    let max = config.limits.max_output_dimension;
    let width = parse_dimension("w", q.w.as_deref(), max)?;
    let height = parse_dimension("h", q.h.as_deref(), max)?;
    let quality = match q.q.as_deref() {
        None | Some("") => config.default_quality,
        Some(v) => match v.parse::<u8>() {
            Ok(n) if (1..=100).contains(&n) => n,
            _ => {
                return Err(AppError::BadRequest(
                    "q must be an integer from 1 to 100".into(),
                ))
            }
        },
    };
    let accept = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok());
    let (mut format, negotiated) = resolve_format(q.fmt.as_deref(), accept)?;
    // With AVIF turned off, negotiated requests are WebP from the start: they must
    // not queue in the AVIF lane only to fall back after the fetch.
    if negotiated && format == OutputFormat::Avif && config.limits.max_avif_output_pixels == 0 {
        format = OutputFormat::WebP;
    }
    let fit = match q.fit.as_deref() {
        None | Some("") => Fit::Inside,
        Some(v) => Fit::parse(v).ok_or_else(|| {
            AppError::BadRequest("fit must be one of inside, cover, contain, fill".into())
        })?,
    };
    Ok(ImageRequest {
        url,
        width,
        height,
        quality,
        format,
        fit,
        negotiated,
    })
}

fn compute_cache_key(req: &ImageRequest) -> CacheKey {
    let mut hasher = Sha256::new();
    // Negotiated (`fmt=auto`) AVIF may fall back to WebP, explicit AVIF never does,
    // so the two must not share an entry.
    hasher.update([u8::from(req.negotiated)]);
    hasher.update(req.url.as_str().as_bytes());
    hasher.update([0]);
    hasher.update(req.width.unwrap_or(0).to_le_bytes());
    hasher.update(req.height.unwrap_or(0).to_le_bytes());
    hasher.update([req.quality]);
    hasher.update(req.format.mime().as_bytes());
    hasher.update([0]);
    hasher.update(format!("{:?}", req.fit).as_bytes());
    hasher.finalize().into()
}

/// True if `If-None-Match` matches `etag` (weak comparison, as RFC 9110 requires for GET).
fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    if_none_match
        .split(',')
        .map(str::trim)
        .any(|candidate| candidate == "*" || candidate.trim_start_matches("W/") == etag)
}

fn image_response(
    img: &CachedImage,
    from_cache: bool,
    negotiated: bool,
    config: &Config,
    headers: &HeaderMap,
) -> Response<Body> {
    let not_modified = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|inm| etag_matches(inm, &img.etag));

    let mut resp = if not_modified {
        let mut r = Response::new(Body::empty());
        *r.status_mut() = StatusCode::NOT_MODIFIED;
        r
    } else {
        Response::new(Body::from(img.data.clone()))
    };
    let h = resp.headers_mut();
    if !not_modified {
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(img.mime));
        h.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
    }
    if let Ok(v) = HeaderValue::from_str(&img.etag) {
        h.insert(header::ETAG, v);
    }
    if let Ok(v) = HeaderValue::from_str(&config.cache_control()) {
        h.insert(header::CACHE_CONTROL, v);
    }
    if negotiated {
        h.append(header::VARY, HeaderValue::from_static("Accept"));
    }
    h.insert(
        "x-cache",
        HeaderValue::from_static(if from_cache { "HIT" } else { "MISS" }),
    );
    resp
}

/// Waits for a job slot in the request's lane, up to `queue_timeout`.
async fn acquire_job_slot(
    state: &AppState,
    format: OutputFormat,
) -> Result<OwnedSemaphorePermit, AppError> {
    let timeout = state.config.queue_timeout;
    if format != OutputFormat::Avif {
        return tokio::time::timeout(timeout, state.jobs.clone().acquire_owned())
            .await
            .map_err(|_| AppError::Busy)?
            .map_err(|_| AppError::Internal);
    }
    let lane = &state.avif;
    if let Ok(permit) = lane.permits.clone().try_acquire_owned() {
        return Ok(permit);
    }
    // Take a queue place only if one is free (a CAS loop: no transient over-count).
    let mut n = lane.queued.load(Ordering::SeqCst);
    loop {
        if n >= lane.max_queued {
            return Err(AppError::Busy);
        }
        match lane
            .queued
            .compare_exchange_weak(n, n + 1, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => break,
            Err(actual) => n = actual,
        }
    }
    let _place = QueuePlace(lane.queued.clone());
    tokio::time::timeout(timeout, lane.permits.clone().acquire_owned())
        .await
        .map_err(|_| AppError::Busy)?
        .map_err(|_| AppError::Internal)
}

/// Applies the AVIF output policy and estimates the job's memory, from the header.
///
/// An AVIF output over `limits.max_avif_output_pixels` is an error when AVIF was
/// asked for explicitly; when it was negotiated (`fmt=auto`), the job falls back
/// to WebP, which `auto` already serves to clients without AVIF support.
fn admit(
    estimate: &EstimateFn,
    source: &[u8],
    mut options: OptimizeOptions,
    limits: &Limits,
    negotiated: bool,
) -> Result<(OptimizeOptions, u64), OptimizerError> {
    match estimate(source, &options, limits) {
        Err(OptimizerError::AvifTooLarge { .. }) if negotiated => {
            options.format = OutputFormat::WebP;
            estimate(source, &options, limits).map(|e| (options, e))
        }
        other => other.map(|e| (options, e)),
    }
}

/// KiB of memory budget a job reserves: its estimated peak plus the source bytes
/// it holds, rounded up.
pub fn reservation_kib(estimate: u64, source_len: usize) -> u32 {
    let need = estimate.saturating_add(u64::try_from(source_len).unwrap_or(u64::MAX));
    u32::try_from(need.div_ceil(1024)).unwrap_or(u32::MAX)
}

async fn produce(state: AppState, req: Arc<ImageRequest>) -> Result<Arc<CachedImage>, AppError> {
    let job_permit = acquire_job_slot(&state, req.format).await?;

    let source = fetch_source(&state.http_client, &req.url, state.config.max_source_bytes).await?;

    let options = OptimizeOptions {
        quality: f32::from(req.quality),
        width: req.width,
        height: req.height,
        format: req.format,
        fit: req.fit,
        ..OptimizeOptions::default()
    };
    let limits = state.config.limits;

    // Admission, header-only: the AVIF policy, and the job's estimated peak for the
    // memory budget. JPEG parsing copies the input, so it runs on the blocking pool.
    // The job permit travels with that task and comes back with the result: if this
    // request future is dropped meanwhile, the slot stays taken until the task ends.
    let (job_permit, options, estimate) =
        if state.memory.is_some() || options.format == OutputFormat::Avif {
            let src = source.clone();
            let estimate_fn = state.pipeline.estimate.clone();
            let negotiated = req.negotiated;
            let (permit, admitted) = tokio::task::spawn_blocking(move || {
                let admitted = admit(&*estimate_fn, &src, options, &limits, negotiated);
                (job_permit, admitted)
            })
            .await
            .map_err(|_| AppError::Internal)?;
            let (options, estimate) = admitted?;
            (permit, options, Some(estimate))
        } else {
            (job_permit, options, None)
        };

    // Memory admission: reserve the job's estimated peak (plus the source bytes it
    // holds) before decoding, so concurrent large decodes/encodes cannot add up
    // past the container limit.
    let memory_permit = match (&state.memory, estimate) {
        (Some(budget), Some(estimate)) => {
            let kib = reservation_kib(estimate, source.len());
            if kib > budget.total_kib {
                return Err(AppError::OverMemoryBudget);
            }
            let permit = tokio::time::timeout(
                state.config.queue_timeout,
                budget.permits.clone().acquire_many_owned(kib),
            )
            .await
            .map_err(|_| AppError::Busy)?
            .map_err(|_| AppError::Internal)?;
            Some(permit)
        }
        _ => None,
    };

    // The permits move into the blocking task: if this request future is dropped
    // (client gone, coalesced init aborted), the decode keeps running until it
    // finishes, and its job slot and memory stay reserved until then. A running
    // encoder cannot be interrupted, so there is no per-job timeout here.
    let optimize_fn = state.pipeline.optimize.clone();
    let (data, mime) = tokio::task::spawn_blocking(move || {
        let _held = (job_permit, memory_permit);
        optimize_fn(&source, &options, &limits)
    })
    .await
    .map_err(|_| AppError::Internal)??;

    let digest = Sha256::digest(&data);
    let etag = format!("\"{}\"", &hex::encode(digest)[..32]);
    Ok(Arc::new(CachedImage {
        data: data.into(),
        mime,
        etag,
    }))
}

pub async fn image_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<ImageQuery>, QueryRejection>,
) -> Response<Body> {
    let Query(params) = match query {
        Ok(q) => q,
        Err(_) => return AppError::BadRequest("invalid query string".into()).into_response(),
    };
    let req = match parse_request(&params, &headers, &state.config) {
        Ok(r) => Arc::new(r),
        Err(e) => return e.into_response(),
    };

    let key = compute_cache_key(&req);
    let ran_init = Arc::new(AtomicBool::new(false));
    // try_get_with coalesces concurrent misses for the same key into one
    // fetch+encode; errors are returned to every waiter and never cached.
    let result = state
        .cache
        .try_get_with(key, {
            let state = state.clone();
            let req = req.clone();
            let ran_init = ran_init.clone();
            async move {
                ran_init.store(true, Ordering::SeqCst);
                produce(state, req).await
            }
        })
        .await;

    match result {
        Ok(img) => image_response(
            &img,
            !ran_init.load(Ordering::SeqCst),
            req.negotiated,
            &state.config,
            &headers,
        ),
        Err(err) => {
            let (status, message) = err.status_and_message();
            if status.is_server_error() {
                tracing::warn!(host = req.url.host_str(), %status, %message, "image request failed");
            } else {
                tracing::debug!(host = req.url.host_str(), %status, %message, "image request rejected");
            }
            (*err).clone().into_response()
        }
    }
}

pub async fn health_handler() -> impl IntoResponse {
    Json(serde_json::json!({"status": "ok"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_format_explicit() {
        assert_eq!(
            resolve_format(Some("webp"), None).unwrap(),
            (OutputFormat::WebP, false)
        );
        assert_eq!(
            resolve_format(Some("JPG"), None).unwrap(),
            (OutputFormat::Jpeg, false)
        );
        assert_eq!(
            resolve_format(Some("png"), None).unwrap(),
            (OutputFormat::Png, false)
        );
        assert_eq!(
            resolve_format(Some("avif"), None).unwrap(),
            (OutputFormat::Avif, false)
        );
        assert!(resolve_format(Some("gif"), None).is_err());
    }

    #[test]
    fn resolve_format_negotiates_and_marks_vary() {
        assert_eq!(
            resolve_format(None, Some("image/avif,image/webp,*/*;q=0.8")).unwrap(),
            (OutputFormat::Avif, true)
        );
        assert_eq!(
            resolve_format(Some("auto"), Some("image/webp,*/*")).unwrap(),
            (OutputFormat::WebP, true)
        );
        assert_eq!(
            resolve_format(None, None).unwrap(),
            (OutputFormat::WebP, true)
        );
    }

    #[test]
    fn accept_header_q_zero_is_respected() {
        assert!(accepts_avif("image/avif"));
        assert!(accepts_avif("text/html, IMAGE/AVIF;q=0.9"));
        assert!(!accepts_avif("image/avif;q=0, image/webp"));
        assert!(!accepts_avif("image/avif; q=0.0"));
        assert!(!accepts_avif("image/avifx, image/webp"));
    }

    #[test]
    fn etag_matching() {
        assert!(etag_matches("\"abc\"", "\"abc\""));
        assert!(etag_matches("W/\"abc\"", "\"abc\""));
        assert!(etag_matches("\"x\", \"abc\"", "\"abc\""));
        assert!(etag_matches("*", "\"abc\""));
        assert!(!etag_matches("\"abd\"", "\"abc\""));
    }

    #[test]
    fn cache_key_varies_by_every_parameter() {
        let base = ImageRequest {
            url: url::Url::parse("https://example.com/a.jpg").unwrap(),
            width: Some(800),
            height: None,
            quality: 75,
            format: OutputFormat::WebP,
            fit: Fit::Inside,
            negotiated: false,
        };
        let k = compute_cache_key(&base);
        assert_eq!(k, compute_cache_key(&base));
        let variants = [
            ImageRequest {
                url: url::Url::parse("https://example.com/b.jpg").unwrap(),
                ..clone(&base)
            },
            ImageRequest {
                width: Some(801),
                ..clone(&base)
            },
            ImageRequest {
                height: Some(10),
                ..clone(&base)
            },
            ImageRequest {
                quality: 76,
                ..clone(&base)
            },
            ImageRequest {
                format: OutputFormat::Avif,
                ..clone(&base)
            },
            ImageRequest {
                fit: Fit::Cover,
                ..clone(&base)
            },
            ImageRequest {
                negotiated: true,
                ..clone(&base)
            },
        ];
        for v in variants {
            assert_ne!(k, compute_cache_key(&v));
        }
    }

    fn clone(r: &ImageRequest) -> ImageRequest {
        ImageRequest {
            url: r.url.clone(),
            width: r.width,
            height: r.height,
            quality: r.quality,
            format: r.format,
            fit: r.fit,
            negotiated: r.negotiated,
        }
    }
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    #[test]
    fn reservation_rounds_up_and_saturates() {
        assert_eq!(reservation_kib(0, 0), 0);
        assert_eq!(reservation_kib(1, 0), 1);
        assert_eq!(reservation_kib(1024, 1), 2);
        assert_eq!(
            reservation_kib(10 * 1024 * 1024, 512 * 1024),
            10 * 1024 + 512
        );
        assert_eq!(reservation_kib(u64::MAX, usize::MAX), u32::MAX);
    }

    fn too_large_for_avif(
        _: &[u8],
        o: &OptimizeOptions,
        _: &Limits,
    ) -> Result<u64, OptimizerError> {
        match o.format {
            OutputFormat::Avif => Err(OptimizerError::AvifTooLarge {
                width: 4000,
                height: 3000,
                max_pixels: 1,
            }),
            _ => Ok(7),
        }
    }

    #[test]
    fn auto_falls_back_to_webp_and_explicit_avif_does_not() {
        let avif = OptimizeOptions {
            format: OutputFormat::Avif,
            ..OptimizeOptions::default()
        };
        let limits = Limits::default();
        let (opts, est) = admit(&too_large_for_avif, &[], avif, &limits, true).unwrap();
        assert_eq!((opts.format, est), (OutputFormat::WebP, 7));
        assert!(matches!(
            admit(&too_large_for_avif, &[], avif, &limits, false),
            Err(OptimizerError::AvifTooLarge { .. })
        ));
    }
}
