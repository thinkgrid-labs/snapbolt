//! Core image pipeline for Snapbolt: decode → validate → resize → encode.
//!
//! Every entry point validates its input against [`Limits`] before decoding, so
//! untrusted bytes cannot force unbounded allocations, and every successful
//! result is verified to actually be in the requested output format.

use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader};
use std::io::Cursor;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum OptimizerError {
    #[error("Failed to decode image: {0}")]
    DecodeError(String),
    #[error("Failed to encode image: {0}")]
    EncodeError(String),
    /// The requested output format has no encoder in this build.
    #[error("Unsupported format")]
    UnsupportedFormat,
    #[error("AVIF encode error: {0}")]
    AvifError(String),
    /// The input is a recognised image format that Snapbolt does not accept.
    #[error("Unsupported input format: {0}")]
    UnsupportedInput(String),
    /// The input image exceeds [`Limits`].
    #[error("Image too large: {width}x{height}")]
    ImageTooLarge { width: u32, height: u32 },
    /// Requested output width/height is zero or above [`Limits::max_output_dimension`].
    #[error("Invalid dimensions: {0}")]
    InvalidDimensions(String),
    /// Quality is not a finite number in 1..=100.
    #[error("Invalid quality: {0}")]
    InvalidQuality(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
pub enum OutputFormat {
    #[default]
    WebP,
    Avif,
    Jpeg,
    Png,
}

impl OutputFormat {
    /// MIME type of this output format.
    pub fn mime(self) -> &'static str {
        match self {
            OutputFormat::WebP => "image/webp",
            OutputFormat::Avif => "image/avif",
            OutputFormat::Jpeg => "image/jpeg",
            OutputFormat::Png => "image/png",
        }
    }
}

pub struct OptimizeOptions {
    pub quality: f32,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub format: OutputFormat,
}

impl Default for OptimizeOptions {
    fn default() -> Self {
        Self {
            quality: 80.0,
            width: None,
            height: None,
            format: OutputFormat::default(),
        }
    }
}

/// Resource limits applied before and during decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Maximum `width * height` of the source image.
    pub max_input_pixels: u64,
    /// Maximum source width or height.
    pub max_input_dimension: u32,
    /// Maximum requested output width or height.
    pub max_output_dimension: u32,
    /// Maximum bytes the decoder may allocate.
    pub max_alloc_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_input_pixels: 50_000_000,
            max_input_dimension: 16_384,
            max_output_dimension: 4_096,
            max_alloc_bytes: 512 * 1024 * 1024,
        }
    }
}

/// Identifies an encoded image by its magic bytes. Returns the MIME type for
/// the formats Snapbolt reads or writes, or `None`.
pub fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, ..] => Some("image/png"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        [_, _, _, _, b'f', b't', b'y', b'p', b'a', b'v', b'i', b'f' | b's', ..] => {
            Some("image/avif")
        }
        _ => None,
    }
}

/// Pure-Rust AVIF encoder via ravif + rav1e.
#[cfg(feature = "avif")]
fn encode_avif(img: &DynamicImage, quality: f32) -> Result<Vec<u8>, OptimizerError> {
    use rgb::FromSlice;
    let rgba = img.to_rgba8();
    let width =
        usize::try_from(rgba.width()).map_err(|e| OptimizerError::AvifError(e.to_string()))?;
    let height =
        usize::try_from(rgba.height()).map_err(|e| OptimizerError::AvifError(e.to_string()))?;
    let pixels: &[rgb::RGBA8] = rgba.as_raw().as_rgba();
    let result = ravif::Encoder::new()
        .with_quality(quality)
        .with_speed(6)
        .encode_rgba(ravif::Img::new(pixels, width, height))
        .map_err(|e| OptimizerError::AvifError(e.to_string()))?;
    Ok(result.avif_file)
}

