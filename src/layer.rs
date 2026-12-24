//! Runs egui on a fullscreen wlr-layer-shell overlay instead of an xdg toplevel.
//! KWin (6.8) maps layer-shell scope to window type, and layer surfaces are "unmanaged" to effects:
//! scale/fade/glide skip them, fadingpopups animates every unmanaged window *except* utility ones,
//! and slidingpopups needs an explicit slide hint. So scope "utility" is the one type nothing animates.
use egui::{pos2, vec2, Event, Pos2, Rect, ViewportId};
use egui_glow::glow;
use khronos_egl as egl;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_registry,
    output::{OutputHandler, OutputState},
    reexports::{
        client::{
            delegate_noop,
            globals::registry_queue_init,
            EventQueue,
            protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface},
            Connection, Proxy, QueueHandle,
        },
        protocols::wp::{
            cursor_shape::v1::client::wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
            viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
        },
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers, RepeatInfo},
        pointer::{cursor_shape::CursorShapeManager, PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        WaylandSurface,
    },
};
use std::sync::Arc;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

pub enum Step {
    Continue,
    Done,
    /// Paint this frame on a transparent background and return its pixels in this x, y, w, h rect
    /// (premultiplied RGBA, top row first), then close.
    Capture([u32; 4]),
}

/// Where the surface goes on the active output.
pub enum Place {
    /// Fullscreen overlay above everything, grabbing the keyboard.
    Fullscreen,
    /// Logical x, y, w, h above normal windows; keyboard on click. Moved by `ViewportCommand::OuterPosition`.
    Floating([i32; 4]),
    /// Fullscreen above everything, transparent and click-through except the logical rect the frame
    /// stores with `set_input_rect` (e.g. a toolbar). No keyboard.
    Passthrough,
}

/// Buffer size: exact pixels (pixel-exact overlays), or a scale applied to the configured logical size.
pub enum Size {
    Px([u32; 2]),
    Scale(f32),
}

/// For `Place::Passthrough`: the only logical rect that receives pointer input.
pub fn set_input_rect(ctx: &egui::Context, r: Rect) {
    ctx.data_mut(|d| d.insert_temp(input_id(), r));
}

fn input_id() -> egui::Id {
    egui::Id::unique("loupe-input-rect")
}

/// Logical rect of the output displaying the current surface, if the compositor reported it.
pub fn output_rect(ctx: &egui::Context) -> Option<Rect> {
    ctx.data(|d| d.get_temp::<Option<Rect>>(output_rect_id())).flatten()
}

fn output_rect_id() -> egui::Id {
    egui::Id::unique("loupe-output-rect")
}

/// One-shot: connect, show one surface, tear everything down.
pub fn run<T>(px: Size, place: Place, setup: impl FnOnce(&egui::Context) -> T, frame: impl FnMut(&mut egui::Ui, &T) -> Step) -> Res<Option<Vec<u8>>> {
    Gfx::new()?.run(px, place, setup, frame)
}

/// A Wayland connection with EGL and egui ready to show surfaces. Creating it costs ~80 ms on
/// NVIDIA (driver load + first context bind), so the daemon keeps one alive between requests.
pub struct Gfx {
    conn: Connection,
    queue: EventQueue<State>,
    st: State,
    compositor: CompositorState,
    layer_shell: LayerShell,
    viewporter: WpViewporter,
    egl: egl::Instance<egl::Static>,
    display: egl::Display,
    config: egl::Config,
    context: egl::Context,
    painter: egui_glow::Painter,
    ctx: egui::Context,
    watch: Option<std::os::fd::RawFd>,
}

