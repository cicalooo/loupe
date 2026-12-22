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
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

type Res<T> = Result<T, Box<dyn std::error::Error>>;
type Picked = Option<(RgbaImage, Rect, Action)>;

fn socket() -> PathBuf {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(dir).join("loupe.sock")
}

pub fn serve() -> Res<()> {
    let path = socket();
    let _ = std::fs::remove_file(&path); // left by a previous instance that died
    let listener = UnixListener::bind(&path)?;
    let mut gfx = Gfx::new()?;
    eprintln!("loupe daemon ready on {}", path.display());
    for conn in listener.incoming() {
        let mut conn = conn?;
        let mut mode = String::new();
        BufReader::new(&conn).read_line(&mut mode)?;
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
    let Ok(mut s) = UnixStream::connect(socket()) else { return Ok(None) };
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
            let (action, rest) = rest.split_once(' ').ok_or_else(|| format!("bad daemon header {line:?}"))?;
            let action = Action::from_name(action).ok_or_else(|| format!("bad daemon action {action:?}"))?;
            let n: Vec<f32> = rest.split(' ').map(str::parse).collect::<Result<_, _>>()?;
            let [w, h, x, y, aw, ah] = n[..] else { return Err(format!("bad daemon header {line:?}").into()) };
            let (w, h) = (w as u32, h as u32);
            let mut raw = vec![0; (w as usize) * (h as usize) * 4];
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
        assert!(read_reply(&mut &b"ok 1 1\n"[..]).is_err());
        assert!(read_reply(&mut &b"ok save 1 1\n"[..]).is_err());
        assert!(read_reply(&mut &b"ok bogus 1 1 0 0 1 1\n"[..]).is_err());
    }
}
