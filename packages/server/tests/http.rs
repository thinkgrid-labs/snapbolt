//! End-to-end tests: a real snapbolt-server and a real upstream, both on
//! 127.0.0.1, talking HTTP. Covers encoding correctness, caching semantics,
//! SSRF policy, resource limits and backpressure.

use axum::{
    body::Body,
    extract::State,
    http::{header, HeaderMap, Response, StatusCode},
    routing::get,
    Router,
};
use snapbolt_server::{build_app, config::Config};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const GRADIENT_PNG: &[u8] = include_bytes!("fixtures/gradient.png"); // 320x240 RGB
const GRADIENT_JPG: &[u8] = include_bytes!("fixtures/gradient.jpg"); // 320x240
const ALPHA_PNG: &[u8] = include_bytes!("fixtures/alpha.png"); // 160x120 RGBA

#[derive(Clone, Default)]
struct Upstream {
    hits: Arc<AtomicUsize>,
}

fn bytes_response(content_type: &'static str, body: Vec<u8>) -> Response<Body> {
    Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .unwrap()
}

fn redirect(to: String) -> Response<Body> {
    Response::builder()
        .status(StatusCode::FOUND)
        .header(header::LOCATION, to)
        .body(Body::empty())
        .unwrap()
}

/// PNG header claiming 100000x100000 with no pixel data.
fn png_bomb() -> Vec<u8> {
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
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = b"IHDR".to_vec();
    ihdr.extend_from_slice(&100_000u32.to_be_bytes());
    ihdr.extend_from_slice(&100_000u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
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

async fn spawn(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    addr
}

/// 3000x2000 RGB PNG of one colour: tiny file, ~18 MiB decoded.
fn large_flat_png() -> Vec<u8> {
    let img = image::RgbImage::from_pixel(3000, 2000, image::Rgb([40, 120, 200]));
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

async fn spawn_upstream() -> (SocketAddr, Upstream) {
    let up = Upstream::default();
    let large_png = large_flat_png();
    // The upstream needs its own address for redirects; bind first.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let port = addr.port();
    let router = Router::new()
        .route(
            "/gradient.png",
            get(|State(u): State<Upstream>| async move {
                u.hits.fetch_add(1, Ordering::SeqCst);
                // Small delay so concurrent requests overlap in the dedup test.
                tokio::time::sleep(Duration::from_millis(100)).await;
                bytes_response("image/png", GRADIENT_PNG.to_vec())
            }),
        )
        .route(
            "/gradient.jpg",
            get(|| async { bytes_response("image/jpeg", GRADIENT_JPG.to_vec()) }),
        )
        .route(
            "/alpha.png",
            get(|| async { bytes_response("image/png", ALPHA_PNG.to_vec()) }),
        )
        .route(
            "/assets/gradient.jpg",
            get(|| async { bytes_response("image/jpeg", GRADIENT_JPG.to_vec()) }),
        )
        .route(
            "/octet.png",
            get(|| async { bytes_response("application/octet-stream", GRADIENT_PNG.to_vec()) }),
        )
        .route(
            "/large.png",
            get(move || {
                let body = large_png.clone();
                async move { bytes_response("image/png", body) }
            }),
        )
        .route(
            "/bomb.png",
            get(|| async { bytes_response("image/png", png_bomb()) }),
        )
        .route(
            "/text",
            get(|| async { bytes_response("text/plain", b"hello world".to_vec()) }),
        )
        .route(
            "/svg",
            get(|| async {
                bytes_response(
                    "image/svg+xml",
                    b"<svg xmlns='http://www.w3.org/2000/svg'/>".to_vec(),
                )
            }),
        )
        .route(
            "/big",
            get(|| async { bytes_response("image/png", vec![0u8; 2 * 1024 * 1024]) }),
        )
        .route(
            "/big-chunked",
            get(|| async {
                // No Content-Length: the cap must be enforced while streaming.
                let chunks = (0..64).map(|_| Ok::<_, std::io::Error>(vec![0u8; 64 * 1024]));
                Response::builder()
                    .header(header::CONTENT_TYPE, "image/png")
                    .body(Body::from_stream(tokio_stream::iter(chunks)))
                    .unwrap()
            }),
        )
        .route("/missing", get(|| async { StatusCode::NOT_FOUND }))
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                bytes_response("image/png", GRADIENT_PNG.to_vec())
            }),
        )
        .route(
            "/redirect-same-host",
            get(move || async move { redirect(format!("http://localhost:{port}/gradient.jpg")) }),
        )
        .route(
            "/redirect-other-host",
            get(move || async move { redirect(format!("http://127.0.0.1:{port}/gradient.jpg")) }),
        )
        .route(
            "/redirect-metadata",
            get(|| async { redirect("http://169.254.169.254/latest/meta-data/".into()) }),
        )
        .route(
            "/redirect-file",
            get(|| async { redirect("file:///etc/passwd".into()) }),
        )
        .route(
            "/redirect-loop",
            get(move || async move { redirect(format!("http://localhost:{port}/redirect-loop")) }),
        )
        .with_state(up.clone());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (addr, up)
}

