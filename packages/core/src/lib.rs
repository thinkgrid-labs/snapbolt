//! Core image pipeline for Snapbolt: decode → validate → resize → encode.
//!
//! Every entry point validates its input against [`Limits`] before decoding, so
//! untrusted bytes cannot force unbounded allocations, and every successful
//! result is verified to actually be in the requested output format.

#[cfg(feature = "fast-resize")]
use fast_image_resize as fr;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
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
    /// AVIF output would exceed [`Limits::max_avif_output_pixels`].
    #[error("AVIF output too large: {width}x{height} exceeds {max_pixels} pixels")]
    AvifTooLarge {
        width: u32,
        height: u32,
        max_pixels: u64,
    },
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

/// How the image is fitted into the requested `width` × `height`.
///
/// With only one dimension given, every mode behaves like [`Fit::Inside`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
pub enum Fit {
    /// Scale to fit within the box, keeping the aspect ratio (no cropping, no padding).
    #[default]
    Inside,
    /// Scale to cover the box, keeping the aspect ratio, then centre-crop to it.
    Cover,
    /// Scale to fit within the box, then pad to exactly the box size.
    /// Padding is transparent for WebP/PNG/AVIF and `background` for JPEG.
    Contain,
    /// Stretch to exactly the box size, ignoring the aspect ratio.
    Fill,
}

impl Fit {
    /// Parses `inside`, `cover`, `contain` or `fill` (case-insensitive).
    pub fn parse(s: &str) -> Option<Fit> {
        match s.to_ascii_lowercase().as_str() {
            "inside" => Some(Fit::Inside),
            "cover" => Some(Fit::Cover),
            "contain" => Some(Fit::Contain),
            "fill" => Some(Fit::Fill),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OptimizeOptions {
    pub quality: f32,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub format: OutputFormat,
    pub fit: Fit,
    /// Allow output larger than the (cropped) source. Off by default.
    pub enlarge: bool,
    /// Colour used to flatten transparency for JPEG and to pad JPEG `contain` output.
    pub background: [u8; 3],
}

impl Default for OptimizeOptions {
    fn default() -> Self {
        Self {
            quality: 80.0,
            width: None,
            height: None,
            format: OutputFormat::default(),
            fit: Fit::default(),
            enlarge: false,
            background: [255, 255, 255],
        }
    }
}

/// Result of [`optimize`].
#[derive(Debug, Clone)]
pub struct Optimized {
    pub data: Vec<u8>,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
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
    /// Maximum `width * height` of an AVIF output (the final canvas). AVIF encoding
    /// costs about 40 bytes of memory and 1-9 s of CPU per output megapixel, so
    /// this bounds one job far more tightly than `max_output_dimension`, which only
    /// applies to an explicit width/height (without one, the output keeps the source
    /// size). Checked from the header, before any pixels are decoded. `0` disables
    /// AVIF output.
    pub max_avif_output_pixels: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_input_pixels: 50_000_000,
            max_input_dimension: 16_384,
            max_output_dimension: 4_096,
            max_alloc_bytes: 512 * 1024 * 1024,
            max_avif_output_pixels: DEFAULT_MAX_AVIF_OUTPUT_PIXELS,
        }
    }
}

/// Default [`Limits::max_avif_output_pixels`]: 4096 x 4096, the largest output an
/// explicit width and height can ask for. Servers should set a lower value
/// (snapbolt-server and the Node.js handler default to 2560 x 1920).
pub const DEFAULT_MAX_AVIF_OUTPUT_PIXELS: u64 = 4096 * 4096;

/// Rejects an AVIF output canvas over [`Limits::max_avif_output_pixels`].
fn check_output_size(
    canvas: (u32, u32),
    options: &OptimizeOptions,
    limits: &Limits,
) -> Result<(), OptimizerError> {
    let (width, height) = canvas;
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if options.format == OutputFormat::Avif && pixels > limits.max_avif_output_pixels {
        return Err(OptimizerError::AvifTooLarge {
            width,
            height,
            max_pixels: limits.max_avif_output_pixels,
        });
    }
    Ok(())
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
///
/// Borrows the pixels: RGB goes to `encode_rgb` (no alpha plane), RGBA to `encode_rgba`
/// (which itself drops a fully opaque alpha plane), so no pixel copy is made.
#[cfg(feature = "avif")]
fn encode_avif(img: &DynamicImage, quality: f32) -> Result<Vec<u8>, OptimizerError> {
    use rgb::FromSlice;
    let err = |e: &dyn std::fmt::Display| OptimizerError::AvifError(e.to_string());
    let width = usize::try_from(img.width()).map_err(|e| err(&e))?;
    let height = usize::try_from(img.height()).map_err(|e| err(&e))?;
    let encoder = ravif::Encoder::new().with_quality(quality).with_speed(6);
    let result = match img {
        DynamicImage::ImageRgb8(buf) => {
            encoder.encode_rgb(ravif::Img::new(buf.as_raw().as_rgb(), width, height))
        }
        DynamicImage::ImageRgba8(buf) => {
            encoder.encode_rgba(ravif::Img::new(buf.as_raw().as_rgba(), width, height))
        }
        other => {
            let rgba = other.to_rgba8();
            encoder.encode_rgba(ravif::Img::new(rgba.as_raw().as_rgba(), width, height))
        }
    }
    .map_err(|e| err(&e))?;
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

/// Largest embedded ICC profile that is parsed; larger ones are ignored (treated as sRGB).
const MAX_ICC_BYTES: usize = 4 * 1024 * 1024;

/// A decoded, oriented RGB8/RGBA8 image, its ICC profile, and the resize plan in
/// the decoded image's pixel coordinates.
type Decoded = (DynamicImage, Option<Vec<u8>>, Geometry);

/// Decodes `input` after checking its format and header dimensions against `limits`,
/// applies EXIF orientation, and plans the resize for `options`.
///
/// With `shrink-on-load`, a large JPEG downscale is decoded at 1/2, 1/4 or 1/8 size
/// (see [`decode_jpeg_shrunk`]); the plan is always made on the full-size image, so
/// output dimensions do not depend on which decoder ran.
fn decode_limited(
    input: &[u8],
    options: &OptimizeOptions,
    limits: &Limits,
) -> Result<Decoded, OptimizerError> {
    let (reader, w, h) = probe(input, limits)?;
    decode_probed(reader, input, w, h, options, limits)
}

/// A reader over the input whose format has been recognised.
type Probed<'a> = ImageReader<Cursor<&'a [u8]>>;

/// Checks the format and the header dimensions against `limits` without decoding
/// pixels. Returns a reader positioned at the start, and the stored width/height.
fn probe<'a>(input: &'a [u8], limits: &Limits) -> Result<(Probed<'a>, u32, u32), OptimizerError> {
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
    Ok((reader, w, h))
}

/// Opens the `image` decoder for `input` with the decode-time allocation limits.
fn open_decoder<'a>(
    input: &'a [u8],
    limits: &Limits,
) -> image::ImageResult<impl ImageDecoder + 'a> {
    let mut decode_limits = image::Limits::default();
    decode_limits.max_image_width = Some(limits.max_input_dimension);
    decode_limits.max_image_height = Some(limits.max_input_dimension);
    decode_limits.max_alloc = Some(limits.max_alloc_bytes);
    let mut reader = ImageReader::new(Cursor::new(input)).with_guessed_format()?;
    reader.limits(decode_limits);
    reader.into_decoder()
}

