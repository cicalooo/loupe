//! Fullscreen freeze-frame. Drag to select; then a toolbar offers markup (arrows, boxes, numbered
//! steps, pixelation, text, auto-redact), pin and record. Enter/Ctrl+C copies and saves, Esc cancels.
//! With `instant`, releasing the drag confirms straight away (capture_on_release, pin/record/ocr modes).
//! Before the drag a magnifier follows the cursor; C (or a click with `pick`) copies the colour under it.
use crate::icons::{self, Icon};
use crate::layer::{self, Step};
use crate::markup::{self, Crop};
use egui::{pos2, vec2, Align2, Color32, FontId, Key, Pos2, Rect, Shape, Stroke, StrokeKind, TextureHandle, Vec2};
use image::RgbaImage;

pub struct Selection {
    pub crop: Crop,
    /// The same selection in logical points on the output (for placing a pin over it).
    pub at: Rect,
    /// Absolute pixel rects to pixelate (before compositing `marks`).
    pub pixelate: Vec<Crop>,
    /// Premultiplied RGBA markup layer the size of `crop`; None when nothing was drawn.
    pub marks: Option<Vec<u8>>,
    pub action: Action,
}

/// What the user finished the selection with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Save, // copy + save (Enter, Ctrl+C, the check button, or an instant release)
    Ocr,
    Pin,
    Record,
    Color, // the crop is the 1×1 pixel under the cursor
    Qr,
}

impl Action {
    pub const ALL: [Action; 6] = [Action::Save, Action::Ocr, Action::Pin, Action::Record, Action::Color, Action::Qr];

    pub fn name(self) -> &'static str {
        match self {
            Action::Save => "save",
            Action::Ocr => "ocr",
            Action::Pin => "pin",
            Action::Record => "record",
            Action::Color => "color",
            Action::Qr => "qr",
        }
    }

    pub fn from_name(s: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|a| a.name() == s)
    }
}

const PALETTE: [(Color32, &str); 8] = [
    (Color32::from_rgb(230, 40, 40), "Red"),
    (Color32::from_rgb(245, 130, 20), "Orange"),
    (Color32::from_rgb(250, 210, 30), "Yellow"),
    (Color32::from_rgb(40, 180, 80), "Green"),
    (Color32::from_rgb(40, 120, 240), "Blue"),
    (Color32::from_rgb(150, 70, 220), "Purple"),
    (Color32::WHITE, "White"),
    (Color32::from_rgb(20, 20, 20), "Black"),
];

/// How a mark looks; each mark keeps the style it was drawn with.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Style {
    color: Color32,
    size: u8,   // 0..3 = S, M, L
    mono: bool, // text: monospace instead of sans
    label: bool, // text: on a filled box of `color` instead of a halo
    bold: bool,   // text: faux bold (the bundled fonts have no bold face)
    italic: bool,
}

impl Default for Style {
    fn default() -> Self {
        Style { color: PALETTE[0].0, size: 1, mono: false, label: false, bold: false, italic: false }
    }
}

impl Style {
    /// Multiplier for stroke widths and badge sizes.
    fn k(self) -> f32 {
        [0.6, 1., 1.6][self.size as usize]
    }

    fn font(self) -> FontId {
        let px = [15., 20., 30.][self.size as usize];
        if self.mono { FontId::monospace(px) } else { FontId::proportional(px) }
    }

    /// `r g b size mono label bold italic`, as kept in the state file.
    fn to_line(self) -> String {
        let [r, g, b, _] = self.color.to_array();
        let flags = [self.mono, self.label, self.bold, self.italic].map(|f| if f { " 1" } else { " 0" }).concat();
        format!("{r} {g} {b} {}{flags}\n", self.size)
    }

    fn from_line(l: &str) -> Option<Style> {
        let v: Vec<u8> = l.split_whitespace().map(|x| x.parse().ok()).collect::<Option<_>>()?;
        let (&[r, g, b, size], flags) = (v.get(..4)?.try_into().ok()?, &v[4..]);
        // Older files lack bold and italic.
        let [mono, label, bold, italic] = match *flags {
            [m, l] => [m, l, 0, 0],
            [m, l, b, i] => [m, l, b, i],
            _ => return None,
        };
        let ok = size < 3 && [mono, label, bold, italic].iter().all(|&f| f < 2);
        ok.then(|| Style { color: Color32::from_rgb(r, g, b), size, mono: mono == 1, label: label == 1, bold: bold == 1, italic: italic == 1 })
    }