/// Test config: private networks allowed (the upstream is on 127.0.0.1).
fn dev_config() -> Config {
    Config {
        allow_private_networks: true,
        ..Config::default()
    }
}

struct Harness {
    base: String,
    upstream: SocketAddr,
    hits: Arc<AtomicUsize>,
    client: reqwest::Client,
}

impl Harness {
    async fn new(config: Config) -> Self {
        let (upstream, up) = spawn_upstream().await;
        let addr = spawn(build_app(config).unwrap()).await;
        Self {
            base: format!("http://{addr}"),
            upstream,
            hits: up.hits,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        }
    }

    fn up(&self, path: &str) -> String {
        format!("http://{}{path}", self.upstream)
    }

    fn up_localhost(&self, path: &str) -> String {
        format!("http://localhost:{}{path}", self.upstream.port())
    }

    async fn get(&self, query: &[(&str, &str)], headers: &[(&str, &str)]) -> reqwest::Response {
        let mut req = self.client.get(format!("{}/image", self.base)).query(query);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        req.send().await.unwrap()
    }
}

fn sniff(bytes: &[u8]) -> Option<&'static str> {
    snapbolt_core::sniff_mime(bytes)
}

/// All values of a (possibly repeated) header, comma-joined and lower-cased.
fn vary(h: &HeaderMap) -> String {
    h.get_all("vary")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join(", ")
        .to_ascii_lowercase()
}