#[cfg_attr(not(feature = "shrink-on-load"), allow(unused_variables))]
fn decode_probed(
    reader: Probed<'_>,
    input: &[u8],
    w: u32,
    h: u32,
    options: &OptimizeOptions,
    limits: &Limits,
) -> Result<Decoded, OptimizerError> {
    let format = reader.format();
    drop(reader);
    let map_err = |e: image::ImageError| match e {
        image::ImageError::Limits(_) => OptimizerError::ImageTooLarge {
            width: w,
            height: h,
        },
        other => OptimizerError::DecodeError(other.to_string()),
    };
    let mut decoder = open_decoder(input, limits).map_err(map_err)?;
    // Metadata problems never fail the request: a bad EXIF block means "no rotation",
    // a bad or oversized ICC profile means "assume sRGB" (what browsers do).
    // Both decode paths use these values, so the output never depends on the path.
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let icc = decoder
        .icc_profile()
        .ok()
        .flatten()
        .filter(|p| p.len() <= MAX_ICC_BYTES);

    // The output plan, from the header: reject an over-limit AVIF before decoding.
    let (ow, oh) = if swaps_axes(orientation) {
        (h, w)
    } else {
        (w, h)
    };
    let geo = plan_geometry(ow, oh, options);
    check_output_size(geo.canvas, options, limits)?;

    #[cfg(feature = "shrink-on-load")]
    if format == Some(ImageFormat::Jpeg)
        && jpeg_frame_info(input).is_some_and(|f| shrink_eligible(input, &f))
    {
        let divisor = jpeg_shrink_divisor(&geo);
        if divisor >= 2 {
            // Free the image crate's copy of the input before the scaled decode.
            drop(decoder);
            if let Some((img, geo)) =
                decode_jpeg_shrunk(input, (w, h), orientation, geo, divisor, limits)
            {
                return Ok((img, icc, geo));
            }
            decoder = open_decoder(input, limits).map_err(map_err)?;
        }
    }

    let mut img = DynamicImage::from_decoder(decoder).map_err(map_err)?;
    img.apply_orientation(orientation);
    let img = to_rgb_or_rgba8(img);
    // Same size as the header plan unless the decoder disagrees with the header.
    let geo = plan_geometry(img.width(), img.height(), options);
    check_output_size(geo.canvas, options, limits)?;
    Ok((img, icc, geo))
}

/// Keep at least this much resolution (output size × factor) for the Lanczos3 pass
/// after DCT downscaling, so the final filter, not the IDCT, sets the quality.
#[cfg(feature = "shrink-on-load")]
const SHRINK_HEADROOM: f64 = 2.0;

/// Largest JPEG DCT downscale divisor (8, 4 or 2) that leaves the crop at least
/// [`SHRINK_HEADROOM`] times the output size on both axes, or 1 for none.
#[cfg(feature = "shrink-on-load")]
fn jpeg_shrink_divisor(geo: &Geometry) -> u32 {
    let (_, _, cw, ch) = geo.crop;
    let (rw, rh) = geo.resized;
    let room = (cw / (f64::from(rw) * SHRINK_HEADROOM)).min(ch / (f64::from(rh) * SHRINK_HEADROOM));
    [8, 4, 2]
        .into_iter()
        .find(|&d| room >= f64::from(d))
        .unwrap_or(1)
}

/// True if `o` swaps width and height.
fn swaps_axes(o: image::metadata::Orientation) -> bool {
    use image::metadata::Orientation as O;
    matches!(
        o,
        O::Rotate90 | O::Rotate270 | O::Rotate90FlipH | O::Rotate270FlipH
    )
}

/// Where the raw image's right/bottom padding (`pad_x`, `pad_y`, in decoded pixels)
/// ends up after `orientation`: returns the offset of the valid region's top-left
/// corner in the oriented image.
#[cfg(feature = "shrink-on-load")]
fn oriented_padding_offset(o: image::metadata::Orientation, pad_x: f64, pad_y: f64) -> (f64, f64) {
    use image::metadata::Orientation as O;
    match o {
        O::NoTransforms | O::Rotate90FlipH => (0.0, 0.0),
        O::FlipHorizontal => (pad_x, 0.0),
        O::FlipVertical => (0.0, pad_y),
        O::Rotate180 => (pad_x, pad_y),
        // Clockwise: the raw bottom edge becomes the left edge.
        O::Rotate90 => (pad_y, 0.0),
        // Counter-clockwise: the raw right edge becomes the top edge.
        O::Rotate270 => (0.0, pad_x),
        O::Rotate270FlipH => (pad_y, pad_x),
    }
}

/// True if `optimize` may decode this JPEG with jpeg-decoder's scaled IDCT: 8-bit
/// grayscale or YCbCr/RGB, and a complete file (ends with EOI). Truncated files go
/// straight to the default decoder, which tolerates them, instead of failing on
/// the scaled path first and being decoded twice.
#[cfg(feature = "shrink-on-load")]
fn shrink_eligible(input: &[u8], frame: &JpegFrame) -> bool {
    matches!(frame.components, 1 | 3) && frame.precision == 8 && input.ends_with(&[0xFF, 0xD9])
}

/// Shrink-on-load: decodes a JPEG of stored size `(w, h)` at 1/`divisor` scale with
/// jpeg-decoder's scaled IDCT, applies `orientation` (read by the default decoder,
/// so both paths agree) and maps `geo` (planned on the full-size oriented image)
/// into decoded pixels. Returns `None` on any decoder error or disagreement; the
/// caller then decodes at full size.
#[cfg(feature = "shrink-on-load")]
fn decode_jpeg_shrunk(
    input: &[u8],
    (w, h): (u32, u32),
    orientation: image::metadata::Orientation,
    geo: Geometry,
    divisor: u32,
    limits: &Limits,
) -> Option<(DynamicImage, Geometry)> {
    use jpeg_decoder::PixelFormat;

    let mut dec = jpeg_decoder::Decoder::new(input);
    dec.set_max_decoding_buffer_size(usize::try_from(limits.max_alloc_bytes).unwrap_or(usize::MAX));
    dec.read_info().ok()?;
    let info = dec.info()?;
    if !matches!(info.pixel_format, PixelFormat::RGB24 | PixelFormat::L8)
        || (u32::from(info.width), u32::from(info.height)) != (w, h)
    {
        return None;
    }
    let request = |len: u32| u16::try_from(len.div_ceil(divisor)).ok();
    let (sw, sh) = dec.scale(request(w)?, request(h)?).ok()?;
    let pixels = dec.decode().ok()?;
    let (sw, sh) = (u32::from(sw), u32::from(sh));
    let mut img = match info.pixel_format {
        PixelFormat::RGB24 => DynamicImage::ImageRgb8(image::RgbImage::from_raw(sw, sh, pixels)?),
        PixelFormat::L8 => DynamicImage::ImageLuma8(image::GrayImage::from_raw(sw, sh, pixels)?),
        _ => return None,
    };
    img.apply_orientation(orientation);
    let img = to_rgb_or_rgba8(img);

    // Map the crop planned on the full-size image into decoded pixels. Decoded pixel
    // `i` covers source pixels `d*i..d*(i+1)`, so the scale is exactly 1/d; when the
    // size is not a multiple of d, the last decoded row/column is partly padding,
    // and orientation can move that padding to the left/top edge.
    let scale = 1.0 / f64::from(divisor);
    let pad_x = f64::from(sw) - f64::from(w) * scale;
    let pad_y = f64::from(sh) - f64::from(h) * scale;
    let (ox, oy) = oriented_padding_offset(orientation, pad_x, pad_y);
    let (left, top, cw, ch) = geo.crop;
    let geo = Geometry {
        crop: (ox + left * scale, oy + top * scale, cw * scale, ch * scale),
        ..geo
    };
    Some((img, geo))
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

/// Source crop rectangle and output size for a request.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Geometry {
    /// Crop of the source, in source pixels: (left, top, width, height).
    crop: (f64, f64, f64, f64),
    /// Size of the resized image (before `contain` padding).
    resized: (u32, u32),
    /// Final canvas size (differs from `resized` only for `contain`).
    canvas: (u32, u32),
}

fn round_dim(v: f64) -> u32 {
    // Callers pass finite, positive values bounded by u32 dimensions.
    v.round().clamp(1.0, f64::from(u32::MAX)) as u32
}

