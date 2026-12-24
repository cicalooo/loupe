//! CPU image ops for markup export. Pixelation runs on the exact capture pixels (not the GPU) so
//! the preview and the saved file share one grid, and redacted content cannot leak through blending.
use image::RgbaImage;

/// x, y, width, height in image pixels.
pub type Crop = (u32, u32, u32, u32);

/// Pixelation cell size in image pixels.
pub const BLOCK: u32 = 12;

/// Averages `img` over `BLOCK`-sized cells of `r`, anchored at `r`'s top-left.
/// Returns (cols, rows, RGBA per cell, row-major).
pub fn mosaic(img: &RgbaImage, (x, y, w, h): Crop) -> (u32, u32, Vec<u8>) {
    let (cols, rows) = (w.div_ceil(BLOCK), h.div_ceil(BLOCK));
    let mut cells = Vec::with_capacity((cols * rows * 4) as usize);
    for cy in 0..rows {
        for cx in 0..cols {
            let (x0, y0) = (x + cx * BLOCK, y + cy * BLOCK);
            let (x1, y1) = ((x0 + BLOCK).min(x + w), (y0 + BLOCK).min(y + h));
            let mut sum = [0u64; 4];
            for py in y0..y1 {
                for px in x0..x1 {
                    for (s, v) in sum.iter_mut().zip(img.get_pixel(px, py).0) {
                        *s += v as u64;
                    }
                }
            }
            let n = ((x1 - x0) * (y1 - y0)) as u64;
            cells.extend(sum.map(|s| ((s + n / 2) / n) as u8));
        }
    }
    (cols, rows, cells)
}

/// How a redacted rectangle is concealed on export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedactKind {
    Pixelate,
    Blackout,
}

/// Replaces `r` with its mosaic.
#[cfg(test)]
pub fn pixelate(img: &mut RgbaImage, r: Crop) {
    pixelate_all(img, &[r]);
}

/// Replaces every rect in `rects` with its mosaic, all sampled from `img` before any writes so
/// overlapping regions match the preview instead of re-averaging earlier mosaics.
#[cfg(test)]
pub fn pixelate_all(img: &mut RgbaImage, rects: &[Crop]) {
    let items: Vec<_> = rects.iter().map(|&r| (r, RedactKind::Pixelate)).collect();
    redact_all(img, &items);
}

/// Applies pixelation and solid blackout rects in order. All pixelation mosaics are sampled from
/// `img` before any writes so overlapping mosaics match the preview.
pub fn redact_all(img: &mut RgbaImage, items: &[(Crop, RedactKind)]) {
    let prepared: Vec<_> = items
        .iter()
        .map(|&(r, kind)| {
            let cells = (kind == RedactKind::Pixelate).then(|| mosaic(img, r));
            (r, cells)
        })
        .collect();
    for ((x, y, w, h), cells) in prepared {
        match cells {
            Some((cols, _, cells)) => {
                for py in y..y + h {
                    for px in x..x + w {
                        let i = ((((py - y) / BLOCK) * cols + (px - x) / BLOCK) * 4) as usize;
                        img.put_pixel(px, py, image::Rgba([cells[i], cells[i + 1], cells[i + 2], cells[i + 3]]));
                    }
                }
            }
            None => {
                let black = image::Rgba([0, 0, 0, 255]);
                for py in y..y + h {
                    for px in x..x + w {
                        img.put_pixel(px, py, black);
                    }
                }
            }
        }
    }
}

/// Source-over composite of a premultiplied RGBA layer (same size as `img`) onto `img`.
pub fn blend_premul(img: &mut RgbaImage, layer: &[u8]) {
    for (d, s) in img.as_mut().as_chunks_mut::<4>().0.iter_mut().zip(layer.as_chunks::<4>().0) {
        let inv = 255 - s[3] as u32;
        for c in 0..4 {
            d[c] = (s[c] as u32 + (d[c] as u32 * inv + 127) / 255).min(255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixelate_averages_cells_and_leaves_outside_alone() {
        // 13 wide: one full 12px cell plus a 1px partial cell; row 1 untouched.
        let mut img = RgbaImage::from_fn(14, 2, |x, _| image::Rgba([x as u8 * 10, 0, 0, 255]));
        pixelate(&mut img, (0, 0, 13, 1));
        assert!((0..12).all(|x| img.get_pixel(x, 0).0 == [55, 0, 0, 255])); // mean of 0..=110
        assert_eq!(img.get_pixel(12, 0).0, [120, 0, 0, 255]); // partial cell = itself
        assert_eq!(img.get_pixel(13, 0).0, [130, 0, 0, 255]); // outside rect
        assert_eq!(img.get_pixel(5, 1).0, [50, 0, 0, 255]); // outside rect
    }

    #[test]
    fn overlapping_pixelate_samples_original_pixels() {
        let orig = RgbaImage::from_fn(20, 1, |x, _| image::Rgba([if x < 12 { 0 } else { 200 }, 0, 0, 255]));
        let mut img = orig.clone();
        let expected_second = mosaic(&orig, (6, 0, 12, 1)).2;
        pixelate_all(&mut img, &[(0, 0, 14, 1), (6, 0, 12, 1)]);
        assert_eq!(img.get_pixel(10, 0).0, [expected_second[0], expected_second[1], expected_second[2], expected_second[3]]);
    }

    #[test]
    fn blackout_and_mixed_redact_ordering() {
        let orig = RgbaImage::from_fn(20, 2, |x, _| image::Rgba([x as u8 * 10, 80, 160, 255]));
        let mut img = orig.clone();
        let expected = mosaic(&orig, (6, 0, 8, 1)).2;
        // Blackout covers 0..10 first, then pixelate covers 6..14: mosaic still samples original pixels,
        // and 0..6 stays pure opaque black.
        redact_all(&mut img, &[((0, 0, 10, 1), RedactKind::Blackout), ((6, 0, 8, 1), RedactKind::Pixelate)]);
        assert!((0..6).all(|x| img.get_pixel(x, 0).0 == [0, 0, 0, 255]));
        assert!((6..14).all(|x| img.get_pixel(x, 0).0 == [expected[0], expected[1], expected[2], expected[3]]));
        assert_eq!(img.get_pixel(14, 0).0, orig.get_pixel(14, 0).0);
        assert_eq!(img.get_pixel(2, 1).0, orig.get_pixel(2, 1).0);

        // Reverse order: blackout on top overwrites mosaic to pure black.
        let mut img2 = orig;
        redact_all(&mut img2, &[((0, 0, 10, 1), RedactKind::Pixelate), ((4, 0, 6, 1), RedactKind::Blackout)]);
        assert!((4..10).all(|x| img2.get_pixel(x, 0).0 == [0, 0, 0, 255]));
    }

    #[test]
    fn blend_premul_source_over() {
        let mut img = RgbaImage::from_pixel(3, 1, image::Rgba([100, 100, 100, 255]));
        // transparent, opaque red, 50% premultiplied red
        blend_premul(&mut img, &[0, 0, 0, 0, 255, 0, 0, 255, 128, 0, 0, 128]);
        assert_eq!(img.get_pixel(0, 0).0, [100, 100, 100, 255]);
        assert_eq!(img.get_pixel(1, 0).0, [255, 0, 0, 255]);
        assert_eq!(img.get_pixel(2, 0).0, [178, 50, 50, 255]);
    }
}