fn header_str(h: &HeaderMap, name: &str) -> String {
    h.get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

// ── Encoding correctness ─────────────────────────────────────────────────────

#[tokio::test]
async fn webp_is_real_resized_webp() {
    let t = Harness::new(dev_config()).await;
    let url = t.up("/gradient.jpg");
    let resp = t
        .get(&[("url", &url), ("w", "160"), ("fmt", "webp")], &[])
        .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(header_str(resp.headers(), "content-type"), "image/webp");
    assert_eq!(
        header_str(resp.headers(), "x-content-type-options"),
        "nosniff"
    );
    let body = resp.bytes().await.unwrap();
    assert_eq!(sniff(&body), Some("image/webp"));
    let img = image::load_from_memory(&body).unwrap();
    assert_eq!((img.width(), img.height()), (160, 120));
}

#[tokio::test]
async fn every_explicit_format_matches_its_content_type() {
    let t = Harness::new(dev_config()).await;
    let url = t.up("/alpha.png");
    for (fmt, mime) in [
        ("webp", "image/webp"),
        ("jpeg", "image/jpeg"),
        ("png", "image/png"),
        ("avif", "image/avif"),
    ] {
        let resp = t
            .get(&[("url", &url), ("w", "64"), ("fmt", fmt)], &[])
            .await;
        assert_eq!(resp.status(), 200, "fmt={fmt}");
        assert_eq!(
            header_str(resp.headers(), "content-type"),
            mime,
            "fmt={fmt}"
        );
        assert!(
            !vary(resp.headers()).contains("accept"),
            "explicit fmt must not Vary"
        );
        let body = resp.bytes().await.unwrap();
        assert_eq!(sniff(&body), Some(mime), "fmt={fmt}");
    }
}

#[tokio::test]
async fn auto_negotiates_avif_from_accept_and_sets_vary() {
    let t = Harness::new(dev_config()).await;
    let url = t.up("/gradient.jpg");
    let resp = t
        .get(
            &[("url", &url), ("w", "64")],
            &[("accept", "image/avif,image/webp,*/*;q=0.8")],
        )
        .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(header_str(resp.headers(), "content-type"), "image/avif");
    assert!(vary(resp.headers()).contains("accept"));

    let resp = t
        .get(
            &[("url", &url), ("w", "64")],
            &[("accept", "image/webp,*/*")],
        )
        .await;
    assert_eq!(header_str(resp.headers(), "content-type"), "image/webp");
    assert!(vary(resp.headers()).contains("accept"));
}

#[tokio::test]
async fn source_with_wrong_content_type_is_sniffed() {
    let t = Harness::new(dev_config()).await;
    let url = t.up("/octet.png");
    let resp = t
        .get(&[("url", &url), ("w", "32"), ("fmt", "png")], &[])
        .await;
    assert_eq!(resp.status(), 200);
}

// ── HTTP caching ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn cache_hit_etag_and_conditional_requests() {
    let t = Harness::new(dev_config()).await;
    let url = t.up("/gradient.png");
    let q = [("url", url.as_str()), ("w", "100"), ("fmt", "webp")];

    let first = t.get(&q, &[]).await;
    assert_eq!(first.status(), 200);
    assert_eq!(header_str(first.headers(), "x-cache"), "MISS");
    assert_eq!(
        header_str(first.headers(), "cache-control"),
        "public, max-age=86400"
    );
    let etag = header_str(first.headers(), "etag");
    assert!(etag.starts_with('"') && etag.len() == 34, "{etag}");
    let body = first.bytes().await.unwrap();

    let second = t.get(&q, &[]).await;
    assert_eq!(header_str(second.headers(), "x-cache"), "HIT");
    assert_eq!(header_str(second.headers(), "etag"), etag);
    assert_eq!(second.bytes().await.unwrap(), body);

    let not_modified = t.get(&q, &[("if-none-match", &etag)]).await;
    assert_eq!(not_modified.status(), 304);
    assert_eq!(header_str(not_modified.headers(), "etag"), etag);
    assert!(not_modified.bytes().await.unwrap().is_empty());

    let changed = t.get(&q, &[("if-none-match", "\"something-else\"")]).await;
    assert_eq!(changed.status(), 200);
    assert_eq!(
        t.hits.load(Ordering::SeqCst),
        1,
        "only the first request reaches upstream"
    );
}

#[tokio::test]
async fn immutable_cache_control_is_opt_in() {
    let t = Harness::new(Config {
        cache_control_immutable: true,
        cache_control_max_age: 31_536_000,
        ..dev_config()
    })
    .await;
    let url = t.up("/gradient.jpg");
    let resp = t.get(&[("url", &url), ("fmt", "jpeg")], &[]).await;
    assert_eq!(
        header_str(resp.headers(), "cache-control"),
        "public, max-age=31536000, immutable"
    );
}

#[tokio::test]
async fn concurrent_identical_requests_are_deduplicated() {
    let t = Arc::new(Harness::new(dev_config()).await);
    let url = t.up("/gradient.png");
    let mut tasks = Vec::new();
    for _ in 0..12 {
        let t = t.clone();
        let url = url.clone();
        tasks.push(tokio::spawn(async move {
            let resp = t
                .get(&[("url", &url), ("w", "80"), ("fmt", "png")], &[])
                .await;
            (resp.status(), resp.bytes().await.unwrap())
        }));
    }
    let mut bodies = Vec::new();
    for task in tasks {
        let (status, body) = task.await.unwrap();
        assert_eq!(status, 200);
        bodies.push(body);
    }
    assert!(bodies.windows(2).all(|w| w[0] == w[1]));
    assert_eq!(
        t.hits.load(Ordering::SeqCst),
        1,
        "12 concurrent misses → 1 upstream fetch"
    );
}

// ── Request validation ───────────────────────────────────────────────────────

