//! Fullscreen freeze-frame. Drag to select; then a toolbar offers markup (arrows, boxes, numbered
//! steps, pixelation, text, auto-redact), pin and record. Enter/Ctrl+C copies and saves, Esc cancels.
//! With `instant`, releasing the drag confirms straight away (capture_on_release, pin/record/ocr modes).
//! Before the drag, M toggles a magnifier at the cursor; C (or a click with `pick`) copies the colour under it.
use crate::icons::{self, Icon};
use crate::layer::{self, Step};
use crate::markup::{self, Crop};
use egui::{pos2, vec2, Align2, Color32, FontId, Key, Pos2, Rect, Shape, Stroke, StrokeKind, TextureHandle, Vec2};
use image::RgbaImage;

pub struct Selection {
    pub crop: Crop,
    /// The same selection in logical points on the output (for placing a pin over it).
    pub at: Rect,
    /// Logical origin (x, y) of the captured output in compositor space.
    pub origin: (i32, i32),
    /// Absolute pixel rects to pixelate or black out (before compositing `marks`).
    pub redact: Vec<(Crop, markup::RedactKind)>,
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
    blackout: bool, // redact: solid black bar instead of pixelation
}

impl Default for Style {
    fn default() -> Self {
        Style { color: PALETTE[0].0, size: 1, mono: false, label: false, bold: false, italic: false, blackout: false }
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

    /// `r g b size mono label bold italic blackout`, as kept in the state file.
    fn to_line(self) -> String {
        let [r, g, b, _] = self.color.to_array();
        let flags = [self.mono, self.label, self.bold, self.italic, self.blackout].map(|f| if f { " 1" } else { " 0" }).concat();
        format!("{r} {g} {b} {}{flags}\n", self.size)
    }

    fn from_line(l: &str) -> Option<Style> {
        let v: Vec<u8> = l.split_whitespace().map(|x| x.parse().ok()).collect::<Option<_>>()?;
        let (&[r, g, b, size], flags) = (v.get(..4)?.try_into().ok()?, &v[4..]);
        // Older files lack bold/italic and/or blackout.
        let [mono, label, bold, italic, blackout] = match *flags {
            [m, l] => [m, l, 0, 0, 0],
            [m, l, b, i] => [m, l, b, i, 0],
            [m, l, b, i, k] => [m, l, b, i, k],
            _ => return None,
        };
        let ok = size < 3 && [mono, label, bold, italic, blackout].iter().all(|&f| f < 2);
        ok.then(|| Style {
            color: Color32::from_rgb(r, g, b),
            size,
            mono: mono == 1,
            label: label == 1,
            bold: bold == 1,
            italic: italic == 1,
            blackout: blackout == 1,
        })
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
pub fn wheel_steps(events: &[egui::Event], acc: &mut f32) -> i32 {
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
    Line,
    Box,
    Ellipse,
    Pen,
    Highlight,
    Number,
    Pixelate,
    Text,
    Move, // pick a mark: drag to move, Delete to remove, style changes apply to it
}

#[derive(Clone)]
enum Mark {
    Arrow(Pos2, Pos2, Style),
    Line(Pos2, Pos2, Style),
    Box(Rect, Style),
    Ellipse(Rect, Style),
    Pen(Vec<Pos2>, Style),
    Highlight(Vec<Pos2>, Style),
    Number(Pos2, usize, Style),
    Redact(Crop, Rect, markup::RedactKind, Option<TextureHandle>), // pixel rect, points rect, kind, mosaic preview
    Text(Pos2, String, Style),
}

impl Mark {
    fn style(&self) -> Option<Style> {
        match self {
            Mark::Arrow(.., st) | Mark::Line(.., st) | Mark::Box(_, st) | Mark::Ellipse(_, st) => Some(*st),
            Mark::Pen(_, st) | Mark::Highlight(_, st) | Mark::Number(.., st) | Mark::Text(.., st) => Some(*st),
            Mark::Redact(..) => None,
        }
    }

    fn set_style(&mut self, s: Style) {
        match self {
            Mark::Arrow(.., st) | Mark::Line(.., st) | Mark::Box(_, st) | Mark::Ellipse(_, st) => *st = s,
            Mark::Pen(_, st) | Mark::Highlight(_, st) | Mark::Number(.., st) | Mark::Text(.., st) => *st = s,
            Mark::Redact(..) => {}
        }
    }

    fn translate(&mut self, d: Vec2) {
        match self {
            Mark::Arrow(a, b, _) | Mark::Line(a, b, _) => (*a, *b) = (*a + d, *b + d),
            Mark::Box(r, _) | Mark::Ellipse(r, _) | Mark::Redact(_, r, _, _) => *r = r.translate(d),
            Mark::Pen(pts, _) | Mark::Highlight(pts, _) => pts.iter_mut().for_each(|q| *q += d),
            Mark::Number(q, ..) | Mark::Text(q, ..) => *q += d,
        }
    }

    /// Where the mark's ink is, for the Move tool's outline.
    fn bounds(&self, p: &egui::Painter) -> Rect {
        match self {
            Mark::Arrow(a, b, st) | Mark::Line(a, b, st) => Rect::from_two_pos(*a, *b).expand(8. * st.k()),
            Mark::Box(r, _) | Mark::Ellipse(r, _) | Mark::Redact(_, r, _, _) => *r,
            Mark::Pen(pts, st) | Mark::Highlight(pts, st) => Rect::from_points(pts).expand(stroke_width(self, *st) / 2.),
            Mark::Number(c, _, st) => Rect::from_center_size(*c, Vec2::splat(26. * st.k())),
            Mark::Text(q, t, st) => {
                let pad = if st.label { vec2(6., 3.) * st.k() } else { vec2(1., 1.) };
                Rect::from_min_size(*q, st.galley(p, t, Color32::WHITE).size()).expand2(pad)
            }
        }
    }

    /// Whether `q` is on the mark (near its lines; anywhere on filled ones).
    fn hit(&self, p: &egui::Painter, q: Pos2) -> bool {
        const TOL: f32 = 6.;
        let near = |pts: &[Pos2], w: f32| match pts {
            [one] => (q - *one).length() <= TOL + w / 2.,
            _ => pts.windows(2).any(|s| seg_dist(q, s[0], s[1]) <= TOL + w / 2.),
        };
        match self {
            Mark::Arrow(a, b, st) | Mark::Line(a, b, st) => near(&[*a, *b], 4. * st.k()),
            Mark::Box(r, st) => r.expand(TOL).contains(q) && !r.shrink(TOL + 3. * st.k()).contains(q),
            Mark::Ellipse(r, st) => {
                let rad = (r.size() / 2.).max(Vec2::splat(1.));
                let d = ((q - r.center()) / rad).length(); // 1 on the ellipse
                (d - 1.).abs() * rad.min_elem() <= TOL + 1.5 * st.k()
            }
            Mark::Pen(pts, st) | Mark::Highlight(pts, st) => near(pts, stroke_width(self, *st)),
            _ => self.bounds(p).expand(TOL).contains(q),
        }
    }
}

fn stroke_width(m: &Mark, st: Style) -> f32 {
    if matches!(m, Mark::Highlight(..)) { 16. * st.k() } else { 3. * st.k() }
}

/// Distance from `q` to the segment `a`-`b`.
fn seg_dist(q: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let t = if ab.length_sq() > 0. { ((q - a).dot(ab) / ab.length_sq()).clamp(0., 1.) } else { 0. };
    (q - (a + ab * t)).length()
}

/// The marks, with undo/redo: every change goes through `edit`, which snapshots the list first.
#[derive(Default)]
struct Marks {
    list: Vec<Mark>,
    undo: Vec<Vec<Mark>>,
    redo: Vec<Vec<Mark>>,
}

impl Marks {
    fn edit(&mut self) -> &mut Vec<Mark> {
        self.undo.push(self.list.clone());
        self.redo.clear();
        &mut self.list
    }

    fn undo(&mut self) {
        if let Some(prev) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.list, prev));
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.list, next));
        }
    }
}

