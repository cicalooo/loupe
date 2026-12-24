//! `loupe record`: stream the selected region through KWin's zkde_screencast (restricted like
//! ScreenShot2, so no portal prompt) into GStreamer → H.264 MP4. Running `loupe record` again stops
//! it; the clip's file URI then lands on the clipboard.
use smithay_client_toolkit::reexports::client::{
    globals::{registry_queue_init, GlobalListContents},
    protocol::wl_registry,
    Connection, Dispatch, QueueHandle,
};
use crate::layer::{Gfx, Place, Size, Step};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{mpsc, Arc};
use wayland_protocols_plasma::screencast::v1::client::{
    zkde_screencast_stream_unstable_v1::{self as stream, ZkdeScreencastStreamUnstableV1},
    zkde_screencast_unstable_v1::{self as screencast, ZkdeScreencastUnstableV1},
};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const POINTER_HIDDEN: u32 = 1;
const POINTER_EMBEDDED: u32 = 2; // draw the cursor into the clip: repro videos need it

/// Recording settings from loupe.conf.
#[derive(Debug, PartialEq)]
pub struct Options {
    fps: Option<u32>,      // record_fps: constant frame rate; default: as the compositor delivers
    cursor: bool,          // record_cursor = false hides the pointer
    audio: Audio,          // record_audio = system | mic | both
    max_secs: Option<u64>, // record_max_seconds: stop on its own
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Audio {
    None,
    System,
    Mic,
    Both,
}

impl Options {
    pub fn from_conf(conf: &str) -> Res<Options> {
        let num = |k: &str, max: u64| -> Res<Option<u64>> {
            let Some(v) = crate::config_value(conf, k) else { return Ok(None) };
            Ok(Some(v.parse().ok().filter(|n| (1..=max).contains(n)).ok_or(format!("loupe.conf: {k} must be 1-{max}"))?))
        };
        let audio = match crate::config_value(conf, "record_audio").unwrap_or("none") {
            "none" | "off" => Audio::None,
            "system" => Audio::System,
            "mic" => Audio::Mic,
            "both" => Audio::Both,
            a => return Err(format!("loupe.conf: record_audio {a:?} (none, system, mic or both)").into()),
        };
        let cursor = crate::config_value(conf, "record_cursor").is_none_or(|_| crate::config_flag(conf, "record_cursor"));
        Ok(Options { fps: num("record_fps", 120)?.map(|n| n as u32), cursor, audio, max_secs: num("record_max_seconds", 86400)? })
    }
}

fn pidfile() -> std::io::Result<PathBuf> {
    crate::runtime_file("loupe-record.pid")
}

fn send_sigint(pid: libc::pid_t) -> bool {
    pid > 0 && unsafe { libc::kill(pid, libc::SIGINT) == 0 }
}

/// If a recording is running, ask it to finish (its SIGINT handler stops it like the Stop button).
/// Returns whether one was running.
pub fn stop_running() -> bool {
    let Ok(path) = pidfile() else { return false };
    let Ok(pid_str) = std::fs::read_to_string(&path) else { return false };
    let pid_str = pid_str.trim();
    // PIDs get reused: only signal it if it is still a loupe.
    if let Ok(pid) = pid_str.parse::<libc::pid_t>()
        && pid != std::process::id() as libc::pid_t
        && std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == "loupe")
    {
        return send_sigint(pid);
    }
    let _ = std::fs::remove_file(path);
    false
}

/// What the spotlight's buttons asked for.
const RUNNING: u8 = 0;
const STOP: u8 = 1;
const CANCEL: u8 = 2;
const GIF: u8 = 3;