#[tokio::test]
async fn invalid_parameters_are_400_with_no_store() {
    let t = Harness::new(dev_config()).await;
    let url = t.up("/gradient.jpg");
    let cases: Vec<Vec<(&str, &str)>> = vec![
        vec![],
        vec![("url", "")],
        vec![("url", "not-a-url")],
        vec![("url", &url), ("w", "0")],
        vec![("url", &url), ("w", "99999")],
        vec![("url", &url), ("w", "abc")],
        vec![("url", &url), ("h", "-1")],
        vec![("url", &url), ("q", "0")],
        vec![("url", &url), ("q", "101")],
        vec![("url", &url), ("q", "80.5")],
        vec![("url", &url), ("fmt", "gif")],
    ];
    for q in cases {
        let resp = t.get(&q, &[]).await;
        assert_eq!(resp.status(), 400, "{q:?}");
        assert_eq!(
            header_str(resp.headers(), "cache-control"),
            "no-store",
            "{q:?}"
        );
        assert_eq!(
            header_str(resp.headers(), "content-type"),
            "application/json"
        );
    }
}

// ── SSRF policy ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn private_destinations_are_blocked_by_default() {
    let t = Harness::new(Config::default()).await; // allow_private_networks = false
    let port = t.upstream.port();
    for target in [
        t.up("/gradient.jpg"),
        t.up_localhost("/gradient.jpg"),
        format!("http://[::1]:{port}/gradient.jpg"),
        format!("http://[::ffff:127.0.0.1]:{port}/gradient.jpg"),
        format!("http://0x7f000001:{port}/gradient.jpg"),
        format!("http://2130706433:{port}/gradient.jpg"),
        "http://169.254.169.254/latest/meta-data/".to_string(),
        "http://10.0.0.1/".to_string(),
        "http://[fd00::1]/".to_string(),
    ] {
        let resp = t.get(&[("url", &target)], &[]).await;
        assert_eq!(resp.status(), 403, "{target}");
        let body = resp.text().await.unwrap();
        assert!(
            !body.contains("127.0.0.1") && !body.contains(&port.to_string()),
            "error leaks address: {body}"
        );
    }
    assert_eq!(t.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn non_http_schemes_and_credentials_are_rejected() {
    let t = Harness::new(dev_config()).await;
    for target in [
        "file:///etc/passwd",
        "ftp://example.com/a.png",
        "gopher://example.com/",
        "data:image/png;base64,iVBORw0KGgo=",
        "http://user:secret@example.com/a.png",
    ] {
        let resp = t.get(&[("url", target)], &[]).await;
        assert_eq!(resp.status(), 400, "{target}");
    }
}

#[tokio::test]
async fn redirects_are_revalidated() {
    // Allowlist only "localhost"; private networks allowed so the upstream is reachable.
    let t = Harness::new(Config {
        allowed_domains: vec!["localhost".into()],
        ..dev_config()
    })
    .await;

    let ok = t
        .get(
            &[
                ("url", &t.up_localhost("/redirect-same-host")),
                ("fmt", "png"),
            ],
            &[],
        )
        .await;
    assert_eq!(ok.status(), 200, "redirect to an allowed host is followed");

    for path in ["/redirect-other-host", "/redirect-metadata"] {
        let resp = t.get(&[("url", &t.up_localhost(path))], &[]).await;
        assert_eq!(resp.status(), 403, "{path}");
    }
    // reqwest refuses non-http redirect targets before the policy runs: still not followed.
    let resp = t
        .get(&[("url", &t.up_localhost("/redirect-file"))], &[])
        .await;
    assert_eq!(resp.status(), 502);

    let resp = t
        .get(&[("url", &t.up_localhost("/redirect-loop"))], &[])
        .await;
    assert_eq!(resp.status(), 502);
}

#[tokio::test]
async fn redirect_to_private_address_is_blocked_by_default_policy() {
    // Public-only policy: a redirect into the metadata range must not be followed.
    // The first hop (127.0.0.1) is itself blocked, which this asserts too.
    let t = Harness::new(Config::default()).await;
    let resp = t.get(&[("url", &t.up("/redirect-metadata"))], &[]).await;
    assert_eq!(resp.status(), 403);
}

// ── Resource limits ──────────────────────────────────────────────────────────

#[tokio::test]
async fn oversized_sources_are_rejected() {
    let t = Harness::new(Config {
        max_source_bytes: 1024 * 1024,
        ..dev_config()
    })
    .await;
    for path in ["/big", "/big-chunked"] {
        let resp = t.get(&[("url", &t.up(path))], &[]).await;
        assert_eq!(resp.status(), 413, "{path}");
    }
}

#[tokio::test]
async fn malformed_and_hostile_inputs_fail_cleanly() {
    let t = Harness::new(dev_config()).await;
    for (path, expected) in [
        ("/bomb.png", 422),
        ("/text", 415),
        ("/svg", 415),
        ("/missing", 502),
    ] {
        let resp = t.get(&[("url", &t.up(path)), ("fmt", "png")], &[]).await;
        assert_eq!(resp.status(), expected, "{path}");
        assert_eq!(header_str(resp.headers(), "cache-control"), "no-store");
    }
    // The server is still healthy afterwards.
    let ok = t
        .get(&[("url", &t.up("/gradient.jpg")), ("fmt", "png")], &[])
        .await;
    assert_eq!(ok.status(), 200);
}

#[tokio::test]
async fn jobs_over_the_memory_budget_are_422_and_smaller_jobs_still_run() {
    let t = Harness::new(Config {
        memory_budget_bytes: Some(snapbolt_server::config::MIN_MEMORY_BUDGET_BYTES),
        ..dev_config()
    })
    .await;
    // Full-size re-encode of a 6 MP image: estimate is above 16 MiB.
    let resp = t
        .get(&[("url", &t.up("/large.png")), ("fmt", "png")], &[])
        .await;
    assert_eq!(resp.status(), 422);
    assert_eq!(header_str(resp.headers(), "cache-control"), "no-store");
    let body: serde_json::Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
    assert!(body["error"]
        .as_str()
        .unwrap()
        .contains("MEMORY_BUDGET_BYTES"));
    // Small jobs fit, before and after.
    for _ in 0..2 {
        let ok = t
            .get(&[("url", &t.up("/gradient.jpg")), ("fmt", "png")], &[])
            .await;
        assert_eq!(ok.status(), 200);
    }
    // Errors the estimate finds are the same ones optimize reports.
    let bomb = t.get(&[("url", &t.up("/bomb.png"))], &[]).await;
    assert_eq!(bomb.status(), 422);
    let text = t.get(&[("url", &t.up("/text"))], &[]).await;
    assert_eq!(text.status(), 415);
}

#[tokio::test]
async fn upstream_timeout_is_504() {
    let t = Harness::new(Config {
        fetch_timeout: Duration::from_millis(500),
        ..dev_config()
    })
    .await;
    let resp = t.get(&[("url", &t.up("/slow"))], &[]).await;
    assert_eq!(resp.status(), 504);
}

#[tokio::test]
async fn saturated_job_queue_returns_503_with_retry_after() {
    let t = Arc::new(
        Harness::new(Config {
            max_concurrent_jobs: 1,
            queue_timeout: Duration::from_millis(200),
            ..dev_config()
        })
        .await,
    );
    // Occupy the only job slot with a slow upstream.
    let blocker = {
        let t = t.clone();
        tokio::spawn(async move { t.get(&[("url", &t.up("/slow"))], &[]).await.status() })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let resp = t.get(&[("url", &t.up("/gradient.jpg"))], &[]).await;
    assert_eq!(resp.status(), 503);
    assert_eq!(header_str(resp.headers(), "retry-after"), "1");
    assert_eq!(blocker.await.unwrap(), 200);
}

#[tokio::test]
async fn health_and_head() {
    let t = Harness::new(dev_config()).await;
    let health = t
        .client
        .get(format!("{}/health", t.base))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), 200);

    let url = t.up("/gradient.jpg");
    let head = t
        .client
        .head(format!("{}/image", t.base))
        .query(&[("url", url.as_str()), ("fmt", "jpeg")])
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), 200);
    assert_eq!(header_str(head.headers(), "content-type"), "image/jpeg");
}

