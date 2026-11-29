use napi::bindgen_prelude::{AsyncTask, Buffer};
use napi::{Env, Task};
use napi_derive::napi;
use rayon::prelude::*;
use snapbolt_core::{
    estimate_memory as core_estimate_memory, optimize as core_optimize, optimize_buffer, Fit,
    Limits, OptimizeOptions, Optimized, OutputFormat,
};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use walkdir::WalkDir;

fn parse_format(format: Option<&str>) -> napi::Result<OutputFormat> {
    match format {
        None | Some("webp") | Some("auto") => Ok(OutputFormat::WebP),
        Some("avif") => Ok(OutputFormat::Avif),
        Some("jpeg") | Some("jpg") => Ok(OutputFormat::Jpeg),
        Some("png") => Ok(OutputFormat::Png),
        Some(other) => Err(napi::Error::from_reason(format!(
            "Unsupported output format: {other}"
        ))),
    }
}

fn parse_background(hex: &str) -> napi::Result<[u8; 3]> {
    let h = hex.strip_prefix('#').unwrap_or(hex);
    let bad = || napi::Error::from_reason(format!("Invalid background colour: {hex}"));
    if h.len() != 6 || !h.is_ascii() {
        return Err(bad());
    }
    let byte =
        |i: usize| u8::from_str_radix(h.get(i..i + 2).ok_or_else(bad)?, 16).map_err(|_| bad());
    Ok([byte(0)?, byte(2)?, byte(4)?])
}

/// Runs `f`, turning a panic into a JS error: a panic must never unwind across the
/// N-API boundary (synchronous exports run on the JavaScript thread, so an abort
/// there would take the whole Node.js process down).
fn guarded<T>(f: impl FnOnce() -> napi::Result<T>) -> napi::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| {
        Err(napi::Error::from_reason(
            "Internal error while processing image",
        ))
    })
}

/// A width/height/limit from JavaScript: a whole number from 1 to `max`. N-API's
/// u32 conversion would wrap -1 to 4294967295 and truncate 4.9 to 4.
fn whole(name: &str, value: Option<f64>, max: u32) -> napi::Result<Option<u32>> {
    match value {
        None => Ok(None),
        Some(v) if v.is_finite() && v.fract() == 0.0 && v >= 1.0 && v <= f64::from(max) => {
            // Checked above: a whole number within 1..=max, so the cast is exact.
            Ok(Some(v as u32))
        }
        Some(v) => Err(napi::Error::from_reason(format!(
            "{name} must be a whole number from 1 to {max} (got {v})"
        ))),
    }
}

/// Largest accepted `maxOutputDimension`, and the bound for `width`/`height`
/// before the core's own (usually lower) limit applies: the decoder's limit.
const MAX_DIMENSION: u32 = 16_384;

/// Optimize a single image buffer synchronously (blocks the calling thread).
/// Prefer the asynchronous `optimize()`.
/// Returns the encoded bytes (WebP by default, or `avif`, `jpeg`, `png`).
/// Throws on invalid input, options outside the core limits, or an unknown format.
#[napi]
pub fn optimize_image(
    input: Buffer,
    quality: Option<f64>,
    width: Option<f64>,
    height: Option<f64>,
    format: Option<String>,
) -> napi::Result<Buffer> {
    let options = OptimizeOptions {
        quality: quality.unwrap_or(80.0) as f32,
        width: whole("width", width, MAX_DIMENSION)?,
        height: whole("height", height, MAX_DIMENSION)?,
        format: parse_format(format.as_deref())?,
        ..OptimizeOptions::default()
    };
    guarded(|| match optimize_buffer(&input, &options) {
        Ok((data, _)) => Ok(data.into()),
        Err(e) => Err(napi::Error::from_reason(e.to_string())),
    })
}

/// Options for `optimize()`.
#[napi(object)]
pub struct OptimizeInput {
    /// 1-100, default 80.
    pub quality: Option<f64>,
    pub width: Option<f64>,
    pub height: Option<f64>,
    /// `webp` (default) | `avif` | `jpeg` | `png`.
    pub format: Option<String>,
    /// `inside` (default) | `cover` | `contain` | `fill`.
    pub fit: Option<String>,
    /// Allow output larger than the source. Default false.
    pub enlarge: Option<bool>,
    /// `#rrggbb` used to flatten transparency for JPEG. Default `#ffffff`.
    pub background: Option<String>,
    /// Largest source image (width × height). Default 50,000,000.
    pub max_input_pixels: Option<f64>,
    /// Largest allowed width/height, up to 16384. Default 4096.
    pub max_output_dimension: Option<f64>,
    /// Largest AVIF output (width × height), checked from the header before
    /// decoding. Default 16,777,216 (4096 × 4096). 0 turns AVIF output off.
    pub max_avif_output_pixels: Option<f64>,
}

