//! Admission control under cancellation, saturation and failure: job slots, the
//! AVIF lane and the memory budget.
//!
//! The image pipeline is replaced by a gated one that holds each job at a known
//! point (inside the blocking task) until the test releases it, so every
//! assertion about permits is made while the work is provably still running.
//! Requests are driven through the real router with `oneshot`, and cancelled by
//! aborting the task that awaits the response, which drops the handler future
//! exactly as hyper does when a client disconnects.

use axum::{
    body::Body,
    http::{header, Request, Response, StatusCode},
    routing::get,
    Router,
};
use snapbolt_core::{Limits, OptimizeOptions, OptimizerError, OutputFormat};
use snapbolt_server::{
    build_router,
    config::Config,
    handler::{AppState, Pipeline},
};
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;
use tower::ServiceExt;

const WAIT: Duration = Duration::from_secs(30);

// ── Upstream ────────────────────────────────────────────────────────────────

fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 251) as u8, (y % 241) as u8, 90])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

/// A PNG header claiming `w`x`h` with no pixel data (decoding fails; the header
/// check does not).
fn png_header_only(w: u32, h: u32) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    let mut ihdr = b"IHDR".to_vec();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(&ihdr);
    out.extend_from_slice(&crc32(&ihdr).to_be_bytes());
    for chunk in [b"IDAT", b"IEND"] {
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(chunk);
        out.extend_from_slice(&crc32(chunk).to_be_bytes());
    }
    out
}

fn image_response(body: Vec<u8>) -> Response<Body> {
    Response::builder()
        .header(header::CONTENT_TYPE, "image/png")
        .body(Body::from(body))
        .unwrap()
}

