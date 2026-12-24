//! A captured region left floating above windows where it was taken.
//! Drag to move, scroll to zoom, Ctrl+C copies, S saves, Esc or right-click closes.
use crate::layer::{self, Place, Step};
use egui::{pos2, vec2, Color32, CursorIcon, Key, Pos2, Rect, Stroke, StrokeKind, Vec2, ViewportCommand};
use image::RgbaImage;

fn clamp_pin_pos(pos: Pos2, size: Vec2, output: Option<Rect>) -> Pos2 {
    let Some(out) = output else { return pos };
    let vis = vec2(size.x.min(32.), size.y.min(32.));
    pos2(
        pos.x.clamp(vis.x - size.x, (out.width() - vis.x).max(vis.x - size.x)),
        pos.y.clamp(vis.y - size.y, (out.height() - vis.y).max(vis.y - size.y)),
    )
}

fn next_zoom(zoom: f32, steps: i32) -> f32 {
    (zoom * 1.1f32.powi(steps)).clamp(0.25, 4.0)
}

pub fn show(img: &RgbaImage, at: Rect, png: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let image = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
    let base_size = vec2(at.width().max(1.), at.height().max(1.));
    let [x, y, w, h] = [at.min.x, at.min.y, base_size.x, base_size.y].map(|v| v.round() as i32);
    let mut pos = pos2(x as f32, y as f32);
    let mut zoom = 1f32;
    let mut wheel = 0f32;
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

            let (pressed, down, now, close, copy, save, steps) = ui.input(|i| {
                let close = i.key_pressed(Key::Escape) || i.pointer.secondary_clicked();
                let copy = i.modifiers.ctrl && i.key_pressed(Key::C);
                let save = i.key_pressed(Key::S);
                let steps = crate::overlay::wheel_steps(&i.events, &mut wheel);
                (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.latest_pos(), close, copy, save, steps)
            });
            if close {
                return Step::Done;
            }
            if copy && let Err(e) = crate::copy("image/png", png) {
                eprintln!("loupe: {e}");
            }
            if save {
                match crate::save_screenshot(img, png, None) {
                    Ok(Some(path)) => println!("{}", path.display()),
                    Ok(None) => {}
                    Err(e) => eprintln!("loupe: {e}"),
                }
            }
            let out_rect = layer::output_rect(ui.ctx());
            if steps != 0 {
                let next = next_zoom(zoom, steps);
                if (next - zoom).abs() > f32::EPSILON {
                    zoom = next;
                    let sz = (base_size * zoom).max(vec2(1., 1.));
                    pos = clamp_pin_pos(pos, sz, out_rect);
                    ui.ctx().send_viewport_cmd(ViewportCommand::InnerSize(sz));
                    ui.ctx().send_viewport_cmd(ViewportCommand::OuterPosition(pos));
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
            if let (Some(g), Some(q)) = (grab, moved) && q != g {
                pos = clamp_pin_pos(pos + (q - g), base_size * zoom, out_rect);
                ui.ctx().send_viewport_cmd(ViewportCommand::OuterPosition(pos));
            }
            ui.ctx().set_cursor_icon(CursorIcon::Move);
            Step::Continue
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_clamps_to_keep_handle_on_screen() {
        let out = Some(Rect::from_min_size(pos2(1920., 0.), vec2(1000., 800.)));
        assert_eq!(clamp_pin_pos(pos2(-500., -500.), vec2(200., 100.), out), pos2(-168., -68.));
        assert_eq!(clamp_pin_pos(pos2(1500., 900.), vec2(200., 100.), out), pos2(968., 768.));
        assert_eq!(clamp_pin_pos(pos2(100., 200.), vec2(200., 100.), out), pos2(100., 200.));
        assert_eq!(clamp_pin_pos(pos2(-500., 9999.), vec2(200., 100.), None), pos2(-500., 9999.));
    }

    #[test]
    fn pin_zoom_stays_within_bounds() {
        assert_eq!(next_zoom(1.0, 100), 4.0);
        assert_eq!(next_zoom(1.0, -100), 0.25);
        assert!(next_zoom(1.0, 1) > 1.0 && next_zoom(1.0, -1) < 1.0);
    }
}
