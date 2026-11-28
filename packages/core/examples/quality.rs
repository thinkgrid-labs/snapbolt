//! Resize quality of `snapbolt_core::optimize` against an independent reference.
//!
//! For each case, the reference is a full-size decode by the `image` crate,
//! an integer crop, and `image::imageops` Lanczos3 (f32). Snapbolt's output is
//! requested as PNG so no lossy encoder is involved; only decode + resize differ.
//! Prints luma SSIM (8×8 windows, stride 4) and PSNR.
//!
//! ```bash
//! cargo run --release -p snapbolt-core --features native --example quality -- --fixtures DIR
//! ```

use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView};
use snapbolt_core::{optimize, Fit, Limits, OptimizeOptions, OutputFormat};
use std::path::PathBuf;

struct Case {
    file: &'static str,
    width: u32,
    height: Option<u32>,
    fit: Fit,
}

const CASES: &[Case] = &[
    Case {
        file: "medium.jpg",
        width: 200,
        height: None,
        fit: Fit::Inside,
    },
    Case {
        file: "medium.jpg",
        width: 400,
        height: None,
        fit: Fit::Inside,
    },
    Case {
        file: "medium.jpg",
        width: 800,
        height: None,
        fit: Fit::Inside,
    },
    Case {
        file: "medium.jpg",
        width: 1200,
        height: None,
        fit: Fit::Inside,
    },
    Case {
        file: "large.jpg",
        width: 200,
        height: None,
        fit: Fit::Inside,
    },
    Case {
        file: "large.jpg",
        width: 400,
        height: None,
        fit: Fit::Inside,
    },
    Case {
        file: "large.jpg",
        width: 750,
        height: None,
        fit: Fit::Inside,
    },
    Case {
        file: "large.jpg",
        width: 1600,
        height: None,
        fit: Fit::Inside,
    },
    Case {
        file: "large.jpg",
        width: 400,
        height: Some(400),
        fit: Fit::Cover,
    },
    Case {
        file: "large-progressive.jpg",
        width: 400,
        height: None,
        fit: Fit::Inside,
    },
    Case {
        file: "gray.jpg",
        width: 300,
        height: None,
        fit: Fit::Inside,
    },
    Case {
        file: "medium-444.jpg",
        width: 400,
        height: None,
        fit: Fit::Inside,
    },
    Case {
        file: "rotated.jpg",
        width: 400,
        height: None,
        fit: Fit::Inside,
    },
    Case {
        file: "rotated.jpg",
        width: 300,
        height: Some(300),
        fit: Fit::Cover,
    },
];

/// Full-size decode with EXIF orientation applied.
fn decode_oriented(bytes: &[u8]) -> Result<DynamicImage, Box<dyn std::error::Error>> {
    use image::ImageDecoder;
    let mut dec = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()?
        .into_decoder()?;
    let orientation = dec.orientation()?;
    let mut img = DynamicImage::from_decoder(dec)?;
    img.apply_orientation(orientation);
    Ok(img)
}

fn luma(img: &DynamicImage) -> Vec<f64> {
    img.to_rgb8()
        .pixels()
        .map(|p| 0.299 * f64::from(p[0]) + 0.587 * f64::from(p[1]) + 0.114 * f64::from(p[2]))
        .collect()
}

fn ssim_psnr(a: &DynamicImage, b: &DynamicImage) -> (f64, f64) {
    assert_eq!(a.dimensions(), b.dimensions(), "same size");
    let (w, h) = (a.width() as usize, a.height() as usize);
    let (la, lb) = (luma(a), luma(b));
    let mse = la
        .iter()
        .zip(&lb)
        .map(|(x, y)| (x - y).powi(2))
        .sum::<f64>()
        / la.len() as f64;
    let psnr = if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (255.0f64.powi(2) / mse).log10()
    };
    let (c1, c2) = ((0.01f64 * 255.0).powi(2), (0.03f64 * 255.0).powi(2));
    let (mut total, mut n) = (0.0, 0usize);
    let mut y = 0;
    while y + 8 <= h {
        let mut x = 0;
        while x + 8 <= w {
            let (mut ma, mut mb) = (0.0, 0.0);
            for j in 0..8 {
                for i in 0..8 {
                    ma += la[(y + j) * w + x + i];
                    mb += lb[(y + j) * w + x + i];
                }
            }
            ma /= 64.0;
            mb /= 64.0;
            let (mut va, mut vb, mut cov) = (0.0, 0.0, 0.0);
            for j in 0..8 {
                for i in 0..8 {
                    let da = la[(y + j) * w + x + i] - ma;
                    let db = lb[(y + j) * w + x + i] - mb;
                    va += da * da;
                    vb += db * db;
                    cov += da * db;
                }
            }
            va /= 63.0;
            vb /= 63.0;
            cov /= 63.0;
            total += ((2.0 * ma * mb + c1) * (2.0 * cov + c2))
                / ((ma * ma + mb * mb + c1) * (va + vb + c2));
            n += 1;
            x += 4;
        }
        y += 4;
    }
    (total / n as f64, psnr)
}

fn reference(src: &DynamicImage, case: &Case, out_w: u32, out_h: u32) -> DynamicImage {
    let (sw, sh) = src.dimensions();
    let cropped = match (case.fit, case.height) {
        (Fit::Cover, Some(h)) => {
            let target = f64::from(case.width) / f64::from(h);
            let (cw, ch) = if f64::from(sw) / f64::from(sh) > target {
                ((f64::from(sh) * target).round() as u32, sh)
            } else {
                (sw, (f64::from(sw) / target).round() as u32)
            };
            src.crop_imm((sw - cw) / 2, (sh - ch) / 2, cw, ch)
        }
        _ => src.clone(),
    };
    cropped.resize_exact(out_w, out_h, FilterType::Lanczos3)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let dir = args
        .iter()
        .position(|a| a == "--fixtures")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .ok_or("--fixtures DIR required")?;
    println!("| source | request | output | SSIM | PSNR dB | ms |");
    println!("|---|---|---|---:|---:|---:|");
    for case in CASES {
        let path = dir.join(case.file);
        let Ok(input) = std::fs::read(&path) else {
            eprintln!("skip {} (missing)", case.file);
            continue;
        };
        let options = OptimizeOptions {
            width: Some(case.width),
            height: case.height,
            fit: case.fit,
            format: OutputFormat::Png,
            ..OptimizeOptions::default()
        };
        let t = std::time::Instant::now();
        let out = optimize(&input, &options, &Limits::default())?;
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        let got = image::load_from_memory(&out.data)?;
        let src = decode_oriented(&input)?;
        let want = reference(&src, case, out.width, out.height);
        let (ssim, psnr) = ssim_psnr(&want, &got);
        let req = match case.height {
            Some(h) => format!("{}x{h} {:?}", case.width, case.fit),
            None => format!("w={}", case.width),
        };
        println!(
            "| {} | {req} | {}x{} | {ssim:.4} | {psnr:.2} | {ms:.0} |",
            case.file, out.width, out.height
        );
    }
    Ok(())
}
