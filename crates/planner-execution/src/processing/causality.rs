//! Nine-Colored Deer workshop causality numerator reader.
//!
//! Algorithm and 0-9 binary digit bitmaps adapted from `ArkMowers/arknights-mower`
//! (MIT License, PR #1134 `DigitReader.get_deer_causality` + `riic_base_digits`).
use crate::{Result, invalid};
use image::{DynamicImage, GrayImage};

const COUNTER_X0: f64 = 95.0 / 1920.0;
const COUNTER_X1: f64 = 140.0 / 1920.0; // Exclude the fixed "/40" denominator.
const COUNTER_Y0: f64 = 290.0 / 1080.0;
const COUNTER_Y1: f64 = 335.0 / 1080.0;
const SCALED_SIZE: usize = 60; // 45 * (4 / 3)
const BINARY_THRESHOLD: u8 = 170;
const MIN_DIGIT_HEIGHT: usize = 24;
const BORDER_PAD: usize = 10;
const MAX_SQDIFF_NORMED: f64 = 0.5;
const TEMPLATE_HEIGHT: usize = 28;

/// 0..=9 binary templates (`width`, 28 rows where bit `c` is column `c`).
const DIGIT_TEMPLATES: [(usize, [u32; TEMPLATE_HEIGHT]); 10] = [
    // digit 0 (20x28)
    (
        20,
        [
            0x07fe0, 0x1fff8, 0x3fffc, 0x7c03e, 0xfc01e, 0xfc00f, 0xfe007, 0xef007, 0xe7007,
            0xe7807, 0xe3807, 0xe1c07, 0xe1e07, 0xe0e07, 0xe0f07, 0xe0787, 0xe0387, 0xe03c7,
            0xe01c7, 0xe01e7, 0xe00ff, 0xe007f, 0xe007f, 0xf003e, 0x7803e, 0x3fffc, 0x1fff8,
            0x0fff0,
        ],
    ),
    // digit 1 (12x28)
    (
        12,
        [
            0x00060, 0x000f0, 0x000f8, 0x000fc, 0x000fe, 0x000ef, 0x000e7, 0x000e0, 0x000e0,
            0x000e0, 0x000e0, 0x000e0, 0x000e0, 0x000e0, 0x000e0, 0x000e0, 0x000e0, 0x000e0,
            0x000e0, 0x000e0, 0x000e0, 0x000e0, 0x000e0, 0x000e0, 0x000e0, 0x00ffe, 0x00fff,
            0x00ffe,
        ],
    ),
    // digit 2 (19x28)
    (
        19,
        [
            0x07ff8, 0x0ffff, 0x1ffff, 0x3c007, 0x78000, 0x70000, 0x70000, 0x70000, 0x70000,
            0x70000, 0x70000, 0x78000, 0x3c000, 0x1e000, 0x0f800, 0x07c00, 0x01f00, 0x00f80,
            0x003e0, 0x001f0, 0x0007c, 0x0003e, 0x0000f, 0x00007, 0x00007, 0x7ffff, 0x7ffff,
            0x7ffff,
        ],
    ),
    // digit 3 (19x28)
    (
        19,
        [
            0x7fffe, 0x7ffff, 0x7fffe, 0x7c000, 0x3c000, 0x1f000, 0x0f800, 0x03c00, 0x01e00,
            0x00f00, 0x00780, 0x007c0, 0x0ffc0, 0x1ffc0, 0x3ff80, 0x78000, 0x70000, 0x70000,
            0x70000, 0x70000, 0x70000, 0x70000, 0x70000, 0x70000, 0x78006, 0x3ffff, 0x1fffe,
            0x0fff8,
        ],
    ),
    // digit 4 (19x28)
    (
        19,
        [
            0x0c000, 0x1e000, 0x1f000, 0x1f800, 0x1fc00, 0x1de00, 0x1cf00, 0x1c780, 0x1c3c0,
            0x1c1c0, 0x1c1e0, 0x1c0f0, 0x1c078, 0x1c03c, 0x1c01e, 0x1c00f, 0x1c007, 0x1c003,
            0x7ffff, 0x7ffff, 0x7ffff, 0x1c000, 0x1c000, 0x1c000, 0x1c000, 0x1c000, 0x1c000,
            0x0c000,
        ],
    ),
    // digit 5 (18x28)
    (
        18,
        [
            0x3fffe, 0x3ffff, 0x3ffff, 0x00007, 0x00007, 0x00007, 0x00007, 0x00007, 0x00007,
            0x00007, 0x00007, 0x03fff, 0x07fff, 0x0ffff, 0x1e000, 0x3c000, 0x38000, 0x30000,
            0x30000, 0x30000, 0x30000, 0x30000, 0x38000, 0x38000, 0x3c002, 0x1ffff, 0x0ffff,
            0x07ffc,
        ],
    ),
    // digit 6 (20x28)
    (
        20,
        [
            0x0ffe0, 0x7fff8, 0x7fffc, 0x7003e, 0x0000e, 0x0000f, 0x00007, 0x00007, 0x00007,
            0x00007, 0x00007, 0x0ffff, 0x1ffff, 0x3ffff, 0x7800f, 0xf0007, 0xe0007, 0xe0007,
            0xe0007, 0xe0007, 0xe0007, 0xe0007, 0xe0007, 0xf000f, 0x7801e, 0x3fffc, 0x1fff8,
            0x0fff0,
        ],
    ),
    // digit 7 (19x28)
    (
        19,
        [
            0x7fffe, 0x7ffff, 0x7fffe, 0x70000, 0x70000, 0x70000, 0x78000, 0x38000, 0x3c000,
            0x1c000, 0x0e000, 0x0f000, 0x07000, 0x07800, 0x03800, 0x01c00, 0x01e00, 0x00e00,
            0x00f00, 0x00700, 0x00780, 0x00380, 0x00380, 0x00380, 0x00380, 0x00380, 0x00380,
            0x00300,
        ],
    ),
    // digit 8 (19x28)
    (
        19,
        [
            0x03ff0, 0x0fff8, 0x1fffc, 0x3c01e, 0x7800f, 0x78007, 0x70007, 0x70007, 0x70007,
            0x70007, 0x78007, 0x3c00f, 0x1fffe, 0x1fffc, 0x1fffe, 0x3c01f, 0x78007, 0x70007,
            0x70007, 0x70007, 0x70007, 0x70007, 0x70007, 0x78007, 0x3c00f, 0x1fffe, 0x0fffc,
            0x07ff8,
        ],
    ),
    // digit 9 (20x28)
    (
        20,
        [
            0x07fe0, 0x1fff8, 0x3fffc, 0x7c03e, 0x7000f, 0xf000f, 0xe0007, 0xe0007, 0xe0007,
            0xe0007, 0xe0007, 0xe0007, 0xe000f, 0xf001e, 0xffffc, 0xffff8, 0xffff0, 0xe0000,
            0xe0000, 0xe0000, 0xe0000, 0xe0000, 0xe0000, 0xf0000, 0x78006, 0x3fffe, 0x1fffe,
            0x0fff8,
        ],
    ),
];