#[tokio::test]
async fn fit_modes_and_no_enlargement() {
    let t = Harness::new(dev_config()).await;
    let url = t.up("/gradient.jpg"); // 320x240
    for (fit, w, h, expected) in [
        ("cover", "100", "100", (100, 100)),
        ("contain", "100", "100", (100, 100)),
        ("inside", "100", "100", (100, 75)),
        ("fill", "100", "40", (100, 40)),
        ("inside", "640", "", (320, 240)), // never enlarged
    ] {
        let mut q = vec![
            ("url", url.as_str()),
            ("fmt", "png"),
            ("fit", fit),
            ("w", w),
        ];
        if !h.is_empty() {
            q.push(("h", h));
        }
        let resp = t.get(&q, &[]).await;
        assert_eq!(resp.status(), 200, "{fit}");
        let img = image::load_from_memory(&resp.bytes().await.unwrap()).unwrap();
        assert_eq!((img.width(), img.height()), expected, "{fit} {w}x{h}");
    }
    let bad = t.get(&[("url", &url), ("fit", "stretch")], &[]).await;
    assert_eq!(bad.status(), 400);
}

#[tokio::test]
async fn relative_urls_resolve_against_origin_and_cannot_escape_it() {
    let (upstream, _) = spawn_upstream().await;
    let origin =
        snapbolt_server::config::parse_origin(&format!("http://{upstream}/assets")).unwrap();
    let addr = spawn(
        build_app(Config {
            origin: Some(origin),
            ..dev_config()
        })
        .unwrap(),
    )
    .await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let get = |u: &str| {
        client
            .get(format!("http://{addr}/image"))
            .query(&[("url", u), ("fmt", "png"), ("w", "50")])
            .send()
    };
    let ok = get("/gradient.jpg").await.unwrap();
    assert_eq!(ok.status(), 200);
    for escape in [
        "/../gradient.png",
        "/%2e%2e/gradient.png",
        "//evil.example/x.png",
        "/..\\x",
    ] {
        let resp = get(escape).await.unwrap();
        assert_eq!(resp.status(), 400, "{escape}");
    }
    // Without ORIGIN_BASE_URL a relative url is a 400.
    let t = Harness::new(dev_config()).await;
    assert_eq!(t.get(&[("url", "/gradient.jpg")], &[]).await.status(), 400);
}