struct Overlay<'a> {
    img: &'a RgbaImage,
    size: [u32; 2],
    instant: bool,
    pick: bool,
    ocr_langs: Option<String>,
    start: Option<Pos2>, // egui clears press_origin on the release frame, so keep our own
    sel: Option<Rect>,   // annotate: the confirmed selection, in points
    tool: Tool,
    marks: Marks,
    drag: Option<Pos2>,
    toolbar: Rect,
    stroke: Vec<Pos2>,                     // pen/highlighter points being drawn
    picked: Option<usize>,                 // Move tool: selected mark index
    moving: Option<(usize, Pos2, bool)>,   // Move tool: mark, last pos, moved yet
    finishing: bool,
    result: Option<Crop>,
    placed: Rect,
    action: Action,
    typing: Option<(Pos2, String)>,        // text mark being typed; owns the keyboard
    grab: Option<([bool; 4], Rect, Pos2)>, // selection edges being dragged, start rect, start pos
    saved: Style,
    style: Style,
    styling: bool, // style panel is open
    wheel: f32,    // touchpad scroll not yet worth a whole size step
    zoom: bool,    // magnifier: off by default (M toggles), on for the colour picker
    notice: Option<(String, std::time::Instant)>,
}

impl<'a> Overlay<'a> {
    fn new(img: &'a RgbaImage, instant: bool, pick: bool, ocr_langs: Option<String>, saved: Style) -> Self {
        Overlay {
            img,
            size: [img.width(), img.height()],
            instant,
            pick,
            ocr_langs,
            start: None,
            sel: None,
            tool: Tool::Arrow,
            marks: Marks::default(),
            drag: None,
            toolbar: Rect::NOTHING,
            stroke: Vec::new(),
            picked: None,
            moving: None,
            finishing: false,
            result: None,
            placed: Rect::NOTHING,
            action: Action::Save,
            typing: None,
            grab: None,
            saved,
            style: saved,
            styling: false,
            wheel: 0.,
            zoom: pick,
            notice: None,
        }
    }

    fn set_notice(&mut self, msg: impl Into<String>) {
        self.notice = Some((msg.into(), std::time::Instant::now()));
    }

    fn sync_redact(&mut self, ctx: &egui::Context, scale: f32, off: Vec2) {
        if let Some((i, _, true)) = self.moving
            && let Some(Mark::Redact(_, r, kind, _)) = self.marks.list.get(i).cloned()
            && let Some(c) = to_pixels(r.min - off, r.max - off, scale, self.size)
        {
            let at = Rect::from_min_size(pos2(c.0 as f32, c.1 as f32) / scale + off, vec2(c.2 as f32, c.3 as f32) / scale);
            self.marks.list[i] = redact_mark(ctx, self.img, c, at, kind);
        }
    }