impl Gfx {
    pub fn new() -> Res<Gfx> {
        let conn = Connection::connect_to_env()?;
        let (globals, mut queue) = registry_queue_init(&conn)?;
        let qh = queue.handle();
        let compositor = CompositorState::bind(&globals, &qh)?;
        let layer_shell = LayerShell::bind(&globals, &qh).map_err(|e| format!("layer shell unavailable: {e}"))?;
        let viewporter: WpViewporter = globals.bind(&qh, 1..=1, ())?;
        let mut st = State {
            registry: RegistryState::new(&globals),
            seats: SeatState::new(&globals, &qh),
            outputs: OutputState::new(&globals, &qh),
            layer: None,
            output: None,
            cursor_shapes: CursorShapeManager::bind(&globals, &qh).ok(),
            shape_device: None,
            enter_serial: None,
            shape: Shape::Crosshair,
            logical: None,
            events: Vec::new(),
            mods: egui::Modifiers::NONE,
            closed: false,
            repeat: Some((600, 25)), // until the compositor sends its own repeat_info
            held: None,
        };
        queue.roundtrip(&mut st)?; // populate initial wl_output / xdg_output info

        let egl = egl::Instance::new(egl::Static);
        let display = unsafe { egl.get_display(conn.backend().display_ptr() as egl::NativeDisplayType) }.ok_or("no EGL display")?;
        egl.initialize(display)?;
        egl.bind_api(egl::OPENGL_ES_API)?;
        let attrs = [
            egl::RED_SIZE, 8, egl::GREEN_SIZE, 8, egl::BLUE_SIZE, 8, egl::ALPHA_SIZE, 8, // alpha for markup readback
            egl::SURFACE_TYPE, egl::WINDOW_BIT, egl::RENDERABLE_TYPE, egl::OPENGL_ES3_BIT, egl::NONE,
        ];
        let config = egl.choose_first_config(display, &attrs)?.ok_or("no EGL config")?;
        let context = egl.create_context(display, config, None, &[egl::CONTEXT_MAJOR_VERSION, 3, egl::NONE])?;
        // Surfaceless bind (EGL_KHR_surfaceless_context): pays the driver's first-bind cost now, not per surface.
        egl.make_current(display, None, None, Some(context))?;
        let gl = unsafe {
            glow::Context::from_loader_function(|name| egl.get_proc_address(name).map_or(std::ptr::null(), |f| f as *const _))
        };
        let painter = egui_glow::Painter::new(Arc::new(gl), "", None, false)?;
        Ok(Gfx { conn, queue, st, compositor, layer_shell, viewporter, egl, display, config, context, painter, ctx: egui::Context::default(), watch: None })
    }

    /// Logical origin (x, y) of the output that last hosted a surface, or (0, 0) if unknown.
    pub fn last_output_origin(&self) -> (i32, i32) {
        self.st.output_rect().map_or((0, 0), |r| (r.min.x.round() as i32, r.min.y.round() as i32))
    }

    /// While set, a surface closes (as if cancelled) once this fd becomes readable or hangs up:
    /// the daemon watches the requesting client's socket so a killed client takes its overlay along.
    pub fn watch(&mut self, fd: Option<std::os::fd::RawFd>) {
        self.watch = fd;
    }