fn validate_options(options: &OptimizeOptions, limits: &Limits) -> Result<(), OptimizerError> {
    if !options.quality.is_finite() || !(1.0..=100.0).contains(&options.quality) {
        return Err(OptimizerError::InvalidQuality(format!(
            "{} (expected 1-100)",
            options.quality
        )));
    }
    for (name, value) in [("width", options.width), ("height", options.height)] {
        if let Some(v) = value {
            if v == 0 || v > limits.max_output_dimension {
                return Err(OptimizerError::InvalidDimensions(format!(
                    "{name}={v} (expected 1-{})",
                    limits.max_output_dimension
                )));
            }
        }
    }
    Ok(())
}

/// Decodes `input` after checking its format and header dimensions against `limits`.
fn decode_limited(input: &[u8], limits: &Limits) -> Result<DynamicImage, OptimizerError> {
    let reader = ImageReader::new(Cursor::new(input))
        .with_guessed_format()
        .map_err(|e| OptimizerError::DecodeError(e.to_string()))?;
    match reader.format() {
        Some(ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP) => {}
        Some(other) => return Err(OptimizerError::UnsupportedInput(format!("{other:?}"))),
        None => {
            return Err(OptimizerError::DecodeError(
                "The image format could not be determined".into(),
            ))
        }
    }

    // Header-only pass: reject oversized images before allocating pixel buffers.
    let (w, h) = ImageReader::new(Cursor::new(input))
        .with_guessed_format()
        .map_err(|e| OptimizerError::DecodeError(e.to_string()))?
        .into_dimensions()
        .map_err(|e| OptimizerError::DecodeError(e.to_string()))?;
    let pixels = u64::from(w).saturating_mul(u64::from(h));
    if w > limits.max_input_dimension
        || h > limits.max_input_dimension
        || pixels > limits.max_input_pixels
    {
        return Err(OptimizerError::ImageTooLarge {
            width: w,
            height: h,
        });
    }

    let mut decode_limits = image::Limits::default();
    decode_limits.max_image_width = Some(limits.max_input_dimension);
    decode_limits.max_image_height = Some(limits.max_input_dimension);
    decode_limits.max_alloc = Some(limits.max_alloc_bytes);
    let mut reader = reader;
    reader.limits(decode_limits);
    reader.decode().map_err(|e| match e {
        image::ImageError::Limits(_) => OptimizerError::ImageTooLarge {
            width: w,
            height: h,
        },
        other => OptimizerError::DecodeError(other.to_string()),
    })
}

/// Converts to 8-bit RGB, or RGBA when the source has an alpha channel.
/// Encoders such as libwebp only accept these two layouts.
fn to_rgb_or_rgba8(img: DynamicImage) -> DynamicImage {
    match img {
        DynamicImage::ImageRgb8(_) | DynamicImage::ImageRgba8(_) => img,
        other if other.color().has_alpha() => DynamicImage::ImageRgba8(other.to_rgba8()),
        other => DynamicImage::ImageRgb8(other.to_rgb8()),
    }
}

/// Optimizes an image buffer with [`Limits::default()`]. Returns (encoded_bytes, mime_type).
pub fn optimize_buffer(
    input: &[u8],
    options: &OptimizeOptions,
) -> Result<(Vec<u8>, &'static str), OptimizerError> {
    optimize_buffer_with_limits(input, options, &Limits::default())
}