    fn frame(&mut self, ui: &mut egui::Ui, tex: &TextureHandle) -> Step {
        let screen = ui.max_rect();
        let scale = self.size[0] as f32 / screen.width();
        let off = screen.min.to_vec2();
        let size = self.size;
        let to_px = |r: Rect| to_pixels(r.min - off, r.max - off, scale, size);
        let to_pt = |(x, y, w, h): Crop| Rect::from_min_size(pos2(x as f32, y as f32) / scale + off, vec2(w as f32, h as f32) / scale);
        let p = ui.painter().clone();
        let (origin, now, pressed, released) =
            ui.input(|i| (i.pointer.press_origin(), i.pointer.latest_pos(), i.pointer.primary_pressed(), i.pointer.primary_released()));
        let key = |k: Key| ui.input(|i| i.key_pressed(k));
        let (ctrl, shift) = ui.input(|i| (i.modifiers.ctrl, i.modifiers.shift));

        if self.finishing {
            // Readback frame: only vector marks on transparent; redaction is applied on the CPU.
            self.marks.list.iter().filter(|m| !matches!(m, Mark::Redact(..))).for_each(|m| draw(&p, m));
            let Some((x, y, w, h)) = self.result else { return Step::Done };
            return if self.marks.list.iter().any(|m| !matches!(m, Mark::Redact(..))) { Step::Capture([x, y, w, h]) } else { Step::Done };
        }
        // Esc closes the style panel, drops the picked mark, or discards typing — while still painting this frame.
        if key(Key::Escape) && !std::mem::take(&mut self.styling) && self.picked.take().is_none() && self.typing.take().is_none() {
            self.result = None;
            return Step::Done;
        }

        p.image(tex.id(), screen, Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)), Color32::WHITE);
        let dim = Color32::from_black_alpha(110);
        let border = Stroke::new(1.5, Color32::from_rgb(80, 170, 255));

        let Some(mut s) = self.sel else {
            let under = now.map(|q| pixel_at((q - off).to_vec2(), scale, size));
            if let Some((x, y)) = under.filter(|_| (self.pick && released) || (key(Key::C) && !ctrl)) {
                (self.result, self.placed, self.action) = (Some((x, y, 1, 1)), to_pt((x, y, 1, 1)), Action::Color);
                return Step::Done;
            }
            if origin.is_some() && !self.pick {
                self.start = origin;
            }
            let r = self.start.zip(now).map(|(a, b)| Rect::from_two_pos(a, b));
            match r {
                Some(r) => {
                    for b in outside(screen, r) {
                        p.rect_filled(b, 0., dim);
                    }
                    p.rect_stroke(r, 0., border, StrokeKind::Outside);
                    if let Some((_, _, cw, ch)) = to_px(r) {
                        draw_size_badge(&p, screen, r, (cw, ch));
                    }
                }
                None => _ = p.rect_filled(screen, 0., dim),
            }
            self.zoom ^= key(Key::M);
            if let (true, Some(q), Some(at)) = (self.zoom, now, under) {
                magnifier(&p, tex, self.img, screen, q, at);
            }
            if released {
                self.start = None; // a stray click just restarts the selection
                if let Some(crop) = r.and_then(to_px) {
                    self.placed = to_pt(crop);
                    if self.instant {
                        self.result = Some(crop);
                        return Step::Done;
                    }
                    self.sel = Some(to_pt(crop)); // snap to the pixel grid so marks line up with the export
                }
            }
            return Step::Continue;
        };

        // Annotating.
        let commit = |typing: &mut Option<(Pos2, String)>, marks: &mut Marks, style: Style| {
            if let Some((q, t)) = typing.take().filter(|(_, t)| !t.trim().is_empty()) {
                marks.edit().push(Mark::Text(q, t, style));
            }
        };
        let (mut undo, mut redo, mut done, mut redact, mut cancel) = (false, false, None::<Action>, false, false);
        if let Some((_, text)) = &mut self.typing {
            for e in ui.input(|i| i.events.clone()) {
                match e {
                    egui::Event::Text(t) if !ctrl => text.push_str(&t),
                    egui::Event::Key { key: Key::Backspace, pressed: true, .. } => _ = text.pop(),
                    _ => {}
                }
            }
            if ctrl && key(Key::V) && let Some(clip) = crate::paste_text() {
                text.extend(clip.chars().filter(|&c| c == '\n' || c == '\t' || !c.is_control()));
            }
            if key(Key::Enter) {
                if shift {
                    text.push('\n');
                } else {
                    commit(&mut self.typing, &mut self.marks, self.style);
                }
            }
        } else {
            for (k, t) in TOOLS.map(|(t, _, _, k)| (k, t)) {
                if key(k) && !ctrl {
                    self.tool = t;
                }
            }
            if !ctrl && key(Key::M) {
                self.zoom = !self.zoom;
            }
            if let Some(i) = self.picked.filter(|_| key(Key::Delete) || key(Key::Backspace)) {
                self.marks.edit().remove(i);
                self.picked = None;
            }
            if !ctrl {
                self.style.apply_keys(key);
            }
            let steps = ui.input(|i| wheel_steps(&i.events, &mut self.wheel));
            self.style.size = (self.style.size as i32 + steps).clamp(0, 2) as u8;
            undo = ctrl && !shift && key(Key::Z);
            redo = ctrl && ((shift && key(Key::Z)) || key(Key::Y));
            redact = !ctrl && key(Key::R);
            done = (key(Key::Enter) || (ctrl && key(Key::C))).then_some(Action::Save);
        }
        if pressed {
            commit(&mut self.typing, &mut self.marks, self.style); // clicking anywhere ends the text being typed
        }
        if self.typing.is_none() && self.grab.is_none() {
            // Arrows move the selection one pixel; Shift+arrows move its right/bottom edge.
            for (k, d) in [(Key::ArrowLeft, vec2(-1., 0.)), (Key::ArrowRight, vec2(1., 0.)), (Key::ArrowUp, vec2(0., -1.)), (Key::ArrowDown, vec2(0., 1.))] {
                if key(k) {
                    s = nudge(s, d / scale, shift, screen);
                    self.sel = Some(s);
                }
            }
        }

        // Resize by edges/corners, Shift+drag to move. Marks stay put: they belong to the screen content.
        let hover = now.filter(|q| self.drag.is_none() && !self.toolbar.contains(*q)).and_then(|q| if shift && s.contains(q) { Some([true; 4]) } else { grip(s, q) });
        if let Some(e) = self.grab.map(|g| g.0).or(hover) {
            ui.ctx().set_cursor_icon(cursor_for(e));
        }
        if pressed && self.drag.is_none() && self.typing.is_none() && let Some(e) = hover {
            self.grab = Some((e, s, now.unwrap()));
        }
        if let (Some((e, s0, at)), Some(q)) = (self.grab, now) {
            s = move_edges(s0, e, q - at, screen);
            if released {
                s = to_px(s).map(to_pt).unwrap_or(s0); // snap to pixels; a collapsed rect reverts
                self.grab = None;
            }
            self.sel = Some(s);
        }

        let inside = |q: Pos2| s.contains(q) && !self.toolbar.contains(q);
        if self.tool != Tool::Move {
            self.picked = None;
        }
        let over = |q: Pos2| self.marks.list.iter().rposition(|m| m.hit(&p, q)); // topmost first
        if self.tool == Tool::Move && self.grab.is_none() && now.and_then(over).is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
        }
        if pressed && self.grab.is_none() && now.is_some_and(inside) {
            let q = now.unwrap();
            match self.tool {
                Tool::Number => {
                    let n = next_number(&self.marks.list);
                    self.marks.edit().push(Mark::Number(q, n, self.style));
                }
                Tool::Text => self.typing = Some((q, String::new())),
                Tool::Move => {
                    self.picked = over(q);
                    self.moving = self.picked.map(|i| (i, q, false));
                    if let Some(m) = self.picked.and_then(|i| self.marks.list.get(i)) {
                        match m {
                            Mark::Redact(_, _, kind, _) => self.style.blackout = *kind == markup::RedactKind::Blackout,
                            _ => {
                                if let Some(st) = m.style() {
                                    self.style = Style { blackout: self.style.blackout, ..st }; // preserve redaction mode
                                }
                            }
                        }
                    }
                }
                _ => {
                    self.drag = Some(q);
                    self.stroke = vec![q];
                }
            }
        }
        if let (Some((i, last, moved)), Some(q)) = (self.moving, now) {
            let raw = s.clamp(q) - last;
            let d = match self.marks.list[i] {
                Mark::Redact(_, r, _, _) => clamp_translate(r, raw, screen),
                _ => raw,
            };
            if d != Vec2::ZERO {
                if !moved {
                    self.marks.edit(); // one undo step per drag
                }
                self.marks.list[i].translate(d);
                self.moving = Some((i, last + d, true));
            }
        }
        let live = self.drag.zip(now).map(|(a, b)| (a, if shift { constrain_end(self.tool, a, b, s) } else { s.clamp(b) }));
        if let (Some((_, b)), Tool::Pen | Tool::Highlight) = (live, self.tool)
            && self.stroke.last().is_none_or(|l| (b - *l).length() >= 1.5)
        {
            self.stroke.push(b);
        }
        if released {
            if let Some((a, b)) = live {
                let r = Rect::from_two_pos(a, b);
                let path = std::mem::take(&mut self.stroke);
                match self.tool {
                    Tool::Arrow if (b - a).length() > 4. => self.marks.edit().push(Mark::Arrow(a, b, self.style)),
                    Tool::Line if (b - a).length() > 4. => self.marks.edit().push(Mark::Line(a, b, self.style)),
                    Tool::Box if r.width() > 2. && r.height() > 2. => self.marks.edit().push(Mark::Box(r, self.style)),
                    Tool::Ellipse if r.width() > 2. && r.height() > 2. => self.marks.edit().push(Mark::Ellipse(r, self.style)),
                    Tool::Pen => self.marks.edit().push(Mark::Pen(path, self.style)),
                    Tool::Highlight => self.marks.edit().push(Mark::Highlight(path, self.style)),
                    Tool::Pixelate => {
                        if let Some(c) = to_px(r) {
                            let kind = self.redact_kind();
                            self.marks.edit().push(redact_mark(ui.ctx(), self.img, c, to_pt(c), kind));
                        }
                    }
                    _ => {}
                }
            }
            self.sync_redact(ui.ctx(), scale, off);
            self.drag = None;
            self.moving = None;
        }

        // Redactions sit on the image, everything else on top of the dim.
        for m in &self.marks.list {
            if let Mark::Redact(_, r, kind, tex) = m {
                match (kind, tex) {
                    (markup::RedactKind::Blackout, _) => _ = p.rect_filled(*r, 0., Color32::BLACK),
                    (markup::RedactKind::Pixelate, Some(t)) => {
                        p.image(t.id(), *r, Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)), Color32::WHITE);
                    }
                    (markup::RedactKind::Pixelate, None) => {}
                }
            }
        }
        for b in outside(screen, s) {
            p.rect_filled(b, 0., dim);
        }
        self.marks.list.iter().filter(|m| !matches!(m, Mark::Redact(..))).for_each(|m| draw(&p, m));
        if let Some((a, b)) = live {
            match self.tool {
                Tool::Arrow => draw(&p, &Mark::Arrow(a, b, self.style)),
                Tool::Line => draw(&p, &Mark::Line(a, b, self.style)),
                Tool::Box => draw(&p, &Mark::Box(Rect::from_two_pos(a, b), self.style)),
                Tool::Ellipse => draw(&p, &Mark::Ellipse(Rect::from_two_pos(a, b), self.style)),
                Tool::Pen => draw(&p, &Mark::Pen(self.stroke.clone(), self.style)),
                Tool::Highlight => draw(&p, &Mark::Highlight(self.stroke.clone(), self.style)),
                _ => {
                    let r = Rect::from_two_pos(a, b);
                    if self.style.blackout {
                        p.rect_filled(r, 0., Color32::from_black_alpha(180));
                    }
                    p.rect_stroke(r, 0., Stroke::new(1., Color32::WHITE), StrokeKind::Inside);
                }
            }
        }
        if let Some(m) = self.picked.and_then(|i| self.marks.list.get(i)) {
            let r = m.bounds(&p).expand(4.);
            p.rect_stroke(r, 2., Stroke::new(1., Color32::BLACK), StrokeKind::Outside);
            p.rect_stroke(r, 2., Stroke::new(1., Color32::WHITE), StrokeKind::Inside);
        }
        if let Some((q, t)) = &self.typing {
            draw(&p, &Mark::Text(*q, format!("{t}|"), self.style));
        }
        p.rect_stroke(s, 0., border, StrokeKind::Outside);
        if let Some((_, _, cw, ch)) = to_px(s) {
            draw_size_badge(&p, screen, s, (cw, ch));
        }
        if self.zoom && let Some(q) = now.filter(|q| self.grab.is_some() || !self.toolbar.contains(*q)) {
            let at = pixel_at((q - off).to_vec2(), scale, size);
            magnifier(&p, tex, self.img, screen, q, at);
        }

        let below = s.left_bottom() + vec2(0., 8.);
        let at = if below.y + 40. < screen.bottom() { below } else { s.left_top() - vec2(0., 44.) };
        let at = pos2(at.x.min(screen.right() - self.toolbar.width()), at.y); // last frame's width keeps it on screen
        self.toolbar = egui::Area::new(egui::Id::unique("loupe-tools"))
            .fixed_pos(at.max(screen.min))
            .constrain(false)
            .order(egui::Order::Foreground)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).inner_margin(4.).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.;
                        for (t, icon, hint, _) in TOOLS {
                            if icons::button(ui, icon, self.tool == t, true, hint).clicked() {
                                self.tool = t;
                            }
                        }
                        ui.separator();
                        if icons::swatch(ui, self.style.color, self.styling, "Colour, size, text and redact style (1-8, [ ])").clicked() {
                            self.styling = !self.styling;
                        }
                        ui.separator();
                        redact |= icons::button(ui, Icon::Redact, false, true, "Auto-redact emails, IPs, keys and tokens (R)").clicked();
                        undo |= icons::button(ui, Icon::Undo, false, !self.marks.undo.is_empty(), "Undo (Ctrl+Z)").clicked();
                        redo |= icons::button(ui, Icon::Redo, false, !self.marks.redo.is_empty(), "Redo (Ctrl+Shift+Z, Ctrl+Y)").clicked();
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
        if self.styling {
            // Under the toolbar, or over it when the toolbar sits low on the screen.
            let below = self.toolbar.left_bottom() + vec2(0., 4.);
            let at = if below.y + 110. < screen.bottom() { below } else { self.toolbar.left_top() - vec2(0., 114.) };
            self.toolbar = self.toolbar.union(style_panel(ui.ctx(), at.max(screen.min), &mut self.style));
        }
        // Label strip for the hovered button, on the side away from the selection.
        let up = self.toolbar.top() < s.top() || self.toolbar.bottom() + 34. > screen.bottom();
        self.toolbar = self.toolbar.union(icons::dock(ui.ctx(), self.toolbar, up));

        if let Some((msg, since)) = &self.notice {
            let left = std::time::Duration::from_millis(2500).saturating_sub(since.elapsed());
            if left.is_zero() {
                self.notice = None;
            } else {
                draw_notice(&p, screen, msg);
                ui.ctx().request_repaint_after(left);
            }
        }

        if redact {
            // Blocks the UI for the OCR pass (a few hundred ms); fine for a one-shot action.
            match to_px(s).map(|c| crate::redact::find(self.img, c, self.ocr_langs.as_deref())) {
                Some(Ok(found)) if !found.is_empty() => {
                    let count = found.len();
                    let kind = self.redact_kind();
                    self.marks.edit().extend(found.into_iter().map(|c| redact_mark(ui.ctx(), self.img, c, to_pt(c), kind)));
                    let noun = if count == 1 { "item" } else { "items" };
                    self.set_notice(format!("Redacted {count} {noun}"));
                }
                Some(Ok(_)) => self.set_notice("Nothing sensitive found"),
                Some(Err(e)) => {
                    eprintln!("loupe: redact: {e}");
                    self.set_notice(format!("Redact failed: {e}"));
                }
                None => {}
            }
        }
        if let Some(i) = self.picked {
            let wanted = self.redact_kind();
            match self.marks.list.get(i) {
                Some(Mark::Redact(c, r, kind, _)) if *kind != wanted => {
                    let (c, r) = (*c, *r);
                    self.marks.edit()[i] = redact_mark(ui.ctx(), self.img, c, r, wanted);
                }
                Some(m) if m.style().is_some_and(|st| Style { blackout: false, ..st } != Style { blackout: false, ..self.style }) => {
                    let st = Style { blackout: false, ..self.style };
                    self.marks.edit()[i].set_style(st);
                }
                _ => {}
            }
        }
        if undo || redo {
            if undo { self.marks.undo() } else { self.marks.redo() }
            self.picked = None; // its index may be gone
        }
        if cancel {
            self.result = None;
            return Step::Done;
        }
        if let Some(a) = done {
            commit(&mut self.typing, &mut self.marks, self.style);
            self.sync_redact(ui.ctx(), scale, off);
            if let Some(crop) = to_px(s) {
                self.result = Some(crop);
                self.placed = s;
                self.action = a;
                let has_vectors = a != Action::Record && self.marks.list.iter().any(|m| !matches!(m, Mark::Redact(..)));
                if !has_vectors {
                    return Step::Done;
                }
                self.finishing = true;
                ui.ctx().request_repaint(); // the next frame is the transparent readback
            }
        }
        Step::Continue
    }

    fn redact_kind(&self) -> markup::RedactKind {
        if self.style.blackout { markup::RedactKind::Blackout } else { markup::RedactKind::Pixelate }
    }

    fn into_selection(self, pixels: Option<Vec<u8>>, origin: (i32, i32)) -> Option<Selection> {
        if self.style != self.saved {
            self.style.save();
        }
        self.result.map(|crop| Selection {
            crop,
            at: self.placed,
            origin,
            redact: self.marks.list.iter().filter_map(|m| if let Mark::Redact(c, _, kind, _) = m { Some((*c, *kind)) } else { None }).collect(),
            marks: pixels,
            action: self.action,
        })
    }
}

