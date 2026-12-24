//! `loupe daemon`: keeps Wayland + EGL warm and serves the capture-and-select step over a Unix
//! socket, so a hotkey's overlay appears without the ~80 ms per-process NVIDIA driver start.
//! Clients do everything after selection (save, copy, OCR, pin, record) themselves.
//!
//! Protocol, one request per connection: client sends `<mode>\n`; daemon replies `cancel\n`,
//! `error <message>\n`, or `ok <action> <w> <h> <x> <y> <aw> <ah>\n` + w*h*4 bytes of RGBA, where
//! the crop is w x h pixels, x, y, aw, ah its logical rect on the output, and action what the
//! toolbar finished with (save, ocr, pin, record).
use crate::layer::Gfx;
use crate::overlay::Action;
use egui::{pos2, vec2, Rect};
use image::RgbaImage;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

type Res<T> = Result<T, Box<dyn std::error::Error>>;
type Picked = Option<(RgbaImage, Rect, Action)>;

const MAX_IMAGE_BYTES: usize = 512 * 1024 * 1024; // covers dual-8K RGBA while bounding untrusted headers

fn socket() -> std::io::Result<PathBuf> {
    crate::runtime_file("loupe.sock")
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
    eprintln!("loupe daemon ready on {}", path.display());
    for conn in listener.incoming() {
        let Ok(mut conn) = conn else { continue };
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
        let picked = crate::select(&mut gfx, mode);
        gfx.watch(None);
        let _ = write_reply(&mut conn, picked.as_ref().map_err(|e| e.to_string())); // client may be gone
        // A failed capture or surface may have left Wayland/EGL broken: exit, systemd restarts us clean.
        picked?;
    }
    Ok(())
}

/// Asks a running daemon to capture and select. Ok(None) when no daemon is listening.
pub fn request(mode: &str) -> Res<Option<Picked>> {
    let Ok(path) = socket() else { return Ok(None) };
    let Ok(mut s) = UnixStream::connect(path) else { return Ok(None) };
    writeln!(s, "{mode}")?;
    Ok(Some(read_reply(&mut BufReader::new(s))?))
}

fn write_reply(w: &mut impl Write, picked: Result<&Picked, String>) -> std::io::Result<()> {
    match picked {
        Ok(Some((img, at, action))) => {
            let (min, size) = (at.min, at.size());
            writeln!(w, "ok {} {} {} {} {} {} {}", action.name(), img.width(), img.height(), min.x, min.y, size.x, size.y)?;
            w.write_all(img.as_raw())
        }
        Ok(None) => writeln!(w, "cancel"),
        Err(e) => writeln!(w, "error {}", e.replace('\n', " ")),
    }
}

fn read_reply(r: &mut impl BufRead) -> Res<Picked> {
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut f = line.trim_end().splitn(2, ' ');
    match (f.next(), f.next()) {
        (Some("cancel"), _) => Ok(None),
        (Some("error"), msg) => Err(format!("daemon: {}", msg.unwrap_or("unknown error")).into()),
        (Some("ok"), Some(rest)) => {
            let parts: Vec<&str> = rest.split(' ').collect();
            let [action, ws, hs, xs, ys, aws, ahs] = parts[..] else {
                return Err(format!("bad daemon header {line:?}").into());
            };
            let action = Action::from_name(action).ok_or_else(|| format!("bad daemon action {action:?}"))?;
            let (w, h): (u32, u32) = (ws.parse()?, hs.parse()?);
            let [x, y, aw, ah]: [f32; 4] = [xs.parse()?, ys.parse()?, aws.parse()?, ahs.parse()?];
            if ![x, y, aw, ah].iter().all(|v| v.is_finite()) {
                return Err(format!("bad daemon rect {line:?}").into());
            }
            let len = (w as usize)
                .checked_mul(h as usize)
                .and_then(|n| n.checked_mul(4))
                .filter(|&n| n > 0 && n <= MAX_IMAGE_BYTES)
                .ok_or_else(|| format!("bad daemon image size {w}x{h}"))?;
            let mut raw = vec![0; len];
            r.read_exact(&mut raw)?;
            let img = RgbaImage::from_raw(w, h, raw).ok_or("bad daemon image")?;
            Ok(Some((img, Rect::from_min_size(pos2(x, y), vec2(aw, ah)), action)))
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
            let mut buf = Vec::new();
            write_reply(&mut buf, Ok(&Some((img.clone(), at, action)))).unwrap();
            let (got, got_at, got_action) = read_reply(&mut &buf[..]).unwrap().unwrap();
            assert_eq!((got.as_raw(), got_at, got_action), (img.as_raw(), at, action));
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
            "ok bogus 1 1 0 0 1 1\n",
            "ok save 0 1 0 0 1 1\n",
            "ok save -1 1 0 0 1 1\n",
            "ok save NaN 1 0 0 1 1\n",
            "ok save 1 1 NaN 0 1 1\n",
            "ok save 100000 100000 0 0 1 1\n",
        ] {
            assert!(read_reply(&mut bad.as_bytes()).is_err(), "{bad:?}");
        }
    }
}
