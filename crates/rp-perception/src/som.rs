//! Set-of-Mark: numbered boxes drawn on a screenshot over the elements the agent can act on.
//!
//! Mark `12` is element `ref_12`, so the model can go from what it sees to a reference
//! without guessing coordinates. A text legend (`[12] button "Mua ngay"`) comes with the image.

use image::{Rgb, RgbImage};

use crate::raw::Rect;
use crate::refs::RefRegistry;
use crate::serialize::element_line;
use crate::tree::PageTree;
use crate::vision::{ImageError, ImageScale, decode, encode, fit};

/// The most marks drawn on one screenshot.
pub const MAX_MARKS: usize = 200;

/// One box to draw.
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    /// The number of the element's reference (`ref_12` → 12).
    pub label: u32,
    /// Bounds in CSS pixels of the viewport.
    pub rect: Rect,
}

/// Colors with enough contrast for white digits.
const PALETTE: [[u8; 3]; 8] = [
    [220, 20, 60],
    [0, 110, 200],
    [0, 140, 70],
    [200, 90, 0],
    [130, 40, 170],
    [0, 128, 128],
    [150, 20, 20],
    [40, 40, 150],
];

/// 3x5 digits, one row per byte, high bit on the left.
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

/// Size of one font pixel, in image pixels.
const DOT: u32 = 2;
const GLYPH_W: u32 = 3 * DOT;
const GLYPH_H: u32 = 5 * DOT;
const PAD: u32 = 2;

/// The marks for the interactive elements in the viewport, with their legend lines.
/// References are assigned in `refs` as `read_page` would.
pub fn marks_for(tree: &PageTree, refs: &mut RefRegistry) -> (Vec<Mark>, Vec<String>) {
    let mut marks = Vec::new();
    let mut legend = Vec::new();
    for e in &tree.elements {
        if marks.len() >= MAX_MARKS {
            break;
        }
        let (Some(id), Some(rect)) = (e.backend_node_id, e.rect) else {
            continue;
        };
        if !(e.interactive && e.rendered && e.in_viewport) || rect.is_empty() {
            continue;
        }
        let line = element_line(e, refs);
        let Some(label) = refs
            .ref_for(id)
            .strip_prefix("ref_")
            .and_then(|n| n.parse().ok())
        else {
            continue;
        };
        legend.push(format!("[{label}] {line}"));
        marks.push(Mark { label, rect });
    }
    (marks, legend)
}

fn fill(img: &mut RgbImage, x0: i64, y0: i64, w: i64, h: i64, color: Rgb<u8>) {
    let (iw, ih) = (i64::from(img.width()), i64::from(img.height()));
    let (xa, xb) = (x0.clamp(0, iw), (x0 + w).clamp(0, iw));
    let (ya, yb) = (y0.clamp(0, ih), (y0 + h).clamp(0, ih));
    for y in ya..yb {
        for x in xa..xb {
            img.put_pixel(x as u32, y as u32, color);
        }
    }
}

fn outline(img: &mut RgbImage, x: i64, y: i64, w: i64, h: i64, color: Rgb<u8>) {
    let t = 2;
    fill(img, x, y, w, t, color);
    fill(img, x, y + h - t, w, t, color);
    fill(img, x, y, t, h, color);
    fill(img, x + w - t, y, t, h, color);
}

fn label(img: &mut RgbImage, x: i64, y: i64, n: u32, color: Rgb<u8>) {
    let text = n.to_string();
    let w = i64::from(text.len() as u32 * (GLYPH_W + DOT) - DOT + 2 * PAD);
    let h = i64::from(GLYPH_H + 2 * PAD);
    // Above the box when there is room, else inside its top-left corner.
    let ty = if y - h >= 0 { y - h } else { y };
    let tx = x.min(i64::from(img.width()) - w).max(0);
    fill(img, tx, ty, w, h, color);
    let white = Rgb([255, 255, 255]);
    for (i, ch) in text.bytes().enumerate() {
        let glyph = DIGITS[usize::from(ch - b'0')];
        let gx = tx + i64::from(PAD) + i64::from(i as u32 * (GLYPH_W + DOT));
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..3 {
                if bits & (0b100 >> col) != 0 {
                    fill(
                        img,
                        gx + i64::from(col * DOT),
                        ty + i64::from(PAD) + i64::from(row as u32 * DOT),
                        i64::from(DOT),
                        i64::from(DOT),
                        white,
                    );
                }
            }
        }
    }
}

/// Draws the marks on an image whose pixels relate to CSS pixels by `scale`.
pub fn draw(img: &mut RgbImage, marks: &[Mark], scale: ImageScale) {
    for m in marks {
        let color = Rgb(PALETTE[m.label as usize % PALETTE.len()]);
        let (x0, y0) = scale.to_image(m.rect.x, m.rect.y);
        let (x1, y1) = scale.to_image(m.rect.x + m.rect.width, m.rect.y + m.rect.height);
        let (x, y) = (x0.round() as i64, y0.round() as i64);
        let (w, h) = ((x1 - x0).round() as i64, (y1 - y0).round() as i64);
        outline(img, x, y, w.max(4), h.max(4), color);
        label(img, x, y, m.label, color);
    }
}

/// Draws the marks on a JPEG screenshot and encodes it again.
pub fn draw_on_jpeg(
    jpeg: &[u8],
    marks: &[Mark],
    scale: ImageScale,
    quality: u8,
) -> Result<Vec<u8>, ImageError> {
    let mut img = decode(jpeg)?;
    draw(&mut img, marks, scale);
    encode(&img, quality)
}

