//! Fullscreen freeze-frame: drag a rectangle over the captured image; release confirms, Esc cancels.
use egui::{pos2, Color32, Pos2, Rect, Stroke, StrokeKind};

/// Pixel-space crop rectangle: x, y, width, height.
pub type Crop = (u32, u32, u32, u32);

pub fn select(width: u32, height: u32, rgba: &[u8]) -> Result<Option<Crop>, Box<dyn std::error::Error>> {
    let size = [width, height];
    let image = egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], rgba);
    let mut start: Option<Pos2> = None; // egui clears press_origin on the release frame, so keep our own
    let mut result = None;
    crate::layer::run(
        size,
        |ctx| ctx.load_texture("shot", image, egui::TextureOptions::NEAREST),
        |ui, tex| {
            let screen = ui.max_rect();
            let p = ui.painter();
            p.image(tex.id(), screen, Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)), Color32::WHITE);

            let (origin, now, released, esc) = ui.input(|i| {
                (i.pointer.press_origin(), i.pointer.latest_pos(), i.pointer.primary_released(), i.key_pressed(egui::Key::Escape))
            });
            if origin.is_some() {
                start = origin;
            }
            let sel = start.zip(now).map(|(a, b)| Rect::from_two_pos(a, b));
            let dim = Color32::from_black_alpha(110);
            match sel {
                Some(s) => {
                    for r in outside(screen, s) {
                        p.rect_filled(r, 0., dim);
                    }
                    p.rect_stroke(s, 0., Stroke::new(1.5, Color32::from_rgb(80, 170, 255)), StrokeKind::Outside);
                }
                None => _ = p.rect_filled(screen, 0., dim),
            }
            if esc {
                return true;
            }
            if released {
                let scale = size[0] as f32 / screen.width();
                let off = screen.min.to_vec2();
                result = sel.and_then(|s| to_pixels(s.min - off, s.max - off, scale, size));
                start = None; // a stray click just restarts the selection
            }
            result.is_some()
        },
    )?;
    Ok(result)
}

/// The four bands of `screen` not covered by `s`.
fn outside(screen: Rect, s: Rect) -> [Rect; 4] {
    let s = s.intersect(screen);
    [
        Rect::from_min_max(screen.min, pos2(screen.max.x, s.min.y)),
        Rect::from_min_max(pos2(screen.min.x, s.max.y), screen.max),
        Rect::from_min_max(pos2(screen.min.x, s.min.y), pos2(s.min.x, s.max.y)),
        Rect::from_min_max(pos2(s.max.x, s.min.y), pos2(screen.max.x, s.max.y)),
    ]
}

/// Maps a selection in logical points (relative to the image's top-left) to a clamped pixel crop.
/// `scale` is image pixels per point, so fractional scaling and native-resolution captures line up.
pub fn to_pixels(a: Pos2, b: Pos2, scale: f32, [w, h]: [u32; 2]) -> Option<Crop> {
    let px = |v: f32, max: u32| ((v * scale).round().max(0.) as u32).min(max);
    let (x0, x1) = (px(a.x.min(b.x), w), px(a.x.max(b.x), w));
    let (y0, y1) = (px(a.y.min(b.y), h), px(a.y.max(b.y), h));
    (x1 - x0 >= 2 && y1 - y0 >= 2).then_some((x0, y0, x1 - x0, y1 - y0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_points_to_pixels_at_common_scales() {
        let img = [3840, 2160];
        assert_eq!(to_pixels(pos2(10., 20.), pos2(110., 70.), 1.0, img), Some((10, 20, 100, 50)));
        assert_eq!(to_pixels(pos2(10., 20.), pos2(110., 70.), 1.25, img), Some((13, 25, 125, 63)));
        assert_eq!(to_pixels(pos2(10., 20.), pos2(110., 70.), 2.0, img), Some((20, 40, 200, 100)));
    }

    #[test]
    fn right_to_left_drag_clamps_and_tiny_is_none() {
        assert_eq!(to_pixels(pos2(2000., 1200.), pos2(-5., 1000.), 2.0, [3840, 2160]), Some((0, 2000, 3840, 160)));
        assert_eq!(to_pixels(pos2(5., 5.), pos2(5.4, 90.), 1.0, [100, 100]), None); // a click, not a drag
    }
}
