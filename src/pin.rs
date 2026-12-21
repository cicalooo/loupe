//! A captured region left floating above windows where it was taken.
//! Drag to move, Ctrl+C copies, Esc or right-click closes.
use crate::layer::{self, Place, Step};
use egui::{pos2, Color32, CursorIcon, Key, Pos2, Rect, Stroke, StrokeKind, Vec2, ViewportCommand};
use image::RgbaImage;

pub fn show(img: &RgbaImage, at: Rect, png: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let image = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
    let [x, y, w, h] = [at.min.x, at.min.y, at.width(), at.height()].map(|v| v.round() as i32);
    let mut pos = pos2(x as f32, y as f32);
    let mut grab: Option<Pos2> = None; // surface-local point held by the pointer
    layer::run(
        [img.width(), img.height()],
        Place::Floating([x, y, w, h]),
        |ctx| ctx.load_texture("pin", image, egui::TextureOptions::LINEAR),
        |ui, tex| {
            let r = ui.max_rect();
            let p = ui.painter();
            p.image(tex.id(), r, Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)), Color32::WHITE);
            p.rect_stroke(r, 0., Stroke::new(1., Color32::from_rgb(80, 170, 255)), StrokeKind::Inside);

            let (pressed, down, now, close, copy) = ui.input(|i| {
                let close = i.key_pressed(Key::Escape) || i.pointer.secondary_clicked();
                (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.latest_pos(), close, i.modifiers.ctrl && i.key_pressed(Key::C))
            });
            if close {
                return Step::Done;
            }
            if copy {
                if let Err(e) = crate::copy("image/png", png) {
                    eprintln!("loupe: {e}");
                }
            }
            if pressed {
                grab = now;
            }
            if !down {
                grab = None;
            }
            // Pointer coords are relative to the surface, so the offset from the grab point is the move.
            // A motion event that predates the last move overshoots once; the next event corrects it.
            if let (Some(g), Some(q)) = (grab, now) {
                let d = q - g;
                if d != Vec2::ZERO {
                    pos += d;
                    ui.ctx().send_viewport_cmd(ViewportCommand::OuterPosition(pos));
                }
            }
            ui.ctx().set_cursor_icon(CursorIcon::Move);
            Step::Continue
        },
    )?;
    Ok(())
}