/// Outlines one element (an action waiting for approval) in red on a JPEG screenshot whose
/// pixels are CSS pixels of the viewport.
pub fn highlight_on_jpeg(jpeg: &[u8], rect: Rect, quality: u8) -> Result<Vec<u8>, ImageError> {
    let mut img = decode(jpeg)?;
    let color = Rgb([230, 0, 40]);
    let (x, y) = (rect.x.round() as i64, rect.y.round() as i64);
    let (w, h) = (rect.width.round() as i64, rect.height.round() as i64);
    for grow in 0..3 {
        outline(
            &mut img,
            x - 2 - grow,
            y - 2 - grow,
            (w + 4 + 2 * grow).max(6),
            (h + 4 + 2 * grow).max(6),
            color,
        );
    }
    encode(&img, quality)
}

/// A screenshot ready for the model.
#[derive(Debug, Clone)]
pub struct Screenshot {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Image pixels per CSS pixel.
    pub scale: ImageScale,
}

/// Prepares a viewport screenshot of `css` size: shrinks it to the image limits when needed
/// and draws the marks. An image that needs neither is returned as it is.
pub fn render_screenshot(
    jpeg: &[u8],
    css: (u32, u32),
    marks: &[Mark],
    quality: u8,
) -> Result<Screenshot, ImageError> {
    let target = fit(css.0, css.1);
    if marks.is_empty() && target == css {
        return Ok(Screenshot {
            jpeg: jpeg.to_vec(),
            width: css.0,
            height: css.1,
            scale: ImageScale::IDENTITY,
        });
    }
    let mut img = decode(jpeg)?;
    // The device pixel ratio may differ from 1: fit the image that was actually captured.
    let fitted = fit(img.width(), img.height());
    if fitted != img.dimensions() {
        img = image::imageops::resize(
            &img,
            fitted.0,
            fitted.1,
            image::imageops::FilterType::Triangle,
        );
    }
    let scale = ImageScale::between(css, img.dimensions());
    draw(&mut img, marks, scale);
    Ok(Screenshot {
        jpeg: encode(&img, quality)?,
        width: img.width(),
        height: img.height(),
        scale,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The image as text: `#` for mark pixels, `.` for the white background.
    fn ascii(img: &RgbImage) -> String {
        (0..img.height())
            .map(|y| {
                (0..img.width())
                    .map(|x| match img.get_pixel(x, y).0 {
                        [255, 255, 255] => '.',
                        _ => '#',
                    })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_mark_is_a_box_with_its_number_above() {
        let mut img = RgbImage::from_pixel(30, 34, Rgb([255, 255, 255]));
        let mark = Mark {
            label: 7,
            rect: Rect {
                x: 4.0,
                y: 16.0,
                width: 20.0,
                height: 12.0,
            },
        };
        draw(&mut img, &[mark], ImageScale::IDENTITY);
        let expected = "\
..............................
..............................
....##########................
....##########................
....##......##................
....##......##................
....######..##................
....######..##................
....####..####................
....####..####................
....####..####................
....####..####................
....####..####................
....####..####................
....##########................
....##########................
....####################......
....####################......
....##................##......
....##................##......
....##................##......
....##................##......
....##................##......
....##................##......
....##................##......
....##................##......
....####################......
....####################......
..............................
..............................
..............................
..............................
..............................
..............................";
        assert_eq!(ascii(&img), expected);
    }

    #[test]
    fn marks_follow_the_image_scale_and_stay_inside() {
        let mut img = RgbImage::from_pixel(20, 20, Rgb([255, 255, 255]));
        let mark = Mark {
            label: 123,
            rect: Rect {
                x: 30.0,
                y: 0.0,
                width: 20.0,
                height: 20.0,
            },
        };
        // Half-size image: the box at x=30 css lands at x=15.
        draw(
            &mut img,
            &[mark],
            ImageScale {
                factor_x: 0.5,
                factor_y: 0.5,
            },
        );
        assert_ne!(img.get_pixel(15, 9).0, [255, 255, 255]);
        assert_eq!(img.get_pixel(0, 19).0, [255, 255, 255]);
    }

    #[test]
    fn screenshots_are_left_alone_unless_needed() {
        let img = RgbImage::from_pixel(1280, 800, Rgb([255, 255, 255]));
        let jpeg = encode(&img, 70).unwrap();
        let same = render_screenshot(&jpeg, (1280, 800), &[], 70).unwrap();
        assert_eq!(same.jpeg, jpeg);
        assert!(same.scale.is_identity());

        let big = encode(&RgbImage::from_pixel(1920, 1080, Rgb([255, 255, 255])), 70).unwrap();
        let shot = render_screenshot(&big, (1920, 1080), &[], 70).unwrap();
        assert_eq!((shot.width, shot.height), fit(1920, 1080));
        assert!(!shot.scale.is_identity());
        assert_eq!(
            decode(&shot.jpeg).unwrap().dimensions(),
            (shot.width, shot.height)
        );

        let mark = Mark {
            label: 8,
            rect: Rect {
                x: 100.0,
                y: 100.0,
                width: 50.0,
                height: 20.0,
            },
        };
        let marked = render_screenshot(&jpeg, (1280, 800), &[mark], 90).unwrap();
        let px = decode(&marked.jpeg).unwrap();
        let p = px.get_pixel(100, 110).0;
        assert!(p[0] > 150 && p[1] < 100, "the box is drawn in red: {p:?}");
    }
}