    /// `t` laid out in this style's font (italic if set) and `color`.
    fn galley(self, p: &egui::Painter, t: &str, color: Color32) -> std::sync::Arc<egui::Galley> {
        let format = egui::TextFormat { font_id: self.font(), color, italics: self.italic, ..Default::default() };
        p.layout_job(egui::text::LayoutJob::single_section(t.to_owned(), format))
    }

    /// Draws `t` at `q`, twice side by side when bold.
    fn text(self, p: &egui::Painter, q: Pos2, t: &str, color: Color32) {
        let galley = self.galley(p, t, color);
        if self.bold {
            p.galley(q + vec2(0.06 * self.font().size, 0.), galley.clone(), color);
        }
        p.galley(q, galley, color);
    }

    /// `$XDG_STATE_HOME/loupe/style` (or ~/.local/state/...): the last style, so the next capture starts with it.
    fn path() -> Option<std::path::PathBuf> {
        let dir = std::env::var("XDG_STATE_HOME").ok().filter(|d| d.starts_with('/'));
        let dir = dir.or_else(|| Some(format!("{}/.local/state", std::env::var("HOME").ok()?)))?;
        Some(std::path::Path::new(&dir).join("loupe/style"))
    }

    fn load() -> Style {
        Style::path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|l| Style::from_line(&l)).unwrap_or_default()
    }

    fn save(self) {
        let Some(p) = Style::path() else { return };
        let written = std::fs::create_dir_all(p.parent().unwrap()).and_then(|_| std::fs::write(&p, self.to_line()));
        if let Err(e) = written {
            eprintln!("loupe: saving style to {}: {e}", p.display());
        }
    }

    /// Keys 1-8 pick a colour, [ and ] change the size.
    fn apply_keys(&mut self, pressed: impl Fn(Key) -> bool) {
        let digits = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8];
        for (k, (c, _)) in digits.into_iter().zip(PALETTE) {
            if pressed(k) {
                self.color = c;
            }
        }
        if pressed(Key::OpenBracket) {
            self.size = self.size.saturating_sub(1);
        }
        if pressed(Key::CloseBracket) {
            self.size = (self.size + 1).min(2);
        }
    }
}

/// Whole wheel notches in this frame's scroll events (up = +1); touchpad pixels add up in `acc`.
fn wheel_steps(events: &[egui::Event], acc: &mut f32) -> i32 {
    for e in events {
        if let egui::Event::MouseWheel { unit, delta, .. } = e {
            *acc += if *unit == egui::MouseWheelUnit::Point { delta.y / 50. } else { delta.y };
        }
    }
    let n = acc.trunc();
    *acc -= n;
    n as i32
}

#[derive(Clone, Copy, PartialEq)]
enum Tool {
    Arrow,
    Box,
    Number,
    Pixelate,
    Text,
}

enum Mark {
    Arrow(Pos2, Pos2, Style),
    Box(Rect, Style),
    Number(Pos2, usize, Style),
    Pixelate(Crop, Rect, TextureHandle), // pixel rect, the same rect in points, mosaic preview
    Text(Pos2, String, Style),
}

