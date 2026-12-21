//! A captured region left floating above windows where it was taken.
//! Drag to move, Ctrl+C copies, Esc or right-click closes.
use crate::layer::{self, Place, Step};
use egui::{pos2, Color32, CursorIcon, Key, Pos2, Rect, Stroke, StrokeKind, ViewportCommand};
use image::RgbaImage;

pub fn show(img: &RgbaImage, at: Rect, png: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let image = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
    let [x, y, w, h] = [at.min.x, at.min.y, at.width(), at.height()].map(|v| v.round() as i32);
    let mut pos = pos2(x as f32, y as f32);
    let mut grab: Option<Pos2> = None; // surface-local point held by the pointer
    layer::run(
        layer::Size::Px([img.width(), img.height()]),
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
            // Pointer coords are surface-local, so the offset from the grab point is the move. Only act on
            // real motion: moving the surface triggers a repaint with no new events, and reusing the stale
            // pointer position there would move it again every frame (runaway drift).
            let (moved, gone) = ui.input(|i| {
                let moved = i.events.iter().rev().find_map(|e| if let egui::Event::PointerMoved(q) = e { Some(*q) } else { None });
                (moved, i.events.iter().any(|e| matches!(e, egui::Event::PointerGone)))
            });
            if pressed {
                grab = now;
            }
            if !down || gone {
                grab = None;
            }
            if let (Some(g), Some(q)) = (grab, moved) {
                if q != g {
                    pos += q - g;
                    ui.ctx().send_viewport_cmd(ViewportCommand::OuterPosition(pos));
                }
            }
            ui.ctx().set_cursor_icon(CursorIcon::Move);
            Step::Continue
        },
    )?;
    Ok(())
}