/// Optimizes an image buffer. Returns (encoded_bytes, mime_type).
///
/// # Errors
/// Returns an error when the options are invalid, the input is not a JPEG/PNG/WebP
/// image within `limits`, the requested format has no encoder in this build, or the
/// encoder output does not match the requested format. It never returns the input
/// unchanged.
pub fn optimize_buffer_with_limits(
    input: &[u8],
    options: &OptimizeOptions,
    limits: &Limits,
) -> Result<(Vec<u8>, &'static str), OptimizerError> {
    validate_options(options, limits)?;
    let img = decode_limited(input, limits)?;

    // Resize preserving aspect ratio (Lanczos3).
    let img = match (options.width, options.height) {
        (Some(w), Some(h)) => img.resize(w, h, FilterType::Lanczos3),
        (Some(w), None) => img.resize(w, u32::MAX, FilterType::Lanczos3),
        (None, Some(h)) => img.resize(u32::MAX, h, FilterType::Lanczos3),
        (None, None) => img,
    };

    let data = encode(img, options)?;
    let expected = options.format.mime();
    match sniff_mime(&data) {
        Some(actual) if actual == expected => Ok((data, expected)),
        actual => Err(OptimizerError::EncodeError(format!(
            "encoder produced {} instead of {expected}",
            actual.unwrap_or("unknown data")
        ))),
    }
}

