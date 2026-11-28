use snapbolt_core::{optimize_buffer, OptimizeOptions, OutputFormat};
use wasm_bindgen::prelude::*;

/// Returned by `optimize_image`. Call `.free()` after extracting `.data` and `.mime`.
#[wasm_bindgen]
pub struct OptimizeResult {
    data: Vec<u8>,
    mime: String,
}

#[wasm_bindgen]
impl OptimizeResult {
    #[wasm_bindgen(getter)]
    pub fn data(&self) -> Vec<u8> {
        self.data.clone()
    }

    #[wasm_bindgen(getter)]
    pub fn mime(&self) -> String {
        self.mime.clone()
    }
}

fn parse_format(s: &str) -> Result<OutputFormat, JsValue> {
    match s {
        "jpeg" | "jpg" => Ok(OutputFormat::Jpeg),
        "png" => Ok(OutputFormat::Png),
        // No WebP/AVIF encoder is compiled into the wasm32 build (libwebp needs C FFI);
        // these return an "Unsupported format" error from the core instead of passing
        // the input through under a wrong MIME type. Use the Canvas-based React hook
        // for WebP in the browser.
        "webp" => Ok(OutputFormat::WebP),
        "avif" => Ok(OutputFormat::Avif),
        other => Err(JsValue::from_str(&format!("Unknown format: {other}"))),
    }
}

/// Re-encodes `input` as JPEG or PNG. `webp` and `avif` throw "Unsupported format"
/// in this WebAssembly build. Always call `.free()` on the result after you are done with it.
#[wasm_bindgen]
pub fn optimize_image(input: &[u8], quality: f32, format: &str) -> Result<OptimizeResult, JsValue> {
    let options = OptimizeOptions {
        quality,
        format: parse_format(format)?,
        ..OptimizeOptions::default()
    };
    match optimize_buffer(input, &options) {
        Ok((data, mime)) => Ok(OptimizeResult {
            data,
            mime: mime.to_string(),
        }),
        Err(e) => Err(JsValue::from_str(&e.to_string())),
    }
}

/// Legacy passthrough — returns raw bytes unchanged for canvas encoding downstream.
#[wasm_bindgen]
pub fn optimize_image_sync(input: &[u8], _quality: f32) -> Vec<u8> {
    input.to_vec()
}