fn sample_bilinear(gray: &GrayImage, x: f64, y: f64) -> u8 {
    let max_x = gray.width().saturating_sub(1) as f64;
    let max_y = gray.height().saturating_sub(1) as f64;
    let cx = x.clamp(0.0, max_x);
    let cy = y.clamp(0.0, max_y);
    let x0 = cx.floor() as u32;
    let y0 = cy.floor() as u32;
    let x1 = (x0 + 1).min(gray.width() - 1);
    let y1 = (y0 + 1).min(gray.height() - 1);
    let fx = cx - f64::from(x0);
    let fy = cy - f64::from(y0);
    let p00 = f64::from(gray.get_pixel(x0, y0).0[0]);
    let p10 = f64::from(gray.get_pixel(x1, y0).0[0]);
    let p01 = f64::from(gray.get_pixel(x0, y1).0[0]);
    let p11 = f64::from(gray.get_pixel(x1, y1).0[0]);
    let top = p00 * (1.0 - fx) + p10 * fx;
    let bottom = p01 * (1.0 - fx) + p11 * fx;
    (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8
}

fn binarize_numerator(gray: &GrayImage) -> [[bool; SCALED_SIZE]; SCALED_SIZE] {
    let w = f64::from(gray.width());
    let h = f64::from(gray.height());
    let x0 = COUNTER_X0 * w;
    let x1 = COUNTER_X1 * w;
    let y0 = COUNTER_Y0 * h;
    let y1 = COUNTER_Y1 * h;
    let span_x = x1 - x0;
    let span_y = y1 - y0;
    let mut binary = [[false; SCALED_SIZE]; SCALED_SIZE];
    for (row, out_row) in binary.iter_mut().enumerate() {
        let sy = y0 + (row as f64 + 0.5) * span_y / (SCALED_SIZE as f64) - 0.5;
        for (col, cell) in out_row.iter_mut().enumerate() {
            let sx = x0 + (col as f64 + 0.5) * span_x / (SCALED_SIZE as f64) - 0.5;
            *cell = sample_bilinear(gray, sx, sy) > BINARY_THRESHOLD;
        }
    }
    binary
}

fn component_boxes(
    binary: &[[bool; SCALED_SIZE]; SCALED_SIZE],
) -> Vec<(usize, usize, usize, usize)> {
    let mut visited = [[false; SCALED_SIZE]; SCALED_SIZE];
    let mut boxes = Vec::new();
    let mut stack = Vec::new();
    for y in 0..SCALED_SIZE {
        for x in 0..SCALED_SIZE {
            if !binary[y][x] || visited[y][x] {
                continue;
            }
            visited[y][x] = true;
            stack.push((x, y));
            let (mut min_x, mut max_x) = (x, x);
            let (mut min_y, mut max_y) = (y, y);
            while let Some((cx, cy)) = stack.pop() {
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);
                for dy in -1isize..=1 {
                    for dx in -1isize..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = cx as isize + dx;
                        let ny = cy as isize + dy;
                        if (0..SCALED_SIZE as isize).contains(&nx)
                            && (0..SCALED_SIZE as isize).contains(&ny)
                        {
                            let (nx, ny) = (nx as usize, ny as usize);
                            if binary[ny][nx] && !visited[ny][nx] {
                                visited[ny][nx] = true;
                                stack.push((nx, ny));
                            }
                        }
                    }
                }
            }
            boxes.push((min_x, min_y, max_x - min_x + 1, max_y - min_y + 1));
        }
    }
    boxes.sort_by_key(|b| b.0);
    boxes
}