pub fn select(gfx: &mut layer::Gfx, img: &RgbaImage, instant: bool, pick: bool, ocr_langs: Option<&str>) -> Result<Option<Selection>, Box<dyn std::error::Error>> {
    let size = [img.width(), img.height()];
    let image = egui::ColorImage::from_rgba_unmultiplied([size[0] as usize, size[1] as usize], img.as_raw());
    let mut ov = Overlay::new(img, instant, pick, ocr_langs.map(str::to_owned), Style::load());
    let pixels = gfx.run(
        layer::Size::Px(size),
        layer::Place::Fullscreen,
        |ctx| ctx.load_texture("shot", image, egui::TextureOptions::NEAREST),
        |ui, tex| ov.frame(ui, tex),
    )?;
    let origin = gfx.last_output_origin();
    Ok(ov.into_selection(pixels, origin))
}

fn redact_mark(ctx: &egui::Context, img: &RgbaImage, c: Crop, at: Rect, kind: markup::RedactKind) -> Mark {
    let tex = (kind == markup::RedactKind::Pixelate).then(|| {
        let (cols, rows, cells) = markup::mosaic(img, c);
        let im = egui::ColorImage::from_rgba_unmultiplied([cols as usize, rows as usize], &cells);
        ctx.load_texture("mosaic", im, egui::TextureOptions::NEAREST)
    });
    Mark::Redact(c, at, kind, tex)
}