#[tokio::test]
async fn configured_origin_is_trusted_even_on_loopback_but_nothing_else_is() {
    use axum::routing::get as get_route;
    let (upstream, _) = spawn_upstream().await;
    let origin =
        snapbolt_server::config::parse_origin(&format!("http://localhost:{}/", upstream.port()))
            .unwrap();
    // Default network policy (private destinations refused) + a loopback origin.
    let addr = spawn(
        build_app(Config {
            origin: Some(origin),
            ..Config::default()
        })
        .unwrap(),
    )
    .await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let get = |u: String| {
        client
            .get(format!("http://{addr}/image"))
            .query(&[("url", u.as_str()), ("fmt", "png"), ("w", "40")])
            .send()
    };
    assert_eq!(get("/gradient.jpg".into()).await.unwrap().status(), 200);
    // The same URL written out in full is inside the origin, so it is trusted too.
    let full = format!("http://localhost:{}/gradient.jpg", upstream.port());
    assert_eq!(get(full).await.unwrap().status(), 200);
    // The origin's host on another port (a different, internal service) is refused.
    let internal =
        spawn(Router::new().route("/secret.png", get_route(|| async { GRADIENT_PNG }))).await;
    let other_port = format!("http://localhost:{}/secret.png", internal.port());
    assert_eq!(get(other_port).await.unwrap().status(), 403);
    // Another loopback host (127.0.0.1 is not the origin host "localhost") stays blocked.
    let other = format!("http://127.0.0.1:{}/gradient.jpg", upstream.port());
    assert_eq!(get(other).await.unwrap().status(), 403);
    assert_eq!(
        get("http://169.254.169.254/".into())
            .await
            .unwrap()
            .status(),
        403
    );
}