pub fn select(gfx: &mut layer::Gfx, img: &RgbaImage, instant: bool, pick: bool) -> Result<Option<Selection>, Box<dyn std::error::Error>> {
    let size = [img.width(), img.height()];
    let image = egui::ColorImage::from_rgba_unmultiplied([size[0] as usize, size[1] as usize], img.as_raw());
    let mut start: Option<Pos2> = None; // egui clears press_origin on the release frame, so keep our own
    let mut sel: Option<Rect> = None; // annotate: the confirmed selection, in points
    let (mut tool, mut marks, mut drag, mut toolbar) = (Tool::Arrow, Vec::<Mark>::new(), None::<Pos2>, Rect::NOTHING);
    let (mut finishing, mut result, mut placed, mut action) = (false, None::<Crop>, Rect::NOTHING, Action::Save);
    let mut typing: Option<(Pos2, String)> = None; // text mark being typed; owns the keyboard
    let mut grab: Option<([bool; 4], Rect, Pos2)> = None; // selection edges being dragged, start rect, start pos
    let saved = Style::load();
    let (mut style, mut styling) = (saved, false); // styling: the style panel is open
    let mut wheel = 0f32; // touchpad scroll not yet worth a whole size step

    let pixels = gfx.run(
        layer::Size::Px(size),
        layer::Place::Fullscreen,
        |ctx| ctx.load_texture("shot", image, egui::TextureOptions::NEAREST),
        |ui, tex| {
            let screen = ui.max_rect();
            let scale = size[0] as f32 / screen.width();
            let off = screen.min.to_vec2();
            let to_px = |r: Rect| to_pixels(r.min - off, r.max - off, scale, size);
            let to_pt = |(x, y, w, h): Crop| Rect::from_min_size(pos2(x as f32, y as f32) / scale + off, vec2(w as f32, h as f32) / scale);
            let p = ui.painter().clone();
            let (origin, now, pressed, released) =
                ui.input(|i| (i.pointer.press_origin(), i.pointer.latest_pos(), i.pointer.primary_pressed(), i.pointer.primary_released()));
            let key = |k: Key| ui.input(|i| i.key_pressed(k));
            let (ctrl, shift) = ui.input(|i| (i.modifiers.ctrl, i.modifiers.shift));

            if finishing {
                // Readback frame: only vector marks on transparent; pixelation is applied on the CPU.
                marks.iter().filter(|m| !matches!(m, Mark::Pixelate(..))).for_each(|m| draw(&p, m));
                let (x, y, w, h) = result.unwrap();
                return if marks.iter().any(|m| !matches!(m, Mark::Pixelate(..))) { Step::Capture([x, y, w, h]) } else { Step::Done };
            }
            if key(Key::Escape) && std::mem::take(&mut styling) {
                return Step::Continue; // Esc closes the style panel first
            }
            if key(Key::Escape) && typing.take().is_none() {
                result = None;
                return Step::Done;
            }

            p.image(tex.id(), screen, Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)), Color32::WHITE);
            let dim = Color32::from_black_alpha(110);
            let border = Stroke::new(1.5, Color32::from_rgb(80, 170, 255));

            let Some(mut s) = sel else {
                let under = now.map(|q| pixel_at((q - off).to_vec2(), scale, size));
                if let Some((x, y)) = under.filter(|_| (pick && released) || (key(Key::C) && !ctrl)) {
                    (result, placed, action) = (Some((x, y, 1, 1)), to_pt((x, y, 1, 1)), Action::Color);
                    return Step::Done;
                }
                if origin.is_some() && !pick {
                    start = origin;
                }
                let r = start.zip(now).map(|(a, b)| Rect::from_two_pos(a, b));
                match r {
                    Some(r) => {
                        for b in outside(screen, r) {
                            p.rect_filled(b, 0., dim);
                        }
                        p.rect_stroke(r, 0., border, StrokeKind::Outside);
                    }
                    None => _ = p.rect_filled(screen, 0., dim),
                }
                if let (Some(q), Some(at)) = (now, under) {
                    magnifier(&p, tex, img, screen, q, at);
                }
                if released {
                    start = None; // a stray click just restarts the selection
                    if let Some(crop) = r.and_then(to_px) {
                        placed = to_pt(crop);
                        if instant {
                            result = Some(crop);
                            return Step::Done;
                        }
                        sel = Some(to_pt(crop)); // snap to the pixel grid so marks line up with the export
                    }
                }
                return Step::Continue;
            };

            // Annotating.
            let commit = |typing: &mut Option<(Pos2, String)>, marks: &mut Vec<Mark>, style: Style| {
                if let Some((q, t)) = typing.take().filter(|(_, t)| !t.trim().is_empty()) {
                    marks.push(Mark::Text(q, t, style));
                }
            };
            let (mut undo, mut done, mut redact, mut cancel) = (false, None::<Action>, false, false);
            if let Some((_, text)) = &mut typing {
                for e in ui.input(|i| i.events.clone()) {
                    match e {
                        egui::Event::Text(t) => text.push_str(&t),
                        egui::Event::Key { key: Key::Backspace, pressed: true, .. } => _ = text.pop(),
                        _ => {}
                    }
                }
                if key(Key::Enter) {
                    commit(&mut typing, &mut marks, style);
                }
            } else {
                for (k, t) in [(Key::A, Tool::Arrow), (Key::B, Tool::Box), (Key::N, Tool::Number), (Key::P, Tool::Pixelate), (Key::T, Tool::Text)] {
                    if key(k) && !ctrl {
                        tool = t;
                    }
                }
                if !ctrl {
                    style.apply_keys(key);
                }
                let steps = ui.input(|i| wheel_steps(&i.events, &mut wheel));
                style.size = (style.size as i32 + steps).clamp(0, 2) as u8;
                undo = ctrl && key(Key::Z);
                redact = !ctrl && key(Key::R);
                done = (key(Key::Enter) || (ctrl && key(Key::C))).then_some(Action::Save);
            }
            if pressed {
                commit(&mut typing, &mut marks, style); // clicking anywhere ends the text being typed
            }
            if typing.is_none() && grab.is_none() {
                // Arrows move the selection one pixel; Shift+arrows move its right/bottom edge.
                for (k, d) in [(Key::ArrowLeft, vec2(-1., 0.)), (Key::ArrowRight, vec2(1., 0.)), (Key::ArrowUp, vec2(0., -1.)), (Key::ArrowDown, vec2(0., 1.))] {
                    if key(k) {
                        s = nudge(s, d / scale, shift, screen);
                        sel = Some(s);
                    }
                }
            }

            // Resize by edges/corners, Shift+drag to move. Marks stay put: they belong to the screen content.
            let hover = now.filter(|q| !toolbar.contains(*q)).and_then(|q| if shift && s.contains(q) { Some([true; 4]) } else { grip(s, q) });
            if let Some(e) = grab.map(|g| g.0).or(hover) {
                ui.ctx().set_cursor_icon(cursor_for(e));
            }
            if pressed && drag.is_none() && typing.is_none() && let Some(e) = hover {
                grab = Some((e, s, now.unwrap()));
            }
            if let (Some((e, s0, at)), Some(q)) = (grab, now) {
                s = move_edges(s0, e, q - at, screen);
                if released {
                    s = to_px(s).map(to_pt).unwrap_or(s0); // snap to pixels; a collapsed rect reverts
                    grab = None;
                }
                sel = Some(s);
            }

            let inside = |q: Pos2| s.contains(q) && !toolbar.contains(q);
            if pressed && grab.is_none() && now.is_some_and(inside) {
                let q = now.unwrap();
                if tool == Tool::Number {
                    let n = marks.iter().filter(|m| matches!(m, Mark::Number(..))).count() + 1;
                    marks.push(Mark::Number(q, n, style));
                } else if tool == Tool::Text {
                    typing = Some((q, String::new()));
                } else {
                    drag = Some(q);
                }
            }
            let live = drag.zip(now).map(|(a, b)| (a, s.clamp(b)));
            if released {
                if let Some((a, b)) = live {
                    let r = Rect::from_two_pos(a, b);
                    match tool {
                        Tool::Arrow if (b - a).length() > 4. => marks.push(Mark::Arrow(a, b, style)),
                        Tool::Box if r.width() > 2. && r.height() > 2. => marks.push(Mark::Box(r, style)),
                        Tool::Pixelate => {
                            if let Some(c) = to_px(r) {
                                marks.push(mosaic_mark(ui.ctx(), img, c, to_pt(c)));
                            }
                        }
                        _ => {}
                    }
                }
                drag = None;
            }

            // Mosaics sit on the image, everything else on top of the dim.
            for m in &marks {
                if let Mark::Pixelate(_, r, t) = m {
                    p.image(t.id(), *r, Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)), Color32::WHITE);
                }
            }
            for b in outside(screen, s) {
                p.rect_filled(b, 0., dim);
            }
            marks.iter().filter(|m| !matches!(m, Mark::Pixelate(..))).for_each(|m| draw(&p, m));
            if let Some((a, b)) = live {
                match tool {
                    Tool::Arrow => draw(&p, &Mark::Arrow(a, b, style)),
                    Tool::Box => draw(&p, &Mark::Box(Rect::from_two_pos(a, b), style)),
                    _ => _ = p.rect_stroke(Rect::from_two_pos(a, b), 0., Stroke::new(1., Color32::WHITE), StrokeKind::Inside),
                }
            }
            if let Some((q, t)) = &typing {
                draw(&p, &Mark::Text(*q, format!("{t}|"), style));
            }
            p.rect_stroke(s, 0., border, StrokeKind::Outside);

            let below = s.left_bottom() + vec2(0., 8.);
            let at = if below.y + 40. < screen.bottom() { below } else { s.left_top() - vec2(0., 44.) };
            toolbar = egui::Area::new(egui::Id::unique("loupe-tools"))
                .fixed_pos(at.max(screen.min))
                .order(egui::Order::Foreground)
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).inner_margin(4.).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.;
                            let tools = [
                                (Tool::Arrow, Icon::Arrow, "Arrow (A)"),
                                (Tool::Box, Icon::Box, "Box (B)"),
                                (Tool::Number, Icon::Number, "Numbered step (N)"),
                                (Tool::Pixelate, Icon::Pixelate, "Pixelate (P)"),
                                (Tool::Text, Icon::Text, "Text (T)"),
                            ];
                            for (t, icon, hint) in tools {
                                if icons::button(ui, icon, tool == t, true, hint).clicked() {
                                    tool = t;
                                }
                            }
                            ui.separator();
                            if icons::swatch(ui, style.color, styling, "Colour, size and text style (1-8, [ ])").clicked() {
                                styling = !styling;
                            }
                            ui.separator();
                            redact |= icons::button(ui, Icon::Redact, false, true, "Auto-redact emails, IPs, keys and tokens (R)").clicked();
                            undo |= icons::button(ui, Icon::Undo, false, !marks.is_empty(), "Undo (Ctrl+Z)").clicked();
                            ui.separator();
                            if icons::button(ui, Icon::Ocr, false, true, "Copy text (OCR)").clicked() {
                                done = Some(Action::Ocr);
                            }
                            if icons::button(ui, Icon::Qr, false, true, "Read QR code or barcode").clicked() {
                                done = Some(Action::Qr);
                            }
                            if icons::button(ui, Icon::Pin, false, true, "Pin above windows").clicked() {
                                done = Some(Action::Pin);
                            }
                            if icons::button(ui, Icon::Record, false, true, "Record this region").clicked() {
                                done = Some(Action::Record);
                            }
                            ui.separator();
                            if icons::button(ui, Icon::Save, false, true, "Copy & save (Enter, Ctrl+C)").clicked() {
                                done = Some(Action::Save);
                            }
                            cancel |= icons::button(ui, Icon::Cancel, false, true, "Cancel (Esc)").clicked();
                        })
                    })
                })
                .response
                .rect;
            if styling {
                // Under the toolbar, or over it when the toolbar sits low on the screen.
                let below = toolbar.left_bottom() + vec2(0., 4.);
                let at = if below.y + 110. < screen.bottom() { below } else { toolbar.left_top() - vec2(0., 114.) };
                toolbar = toolbar.union(style_panel(ui.ctx(), at.max(screen.min), &mut style));
            }

            if redact {
                // Blocks the UI for the OCR pass (a few hundred ms); fine for a one-shot action.
                match to_px(s).map(|c| crate::redact::find(img, c)) {
                    Some(Ok(found)) => marks.extend(found.into_iter().map(|c| mosaic_mark(ui.ctx(), img, c, to_pt(c)))),
                    Some(Err(e)) => eprintln!("loupe: redact: {e}"),
                    None => {}
                }
            }
            if undo {
                marks.pop();
            }
            if cancel {
                result = None;
                return Step::Done;
            }
            if let Some(a) = done {
                commit(&mut typing, &mut marks, style);
                result = to_px(s);
                placed = s;
                action = a;
                finishing = true;
                ui.ctx().request_repaint(); // the next frame is the transparent readback
            }
            Step::Continue
        },
    )?;
    if style != saved {
        style.save();
    }
    Ok(result.map(|crop| Selection {
        crop,
        at: placed,
        pixelate: marks.iter().filter_map(|m| if let Mark::Pixelate(c, ..) = m { Some(*c) } else { None }).collect(),
        marks: pixels,
        action,
    }))
}

