//! Screenshot sizes: keeping images inside the model's limits and mapping coordinates back.
//!
//! The model answers in the coordinates of the image it saw. When a viewport is larger than
//! the image limits, RustPilot shrinks the screenshot itself (instead of letting the API do it
//! silently) and scales the coordinates of the next actions back to CSS pixels.

use image::imageops::FilterType;
use image::{ImageFormat, RgbImage};

/// Longest image edge sent to the model.
pub const MAX_LONG_EDGE: u32 = 1568;
/// Most pixels in one image sent to the model.
pub const MAX_PIXELS: u64 = 1_150_000;

#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    #[error("the screenshot could not be decoded: {0}")]
    Decode(String),
    #[error("the screenshot could not be encoded: {0}")]
    Encode(String),
}

/// The size an image of `width` x `height` is shrunk to so that it fits the limits.
/// Images that already fit keep their size.
#[must_use]
pub fn fit(width: u32, height: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (width, height);
    }
    let long = f64::from(width.max(height));
    let pixels = f64::from(width) * f64::from(height);
    let by_edge = f64::from(MAX_LONG_EDGE) / long;
    let by_area = (MAX_PIXELS as f64 / pixels).sqrt();
    let s = by_edge.min(by_area);
    if s >= 1.0 {
        return (width, height);
    }
    let w = ((f64::from(width) * s).floor() as u32).max(1);
    let h = ((f64::from(height) * s).floor() as u32).max(1);
    (w, h)
}

/// How screenshot pixels relate to CSS pixels: image = css x factor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageScale {
    pub factor_x: f64,
    pub factor_y: f64,
}

impl Default for ImageScale {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl ImageScale {
    pub const IDENTITY: Self = Self {
        factor_x: 1.0,
        factor_y: 1.0,
    };

    /// The scale of an image of `image` size showing a viewport of `css` size.
    #[must_use]
    pub fn between(css: (u32, u32), image: (u32, u32)) -> Self {
        let f = |i: u32, c: u32| {
            if c == 0 {
                1.0
            } else {
                f64::from(i) / f64::from(c)
            }
        };
        Self {
            factor_x: f(image.0, css.0),
            factor_y: f(image.1, css.1),
        }
    }

    #[must_use]
    pub fn is_identity(&self) -> bool {
        (self.factor_x - 1.0).abs() < 1e-9 && (self.factor_y - 1.0).abs() < 1e-9
    }

    /// A point the model gave in image coordinates, in CSS pixels.
    #[must_use]
    pub fn to_css(&self, x: f64, y: f64) -> (f64, f64) {
        (x / self.factor_x, y / self.factor_y)
    }

    /// A CSS point in image coordinates.
    #[must_use]
    pub fn to_image(&self, x: f64, y: f64) -> (f64, f64) {
        (x * self.factor_x, y * self.factor_y)
    }
}

pub(crate) fn decode(jpeg: &[u8]) -> Result<RgbImage, ImageError> {
    image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg)
        .map(|i| i.to_rgb8())
        .map_err(|e| ImageError::Decode(e.to_string()))
}

pub(crate) fn encode(img: &RgbImage, quality: u8) -> Result<Vec<u8>, ImageError> {
    // jpeg-encoder is several times faster than image's own encoder on screenshots.
    let (Ok(w), Ok(h)) = (u16::try_from(img.width()), u16::try_from(img.height())) else {
        return Err(ImageError::Encode(format!(
            "{}x{} is too large for JPEG",
            img.width(),
            img.height()
        )));
    };
    let mut out = Vec::with_capacity(img.as_raw().len() / 8);
    jpeg_encoder::Encoder::new(&mut out, quality)
        .encode(img.as_raw(), w, h, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| ImageError::Encode(e.to_string()))?;
    Ok(out)
}

/// Shrinks a JPEG to fit the limits. Returns the new bytes and size, or `None` when it fits.
pub fn fit_jpeg(jpeg: &[u8], quality: u8) -> Result<Option<(Vec<u8>, u32, u32)>, ImageError> {
    let img = decode(jpeg)?;
    let (w, h) = fit(img.width(), img.height());
    if (w, h) == (img.width(), img.height()) {
        return Ok(None);
    }
    let small = image::imageops::resize(&img, w, h, FilterType::Triangle);
    Ok(Some((encode(&small, quality)?, w, h)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_images_keep_their_size() {
        assert_eq!(fit(1280, 800), (1280, 800));
        assert_eq!(fit(1568, 700), (1568, 700));
        assert_eq!(fit(0, 10), (0, 10));
    }

    #[test]
    fn large_images_fit_both_limits_and_keep_their_shape() {
        for (w, h) in [(1920, 1080), (2560, 1600), (3840, 2160), (800, 4000)] {
            let (fw, fh) = fit(w, h);
            assert!(fw.max(fh) <= MAX_LONG_EDGE, "{w}x{h} -> {fw}x{fh}");
            assert!(u64::from(fw) * u64::from(fh) <= MAX_PIXELS, "{w}x{h}");
            let before = f64::from(w) / f64::from(h);
            let after = f64::from(fw) / f64::from(fh);
            assert!((before - after).abs() / before < 0.01, "{w}x{h}");
        }
    }

    #[test]
    fn coordinates_scale_back_to_css_pixels() {
        let css = (1920, 1080);
        let s = ImageScale::between(css, fit(css.0, css.1));
        assert!(!s.is_identity());
        let (x, y) = s.to_image(960.0, 540.0);
        let (bx, by) = s.to_css(x, y);
        assert!((bx - 960.0).abs() < 1e-6 && (by - 540.0).abs() < 1e-6);
        // The image's bottom-right corner is the viewport's.
        let (img_w, img_h) = fit(css.0, css.1);
        let (cx, cy) = s.to_css(f64::from(img_w), f64::from(img_h));
        assert!((cx - 1920.0).abs() < 1e-6 && (cy - 1080.0).abs() < 1e-6);
        assert!(ImageScale::between((1280, 800), (1280, 800)).is_identity());
    }

    #[test]
    fn jpegs_are_shrunk_only_when_needed() {
        let img = RgbImage::from_pixel(1920, 1080, image::Rgb([200, 30, 30]));
        let big = encode(&img, 70).unwrap();
        let (small, w, h) = fit_jpeg(&big, 70).unwrap().unwrap();
        assert_eq!((w, h), fit(1920, 1080));
        assert_eq!(decode(&small).unwrap().dimensions(), (w, h));

        let ok = encode(&RgbImage::new(640, 400), 70).unwrap();
        assert!(fit_jpeg(&ok, 70).unwrap().is_none());
        assert!(matches!(fit_jpeg(b"nope", 70), Err(ImageError::Decode(_))));
    }
}