fn match_sqdiff_normed(
    candidate: &[u64],
    cand_w: usize,
    tmpl_w: usize,
    tmpl: &[u32; TEMPLATE_HEIGHT],
) -> f64 {
    if candidate.len() < TEMPLATE_HEIGHT || cand_w < tmpl_w {
        return 1.0;
    }
    let tmpl_ones: u32 = tmpl.iter().map(|row| row.count_ones()).sum();
    if tmpl_ones == 0 {
        return 1.0;
    }
    let width_mask: u32 = (1u32 << tmpl_w) - 1;
    let mut best = 1.0f64;
    for oy in 0..=candidate.len() - TEMPLATE_HEIGHT {
        for ox in 0..=cand_w - tmpl_w {
            let mut xor_ones = 0u32;
            let mut cand_ones = 0u32;
            for r in 0..TEMPLATE_HEIGHT {
                let slice = ((candidate[oy + r] >> ox) as u32) & width_mask;
                xor_ones += (slice ^ tmpl[r]).count_ones();
                cand_ones += slice.count_ones();
            }
            let score = if cand_ones == 0 {
                1.0
            } else {
                f64::from(xor_ones) / (f64::from(cand_ones) * f64::from(tmpl_ones)).sqrt()
            };
            if score < best {
                best = score;
            }
        }
    }
    best
}