fn mosaic_mark(ctx: &egui::Context, img: &RgbaImage, c: Crop, at: Rect) -> Mark {
    let (cols, rows, cells) = markup::mosaic(img, c);
    let im = egui::ColorImage::from_rgba_unmultiplied([cols as usize, rows as usize], &cells);
    Mark::Pixelate(c, at, ctx.load_texture("mosaic", im, egui::TextureOptions::NEAREST))
}

/// The style popover: colour swatches, S/M/L, and text font/background. Returns its rect.
fn style_panel(ctx: &egui::Context, at: Pos2, style: &mut Style) -> Rect {
    egui::Area::new(egui::Id::unique("loupe-style"))
        .fixed_pos(at)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).inner_margin(4.).show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(2., 2.);
                ui.horizontal(|ui| {
                    for (i, (c, name)) in PALETTE.into_iter().enumerate() {
                        if icons::swatch(ui, c, style.color == c, &format!("{name} ({})", i + 1)).clicked() {
                            style.color = c;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    for (i, name) in ["Small ([)", "Medium", "Large (])"].into_iter().enumerate() {
                        if icons::button(ui, Icon::Width(i as u8), style.size == i as u8, true, name).clicked() {
                            style.size = i as u8;
                        }
                    }
                    ui.separator();
                    if icons::button(ui, Icon::Sans, !style.mono, true, "Text: sans").clicked() {
                        style.mono = false;
                    }
                    if icons::button(ui, Icon::Mono, style.mono, true, "Text: monospace").clicked() {
                        style.mono = true;
                    }
                    if icons::button(ui, Icon::Label, style.label, true, "Text: filled label (off: outline)").clicked() {
                        style.label = !style.label;
                    }
                    if icons::button(ui, Icon::Bold, style.bold, true, "Text: bold").clicked() {
                        style.bold = !style.bold;
                    }
                    if icons::button(ui, Icon::Italic, style.italic, true, "Text: italic").clicked() {
                        style.italic = !style.italic;
                    }
                });
            })
        })
        .response
        .rect
}