/// The style popover: colour swatches, S/M/L, text font/style, and redaction mode. Returns its rect.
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
                    ui.separator();
                    if icons::button(ui, Icon::Blackout, style.blackout, true, "Redact: solid blackout (off: pixelate)").clicked() {
                        style.blackout = !style.blackout;
                    }
                });
            })
        })
        .response
        .rect
}

/// Constrains drag endpoint `b` relative to `a` when Shift is held: 45° for lines/arrows, 1:1 for boxes/ellipses/redacts.
fn constrain_end(tool: Tool, a: Pos2, b: Pos2, bounds: Rect) -> Pos2 {
    match tool {
        Tool::Arrow | Tool::Line => {
            let v = b - a;
            let len = v.length();
            if len < 1e-3 {
                return bounds.clamp(b);
            }
            let step = std::f32::consts::FRAC_PI_4;
            let angle = (v.y.atan2(v.x) / step).round() * step;
            let dir = vec2(angle.cos(), angle.sin());
            let mut t = len;
            if dir.x > 1e-6 { t = t.min((bounds.max.x - a.x) / dir.x); }
            if dir.x < -1e-6 { t = t.min((bounds.min.x - a.x) / dir.x); }
            if dir.y > 1e-6 { t = t.min((bounds.max.y - a.y) / dir.y); }
            if dir.y < -1e-6 { t = t.min((bounds.min.y - a.y) / dir.y); }
            bounds.clamp(a + dir * t.max(0.))
        }
        Tool::Box | Tool::Ellipse | Tool::Pixelate => {
            let d = b - a;
            let sx = if d.x < 0. { -1. } else { 1. };
            let sy = if d.y < 0. { -1. } else { 1. };
            let max_x = if sx > 0. { bounds.max.x - a.x } else { a.x - bounds.min.x };
            let max_y = if sy > 0. { bounds.max.y - a.y } else { a.y - bounds.min.y };
            let side = d.x.abs().max(d.y.abs()).min(max_x.max(0.)).min(max_y.max(0.));
            pos2(a.x + sx * side, a.y + sy * side)
        }
        _ => bounds.clamp(b),
    }
}