fn plan_geometry(sw: u32, sh: u32, options: &OptimizeOptions) -> Geometry {
    let (swf, shf) = (f64::from(sw), f64::from(sh));
    let full = (0.0, 0.0, swf, shf);
    let cap = |scale: f64| {
        if options.enlarge {
            scale
        } else {
            scale.min(1.0)
        }
    };
    let inside = |bw: Option<u32>, bh: Option<u32>| -> (u32, u32) {
        let sx = bw.map(|w| f64::from(w) / swf);
        let sy = bh.map(|h| f64::from(h) / shf);
        let scale = match (sx, sy) {
            (Some(x), Some(y)) => x.min(y),
            (Some(x), None) => x,
            (None, Some(y)) => y,
            (None, None) => 1.0,
        };
        let scale = cap(scale);
        (round_dim(swf * scale), round_dim(shf * scale))
    };

    let (Some(w), Some(h)) = (options.width, options.height) else {
        let size = inside(options.width, options.height);
        return Geometry {
            crop: full,
            resized: size,
            canvas: size,
        };
    };
    let (wf, hf) = (f64::from(w), f64::from(h));
    match options.fit {
        Fit::Inside => {
            let size = inside(Some(w), Some(h));
            Geometry {
                crop: full,
                resized: size,
                canvas: size,
            }
        }
        Fit::Contain => {
            let size = inside(Some(w), Some(h));
            Geometry {
                crop: full,
                resized: size,
                canvas: (w, h),
            }
        }
        Fit::Fill => {
            let size = if options.enlarge {
                (w, h)
            } else {
                (w.min(sw), h.min(sh))
            };
            Geometry {
                crop: full,
                resized: size,
                canvas: size,
            }
        }
        Fit::Cover => {
            // Largest centred source rectangle with the target aspect ratio.
            let target_aspect = wf / hf;
            let (cw, ch) = if swf / shf > target_aspect {
                (shf * target_aspect, shf)
            } else {
                (swf, swf / target_aspect)
            };
            let crop = ((swf - cw) / 2.0, (shf - ch) / 2.0, cw, ch);
            let scale = cap(wf / cw);
            let size = (round_dim(cw * scale), round_dim(ch * scale));
            Geometry {
                crop,
                resized: size,
                canvas: size,
            }
        }
    }
}

/// Lanczos3 resize (with crop). With `fast-resize`, uses fast_image_resize with
/// premultiplied alpha so transparent pixels do not bleed colour into edges.
/// Without it (the WASM build), uses image::imageops.
///
/// Takes ownership: the identity case returns `img` itself (no copy), and the
/// source buffer is freed on return instead of living on through encoding.
fn resize(img: DynamicImage, geo: &Geometry) -> Result<DynamicImage, OptimizerError> {
    let (left, top, cw, ch) = geo.crop;
    let identity = left == 0.0
        && top == 0.0
        && cw == f64::from(img.width())
        && ch == f64::from(img.height())
        && geo.resized == (img.width(), img.height());
    if identity {
        return Ok(img);
    }
    #[cfg(feature = "fast-resize")]
    {
        let fail =
            |e: &dyn std::fmt::Display| OptimizerError::EncodeError(format!("resize failed: {e}"));
        let mut img = img;
        let mut dst = DynamicImage::new(geo.resized.0, geo.resized.1, img.color());
        // fast_image_resize premultiplies alpha into a temporary copy of the whole
        // source. We own the source, so premultiply it in place instead (same
        // arithmetic, one source-sized buffer less), then un-premultiply the output.
        let alpha = img.color().has_alpha();
        let mul_div = fr::MulDiv::new();
        if alpha {
            mul_div
                .multiply_alpha_inplace(&mut img)
                .map_err(|e| fail(&e))?;
        }
        let options = fr::ResizeOptions::new()
            .resize_alg(fr::ResizeAlg::Convolution(fr::FilterType::Lanczos3))
            .crop(left, top, cw, ch)
            .use_alpha(false);
        fr::Resizer::new()
            .resize(&img, &mut dst, &options)
            .map_err(|e| fail(&e))?;
        drop(img);
        if alpha {
            mul_div
                .divide_alpha_inplace(&mut dst)
                .map_err(|e| fail(&e))?;
        }
        Ok(dst)
    }
    #[cfg(not(feature = "fast-resize"))]
    {
        // Integer crop: the plan's crop is within bounds, so rounding stays in range.
        let cropped = img.crop_imm(
            left.round() as u32,
            top.round() as u32,
            round_dim(cw).min(img.width()),
            round_dim(ch).min(img.height()),
        );
        Ok(cropped.resize_exact(
            geo.resized.0,
            geo.resized.1,
            image::imageops::FilterType::Lanczos3,
        ))
    }
}

/// Converts pixels from the embedded ICC profile to sRGB. Unparseable or
/// unsupported profiles are ignored (the pixels are assumed to be sRGB).
#[cfg(feature = "icc")]
fn convert_to_srgb(img: &mut DynamicImage, icc: &[u8]) {
    let Some(input) = qcms::Profile::new_from_slice(icc, false) else {
        return;
    };
    let mut srgb = qcms::Profile::new_sRGB();
    srgb.precache_output_transform();
    match img {
        DynamicImage::ImageRgb8(buf) => {
            if let Some(t) = qcms::Transform::new(
                &input,
                &srgb,
                qcms::DataType::RGB8,
                qcms::Intent::Perceptual,
            ) {
                t.apply(buf.as_mut());
            }
        }
        DynamicImage::ImageRgba8(buf) => {
            if let Some(t) = qcms::Transform::new(
                &input,
                &srgb,
                qcms::DataType::RGBA8,
                qcms::Intent::Perceptual,
            ) {
                t.apply(buf.as_mut());
            }
        }
        _ => {}
    }
}

/// Composites RGBA over an opaque background colour.
///
/// Works in place: each RGBA pixel is read before its RGB result is written, and
/// pixel `i` writes bytes `3i..3i+3`, which never reach the unread pixels at
/// `4(i+1)..`. So no second (RGB) buffer coexists with the RGBA one.
fn flatten(img: DynamicImage, bg: [u8; 3]) -> Result<image::RgbImage, OptimizerError> {
    let DynamicImage::ImageRgba8(rgba) = img else {
        // `into_rgb8` moves the buffer when the image is already RGB8.
        return Ok(img.into_rgb8());
    };
    let (w, h) = rgba.dimensions();
    let mut buf = rgba.into_raw();
    let pixels = buf.len() / 4;
    for i in 0..pixels {
        let (src, dst) = (i * 4, i * 3);
        // In bounds: src + 3 < 4 * pixels <= buf.len(), and dst + 2 < src + 4.
        let a = u32::from(buf[src + 3]);
        for c in 0..3 {
            let v = (u32::from(buf[src + c]) * a + u32::from(bg[c]) * (255 - a) + 127) / 255;
            // v <= 255 because it is a convex combination of two u8 values.
            buf[dst + c] = v as u8;
        }
    }
    buf.truncate(pixels * 3);
    image::RgbImage::from_raw(w, h, buf)
        .ok_or_else(|| OptimizerError::EncodeError("flatten produced a short buffer".into()))
}

/// Centres `img` on a `canvas`-sized background.
fn pad(img: DynamicImage, canvas: (u32, u32), format: OutputFormat, bg: [u8; 3]) -> DynamicImage {
    if (img.width(), img.height()) == canvas {
        return img;
    }
    let x = i64::from(canvas.0.saturating_sub(img.width()) / 2);
    let y = i64::from(canvas.1.saturating_sub(img.height()) / 2);
    if format == OutputFormat::Jpeg {
        let mut out = image::RgbImage::from_pixel(canvas.0, canvas.1, image::Rgb(bg));
        image::imageops::overlay(&mut out, &img.into_rgb8(), x, y);
        DynamicImage::ImageRgb8(out)
    } else {
        let mut out = image::RgbaImage::new(canvas.0, canvas.1); // transparent
        image::imageops::overlay(&mut out, &img.into_rgba8(), x, y);
        DynamicImage::ImageRgba8(out)
    }
}

/// JPEG frame header facts used by [`estimate_memory`].
#[cfg_attr(not(feature = "shrink-on-load"), allow(dead_code))]
struct JpegFrame {
    progressive: bool,
    components: u8,
    precision: u8,
    /// Coefficient samples per image pixel, x64 (192 for 4:4:4, 96 for 4:2:0).
    samples_per_px_x64: u64,
}

