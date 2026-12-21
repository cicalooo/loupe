//! `loupe record`: stream the selected region through KWin's zkde_screencast (restricted like
//! ScreenShot2, so no portal prompt) into GStreamer → H.264 MP4. Running `loupe record` again stops
//! it; the clip's file URI then lands on the clipboard.
use smithay_client_toolkit::reexports::client::{
    globals::{registry_queue_init, GlobalListContents},
    protocol::wl_registry,
    Connection, Dispatch, QueueHandle,
};
use std::path::{Path, PathBuf};
use std::process::Command;
use wayland_protocols_plasma::screencast::v1::client::{
    zkde_screencast_stream_unstable_v1::{self as stream, ZkdeScreencastStreamUnstableV1},
    zkde_screencast_unstable_v1::{self as screencast, ZkdeScreencastUnstableV1},
};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const POINTER_EMBEDDED: u32 = 2; // draw the cursor into the clip: repro videos need it

fn pidfile() -> PathBuf {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    Path::new(&dir).join("loupe-record.pid")
}

/// If a recording is running, ask it to finish (SIGINT makes `gst-launch -e` write the MP4 index).
/// Returns whether one was running.
pub fn stop_running() -> bool {
    let Ok(pid) = std::fs::read_to_string(pidfile()) else { return false };
    let pid = pid.trim();
    // PIDs get reused: only signal it if it is still our encoder.
    if std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == "gst-launch-1.0") {
        return Command::new("kill").args(["-INT", pid]).status().is_ok_and(|s| s.success());
    }
    let _ = std::fs::remove_file(pidfile());
    false
}

/// Records `at` (logical points on the output) at `scale` physical px per point until stopped.
// shortcut: assumes the captured output sits at the compositor origin (single monitor); add the
// output's logical position when multi-monitor capture lands.
pub fn start(at: egui::Rect, scale: f32, out: &Path) -> Res<()> {
    let stream = Stream::open(at, scale)?;
    let args = pipeline(&stream, out);
    let child = Command::new("gst-launch-1.0").args(&args).spawn()?;
    std::fs::write(pidfile(), child.id().to_string())?;

    // The encoder's exit ends the process; until then the main thread shows the region frame.
    let out = out.to_path_buf();
    std::thread::spawn(move || {
        let code = finish(child, &out).map_or_else(|e| { eprintln!("loupe: {e}"); 1 }, |()| 0);
        std::process::exit(code); // also drops the stream and frame surface with the connection
    });
    const B: f32 = 3.; // frame thickness in points, drawn just outside the streamed region
    let outer = at.expand(B);
    let px = [(outer.width() * scale).round() as u32, (outer.height() * scale).round() as u32];
    let [x, y, w, h] = [outer.min.x, outer.min.y, outer.width(), outer.height()].map(|v| v.round() as i32);
    crate::layer::run(px, crate::layer::Place::Frame([x, y, w, h]), |_| (), |ui, _| {
        let stroke = egui::Stroke::new(2., egui::Color32::from_rgb(230, 40, 40));
        ui.painter().rect_stroke(ui.max_rect(), 0., stroke, egui::StrokeKind::Inside);
        crate::layer::Step::Continue
    })?;
    let _keep_streaming = stream;
    loop {
        std::thread::park(); // the frame was closed by the compositor; keep waiting for the encoder
    }
}

/// A live KWin screencast of a region; dropping it ends the stream (with the connection).
struct Stream {
    serial: String,
    size: (u32, u32),
    _objects: (ZkdeScreencastStreamUnstableV1, ZkdeScreencastUnstableV1, Connection),
}

impl Stream {
    fn open(at: egui::Rect, scale: f32) -> Res<Stream> {
        let conn = Connection::connect_to_env()?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
        let qh = queue.handle();
        let sc: ZkdeScreencastUnstableV1 = globals
            .bind(&qh, 3..=4, ())
            .map_err(|e| format!("KWin screencast unavailable ({e}); `make install` so loupe.desktop grants it"))?;
        let (w, h) = (even(at.width() * scale), even(at.height() * scale)); // H.264 4:2:0 needs even sizes
        let (x, y) = (at.min.x.round() as i32, at.min.y.round() as i32);
        let (lw, lh) = ((w as f32 / scale).round() as u32, (h as f32 / scale).round() as u32);
        let s = sc.stream_region(x, y, lw, lh, scale as f64, POINTER_EMBEDDED, &qh, ());
        let mut st = State::default();
        while st.node.is_none() {
            queue.blocking_dispatch(&mut st)?;
        }
        let serial = serial_of(st.node.take().unwrap()?)?;
        Ok(Stream { serial, size: (w, h), _objects: (s, sc, conn) })
    }
}

/// gst-launch arguments: PipeWire stream → H.264 (NVENC when present, encode only; else openh264) → MP4.
fn pipeline(stream: &Stream, out: &Path) -> Vec<String> {
    let (w, h) = stream.size;
    let fits_nvenc = (160..=4096).contains(&w) && (64..=4096).contains(&h); // nvh264enc caps limits
    let nvenc = fits_nvenc && Command::new("gst-inspect-1.0").args(["--exists", "nvh264enc"]).status().is_ok_and(|s| s.success());
    let enc: &[&str] = if nvenc { &["nvh264enc"] } else { &["openh264enc", "bitrate=8000000"] };
    let mut args: Vec<String> = ["-e", "-q", "--no-position", "pipewiresrc", &format!("target-object={}", stream.serial), "do-timestamp=true"]
        .into_iter()
        .chain(["!", "videoconvert", "!", "videoscale", "!", &format!("video/x-raw,width={w},height={h}"), "!", "queue", "!"])
        .map(String::from)
        .collect();
    args.extend(enc.iter().map(|s| s.to_string()));
    args.extend(["!", "h264parse", "!", "mp4mux", "!", "filesink", &format!("location={}", out.display())].map(String::from));
    args
}

fn finish(mut child: std::process::Child, out: &Path) -> Res<()> {
    let status = child.wait();
    let _ = std::fs::remove_file(pidfile());
    if !status?.success() {
        return Err("gst-launch-1.0 failed (see its error above)".into());
    }
    crate::copy("text/uri-list", format!("{}\r\n", file_uri(out)).as_bytes())?;
    notify("Recording saved", &out.display().to_string());
    println!("{}", out.display());
    Ok(())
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

fn notify(title: &str, body: &str) {
    let _ = Command::new("notify-send").args(["-a", "loupe", "-i", "media-record", title, body]).spawn();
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

    /// Needs a live KWin session and authorization for zkde_screencast: `cargo test -- --ignored`.
    /// Records two top-left regions for about a second each and checks MP4s were written.
    #[test]
    #[ignore]
    fn records_a_region_end_to_end() {
        for (i, size) in [egui::vec2(64., 64.), egui::vec2(320., 180.)].into_iter().enumerate() {
            record_for_a_moment(size, i); // below NVENC's minimum (openh264), then NVENC
        }
    }

    fn record_for_a_moment(size: egui::Vec2, i: usize) {
        let stream = Stream::open(egui::Rect::from_min_size(egui::Pos2::ZERO, size), 1.).unwrap();
        let out = std::env::temp_dir().join(format!("loupe-test-{}-{i}.mp4", std::process::id()));
        let mut child = Command::new("gst-launch-1.0").args(pipeline(&stream, &out)).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1500));
        Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap();
        assert!(child.wait().unwrap().success());
        let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
        let _ = std::fs::remove_file(&out);
        assert!(size > 1000, "mp4 too small: {size} bytes");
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
}