/// Result of `optimize()`.
#[napi(object)]
pub struct OptimizeOutput {
    pub data: Buffer,
    pub mime: String,
    pub width: u32,
    pub height: u32,
}

/// `optimize()` jobs currently computing on the libuv threadpool.
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

/// Returns freed heap memory to the OS when the last running job finishes.
/// glibc keeps freed memory in per-thread arenas, so after a burst the process
/// otherwise stays at its peak RSS indefinitely. musl and macOS already return
/// large allocations on free.
fn release_free_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim has no preconditions; it is thread-safe and only
    // releases memory that is already free.
    unsafe {
        libc::malloc_trim(0);
    }
}

pub struct OptimizeTask {
    input: Vec<u8>,
    options: OptimizeOptions,
    limits: Limits,
}

impl Task for OptimizeTask {
    type Output = Optimized;
    type JsValue = OptimizeOutput;

    fn compute(&mut self) -> napi::Result<Optimized> {
        // Runs on the libuv threadpool. A panic must not cross the FFI boundary.
        IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
        let input = std::mem::take(&mut self.input);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            core_optimize(&input, &self.options, &self.limits)
        }));
        // The input copy is not needed for `resolve`: free it on this thread now.
        drop(input);
        if IN_FLIGHT.fetch_sub(1, Ordering::SeqCst) == 1 {
            release_free_memory();
        }
        match result {
            Ok(Ok(out)) => Ok(out),
            Ok(Err(e)) => Err(napi::Error::from_reason(e.to_string())),
            Err(_) => Err(napi::Error::from_reason(
                "Internal error while processing image",
            )),
        }
    }

    fn resolve(&mut self, _env: Env, out: Optimized) -> napi::Result<OptimizeOutput> {
        Ok(OptimizeOutput {
            data: out.data.into(),
            mime: out.mime.to_string(),
            width: out.width,
            height: out.height,
        })
    }
}

/// Converts `optimize()` options into core options and limits.
fn parse_input(options: Option<OptimizeInput>) -> napi::Result<(OptimizeOptions, Limits)> {
    let o = options.unwrap_or(OptimizeInput {
        quality: None,
        width: None,
        height: None,
        format: None,
        fit: None,
        enlarge: None,
        background: None,
        max_input_pixels: None,
        max_output_dimension: None,
        max_avif_output_pixels: None,
    });
    let fit = match o.fit.as_deref() {
        None => Fit::Inside,
        Some(v) => {
            Fit::parse(v).ok_or_else(|| napi::Error::from_reason(format!("Invalid fit: {v}")))?
        }
    };
    let mut limits = Limits::default();
    if let Some(p) = o.max_input_pixels {
        if !p.is_finite() || p < 1.0 {
            return Err(napi::Error::from_reason(
                "maxInputPixels must be a positive number",
            ));
        }
        limits.max_input_pixels = p as u64;
    }
    if let Some(d) = whole("maxOutputDimension", o.max_output_dimension, MAX_DIMENSION)? {
        limits.max_output_dimension = d;
    }
    if let Some(p) = o.max_avif_output_pixels {
        if !p.is_finite() || p < 0.0 {
            return Err(napi::Error::from_reason(
                "maxAvifOutputPixels must be a non-negative number",
            ));
        }
        // Finite and non-negative: the cast saturates at u64::MAX and truncates the fraction.
        limits.max_avif_output_pixels = p as u64;
    }
    let options = OptimizeOptions {
        quality: o.quality.unwrap_or(80.0) as f32,
        width: whole("width", o.width, MAX_DIMENSION)?,
        height: whole("height", o.height, MAX_DIMENSION)?,
        format: parse_format(o.format.as_deref())?,
        fit,
        enlarge: o.enlarge.unwrap_or(false),
        background: match o.background.as_deref() {
            Some(bg) => parse_background(bg)?,
            None => [255, 255, 255],
        },
    };
    Ok((options, limits))
}

/// Optimize an image off the main thread (libuv threadpool).
/// Applies EXIF orientation, converts to sRGB, strips metadata.
#[napi(ts_return_type = "Promise<OptimizeOutput>")]
pub fn optimize(
    input: Buffer,
    options: Option<OptimizeInput>,
) -> napi::Result<AsyncTask<OptimizeTask>> {
    let (options, limits) = parse_input(options)?;
    // Copy the input: the worker thread must not read memory that JavaScript can
    // still mutate while the job runs.
    Ok(AsyncTask::new(OptimizeTask {
        input: input.to_vec(),
        options,
        limits,
    }))
}