/// Reads the first frame header (SOFn) of a JPEG, walking the marker segments with
/// bounds-checked reads. `None` if no frame header precedes the first scan.
fn jpeg_frame_info(data: &[u8]) -> Option<JpegFrame> {
    let at = |i: usize| data.get(i).copied();
    let mut i = 2usize; // after SOI
    loop {
        if at(i)? != 0xFF {
            return None;
        }
        while at(i.checked_add(1)?)? == 0xFF {
            i = i.checked_add(1)?; // fill bytes
        }
        let marker = at(i.checked_add(1)?)?;
        i = i.checked_add(2)?;
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue; // standalone markers carry no length
        }
        if marker == 0xDA || marker == 0xD9 {
            return None; // scan or end of image before any frame header
        }
        let len = usize::from(u16::from_be_bytes([at(i)?, at(i.checked_add(1)?)?]));
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let precision = at(i.checked_add(2)?)?;
            let components = at(i.checked_add(7)?)?;
            let mut factors = Vec::with_capacity(usize::from(components));
            for c in 0..usize::from(components) {
                let hv = at(i.checked_add(9)?.checked_add(c.checked_mul(3)?)?)?;
                factors.push((u64::from(hv >> 4).max(1), u64::from(hv & 0x0F).max(1)));
            }
            let hmax = factors.iter().map(|f| f.0).max()?;
            let vmax = factors.iter().map(|f| f.1).max()?;
            let samples_per_px_x64 = factors
                .iter()
                .map(|(h, v)| 64 * h * v / (hmax * vmax))
                .sum();
            return Some(JpegFrame {
                progressive: matches!(marker, 0xC2 | 0xC6 | 0xCA | 0xCE),
                components,
                precision,
                samples_per_px_x64,
            });
        }
        i = i.checked_add(len)?;
    }
}

/// Fixed allocations of a job (decoder tables, scratch rows, metadata, output).
const ESTIMATE_FIXED_BYTES: u64 = 4 * 1024 * 1024;
/// libwebp working memory per output pixel, at quality 0 (C heap). It grows with the
/// content's entropy: about 7 B/px for photos, 24 B/px for noise at q80 and 34 B/px
/// at q100 (its token buffers scale with the encoded size). The estimate cannot see
/// the content, so it plans for the worst: this plus `q * 0.28` (32 at q80, 38 at q100).
const WEBP_ENCODE_BYTES_PER_PIXEL: u64 = 10;
/// rav1e/ravif working memory per output pixel (measured 34-37 at 2-11 MP).
const AVIF_ENCODE_BYTES_PER_PIXEL: u64 = 40;
/// Extra AVIF working memory per pixel when an alpha plane is encoded (a second
/// AV1 stream; 2400x1600 RGBA measured 161 MiB in total).
const AVIF_ALPHA_BYTES_PER_PIXEL: u64 = 8;

/// Estimated peak memory, in bytes, that [`optimize`] allocates for this input and
/// these options (not counting `input` itself). Reads the image header only.
///
/// The model follows the buffers that coexist in each stage and takes the largest:
/// decode (decoder output plus the JPEG input copy or progressive coefficients, a
/// 90/270-degree EXIF rotation, a format conversion; always at full size, because
/// JPEG shrink-on-load can fall back to a full-size decode), resize (source + horizontal-pass intermediate + destination) and
/// encode (output pixels + encoder working memory + the encoded output buffer). The
/// header says nothing about the content, so the encode stage assumes the worst
/// case, high-entropy content (noise, fine texture), whose encoder state and output
/// are several times those of a photo; full-size outputs of photos are therefore
/// over-estimated 2-3x. It is an upper bound on the measured peak of every workload
/// in `examples/memprofile.rs` (heap, and for WebP libwebp's C heap), including
/// noise images; use it for admission control (bounding the total memory of
/// concurrent jobs), not as an exact figure.
///
/// # Errors
/// The validation errors [`optimize`] returns before decoding: invalid options, an
/// unsupported or unreadable format, or an image over `limits`.
pub fn estimate_memory(
    input: &[u8],
    options: &OptimizeOptions,
    limits: &Limits,
) -> Result<u64, OptimizerError> {
    validate_options(options, limits)?;
    let (reader, w, h) = probe(input, limits)?;
    let format = reader.format();
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| OptimizerError::DecodeError(e.to_string()))?;
    let color = decoder.color_type();
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    drop(decoder);

    let swapped = swaps_axes(orientation);
    let (ow, oh) = if swapped { (h, w) } else { (w, h) };
    let geo = plan_geometry(ow, oh, options);
    check_output_size(geo.canvas, options, limits)?;
    let px = |w: u32, h: u32| u64::from(w).saturating_mul(u64::from(h));
    let native_bpp = u64::from(color.bytes_per_pixel());
    let bpp: u64 = if color.has_alpha() { 4 } else { 3 };
    let converts = !matches!(color, image::ColorType::Rgb8 | image::ColorType::Rgba8);
    let input_len = u64::try_from(input.len()).unwrap_or(u64::MAX);

    // Decode stage, always planned at full size: shrink-on-load usually needs far
    // less, but it falls back to the full-size decode when jpeg-decoder rejects a
    // file the default decoder accepts, so only the full-size figure is an upper bound.
    let frame = (format == Some(ImageFormat::Jpeg))
        .then(|| jpeg_frame_info(input))
        .flatten();
    let during = match format {
        Some(ImageFormat::Jpeg) => {
            // Progressive decoders keep every DCT coefficient (i16) until the last scan.
            let coefficients = frame.as_ref().filter(|f| f.progressive).map_or(0, |f| {
                px(w, h).saturating_mul(2 * f.samples_per_px_x64) / 64
            });
            // image's zune wrapper holds a copy of the input while decoding.
            coefficients.saturating_add(input_len)
        }
        // Lossy WebP decodes through YUV planes (1.5 bytes/pixel); lossless needs less.
        Some(ImageFormat::WebP) => px(w, h).saturating_mul(2),
        _ => 0,
    };
    let decoded = px(ow, oh);
    let native = decoded.saturating_mul(native_bpp);
    // Phases: decoding (output + decoder state), rotating by 90/270 degrees (a second
    // native-size buffer), converting to 8-bit RGB/RGBA (native + converted).
    let decode = native
        .saturating_add(during)
        .max(if swapped { native.saturating_mul(2) } else { 0 })
        .max(if converts {
            native.saturating_add(decoded.saturating_mul(bpp))
        } else {
            0
        });

    // Resize stage: source + intermediate (output width x crop height) + destination.
    let (rw, rh) = geo.resized;
    let crop_h = geo.crop.3.ceil().clamp(1.0, f64::from(oh)) as u32;
    let resized = px(rw, rh).saturating_mul(bpp);
    let identity = geo.resized == (ow, oh) && geo.crop == (0.0, 0.0, f64::from(ow), f64::from(oh));
    let resize = if identity {
        0
    } else {
        decoded
            .saturating_mul(bpp)
            .saturating_add(px(rw, crop_h).saturating_mul(bpp))
            .saturating_add(resized)
    };

    // Encode stage: final pixels (+ contain canvas) and encoder working memory.
    let (cw, ch) = geo.canvas;
    let out_px = px(cw, ch);
    // `contain` pads PNG output with transparency, so the canvas is RGBA.
    let png_bpp = if geo.canvas == geo.resized { bpp } else { 4 };
    let canvas = if geo.canvas == geo.resized {
        0
    } else {
        out_px.saturating_mul(4)
    };
    let encoder = match options.format {
        OutputFormat::WebP => {
            // quality is 1..=100 (validated), so the product is a small whole number.
            let per_quality_x100 = (options.quality * 28.0).round().clamp(0.0, 2800.0) as u64;
            out_px
                .saturating_mul(WEBP_ENCODE_BYTES_PER_PIXEL)
                .saturating_add(out_px.saturating_mul(per_quality_x100) / 100)
        }
        OutputFormat::Avif => out_px.saturating_mul(
            AVIF_ENCODE_BYTES_PER_PIXEL
                + if bpp == 4 {
                    AVIF_ALPHA_BYTES_PER_PIXEL
                } else {
                    0
                },
        ),
        // The encoded output is held in a Vec that grows by doubling (up to 2x its
        // length) and, for high-entropy content, is about as large as the raw pixels:
        // a JPEG of noise is 0.28x the raw RGB at q50, 0.46x at q80, 0.62x at q90 and
        // 1.36x at q100.
        OutputFormat::Jpeg => {
            let ratio_x10: u64 = if options.quality > 90.0 { 15 } else { 7 };
            out_px.saturating_mul(3).saturating_mul(ratio_x10) / 10 * 2
        }
        // PNG of noise is the raw size plus a filter byte per row; the encoder
        // compresses into its own buffer before copying it to the output, and both
        // grow by doubling: up to 4x the raw size.
        OutputFormat::Png => {
            let raw = out_px.saturating_mul(png_bpp).saturating_add(u64::from(ch));
            raw.saturating_add(raw / 64).saturating_mul(4)
        }
    };
    let encode = resized.saturating_add(canvas).saturating_add(encoder);

    Ok(decode
        .max(resize)
        .max(encode)
        .saturating_add(ESTIMATE_FIXED_BYTES))
}