    /// Shows an egui surface on the active output, rendered at `px` physical pixels.
    /// `setup` runs once (load textures); `frame` runs per repaint with its result and says what to do next.
    pub fn run<T>(
        &mut self,
        size: Size,
        place: Place,
        setup: impl FnOnce(&egui::Context) -> T,
        mut frame: impl FnMut(&mut egui::Ui, &T) -> Step,
    ) -> Res<Option<Vec<u8>>> {
        let qh = self.queue.handle();
        let surface = self.compositor.create_surface(&qh);
        let viewport = self.viewporter.get_viewport(&surface, &qh, ());
        let passthrough = matches!(place, Place::Passthrough);
        let shell = &self.layer_shell;
        let layer = match place {
            Place::Fullscreen => {
                let l = shell.create_layer_surface(&qh, surface, Layer::Overlay, Some("utility"), None);
                l.set_anchor(Anchor::all());
                l.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
                l
            }
            Place::Floating([x, y, w, h]) => {
                let l = shell.create_layer_surface(&qh, surface, Layer::Top, Some("utility"), None);
                l.set_anchor(Anchor::TOP | Anchor::LEFT);
                l.set_margin(y, 0, 0, x);
                l.set_size(w.max(1) as u32, h.max(1) as u32);
                l.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
                l
            }
            Place::Passthrough => {
                let l = shell.create_layer_surface(&qh, surface, Layer::Overlay, Some("utility"), None);
                l.set_anchor(Anchor::all());
                l.set_keyboard_interactivity(KeyboardInteractivity::None);
                let empty = smithay_client_toolkit::compositor::Region::new(&self.compositor)?;
                l.wl_surface().set_input_region(Some(empty.wl_region()));
                l
            }
        };
        layer.set_exclusive_zone(-1); // ignore panels' reserved space: margins are screen coordinates
        layer.commit();
        let wl_surface = layer.wl_surface().clone();

        let st = &mut self.st;
        (st.layer, st.output, st.logical, st.closed, st.enter_serial, st.shape, st.held) = (Some(layer), None, None, false, None, Shape::Crosshair, None);
        st.events.clear();
        let result = (|| {
            while st.logical.is_none() {
                self.queue.blocking_dispatch(st)?;
                if st.closed {
                    return Ok(None);
                }
            }
            let [mut lw, mut lh] = st.logical.unwrap();
            let px = match size {
                Size::Px(px) => px,
                Size::Scale(s) => [(lw as f32 * s).round() as u32, (lh as f32 * s).round() as u32],
            };
            // Buffer at capture resolution, scaled by the compositor to the logical size: pixel-exact at any scale.
            viewport.set_destination(lw as i32, lh as i32);
            let mut ppp = px[0] as f32 / lw as f32;

            let (egl, display) = (&self.egl, self.display);
            let wl_egl = wayland_egl::WlEglSurface::new(wl_surface.id(), px[0] as i32, px[1] as i32)?;
            // Declared after wl_egl so it always unbinds and destroys egl_surface before wl_egl drops, even on early `?`.
            let egl_surface = EglSurfaceGuard {
                egl,
                display,
                context: self.context,
                surface: unsafe { egl.create_window_surface(display, self.config, wl_egl.ptr() as egl::NativeWindowType, None)? },
            };
            egl.make_current(display, Some(egl_surface.surface), Some(egl_surface.surface), Some(self.context))?;

            let ctx = &self.ctx;
            let assets = setup(ctx);
            let mut step = Step::Continue;
            let mut pixels = None;
            let mut repaint = true;
            let mut deadline: Option<std::time::Instant> = None; // egui's request_repaint_after
            let mut input_rect = None;
            while matches!(step, Step::Continue) && !st.closed {
                if !repaint {
                    let wake = deadline.into_iter().chain(st.held.as_ref().map(|h| h.1)).min();
                    let timeout = wake.map(|d| d.saturating_duration_since(std::time::Instant::now()));
                    dispatch_until(&mut self.queue, st, timeout, self.watch)?;
                    st.fire_repeat(std::time::Instant::now());
                    repaint = !st.events.is_empty() || deadline.is_some_and(|d| std::time::Instant::now() >= d);
                    if !repaint {
                        continue;
                    }
                }
                ctx.data_mut(|d| d.insert_temp(output_rect_id(), st.output_rect()));
                let mut raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(lw as f32, lh as f32))),
                    events: std::mem::take(&mut st.events),
                    focused: true,
                    ..Default::default()
                };
                raw.viewports.entry(ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
                let mut out = ctx.run_ui(raw, |ui| step = frame(ui, &assets));
                st.set_cursor(out.platform_output.cursor_icon);
                for cmd in out.viewport_output.get(&ViewportId::ROOT).map_or(&[][..], |v| &v.commands) {
                    if let (egui::ViewportCommand::OuterPosition(p), Some(l)) = (cmd, &st.layer) {
                        l.set_margin(p.y.round() as i32, 0, 0, p.x.round() as i32);
                    }
                    if let (egui::ViewportCommand::InnerSize(sz), Some(l)) = (cmd, &st.layer) {
                        let (nw, nh) = (sz.x.round().max(1.) as u32, sz.y.round().max(1.) as u32);
                        if (nw, nh) != (lw, lh) {
                            (lw, lh) = (nw, nh);
                            l.set_size(lw, lh);
                            viewport.set_destination(lw as i32, lh as i32);
                            ppp = px[0] as f32 / lw as f32;
                        }
                    }
                }
                let wanted: Option<Rect> = ctx.data(|d| d.get_temp(input_id()));
                if passthrough && wanted != input_rect {
                    let region = smithay_client_toolkit::compositor::Region::new(&self.compositor)?;
                    if let Some(r) = wanted {
                        region.add(r.min.x.floor() as i32, r.min.y.floor() as i32, r.width().ceil() as i32, r.height().ceil() as i32);
                    }
                    wl_surface.set_input_region(Some(region.wl_region())); // applied by the swap's commit
                    input_rect = wanted;
                }
                let prims = ctx.tessellate(std::mem::take(&mut out.shapes), out.pixels_per_point);
                let capture = if let Step::Capture(r) = step { Some(r) } else { None };
                self.painter.clear(px, if capture.is_some() || passthrough { [0.; 4] } else { [0., 0., 0., 1.] });
                self.painter.paint_and_update_textures(px, out.pixels_per_point, &prims, &mut out.textures_delta);
                if let Some(r) = capture {
                    pixels = Some(read_pixels(self.painter.gl(), px[1], r));
                    break; // never swapped: the readback frame is not shown
                }
                egl.swap_buffers(display, egl_surface.surface)?;
                let delay = out.viewport_output.get(&ViewportId::ROOT).map_or(std::time::Duration::MAX, |v| v.repaint_delay);
                repaint = delay.is_zero();
                deadline = std::time::Instant::now().checked_add(delay);
            }
            drop(assets); // free this surface's textures (applied on the next run's first frame)
            drop(egl_surface);
            Ok(pixels)
        })();

        // Unmap before the caller encodes/OCRs, so the surface vanishes immediately.
        viewport.destroy();
        self.st.layer = None;
        self.conn.roundtrip()?;
        result
    }
}

