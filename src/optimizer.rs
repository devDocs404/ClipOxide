use crate::config::{Config, OutputFormat, ResizeMode};
use fast_image_resize::images::Image;
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};
use std::borrow::Cow;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputSourceFormat {
    Png,
    Dib,
}

#[derive(Debug, Clone)]
pub struct InputImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub original_size: usize,
    pub source_format: InputSourceFormat,
}

#[derive(Debug, Clone)]
pub enum OptimizationOutcome {
    Optimized {
        bytes: Vec<u8>,
        format: OutputFormat,
        alpha_fallback: bool,
        original_size: usize,
        optimized_size: usize,
        width: u32,
        height: u32,
    },
    AlreadyOptimal {
        original_size: usize,
    },
    SkippedTooSmall,
}

pub fn format_bytes(bytes: usize) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{} KB", (bytes as f64 / 1024.0).round() as usize)
    } else {
        format!("{bytes} B")
    }
}

fn compute_target_dimensions(width: u32, height: u32, config: &Config) -> (u32, u32) {
    match config.resize_mode {
        ResizeMode::None => (width, height),
        ResizeMode::Percentage => {
            let scale = (config.resize_percentage.clamp(10, 99) as f64) / 100.0;
            let dst_w = ((width as f64) * scale).round().max(1.0) as u32;
            let dst_h = ((height as f64) * scale).round().max(1.0) as u32;
            (dst_w, dst_h)
        }
        ResizeMode::MaxDimension => {
            let max_dim = config.max_dimension.clamp(128, 8192);
            let longest = width.max(height);
            if longest <= max_dim {
                (width, height)
            } else {
                let scale = (max_dim as f64) / (longest as f64);
                let dst_w = ((width as f64) * scale).round().max(1.0) as u32;
                let dst_h = ((height as f64) * scale).round().max(1.0) as u32;
                (dst_w, dst_h)
            }
        }
    }
}