/// Compact `W × H` pixel badge near the top-left of `r`.
fn draw_size_badge(p: &egui::Painter, screen: Rect, r: Rect, (w, h): (u32, u32)) {
    let galley = p.layout_no_wrap(format!("{w} × {h}"), FontId::monospace(12.), Color32::WHITE);
    let pad = vec2(6., 3.);
    let sz = galley.size() + pad * 2.;
    let x = r.min.x.clamp(screen.min.x + 2., (screen.max.x - sz.x - 2.).max(screen.min.x + 2.));
    let y = if r.min.y - sz.y - 4. >= screen.min.y { r.min.y - sz.y - 4. } else { r.min.y + 4. };
    let bx = Rect::from_min_size(pos2(x, y), sz);
    p.rect_filled(bx, 3., Color32::from_black_alpha(200));
    p.galley(bx.min + pad, galley, Color32::WHITE);
}

/// Transient status pill centered near the top of the screen.
fn draw_notice(p: &egui::Painter, screen: Rect, msg: &str) {
    let galley = p.layout_no_wrap(msg.to_owned(), FontId::proportional(13.), Color32::WHITE);
    let pad = vec2(12., 6.);
    let sz = galley.size() + pad * 2.;
    let bx = Rect::from_center_size(pos2(screen.center().x, screen.min.y + sz.y / 2. + 14.), sz);
    p.rect_filled(bx, 6., Color32::from_black_alpha(220));
    p.rect_stroke(bx, 6., Stroke::new(1., Color32::from_gray(90)), StrokeKind::Inside);
    p.galley(bx.min + pad, galley, Color32::WHITE);
}

/// The markup tools in toolbar order: tool, icon, hint, key.
const TOOLS: [(Tool, Icon, &str, Key); 10] = [
    (Tool::Arrow, Icon::Arrow, "Arrow (A)", Key::A),
    (Tool::Line, Icon::Line, "Line (L)", Key::L),
    (Tool::Box, Icon::Box, "Box (B)", Key::B),
    (Tool::Ellipse, Icon::Ellipse, "Ellipse (E)", Key::E),
    (Tool::Pen, Icon::Pen, "Pen (D)", Key::D),
    (Tool::Highlight, Icon::Highlight, "Highlighter (H)", Key::H),
    (Tool::Number, Icon::Number, "Numbered step (N)", Key::N),
    (Tool::Pixelate, Icon::Pixelate, "Redact / pixelate (P)", Key::P),
    (Tool::Text, Icon::Text, "Text (T)", Key::T),
    (Tool::Move, Icon::Move, "Move, restyle or delete a mark (V, Delete)", Key::V),
];

