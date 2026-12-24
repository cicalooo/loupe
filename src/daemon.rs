//! `loupe daemon`: keeps Wayland + EGL warm and serves the capture-and-select step over a Unix
//! socket, so a hotkey's overlay appears without the ~80 ms per-process NVIDIA driver start.
//! Clients do everything after selection (save, copy, OCR, pin, record) themselves.
//!
//! Protocol, one request per connection: client sends `<mode>\n`; daemon replies `cancel\n`,
//! `error <message>\n`, or `ok <action> <w> <h> <x> <y> <aw> <ah> <scale> <ox> <oy>\n` + w*h*4
//! bytes of RGBA (omitted with `w=0 h=0` for `record`).
use crate::layer::Gfx;
use crate::overlay::Action;
use crate::Picked;
use egui::{pos2, vec2, Rect};
use image::RgbaImage;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const MAX_IMAGE_BYTES: usize = 512 * 1024 * 1024; // covers dual-8K RGBA while bounding untrusted headers

fn socket() -> std::io::Result<PathBuf> {
    crate::runtime_file("loupe.sock")
}

struct ClearBusy(Arc<AtomicBool>);

impl Drop for ClearBusy {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Accepts connections continuously, immediately replying `cancel` while an overlay is already open
/// so double-tapping a hotkey does not queue a surprise second overlay.
fn spawn_acceptor(listener: UnixListener, busy: Arc<AtomicBool>) -> mpsc::Receiver<UnixStream> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            if busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
                let _ = writeln!(conn, "cancel");
                continue;
            }
            if tx.send(conn).is_err() {
                busy.store(false, Ordering::Release);
                break;
            }
        }
    });
    rx
}

pub fn serve() -> Res<()> {
    use std::os::unix::fs::PermissionsExt;
    let path = socket()?;
    if UnixStream::connect(&path).is_ok() {
        return Err(format!("loupe daemon is already running on {}", path.display()).into());
    }
    let _ = std::fs::remove_file(&path); // left by a previous instance that died
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let mut gfx = Gfx::new()?;
    let busy = Arc::new(AtomicBool::new(false));
    let rx = spawn_acceptor(listener, busy.clone());
    eprintln!("loupe daemon ready on {}", path.display());
    for mut conn in rx {
        let _guard = ClearBusy(busy.clone());
        let _ = conn.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        let mut mode = String::new();
        if BufReader::new(&conn).take(64).read_line(&mut mode).is_err() {
            continue; // client disconnected or timed out before sending a mode
        }
        let _ = conn.set_read_timeout(None);
        let mode = mode.trim();
        if !matches!(mode, "region" | "annotate" | "ocr" | "pin" | "record" | "color" | "qr") {
            let _ = writeln!(conn, "error unknown mode {mode:?}");
            continue;
        }
        gfx.watch(Some(conn.as_raw_fd())); // a killed client cancels its overlay
        let picked = crate::select(&mut gfx, mode, None);
        gfx.watch(None);
        let _ = write_reply(&mut conn, picked.as_ref().map_err(|e| e.to_string())); // client may be gone
        // A failed capture or surface may have left Wayland/EGL broken: exit, systemd restarts us clean.
        picked?;
    }
    Ok(())
}

/// Asks a running daemon to capture and select. Ok(None) when no daemon is listening.
pub fn request(mode: &str) -> Res<Option<Option<Picked>>> {
    let Ok(path) = socket() else { return Ok(None) };
    let Ok(mut s) = UnixStream::connect(path) else { return Ok(None) };
    writeln!(s, "{mode}")?;
    Ok(Some(read_reply(&mut BufReader::new(s))?))
}

fn write_reply(w: &mut impl Write, picked: Result<&Option<Picked>, String>) -> std::io::Result<()> {
    match picked {
        Ok(Some(p)) => {
            let (min, size) = (p.at.min, p.at.size());
            let (rw, rh) = p.img.as_ref().map_or((0, 0), |im| (im.width(), im.height()));
            writeln!(
                w,
                "ok {} {} {} {} {} {} {} {} {} {}",
                p.action.name(),
                rw,
                rh,
                min.x,
                min.y,
                size.x,
                size.y,
                p.scale,
                p.origin.0,
                p.origin.1
            )?;
            if let Some(im) = &p.img {
                w.write_all(im.as_raw())?;
            }
            Ok(())
        }
        Ok(None) => writeln!(w, "cancel"),
        Err(e) => writeln!(w, "error {}", e.replace('\n', " ")),
    }
}

