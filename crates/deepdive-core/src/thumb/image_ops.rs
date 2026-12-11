//! Decoding, orientation, scaling and JPEG encoding of thumbnails.

use std::io::Cursor;

use anyhow::{Context, Result};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, ExtendedColorType, ImageReader, Limits, RgbaImage};

use super::{THUMB_JPEG_QUALITY, THUMB_MAX_EDGE};
use crate::model::{Thumb, ThumbSource};

const MAX_DIMENSION: u32 = 20_000;
const MAX_ALLOC: u64 = 512 * 1024 * 1024;

fn reader(bytes: &[u8]) -> Result<ImageReader<Cursor<&[u8]>>> {
    ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .context("cannot detect image format")
}

/// Pixel size from the image header, without decoding.
pub fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    reader(bytes).ok()?.into_dimensions().ok()
}

/// Decodes `bytes` with limits against decompression bombs.
fn decode_limited(bytes: &[u8]) -> Result<DynamicImage> {
    let mut r = reader(bytes)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_ALLOC);
    r.limits(limits);
    r.decode().context("cannot decode image")
}

/// Decodes `bytes` (same limits as `render`), scales down to `max_edge` (never up) and applies the EXIF
/// `orientation`.
pub fn decode_rgba(bytes: &[u8], orientation: Option<u8>, max_edge: u32) -> Result<RgbaImage> {
    let mut img = decode_limited(bytes)?;
    if img.width().max(img.height()) > max_edge {
        img = img.resize(max_edge, max_edge, FilterType::Triangle);
    }
    if let Some(o) = orientation.and_then(Orientation::from_exif) {
        img.apply_orientation(o);
    }
    Ok(img.into_rgba8())
}

/// Decodes `bytes` (limits against decompression bombs), applies the EXIF `orientation`, scales down to
/// `THUMB_MAX_EDGE` (never up) and encodes a JPEG.
pub fn render(bytes: &[u8], orientation: Option<u8>, source: ThumbSource) -> Result<Thumb> {
    let mut img = decode_limited(bytes)?;
    if img.width().max(img.height()) > THUMB_MAX_EDGE {
        img = img.resize(THUMB_MAX_EDGE, THUMB_MAX_EDGE, FilterType::Triangle);
    }
    if let Some(o) = orientation.and_then(Orientation::from_exif) {
        img.apply_orientation(o);
    }
    let rgb = img.to_rgb8();
    let (width, height) = rgb.dimensions();
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, THUMB_JPEG_QUALITY)
        .encode(rgb.as_raw(), width, height, ExtendedColorType::Rgb8)
        .context("cannot encode thumbnail")?;
    Ok(Thumb {
        jpeg,
        width,
        height,
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_testkit::{jpeg_image, png_image};

    fn size_of(t: &Thumb) -> (u32, u32) {
        let img = image::load_from_memory(&t.jpeg).expect("thumbnail is a decodable JPEG");
        assert_eq!((img.width(), img.height()), (t.width, t.height));
        (t.width, t.height)
    }

    #[test]
    fn render_limits_long_edge_to_320() {
        let t = render(&jpeg_image(2000, 1000), None, ThumbSource::Embedded).unwrap();
        assert_eq!(size_of(&t), (320, 160));
        assert_eq!(t.source, ThumbSource::Embedded);
    }

    #[test]
    fn render_never_upscales() {
        let t = render(&png_image(100, 50), None, ThumbSource::Decoded).unwrap();
        assert_eq!(size_of(&t), (100, 50));
    }

    #[test]
    fn render_applies_orientation() {
        let t = render(&jpeg_image(400, 200), Some(6), ThumbSource::Embedded).unwrap();
        assert_eq!(size_of(&t), (160, 320));
        // an unknown orientation value is ignored
        let t = render(&jpeg_image(400, 200), Some(99), ThumbSource::Embedded).unwrap();
        assert_eq!(size_of(&t), (320, 160));
    }

    #[test]
    fn render_rejects_decompression_bomb() {
        let mut png = png_image(8, 8);
        // IHDR width/height live at bytes 16..24 (the CRC is not checked before the limits)
        png[16..20].copy_from_slice(&30_000u32.to_be_bytes());
        png[20..24].copy_from_slice(&30_000u32.to_be_bytes());
        assert!(render(&png, None, ThumbSource::Decoded).is_err());
    }

    #[test]
    fn decode_rgba_scales_down_never_up_and_orients() {
        let i = decode_rgba(&jpeg_image(400, 200), None, 100).unwrap();
        assert_eq!(i.dimensions(), (100, 50));
        let i = decode_rgba(&png_image(40, 20), None, 100).unwrap();
        assert_eq!(i.dimensions(), (40, 20));
        let i = decode_rgba(&jpeg_image(400, 200), Some(6), 100).unwrap();
        assert_eq!(i.dimensions(), (50, 100));
    }

    #[test]
    fn render_rejects_garbage() {
        assert!(render(b"not an image at all", None, ThumbSource::Decoded).is_err());
        let j = jpeg_image(64, 64);
        assert!(render(&j[..j.len() / 2], None, ThumbSource::Decoded).is_err());
    }
}