/// The recording UI, warmed up on its own thread while the user is still selecting so the dim
/// carries straight over from the selection overlay.
pub struct Spotlight {
    region: Option<mpsc::Sender<(egui::Rect, f32)>>,
    action: Arc<AtomicU8>,
    paused: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Spotlight {
    fn drop(&mut self) {
        let _ = self.action.compare_exchange(RUNNING, CANCEL, Ordering::Relaxed, Ordering::Relaxed);
        self.region.take(); // unblock a thread still waiting in rx.recv()
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn prepare() -> Spotlight {
    let (region, rx) = mpsc::channel::<(egui::Rect, f32)>();
    let action = Arc::new(AtomicU8::new(RUNNING));
    let paused = Arc::new(AtomicBool::new(false));
    let (act, pause) = (action.clone(), paused.clone());
    let thread = std::thread::spawn(move || {
        let gfx = Gfx::new(); // ~80 ms on NVIDIA; overlaps with the selection
        let Ok((at, scale)) = rx.recv() else { return };
        if let Err(e) = gfx.and_then(|mut gfx| show_spotlight(&mut gfx, at, scale, &act, &pause)) {
            eprintln!("loupe: recording UI: {e} (run loupe record again to stop)");
        }
    });
    Spotlight { region: Some(region), action, paused, thread: Some(thread) }
}

/// Set by SIGINT: another `loupe record` (or Ctrl+C) asks this one to stop.
static STOP_SIGNAL: AtomicBool = AtomicBool::new(false);

extern "C" fn on_sigint(_: libc::c_int) {
    STOP_SIGNAL.store(true, Ordering::Relaxed); // async-signal-safe: an atomic store only
}

/// Records `at` (logical points on the output at compositor `origin`) at `scale` physical px per
/// point until Stop, Cancel, or another `loupe record`.
pub fn start(mut ui: Spotlight, at: egui::Rect, scale: f32, origin: (i32, i32), out: &Path, opts: &Options) -> Res<()> {
    let stream = Stream::open(at, scale, origin, opts.cursor)?;
    if let Some(tx) = ui.region.take() {
        let _ = tx.send((at, scale));
    }
    STOP_SIGNAL.store(false, Ordering::Relaxed);
    unsafe { libc::signal(libc::SIGINT, on_sigint as *const () as libc::sighandler_t) };
    let pid_path = pidfile()?;
    std::fs::write(&pid_path, std::process::id().to_string())?;

    let parts = record_parts(&ui, &stream, out, opts);
    let _ = std::fs::remove_file(&pid_path);
    drop(stream);
    let wanted = ui.action.load(Ordering::Relaxed);
    drop(ui); // unmap spotlight and join its EGL thread before ffmpeg or process exit
    let Some(parts) = parts? else { return Ok(()) }; // cancelled
    join_parts(&parts, out)?;
    let gif = out.with_extension("gif");
    let saved = if wanted == GIF {
        to_gif(out, &gif)?;
        std::fs::remove_file(out)?;
        gif.as_path()
    } else {
        out
    };
    crate::copy("text/uri-list", format!("{}\r\n", file_uri(saved)).as_bytes())?;
    notify_saved("Recording saved", "media-record", saved);
    println!("{}", saved.display());
    Ok(())
}

/// Total recorded time: previously banked segments plus the currently running segment, if any.
fn recorded_duration(banked: std::time::Duration, segment_start: Option<std::time::Instant>, now: std::time::Instant) -> std::time::Duration {
    banked + segment_start.map_or(std::time::Duration::ZERO, |t| now.saturating_duration_since(t))
}

/// Records `stream` into MP4 segments next to `out` until the spotlight says stop or cancel: the
/// segments, or None if cancelled.
fn record_parts(ui: &Spotlight, stream: &Stream, out: &Path, opts: &Options) -> Res<Option<Vec<PathBuf>>> {
    // Pausing ends the current segment (SIGINT makes `gst-launch -e` finish its MP4); resuming
    // starts the next one on the same stream. Stop joins them.
    let (mut parts, mut child, mut signalled) = (Vec::<PathBuf>::new(), None::<std::process::Child>, false);
    let (mut recorded, mut segment_start) = (std::time::Duration::ZERO, None::<std::time::Instant>);
    let result = loop {
        let elapsed = recorded_duration(recorded, segment_start, std::time::Instant::now());
        if STOP_SIGNAL.load(Ordering::Relaxed) || opts.max_secs.is_some_and(|m| elapsed.as_secs() >= m) {
            let _ = ui.action.compare_exchange(RUNNING, STOP, Ordering::Relaxed, Ordering::Relaxed); // also closes the spotlight
        }
        let finishing = ui.action.load(Ordering::Relaxed) != RUNNING;
        let pause = ui.paused.load(Ordering::Relaxed);
        match &mut child {
            Some(c) => match c.try_wait() {
                Ok(Some(status)) => {
                    (child, signalled) = (None, false);
                    if let Some(t) = segment_start.take() {
                        recorded += t.elapsed();
                    }
                    if !status.success() {
                        break Err("gst-launch-1.0 failed (see its error above)".into());
                    }
                    if finishing {
                        break Ok(());
                    }
                }
                Ok(None) if (finishing || pause) && !signalled => {
                    signalled = send_sigint(c.id() as libc::pid_t);
                }
                Ok(None) => {}
                Err(e) => break Err(e.into()),
            },
            None if finishing => break Ok(()),
            None if !pause => {
                let part = out.with_extension(format!("part{}.mp4", parts.len()));
                match Command::new("gst-launch-1.0").args(pipeline(stream, &part, opts)).spawn() {
                    Ok(c) => (child, segment_start) = (Some(c), Some(std::time::Instant::now())),
                    Err(e) => break Err(format!("gst-launch-1.0: {e}").into()),
                }
                parts.push(part);
            }
            None => {} // paused between segments
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let cancelled = ui.action.load(Ordering::Relaxed) == CANCEL;
    if cancelled || result.is_err() {
        ui.action.store(CANCEL, Ordering::Relaxed); // close the spotlight on an encoder failure too
        parts.iter().for_each(|p| _ = std::fs::remove_file(p));
        return result.map(|_| None);
    }
    Ok(Some(parts))
}

/// Moves a single segment to `out`, or joins several losslessly with ffmpeg's concat demuxer.
fn join_parts(parts: &[PathBuf], out: &Path) -> Res<()> {
    if parts.is_empty() {
        return Err("no recording captured".into());
    }
    if let [one] = parts {
        return Ok(std::fs::rename(one, out)?);
    }
    let list = out.with_extension("parts.txt");
    let quoted: String = parts.iter().map(|p| format!("file '{}'\n", p.display().to_string().replace('\'', r"'\''"))).collect();
    std::fs::write(&list, quoted)?;
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-y", "-f", "concat", "-safe", "0", "-i"]).arg(&list).args(["-c", "copy"]).arg(out);
    let ok = cmd.status().map_err(|e| format!("joining paused segments needs ffmpeg: {e}"))?.success();
    let _ = std::fs::remove_file(&list);
    if !ok {
        return Err(format!("ffmpeg could not join the segments; they are kept next to {}", out.display()).into());
    }
    parts.iter().for_each(|p| _ = std::fs::remove_file(p));
    Ok(())
}

/// MP4 → GIF at 15 fps with a per-clip palette (palettegen/paletteuse keeps UI text crisp; the
/// default 256-colour web palette smears it). Only changed rectangles are re-dithered between frames.
fn to_gif(mp4: &Path, gif: &Path) -> Res<()> {
    let filter = "fps=15,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle";
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-y", "-i"]).arg(mp4).args(["-vf", filter]).arg(gif);
    if !cmd.status().map_err(|e| format!("ffmpeg: {e}"))?.success() {
        return Err(format!("ffmpeg could not convert {} to GIF", mp4.display()).into());
    }
    Ok(())
}

/// Dims everything but the recorded region, frames it in red, and shows a clock with Stop/Cancel
/// outside it (so none of it is recorded). Click-through except the toolbar.
fn show_spotlight(gfx: &mut Gfx, at: egui::Rect, scale: f32, action: &AtomicU8, paused: &AtomicBool) -> Res<()> {
    // The clock counts recorded time only: banked time plus the running stretch, if any.
    let (mut banked, mut since) = (std::time::Duration::ZERO, Some(std::time::Instant::now()));
    gfx.run(Size::Scale(scale), Place::Passthrough, |_| (), |ui, _| {
        let is_paused = paused.load(Ordering::Relaxed);
        match (is_paused, since) {
            (true, Some(t)) => (banked, since) = (banked + t.elapsed(), None),
            (false, None) => since = Some(std::time::Instant::now()),
            _ => {}
        }
        let screen = ui.max_rect();
        let p = ui.painter().clone();
        let red = egui::Color32::from_rgb(230, 40, 40);
        for band in crate::overlay::outside(screen, at) {
            p.rect_filled(band, 0., egui::Color32::from_black_alpha(110));
        }
        p.rect_stroke(at, 0., egui::Stroke::new(2., red), egui::StrokeKind::Outside);

        let bar = toolbar_rect(screen, at);
        crate::layer::set_input_rect(ui.ctx(), bar);
        p.rect_filled(bar, 6., egui::Color32::from_gray(30));
        p.circle_filled(egui::pos2(bar.min.x + 16., bar.center().y), 6., if is_paused { egui::Color32::GRAY } else { red });
        let secs = (banked + since.map_or(std::time::Duration::ZERO, |t| t.elapsed())).as_secs();
        let clock = format!("{:02}:{:02}", secs / 60, secs % 60);
        p.text(egui::pos2(bar.min.x + 30., bar.center().y), egui::Align2::LEFT_CENTER, clock, egui::FontId::monospace(15.), egui::Color32::WHITE);
        let button = |i: f32| egui::Rect::from_min_size(egui::pos2(bar.max.x - 312. + i * 78., bar.min.y + 5.), egui::vec2(72., bar.height() - 10.));
        let (label, hint) = if is_paused { ("Resume", "Continue recording") } else { ("Pause", "Pause; the clip skips the gap") };
        if ui.put(button(0.), egui::Button::new(label)).on_hover_text(hint).clicked() {
            paused.store(!is_paused, Ordering::Relaxed);
        }
        for (i, (label, hint, act)) in [("Stop", "Save as MP4", STOP), ("GIF", "Save as GIF", GIF), ("Cancel", "Discard the clip", CANCEL)].into_iter().enumerate() {
            if ui.put(button(i as f32 + 1.), egui::Button::new(label)).on_hover_text(hint).clicked() {
                action.store(act, Ordering::Relaxed);
            }
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250)); // the clock
        if action.load(Ordering::Relaxed) == RUNNING { Step::Continue } else { Step::Done }
    })?;
    Ok(())
}

/// A 410x36 toolbar just below the region, else above it, else inside its bottom edge
/// (a region filling the screen leaves nowhere unrecorded).
fn toolbar_rect(screen: egui::Rect, at: egui::Rect) -> egui::Rect {
    let size = egui::vec2(410., 36.);
    let x = at.min.x.clamp(screen.min.x, (screen.max.x - size.x).max(screen.min.x));
    let y = if at.max.y + 8. + size.y <= screen.max.y {
        at.max.y + 8.
    } else if at.min.y - 8. - size.y >= screen.min.y {
        at.min.y - 8. - size.y
    } else {
        at.max.y - 8. - size.y
    };
    egui::Rect::from_min_size(egui::pos2(x, y), size)
}

/// A live KWin screencast of a region; dropping it ends the stream (with the connection).
struct Stream {
    serial: String,
    size: (u32, u32),
    _objects: (ZkdeScreencastStreamUnstableV1, ZkdeScreencastUnstableV1, Connection),
}

impl Stream {
    fn open(at: egui::Rect, scale: f32, origin: (i32, i32), cursor: bool) -> Res<Stream> {
        let conn = Connection::connect_to_env()?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
        let qh = queue.handle();
        let sc: ZkdeScreencastUnstableV1 = globals
            .bind(&qh, 3..=4, ())
            .map_err(|e| format!("KWin screencast unavailable ({e}); `make install` so loupe.desktop grants it"))?;
        let (w, h) = (even(at.width() * scale), even(at.height() * scale)); // H.264 4:2:0 needs even sizes
        let (x, y) = (at.min.x.round() as i32 + origin.0, at.min.y.round() as i32 + origin.1);
        let (lw, lh) = ((w as f32 / scale).round() as u32, (h as f32 / scale).round() as u32);
        let pointer = if cursor { POINTER_EMBEDDED } else { POINTER_HIDDEN };
        let s = sc.stream_region(x, y, lw, lh, scale as f64, pointer, &qh, ());
        let mut st = State::default();
        while st.node.is_none() {
            queue.blocking_dispatch(&mut st)?;
        }
        let serial = serial_of(st.node.take().unwrap()?)?;
        Ok(Stream { serial, size: (w, h), _objects: (s, sc, conn) })
    }
}

/// Picks the best available H.264 encoder for `size`: NVENC, then VA-API (AMD/Intel), then openh264.
fn select_encoder((w, h): (u32, u32), has: impl Fn(&str) -> bool) -> &'static [&'static str] {
    if (160..=4096).contains(&w) && (64..=4096).contains(&h) && has("nvh264enc") {
        &["nvh264enc"]
    } else if (64..=4096).contains(&w) && (64..=4096).contains(&h) && has("vah264enc") {
        &["vah264enc"]
    } else {
        &["openh264enc", "bitrate=8000000"]
    }
}

/// gst-launch arguments: PipeWire stream → H.264 (NVENC/VA-API when present; else openh264) → MP4.
fn pipeline(stream: &Stream, out: &Path, opts: &Options) -> Vec<String> {
    let enc = select_encoder(stream.size, |elem| {
        Command::new("gst-inspect-1.0").args(["--exists", elem]).status().is_ok_and(|s| s.success())
    });
    let src = ["pipewiresrc".to_string(), format!("target-object={}", stream.serial), "do-timestamp=true".into()];
    launch_args(&src, stream.size, enc, out, opts)
}

/// The gst-launch arguments for video source `src`, plus the audio branch `opts` asks for (Opus,
/// which mp4mux takes; system audio is the default output's monitor).
fn launch_args(src: &[String], (w, h): (u32, u32), enc: &[&str], out: &Path, opts: &Options) -> Vec<String> {
    let caps = match opts.fps {
        Some(f) => format!("video/x-raw,width={w},height={h},framerate={f}/1"),
        None => format!("video/x-raw,width={w},height={h}"),
    };
    let rate: &[&str] = if opts.fps.is_some() { &["videorate", "!"] } else { &[] };
    let mut args: Vec<String> = ["-e", "-q", "--no-position"].map(String::from).to_vec();
    args.extend(src.iter().cloned());
    args.extend(["!", "videoconvert", "!", "videoscale", "!"].map(String::from));
    args.extend(rate.iter().map(|s| s.to_string()));
    args.extend([caps, "!".into(), "queue".into(), "!".into()]);
    args.extend(enc.iter().map(|s| s.to_string()));
    args.extend(["!", "h264parse", "!", "mp4mux", "name=mux", "!", "filesink", &format!("location={}", out.display())].map(String::from));
    let system: &[&str] = &["pulsesrc", "device=@DEFAULT_MONITOR@"];
    let mic: &[&str] = &["pulsesrc"];
    let opus: &[&str] = &["audioconvert", "!", "audioresample", "!", "opusenc", "!", "mux."];
    let branch = |src: &[&str], tail: &[&str]| src.iter().chain(&["!", "queue", "!"]).chain(tail).map(|s| s.to_string()).collect::<Vec<_>>();
    match opts.audio {
        Audio::None => {}
        Audio::System => args.extend(branch(system, opus)),
        Audio::Mic => args.extend(branch(mic, opus)),
        Audio::Both => {
            args.extend(["audiomixer", "name=amix", "!"].iter().chain(opus).map(|s| s.to_string()));
            args.extend(branch(system, &["audioconvert", "!", "amix."]));
            args.extend(branch(mic, &["audioconvert", "!", "amix."]));
        }
    }
    args
}

/// pipewiresrc's target-object wants the node's object.serial; KWin reports the node id, and ids get
/// reused while serials keep counting, so they differ on a long-running session.
fn serial_of(node: u32) -> Res<String> {
    for _ in 0..20 {
        let out = Command::new("pw-cli").args(["info", &node.to_string()]).output()?;
        if let Some(serial) = parse_serial(&String::from_utf8_lossy(&out.stdout)) {
            return Ok(serial.to_string());
        }
        std::thread::sleep(std::time::Duration::from_millis(25)); // node may not be registered yet
    }
    Err(format!("PipeWire node {node} from KWin never appeared").into())
}

fn parse_serial(info: &str) -> Option<&str> {
    info.lines().find_map(|l| l.trim_start_matches(['*', ' ', '\t']).strip_prefix("object.serial = ")).map(|v| v.trim().trim_matches('"'))
}

fn even(px: f32) -> u32 {
    ((px.round() as u32) & !1).max(2)
}

/// `file://` URI with everything outside RFC 3986 unreserved characters and `/` percent-encoded.
fn file_uri(p: &Path) -> String {
    let mut uri = String::from("file://");
    for b in p.as_os_str().as_encoded_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => uri.push(*b as char),
            _ => uri.push_str(&format!("%{b:02X}")),
        }
    }
    uri
}

/// Shell for `notify_saved`: $1 icon, $2 title, $3 path, $4 its file URI. Detached, so the action
/// buttons keep working after loupe exits.
const NOTIFY_SH: &str = r#"case $(notify-send -a loupe -i "$1" -A open=Open -A folder="Show in folder" "$2" "$3") in
open) exec xdg-open "$3" ;;
folder) exec dbus-send --session --type=method_call --dest=org.freedesktop.FileManager1 /org/freedesktop/FileManager1 org.freedesktop.FileManager1.ShowItems array:string:"$4" string: ;;
esac"#;