struct EglSurfaceGuard<'a> {
    egl: &'a egl::Instance<egl::Static>,
    display: egl::Display,
    context: egl::Context,
    surface: egl::Surface,
}

impl Drop for EglSurfaceGuard<'_> {
    fn drop(&mut self) {
        let _ = self.egl.make_current(self.display, None, None, Some(self.context));
        let _ = self.egl.destroy_surface(self.display, self.surface);
    }
}

impl Drop for Gfx {
    fn drop(&mut self) {
        self.painter.destroy();
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_context(self.display, self.context);
        // Mesa caches EGLDisplays by wl_display pointer; a later connection can reuse the address and
        // get this display's stale state ("invalid object") unless it is terminated.
        let _ = self.egl.terminate(self.display);
    }
}

/// Dispatches Wayland events, waiting at most `timeout` (forever if None) for new ones. Activity on
/// `watch` (data or hang-up) marks the surface closed instead.
fn dispatch_until(queue: &mut EventQueue<State>, st: &mut State, timeout: Option<std::time::Duration>, watch: Option<std::os::fd::RawFd>) -> Res<()> {
    queue.flush()?;
    if queue.dispatch_pending(st)? > 0 {
        return Ok(());
    }
    if let Some(guard) = queue.prepare_read() {
        use smithay_client_toolkit::reexports::client::backend::WaylandError;
        use std::io::ErrorKind;
        use std::os::fd::AsRawFd;
        let pfd = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // fd -1 is ignored by poll, so an unset watch costs nothing.
        let mut fds = [pfd(guard.connection_fd().as_raw_fd()), pfd(watch.unwrap_or(-1))];
        let ms = timeout.map_or(-1, |t| t.as_millis().min(i32::MAX as u128) as i32);
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() != ErrorKind::Interrupted {
                return Err(err.into());
            }
            return Ok(()); // EINTR (e.g. SIGINT during recording): let the caller re-check state
        }
        if ready > 0 {
            if fds[1].revents != 0 {
                st.closed = true;
                return Ok(()); // dropping the guard cancels the read
            }
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(e) => return Err(e.into()),
            }
        } // timed out: dropping the guard cancels the read
    }
    queue.dispatch_pending(st)?;
    Ok(())
}

/// Reads the back buffer's `[x, y, w, h]` (top-left origin) as top-row-first RGBA.
fn read_pixels(gl: &glow::Context, fb_height: u32, [x, y, w, h]: [u32; 4]) -> Vec<u8> {
    use glow::HasContext;
    let Some(gl_y) = fb_height.checked_sub(y).and_then(|v| v.checked_sub(h)) else { return Vec::new() };
    let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
    unsafe {
        gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
        gl.read_pixels(x as i32, gl_y as i32, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut buf)));
    }
    let row = (w as usize) * 4;
    buf.chunks_exact(row).rev().flatten().copied().collect()
}

struct State {
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    layer: Option<LayerSurface>, // the surface being shown, if any
    output: Option<wl_output::WlOutput>, // the output hosting `layer`, kept after run() for last_output_origin
    cursor_shapes: Option<CursorShapeManager>,
    shape_device: Option<WpCursorShapeDeviceV1>,
    enter_serial: Option<u32>, // cursor shapes may only be set with the latest enter serial
    shape: Shape,
    logical: Option<[u32; 2]>,
    events: Vec<Event>,
    mods: egui::Modifiers,
    closed: bool,
    repeat: Option<(u32, u32)>, // key repeat delay ms, rate per second; None = disabled
    held: Option<(KeyEvent, std::time::Instant)>, // the key to repeat and when it next fires
}

