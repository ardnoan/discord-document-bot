use std::io::Cursor;

use anyhow::{Context, Result};
use image::codecs::jpeg::JpegEncoder;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader, Rgb, RgbImage};

use crate::domain::lang::{pick, tr};

#[derive(Debug, Clone)]
pub struct ProcessedImage {
    pub jpeg_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Largest image accepted, as decoded bytes: about 55 megapixels of an ordinary photo. The server
/// has 512 MB in all, so anything bigger could take the whole bot down.
const MAX_DECODED_BYTES: u64 = 160 * 1024 * 1024;

/// Decode any supported image (JPEG/PNG/WEBP/TIFF/GIF/BMP/ICO), downscale if wider than `max_width_px`,
/// turn it upright (cameras only note the rotation in EXIF), and re-encode as JPEG with the given
/// quality to keep memory and output size small.
pub fn process_image(raw: &[u8], max_width_px: u32, jpeg_quality: u8) -> Result<ProcessedImage> {
    let undecodable = |e: image::ImageError| anyhow::anyhow!(tr!("The image could not be decoded ({e})", "Gagal mendekode gambar ({e})"));
    let mut reader = ImageReader::new(Cursor::new(raw)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(2 * MAX_DECODED_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(undecodable)?;
    if decoder.total_bytes() > MAX_DECODED_BYTES {
        let (width, height) = decoder.dimensions();
        anyhow::bail!(
            tr!("its resolution is too large ({width}×{height} pixels). Shrink it first, to at most about 50 megapixels", "resolusinya terlalu besar ({width}×{height} piksel). Kecilkan dulu, paling besar sekitar 50 megapiksel"
        ));
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(undecodable)?;

    // Shrink first and turn afterwards, so turning never needs a second full-size copy.
    let sideways = matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    let upright_width = if sideways { img.height() } else { img.width() };
    if upright_width > max_width_px {
        let scaled = |size: u32, width: u32| {
            let scale = f64::from(width) / f64::from(upright_width);
            (f64::from(size) * scale).round().max(1.0) as u32
        };
        // `resize_exact` works in floats, far larger than the photo itself. A plain average down to
        // twice the final size keeps that small without a visible difference.
        let double = max_width_px.saturating_mul(2);
        let (width, height) = (img.width(), img.height());
        if upright_width > double {
            img = img.thumbnail_exact(scaled(width, double), scaled(height, double));
        }
        let (width, height) = (scaled(width, max_width_px), scaled(height, max_width_px));
        img = shrink(&flatten(img), width, height).into();
    }
    img.apply_orientation(orientation);
    let rgb = flatten(img);
    let (width, height) = rgb.dimensions();
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, jpeg_quality.clamp(30, 100));
    encoder
        .encode_image(&rgb)
        .context(pick("The image could not be compressed to JPEG", "Gagal mengompresi gambar ke JPEG"))?;

    Ok(ProcessedImage {
        jpeg_bytes: out,
        width,
        height,
    })
}

/// The image without transparency: over pure white, so PDF/DOCX pages stay clean.
fn flatten(img: DynamicImage) -> RgbImage {
    if !img.color().has_alpha() {
        return img.into_rgb8();
    }
    let rgba = img.into_rgba8();
    let mut rgb = RgbImage::new(rgba.width(), rgba.height());
    for (from, to) in rgba.chunks_exact(4).zip(rgb.chunks_exact_mut(3)) {
        let alpha = u16::from(from[3]);
        for (from, to) in from.iter().zip(to) {
            *to = ((u16::from(*from) * alpha + 255 * (255 - alpha)) / 255) as u8;
        }
    }
    rgb
}

/// Bits after the binary point of the weights in [`shrink`].
const WEIGHT_BITS: u32 = 14;

/// Like `imageops::resize` with `FilterType::Triangle`, to within rounding, but in whole numbers:
/// about four times as fast, and without its float copy of the photo.
fn shrink(img: &RgbImage, width: u32, height: u32) -> RgbImage {
    const HALF: i32 = 1 << (WEIGHT_BITS - 1);
    let to_byte = |sum: i32| (sum >> WEIGHT_BITS).clamp(0, 255) as u8;
    let stride = img.width() as usize * 3;
    let columns = triangle_weights(img.width(), width);
    let mut out = RgbImage::new(width, height);
    let mut sums = vec![0i32; stride];
    let mut line = vec![0u8; stride];
    let out_rows = out.chunks_exact_mut(width as usize * 3);
    for ((top, weights), out_row) in triangle_weights(img.height(), height).iter().zip(out_rows) {
        sums.fill(HALF);
        for (row, weight) in img.as_raw()[top * stride..]
            .chunks_exact(stride)
            .zip(weights)
        {
            for (sum, byte) in sums.iter_mut().zip(row) {
                *sum += i32::from(*byte) * weight;
            }
        }
        for (byte, sum) in line.iter_mut().zip(&sums) {
            *byte = to_byte(*sum);
        }
        for ((left, weights), pixel) in columns.iter().zip(out_row.chunks_exact_mut(3)) {
            let mut sum = [HALF; 3];
            for (near, weight) in line[left * 3..].chunks_exact(3).zip(weights) {
                for (sum, byte) in sum.iter_mut().zip(near) {
                    *sum += i32::from(*byte) * weight;
                }
            }
            pixel.copy_from_slice(&sum.map(to_byte));
        }
    }
    out
}

/// For each of `to` pixels: the first of the `from` pixels it is made of, and their weights,
/// which add up to exactly 1.
fn triangle_weights(from: u32, to: u32) -> Vec<(usize, Vec<i32>)> {
    let ratio = f64::from(from) / f64::from(to);
    let reach = ratio.max(1.0);
    (0..to)
        .map(|i| {
            let center = (f64::from(i) + 0.5) * ratio;
            let first = (center - reach).floor().max(0.0) as u32;
            let end = ((center + reach).ceil() as u32).min(from);
            let shares: Vec<f64> = (first..end)
                .map(|x| (1.0 - ((f64::from(x) + 0.5 - center) / reach).abs()).max(0.0))
                .collect();
            let total: f64 = shares.iter().sum();
            let one = f64::from(1 << WEIGHT_BITS);
            let mut weights: Vec<i32> = shares
                .iter()
                .map(|share| (share / total * one).round() as i32)
                .collect();
            let middle = weights.len() / 2;
            weights[middle] += (1 << WEIGHT_BITS) - weights.iter().sum::<i32>();
            (first as usize, weights)
        })
        .collect()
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

    #[test]
    fn shrinking_matches_the_image_crate() {
        let img = RgbImage::from_fn(640, 361, |x, y| {
            Rgb([
                (x * 7 % 256) as u8,
                (y * 11 % 256) as u8,
                ((x ^ y) % 256) as u8,
            ])
        });
        for (width, height) in [(600, 338), (333, 188), (1, 1), (639, 1)] {
            let ours = shrink(&img, width, height);
            let theirs =
                image::imageops::resize(&img, width, height, image::imageops::FilterType::Triangle);
            let worst = ours
                .iter()
                .zip(theirs.iter())
                .map(|(a, b)| a.abs_diff(*b))
                .max();
            assert!(worst <= Some(2), "{width}x{height}: {worst:?}");
        }
    }

    #[test]
    fn transparent_parts_become_white() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(300, 100, image::Rgba([0, 0, 0, 0]))
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        for max_width in [200, 1000] {
            let done = process_image(&png, max_width, 95).unwrap();
            let out = image::load_from_memory(&done.jpeg_bytes).unwrap().to_rgb8();
            assert!(out.iter().all(|byte| *byte > 250), "{max_width}");
        }
    }

    /// A JPEG, left half red and right half blue, with this EXIF orientation.
    fn photo_with_orientation(width: u32, height: u32, orientation: u8) -> Vec<u8> {
        let img = RgbImage::from_fn(width, height, |x, _| {
            if x < width / 2 {
                Rgb([250, 0, 0])
            } else {
                Rgb([0, 0, 250])
            }
        });
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode_image(&img)
            .unwrap();
        let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0".to_vec();
        exif.extend([orientation, 0, 0, 0, 0, 0, 0]);
        let mut tagged = vec![0xFF, 0xD8, 0xFF, 0xE1];
        tagged.extend((exif.len() as u16 + 2).to_be_bytes());
        tagged.extend(exif);
        tagged.extend(&jpeg[2..]);
        tagged
    }

    #[test]
    fn phone_photos_come_out_upright() {
        // Large enough for both shrinking steps, small enough for none, and in between.
        for (max_width, expected) in [(100, (100, 200)), (2000, (400, 800)), (300, (300, 600))] {
            let raw = photo_with_orientation(800, 400, 6);
            let done = process_image(&raw, max_width, 95).unwrap();
            assert_eq!((done.width, done.height), expected, "max {max_width}");
            // Turned clockwise: what was left is now on top.
            let out = image::load_from_memory(&done.jpeg_bytes).unwrap().to_rgb8();
            let top = out.get_pixel(done.width / 2, done.height / 8);
            let bottom = out.get_pixel(done.width / 2, done.height * 7 / 8);
            assert!(top[0] > 200 && top[2] < 60, "{top:?}");
            assert!(bottom[2] > 200 && bottom[0] < 60, "{bottom:?}");
        }
        let plain = process_image(&photo_with_orientation(800, 400, 1), 100, 95).unwrap();
        assert_eq!((plain.width, plain.height), (100, 50));
    }

    #[test]
    fn enormous_images_are_refused_before_decoding() {
        // Only the header: 20000×20000 RGB, 1.2 GB when decoded.
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend(20000u32.to_be_bytes());
        png.extend(20000u32.to_be_bytes());
        png.extend([8, 2, 0, 0, 0]);
        let crc = crc32(&png[12..]);
        png.extend(crc.to_be_bytes());
        png.extend(b"\0\0\0\0IDAT\x35\xaf\x06\x1e");
        let error = process_image(&png, 1280, 80).unwrap_err().to_string();
        assert!(error.contains("20000×20000"), "{error}");
    }

    fn crc32(bytes: &[u8]) -> u32 {
        !bytes.iter().fold(!0u32, |crc, byte| {
            (0..8).fold(crc ^ u32::from(*byte), |c, _| {
                if c & 1 == 1 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                }
            })
        })
    }
}