/// Optimizes an image buffer with [`Limits::default()`]. Returns (encoded_bytes, mime_type).
pub fn optimize_buffer(
    input: &[u8],
    options: &OptimizeOptions,
) -> Result<(Vec<u8>, &'static str), OptimizerError> {
    optimize_buffer_with_limits(input, options, &Limits::default())
}

/// Optimizes an image buffer. Returns (encoded_bytes, mime_type). See [`optimize`].
pub fn optimize_buffer_with_limits(
    input: &[u8],
    options: &OptimizeOptions,
    limits: &Limits,
) -> Result<(Vec<u8>, &'static str), OptimizerError> {
    optimize(input, options, limits).map(|o| (o.data, o.mime))
}

/// Decode → orient → resize/crop/pad → convert to sRGB → encode.
///
/// Output policy: EXIF orientation is applied; colour is converted to sRGB from
/// any embedded ICC profile; all metadata (EXIF, XMP, ICC) is stripped; JPEG
/// output is flattened onto `options.background`.
///
/// # Errors
/// Returns an error when the options are invalid, the input is not a JPEG/PNG/WebP
/// image within `limits`, the requested format has no encoder in this build, or the
/// encoder output does not match the requested format. It never returns the input
/// unchanged.
pub fn optimize(
    input: &[u8],
    options: &OptimizeOptions,
    limits: &Limits,
) -> Result<Optimized, OptimizerError> {
    validate_options(options, limits)?;
    let (img, icc, geo) = decode_limited(input, options, limits)?;
    let img = resize(img, &geo)?;
    #[cfg(feature = "icc")]
    let img = {
        let mut img = img;
        if let Some(profile) = icc.as_deref() {
            convert_to_srgb(&mut img, profile);
        }
        img
    };
    #[cfg(not(feature = "icc"))]
    let _ = icc;
    let img = if options.fit == Fit::Contain {
        pad(img, geo.canvas, options.format, options.background)
    } else {
        img
    };
    let (width, height) = (img.width(), img.height());

    let mut data = encode(img, options)?;
    // Encoders grow their output Vec by doubling (up to 2x slack for JPEG/PNG).
    // Callers keep this buffer (server cache entries, Node.js Buffers), and cache
    // weights count `len`, so return exactly what is used.
    data.shrink_to_fit();
    let expected = options.format.mime();
    match sniff_mime(&data) {
        Some(actual) if actual == expected => Ok(Optimized {
            data,
            mime: expected,
            width,
            height,
        }),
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
            // JPEG has no alpha channel: composite over the background colour.
            let rgb = flatten(img, options.background)?;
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

    // ── Phase 2: orientation, colour, alpha, fit ─────────────────────────────

    /// JPEG with the given pixels and optional EXIF orientation / ICC profile.
    fn jpeg_with(img: &DynamicImage, orientation: Option<u16>, icc: Option<Vec<u8>>) -> Vec<u8> {
        use image::ImageEncoder;
        let rgb = img.to_rgb8();
        let mut out = Vec::new();
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95);
        if let Some(o) = orientation {
            // Little-endian TIFF with one IFD entry: Orientation (0x0112), SHORT, 1, value.
            let mut exif = b"II*\0".to_vec();
            exif.extend_from_slice(&8u32.to_le_bytes());
            exif.extend_from_slice(&1u16.to_le_bytes());
            exif.extend_from_slice(&0x0112u16.to_le_bytes());
            exif.extend_from_slice(&3u16.to_le_bytes());
            exif.extend_from_slice(&1u32.to_le_bytes());
            exif.extend_from_slice(&o.to_le_bytes());
            exif.extend_from_slice(&[0, 0]);
            exif.extend_from_slice(&0u32.to_le_bytes());
            enc.set_exif_metadata(exif).unwrap();
        }
        if let Some(p) = icc {
            enc.set_icc_profile(p).unwrap();
        }
        enc.write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
        out
    }

    #[cfg(feature = "icc")]
    /// Minimal ICC v2 RGB matrix/TRC profile with the sRGB red and green primaries
    /// swapped: a pixel stored as pure red *means* sRGB green.
    fn swapped_primaries_icc() -> Vec<u8> {
        fn s15(v: f64) -> [u8; 4] {
            ((v * 65536.0).round() as i32).to_be_bytes()
        }
        fn xyz(x: f64, y: f64, z: f64) -> Vec<u8> {
            let mut t = b"XYZ \0\0\0\0".to_vec();
            for v in [x, y, z] {
                t.extend_from_slice(&s15(v));
            }
            t
        }
        let curv = {
            let mut t = b"curv\0\0\0\0".to_vec();
            t.extend_from_slice(&1u32.to_be_bytes());
            t.extend_from_slice(&0x0233u16.to_be_bytes()); // gamma ≈ 2.2
            t.extend_from_slice(&[0, 0]);
            t
        };
        let tags: Vec<(&[u8; 4], Vec<u8>)> = vec![
            (b"wtpt", xyz(0.9642, 1.0, 0.8249)),
            (b"rXYZ", xyz(0.3851, 0.7169, 0.0971)), // sRGB green primary
            (b"gXYZ", xyz(0.4361, 0.2225, 0.0139)), // sRGB red primary
            (b"bXYZ", xyz(0.1431, 0.0606, 0.7141)),
            (b"rTRC", curv.clone()),
            (b"gTRC", curv.clone()),
            (b"bTRC", curv),
        ];
        let table_len = 4 + 12 * tags.len();
        let mut data = Vec::new();
        let mut table = (tags.len() as u32).to_be_bytes().to_vec();
        for (sig, body) in &tags {
            let offset = 128 + table_len + data.len();
            table.extend_from_slice(*sig);
            table.extend_from_slice(&(offset as u32).to_be_bytes());
            table.extend_from_slice(&(body.len() as u32).to_be_bytes());
            data.extend_from_slice(body);
        }
        let size = 128 + table.len() + data.len();
        let mut h = vec![0u8; 128];
        h[0..4].copy_from_slice(&(size as u32).to_be_bytes());
        h[8..12].copy_from_slice(&[0x02, 0x10, 0, 0]);
        h[12..16].copy_from_slice(b"mntr");
        h[16..20].copy_from_slice(b"RGB ");
        h[20..24].copy_from_slice(b"XYZ ");
        h[36..40].copy_from_slice(b"acsp");
        h[68..72].copy_from_slice(&s15(0.9642));
        h[72..76].copy_from_slice(&s15(1.0));
        h[76..80].copy_from_slice(&s15(0.8249));
        [h, table, data].concat()
    }

    fn opts(format: OutputFormat) -> OptimizeOptions {
        OptimizeOptions {
            format,
            ..OptimizeOptions::default()
        }
    }

    fn decode(o: &Optimized) -> DynamicImage {
        image::load_from_memory(&o.data).unwrap()
    }

    /// 40x20: left half red, right half blue.
    fn red_left_blue_right() -> DynamicImage {
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(40, 20, |x, _| {
            if x < 20 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 0, 255])
            }
        }))
    }

    #[test]
    fn exif_orientation_is_applied_and_stripped() {
        // Orientation 6 = rotate 90° clockwise to display: the left (red) half becomes the top.
        let input = jpeg_with(&red_left_blue_right(), Some(6), None);
        let out = optimize(&input, &opts(OutputFormat::Png), &Limits::default()).unwrap();
        assert_eq!((out.width, out.height), (20, 40));
        let img = decode(&out).to_rgb8();
        let top = img.get_pixel(10, 5);
        let bottom = img.get_pixel(10, 35);
        assert!(top[0] > 200 && top[2] < 60, "top should be red: {top:?}");
        assert!(
            bottom[2] > 200 && bottom[0] < 60,
            "bottom should be blue: {bottom:?}"
        );

        let jpeg = optimize(&input, &opts(OutputFormat::Jpeg), &Limits::default()).unwrap();
        assert!(
            !jpeg.data.windows(6).any(|w| w == b"Exif\0\0"),
            "EXIF must be stripped"
        );
    }

    #[cfg(feature = "icc")]
    #[test]
    fn embedded_icc_profile_is_converted_to_srgb() {
        let red =
            DynamicImage::ImageRgb8(image::RgbImage::from_pixel(16, 16, image::Rgb([255, 0, 0])));
        let tagged = jpeg_with(&red, None, Some(swapped_primaries_icc()));
        let out = optimize(&tagged, &opts(OutputFormat::Png), &Limits::default()).unwrap();
        let px = *decode(&out).to_rgb8().get_pixel(8, 8);
        assert!(
            px[1] > 200 && px[0] < 80,
            "pixel tagged as swapped-primaries red must become green: {px:?}"
        );

        // Without the profile the same pixels stay red.
        let untagged = jpeg_with(&red, None, None);
        let out = optimize(&untagged, &opts(OutputFormat::Png), &Limits::default()).unwrap();
        let px = *decode(&out).to_rgb8().get_pixel(8, 8);
        assert!(px[0] > 200 && px[1] < 60, "{px:?}");
    }

    #[test]
    fn invalid_icc_profile_is_ignored() {
        let red =
            DynamicImage::ImageRgb8(image::RgbImage::from_pixel(8, 8, image::Rgb([255, 0, 0])));
        let tagged = jpeg_with(&red, None, Some(vec![0u8; 200]));
        let out = optimize(&tagged, &opts(OutputFormat::Png), &Limits::default()).unwrap();
        assert!(decode(&out).to_rgb8().get_pixel(4, 4)[0] > 200);
    }

    #[test]
    fn jpeg_flattens_transparency_onto_background() {
        // Fully transparent *red* pixels: dropping alpha would show red; flattening shows the background.
        let rgba = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            8,
            8,
            image::Rgba([255, 0, 0, 0]),
        ));
        let input = png_bytes(&rgba);
        let white = optimize(&input, &opts(OutputFormat::Jpeg), &Limits::default()).unwrap();
        let px = *decode(&white).to_rgb8().get_pixel(4, 4);
        assert!(px.0.iter().all(|&c| c > 245), "expected white, got {px:?}");

        let black_bg = OptimizeOptions {
            background: [0, 0, 0],
            ..opts(OutputFormat::Jpeg)
        };
        let px = *decode(&optimize(&input, &black_bg, &Limits::default()).unwrap())
            .to_rgb8()
            .get_pixel(4, 4);
        assert!(px.0.iter().all(|&c| c < 10), "expected black, got {px:?}");
    }

    #[cfg(feature = "fast-resize")]
    #[test]
    fn alpha_is_preserved_for_png_output() {
        let rgba = DynamicImage::ImageRgba8(image::RgbaImage::from_fn(32, 32, |x, _| {
            image::Rgba([0, 128, 255, if x < 16 { 0 } else { 255 }])
        }));
        let opts = OptimizeOptions {
            width: Some(16),
            ..opts(OutputFormat::Png)
        };
        let out = optimize(&png_bytes(&rgba), &opts, &Limits::default()).unwrap();
        let img = decode(&out).to_rgba8();
        assert_eq!(img.get_pixel(1, 8)[3], 0);
        assert_eq!(img.get_pixel(14, 8)[3], 255);
        // Premultiplied filtering: the visible right half keeps its colour at the edge.
        let edge = img.get_pixel(9, 8);
        assert!(edge[3] == 0 || (edge[1] > 100 && edge[2] > 200), "{edge:?}");
    }

    fn fit_size(fit: Fit, w: Option<u32>, h: Option<u32>, enlarge: bool) -> (u32, u32) {
        let o = OptimizeOptions {
            width: w,
            height: h,
            fit,
            enlarge,
            ..opts(OutputFormat::Png)
        };
        let out = optimize(&png_bytes(&gradient(400, 200)), &o, &Limits::default()).unwrap();
        (out.width, out.height)
    }

    #[test]
    fn fit_modes_produce_expected_sizes() {
        assert_eq!(
            fit_size(Fit::Inside, Some(100), Some(100), false),
            (100, 50)
        );
        assert_eq!(
            fit_size(Fit::Cover, Some(100), Some(100), false),
            (100, 100)
        );
        assert_eq!(
            fit_size(Fit::Contain, Some(100), Some(100), false),
            (100, 100)
        );
        assert_eq!(fit_size(Fit::Fill, Some(100), Some(100), false), (100, 100));
        assert_eq!(
            fit_size(Fit::Cover, Some(100), None, false),
            (100, 50),
            "one dimension = inside"
        );
    }

    #[test]
    fn no_enlargement_by_default() {
        assert_eq!(fit_size(Fit::Inside, Some(800), None, false), (400, 200));
        assert_eq!(fit_size(Fit::Inside, Some(800), None, true), (800, 400));
        // Cover without enlargement keeps the target aspect at the largest size the source allows.
        assert_eq!(
            fit_size(Fit::Cover, Some(800), Some(800), false),
            (200, 200)
        );
        assert_eq!(fit_size(Fit::Fill, Some(800), Some(100), false), (400, 100));
    }

    #[test]
    fn contain_pads_transparent_for_png_and_background_for_jpeg() {
        let input = png_bytes(&gradient(400, 200));
        let png = OptimizeOptions {
            width: Some(100),
            height: Some(100),
            fit: Fit::Contain,
            ..opts(OutputFormat::Png)
        };
        let img = decode(&optimize(&input, &png, &Limits::default()).unwrap()).to_rgba8();
        assert_eq!(
            img.get_pixel(50, 5)[3],
            0,
            "top band is transparent padding"
        );
        assert_eq!(img.get_pixel(50, 50)[3], 255);

        let jpeg = OptimizeOptions {
            format: OutputFormat::Jpeg,
            ..png
        };
        let img = decode(&optimize(&input, &jpeg, &Limits::default()).unwrap()).to_rgb8();
        assert!(
            img.get_pixel(50, 5).0.iter().all(|&c| c > 245),
            "top band is white padding"
        );
    }

    #[test]
    fn cover_crops_the_centre() {
        // 300x100: red | green | blue thirds. Square cover keeps the green centre.
        let src = DynamicImage::ImageRgb8(image::RgbImage::from_fn(300, 100, |x, _| match x {
            0..=99 => image::Rgb([255, 0, 0]),
            100..=199 => image::Rgb([0, 255, 0]),
            _ => image::Rgb([0, 0, 255]),
        }));
        let o = OptimizeOptions {
            width: Some(50),
            height: Some(50),
            fit: Fit::Cover,
            ..opts(OutputFormat::Png)
        };
        let img = decode(&optimize(&png_bytes(&src), &o, &Limits::default()).unwrap()).to_rgb8();
        for (x, y) in [(2, 2), (25, 25), (47, 47)] {
            let p = img.get_pixel(x, y);
            assert!(p[1] > 200 && p[0] < 40 && p[2] < 40, "({x},{y}) = {p:?}");
        }
    }

    #[test]
    fn fit_parse() {
        assert_eq!(Fit::parse("COVER"), Some(Fit::Cover));
        assert_eq!(Fit::parse("inside"), Some(Fit::Inside));
        assert_eq!(Fit::parse("stretch"), None);
    }

    // ── Shrink-on-load ───────────────────────────────────────────────────────

    /// Mean absolute per-channel difference between two equally sized images.
    #[cfg(feature = "shrink-on-load")]
    fn mean_abs_diff(a: &DynamicImage, b: &DynamicImage) -> f64 {
        assert_eq!((a.width(), a.height()), (b.width(), b.height()));
        let (a, b) = (a.to_rgb8(), b.to_rgb8());
        let sum: u64 = a
            .as_raw()
            .iter()
            .zip(b.as_raw())
            .map(|(x, y)| u64::from(x.abs_diff(*y)))
            .sum();
        sum as f64 / a.as_raw().len() as f64
    }

    /// 1001x605 (not a multiple of 8: at 1/4 scale the last decoded column and row
    /// are 3/4 padding) with a 64 px checkerboard over gradients, so a crop that is
    /// off by a fraction of a pixel, or a wrong orientation, gives a large error.
    fn shrink_source() -> DynamicImage {
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(1001, 605, |x, y| {
            let g = ((x * 255) / 1001) as u8;
            let b = ((y * 255) / 605) as u8;
            if (x / 64 + y / 64) % 2 == 0 {
                image::Rgb([230, g / 2, b])
            } else {
                image::Rgb([20, g, 255 - b / 2])
            }
        }))
    }

    #[cfg(feature = "shrink-on-load")]
    #[test]
    fn shrink_divisor_keeps_twice_the_output_resolution() {
        let geo = |cw: f64, rw: u32| Geometry {
            crop: (0.0, 0.0, cw, cw),
            resized: (rw, rw),
            canvas: (rw, rw),
        };
        assert_eq!(jpeg_shrink_divisor(&geo(4000.0, 250)), 8); // 16x
        assert_eq!(jpeg_shrink_divisor(&geo(4000.0, 251)), 4); // just under 16x
        assert_eq!(jpeg_shrink_divisor(&geo(4000.0, 500)), 4); // 8x
        assert_eq!(jpeg_shrink_divisor(&geo(4000.0, 1000)), 2); // 4x
        assert_eq!(jpeg_shrink_divisor(&geo(4000.0, 1001)), 1); // under 4x
        assert_eq!(jpeg_shrink_divisor(&geo(4000.0, 4000)), 1);
    }

    #[cfg(feature = "shrink-on-load")]
    #[test]
    fn shrink_on_load_matches_full_decode_for_every_orientation() {
        let src = shrink_source();
        for orientation in 1..=8u16 {
            let input = jpeg_with(&src, Some(orientation), None);
            for (w, h, fit) in [
                (Some(120), None, Fit::Inside),
                (Some(110), Some(110), Fit::Cover),
                (Some(120), Some(60), Fit::Fill),
            ] {
                let options = OptimizeOptions {
                    width: w,
                    height: h,
                    fit,
                    format: OutputFormat::Png,
                    ..OptimizeOptions::default()
                };
                // The shrink path must actually be taken for these requests.
                let (_, geo) = try_shrink(&input, &options).unwrap_or_else(|| {
                    panic!("orientation {orientation} {fit:?}: shrink path not taken")
                });
                let out = optimize(&input, &options, &Limits::default()).unwrap();
                // Output size is planned on the full-size oriented image.
                let o = image::metadata::Orientation::from_exif(orientation as u8).unwrap();
                let (ow, oh) = if swaps_axes(o) {
                    (605, 1001)
                } else {
                    (1001, 605)
                };
                let full = plan_geometry(ow, oh, &options);
                assert_eq!(
                    (out.width, out.height),
                    full.canvas,
                    "orientation {orientation} {fit:?}"
                );
                assert_eq!(geo.resized, full.resized);

                // Pixels match a full decode + orientation + Lanczos3 of the same crop.
                let mut reference = image::load_from_memory(&input).unwrap();
                reference.apply_orientation(o);
                let (l, t, cw, ch) = full.crop;
                let reference = reference
                    .crop_imm(
                        l.round() as u32,
                        t.round() as u32,
                        cw.round() as u32,
                        ch.round() as u32,
                    )
                    .resize_exact(out.width, out.height, image::imageops::FilterType::Lanczos3);
                let diff = mean_abs_diff(&decode(&out), &reference);
                // Correct mapping: <= 0.74. A crop off by the edge padding or a
                // wrong scale: >= 1.99 on every case it affects (mutation-tested).
                assert!(
                    diff < 1.5,
                    "orientation {orientation} {fit:?}: mean abs diff {diff:.2}"
                );
            }
        }
    }

    #[cfg(feature = "shrink-on-load")]
    #[test]
    fn small_downscales_and_non_jpeg_use_the_full_decoder() {
        let input = jpeg_with(&shrink_source(), None, None);
        let options = OptimizeOptions {
            width: Some(400), // 2.5x: below 2 x SHRINK_HEADROOM
            ..OptimizeOptions::default()
        };
        assert!(try_shrink(&input, &options).is_none());
        let png = png_bytes(&shrink_source());
        let small = OptimizeOptions {
            width: Some(50),
            ..OptimizeOptions::default()
        };
        assert!(try_shrink(&png, &small).is_none());
    }

    #[cfg(all(feature = "shrink-on-load", feature = "icc"))]
    #[test]
    fn shrink_on_load_keeps_the_icc_profile() {
        let red = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            640,
            640,
            image::Rgb([255, 0, 0]),
        ));
        let tagged = jpeg_with(&red, None, Some(swapped_primaries_icc()));
        let options = OptimizeOptions {
            width: Some(40),
            format: OutputFormat::Png,
            ..OptimizeOptions::default()
        };
        assert!(try_shrink(&tagged, &options).is_some(), "shrink path taken");
        let out = optimize(&tagged, &options, &Limits::default()).unwrap();
        let px = *decode(&out).to_rgb8().get_pixel(20, 20);
        assert!(px[1] > 200 && px[0] < 80, "converted to sRGB: {px:?}");
    }

    #[test]
    fn encoded_output_has_no_spare_capacity() {
        for format in [OutputFormat::Jpeg, OutputFormat::Png] {
            let out = optimize(
                &png_bytes(&gradient(300, 200)),
                &opts(format),
                &Limits::default(),
            )
            .unwrap();
            assert_eq!(out.data.len(), out.data.capacity(), "{format:?}");
        }
    }

    // ── estimate_memory ──────────────────────────────────────────────────────

    #[test]
    fn jpeg_frame_info_reads_sampling_and_never_panics() {
        let color = jpeg_with(&gradient(64, 48), None, None);
        let f = jpeg_frame_info(&color).unwrap();
        assert!(!f.progressive);
        assert_eq!((f.components, f.precision), (3, 8));
        assert!(
            matches!(f.samples_per_px_x64, 96 | 128 | 192),
            "{}",
            f.samples_per_px_x64
        );
        // Hand-made headers: SOI, then SOF0 grayscale / SOF2 colour 4:2:0.
        let gray = [
            0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 8, 0, 16, 0, 16, 1, 1, 0x11, 0,
        ];
        let g = jpeg_frame_info(&gray).unwrap();
        assert_eq!(
            (g.progressive, g.components, g.samples_per_px_x64),
            (false, 1, 64)
        );
        let progressive_420 = [
            0xFF, 0xD8, 0xFF, 0xC2, 0, 17, 8, 0, 16, 0, 16, 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1,
        ];
        let p = jpeg_frame_info(&progressive_420).unwrap();
        assert_eq!(
            (p.progressive, p.components, p.samples_per_px_x64),
            (true, 3, 96)
        );
        // Every truncation of a real file: no panic, and no frame once SOF is cut.
        for n in 0..color.len().min(2048) {
            let _ = jpeg_frame_info(&color[..n]);
        }
        assert!(jpeg_frame_info(&[0xFF, 0xD8, 0xFF]).is_none());
        assert!(jpeg_frame_info(&[0xFF, 0xD8, 0xFF, 0xDA, 0, 2]).is_none());
    }

    #[test]
    fn estimate_rejects_what_optimize_rejects() {
        let options = OptimizeOptions::default();
        assert!(matches!(
            estimate_memory(&[0, 1, 2, 3], &options, &Limits::default()),
            Err(OptimizerError::DecodeError(_))
        ));
        let limits = Limits {
            max_input_pixels: 100,
            ..Limits::default()
        };
        assert!(matches!(
            estimate_memory(&png_bytes(&gradient(20, 20)), &options, &limits),
            Err(OptimizerError::ImageTooLarge { .. })
        ));
        let bad = OptimizeOptions {
            quality: 0.0,
            ..OptimizeOptions::default()
        };
        assert!(estimate_memory(MINIMAL_PNG, &bad, &Limits::default()).is_err());
    }

    #[test]
    fn estimate_scales_with_decoded_and_encoded_pixels() {
        let input = png_bytes(&gradient(1200, 800));
        let est = |w: u32, format: OutputFormat| {
            let options = OptimizeOptions {
                width: Some(w),
                format,
                ..OptimizeOptions::default()
            };
            estimate_memory(&input, &options, &Limits::default()).unwrap()
        };
        // Decoded source alone is 1200*800*3 bytes.
        assert!(est(100, OutputFormat::Png) > 1200 * 800 * 3);
        // AVIF working memory dominates and grows with the output size.
        assert!(est(1200, OutputFormat::Avif) > est(600, OutputFormat::Avif));
        assert!(est(1200, OutputFormat::Avif) > est(1200, OutputFormat::Jpeg));
    }

    /// Runs the shrink-on-load path the way `decode_probed` does; `None` if it
    /// does not apply or fails.
    #[cfg(feature = "shrink-on-load")]
    fn try_shrink(input: &[u8], options: &OptimizeOptions) -> Option<(DynamicImage, Geometry)> {
        let limits = Limits::default();
        let mut dec = open_decoder(input, &limits).ok()?;
        let o = dec
            .orientation()
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        let (w, h) = dec.dimensions();
        drop(dec);
        if !jpeg_frame_info(input).is_some_and(|f| shrink_eligible(input, &f)) {
            return None;
        }
        let (ow, oh) = if swaps_axes(o) { (h, w) } else { (w, h) };
        let geo = plan_geometry(ow, oh, options);
        let d = jpeg_shrink_divisor(&geo);
        if d < 2 {
            return None;
        }
        decode_jpeg_shrunk(input, (w, h), o, geo, d, &limits)
    }

    /// Width-only request in PNG.
    fn png_w(w: u32) -> OptimizeOptions {
        OptimizeOptions {
            width: Some(w),
            format: OutputFormat::Png,
            ..OptimizeOptions::default()
        }
    }

    #[test]
    fn estimate_covers_the_full_size_decode_even_for_thumbnails() {
        // A thumbnail can still fall back to a full-size decode, so the estimate
        // must cover the full decoded image (1001 x 605 x 3) for any output size.
        let input = jpeg_with(&shrink_source(), None, None);
        let est = estimate_memory(&input, &png_w(60), &Limits::default()).unwrap();
        assert!(est >= 1001 * 605 * 3, "{est}");
    }

    #[test]
    fn estimate_covers_the_exif_rotation_buffer() {
        // Orientation 6 rotates by 90 degrees: two full-size buffers at once.
        let input = jpeg_with(&shrink_source(), Some(6), None);
        let options = OptimizeOptions {
            format: OutputFormat::Png,
            ..OptimizeOptions::default()
        };
        let est = estimate_memory(&input, &options, &Limits::default()).unwrap();
        assert!(est >= 2 * 1001 * 605 * 3, "{est}");
    }

    #[cfg(feature = "shrink-on-load")]
    #[test]
    fn truncated_and_corrupt_jpegs_skip_or_survive_the_shrink_path() {
        let full = jpeg_with(&shrink_source(), None, None);
        // Missing EOI (a truncated download): not eligible, decoded once at full size.
        let truncated = &full[..full.len() - 2];
        assert!(try_shrink(truncated, &png_w(60)).is_none());
        let out = optimize(truncated, &png_w(60), &Limits::default()).unwrap();
        assert_eq!(out.width, 60);
        // Corrupt scan data with an EOI: either path may reject it, nothing panics.
        let mut corrupt = full.clone();
        let mid = corrupt.len() / 2;
        corrupt[mid..mid + 64].fill(0xFF);
        let _ = optimize(&corrupt, &png_w(60), &Limits::default());
    }

    #[cfg(feature = "shrink-on-load")]
    #[test]
    fn orientation_does_not_depend_on_the_decode_path() {
        // EXIF orientation 6, then an APP1 that is exactly "Exif\0\0" (no TIFF data).
        // jpeg-decoder and zune disagree on such a segment; both paths must use the
        // orientation the default decoder reads.
        let base = jpeg_with(&shrink_source(), Some(6), None);
        // Insert right after the EXIF APP1 (segments before it: SOI, JFIF APP0).
        let mut i = 2;
        let insert_at = loop {
            let len = usize::from(u16::from_be_bytes([base[i + 2], base[i + 3]]));
            if base[i + 1] == 0xE1 && &base[i + 4..i + 8] == b"Exif" {
                break i + 2 + len;
            }
            i += 2 + len;
        };
        let mut crafted = base[..insert_at].to_vec();
        crafted.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x08, b'E', b'x', b'i', b'f', 0, 0]);
        crafted.extend_from_slice(&base[insert_at..]);
        let small = optimize(&crafted, &png_w(60), &Limits::default()).unwrap();
        let large = optimize(&crafted, &png_w(500), &Limits::default()).unwrap();
        assert_eq!(
            small.height > small.width,
            large.height > large.width,
            "60 px: {}x{}, 500 px: {}x{}",
            small.width,
            small.height,
            large.width,
            large.height
        );
    }

    // ── AVIF output limit ────────────────────────────────────────────────────

    #[test]
    fn avif_over_the_pixel_limit_is_rejected_from_the_header() {
        // Header only, no pixel data: decoding would fail, so `AvifTooLarge` shows
        // the check runs before any pixels are decoded.
        let input = png_header_only(4000, 3000);
        let limits = Limits {
            max_avif_output_pixels: 2048 * 2048,
            ..Limits::default()
        };
        let avif = opts(OutputFormat::Avif);
        let too_large = |r: Result<u64, OptimizerError>| {
            matches!(
                r,
                Err(OptimizerError::AvifTooLarge {
                    width: 4000,
                    height: 3000,
                    max_pixels: 4_194_304
                })
            )
        };
        assert!(too_large(estimate_memory(&input, &avif, &limits)));
        assert!(too_large(optimize(&input, &avif, &limits).map(|_| 0)));
        // A resize under the limit, and every other format, pass the check.
        let small = OptimizeOptions {
            width: Some(2000),
            ..avif
        };
        assert!(estimate_memory(&input, &small, &limits).is_ok());
        assert!(matches!(
            optimize(&input, &small, &limits),
            Err(OptimizerError::DecodeError(_))
        ));
        for format in [OutputFormat::WebP, OutputFormat::Jpeg, OutputFormat::Png] {
            assert!(estimate_memory(&input, &opts(format), &limits).is_ok());
        }
        // 0 turns AVIF output off.
        let off = Limits {
            max_avif_output_pixels: 0,
            ..Limits::default()
        };
        assert!(matches!(
            estimate_memory(&input, &small, &off),
            Err(OptimizerError::AvifTooLarge { max_pixels: 0, .. })
        ));
    }

    #[test]
    fn default_avif_limit_bounds_implicit_full_size_output() {
        // Without w/h the output keeps the source size, which max_output_dimension
        // does not bound: 6000x4000 = 24 MP is over the 4096x4096 default.
        let input = png_header_only(6000, 4000);
        assert!(matches!(
            estimate_memory(&input, &opts(OutputFormat::Avif), &Limits::default()),
            Err(OptimizerError::AvifTooLarge {
                width: 6000,
                height: 4000,
                ..
            })
        ));
        let resized = OptimizeOptions {
            width: Some(4096),
            ..opts(OutputFormat::Avif)
        };
        assert!(estimate_memory(&input, &resized, &Limits::default()).is_ok());
    }

    #[test]
    fn avif_limit_applies_to_the_oriented_contain_canvas() {
        // 600x200 stored, EXIF 6 → 200x600. w=100 (inside) → 100x300 = 30 000 px;
        // ignoring the orientation would give 100x33.
        let rotated = jpeg_with(&gradient(600, 200), Some(6), None);
        let limits = Limits {
            max_avif_output_pixels: 20_000,
            ..Limits::default()
        };
        let w100 = OptimizeOptions {
            width: Some(100),
            ..opts(OutputFormat::Avif)
        };
        assert!(matches!(
            estimate_memory(&rotated, &w100, &limits),
            Err(OptimizerError::AvifTooLarge {
                width: 100,
                height: 300,
                ..
            })
        ));
        // contain pads to the full box: 150x150 = 22 500 px, over the limit, while
        // inside gives 50x150 = 7 500 px.
        let boxed = |fit| OptimizeOptions {
            width: Some(150),
            height: Some(150),
            fit,
            ..opts(OutputFormat::Avif)
        };
        assert!(matches!(
            estimate_memory(&rotated, &boxed(Fit::Contain), &limits),
            Err(OptimizerError::AvifTooLarge { .. })
        ));
        assert!(estimate_memory(&rotated, &boxed(Fit::Inside), &limits).is_ok());
    }

    #[cfg(feature = "avif")]
    #[test]
    fn avif_at_the_limit_still_encodes() {
        let input = png_bytes(&gradient(64, 48));
        let limits = Limits {
            max_avif_output_pixels: 64 * 48,
            ..Limits::default()
        };
        let out = optimize(&input, &opts(OutputFormat::Avif), &limits).unwrap();
        assert_eq!((out.width, out.height, out.mime), (64, 48, "image/avif"));
    }
}