impl State {
    fn output_rect(&self) -> Option<Rect> {
        let info = self.output.as_ref().and_then(|o| self.outputs.info(o))?;
        let (x, y) = info.logical_position.unwrap_or(info.location);
        let (w, h) = info.logical_size?;
        Some(Rect::from_min_size(pos2(x as f32, y as f32), vec2(w as f32, h as f32)))
    }
}

impl LayerShellHandler for State {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.closed = true;
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface, c: LayerSurfaceConfigure, _: u32) {
        // shortcut: the size is fixed after the first configure; output hotplug mid-selection is not handled.
        self.logical.get_or_insert([c.new_size.0.max(1), c.new_size.1.max(1)]);
    }
}

impl PointerHandler for State {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for e in events.iter().filter(|e| self.layer.as_ref().is_some_and(|l| &e.surface == l.wl_surface())) {
            let pos = pos2(e.position.0 as f32, e.position.1 as f32);
            match e.kind {
                PointerEventKind::Enter { serial } => {
                    self.enter_serial = Some(serial);
                    if let Some(d) = &self.shape_device {
                        d.set_shape(serial, self.shape);
                    }
                    self.events.push(Event::PointerMoved(pos));
                }
                PointerEventKind::Leave { .. } => self.events.push(Event::PointerGone),
                PointerEventKind::Motion { .. } => self.events.push(Event::PointerMoved(pos)),
                PointerEventKind::Press { button, .. } | PointerEventKind::Release { button, .. } => {
                    let button = match button {
                        0x110 => egui::PointerButton::Primary, // BTN_LEFT
                        0x111 => egui::PointerButton::Secondary,
                        0x112 => egui::PointerButton::Middle,
                        _ => continue,
                    };
                    let pressed = matches!(e.kind, PointerEventKind::Press { .. });
                    self.events.push(Event::PointerButton { pos, button, pressed, modifiers: self.mods });
                }
                PointerEventKind::Axis { vertical: v, .. } => {
                    // Wheels report notches (value120, or discrete on old compositors); touchpads only pixels.
                    let (unit, d) = match (v.value120, v.discrete) {
                        (0, 0) => (egui::MouseWheelUnit::Point, v.absolute as f32),
                        (0, n) => (egui::MouseWheelUnit::Line, n as f32),
                        (n, _) => (egui::MouseWheelUnit::Line, n as f32 / 120.),
                    };
                    if d != 0. {
                        // Wayland: positive is down; egui: positive is up.
                        let (phase, source, modifiers) = (egui::TouchPhase::Move, egui::MouseWheelSource::Unknown, self.mods);
                        self.events.push(Event::MouseWheel { unit, delta: vec2(0., -d), phase, source, modifiers });
                    }
                }
            }
        }
    }
}

impl State {
    fn set_cursor(&mut self, icon: egui::CursorIcon) {
        use egui::CursorIcon as C;
        let shape = match icon {
            C::ResizeHorizontal | C::ResizeEast | C::ResizeWest => Shape::EwResize,
            C::ResizeVertical | C::ResizeNorth | C::ResizeSouth => Shape::NsResize,
            C::ResizeNwSe | C::ResizeNorthWest | C::ResizeSouthEast => Shape::NwseResize,
            C::ResizeNeSw | C::ResizeNorthEast | C::ResizeSouthWest => Shape::NeswResize,
            C::Move | C::Grab | C::Grabbing => Shape::Move,
            C::Text => Shape::Text,
            C::PointingHand => Shape::Pointer,
            _ => Shape::Crosshair,
        };
        if shape != self.shape {
            self.shape = shape;
            if let (Some(d), Some(serial)) = (&self.shape_device, self.enter_serial) {
                d.set_shape(serial, shape);
            }
        }
    }

    /// Re-sends the held key while its repeat time has passed (sctk repeats only with calloop).
    fn fire_repeat(&mut self, now: std::time::Instant) {
        let (Some((_, rate)), Some((e, mut next))) = (self.repeat, self.held.take()) else { return };
        while next <= now {
            self.key(&e, true, true);
            next += std::time::Duration::from_secs(1) / rate.max(1);
        }
        self.held = Some((e, next));
    }