fn draw(p: &egui::Painter, m: &Mark) {
    match *m {
        Mark::Arrow(a, b, st) => {
            let v = b - a;
            let len = v.length();
            if len < 1. {
                return;
            }
            let (d, head) = (v / len, (16. * st.k()).min(len));
            let n = Vec2::new(-d.y, d.x) * head * 0.45;
            let base = b - d * head;
            p.line_segment([a, base + d], Stroke::new(4. * st.k(), st.color));
            p.add(Shape::convex_polygon(vec![b, base + n, base - n], st.color, Stroke::NONE));
        }
        Mark::Box(r, st) => _ = p.rect_stroke(r, 0., Stroke::new(3. * st.k(), st.color), StrokeKind::Inside),
        Mark::Number(c, n, st) => {
            let ink = icons::contrast(st.color);
            p.circle(c, 13. * st.k(), st.color, Stroke::new(1.5, ink));
            p.text(c, Align2::CENTER_CENTER, n.to_string(), FontId::proportional(15. * st.k()), ink);
        }
        Mark::Text(q, ref t, st) => {
            let ink = icons::contrast(st.color);
            if st.label {
                let size = st.galley(p, t, ink).size() + vec2(if st.bold { 0.06 * st.font().size } else { 0. }, 0.);
                let pad = vec2(6., 3.) * st.k();
                p.rect_filled(Rect::from_min_size(q - pad, size + pad * 2.), 4. * st.k(), st.color);
                st.text(p, q, t, ink);
            } else {
                // A contrasting halo keeps the text readable on any background.
                for d in [vec2(-1., 0.), vec2(1., 0.), vec2(0., -1.), vec2(0., 1.)] {
                    st.text(p, q + d, t, ink);
                }
                st.text(p, q, t, st.color);
            }
        }
        Mark::Pixelate(..) => {}
    }
}