/// Read the numerator of Nine-Colored Deer's causality counter (`0..=39`) from a
/// 16:9 workshop dashboard screenshot. Returns `Ok(None)` when the counter cannot
/// be recognized reliably.
pub fn read_causality(image: &DynamicImage) -> Result<Option<u8>> {
    if u64::from(image.width()) * 9 != u64::from(image.height()) * 16 {
        return Err(invalid("九色鹿因果识别需要 16:9 游戏画面"));
    }
    let gray = image.to_luma8();
    let binary = binarize_numerator(&gray);
    let mut digits = Vec::new();
    for (x, y, width, height) in component_boxes(&binary) {
        if height < MIN_DIGIT_HEIGHT {
            continue;
        }
        let cand_w = width + 2 * BORDER_PAD;
        let cand_h = height + 2 * BORDER_PAD;
        if cand_w > 64 {
            return Ok(None);
        }
        let mut candidate = vec![0u64; cand_h];
        for r in 0..height {
            let mut row_mask = 0u64;
            for c in 0..width {
                if binary[y + r][x + c] {
                    row_mask |= 1u64 << (c + BORDER_PAD);
                }
            }
            candidate[r + BORDER_PAD] = row_mask;
        }
        let mut best_digit = 0usize;
        let mut best_score = f64::INFINITY;
        for (digit, (tmpl_w, tmpl)) in DIGIT_TEMPLATES.iter().enumerate() {
            let score = match_sqdiff_normed(&candidate, cand_w, *tmpl_w, tmpl);
            if score < best_score {
                best_score = score;
                best_digit = digit;
            }
        }
        if best_score >= MAX_SQDIFF_NORMED {
            return Ok(None);
        }
        digits.push(best_digit as u8);
    }
    if !(1..=2).contains(&digits.len()) {
        return Ok(None);
    }
    let value = digits.iter().fold(0u8, |acc, &d| acc * 10 + d);
    Ok((value < 40).then_some(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GenericImage, ImageBuffer, Luma, imageops};

    fn paste_counter_on_1080p(crop_bytes: &[u8]) -> DynamicImage {
        let crop = crate::png::decode(crop_bytes).unwrap().to_luma8();
        assert_eq!(crop.dimensions(), (105, 45));
        let mut screen: GrayImage = ImageBuffer::from_pixel(1920, 1080, Luma([0]));
        screen.copy_from(&crop, 95, 290).unwrap();
        DynamicImage::ImageLuma8(screen)
    }

    #[test]
    fn reads_real_counter_fixtures_at_1080p_and_720p() {
        let samples = [
            (
                include_bytes!("../../tests/fixtures/deer_causality_1.png").as_slice(),
                1u8,
            ),
            (
                include_bytes!("../../tests/fixtures/deer_causality_37.png").as_slice(),
                37u8,
            ),
        ];
        for (bytes, expected) in samples {
            let full_hd = paste_counter_on_1080p(bytes);
            assert_eq!(read_causality(&full_hd).unwrap(), Some(expected));

            let hd720 = DynamicImage::ImageLuma8(imageops::resize(
                &full_hd.to_luma8(),
                1280,
                720,
                imageops::FilterType::Triangle,
            ));
            assert_eq!(read_causality(&hd720).unwrap(), Some(expected));
        }
    }

    #[test]
    fn rejects_blank_and_non_16_9_screens() {
        let blank = DynamicImage::ImageLuma8(ImageBuffer::from_pixel(1280, 720, Luma([0])));
        assert_eq!(read_causality(&blank).unwrap(), None);

        let square = DynamicImage::ImageLuma8(ImageBuffer::from_pixel(500, 500, Luma([0])));
        assert!(read_causality(&square).is_err());
    }
}