/// Serves `/a.png` … `/f.png` (distinct 400x300 images, so distinct cache keys),
/// `/big-a.png` … `/big-c.png` (2000x1500 + i), `/huge.png` (a 4000x3000 header)
/// and `/text`.
async fn spawn_upstream() -> SocketAddr {
    let mut router = Router::new();
    let sizes = (0..6u32)
        .map(|i| (400 + i, 300))
        .chain((0..3u32).map(|i| (2000 + i, 1500)));
    let names = ["a", "b", "c", "d", "e", "f", "big-a", "big-b", "big-c"];
    for (name, (w, h)) in names.iter().zip(sizes) {
        let body = png(w, h);
        router = router.route(
            &format!("/{name}.png"),
            get(move || {
                let body = body.clone();
                async move { image_response(body) }
            }),
        );
    }
    let huge = png_header_only(4000, 3000);
    let router = router
        .route(
            "/huge.png",
            get(move || {
                let body = huge.clone();
                async move { image_response(body) }
            }),
        )
        .route("/text", get(|| async { "not an image" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

// ── Gated pipeline ──────────────────────────────────────────────────────────

/// Which pipeline stage a gate holds.
#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Estimate,
    Optimize,
}

/// Counts and holds jobs at one stage. Jobs whose format is not in `formats`
/// pass straight through.
struct Gate {
    stage: Stage,
    formats: Vec<OutputFormat>,
    state: Mutex<GateState>,
    changed: Condvar,
}

#[derive(Default)]
struct GateState {
    open: bool,
    entered: usize,
    running: usize,
    max_running: usize,
}

impl Gate {
    fn new(stage: Stage, formats: &[OutputFormat]) -> Arc<Self> {
        Arc::new(Self {
            stage,
            formats: formats.to_vec(),
            state: Mutex::new(GateState::default()),
            changed: Condvar::new(),
        })
    }

    /// Called on the blocking pool. Holds the job until the gate opens.
    fn pass(&self, stage: Stage, format: OutputFormat) {
        if stage != self.stage || !self.formats.contains(&format) {
            return;
        }
        let mut s = self.state.lock().unwrap();
        s.entered += 1;
        s.running += 1;
        s.max_running = s.max_running.max(s.running);
        self.changed.notify_all();
        let (mut s, timeout) = self
            .changed
            .wait_timeout_while(s, WAIT, |s| !s.open)
            .unwrap();
        assert!(!timeout.timed_out(), "gate never opened");
        s.running -= 1;
        self.changed.notify_all();
    }

    fn open(&self) {
        self.state.lock().unwrap().open = true;
        self.changed.notify_all();
    }

    fn entered(&self) -> usize {
        self.state.lock().unwrap().entered
    }

    fn max_running(&self) -> usize {
        self.state.lock().unwrap().max_running
    }

    /// Waits (off the async runtime) until `n` jobs have entered the gate.
    async fn wait_entered(self: &Arc<Self>, n: usize) {
        let gate = self.clone();
        tokio::task::spawn_blocking(move || {
            let s = gate.state.lock().unwrap();
            let (_s, t) = gate
                .changed
                .wait_timeout_while(s, WAIT, |s| s.entered < n)
                .unwrap();
            assert!(!t.timed_out(), "{n} jobs never reached the gate");
        })
        .await
        .unwrap();
    }

    /// Waits until no job is held in the gate.
    async fn wait_idle(self: &Arc<Self>) {
        let gate = self.clone();
        tokio::task::spawn_blocking(move || {
            let s = gate.state.lock().unwrap();
            let (_s, t) = gate
                .changed
                .wait_timeout_while(s, WAIT, |s| s.running > 0)
                .unwrap();
            assert!(!t.timed_out(), "gated jobs never finished");
        })
        .await
        .unwrap();
    }
}

fn gated_pipeline(gate: Arc<Gate>) -> Pipeline {
    let g1 = gate.clone();
    Pipeline {
        estimate: Arc::new(move |input: &[u8], o: &OptimizeOptions, l: &Limits| {
            g1.pass(Stage::Estimate, o.format);
            snapbolt_core::estimate_memory(input, o, l)
        }),
        optimize: Arc::new(move |input: &[u8], o: &OptimizeOptions, l: &Limits| {
            gate.pass(Stage::Optimize, o.format);
            snapbolt_core::optimize_buffer_with_limits(input, o, l)
        }),
    }
}

// ── Harness ─────────────────────────────────────────────────────────────────

struct Harness {
    state: AppState,
    router: Router,
    upstream: SocketAddr,
}

impl Harness {
    async fn new(config: Config, gate: Arc<Gate>) -> Self {
        let upstream = spawn_upstream().await;
        let mut state = snapbolt_server::app_state(Config {
            allow_private_networks: true,
            queue_timeout: WAIT,
            ..config
        })
        .unwrap();
        state.pipeline = gated_pipeline(gate);
        let router = build_router(state.clone()).unwrap();
        Self {
            state,
            router,
            upstream,
        }
    }

    fn request(&self, path: &str, query: &str, accept: Option<&str>) -> Request<Body> {
        let mut b = Request::get(format!("/image?url=http://{}{path}&{query}", self.upstream));
        if let Some(a) = accept {
            b = b.header(header::ACCEPT, a);
        }
        b.body(Body::empty()).unwrap()
    }

    /// Starts a request in its own task (abort it to cancel the request).
    fn start(&self, path: &str, query: &str) -> JoinHandle<Reply> {
        self.start_with(path, query, None)
    }

    fn start_with(&self, path: &str, query: &str, accept: Option<&str>) -> JoinHandle<Reply> {
        let req = self.request(path, query, accept);
        let router = self.router.clone();
        tokio::spawn(async move { Reply::from(router.oneshot(req).await.unwrap()).await })
    }

    async fn get(&self, path: &str, query: &str) -> Reply {
        self.start(path, query).await.unwrap()
    }

    fn free_job_slots(&self) -> usize {
        self.state.jobs.available_permits()
    }

    fn free_avif_slots(&self) -> usize {
        self.state.avif.permits.available_permits()
    }

    fn free_memory_kib(&self) -> usize {
        self.state
            .memory
            .as_ref()
            .unwrap()
            .permits
            .available_permits()
    }

    fn total_memory_kib(&self) -> usize {
        self.state.memory.as_ref().unwrap().total_kib as usize
    }
}

#[derive(Debug)]
struct Reply {
    status: StatusCode,
    content_type: String,
    retry_after: Option<String>,
    vary: String,
    body: Vec<u8>,
}

impl Reply {
    async fn from(resp: Response<Body>) -> Self {
        let h = resp.headers();
        let get = |n: header::HeaderName| h.get(n).map(|v| v.to_str().unwrap().to_string());
        let status = resp.status();
        let content_type = get(header::CONTENT_TYPE).unwrap_or_default();
        let retry_after = get(header::RETRY_AFTER);
        let vary = get(header::VARY).unwrap_or_default();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec();
        Self {
            status,
            content_type,
            retry_after,
            vary,
            body,
        }
    }

    fn error(&self) -> String {
        let v: serde_json::Value = serde_json::from_slice(&self.body).unwrap();
        v["error"].as_str().unwrap().to_string()
    }
}

/// Lets spawned tasks run (and any wrongly released permit be taken).
async fn settle() {
    tokio::time::sleep(Duration::from_millis(100)).await;
}

const WEBP_200: &str = "w=200&fmt=webp";

/// The KiB a `w=200` WebP job on `/a.png`-like input reserves.
fn webp_reservation(input: &[u8]) -> usize {
    let options = OptimizeOptions {
        width: Some(200),
        format: OutputFormat::WebP,
        quality: 80.0,
        ..OptimizeOptions::default()
    };
    let est = snapbolt_core::estimate_memory(input, &options, &Config::default().limits).unwrap();
    // Computed here, not with the server's helper: estimate + source, rounded up.
    let bytes = est + u64::try_from(input.len()).unwrap();
    usize::try_from(bytes.div_ceil(1024)).unwrap()
}

// ── Cancellation and permit ownership ───────────────────────────────────────

#[tokio::test]
async fn cancelled_request_keeps_its_permits_until_the_job_finishes() {
    let gate = Gate::new(Stage::Optimize, &[OutputFormat::WebP]);
    let t = Harness::new(
        Config {
            max_concurrent_jobs: 1,
            memory_budget_bytes: Some(64 * 1024 * 1024),
            ..Config::default()
        },
        gate.clone(),
    )
    .await;
    let total = t.total_memory_kib();
    let reserved = webp_reservation(&png(400, 300));

    let a = t.start("/a.png", WEBP_200);
    gate.wait_entered(1).await;
    assert_eq!(t.free_job_slots(), 0);
    assert_eq!(
        t.free_memory_kib(),
        total - reserved,
        "reservation = estimate + source"
    );

    // Client goes away while the encode runs.
    a.abort();
    assert!(a.await.unwrap_err().is_cancelled());
    settle().await;
    assert_eq!(
        t.free_job_slots(),
        0,
        "job slot freed while the job still runs"
    );
    assert_eq!(
        t.free_memory_kib(),
        total - reserved,
        "memory freed while the job still runs"
    );

    // The same request again: the aborted init is retried, and must wait for the slot
    // the still-running job holds instead of starting a second decode next to it.
    let b = t.start("/a.png", WEBP_200);
    settle().await;
    assert_eq!(
        gate.entered(),
        1,
        "a second job started beside the cancelled one"
    );
    assert!(!b.is_finished());

    gate.open();
    let b = b.await.unwrap();
    assert_eq!(b.status, 200);
    assert_eq!(gate.entered(), 2);
    assert_eq!(gate.max_running(), 1);
    gate.wait_idle().await;
    assert_eq!(t.free_job_slots(), 1);
    assert_eq!(t.free_memory_kib(), total);
}

#[tokio::test]
async fn cancelled_during_admission_keeps_the_job_slot() {
    // Hold the job inside the header-only estimate (admission), before any reservation.
    let gate = Gate::new(Stage::Estimate, &[OutputFormat::WebP]);
    let t = Harness::new(
        Config {
            max_concurrent_jobs: 1,
            memory_budget_bytes: Some(64 * 1024 * 1024),
            ..Config::default()
        },
        gate.clone(),
    )
    .await;
    let a = t.start("/a.png", WEBP_200);
    gate.wait_entered(1).await;
    a.abort();
    let _ = a.await;
    settle().await;
    assert_eq!(
        t.free_job_slots(),
        0,
        "slot freed while the estimate still runs"
    );
    assert_eq!(
        t.free_memory_kib(),
        t.total_memory_kib(),
        "nothing reserved yet"
    );

    gate.open();
    gate.wait_idle().await;
    settle().await;
    assert_eq!(t.free_job_slots(), 1);
    assert_eq!(t.get("/b.png", WEBP_200).await.status, 200);
}

#[tokio::test]
async fn cancelled_while_waiting_for_memory_takes_nothing() {
    let gate = Gate::new(Stage::Optimize, &[OutputFormat::WebP]);
    let reserved = webp_reservation(&png(2000, 1500));
    // Room for one job's reservation, not two.
    let budget = u64::try_from(reserved * 1024 * 3 / 2)
        .unwrap()
        .max(16 * 1024 * 1024);
    let t = Harness::new(
        Config {
            max_concurrent_jobs: 4,
            memory_budget_bytes: Some(budget),
            ..Config::default()
        },
        gate.clone(),
    )
    .await;
    let total = t.total_memory_kib();
    assert!(
        reserved * 2 > total,
        "test needs one job to fill most of the budget ({reserved} of {total} KiB)"
    );

    let a = t.start("/big-a.png", WEBP_200);
    gate.wait_entered(1).await;
    let b = t.start("/big-b.png", WEBP_200);
    settle().await;
    assert!(!b.is_finished(), "B should wait for memory");
    assert_eq!(gate.entered(), 1, "B started without enough budget");
    b.abort();
    let _ = b.await;
    settle().await;
    assert_eq!(
        t.free_memory_kib(),
        total - reserved,
        "B's cancelled wait changed the budget"
    );

    // A fresh job that does not fit beside A still waits, then runs once A is done.
    let c = t.start("/big-c.png", WEBP_200);
    settle().await;
    assert_eq!(gate.entered(), 1);
    gate.open();
    assert_eq!(a.await.unwrap().status, 200);
    assert_eq!(c.await.unwrap().status, 200);
    assert_eq!(gate.max_running(), 1, "two jobs ran on one job's budget");
    gate.wait_idle().await;
    assert_eq!(t.free_memory_kib(), total);
    assert_eq!(t.free_job_slots(), 4);
}

#[tokio::test]
async fn concurrent_jobs_never_reserve_less_than_their_estimate() {
    let gate = Gate::new(Stage::Optimize, &[OutputFormat::WebP]);
    let t = Harness::new(
        Config {
            max_concurrent_jobs: 3,
            memory_budget_bytes: Some(256 * 1024 * 1024),
            ..Config::default()
        },
        gate.clone(),
    )
    .await;
    let total = t.total_memory_kib();
    let names = ["/a.png", "/b.png", "/c.png"];
    let jobs: Vec<_> = names.iter().map(|n| t.start(n, WEBP_200)).collect();
    gate.wait_entered(3).await;
    let expected: usize = (0..3u32)
        .map(|i| webp_reservation(&png(400 + i, 300)))
        .sum();
    assert_eq!(t.free_memory_kib(), total - expected);
    gate.open();
    for j in jobs {
        assert_eq!(j.await.unwrap().status, 200);
    }
    gate.wait_idle().await;
    assert_eq!(t.free_memory_kib(), total);
}

// ── AVIF policy ─────────────────────────────────────────────────────────────

fn avif_config() -> Config {
    Config {
        max_concurrent_jobs: 1,
        max_concurrent_avif_jobs: 1,
        max_queued_avif_jobs: 0,
        memory_budget_bytes: None,
        ..Config::default()
    }
}

#[tokio::test]
async fn avif_over_the_pixel_limit_is_422_and_auto_falls_back_to_webp() {
    let gate = Gate::new(Stage::Optimize, &[]);
    let t = Harness::new(avif_config(), gate).await;
    // Explicit AVIF: an error, never a silent WebP. Without w the output keeps the
    // 4000x3000 source size, over the 2560x1920 default.
    let explicit = t.get("/huge.png", "fmt=avif").await;
    assert_eq!(explicit.status, 422);
    assert!(
        explicit.error().contains("MAX_AVIF_OUTPUT_PIXELS"),
        "{}",
        explicit.error()
    );

    // Negotiated: WebP, with Vary: Accept. The header-only file then fails to decode,
    // which shows the fallback happened before any pixels were decoded.
    let auto = t
        .start_with("/huge.png", "fmt=auto", Some("image/avif,image/webp"))
        .await
        .unwrap();
    assert_eq!(
        auto.status, 415,
        "fell back to WebP and reached the decoder"
    );

    // A real image: auto + AVIF Accept gives AVIF under the limit…
    let small = t
        .start_with("/a.png", "w=64", Some("image/avif,image/webp"))
        .await
        .unwrap();
    assert_eq!(
        (small.status, small.content_type.as_str()),
        (StatusCode::OK, "image/avif")
    );
    assert_eq!(small.vary, "Accept");
    // …and WebP over it, while the same request with fmt=avif is refused, not
    // served the cached WebP.
    let tight = Harness::new(
        Config {
            limits: Limits {
                max_avif_output_pixels: 64 * 64,
                ..Config::default().limits
            },
            ..avif_config()
        },
        Gate::new(Stage::Optimize, &[]),
    )
    .await;
    let fell_back = tight
        .start_with("/a.png", "w=200&q=70", Some("image/avif"))
        .await
        .unwrap();
    assert_eq!(
        (fell_back.status, fell_back.content_type.as_str()),
        (StatusCode::OK, "image/webp")
    );
    assert_eq!(fell_back.vary, "Accept");
    let explicit = tight.get("/a.png", "w=200&q=70&fmt=avif").await;
    assert_eq!(explicit.status, 422);
}

#[tokio::test]
async fn with_avif_off_negotiated_requests_skip_the_avif_lane() {
    let gate = Gate::new(Stage::Optimize, &[OutputFormat::Avif]);
    let t = Harness::new(
        Config {
            limits: Limits {
                max_avif_output_pixels: 0,
                ..Config::default().limits
            },
            ..avif_config()
        },
        gate,
    )
    .await;
    // Hold the only AVIF slot open and the queue full (max_queued_avif_jobs = 0) by
    // taking the permit directly: a negotiated request must not need it.
    let held = t.state.avif.permits.clone().try_acquire_owned().unwrap();
    let r = t
        .start_with("/a.png", "w=64", Some("image/avif,image/webp"))
        .await
        .unwrap();
    assert_eq!(
        (r.status, r.content_type.as_str()),
        (StatusCode::OK, "image/webp")
    );
    assert_eq!(r.vary, "Accept");
    // Explicit AVIF is refused by the policy (422), not converted.
    drop(held);
    assert_eq!(t.get("/b.png", "w=64&fmt=avif").await.status, 422);
}

#[tokio::test]
async fn avif_lane_is_bounded_and_does_not_starve_other_requests() {
    let gate = Gate::new(Stage::Optimize, &[OutputFormat::Avif]);
    let t = Harness::new(
        Config {
            max_queued_avif_jobs: 1,
            ..avif_config()
        },
        gate.clone(),
    )
    .await;
    let a = t.start("/a.png", "w=64&fmt=avif");
    gate.wait_entered(1).await;
    assert_eq!(t.free_avif_slots(), 0);
    assert_eq!(
        t.free_job_slots(),
        1,
        "AVIF must not take a general job slot"
    );

    // One AVIF request may queue; the next is refused at once.
    let queued = t.start("/b.png", "w=64&fmt=avif");
    settle().await;
    assert!(!queued.is_finished());
    let refused = t.get("/c.png", "w=64&fmt=avif").await;
    assert_eq!(refused.status, 503);
    assert_eq!(refused.retry_after.as_deref(), Some("1"));

    // WebP (and auto without AVIF in Accept) still run while AVIF is saturated.
    for path in ["/d.png", "/e.png"] {
        let r = t.get(path, "w=64").await;
        assert_eq!(
            (r.status, r.content_type.as_str()),
            (StatusCode::OK, "image/webp")
        );
    }

    gate.open();
    for r in [a.await.unwrap(), queued.await.unwrap()] {
        assert_eq!(
            (r.status, r.content_type.as_str()),
            (StatusCode::OK, "image/avif")
        );
    }
    assert_eq!(
        gate.max_running(),
        1,
        "two AVIF encodes ran on a lane of one"
    );
    gate.wait_idle().await;
    settle().await;
    assert_eq!(t.free_avif_slots(), 1);
    assert_eq!(t.state.avif.queued.load(Ordering::SeqCst), 0);
    // Recovered: the refused request now succeeds.
    assert_eq!(t.get("/c.png", "w=64&fmt=avif").await.status, 200);
}

#[tokio::test]
async fn cancelled_avif_waiter_leaves_the_queue() {
    let gate = Gate::new(Stage::Optimize, &[OutputFormat::Avif]);
    let t = Harness::new(
        Config {
            max_queued_avif_jobs: 1,
            ..avif_config()
        },
        gate.clone(),
    )
    .await;
    let a = t.start("/a.png", "w=64&fmt=avif");
    gate.wait_entered(1).await;
    let waiter = t.start("/b.png", "w=64&fmt=avif");
    settle().await;
    assert_eq!(t.state.avif.queued.load(Ordering::SeqCst), 1);
    waiter.abort();
    let _ = waiter.await;
    settle().await;
    assert_eq!(
        t.state.avif.queued.load(Ordering::SeqCst),
        0,
        "queue place leaked"
    );
    // Its place is free again.
    let next = t.start("/c.png", "w=64&fmt=avif");
    settle().await;
    assert!(!next.is_finished());
    gate.open();
    let a = a.await.unwrap();
    assert_eq!(a.status, 200, "{a:?} {}", String::from_utf8_lossy(&a.body));
    assert_eq!(next.await.unwrap().status, 200);
}

#[tokio::test]
async fn mixed_avif_and_webp_share_the_memory_budget() {
    let gate = Gate::new(Stage::Optimize, &[OutputFormat::Avif, OutputFormat::WebP]);
    let t = Harness::new(
        Config {
            max_concurrent_jobs: 2,
            max_concurrent_avif_jobs: 2,
            max_queued_avif_jobs: 2,
            memory_budget_bytes: Some(256 * 1024 * 1024),
            ..Config::default()
        },
        gate.clone(),
    )
    .await;
    let total = t.total_memory_kib();
    let jobs = [
        t.start("/a.png", "w=64&fmt=avif"),
        t.start("/b.png", "w=64&fmt=avif"),
        t.start("/c.png", WEBP_200),
        t.start("/d.png", WEBP_200),
    ];
    gate.wait_entered(4).await;
    assert_eq!(t.free_avif_slots(), 0);
    assert_eq!(t.free_job_slots(), 0);
    assert!(
        t.free_memory_kib() < total,
        "both lanes reserve from one budget"
    );
    gate.open();
    for j in jobs {
        assert_eq!(j.await.unwrap().status, 200);
    }
    gate.wait_idle().await;
    settle().await;
    assert_eq!(t.free_memory_kib(), total);
    assert_eq!((t.free_avif_slots(), t.free_job_slots()), (2, 2));
}

#[tokio::test]
async fn avif_over_the_memory_budget_is_422_and_the_lane_recovers() {
    let gate = Gate::new(Stage::Optimize, &[]);
    let t = Harness::new(
        Config {
            memory_budget_bytes: Some(snapbolt_server::config::MIN_MEMORY_BUDGET_BYTES),
            limits: Limits {
                max_avif_output_pixels: 4096 * 4096,
                ..Config::default().limits
            },
            ..avif_config()
        },
        gate,
    )
    .await;
    // 4000x3000 header at w=2048: a 2048x1536 canvas, under the pixel limit, but an
    // estimate far above the 16 MiB budget.
    let over = t.get("/huge.png", "w=2048&fmt=avif").await;
    assert_eq!(over.status, 422);
    assert!(
        over.error().contains("MEMORY_BUDGET_BYTES"),
        "{}",
        over.error()
    );
    // Failed requests (over budget, undecodable, not an image) leave no permit behind.
    assert_eq!(t.get("/text", "fmt=avif").await.status, 415);
    assert_eq!(t.free_avif_slots(), 1);
    assert_eq!(t.free_memory_kib(), t.total_memory_kib());
    let ok = t.get("/a.png", "w=64&fmt=avif").await;
    assert_eq!(
        (ok.status, ok.content_type.as_str()),
        (StatusCode::OK, "image/avif")
    );
}

#[tokio::test]
async fn failed_jobs_release_every_permit() {
    let gate = Gate::new(Stage::Optimize, &[]);
    let t = Harness::new(
        Config {
            max_concurrent_jobs: 1,
            memory_budget_bytes: Some(256 * 1024 * 1024),
            ..avif_config()
        },
        gate,
    )
    .await;
    for (path, query, status) in [
        ("/text", "fmt=webp", 415),
        ("/huge.png", "fmt=webp&w=200", 415),
        ("/huge.png", "fmt=avif", 422),
        ("/missing.png", "fmt=webp", 502),
    ] {
        assert_eq!(t.get(path, query).await.status, status, "{path} {query}");
        assert_eq!(t.free_job_slots(), 1, "{path}");
        assert_eq!(t.free_avif_slots(), 1, "{path}");
        assert_eq!(t.free_memory_kib(), t.total_memory_kib(), "{path}");
    }
    assert_eq!(t.get("/a.png", WEBP_200).await.status, 200);
}

/// The estimate errors an optimizer would return pass through unchanged.
#[test]
fn estimate_errors_are_optimizer_errors() {
    let e =
        snapbolt_core::estimate_memory(b"nope", &OptimizeOptions::default(), &Limits::default());
    assert!(matches!(e, Err(OptimizerError::DecodeError(_))));
}