fn draw(p: &egui::Painter, m: &Mark) {
    match *m {
        Mark::Line(a, b, st) => _ = p.line_segment([a, b], Stroke::new(4. * st.k(), st.color)),
        Mark::Ellipse(r, st) => _ = p.add(Shape::ellipse_stroke(r.center(), r.size() / 2., Stroke::new(3. * st.k(), st.color))),
        Mark::Pen(ref pts, st) => _ = p.add(Shape::line(pts.clone(), Stroke::new(stroke_width(m, st), st.color))),
        Mark::Highlight(ref pts, st) => {
            let [r, g, b, _] = st.color.to_array();
            p.add(Shape::line(pts.clone(), Stroke::new(stroke_width(m, st), Color32::from_rgba_unmultiplied(r, g, b, 90))));
        }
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
        Mark::Redact(..) => {}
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

fn next_number(marks: &[Mark]) -> usize {
    marks.iter().filter_map(|m| if let Mark::Number(_, n, _) = m { Some(*n) } else { None }).max().unwrap_or(0) + 1
}

/// Clamps translation `d` so `r.translate(d)` stays inside `bounds` (when `r` fits inside `bounds`).
fn clamp_translate(r: Rect, d: Vec2, bounds: Rect) -> Vec2 {
    vec2(
        d.x.clamp((bounds.min.x - r.min.x).min(0.), (bounds.max.x - r.max.x).max(0.)),
        d.y.clamp((bounds.min.y - r.min.y).min(0.), (bounds.max.y - r.max.y).max(0.)),
    )
}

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
    fn next_number_never_collides_after_delete() {
        let st = Style::default();
        let marks = vec![Mark::Number(pos2(0., 0.), 1, st), Mark::Number(pos2(10., 0.), 3, st)];
        assert_eq!(next_number(&[]), 1);
        assert_eq!(next_number(&marks), 4);
    }

    #[test]
    fn clamp_translate_keeps_rect_on_screen() {
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(100., 80.));
        let r = Rect::from_min_size(pos2(10., 10.), vec2(20., 20.));
        assert_eq!(r.translate(clamp_translate(r, vec2(-50., 200.), screen)), Rect::from_min_size(pos2(0., 60.), vec2(20., 20.)));
    }

    #[test]
    fn undo_and_redo_walk_the_history() {
        let st = Style::default();
        let bx = |x: f32| Mark::Box(Rect::from_min_size(pos2(x, 0.), vec2(10., 10.)), st);
        let xs = |m: &Marks| m.list.iter().map(|m| if let Mark::Box(r, _) = m { r.min.x } else { -1. }).collect::<Vec<_>>();
        let mut m = Marks::default();
        m.edit().push(bx(1.));
        m.edit().push(bx(2.));
        m.edit()[0].translate(vec2(10., 0.));
        assert_eq!(xs(&m), [11., 2.]);
        m.undo();
        assert_eq!(xs(&m), [1., 2.]);
        m.undo();
        m.undo();
        m.undo(); // nothing left: no-op
        assert!(m.list.is_empty());
        m.redo();
        m.redo();
        assert_eq!(xs(&m), [1., 2.]);
        m.edit().remove(0); // a new edit drops the redo branch
        m.redo();
        assert_eq!(xs(&m), [2.]);
    }

    #[test]
    fn marks_are_hit_near_their_ink() {
        let st = Style::default();
        let line = Mark::Line(pos2(0., 0.), pos2(100., 0.), st);
        let bx = Mark::Box(Rect::from_min_size(pos2(0., 0.), vec2(100., 100.)), st);
        let ring = Mark::Ellipse(Rect::from_min_size(pos2(0., 0.), vec2(100., 50.)), st);
        let pen = Mark::Pen(vec![pos2(0., 0.), pos2(50., 50.)], st);
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            assert!(line.hit(p, pos2(50., 5.)) && !line.hit(p, pos2(50., 20.)) && !line.hit(p, pos2(120., 0.)));
            assert!(bx.hit(p, pos2(2., 50.)) && !bx.hit(p, pos2(50., 50.))); // the outline, not the middle
            assert!(ring.hit(p, pos2(50., 1.)) && ring.hit(p, pos2(99., 25.)) && !ring.hit(p, pos2(50., 25.)));
            assert!(pen.hit(p, pos2(26., 24.)) && !pen.hit(p, pos2(40., 10.)));
            let mut moved = pen.clone();
            moved.translate(vec2(5., 5.));
            assert!(moved.hit(p, pos2(5., 5.)) && !moved.hit(p, pos2(0., -4.)));
        });
        out.textures_delta.clear();
    }

    #[test]
    fn segment_distance() {
        assert_eq!(seg_dist(pos2(5., 3.), pos2(0., 0.), pos2(10., 0.)), 3.);
        assert_eq!(seg_dist(pos2(-3., 4.), pos2(0., 0.), pos2(10., 0.)), 5.); // past the end
        assert_eq!(seg_dist(pos2(3., 4.), pos2(0., 0.), pos2(0., 0.)), 5.); // a dot
    }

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
        let s = Style { color: Color32::from_rgb(1, 2, 3), size: 2, mono: true, label: false, bold: true, italic: false, blackout: true };
        assert_eq!(Style::from_line(&s.to_line()), Some(s));
        assert_eq!(Style::from_line(&Style::default().to_line()), Some(Style::default()));
        let old6 = Style { color: Color32::from_rgb(1, 2, 3), size: 1, mono: false, label: true, bold: false, italic: false, blackout: false };
        assert_eq!(Style::from_line("1 2 3 1 0 1"), Some(old6)); // before bold/italic/blackout
        let old8 = Style { color: Color32::from_rgb(1, 2, 3), size: 2, mono: true, label: false, bold: true, italic: true, blackout: false };
        assert_eq!(Style::from_line("1 2 3 2 1 0 1 1"), Some(old8)); // before blackout
        for bad in ["", "1 2 3", "1 2 3 4 5", "1 2 3 3 0 0", "1 2 3 1 2 0", "300 0 0 1 0 0", "1 2 3 1 0 0 9", "1 2 3 1 0 0 1 2", "1 2 3 1 0 0 1 0 2", "a b c d e f"] {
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

    #[test]
    fn constrain_end_snaps_angles_and_squares_inside_bounds() {
        let bounds = Rect::from_min_max(pos2(0., 0.), pos2(100., 100.));
        // Line near 45° snaps cleanly to 45°.
        let p = constrain_end(Tool::Line, pos2(10., 10.), pos2(52., 48.), bounds);
        assert!((p.x - p.y).abs() < 0.01 && p.x > 40.);
        // Line hitting right edge stays on 0° horizontal inside bounds.
        let p = constrain_end(Tool::Arrow, pos2(80., 50.), pos2(200., 52.), bounds);
        assert!((p.x - 100.).abs() < 0.01 && (p.y - 50.).abs() < 0.01);
        // Box snaps to square and clamps inside bounds.
        let sq = constrain_end(Tool::Box, pos2(20., 20.), pos2(60., 40.), bounds);
        assert_eq!(sq, pos2(60., 60.));
        let clamped = constrain_end(Tool::Box, pos2(80., 20.), pos2(140., 30.), bounds);
        assert_eq!(clamped, pos2(100., 40.));
    }

    fn step_ui(ctx: &egui::Context, ov: &mut Overlay<'_>, tex: &TextureHandle, modifiers: egui::Modifiers, mut events: Vec<egui::Event>) -> (Step, usize) {
        events.insert(0, egui::Event::ModifiersChanged(modifiers));
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400., 300.))),
            events,
            ..Default::default()
        };
        let mut step = Step::Continue;
        let mut out = ctx.run_ui(raw, |ui| step = ov.frame(ui, tex));
        let shapes = out.shapes.len();
        out.textures_delta.clear();
        (step, shapes)
    }

    fn key_ev(key: Key, pressed: bool, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }
    }

    fn ptr_btn(pos: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
    }

    fn make_ctx_tex(img: &RgbaImage) -> (egui::Context, TextureHandle) {
        let ctx = egui::Context::default();
        let ci = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
        let tex = ctx.load_texture("test-shot", ci, egui::TextureOptions::NEAREST);
        (ctx, tex)
    }

    #[test]
    fn headless_esc_closes_style_panel_without_blank_frame() {
        let img = RgbaImage::from_pixel(400, 300, image::Rgba([20, 40, 60, 255]));
        let (ctx, tex) = make_ctx_tex(&img);
        let mut ov = Overlay::new(&img, false, false, None, Style::default());
        ov.sel = Some(Rect::from_min_max(pos2(20., 20.), pos2(200., 180.)));
        ov.styling = true;

        let none = egui::Modifiers::NONE;
        let (step, shapes) = step_ui(&ctx, &mut ov, &tex, none, vec![key_ev(Key::Escape, true, none)]);
        assert!(matches!(step, Step::Continue));
        assert!(!ov.styling);
        assert!(shapes > 0, "Esc closing style panel must still paint the frame");
    }

    #[test]
    fn headless_drag_draw_undo_redo_and_save() {
        let img = RgbaImage::from_pixel(400, 300, image::Rgba([20, 40, 60, 255]));
        let (ctx, tex) = make_ctx_tex(&img);
        let mut ov = Overlay::new(&img, false, false, None, Style::default());
        let none = egui::Modifiers::NONE;

        // Drag initial selection (20,20) -> (200,180).
        step_ui(&ctx, &mut ov, &tex, none, vec![egui::Event::PointerMoved(pos2(20., 20.)), ptr_btn(pos2(20., 20.), true)]);
        let (step, _) = step_ui(&ctx, &mut ov, &tex, none, vec![egui::Event::PointerMoved(pos2(200., 180.)), ptr_btn(pos2(200., 180.), false)]);
        assert!(matches!(step, Step::Continue));
        assert_eq!(ov.sel, Some(Rect::from_min_max(pos2(20., 20.), pos2(200., 180.))));

        // Switch to Box tool and draw a box inside selection.
        step_ui(&ctx, &mut ov, &tex, none, vec![key_ev(Key::B, true, none), key_ev(Key::B, false, none)]);
        assert!(matches!(ov.tool, Tool::Box), "expected Tool::Box after pressing B");
        step_ui(&ctx, &mut ov, &tex, none, vec![egui::Event::PointerMoved(pos2(40., 40.)), ptr_btn(pos2(40., 40.), true)]);
        assert_eq!(ov.drag, Some(pos2(40., 40.)));
        step_ui(&ctx, &mut ov, &tex, none, vec![egui::Event::PointerMoved(pos2(100., 100.)), ptr_btn(pos2(100., 100.), false)]);
        assert_eq!(ov.marks.list.len(), 1);

        // Undo removes it, Redo restores it.
        let ctrl = egui::Modifiers { ctrl: true, command: true, ..Default::default() };
        step_ui(&ctx, &mut ov, &tex, ctrl, vec![key_ev(Key::Z, true, ctrl), key_ev(Key::Z, false, ctrl)]);
        assert_eq!(ov.marks.list.len(), 0);
        step_ui(&ctx, &mut ov, &tex, ctrl, vec![key_ev(Key::Y, true, ctrl), key_ev(Key::Y, false, ctrl)]);
        assert_eq!(ov.marks.list.len(), 1);

        // Enter triggers finishing frame, next frame requests Step::Capture.
        let (step1, _) = step_ui(&ctx, &mut ov, &tex, none, vec![key_ev(Key::Enter, true, none)]);
        assert!(matches!(step1, Step::Continue));
        assert!(ov.finishing);
        let (step2, _) = step_ui(&ctx, &mut ov, &tex, none, vec![]);
        assert!(matches!(step2, Step::Capture([20, 20, 180, 160])));
        assert_eq!(ov.action, Action::Save);
    }

    #[test]
    fn headless_shift_enter_inserts_newline_and_enter_commits_text() {
        let img = RgbaImage::from_pixel(400, 300, image::Rgba([20, 40, 60, 255]));
        let (ctx, tex) = make_ctx_tex(&img);
        let mut ov = Overlay::new(&img, false, false, None, Style::default());
        ov.sel = Some(Rect::from_min_max(pos2(10., 10.), pos2(300., 200.)));
        ov.tool = Tool::Text;
        ov.typing = Some((pos2(30., 30.), "line1".into()));

        let shift = egui::Modifiers { shift: true, ..Default::default() };
        let none = egui::Modifiers::NONE;
        step_ui(&ctx, &mut ov, &tex, shift, vec![key_ev(Key::Enter, true, shift), key_ev(Key::Enter, false, shift)]);
        step_ui(&ctx, &mut ov, &tex, none, vec![egui::Event::Text("line2".into())]);
        assert_eq!(ov.typing.as_ref().map(|(_, t)| t.as_str()), Some("line1\nline2"));

        step_ui(&ctx, &mut ov, &tex, none, vec![key_ev(Key::Enter, true, none)]);
        assert!(ov.typing.is_none());
        assert!(matches!(ov.marks.list.as_slice(), [Mark::Text(_, t, _)] if t == "line1\nline2"));
    }
}
