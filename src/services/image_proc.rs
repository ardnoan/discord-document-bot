use anyhow::{Context, Result};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{Rgb, RgbImage};

#[derive(Debug, Clone)]
pub struct ProcessedImage {
    pub jpeg_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Decode any supported image (JPEG/PNG/WEBP/TIFF/GIF/BMP/ICO), downscale if wider than `max_width_px`,
/// and re-encode as JPEG with the given quality to keep memory and output size small.
pub fn process_image(raw: &[u8], max_width_px: u32, jpeg_quality: u8) -> Result<ProcessedImage> {
    let img = image::load_from_memory(raw)
        .map_err(|e| anyhow::anyhow!("Gagal mendekode gambar ({e})"))?;
    let resized = if img.width() > max_width_px {
        let new_h = ((img.height() as f64) * (max_width_px as f64 / img.width() as f64))
            .round()
            .max(1.0) as u32;
        img.resize_exact(max_width_px, new_h, FilterType::Triangle)
    } else {
        img
    };

    let rgba = resized.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    // Composite transparent pixels over pure white so PDF/DOCX pages stay clean
    let mut rgb = RgbImage::new(width, height);
    for (x, y, px) in rgba.enumerate_pixels() {
        let a = px[3] as u16;
        let r = ((px[0] as u16 * a) + (255 * (255 - a))) / 255;
        let g = ((px[1] as u16 * a) + (255 * (255 - a))) / 255;
        let b = ((px[2] as u16 * a) + (255 * (255 - a))) / 255;
        rgb.put_pixel(x, y, Rgb([r as u8, g as u8, b as u8]));
    }
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, jpeg_quality.clamp(30, 100));
    encoder
        .encode_image(&rgb)
        .context("Gagal mengompresi gambar ke JPEG")?;

    Ok(ProcessedImage {
        jpeg_bytes: out,
        width,
        height,
    })
}

/// Generate a light neutral placeholder JPEG for starter `.docx` templates.
pub fn make_placeholder_jpeg(width: u32, height: u32) -> Result<Vec<u8>> {
    let mut img = RgbImage::from_pixel(width, height, Rgb([235, 240, 246]));
    let border = Rgb([148, 163, 184]);
    for x in 0..width {
        for b in 0..4u32.min(height) {
            img.put_pixel(x, b, border);
            img.put_pixel(x, height - 1 - b, border);
        }
    }
    for y in 0..height {
        for b in 0..4u32.min(width) {
            img.put_pixel(b, y, border);
            img.put_pixel(width - 1 - b, y, border);
        }
    }
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, 80);
    encoder.encode_image(&img)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn downscales_wide_image_and_outputs_jpeg() {
        let big = RgbImage::from_pixel(2000, 1000, Rgb([30, 100, 200]));
        let mut png_bytes = Vec::new();
        big.write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();

        let processed = process_image(&png_bytes, 1000, 80).unwrap();
        assert_eq!(processed.width, 1000);
        assert_eq!(processed.height, 500);
        assert!(processed.jpeg_bytes.starts_with(&[0xFF, 0xD8, 0xFF]));
    }

    #[test]
    fn decodes_tiff_image_even_when_misnamed_png() {
        let img = RgbImage::from_pixel(400, 200, Rgb([20, 160, 120]));
        let mut tiff_bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut tiff_bytes), image::ImageFormat::Tiff)
            .unwrap();

        let processed = process_image(&tiff_bytes, 1600, 85).unwrap();
        assert_eq!(processed.width, 400);
        assert_eq!(processed.height, 200);
        assert!(processed.jpeg_bytes.starts_with(&[0xFF, 0xD8, 0xFF]));
    }
}
