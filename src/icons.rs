//! Toolbar icons painted as vectors (crisp at any scale, no image assets), tinted with egui's
//! widget colours so hover/selected/disabled states come for free.
use egui::{pos2, vec2, Align2, Color32, FontId, Painter, Pos2, Rect, Response, Shape, Stroke, Ui};

#[derive(Clone, Copy)]
pub enum Icon {
    Arrow,
    Line,
    Box,
    Ellipse,
    Pen,
    Highlight,
    Move,
    Number,
    Pixelate,
    Text,
    Redact,
    Undo,
    Redo,
    Ocr,
    Qr,
    Pin,
    Record,
    Save,
    Cancel,
    Width(u8), // 0..3: a line of the matching stroke size
    Sans,
    Mono,
    Label, // text on a filled background
    Bold,
    Italic,
    Blackout,
}

const RED: Color32 = Color32::from_rgb(230, 40, 40);

/// A square icon button with a tooltip.
pub fn button(ui: &mut Ui, icon: Icon, selected: bool, enabled: bool, hint: &str) -> Response {
    let r = ui.add_enabled(enabled, egui::Button::new("").selected(selected).min_size(vec2(30., 30.)));
    remember(ui, &r, hint);
    let color = if !enabled {
        ui.visuals().weak_text_color()
    } else if selected {
        ui.visuals().selection.stroke.color
    } else {
        ui.style().interact(&r).fg_stroke.color
    };
    paint(ui.painter(), icon, Rect::from_center_size(r.rect.center(), vec2(16., 16.)), color);
    r
}

/// A round colour swatch button; `selected` adds a ring.
pub fn swatch(ui: &mut Ui, color: Color32, selected: bool, hint: &str) -> Response {
    let r = ui.add(egui::Button::new("").selected(selected).min_size(vec2(24., 24.)));
    remember(ui, &r, hint);
    ui.painter().circle(r.rect.center(), 7., color, Stroke::new(1., contrast(color).gamma_multiply(0.6)));
    r
}

fn hint_id() -> egui::Id {
    egui::Id::unique("loupe-hint")
}

/// Notes the hovered button's label for `dock` (instead of a delayed tooltip).
fn remember(ui: &Ui, r: &Response, hint: &str) {
    if r.hovered() {
        ui.ctx().data_mut(|d| d.insert_temp(hint_id(), hint.to_owned()));
    }
}

/// The label of the button hovered this frame, shown in a strip under `bar` (over it if `up`). Returns its rect.
pub fn dock(ctx: &egui::Context, bar: Rect, up: bool) -> Rect {
    let Some(hint) = ctx.data_mut(|d| d.remove_temp::<String>(hint_id())) else { return Rect::NOTHING };
    let at = if up { bar.left_top() - vec2(0., 30.) } else { bar.left_bottom() + vec2(0., 4.) };
    egui::Area::new(egui::Id::unique("loupe-dock"))
        .fixed_pos(at)
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| egui::Frame::popup(ui.style()).inner_margin(vec2(8., 4.)).show(ui, |ui| ui.add(egui::Label::new(hint).extend())))
        .response
        .rect
}

/// Black or white, whichever reads better on `c`.
pub fn contrast(c: Color32) -> Color32 {
    let l = 0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32;
    if l > 150. { Color32::BLACK } else { Color32::WHITE }
}