/// A "saved" notification with Open and Show in folder buttons.
pub fn notify_saved(title: &str, icon: &str, path: &Path) {
    let uri = file_uri(path);
    let args = ["-c", NOTIFY_SH, "loupe-notify", icon, title, &path.display().to_string(), &uri];
    let spawned = Command::new("sh").args(args).stdin(Stdio::null()).stdout(Stdio::null()).spawn();
    if let Err(e) = spawned {
        eprintln!("loupe: notify: {e}");
    }
}

/// Fire-and-forget desktop notification for hotkey actions (OCR, QR, colour pick, errors).
pub fn notify_info(title: &str, body: &str) {
    let spawned = Command::new("notify-send")
        .args(["-a", "loupe", "--", title, body])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Err(e) = spawned {
        eprintln!("loupe: notify: {e}");
    }
}

#[derive(Default)]
struct State {
    node: Option<Result<u32, String>>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZkdeScreencastUnstableV1, ()> for State {
    fn event(_: &mut Self, _: &ZkdeScreencastUnstableV1, _: screencast::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZkdeScreencastStreamUnstableV1, ()> for State {
    fn event(st: &mut Self, _: &ZkdeScreencastStreamUnstableV1, e: stream::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            stream::Event::Created { node } => st.node = Some(Ok(node)),
            stream::Event::Failed { error } => st.node = Some(Err(error)),
            stream::Event::Closed => _ = st.node.get_or_insert(Err("KWin closed the stream".into())),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_recording_options() {
        let o = Options::from_conf("").unwrap();
        assert_eq!(o, Options { fps: None, cursor: true, audio: Audio::None, max_secs: None });
        let o = Options::from_conf("record_fps = 30\nrecord_cursor = false\nrecord_audio = both\nrecord_max_seconds = 90").unwrap();
        assert_eq!(o, Options { fps: Some(30), cursor: false, audio: Audio::Both, max_secs: Some(90) });
        assert!(Options::from_conf("record_cursor = yes").unwrap().cursor);
        for bad in ["record_fps = 0", "record_fps = 500", "record_fps = x", "record_audio = loud", "record_max_seconds = -1"] {
            assert!(Options::from_conf(bad).is_err(), "{bad:?}");
        }
    }

    /// Runs the real pipeline with test sources standing in for PipeWire and PulseAudio (CPU only,
    /// needs gstreamer + gst-plugins-good/bad): `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn launch_args_make_a_working_pipeline() {
        let dir = std::env::temp_dir().join(format!("loupe-gst-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = ["videotestsrc".to_string(), "num-buffers=30".into(), "is-live=true".into()];
        for (i, audio) in [Audio::None, Audio::System, Audio::Both].into_iter().enumerate() {
            let out = dir.join(format!("{i}.mp4"));
            let opts = Options { fps: Some(15), cursor: true, audio, max_secs: None };
            let args: Vec<String> = launch_args(&src, (320, 240), &["openh264enc"], &out, &opts)
                .into_iter()
                .flat_map(|a| match a.as_str() {
                    // gst-launch quotes each argument, so a replacement is several arguments.
                    "pulsesrc" => vec!["audiotestsrc".into(), "num-buffers=20".into(), "is-live=true".into()],
                    "device=@DEFAULT_MONITOR@" => vec!["wave=sine".into()],
                    _ => vec![a],
                })
                .collect();
            let ok = Command::new("gst-launch-1.0").args(&args).status().unwrap().success();
            let size = std::fs::metadata(&out).map_or(0, |m| m.len());
            let _ = std::fs::remove_file(&out);
            assert!(ok && size > 1000, "{audio:?}: ok {ok}, {size} bytes, args {args:?}");
        }
        let _ = std::fs::remove_dir(&dir);
    }

    /// Needs a live KWin session and authorization for zkde_screencast: `cargo test -- --ignored`.
    /// Records two top-left regions for about a second each and checks MP4s were written.
    #[test]
    #[ignore]
    fn records_a_region_end_to_end() {
        for (i, size) in [egui::vec2(64., 64.), egui::vec2(320., 180.)].into_iter().enumerate() {
            record_for_a_moment(size, i); // below NVENC's minimum (openh264), then NVENC
        }
    }

    /// Needs a live KWin session: `cargo test -- --ignored`. Records, pauses, resumes and stops
    /// through the real loop (no spotlight shown): two segments on one stream.
    #[test]
    #[ignore]
    fn pause_and_resume_make_two_segments() {
        let stream = Stream::open(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320., 180.)), 1., (0, 0), true).unwrap();
        let out = std::env::temp_dir().join(format!("loupe-pause-{}.mp4", std::process::id()));
        let (region, _) = mpsc::channel();
        let ui = Spotlight { region: Some(region), action: Arc::new(AtomicU8::new(RUNNING)), paused: Arc::new(AtomicBool::new(false)), thread: None };
        let (action, paused) = (ui.action.clone(), ui.paused.clone());
        std::thread::spawn(move || {
            let ms = |n| std::thread::sleep(std::time::Duration::from_millis(n));
            ms(1200);
            paused.store(true, Ordering::Relaxed);
            ms(800);
            paused.store(false, Ordering::Relaxed);
            ms(1200);
            action.store(STOP, Ordering::Relaxed);
        });
        let parts = record_parts(&ui, &stream, &out, &Options::from_conf("").unwrap()).unwrap().unwrap();
        assert_eq!(parts.len(), 2);
        join_parts(&parts, &out).unwrap();
        let size = std::fs::metadata(&out).map_or(0, |m| m.len());
        let _ = std::fs::remove_file(&out);
        assert!(size > 1000 && parts.iter().all(|p| !p.exists()), "{size} bytes");
    }

    fn record_for_a_moment(size: egui::Vec2, i: usize) {
        let stream = Stream::open(egui::Rect::from_min_size(egui::Pos2::ZERO, size), 1., (0, 0), true).unwrap();
        let out = std::env::temp_dir().join(format!("loupe-test-{}-{i}.mp4", std::process::id()));
        let mut child = Command::new("gst-launch-1.0").args(pipeline(&stream, &out, &Options::from_conf("").unwrap())).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1500));
        Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap();
        assert!(child.wait().unwrap().success());
        let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
        let _ = std::fs::remove_file(&out);
        assert!(size > 1000, "mp4 too small: {size} bytes");
    }

    /// Needs a live session: `cargo test -- --ignored`. Shows the spotlight for ~1 s, then cancels it.
    #[test]
    #[ignore]
    fn spotlight_runs_and_closes_on_cancel() {
        let action = Arc::new(AtomicU8::new(RUNNING));
        let a = action.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1000));
            a.store(CANCEL, Ordering::Relaxed);
        });
        let t = std::time::Instant::now();
        let at = egui::Rect::from_min_size(egui::pos2(200., 200.), egui::vec2(400., 300.));
        show_spotlight(&mut Gfx::new().unwrap(), at, 1., &action, &AtomicBool::new(false)).unwrap();
        let ms = t.elapsed().as_millis();
        assert!((1000..1600).contains(&ms), "closed after {ms} ms"); // within a clock tick of Cancel
    }

    #[test]
    fn toolbar_goes_below_then_above_then_inside() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000., 800.));
        let r = |x: f32, y: f32, w: f32, h: f32| egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h));
        assert_eq!(toolbar_rect(screen, r(100., 100., 300., 200.)).min, egui::pos2(100., 308.));
        assert_eq!(toolbar_rect(screen, r(100., 600., 300., 190.)).min, egui::pos2(100., 556.));
        assert_eq!(toolbar_rect(screen, screen).min, egui::pos2(0., 756.));
        assert_eq!(toolbar_rect(screen, r(900., 100., 100., 50.)).min.x, 590.); // kept on screen
    }

    /// Needs gst-launch-1.0 and ffmpeg: `cargo test -- --ignored`. Two paused-apart segments (one
    /// with a quote in its name) join into one MP4; a single segment is just moved.
    #[test]
    #[ignore]
    fn joins_segments_into_one_clip() {
        let dir = std::env::temp_dir().join(format!("loupe-join-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = ["videotestsrc".to_string(), "num-buffers=20".into()];
        let opts = Options::from_conf("record_fps = 10").unwrap();
        let parts: Vec<PathBuf> = ["a.part0.mp4", "it's.part1.mp4"].iter().map(|n| dir.join(n)).collect();
        for part in &parts {
            assert!(Command::new("gst-launch-1.0").args(launch_args(&src, (160, 120), &["openh264enc"], part, &opts)).status().unwrap().success());
        }
        let out = dir.join("clip.mp4");
        join_parts(&parts, &out).unwrap();
        let joined = std::fs::metadata(&out).unwrap().len();
        assert!(parts.iter().all(|p| !p.exists()), "segments are removed after joining");
        let single = dir.join("single.part0.mp4");
        assert!(Command::new("gst-launch-1.0").args(launch_args(&src, (160, 120), &["openh264enc"], &single, &opts)).status().unwrap().success());
        let one = std::fs::metadata(&single).unwrap().len();
        let out1 = dir.join("one.mp4");
        join_parts(std::slice::from_ref(&single), &out1).unwrap();
        assert_eq!(std::fs::metadata(&out1).unwrap().len(), one);
        assert!(joined > one, "joined {joined} vs one segment {one}");
        for f in [&out, &out1] {
            let _ = std::fs::remove_file(f);
        }
        let _ = std::fs::remove_dir(&dir);
    }

    /// Needs gst-launch-1.0 and ffmpeg: `cargo test -- --ignored`. Converts a synthetic test pattern.
    #[test]
    #[ignore]
    fn converts_mp4_to_gif() {
        let dir = std::env::temp_dir();
        let (mp4, gif) = (dir.join(format!("loupe-gif-{}.mp4", std::process::id())), dir.join(format!("loupe-gif-{}.gif", std::process::id())));
        let ok = Command::new("gst-launch-1.0")
            .args(["-q", "videotestsrc", "num-buffers=30", "!", "video/x-raw,width=320,height=180,framerate=30/1", "!", "videoconvert"])
            .args(["!", "openh264enc", "!", "h264parse", "!", "mp4mux", "!", "filesink", &format!("location={}", mp4.display())])
            .status()
            .unwrap()
            .success();
        assert!(ok);
        to_gif(&mp4, &gif).unwrap();
        let head = std::fs::read(&gif).unwrap();
        let _ = (std::fs::remove_file(&mp4), std::fs::remove_file(&gif));
        assert_eq!(&head[..6], b"GIF89a");
        assert_eq!(u16::from_le_bytes([head[6], head[7]]), 320); // logical screen width
    }

    #[test]
    fn parses_pw_cli_serial() {
        let info = "\tid: 98\n\tpermissions: rwxm\n*\tproperties:\n*\t\tobject.serial = \"1412\"\n*\t\tnode.name = \"kwin\"\n";
        assert_eq!(parse_serial(info), Some("1412"));
        assert_eq!(parse_serial("Error: \"unknown object\""), None);
    }

    #[test]
    fn even_sizes_and_file_uris() {
        assert_eq!((even(101.), even(100.4), even(0.)), (100, 100, 2));
        assert_eq!(file_uri(Path::new("/h/My Videos/a#1.mp4")), "file:///h/My%20Videos/a%231.mp4");
    }

    #[test]
    fn recorded_duration_excludes_paused_time() {
        let s = std::time::Duration::from_secs;
        let t0 = std::time::Instant::now();
        assert_eq!(recorded_duration(s(35), None, t0 + s(100)), s(35)); // paused: banked only, not double-counted
        assert_eq!(recorded_duration(s(35), Some(t0), t0 + s(10)), s(45)); // resumed: banked + active segment
    }

    #[test]
    fn join_parts_rejects_empty_recording() {
        let out = std::env::temp_dir().join("loupe-empty-join.mp4");
        assert_eq!(join_parts(&[], &out).unwrap_err().to_string(), "no recording captured");
    }

    #[test]
    fn selects_nvenc_then_vaapi_then_openh264() {
        let both = |e: &str| matches!(e, "nvh264enc" | "vah264enc");
        let va_only = |e: &str| e == "vah264enc";
        let none = |_: &str| false;
        assert_eq!(select_encoder((1920, 1080), both), ["nvh264enc"]);
        assert_eq!(select_encoder((1920, 1080), va_only), ["vah264enc"]);
        assert_eq!(select_encoder((128, 128), both), ["vah264enc"]); // below NVENC min width (160)
        assert_eq!(select_encoder((32, 32), both)[0], "openh264enc"); // below both mins
        assert_eq!(select_encoder((1920, 1080), none)[0], "openh264enc");
    }
}
