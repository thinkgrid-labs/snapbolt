//! Memory and CPU profile of `snapbolt_core::optimize`.
//!
//! Counts every allocation made through the Rust global allocator (peak live
//! bytes, total bytes, allocation count) and records peak RSS per workload,
//! each workload in a fresh child process. libwebp allocates with C `malloc`,
//! so WebP encoder memory shows up in RSS only, not in the heap counters.
//!
//! ```bash
//! cargo run --release -p snapbolt-core --features native --example memprofile -- \
//!     --corpus benchmarks/.cache --fixtures /tmp/fixtures --make-fixtures
//! cargo run --release -p snapbolt-core --features native --example memprofile -- \
//!     --fixtures /tmp/fixtures [--iterations 5] [--json out.json] [--only name]
//! ```
//!
//! `large-progressive.jpg`, `gray.jpg` and `rotated.jpg` (EXIF orientation 6) are
//! made with sharp (see the resource-efficiency review). Workloads whose fixture
//! is missing are skipped.
//!
//! `--check-estimate` fails if `estimate_memory` is below a measured heap peak, or,
//! for WebP, if peak RSS minus the heap peak, the input and a 16 MiB process
//! baseline (that is, libwebp's C heap) exceeds the estimate's WebP encoder term.
//!
//! Set `MEMPROFILE_DUMP=DIR` to write every output image to `DIR` (to diff builds).

use snapbolt_core::{estimate_memory, optimize, Fit, Limits, OptimizeOptions, OutputFormat};
use std::alloc::{GlobalAlloc, Layout, System};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

// ── Counting allocator ───────────────────────────────────────────────────────

struct Counting;

static LIVE: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);
static TOTAL: AtomicU64 = AtomicU64::new(0);
static COUNT: AtomicU64 = AtomicU64::new(0);

fn grow(bytes: u64) {
    let live = LIVE.fetch_add(bytes, Ordering::Relaxed) + bytes;
    PEAK.fetch_max(live, Ordering::Relaxed);
    TOTAL.fetch_add(bytes, Ordering::Relaxed);
    COUNT.fetch_add(1, Ordering::Relaxed);
}