/// Draws `icon` into the 16x16 box `b`.
pub fn paint(p: &Painter, icon: Icon, b: Rect, c: Color32) {
    let s = Stroke::new(1.6, c);
    let at = |x: f32, y: f32| pos2(b.min.x + x, b.min.y + y); // icon space: 0..16
    let line = |pts: &[(f32, f32)]| _ = p.add(Shape::line(pts.iter().map(|&(x, y)| at(x, y)).collect(), s));
    match icon {
        Icon::Arrow => {
            line(&[(2., 14.), (12., 4.)]);
            p.add(Shape::convex_polygon(vec![at(14., 2.), at(7.5, 3.5), at(12.5, 8.5)], c, Stroke::NONE));
        }
        Icon::Box => _ = p.rect_stroke(Rect::from_min_max(at(2., 3.), at(14., 13.)), 1., s, egui::StrokeKind::Middle),
        Icon::Number => {
            p.circle_stroke(b.center(), 7., s);
            p.text(b.center() + vec2(0., 0.5), Align2::CENTER_CENTER, "1", FontId::proportional(10.), c);
        }
        Icon::Pixelate => {
            for (i, j) in (0..3).flat_map(|i| (0..3).map(move |j| (i, j))) {
                let cell = Rect::from_min_size(at(1.5 + i as f32 * 4.5, 1.5 + j as f32 * 4.5), vec2(4., 4.));
                p.rect_filled(cell, 0.5, if (i + j) % 2 == 0 { c } else { c.gamma_multiply(0.35) });
            }
        }
        Icon::Text => {
            line(&[(3., 3.), (13., 3.)]);
            line(&[(8., 3.), (8., 14.)]);
        }
        Icon::Redact => {
            // A document whose middle line is blacked out.
            line(&[(2., 3.5), (14., 3.5)]);
            p.rect_filled(Rect::from_min_max(at(2., 6.), at(14., 10.)), 1., c);
            line(&[(2., 12.5), (10., 12.5)]);
        }
        Icon::Undo | Icon::Redo => {
            // Arc over the top from the left, curling down on the right; arrowhead on the left end.
            // Redo is the mirror image.
            let flip = |q: Pos2| if matches!(icon, Icon::Redo) { pos2(2. * b.center().x - q.x, q.y) } else { q };
            let (centre, r) = (at(8.5, 9.), 5.5);
            let arc: Vec<Pos2> = (0..=12)
                .map(|k| 180f32.to_radians() - k as f32 * 225f32.to_radians() / 12.)
                .map(|t| flip(centre + vec2(t.cos(), -t.sin()) * r))
                .collect();
            let start = arc[0];
            p.add(Shape::line(arc, s));
            p.add(Shape::line(vec![start + vec2(-2.5, -2.5), start, start + vec2(2.5, -2.5)], s));
        }
        Icon::Line => line(&[(2.5, 13.5), (13.5, 2.5)]),
        Icon::Ellipse => _ = p.add(Shape::ellipse_stroke(b.center(), vec2(6.5, 4.5), s)),
        Icon::Pen => {
            let wave: Vec<(f32, f32)> = (0..=12).map(|k| (2. + k as f32, 8. - 4. * (k as f32 * 0.55).sin())).collect();
            line(&wave);
        }
        Icon::Highlight => {
            p.line_segment([at(2., 9.5), at(14., 9.5)], Stroke::new(6., c.gamma_multiply(0.4)));
            line(&[(3., 9.5), (11., 9.5)]);
        }
        Icon::Move => {
            line(&[(8., 1.5), (8., 14.5)]);
            line(&[(1.5, 8.), (14.5, 8.)]);
            for (tip, d) in [((8., 1.5), (1., 1.)), ((8., 14.5), (1., -1.)), ((1.5, 8.), (1., 1.)), ((14.5, 8.), (-1., 1.))] {
                let (x, y) = tip;
                if x == 8. {
                    line(&[(x - 2., y + 2. * d.1), (x, y), (x + 2., y + 2. * d.1)]);
                } else {
                    line(&[(x + 2. * d.0, y - 2.), (x, y), (x + 2. * d.0, y + 2.)]);
                }
            }
        }
        Icon::Ocr => {
            // Scan-frame corners around two text lines.
            for &(x, y, dx, dy) in &[(1.5, 1.5, 1., 1.), (14.5, 1.5, -1., 1.), (1.5, 14.5, 1., -1.), (14.5, 14.5, -1., -1.)] {
                line(&[(x, y + 4. * dy), (x, y), (x + 4. * dx, y)]);
            }
            line(&[(5., 6.5), (11., 6.5)]);
            line(&[(5., 9.5), (9.5, 9.5)]);
        }
        Icon::Qr => {
            // Three finder squares and a scatter of modules.
            for (x, y) in [(1.5, 1.5), (9.5, 1.5), (1.5, 9.5)] {
                p.rect_stroke(Rect::from_min_size(at(x, y), vec2(5., 5.)), 0., Stroke::new(1.3, c), egui::StrokeKind::Middle);
                p.rect_filled(Rect::from_min_size(at(x + 1.5, y + 1.5), vec2(2., 2.)), 0., c);
            }
            for (x, y) in [(9.5, 9.5), (12.5, 9.5), (11., 11.), (9.5, 12.5), (12.5, 12.5)] {
                p.rect_filled(Rect::from_min_size(at(x, y), vec2(2., 2.)), 0., c);
            }
        }
        Icon::Pin => {
            p.circle_filled(at(11., 5.), 3.5, c);
            line(&[(8.5, 7.5), (2.5, 13.5)]);
            line(&[(6.5, 3.), (13., 9.5)]); // the pin's collar
        }
        Icon::Record => _ = p.circle_filled(b.center(), 5.5, RED),
        Icon::Save => _ = p.add(Shape::line(vec![at(2.5, 8.5), at(6.5, 12.5), at(13.5, 4.)], Stroke::new(2., c))),
        Icon::Width(i) => {
            let w = [1.5, 3., 5.][i.min(2) as usize];
            p.line_segment([at(2., 8.), at(14., 8.)], Stroke::new(w, c));
        }
        Icon::Sans => _ = p.text(b.center(), Align2::CENTER_CENTER, "Aa", FontId::proportional(11.), c),
        Icon::Mono => _ = p.text(b.center(), Align2::CENTER_CENTER, "Aa", FontId::monospace(10.), c),
        Icon::Label => {
            p.rect_filled(Rect::from_min_max(at(1., 3.), at(15., 13.)), 2., c);
            p.text(b.center(), Align2::CENTER_CENTER, "A", FontId::proportional(10.), contrast(c));
        }
        Icon::Bold => {
            for dx in [-0.4, 0.4] {
                p.text(b.center() + vec2(dx, 0.), Align2::CENTER_CENTER, "B", FontId::proportional(13.), c);
            }
        }
        Icon::Italic => {
            line(&[(6.5, 3.), (12.5, 3.)]);
            line(&[(10.5, 3.), (6.5, 13.)]);
            line(&[(3.5, 13.), (9.5, 13.)]);
        }
        Icon::Blackout => _ = p.rect_filled(Rect::from_min_max(at(2., 3.), at(14., 13.)), 1., c),
        Icon::Cancel => {
            line(&[(3.5, 3.5), (12.5, 12.5)]);
            line(&[(12.5, 3.5), (3.5, 12.5)]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every icon paints something, and nothing outside its 16x16 box (plus half a stroke).
    #[test]
    fn icons_stay_inside_their_box() {
        let all = [
            Icon::Arrow, Icon::Line, Icon::Box, Icon::Ellipse, Icon::Pen, Icon::Highlight, Icon::Move,
            Icon::Number, Icon::Pixelate, Icon::Text, Icon::Redact, Icon::Undo, Icon::Redo, Icon::Ocr, Icon::Qr, Icon::Pin, Icon::Record, Icon::Save, Icon::Cancel,
            Icon::Width(0), Icon::Width(1), Icon::Width(2), Icon::Sans, Icon::Mono, Icon::Label, Icon::Bold, Icon::Italic, Icon::Blackout,
        ];
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            for (i, icon) in all.into_iter().enumerate() {
                let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique(("icon-test", i)));
                let b = Rect::from_min_size(pos2(40. * i as f32, 0.), vec2(16., 16.));
                paint(&ctx.layer_painter(layer), icon, b, Color32::WHITE);
                let shapes: Vec<Shape> = ctx.graphics(|g| g.get(layer).map_or(vec![], |l| l.all_entries().map(|c| c.shape.clone()).collect()));
                assert!(!shapes.is_empty(), "icon {i} draws nothing");
                for s in shapes {
                    let r = s.visual_bounding_rect();
                    assert!(b.expand(1.1).contains_rect(r), "icon {i} spills out: {r:?} vs {b:?}");
                }
            }
        });
        out.textures_delta.clear(); // font atlas upload nobody applies here
    }

    /// A long hint after a short one stays on one line: an `Area` offers its content only last frame's width.
    #[test]
    fn dock_does_not_wrap_after_a_shorter_hint() {
        let ctx = egui::Context::default();
        let bar = Rect::from_min_size(pos2(10., 10.), vec2(600., 40.));
        let show = |hint: &str| {
            let mut r = Rect::NOTHING;
            for _ in 0..2 {
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    ui.ctx().data_mut(|d| d.insert_temp(hint_id(), hint.to_owned()));
                    r = dock(ui.ctx(), bar, false);
                });
                out.textures_delta.clear();
            }
            r
        };
        let short = show("Pen (P)");
        let long = show("Auto-redact emails, IPs, keys and tokens (R)");
        assert_eq!(long.height(), short.height());
        assert!(long.width() > short.width());
    }

    #[test]
    fn contrast_picks_readable_ink() {
        assert_eq!(contrast(Color32::WHITE), Color32::BLACK);
        assert_eq!(contrast(Color32::from_rgb(250, 210, 30)), Color32::BLACK); // yellow
        assert_eq!(contrast(Color32::from_rgb(230, 40, 40)), Color32::WHITE); // red
        assert_eq!(contrast(Color32::BLACK), Color32::WHITE);
    }
}