fn resize_rgba(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<u8>, String> {
    let src_image = Image::from_vec_u8(src_w, src_h, rgba.to_vec(), PixelType::U8x4)
        .map_err(|e| format!("Failed to wrap source image for resize: {e}"))?;
    let mut dst_image = Image::new(dst_w, dst_h, PixelType::U8x4);
    let mut resizer = Resizer::new();
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    resizer
        .resize(&src_image, &mut dst_image, &options)
        .map_err(|e| format!("Resize failed: {e}"))?;
    Ok(dst_image.into_vec())
}

fn rgba_to_rgb(rgba: &[u8]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((rgba.len() / 4) * 3);
    for px in rgba.as_chunks::<4>().0 {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }
    rgb
}

fn encode_png(rgba: &[u8], width: u32, height: u32, has_alpha: bool) -> Result<Vec<u8>, String> {
    let mut raw_png = Vec::new();
    if has_alpha {
        PngEncoder::new(&mut raw_png)
            .write_image(rgba, width, height, ExtendedColorType::Rgba8)
            .map_err(|e| format!("PNG encode failed: {e}"))?;
    } else {
        let rgb = rgba_to_rgb(rgba);
        PngEncoder::new(&mut raw_png)
            .write_image(&rgb, width, height, ExtendedColorType::Rgb8)
            .map_err(|e| format!("PNG encode failed: {e}"))?;
    }
    let mut opts = oxipng::Options::from_preset(2);
    opts.strip = oxipng::StripChunks::Safe;
    oxipng::optimize_from_memory(&raw_png, &opts).map_err(|e| format!("oxipng failed: {e}"))
}

fn encode_jpeg(rgba: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>, String> {
    let w = u16::try_from(width).map_err(|_| "Image width exceeds JPEG limit".to_string())?;
    let h = u16::try_from(height).map_err(|_| "Image height exceeds JPEG limit".to_string())?;
    let rgb = rgba_to_rgb(rgba);
    let mut out = Vec::new();
    let encoder = jpeg_encoder::Encoder::new(&mut out, quality.clamp(10, 100));
    encoder
        .encode(&rgb, w, h, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| format!("JPEG encode failed: {e}"))?;
    Ok(out)
}

fn encode_webp(rgba: &[u8], width: u32, height: u32, quality: u8) -> Vec<u8> {
    let encoder = webp::Encoder::from_rgba(rgba, width, height);
    if quality >= 100 {
        encoder.encode_lossless().to_vec()
    } else {
        encoder.encode(quality.clamp(10, 99) as f32).to_vec()
    }
}

pub fn optimize_image(input: &InputImage, config: &Config) -> Result<OptimizationOutcome, String> {
    if input.width < 32 || input.height < 32 {
        return Ok(OptimizationOutcome::SkippedTooSmall);
    }

    let expected_len = (input.width as usize)
        .checked_mul(input.height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "Image size overflow".to_string())?;
    if input.rgba.len() != expected_len {
        return Err(format!(
            "RGBA buffer size mismatch: got {}, expected {expected_len}",
            input.rgba.len()
        ));
    }

    let (dst_w, dst_h) = compute_target_dimensions(input.width, input.height, config);
    let resized = (dst_w, dst_h) != (input.width, input.height);
    let pixels: Cow<'_, [u8]> = if resized {
        Cow::Owned(resize_rgba(&input.rgba, input.width, input.height, dst_w, dst_h)?)
    } else {
        Cow::Borrowed(&input.rgba)
    };

    let has_alpha = pixels.as_chunks::<4>().0.iter().any(|px| px[3] < 255);
    let (effective_format, alpha_fallback) = if config.format == OutputFormat::Jpeg && has_alpha {
        (OutputFormat::Png, true)
    } else {
        (config.format, false)
    };

    let encoded = match effective_format {
        OutputFormat::Png => encode_png(&pixels, dst_w, dst_h, has_alpha)?,
        OutputFormat::Jpeg => encode_jpeg(&pixels, dst_w, dst_h, config.quality)?,
        OutputFormat::WebP => encode_webp(&pixels, dst_w, dst_h, config.quality),
    };

    // Guardrail: never replace an existing PNG with a larger PNG if no resize occurred.
    if effective_format == OutputFormat::Png
        && input.source_format == InputSourceFormat::Png
        && !resized
        && encoded.len() >= input.original_size
    {
        return Ok(OptimizationOutcome::AlreadyOptimal {
            original_size: input.original_size,
        });
    }

    let optimized_size = encoded.len();
    Ok(OptimizationOutcome::Optimized {
        bytes: encoded,
        format: effective_format,
        alpha_fallback,
        original_size: input.original_size,
        optimized_size,
        width: dst_w,
        height: dst_h,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_rgba(w: u32, h: u32, alpha: u8) -> Vec<u8> {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.push(((x * 3 + y) % 256) as u8);
                rgba.push(((y * 5 + x) % 256) as u8);
                rgba.push((((x ^ y) * 7) % 256) as u8);
                rgba.push(alpha);
            }
        }
        rgba
    }

    #[test]
    fn skips_tiny_images() {
        let input = InputImage {
            width: 16,
            height: 16,
            rgba: make_test_rgba(16, 16, 255),
            original_size: 16 * 16 * 4,
            source_format: InputSourceFormat::Dib,
        };
        let res = optimize_image(&input, &Config::default()).unwrap();
        assert!(matches!(res, OptimizationOutcome::SkippedTooSmall));
    }

    #[test]
    fn optimizes_to_webp_jpeg_and_png() {
        let rgba = make_test_rgba(128, 96, 255);
        let orig_size = rgba.len();
        let input = InputImage {
            width: 128,
            height: 96,
            rgba,
            original_size: orig_size,
            source_format: InputSourceFormat::Dib,
        };

        for fmt in [OutputFormat::WebP, OutputFormat::Jpeg, OutputFormat::Png] {
            let cfg = Config {
                format: fmt,
                quality: 80,
                ..Config::default()
            };
            match optimize_image(&input, &cfg).expect("optimize") {
                OptimizationOutcome::Optimized {
                    bytes,
                    format,
                    alpha_fallback,
                    optimized_size,
                    width,
                    height,
                    ..
                } => {
                    assert_eq!(format, fmt);
                    assert!(!alpha_fallback);
                    assert_eq!(width, 128);
                    assert_eq!(height, 96);
                    assert!(!bytes.is_empty());
                    assert!(optimized_size < orig_size);
                }
                other => panic!("Unexpected outcome for {fmt:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn jpeg_falls_back_to_png_when_alpha_present() {
        let input = InputImage {
            width: 64,
            height: 64,
            rgba: make_test_rgba(64, 64, 128),
            original_size: 64 * 64 * 4,
            source_format: InputSourceFormat::Dib,
        };
        let cfg = Config {
            format: OutputFormat::Jpeg,
            ..Config::default()
        };
        match optimize_image(&input, &cfg).expect("optimize alpha fallback") {
            OptimizationOutcome::Optimized {
                format,
                alpha_fallback,
                ..
            } => {
                assert_eq!(format, OutputFormat::Png);
                assert!(alpha_fallback);
            }
            other => panic!("Expected Optimized with fallback, got {other:?}"),
        }
    }

    #[test]
    fn resize_percentage_and_max_dimension_no_upscale() {
        let input = InputImage {
            width: 200,
            height: 100,
            rgba: make_test_rgba(200, 100, 255),
            original_size: 200 * 100 * 4,
            source_format: InputSourceFormat::Dib,
        };

        let pct_cfg = Config {
            resize_mode: ResizeMode::Percentage,
            resize_percentage: 50,
            ..Config::default()
        };
        match optimize_image(&input, &pct_cfg).unwrap() {
            OptimizationOutcome::Optimized { width, height, .. } => {
                assert_eq!((width, height), (100, 50));
            }
            other => panic!("Expected Optimized, got {other:?}"),
        }

        let max_cfg = Config {
            resize_mode: ResizeMode::MaxDimension,
            max_dimension: 128,
            ..Config::default()
        };
        match optimize_image(&input, &max_cfg).unwrap() {
            OptimizationOutcome::Optimized { width, height, .. } => {
                assert_eq!((width, height), (128, 64));
            }
            other => panic!("Expected Optimized, got {other:?}"),
        }

        // Never upscale when image is already smaller than max_dimension
        let no_upscale_cfg = Config {
            resize_mode: ResizeMode::MaxDimension,
            max_dimension: 1920,
            ..Config::default()
        };
        match optimize_image(&input, &no_upscale_cfg).unwrap() {
            OptimizationOutcome::Optimized { width, height, .. } => {
                assert_eq!((width, height), (200, 100));
            }
            other => panic!("Expected Optimized, got {other:?}"),
        }
    }

    #[test]
    fn png_guardrail_skips_when_already_smaller() {
        let rgba = make_test_rgba(64, 64, 255);
        let input = InputImage {
            width: 64,
            height: 64,
            rgba,
            original_size: 10, // impossibly small existing PNG
            source_format: InputSourceFormat::Png,
        };
        let cfg = Config {
            format: OutputFormat::Png,
            ..Config::default()
        };
        let res = optimize_image(&input, &cfg).unwrap();
        assert!(matches!(
            res,
            OptimizationOutcome::AlreadyOptimal { original_size: 10 }
        ));
    }

    #[test]
    fn format_bytes_human_readable() {
        assert_eq!(format_bytes(840), "840 B");
        assert_eq!(format_bytes(317_440), "310 KB");
        assert_eq!(format_bytes(2_516_582), "2.4 MB");
    }
}