/// Which selection edges (left, top, right, bottom) a point grabs; None away from the border.
fn grip(s: Rect, q: Pos2) -> Option<[bool; 4]> {
    const TOL: f32 = 6.;
    if !s.expand(TOL).contains(q) {
        return None;
    }
    let e = [(q.x - s.min.x).abs() < TOL, (q.y - s.min.y).abs() < TOL, (q.x - s.max.x).abs() < TOL, (q.y - s.max.y).abs() < TOL];
    e.contains(&true).then_some(e)
}

/// Shifts the grabbed edges of `s0` by `d`; all four edges means move, kept on `screen`.
fn move_edges(s0: Rect, e: [bool; 4], mut d: Vec2, screen: Rect) -> Rect {
    if e == [true; 4] {
        d.x = d.x.clamp(screen.min.x - s0.min.x, screen.max.x - s0.max.x);
        d.y = d.y.clamp(screen.min.y - s0.min.y, screen.max.y - s0.max.y);
    }
    let mut r = s0;
    if e[0] { r.min.x += d.x }
    if e[1] { r.min.y += d.y }
    if e[2] { r.max.x += d.x }
    if e[3] { r.max.y += d.y }
    Rect::from_two_pos(r.min, r.max).intersect(screen) // dragging past the opposite edge flips instead of inverting
}

fn cursor_for(e: [bool; 4]) -> egui::CursorIcon {
    use egui::CursorIcon as C;
    match e {
        [true, true, true, true] => C::Move,
        [true, true, false, false] | [false, false, true, true] => C::ResizeNwSe,
        [true, false, false, true] | [false, true, true, false] => C::ResizeNeSw,
        [true, false, false, false] | [false, false, true, false] => C::ResizeHorizontal,
        _ => C::ResizeVertical,
    }
}