fn read_reply(r: &mut impl BufRead) -> Res<Option<Picked>> {
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut f = line.trim_end().splitn(2, ' ');
    match (f.next(), f.next()) {
        (Some("cancel"), _) => Ok(None),
        (Some("error"), msg) => Err(format!("daemon: {}", msg.unwrap_or("unknown error")).into()),
        (Some("ok"), Some(rest)) => {
            let parts: Vec<&str> = rest.split(' ').collect();
            let [action, ws, hs, xs, ys, aws, ahs, ss, oxs, oys] = parts[..] else {
                return Err(format!("bad daemon header {line:?}").into());
            };
            let action = Action::from_name(action).ok_or_else(|| format!("bad daemon action {action:?}"))?;
            let (w, h): (u32, u32) = (ws.parse()?, hs.parse()?);
            let [x, y, aw, ah, scale]: [f32; 5] = [xs.parse()?, ys.parse()?, aws.parse()?, ahs.parse()?, ss.parse()?];
            let (ox, oy): (i32, i32) = (oxs.parse()?, oys.parse()?);
            if ![x, y, aw, ah, scale].iter().all(|v| v.is_finite()) || scale <= 0. {
                return Err(format!("bad daemon rect {line:?}").into());
            }
            let img = if action == Action::Record && w == 0 && h == 0 {
                None
            } else {
                let len = (w as usize)
                    .checked_mul(h as usize)
                    .and_then(|n| n.checked_mul(4))
                    .filter(|&n| n > 0 && n <= MAX_IMAGE_BYTES)
                    .ok_or_else(|| format!("bad daemon image size {w}x{h}"))?;
                let mut raw = vec![0; len];
                r.read_exact(&mut raw)?;
                Some(RgbaImage::from_raw(w, h, raw).ok_or("bad daemon image")?)
            };
            Ok(Some(Picked { img, at: Rect::from_min_size(pos2(x, y), vec2(aw, ah)), scale, origin: (ox, oy), action }))
        }
        _ => Err(format!("bad daemon reply {line:?}").into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_round_trips() {
        let img = RgbaImage::from_fn(3, 2, |x, y| image::Rgba([x as u8, y as u8, 7, 255]));
        let at = Rect::from_min_size(pos2(10.5, 20.), vec2(2.4, 1.6));
        for action in Action::ALL {
            let p = Picked { img: (action != Action::Record).then(|| img.clone()), at, scale: 1.25, origin: (1920, -100), action };
            let mut buf = Vec::new();
            write_reply(&mut buf, Ok(&Some(p))).unwrap();
            let got = read_reply(&mut &buf[..]).unwrap().unwrap();
            assert_eq!((got.at, got.scale, got.origin, got.action), (at, 1.25, (1920, -100), action));
            if action == Action::Record {
                assert!(got.img.is_none());
            } else {
                assert_eq!(got.img.unwrap().as_raw(), img.as_raw());
            }
        }

        let mut buf = Vec::new();
        write_reply(&mut buf, Ok(&None)).unwrap();
        assert!(read_reply(&mut &buf[..]).unwrap().is_none());

        let mut buf = Vec::new();
        write_reply(&mut buf, Err("no\ncapture".into())).unwrap();
        assert_eq!(read_reply(&mut &buf[..]).unwrap_err().to_string(), "daemon: no capture");
        for bad in [
            "ok 1 1\n",
            "ok save 1 1\n",
            "ok bogus 1 1 0 0 1 1 1 0 0\n",
            "ok save 0 0 0 0 1 1 1 0 0\n",
            "ok save 0 1 0 0 1 1 1 0 0\n",
            "ok save -1 1 0 0 1 1 1 0 0\n",
            "ok save NaN 1 0 0 1 1 1 0 0\n",
            "ok save 1 1 NaN 0 1 1 1 0 0\n",
            "ok save 1 1 0 0 1 1 0 0 0\n",
            "ok save 1 1 0 0 1 1 NaN 0 0\n",
            "ok save 100000 100000 0 0 1 1 1 0 0\n",
        ] {
            assert!(read_reply(&mut bad.as_bytes()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn concurrent_request_while_busy_gets_immediate_cancel() {
        let path = std::env::temp_dir().join(format!("loupe-daemon-test-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let busy = Arc::new(AtomicBool::new(false));
        let rx = spawn_acceptor(listener, busy.clone());

        let _c1 = UnixStream::connect(&path).unwrap();
        let conn1 = rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
        assert!(busy.load(Ordering::Acquire));

        let c2 = UnixStream::connect(&path).unwrap();
        let mut reply = String::new();
        BufReader::new(c2).read_line(&mut reply).unwrap();
        assert_eq!(reply, "cancel\n");

        drop(conn1);
        busy.store(false, Ordering::Release);
        let _c3 = UnixStream::connect(&path).unwrap();
        let _conn3 = rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap();

        drop(rx);
        let _ = std::fs::remove_file(&path);
    }
}