fn encode(img: DynamicImage, options: &OptimizeOptions) -> Result<Vec<u8>, OptimizerError> {
    match options.format {
        OutputFormat::WebP => {
            // Lossy WebP needs libwebp (C FFI), only available with the `native` feature.
            #[cfg(feature = "native")]
            {
                let img = to_rgb_or_rgba8(img);
                let encoder = webp::Encoder::from_image(&img)
                    .map_err(|e| OptimizerError::EncodeError(e.to_string()))?;
                Ok(encoder.encode(options.quality).to_vec())
            }
            #[cfg(not(feature = "native"))]
            {
                let _ = img;
                Err(OptimizerError::UnsupportedFormat)
            }
        }
        OutputFormat::Avif => {
            #[cfg(feature = "avif")]
            {
                encode_avif(&img, options.quality)
            }
            #[cfg(not(feature = "avif"))]
            {
                let _ = img;
                Err(OptimizerError::UnsupportedFormat)
            }
        }
        OutputFormat::Jpeg => {
            // JPEG has no alpha channel; flatten to RGB first.
            let rgb = DynamicImage::ImageRgb8(img.to_rgb8());
            let mut out = Cursor::new(Vec::new());
            // validate_options guarantees 1.0..=100.0, so the cast is lossless after rounding.
            let quality = options.quality.round().clamp(1.0, 100.0) as u8;
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
            encoder
                .encode_image(&rgb)
                .map_err(|e| OptimizerError::EncodeError(e.to_string()))?;
            Ok(out.into_inner())
        }
        OutputFormat::Png => {
            let img = to_rgb_or_rgba8(img);
            let mut out = Cursor::new(Vec::new());
            img.write_to(&mut out, ImageFormat::Png)
                .map_err(|e| OptimizerError::EncodeError(e.to_string()))?;
            Ok(out.into_inner())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Minimal 1x1 Red Pixel PNG
    const MINIMAL_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn test_optimize_buffer_valid_png() {
        let options = OptimizeOptions {
            quality: 50.0,
            ..OptimizeOptions::default()
        };
        let result = optimize_buffer(MINIMAL_PNG, &options);

        // Default format is WebP: real WebP with libwebp, otherwise an explicit error —
        // never the input bytes passed through under a wrong MIME type.
        #[cfg(feature = "native")]
        {
            let (data, mime) = result.unwrap();
            assert_eq!(mime, "image/webp");
            assert_eq!(sniff_mime(&data), Some("image/webp"));
        }
        #[cfg(not(feature = "native"))]
        assert!(matches!(result, Err(OptimizerError::UnsupportedFormat)));
    }

    #[cfg(feature = "native")]
    #[test]
    fn test_optimize_buffer_quality_impact() {
        let input = png_bytes(&gradient(256, 256));
        let opt_high = OptimizeOptions {
            quality: 90.0,
            ..OptimizeOptions::default()
        };
        let (res_high, _) = optimize_buffer(&input, &opt_high).unwrap();
        let opt_low = OptimizeOptions {
            quality: 10.0,
            ..OptimizeOptions::default()
        };
        let (res_low, _) = optimize_buffer(&input, &opt_low).unwrap();
        assert!(res_low.len() < res_high.len());
    }

    #[test]
    fn test_optimize_buffer_invalid_data() {
        let options = OptimizeOptions::default();
        let invalid_data = &[0, 1, 2, 3];
        let result = optimize_buffer(invalid_data, &options);
        assert!(matches!(result, Err(OptimizerError::DecodeError(_))));
    }

    #[test]
    fn test_unsupported_format() {
        let options = OptimizeOptions::default();
        let empty_data = &[];
        let result = optimize_buffer(empty_data, &options);
        assert!(result.is_err());
    }

    #[test]
    fn test_jpeg_output() {
        let options = OptimizeOptions {
            quality: 75.0,
            format: OutputFormat::Jpeg,
            ..OptimizeOptions::default()
        };
        let (data, mime) = optimize_buffer(MINIMAL_PNG, &options).unwrap();
        assert_eq!(mime, "image/jpeg");
        assert_eq!(&data[0..2], &[0xFF, 0xD8]);
    }

    #[test]
    fn test_png_output() {
        let options = OptimizeOptions {
            format: OutputFormat::Png,
            ..OptimizeOptions::default()
        };
        let (data, mime) = optimize_buffer(MINIMAL_PNG, &options).unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(&data[0..4], &[0x89, 0x50, 0x4E, 0x47]);
    }

    #[test]
    fn test_resize_with_width() {
        let options = OptimizeOptions {
            width: Some(1),
            format: OutputFormat::Jpeg,
            ..OptimizeOptions::default()
        };
        let result = optimize_buffer(MINIMAL_PNG, &options);
        assert!(result.is_ok());
    }

    #[cfg(feature = "avif")]
    #[test]
    fn test_resize_with_width_avif() {
        let options = OptimizeOptions {
            width: Some(1),
            format: OutputFormat::Avif,
            ..OptimizeOptions::default()
        };
        let result = optimize_buffer(MINIMAL_PNG, &options);
        assert!(result.is_ok());
    }

    #[test]
    fn test_resize_with_height_only() {
        let options = OptimizeOptions {
            height: Some(1),
            format: OutputFormat::Png,
            ..OptimizeOptions::default()
        };
        let result = optimize_buffer(MINIMAL_PNG, &options);
        assert!(result.is_ok());
    }

    #[test]
    fn test_resize_with_both_dimensions() {
        let options = OptimizeOptions {
            width: Some(2),
            height: Some(2),
            format: OutputFormat::Jpeg,
            ..OptimizeOptions::default()
        };
        let (data, mime) = optimize_buffer(MINIMAL_PNG, &options).unwrap();
        assert_eq!(mime, "image/jpeg");
        assert!(!data.is_empty());
    }

    #[cfg(feature = "avif")]
    #[test]
    fn test_avif_output() {
        let options = OptimizeOptions {
            format: OutputFormat::Avif,
            ..OptimizeOptions::default()
        };
        let result = optimize_buffer(MINIMAL_PNG, &options);
        assert!(result.is_ok());
        let (data, mime) = result.unwrap();
        assert_eq!(mime, "image/avif");
        assert!(!data.is_empty());
    }

    #[cfg(not(feature = "avif"))]
    #[test]
    fn test_avif_returns_unsupported_without_feature() {
        let options = OptimizeOptions {
            format: OutputFormat::Avif,
            ..OptimizeOptions::default()
        };
        let result = optimize_buffer(MINIMAL_PNG, &options);
        assert!(matches!(result, Err(OptimizerError::UnsupportedFormat)));
    }

    #[test]
    fn test_jpeg_quality_boundary_high() {
        let options = OptimizeOptions {
            quality: 100.0,
            format: OutputFormat::Jpeg,
            ..OptimizeOptions::default()
        };
        let (data, mime) = optimize_buffer(MINIMAL_PNG, &options).unwrap();
        assert_eq!(mime, "image/jpeg");
        assert!(!data.is_empty());
    }

    #[test]
    fn test_jpeg_quality_boundary_low() {
        let options = OptimizeOptions {
            quality: 1.0,
            format: OutputFormat::Jpeg,
            ..OptimizeOptions::default()
        };
        let (data, mime) = optimize_buffer(MINIMAL_PNG, &options).unwrap();
        assert_eq!(mime, "image/jpeg");
        assert!(!data.is_empty());
    }

    #[test]
    fn test_empty_input_returns_decode_error() {
        let options = OptimizeOptions::default();
        let result = optimize_buffer(&[], &options);
        assert!(matches!(result, Err(OptimizerError::DecodeError(_))));
    }

    #[test]
    fn test_optimize_options_default_values() {
        let opts = OptimizeOptions::default();
        assert_eq!(opts.quality, 80.0);
        assert_eq!(opts.width, None);
        assert_eq!(opts.height, None);
        assert_eq!(opts.format, OutputFormat::WebP);
    }

    #[test]
    fn test_output_format_default_is_webp() {
        assert_eq!(OutputFormat::default(), OutputFormat::WebP);
    }

    // ── Helpers ──────────────────────────────────────────────────────────────

    fn gradient(w: u32, h: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
        }))
    }

    fn png_bytes(img: &DynamicImage) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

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

    /// A PNG header claiming `w`x`h` with no pixel data — a decompression-bomb probe.
    fn png_header_only(w: u32, h: u32) -> Vec<u8> {
        let mut ihdr = b"IHDR".to_vec();
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(&ihdr);
        out.extend_from_slice(&crc32(&ihdr).to_be_bytes());
        // Empty IDAT and IEND so the reader reaches the dimensions without pixel data.
        for chunk in [b"IDAT", b"IEND"] {
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(chunk);
            out.extend_from_slice(&crc32(chunk).to_be_bytes());
        }
        out
    }

    // ── Limits & validation ──────────────────────────────────────────────────

    #[test]
    fn rejects_oversized_input_before_decoding() {
        let bomb = png_header_only(100_000, 100_000);
        let options = OptimizeOptions {
            format: OutputFormat::Png,
            ..OptimizeOptions::default()
        };
        assert!(matches!(
            optimize_buffer(&bomb, &options),
            Err(OptimizerError::ImageTooLarge {
                width: 100_000,
                height: 100_000
            })
        ));
    }

    #[test]
    fn rejects_input_over_pixel_budget() {
        let input = png_bytes(&gradient(64, 64));
        let limits = Limits {
            max_input_pixels: 1_000,
            ..Limits::default()
        };
        let options = OptimizeOptions {
            format: OutputFormat::Png,
            ..OptimizeOptions::default()
        };
        assert!(matches!(
            optimize_buffer_with_limits(&input, &options, &limits),
            Err(OptimizerError::ImageTooLarge { .. })
        ));
    }

    #[test]
    fn rejects_zero_and_oversized_output_dimensions() {
        for (w, h) in [
            (Some(0), None),
            (None, Some(0)),
            (Some(5_000), None),
            (None, Some(4_097)),
        ] {
            let options = OptimizeOptions {
                width: w,
                height: h,
                format: OutputFormat::Png,
                ..OptimizeOptions::default()
            };
            assert!(
                matches!(
                    optimize_buffer(MINIMAL_PNG, &options),
                    Err(OptimizerError::InvalidDimensions(_))
                ),
                "{w:?}x{h:?}"
            );
        }
    }

    #[test]
    fn rejects_invalid_quality() {
        for q in [0.0, -1.0, 100.5, f32::NAN, f32::INFINITY] {
            let options = OptimizeOptions {
                quality: q,
                format: OutputFormat::Jpeg,
                ..OptimizeOptions::default()
            };
            assert!(
                matches!(
                    optimize_buffer(MINIMAL_PNG, &options),
                    Err(OptimizerError::InvalidQuality(_))
                ),
                "{q}"
            );
        }
    }

    #[test]
    fn rejects_unsupported_input_formats() {
        // Minimal BMP signature — recognised by `image`, not accepted by Snapbolt.
        let bmp = b"BM\x3a\x00\x00\x00\x00\x00\x00\x00\x36\x00\x00\x00";
        let result = optimize_buffer(bmp, &OptimizeOptions::default());
        assert!(
            matches!(
                result,
                Err(OptimizerError::UnsupportedInput(_)) | Err(OptimizerError::DecodeError(_))
            ),
            "{result:?}"
        );
    }

    #[test]
    fn truncated_input_is_a_decode_error_not_a_panic() {
        let full = png_bytes(&gradient(32, 32));
        // Cuts inside the signature, header and pixel data (IDAT); a missing trailing
        // IEND/CRC is tolerated by decoders and is not an error.
        for cut in [8, 20, 40, full.len() / 2] {
            let options = OptimizeOptions {
                format: OutputFormat::Png,
                ..OptimizeOptions::default()
            };
            let result = optimize_buffer(&full[..cut], &options);
            assert!(result.is_err(), "cut at {cut} unexpectedly succeeded");
        }
    }

    // ── Colour layouts ───────────────────────────────────────────────────────

    #[test]
    fn rgba_input_encodes_to_jpeg() {
        let rgba = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            8,
            8,
            image::Rgba([10, 20, 30, 128]),
        ));
        let options = OptimizeOptions {
            format: OutputFormat::Jpeg,
            ..OptimizeOptions::default()
        };
        let (data, mime) = optimize_buffer(&png_bytes(&rgba), &options).unwrap();
        assert_eq!(mime, "image/jpeg");
        assert_eq!(sniff_mime(&data), Some("image/jpeg"));
    }

    #[cfg(feature = "native")]
    #[test]
    fn grayscale_and_16bit_inputs_encode_to_webp() {
        let gray = DynamicImage::ImageLuma8(image::GrayImage::from_pixel(8, 8, image::Luma([77])));
        let rgb16 = DynamicImage::ImageRgb16(image::ImageBuffer::from_pixel(
            8,
            8,
            image::Rgb([1000u16, 2000, 3000]),
        ));
        for img in [gray, rgb16] {
            let (data, mime) =
                optimize_buffer(&png_bytes(&img), &OptimizeOptions::default()).unwrap();
            assert_eq!(mime, "image/webp");
            assert_eq!(sniff_mime(&data), Some("image/webp"));
        }
    }

    #[cfg(feature = "native")]
    #[test]
    fn webp_output_resizes_and_preserves_aspect_ratio() {
        let input = png_bytes(&gradient(400, 200));
        let options = OptimizeOptions {
            width: Some(100),
            ..OptimizeOptions::default()
        };
        let (data, _) = optimize_buffer(&input, &options).unwrap();
        let out = image::load_from_memory(&data).unwrap();
        assert_eq!((out.width(), out.height()), (100, 50));
    }

    #[cfg(feature = "avif")]
    #[test]
    fn avif_output_is_real_avif() {
        let options = OptimizeOptions {
            format: OutputFormat::Avif,
            ..OptimizeOptions::default()
        };
        let (data, mime) = optimize_buffer(&png_bytes(&gradient(16, 16)), &options).unwrap();
        assert_eq!(mime, "image/avif");
        assert_eq!(sniff_mime(&data), Some("image/avif"));
    }

    #[test]
    fn sniff_mime_identifies_formats() {
        assert_eq!(sniff_mime(MINIMAL_PNG), Some("image/png"));
        assert_eq!(sniff_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(sniff_mime(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff_mime(b"\0\0\0\x1cftypavif"), Some("image/avif"));
        assert_eq!(sniff_mime(b"GIF89a"), None);
        assert_eq!(sniff_mime(&[]), None);
    }
}