    fn key(&mut self, event: &KeyEvent, pressed: bool, repeat: bool) {
        let key = match event.keysym {
            Keysym::Escape => Some(egui::Key::Escape),
            Keysym::Return | Keysym::KP_Enter => Some(egui::Key::Enter),
            Keysym::BackSpace => Some(egui::Key::Backspace),
            Keysym::Delete => Some(egui::Key::Delete),
            Keysym::Left => Some(egui::Key::ArrowLeft),
            Keysym::Right => Some(egui::Key::ArrowRight),
            Keysym::Up => Some(egui::Key::ArrowUp),
            Keysym::Down => Some(egui::Key::ArrowDown),
            k => k.key_char().and_then(|c| egui::Key::from_name(&c.to_ascii_uppercase().to_string())),
        };
        if let Some(key) = key {
            self.events.push(Event::Key { key, physical_key: None, pressed, repeat, modifiers: self.mods });
        }
        if let Some(t) = event.utf8.as_ref().filter(|t| pressed && !t.chars().any(char::is_control)) {
            self.events.push(Event::Text(t.clone()));
        }
    }
}

impl KeyboardHandler for State {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.held = None;
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, e: KeyEvent) {
        self.key(&e, true, false);
        if let Some((delay, _)) = self.repeat.filter(|_| !e.keysym.is_modifier_key()) {
            self.held = Some((e, std::time::Instant::now() + std::time::Duration::from_millis(delay.into())));
        }
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, e: KeyEvent) {
        if self.held.as_ref().is_some_and(|(h, _)| h.raw_code == e.raw_code) {
            self.held = None;
        }
        self.key(&e, false, false);
    }
    fn update_repeat_info(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, info: RepeatInfo) {
        self.repeat = match info {
            RepeatInfo::Repeat { rate, delay } => Some((delay, rate.get())),
            RepeatInfo::Disable => None,
        };
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, m: Modifiers, _: RawModifiers, _: u32) {
        self.mods = egui::Modifiers { alt: m.alt, ctrl: m.ctrl, shift: m.shift, mac_cmd: false, command: m.ctrl };
        self.events.push(Event::ModifiersChanged(self.mods));
    }
}

impl SeatHandler for State {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard {
            _ = self.seats.get_keyboard(qh, &seat, None);
        }
        if cap == Capability::Pointer && let Ok(p) = self.seats.get_pointer(qh, &seat) {
            self.shape_device = self.cursor_shapes.as_ref().map(|m| m.get_shape_device(&p, qh));
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, _: Capability) {}
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl CompositorHandler for State {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, output: &wl_output::WlOutput) {
        if self.layer.as_ref().is_some_and(|l| l.wl_surface() == surface) {
            self.output = Some(output.clone());
        }
    }
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(State);
delegate_noop!(State: WpViewporter);
delegate_noop!(State: WpViewport);
smithay_client_toolkit::delegate_dispatch2!(State);

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a live Wayland session: `cargo test -- --ignored`. A transparent surface that never
    /// finishes on its own closes when the watched socket's peer goes away.
    #[test]
    #[ignore]
    fn watched_peer_hangup_closes_surface() {
        use std::os::fd::AsRawFd;
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut gfx = Gfx::new().unwrap();
        gfx.watch(Some(ours.as_raw_fd()));
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(theirs);
        });
        let t = std::time::Instant::now();
        let out = gfx.run(Size::Scale(1.), Place::Passthrough, |_| (), |_, _: &()| Step::Continue).unwrap();
        assert!(out.is_none());
        assert!((300..1000).contains(&t.elapsed().as_millis()), "{:?}", t.elapsed());
    }

    /// Needs a live Wayland session: `cargo test -- --ignored`. Opens two surfaces in turn, like
    /// `loupe pin` (overlay, then pin); each frame is a readback, so nothing is ever shown.
    #[test]
    #[ignore]
    fn two_surfaces_in_one_process() {
        let readback = |_: &mut egui::Ui, _: &()| Step::Capture([0, 0, 1, 1]);
        assert!(run(Size::Px([64, 64]), Place::Fullscreen, |_| (), readback).unwrap().is_some());
        assert!(run(Size::Px([64, 64]), Place::Floating([0, 0, 64, 64]), |_| (), readback).unwrap().is_some());
        // The daemon's pattern: one warm Gfx, several surfaces.
        let mut gfx = Gfx::new().unwrap();
        for _ in 0..3 {
            let t = std::time::Instant::now();
            assert!(gfx.run(Size::Px([64, 64]), Place::Fullscreen, |_| (), readback).unwrap().is_some());
            eprintln!("warm surface round trip: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
        }
    }
}