// SAFETY: every method forwards to `System` with the same arguments, so the
// GlobalAlloc contract is upheld by `System`; the counters are only statistics.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged; the caller upholds `alloc`'s contract.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            grow(layout.size() as u64);
        }
        p
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged; the caller upholds `alloc_zeroed`'s contract.
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            grow(layout.size() as u64);
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` was allocated by `System` with this layout (all paths above).
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size() as u64, Ordering::Relaxed);
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded unchanged; `ptr` came from `System` with `layout`.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            LIVE.fetch_sub(layout.size() as u64, Ordering::Relaxed);
            grow(new_size as u64);
        }
        p
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// User + system CPU time of this process (all threads), in milliseconds.
fn cpu_ms() -> f64 {
    // SAFETY: getrusage writes into the zeroed struct we pass; RUSAGE_SELF is valid.
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `u` is a valid, writable rusage.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) } != 0 {
        return 0.0;
    }
    let t = |tv: libc::timeval| tv.tv_sec as f64 * 1000.0 + tv.tv_usec as f64 / 1000.0;
    t(u.ru_utime) + t(u.ru_stime)
}

fn peak_rss_bytes() -> u64 {
    // SAFETY: getrusage writes into the zeroed struct we pass; RUSAGE_SELF is valid.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `usage` is a valid, writable rusage.
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    if rc != 0 {
        return 0;
    }
    let maxrss = u64::try_from(usage.ru_maxrss).unwrap_or(0);
    if cfg!(target_os = "macos") {
        maxrss // bytes
    } else {
        maxrss * 1024 // KiB
    }
}

/// RSS of the measuring process itself (runtime, binary, allocator), ignored by the
/// WebP C-heap check in `--check-estimate`.
const RSS_BASELINE_BYTES: u64 = 16 * 1024 * 1024;

// ── Workloads ────────────────────────────────────────────────────────────────

struct Workload {
    name: &'static str,
    file: &'static str,
    width: Option<u32>,
    height: Option<u32>,
    format: OutputFormat,
    fit: Fit,
    quality: f32,
}

const fn w(
    name: &'static str,
    file: &'static str,
    width: Option<u32>,
    height: Option<u32>,
    format: OutputFormat,
    fit: Fit,
    quality: f32,
) -> Workload {
    Workload {
        name,
        file,
        width,
        height,
        format,
        fit,
        quality,
    }
}

use Fit::{Contain, Cover, Inside};
use OutputFormat::{Avif, Jpeg, Png, WebP};

#[rustfmt::skip]
const WORKLOADS: &[Workload] = &[
    w("thumb-webp-200", "medium.jpg", Some(200), None, WebP, Inside, 80.0),
    w("medium-webp-1200", "medium.jpg", Some(1200), None, WebP, Inside, 80.0),
    w("medium-jpeg-800", "medium.jpg", Some(800), None, Jpeg, Inside, 80.0),
    w("medium-avif-800", "medium.jpg", Some(800), None, Avif, Inside, 60.0),
    w("medium-webp-full", "medium.jpg", None, None, WebP, Inside, 80.0),
    w("large-webp-400", "large.jpg", Some(400), None, WebP, Inside, 80.0),
    w("large-webp-1600", "large.jpg", Some(1600), None, WebP, Inside, 80.0),
    w("large-cover-400x400", "large.jpg", Some(400), Some(400), WebP, Cover, 80.0),
    w("large-jpeg-full", "large.jpg", None, None, Jpeg, Inside, 80.0),
    w("alpha-png-webp-800", "alpha.png", Some(800), None, WebP, Inside, 80.0),
    w("alpha-png-png-800", "alpha.png", Some(800), None, Png, Inside, 80.0),
    w("alpha-png-jpeg-800", "alpha.png", Some(800), None, Jpeg, Inside, 80.0),
    w("webp-in-webp-800", "input.webp", Some(800), None, WebP, Inside, 80.0),
    w("small-webp-full", "small.jpg", None, None, WebP, Inside, 80.0),
    w("progressive-webp-400", "large-progressive.jpg", Some(400), None, WebP, Inside, 80.0),
    w("gray-webp-300", "gray.jpg", Some(300), None, WebP, Inside, 80.0),
    w("rotated-webp-400", "rotated.jpg", Some(400), None, WebP, Inside, 80.0),
    // Worst case within the default limits: a 50 MP RGBA PNG that compresses to ~200 KB.
    w("bomb-50mp-rgba-4096", "bomb-50mp.png", Some(4096), None, WebP, Inside, 80.0),
    w("bomb-50mp-rgba-png", "bomb-50mp.png", Some(4096), None, Png, Inside, 80.0),
    // AVIF encoder memory grows with output pixels.
    w("large-avif-2048", "large.jpg", Some(2048), None, Avif, Inside, 60.0),
    w("large-avif-4096", "large.jpg", Some(4096), None, Avif, Inside, 60.0),
    w("rotated-jpeg-full", "rotated.jpg", None, None, Jpeg, Inside, 80.0),
    w("alpha-png-avif-800", "alpha.png", Some(800), None, Avif, Inside, 60.0),
    w("alpha-png-avif-full", "alpha.png", None, None, Avif, Inside, 60.0),
    // High-entropy (noise) images: the encoded output is about as large as the raw
    // pixels, so the output buffer, not the encoder state, sets the peak.
    w("noise-png-png-full", "noise.png", None, None, Png, Inside, 80.0),
    w("noise-jpeg-q100-full", "noise.jpg", None, None, Jpeg, Inside, 100.0),
    w("noise-jpeg-q90-full", "noise.jpg", None, None, Jpeg, Inside, 90.0),
    w("noise-jpeg-q80-full", "noise.jpg", None, None, Jpeg, Inside, 80.0),
    w("noise-jpeg-q50-full", "noise.jpg", None, None, Jpeg, Inside, 50.0),
    w("noise-png-jpeg-q80-full", "noise.png", None, None, Jpeg, Inside, 80.0),
    w("noise-png-contain-png", "noise.png", Some(4096), Some(3072), Png, Contain, 80.0),
    w("noise-webp-full", "noise.png", None, None, WebP, Inside, 100.0),
    w("noise-webp-q80-full", "noise.png", None, None, WebP, Inside, 80.0),
    w("noise-webp-q80-1200", "noise.png", Some(1200), None, WebP, Inside, 80.0),
    w("noise-avif-1200", "noise.png", Some(1200), None, Avif, Inside, 80.0),
    // contain + JPEG with alpha: RGBA canvas, then the flattened RGB copy.
    w("alpha-contain-jpeg", "alpha.png", Some(4096), Some(3072), Jpeg, Contain, 90.0),
];

// ── Fixtures ─────────────────────────────────────────────────────────────────

fn make_fixtures(corpus: &Path, out: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use image::imageops::FilterType;
    use image::{DynamicImage, ImageFormat};
    std::fs::create_dir_all(out)?;
    let load = |name: &str| image::open(corpus.join(name));

    // medium: a real 12 MP camera JPEG, copied byte for byte.
    std::fs::copy(corpus.join("fruits.jpg"), out.join("medium.jpg"))?;
    // large: 24 MP (6000x4000) JPEG q90 upscaled from a real photo.
    let cat = load("cat.jpg")?;
    let large = cat.resize_exact(6000, 4000, FilterType::Lanczos3);
    let mut f = std::fs::File::create(out.join("large.jpg"))?;
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, 90).encode_image(&large)?;
    // small: 640 px wide JPEG.
    let bridge = load("bridge.jpg")?;
    let small = bridge.resize(640, 640, FilterType::Lanczos3);
    let mut f = std::fs::File::create(out.join("small.jpg"))?;
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, 85).encode_image(&small)?;
    // alpha: 2400x1600 RGBA PNG, photo inside a soft-edged ellipse.
    let fruits = load("fruits.jpg")?.resize_exact(2400, 1600, FilterType::Lanczos3);
    let rgb = fruits.to_rgb8();
    let alpha = image::RgbaImage::from_fn(2400, 1600, |x, y| {
        let p = rgb.get_pixel(x, y);
        let dx = (f64::from(x) - 1200.0) / 1100.0;
        let dy = (f64::from(y) - 800.0) / 700.0;
        let d = (dx * dx + dy * dy).sqrt();
        let a = ((1.0 - d) * 8.0).clamp(0.0, 1.0) * 255.0;
        image::Rgba([p[0], p[1], p[2], a as u8])
    });
    DynamicImage::ImageRgba8(alpha).save_with_format(out.join("alpha.png"), ImageFormat::Png)?;
    // input.webp: lossy WebP q90 of a real photo (3264x2448).
    let opts = OptimizeOptions {
        quality: 90.0,
        format: OutputFormat::WebP,
        ..OptimizeOptions::default()
    };
    let webp = optimize(
        &std::fs::read(corpus.join("bridge.jpg"))?,
        &opts,
        &Limits::default(),
    )?;
    std::fs::write(out.join("input.webp"), webp.data)?;
    // bomb-50mp.png: 8660x5773 RGBA (49.99 MP, just under the 50 MP default limit),
    // a smooth gradient with soft alpha, so the file stays small.
    let bomb = image::RgbaImage::from_fn(8660, 5773, |x, y| {
        image::Rgba([(x / 34) as u8, (y / 23) as u8, 128, ((x + y) / 57) as u8])
    });
    DynamicImage::ImageRgba8(bomb).save_with_format(out.join("bomb-50mp.png"), ImageFormat::Png)?;
    // noise: deterministic RGB noise (xorshift32). noise.png is 2900x2900 (~24 MiB,
    // just under the default 25 MiB MAX_SOURCE_BYTES); noise.jpg is 4000x3000 q100.
    let mut state = 0x9E37_79B9u32;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state.to_le_bytes()
    };
    let noise = image::RgbImage::from_fn(2900, 2900, |_, _| {
        let b = next();
        image::Rgb([b[0], b[1], b[2]])
    });
    DynamicImage::ImageRgb8(noise).save_with_format(out.join("noise.png"), ImageFormat::Png)?;
    let noise = image::RgbImage::from_fn(4000, 3000, |_, _| {
        let b = next();
        image::Rgb([b[0], b[1], b[2]])
    });
    let mut f = std::fs::File::create(out.join("noise.jpg"))?;
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, 100).encode_image(&noise)?;
    Ok(())
}

// ── Measurement ──────────────────────────────────────────────────────────────

fn run_one(fixtures: &Path, wl: &Workload, iterations: usize) -> String {
    let Ok(input) = std::fs::read(fixtures.join(wl.file)) else {
        eprintln!("skip {} ({} missing)", wl.name, wl.file);
        std::process::exit(2);
    };
    let options = OptimizeOptions {
        quality: wl.quality,
        width: wl.width,
        height: wl.height,
        format: wl.format,
        fit: wl.fit,
        ..OptimizeOptions::default()
    };
    let limits = Limits::default();
    let estimate = estimate_memory(&input, &options, &limits).expect("estimate succeeds");
    let mut times = Vec::with_capacity(iterations);
    let cpu_start = cpu_ms();
    let mut out_len = 0;
    let mut out_cap = 0;
    let mut dims = (0, 0);
    let mut peak_heap = 0;
    let mut total = 0;
    let mut count = 0;
    for i in 0..iterations {
        let base_live = LIVE.load(Ordering::Relaxed);
        PEAK.store(base_live, Ordering::Relaxed);
        let base_total = TOTAL.load(Ordering::Relaxed);
        let base_count = COUNT.load(Ordering::Relaxed);
        let t = Instant::now();
        let out = optimize(&input, &options, &limits).expect("optimize succeeds");
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        if i == 0 {
            peak_heap = PEAK.load(Ordering::Relaxed) - base_live;
            total = TOTAL.load(Ordering::Relaxed) - base_total;
            count = COUNT.load(Ordering::Relaxed) - base_count;
            out_len = out.data.len();
            out_cap = out.data.capacity();
            if let Ok(dir) = std::env::var("MEMPROFILE_DUMP") {
                let ext = out.mime.trim_start_matches("image/");
                std::fs::write(
                    Path::new(&dir).join(format!("{}.{ext}", wl.name)),
                    &out.data,
                )
                .expect("dump dir is writable");
            }
            dims = (out.width, out.height);
        }
    }
    let cpu_per_image = (cpu_ms() - cpu_start) / iterations as f64;
    times.sort_by(f64::total_cmp);
    let median = times[times.len() / 2];
    format!(
        "{{\"name\":\"{}\",\"input_bytes\":{},\"peak_heap\":{},\"total_alloc\":{},\"alloc_count\":{},\"peak_rss\":{},\"median_ms\":{:.1},\"min_ms\":{:.1},\"out_bytes\":{},\"out_capacity\":{},\"out_w\":{},\"out_h\":{},\"estimate\":{},\"cpu_ms\":{:.1}}}",
        wl.name,
        input.len(),
        peak_heap,
        total,
        count,
        peak_rss_bytes(),
        median,
        times[0],
        out_len,
        out_cap,
        dims.0,
        dims.1,
        estimate,
        cpu_per_image
    )
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn mib(v: &serde_json::Value, k: &str) -> f64 {
    v[k].as_f64().unwrap_or(0.0) / 1_048_576.0
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let fixtures = PathBuf::from(arg(&args, "--fixtures").ok_or("--fixtures DIR required")?);
    if args.iter().any(|a| a == "--make-fixtures") {
        let corpus = PathBuf::from(arg(&args, "--corpus").ok_or("--corpus DIR required")?);
        make_fixtures(&corpus, &fixtures)?;
        eprintln!("fixtures written to {}", fixtures.display());
        return Ok(());
    }
    let iterations: usize = arg(&args, "--iterations")
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(5);

    if let Some(only) = arg(&args, "--only") {
        let wl = WORKLOADS
            .iter()
            .find(|w| w.name == only)
            .ok_or("unknown workload")?;
        println!("{}", run_one(&fixtures, wl, iterations));
        return Ok(());
    }

    // Driver: one child process per workload so peak RSS is per workload.
    let exe = std::env::current_exe()?;
    let filter = arg(&args, "--filter");
    let mut rows = Vec::new();
    println!(
        "| workload | in KiB | peak heap MiB | estimate MiB | total alloc MiB | allocs | peak RSS MiB | median ms | CPU ms | out KiB | out size |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|");
    let check = args.iter().any(|a| a == "--check-estimate");
    let mut under = Vec::new();
    for wl in WORKLOADS {
        if filter.as_deref().is_some_and(|f| !wl.name.contains(f)) {
            continue;
        }
        let out = Command::new(&exe)
            .args(["--fixtures"])
            .arg(&fixtures)
            .args(["--iterations", &iterations.to_string(), "--only", wl.name])
            .output()?;
        if !out.status.success() {
            eprintln!(
                "{} failed: {}",
                wl.name,
                String::from_utf8_lossy(&out.stderr)
            );
            continue;
        }
        let line = String::from_utf8(out.stdout)?;
        let v: serde_json::Value = serde_json::from_str(line.trim())?;
        println!(
            "| {} | {:.0} | {:.1} | {:.1} | {:.1} | {} | {:.1} | {:.1} | {:.1} | {:.1} | {}x{} |",
            wl.name,
            v["input_bytes"].as_f64().unwrap_or(0.0) / 1024.0,
            mib(&v, "peak_heap"),
            mib(&v, "estimate"),
            mib(&v, "total_alloc"),
            v["alloc_count"],
            mib(&v, "peak_rss"),
            v["median_ms"].as_f64().unwrap_or(0.0),
            v["cpu_ms"].as_f64().unwrap_or(0.0),
            v["out_bytes"].as_f64().unwrap_or(0.0) / 1024.0,
            v["out_w"],
            v["out_h"]
        );
        // The heap counters miss C allocations (libwebp). For WebP, the memory RSS
        // adds over the Rust heap peak (libwebp plus allocator retention) must fit
        // in the estimate's WebP encoder term. Other formats are pure Rust.
        let estimate = v["estimate"].as_u64().unwrap_or(0);
        let c_heap_over = matches!(wl.format, WebP) && {
            let px = v["out_w"].as_u64().unwrap_or(0) * v["out_h"].as_u64().unwrap_or(0);
            let term = px * 10 + px * (wl.quality * 28.0).round() as u64 / 100;
            let extra = v["peak_rss"]
                .as_u64()
                .unwrap_or(0)
                .saturating_sub(v["peak_heap"].as_u64().unwrap_or(0))
                .saturating_sub(v["input_bytes"].as_u64().unwrap_or(0))
                .saturating_sub(RSS_BASELINE_BYTES);
            extra > term
        };
        if Some(estimate) < v["peak_heap"].as_u64() || c_heap_over {
            under.push(wl.name);
        }
        rows.push(v);
    }
    if check && !under.is_empty() {
        return Err(format!("estimate_memory is below the measured peak for: {under:?}").into());
    }
    if let Some(path) = arg(&args, "--json") {
        std::fs::write(path, serde_json::to_string_pretty(&rows)?)?;
    }
    Ok(())
}
