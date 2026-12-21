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
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let sc: ZkdeScreencastUnstableV1 = globals
        .bind(&qh, 3..=4, ())
        .map_err(|e| format!("KWin screencast unavailable ({e}); `make install` so loupe.desktop grants it"))?;
    let (w, h) = (even(at.width() * scale), even(at.height() * scale));
    let s = sc.stream_region(
        at.min.x.round() as i32,
        at.min.y.round() as i32,
        (w as f32 / scale).round() as u32,
        (h as f32 / scale).round() as u32,
        scale as f64,
        POINTER_EMBEDDED,
        &qh,
        (),
    );
    let mut st = State::default();
    while st.node.is_none() {
        queue.blocking_dispatch(&mut st)?;
    }
    let node = st.node.take().unwrap()?;

    // NVENC when present (video encode only), else software openh264 at a sane bitrate.
    let nvenc = Command::new("gst-inspect-1.0").args(["--exists", "nvh264enc"]).status().is_ok_and(|s| s.success());
    let enc: &[&str] = if nvenc { &["nvh264enc"] } else { &["openh264enc", "bitrate=8000000"] };
    let caps = format!("video/x-raw,width={w},height={h}"); // H.264 4:2:0 needs even sizes
    let location = format!("location={}", out.display());
    let mut args: Vec<String> = ["-e", "-q", "pipewiresrc", &format!("path={node}"), "do-timestamp=true", "!", "videoconvert", "!"]
        .into_iter()
        .chain(["videoscale", "!", &caps, "!", "queue", "!"])
        .map(String::from)
        .collect();
    args.extend(enc.iter().map(|s| s.to_string()));
    args.extend(["!", "h264parse", "!", "mp4mux", "!", "filesink", &location].map(String::from));

    let mut child = Command::new("gst-launch-1.0").args(&args).spawn()?;
    std::fs::write(pidfile(), child.id().to_string())?;
    notify("Recording", "Run loupe record again to stop.");
    let status = child.wait();
    let _ = std::fs::remove_file(pidfile());
    s.close();
    sc.destroy();
    conn.flush()?;
    if !status?.success() {
        return Err("gst-launch-1.0 failed; run it with the same pipeline to see why".into());
    }
    crate::copy("text/uri-list", format!("{}\r\n", file_uri(out)).as_bytes())?;
    notify("Recording saved", &out.display().to_string());
    println!("{}", out.display());
    Ok(())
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

    #[test]
    fn even_sizes_and_file_uris() {
        assert_eq!((even(101.), even(100.4), even(0.)), (100, 100, 2));
        assert_eq!(file_uri(Path::new("/h/My Videos/a#1.mp4")), "file:///h/My%20Videos/a%231.mp4");
    }
}