/// The four bands of `screen` not covered by `s`.
pub fn outside(screen: Rect, s: Rect) -> [Rect; 4] {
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
/// `s` moved by `d`, or with Shift its right/bottom edge moved; unchanged if that would leave the
/// screen or shrink it under 2 pixels (`d` is one pixel).
fn nudge(s: Rect, d: Vec2, resize: bool, screen: Rect) -> Rect {
    let r = if resize { Rect::from_min_max(s.min, s.max + d) } else { s.translate(d) };
    let min = 2. * d.abs().max_elem();
    if screen.contains_rect(r) && r.width() >= min && r.height() >= min { r } else { s }
}

/// The image pixel under a point `v` from the screen's top-left.
fn pixel_at(v: Vec2, scale: f32, [w, h]: [u32; 2]) -> (u32, u32) {
    let px = |v: f32, max: u32| ((v * scale).floor().max(0.) as u32).min(max - 1);
    (px(v.x, w), px(v.y, h))
}

/// Zoomed pixels around image pixel `at` (under the cursor at `q`), the centre one outlined, and its
/// colour and position. Sits below-right of the cursor, flipping away from screen edges.
fn magnifier(p: &egui::Painter, tex: &TextureHandle, img: &RgbaImage, screen: Rect, q: Pos2, (x, y): (u32, u32)) {
    const CELLS: i32 = 15; // odd, so one pixel is the centre
    const CELL: f32 = 9.;
    let side = CELLS as f32 * CELL;
    let (gap, label_h) = (24., 22.);
    let fits_x = q.x + gap + side <= screen.right();
    let fits_y = q.y + gap + side + label_h <= screen.bottom();
    let min = pos2(if fits_x { q.x + gap } else { q.x - gap - side }, if fits_y { q.y + gap } else { q.y - gap - side - label_h });
    let bx = Rect::from_min_size(min, vec2(side, side));
    p.rect_filled(bx, 0., Color32::BLACK);
    // Only the part of the 15×15 window that lies on the image (clamped UVs would smear the edge).
    let (w, h) = (img.width() as i32, img.height() as i32);
    let half = CELLS / 2;
    let (x0, y0) = (x as i32 - half, y as i32 - half);
    let (vx0, vy0, vx1, vy1) = (x0.max(0), y0.max(0), (x0 + CELLS).min(w), (y0 + CELLS).min(h));
    let dst = Rect::from_min_max(min + vec2((vx0 - x0) as f32, (vy0 - y0) as f32) * CELL, min + vec2((vx1 - x0) as f32, (vy1 - y0) as f32) * CELL);
    let uv = Rect::from_min_max(pos2(vx0 as f32 / w as f32, vy0 as f32 / h as f32), pos2(vx1 as f32 / w as f32, vy1 as f32 / h as f32));
    p.image(tex.id(), dst, uv, Color32::WHITE);
    let centre = Rect::from_min_size(min + vec2(half as f32, half as f32) * CELL, vec2(CELL, CELL));
    p.rect_stroke(centre, 0., Stroke::new(1., Color32::BLACK), StrokeKind::Outside);
    p.rect_stroke(centre.expand(1.), 0., Stroke::new(1., Color32::WHITE), StrokeKind::Outside);
    p.rect_stroke(bx, 0., Stroke::new(1., Color32::from_gray(160)), StrokeKind::Outside);
    let [r, g, b, _] = img.get_pixel(x, y).0;
    let label = Rect::from_min_size(bx.left_bottom(), vec2(side, label_h));
    p.rect_filled(label, 0., Color32::from_black_alpha(220));
    p.rect_filled(Rect::from_center_size(label.left_center() + vec2(11., 0.), vec2(12., 12.)), 2., Color32::from_rgb(r, g, b));
    let text = format!("#{r:02x}{g:02x}{b:02x}  {x},{y}");
    p.text(label.left_center() + vec2(22., 0.), Align2::LEFT_CENTER, text, FontId::monospace(12.), Color32::WHITE);
}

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
    fn arrows_nudge_inside_the_screen() {
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(100., 100.));
        let s = Rect::from_min_size(pos2(10., 10.), vec2(20., 20.));
        assert_eq!(nudge(s, vec2(1., 0.), false, screen), s.translate(vec2(1., 0.)));
        assert_eq!(nudge(s, vec2(0., 1.), true, screen), Rect::from_min_size(pos2(10., 10.), vec2(20., 21.)));
        let edge = Rect::from_min_size(pos2(0., 0.), vec2(20., 20.));
        assert_eq!(nudge(edge, vec2(-1., 0.), false, screen), edge); // would leave the screen
        let thin = Rect::from_min_size(pos2(10., 10.), vec2(2., 20.));
        assert_eq!(nudge(thin, vec2(-1., 0.), true, screen), thin); // would drop under 2 px
        assert_eq!(nudge(s, vec2(0.5, 0.), false, screen), s.translate(vec2(0.5, 0.))); // scale 2: half a point
    }

    #[test]
    fn pixel_under_cursor_is_floored_and_clamped() {
        assert_eq!(pixel_at(vec2(10.6, 3.2), 1., [100, 50]), (10, 3));
        assert_eq!(pixel_at(vec2(10.6, 3.2), 2., [100, 50]), (21, 6));
        assert_eq!(pixel_at(vec2(10.5, 3.), 1.25, [100, 50]), (13, 3)); // fractional scale
        assert_eq!(pixel_at(vec2(-4., 999.), 1., [100, 50]), (0, 49));
        assert_eq!(pixel_at(vec2(100., 50.), 1., [100, 50]), (99, 49)); // the far edge is the last pixel
    }

    #[test]
    fn style_round_trips_through_its_state_line() {
        let s = Style { color: Color32::from_rgb(1, 2, 3), size: 2, mono: true, label: false, bold: true, italic: false };
        assert_eq!(Style::from_line(&s.to_line()), Some(s));
        assert_eq!(Style::from_line(&Style::default().to_line()), Some(Style::default()));
        let old = Style { color: Color32::from_rgb(1, 2, 3), size: 1, mono: false, label: true, bold: false, italic: false };
        assert_eq!(Style::from_line("1 2 3 1 0 1"), Some(old)); // a file from before bold/italic
        for bad in ["", "1 2 3", "1 2 3 4 5", "1 2 3 3 0 0", "1 2 3 1 2 0", "300 0 0 1 0 0", "1 2 3 1 0 0 9", "1 2 3 1 0 0 1 2", "a b c d e f"] {
            assert_eq!(Style::from_line(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn wheel_counts_notches_and_accumulates_touchpad_pixels() {
        let ev = |unit, y: f32| egui::Event::MouseWheel {
            unit, delta: vec2(0., y), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: Default::default(),
        };
        let mut acc = 0.;
        assert_eq!(wheel_steps(&[ev(egui::MouseWheelUnit::Line, 1.), ev(egui::MouseWheelUnit::Line, 1.)], &mut acc), 2);
        assert_eq!(wheel_steps(&[ev(egui::MouseWheelUnit::Line, -1.)], &mut acc), -1);
        assert_eq!(wheel_steps(&[ev(egui::MouseWheelUnit::Point, 30.)], &mut acc), 0);
        assert_eq!(wheel_steps(&[ev(egui::MouseWheelUnit::Point, 30.)], &mut acc), 1);
        assert_eq!(wheel_steps(&[], &mut acc), 0);
    }

    #[test]
    fn style_keys_pick_colour_and_size() {
        // The layer maps keysyms to egui keys by name; these are the names the style keys arrive as.
        assert_eq!(Key::from_name("3"), Some(Key::Num3));
        assert_eq!(Key::from_name("["), Some(Key::OpenBracket));
        assert_eq!(Key::from_name("]"), Some(Key::CloseBracket));
        let mut st = Style::default();
        st.apply_keys(|k| k == Key::Num3);
        assert_eq!(st.color, PALETTE[2].0);
        st.apply_keys(|k| k == Key::CloseBracket);
        st.apply_keys(|k| k == Key::CloseBracket);
        assert_eq!(st.size, 2); // capped at L
        for _ in 0..4 {
            st.apply_keys(|k| k == Key::OpenBracket);
        }
        assert_eq!(st.size, 0); // floored at S
        assert!(Style { size: 2, ..st }.font().size > Style { size: 0, ..st }.font().size);
    }

    #[test]
    fn grips_and_edge_moves() {
        let s = Rect::from_min_max(pos2(100., 100.), pos2(200., 150.));
        let screen = Rect::from_min_max(pos2(0., 0.), pos2(300., 300.));
        assert_eq!(grip(s, pos2(150., 125.)), None); // interior
        assert_eq!(grip(s, pos2(50., 50.)), None); // far outside
        assert_eq!(grip(s, pos2(202., 101.)), Some([false, true, true, false])); // top-right corner
        assert_eq!(grip(s, pos2(97., 125.)), Some([true, false, false, false])); // left edge
        // resize right edge; drag left past the left edge flips
        assert_eq!(move_edges(s, [false, false, true, false], vec2(30., 0.), screen), Rect::from_min_max(pos2(100., 100.), pos2(230., 150.)));
        assert_eq!(move_edges(s, [false, false, true, false], vec2(-150., 0.), screen), Rect::from_min_max(pos2(50., 100.), pos2(100., 150.)));
        // move is clamped to the screen
        assert_eq!(move_edges(s, [true; 4], vec2(500., -500.), screen), Rect::from_min_max(pos2(200., 0.), pos2(300., 50.)));
    }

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