/// Estimated peak memory in bytes that `optimize(input, options)` will allocate,
/// read from the image header only (no pixels are decoded). For admission control:
/// bound the total estimate of concurrent jobs. Throws the same validation errors
/// as `optimize()` (invalid options, unsupported or oversized image).
#[napi]
pub fn estimate_memory(input: Buffer, options: Option<OptimizeInput>) -> napi::Result<f64> {
    let (options, limits) = parse_input(options)?;
    // Runs on the JavaScript thread (header-only) on untrusted bytes: guard it.
    let bytes = guarded(|| {
        core_estimate_memory(&input, &options, &limits)
            .map_err(|e| napi::Error::from_reason(e.to_string()))
    })?;
    // Estimates are far below 2^53, so the conversion to a JS number is exact.
    Ok(bytes as f64)
}

#[napi]
pub fn optimize_directory(path_str: String) -> u32 {
    let path = Path::new(&path_str);

    // Collect all image paths first
    let entries: Vec<_> = WalkDir::new(path)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| {
            let p = e.path();
            if let Some(ext) = p.extension() {
                let ext = ext.to_string_lossy().to_lowercase();
                ext == "png" || ext == "jpg" || ext == "jpeg"
            } else {
                false
            }
        })
        .collect();

    let count = entries.len();

    // Process in parallel using Rayon
    entries.par_iter().for_each(|entry| {
        let path = entry.path();
        // A panic in one file must not unwind out of rayon and across N-API.
        let _ = std::panic::catch_unwind(|| {
            if let Ok(data) = fs::read(path) {
                let options = OptimizeOptions::default();
                if let Ok((optimized, _mime)) = optimize_buffer(&data, &options) {
                    let mut new_path = path.to_path_buf();
                    new_path.set_extension("webp");
                    let _ = fs::write(new_path, optimized);
                }
            }
        });
    });

    count as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn test_optimize_directory_empty() {
        let dir = tempdir().unwrap();
        let count = optimize_directory(dir.path().to_str().unwrap().to_string());
        assert_eq!(count, 0);
    }

    #[test]
    fn test_optimize_directory_with_images() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.png");
        fs::write(file_path, b"fake-png-data").unwrap();

        let count = optimize_directory(dir.path().to_str().unwrap().to_string());
        // Since we are using fake data, the core optimizer will fail to decode it,
        // but the scanner should still count 1 file.
        assert_eq!(count, 1);
    }

    #[test]
    fn test_optimize_directory_skips_non_images() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("notes.txt"), b"hello").unwrap();
        fs::write(dir.path().join("data.json"), b"{}").unwrap();
        fs::write(dir.path().join("style.css"), b"body{}").unwrap();

        let count = optimize_directory(dir.path().to_str().unwrap().to_string());
        assert_eq!(count, 0);
    }

    #[test]
    fn test_optimize_directory_counts_jpg_and_jpeg() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.jpg"), b"fake").unwrap();
        fs::write(dir.path().join("b.jpeg"), b"fake").unwrap();
        fs::write(dir.path().join("c.png"), b"fake").unwrap();

        let count = optimize_directory(dir.path().to_str().unwrap().to_string());
        assert_eq!(count, 3);
    }

    #[test]
    fn test_optimize_directory_recurses_into_subdirectories() {
        let dir = tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("deep.png"), b"fake").unwrap();
        fs::write(dir.path().join("top.png"), b"fake").unwrap();

        let count = optimize_directory(dir.path().to_str().unwrap().to_string());
        assert_eq!(count, 2);
    }

    #[test]
    fn test_optimize_directory_valid_png_writes_webp_file() {
        // Minimal 1×1 red-pixel PNG (same as core tests)
        const MINIMAL_PNG: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];

        let dir = tempdir().unwrap();
        let src = dir.path().join("real.png");
        fs::write(&src, MINIMAL_PNG).unwrap();

        optimize_directory(dir.path().to_str().unwrap().to_string());

        let webp_path = dir.path().join("real.webp");
        assert!(
            webp_path.exists(),
            "expected .webp output file to be written"
        );
        let webp_data = fs::read(&webp_path).unwrap();
        assert_eq!(&webp_data[0..4], b"RIFF");
        assert_eq!(&webp_data[8..12], b"WEBP");
    }
}
