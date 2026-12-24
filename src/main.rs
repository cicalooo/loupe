mod capture;
mod daemon;
mod icons;
mod layer;
mod markup;
mod overlay;
mod pin;
mod record;
mod redact;

use overlay::Action;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, GrayImage, ImageEncoder, RgbaImage};
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const USAGE: &str = "usage: loupe [region|annotate|ocr [LANGS]|pin|record|color|qr|window|last|full|daemon] [--delay SECONDS]\n  LANGS: tesseract languages, e.g. eng+deu (default: tesseract's, eng)\n  --delay: wait 1-60 s before capturing (open a menu meanwhile)";

fn main() {
    let Some((mode, langs, delay)) = parse_args(std::env::args().skip(1).collect()) else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    if let Err(e) = run(&mode, langs.as_deref(), delay) {
        eprintln!("loupe: {e}");
        std::process::exit(1);
    }
}

/// `[MODE [LANGS]] [--delay N]` → mode (default region), OCR languages, delay seconds.
fn parse_args(mut args: Vec<String>) -> Option<(String, Option<String>, u64)> {
    let mut delay = 0;
    if let Some(i) = args.iter().position(|a| a == "--delay") {
        delay = args.get(i + 1)?.parse().ok().filter(|d| (1..=60).contains(d))?;
        args.drain(i..i + 2);
    }
    let mut args = args.into_iter();
    let mode = args.next().unwrap_or_else(|| "region".into());
    let langs = args.next();
    let valid_mode = matches!(mode.as_str(), "region" | "annotate" | "ocr" | "pin" | "record" | "color" | "qr" | "window" | "last" | "full" | "daemon");
    let ok = valid_mode && args.next().is_none() && langs.as_deref().is_none_or(|l| mode == "ocr" && valid_langs(l));
    ok.then_some((mode, langs, delay))
}

/// Tesseract language list like `eng` or `eng+deu+chi_sim`.
fn valid_langs(l: &str) -> bool {
    l.split('+').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

fn run(mode: &str, langs: Option<&str>, delay: u64) -> Res<()> {
    if mode == "daemon" {
        return daemon::serve();
    }
    if mode == "record" && record::stop_running() {
        return Ok(()); // this invocation was the "stop" press
    }
    std::thread::sleep(std::time::Duration::from_secs(delay));
    let spotlight = (mode == "record").then(record::prepare); // warm its graphics during selection
    let (img, at, action) = if mode == "full" {
        (capture_rgba()?, None, Action::Save)
    } else if mode == "window" {
        let Some(shot) = capture::pick_window()? else {
            return Ok(()); // Esc in KWin's picker
        };
        (RgbaImage::from_raw(shot.width, shot.height, shot.rgba).ok_or("capture size mismatch")?, None, Action::Save)
    } else if mode == "last" {
        let img = capture_rgba()?;
        let saved = runtime_file("loupe-last").ok().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        let (x, y, w, h) = parse_crop(&saved, img.dimensions()).ok_or("no previous region (select one first)")?;
        (image::imageops::crop_imm(&img, x, y, w, h).to_image(), None, Action::Save)
    } else {
        // The daemon (if running) has graphics warm; otherwise pay the startup here.
        let picked = match daemon::request(mode)? {
            Some(reply) => reply,
            None => select(&mut layer::Gfx::new()?, mode)?,
        };
        let Some((img, at, action)) = picked else {
            return Ok(()); // cancelled
        };
        (img, Some(at), action)
    };
    if let (Some(at), Action::Record) = (at, action) {
        // shortcut: from the toolbar the spotlight warms up only now (~100 ms without dim, overlapping
        // the stream setup); warming it during every region selection would cost a GPU context each time.
        let spotlight = spotlight.unwrap_or_else(record::prepare);
        let path = out_path("VIDEOS", "Videos", "Screencasts", "mp4")?;
        let opts = record::Options::from_conf(&read_config())?;
        return record::start(spotlight, at, img.width() as f32 / at.width(), &path, &opts);
    }
    if action == Action::Color {
        let [r, g, b, _] = img.get_pixel(0, 0).0;
        let hex = format!("#{r:02x}{g:02x}{b:02x}");
        println!("{hex}");
        return copy("text/plain;charset=utf-8", hex.as_bytes());
    }
    if action == Action::Ocr {
        let g = ocr_prep(&img);
        let png = encode_png(&g, g.width(), g.height(), ExtendedColorType::L8)?;
        let mut args = vec!["stdin", "stdout", "--dpi", "300"];
        if let Some(l) = langs {
            args.extend(["-l", l]);
        }
        let text = pipe_through("tesseract", &args, &png)?;
        let text = String::from_utf8_lossy(&text);
        let text = text.trim();
        if text.is_empty() {
            return Err("no text recognized".into());
        }
        println!("{text}");
        return copy("text/plain;charset=utf-8", text.as_bytes());
    }
    let png = encode_png(&img, img.width(), img.height(), ExtendedColorType::Rgba8)?;
    if action == Action::Qr {
        let text = read_codes(&png)?;
        println!("{text}");
        return copy("text/plain;charset=utf-8", text.as_bytes());
    }
    if let (Some(at), Action::Pin) = (at, action) {
        return pin::show(&img, at, &png);
    }
    let conf = read_config();
    copy("image/png", &png)?; // PNG on the clipboard whatever the file format: what apps accept
    if config_flag(&conf, "copy_only") {
        return Ok(());
    }
    let (ext, file) = match config_value(&conf, "format").unwrap_or("png") {
        "png" => ("png", png),
        "jpg" | "jpeg" => ("jpg", encode_jpeg(&img)?),
        "webp" => ("webp", encode_webp(&img)?),
        f => return Err(format!("loupe.conf: unknown format {f:?} (png, jpg or webp)").into()),
    };
    let home = std::env::var("HOME")?;
    let path = match config_value(&conf, "save_dir") {
        Some(d) => timestamped(&expand_home(d, &home).ok_or("loupe.conf: save_dir must be absolute or start with ~/")?, ext)?,
        None => out_path("PICTURES", "Pictures", "Screenshots", ext)?,
    };
    std::fs::write(&path, &file)?;
    if config_flag(&conf, "notify") {
        record::notify_saved("Screenshot saved", &path.display().to_string(), &path); // the shot is its own icon
    }
    println!("{}", path.display());
    Ok(())
}

/// A new timestamped file path in `<XDG_<kind>_DIR>/<sub>/`, creating the folder.
fn out_path(kind: &str, fallback: &str, sub: &str, ext: &str) -> Res<std::path::PathBuf> {
    let home = std::env::var("HOME")?;
    let config = std::env::var("XDG_CONFIG_HOME").unwrap_or_else(|_| format!("{home}/.config"));
    let user_dirs = std::fs::read_to_string(format!("{config}/user-dirs.dirs")).ok();
    timestamped(&user_dir(&home, user_dirs.as_deref(), kind, fallback).join(sub), ext)
}

/// `<dir>/loupe-<unix ms>.<ext>`, creating `dir`.
fn timestamped(dir: &std::path::Path, ext: &str) -> Res<std::path::PathBuf> {
    std::fs::create_dir_all(dir)?;
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    Ok(dir.join(format!("loupe-{ts}.{ext}")))
}

/// `~/x` or `$HOME/x` under `home`, an absolute path as is; None for a relative one.
fn expand_home(p: &str, home: &str) -> Option<std::path::PathBuf> {
    let rest = p.strip_prefix("~/").or_else(|| p.strip_prefix("$HOME/"));
    let p = rest.map_or_else(|| p.to_string(), |r| format!("{home}/{r}"));
    p.starts_with('/').then(|| p.into())
}

/// `XDG_<kind>_DIR` from user-dirs.dirs (`"$HOME/..."` or absolute), else `~/<fallback>`.
fn user_dir(home: &str, user_dirs: Option<&str>, kind: &str, fallback: &str) -> std::path::PathBuf {
    let key = format!("XDG_{kind}_DIR=");
    user_dirs
        .into_iter()
        .flat_map(str::lines)
        .find_map(|l| l.trim().strip_prefix(key.as_str()))
        .map(|v| v.trim_matches('"').replace("$HOME", home))
        .filter(|v| v.starts_with('/'))
        .map_or_else(|| std::path::Path::new(home).join(fallback), Into::into)
}

fn capture_rgba() -> Res<RgbaImage> {
    let shot = capture::active_screen()?;
    Ok(RgbaImage::from_raw(shot.width, shot.height, shot.rgba).ok_or("capture size mismatch")?)
}

/// Capture, let the user select (and annotate), and return the finished crop with its logical
/// on-screen rect and what to do with it. None if cancelled.
///
/// `region` shows the toolbar after the drag (or confirms on release with `capture_on_release = true`
/// in ~/.config/loupe/loupe.conf); `annotate` always shows it; `ocr`, `pin`, `record` confirm on release.
pub fn select(gfx: &mut layer::Gfx, mode: &str) -> Res<Option<(RgbaImage, egui::Rect, Action)>> {
    let mut img = capture_rgba()?;
    let fixed = match mode {
        "ocr" => Some(Action::Ocr),
        "pin" => Some(Action::Pin),
        "record" => Some(Action::Record),
        "color" => Some(Action::Color),
        "qr" => Some(Action::Qr),
        _ => None,
    };
    let instant = fixed.is_some() || (mode == "region" && config_flag(&read_config(), "capture_on_release"));
    let Some(sel) = overlay::select(gfx, &img, instant, mode == "color")? else {
        return Ok(None);
    };
    let (x, y, w, h) = sel.crop;
    if action_keeps_region(sel.action) && let Ok(p) = runtime_file("loupe-last") {
        let _ = std::fs::write(p, format!("{x} {y} {w} {h}\n")); // for `loupe last`
    }
    let action = if sel.action == Action::Color { Action::Color } else { fixed.unwrap_or(sel.action) }; // C works in every mode
    if !matches!(action, Action::Record | Action::Color) && !sel.pixelate.is_empty() {
        markup::pixelate_all(&mut img, &sel.pixelate);
    }
    let mut img = image::imageops::crop_imm(&img, x, y, w, h).to_image();
    if !matches!(action, Action::Record | Action::Color) && let Some(layer) = sel.marks {
        markup::blend_premul(&mut img, &layer);
    }
    Ok(Some((img, sel.at, action)))
}

fn action_keeps_region(a: Action) -> bool {
    a != Action::Color // a 1×1 colour pick is no region to repeat
}

/// `x y w h` from the last-region file, if it still fits a `size` screen.
fn parse_crop(s: &str, (sw, sh): (u32, u32)) -> Option<markup::Crop> {
    let v: Vec<u32> = s.split_whitespace().map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let [x, y, w, h] = v[..] else { return None };
    (w > 0 && h > 0 && x.checked_add(w)? <= sw && y.checked_add(h)? <= sh).then_some((x, y, w, h))
}

/// A file in `$XDG_RUNTIME_DIR` (per-user, cleared at logout), or a private 0700 per-UID folder under /tmp.
pub fn runtime_file(name: &str) -> std::io::Result<std::path::PathBuf> {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") && dir.starts_with('/') {
        return Ok(std::path::Path::new(&dir).join(name));
    }
    let uid = unsafe { libc::geteuid() };
    Ok(private_runtime_dir(std::path::Path::new("/tmp"), uid)?.join(name))
}

/// Creates or verifies a non-symlink 0700 directory `<base>/loupe-<uid>` owned by `uid`.
fn private_runtime_dir(base: &std::path::Path, uid: u32) -> std::io::Result<std::path::PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    let dir = base.join(format!("loupe-{uid}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = std::fs::symlink_metadata(&dir)?;
    if !meta.file_type().is_dir() || meta.uid() != uid {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, format!("{} is not a private directory owned by uid {uid}", dir.display())));
    }
    if meta.mode() & 0o777 != 0o700 {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

/// `$XDG_CONFIG_HOME/loupe/loupe.conf` (or ~/.config/...), empty if missing. Read per selection, so
/// edits apply without restarting the daemon.
fn read_config() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let dir = std::env::var("XDG_CONFIG_HOME").unwrap_or_else(|_| format!("{home}/.config"));
    std::fs::read_to_string(format!("{dir}/loupe/loupe.conf")).unwrap_or_default()
}

/// The value of the last `key = value` line; `#` starts a comment.
fn config_value<'a>(conf: &'a str, key: &str) -> Option<&'a str> {
    conf.lines()
        .filter_map(|l| l.split('#').next()?.split_once('='))
        .rfind(|(k, _)| k.trim() == key)
        .map(|(_, v)| v.trim())
}

/// `key = true` (or yes/1/on).
fn config_flag(conf: &str, key: &str) -> bool {
    config_value(conf, key).is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "1" | "on"))
}

fn encode_png(raw: &[u8], w: u32, h: u32, color: ExtendedColorType) -> Res<Vec<u8>> {
    let mut out = Vec::new();
    // Fast compression: encode time is on the hotkey's critical path; disk is cheap.
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive).write_image(raw, w, h, color)?;
    Ok(out)
}

fn encode_jpeg(img: &RgbaImage) -> Res<Vec<u8>> {
    let rgb: Vec<u8> = img.pixels().flat_map(|p| [p[0], p[1], p[2]]).collect(); // screens are opaque
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92).write_image(&rgb, img.width(), img.height(), ExtendedColorType::Rgb8)?;
    Ok(out)
}

fn encode_webp(img: &RgbaImage) -> Res<Vec<u8>> {
    let mut out = Vec::new(); // lossless: the only WebP the image crate writes
    image::codecs::webp::WebPEncoder::new_lossless(&mut out).write_image(img.as_raw(), img.width(), img.height(), ExtendedColorType::Rgba8)?;
    Ok(out)
}

/// The QR codes and barcodes zbar finds in a PNG, one per line.
fn read_codes(png: &[u8]) -> Res<String> {
    let mut child = Command::new("zbarimg")
        .args(["--raw", "-q", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("zbarimg (install zbar): {e}"))?;
    let written = child.stdin.take().unwrap().write_all(png); // stdin drops here: zbarimg reads to EOF
    let out = child.wait_with_output().map_err(|e| format!("zbarimg: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    // zbarimg exits 4 when the image holds no code.
    if !out.status.success() || text.is_empty() {
        return Err("no QR code or barcode found".into());
    }
    written.map_err(|e| format!("zbarimg: {e}"))?;
    Ok(text)
}

/// Tesseract is tuned for dark-on-light print at ~300 DPI; screen text is small and often light-on-dark.
fn ocr_prep(img: &RgbaImage) -> GrayImage {
    let mut g = image::imageops::grayscale(img);
    let mean = g.iter().map(|&v| v as u64).sum::<u64>() / (g.len() as u64).max(1);
    if mean < 128 {
        image::imageops::invert(&mut g);
    }
    image::imageops::resize(&g, g.width() * 2, g.height() * 2, image::imageops::FilterType::CatmullRom)
}

/// wl-copy forks to keep serving the clipboard after we exit, so its stdout must not be a pipe we wait on.
pub fn copy(mime: &str, data: &[u8]) -> Res<()> {
    run_with_stdin("wl-copy", &["--type", mime], data, Stdio::null()).map(drop)
}

fn pipe_through(cmd: &str, args: &[&str], input: &[u8]) -> Res<Vec<u8>> {
    run_with_stdin(cmd, args, input, Stdio::piped())
}

fn run_with_stdin(cmd: &str, args: &[&str], input: &[u8], stdout: Stdio) -> Res<Vec<u8>> {
    let mut child = Command::new(cmd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(stdout)
        .spawn()
        .map_err(|e| format!("{cmd}: {e}"))?;
    let written = child.stdin.take().unwrap().write_all(input);
    // Always reap the child even if write_all hit BrokenPipe (e.g. tesseract exited early in the daemon).
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(format!("{cmd} exited with {}", out.status).into());
    }
    written?;
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_dir_follows_user_dirs() {
        let f = "# comment\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_PICTURES_DIR=\"$HOME/Bilder\"\n";
        let pics = |f| user_dir("/h", f, "PICTURES", "Pictures");
        assert_eq!(pics(Some(f)), std::path::Path::new("/h/Bilder"));
        assert_eq!(pics(Some("XDG_PICTURES_DIR=\"/mnt/pics\"")), std::path::Path::new("/mnt/pics"));
        assert_eq!(pics(None), std::path::Path::new("/h/Pictures"));
        assert_eq!(pics(Some("XDG_PICTURES_DIR=\"rel\"")), std::path::Path::new("/h/Pictures"));
        assert_eq!(user_dir("/h", Some(f), "VIDEOS", "Videos"), std::path::Path::new("/h/Videos"));
    }

    #[test]
    fn last_region_must_fit_the_screen() {
        assert_eq!(parse_crop("10 20 30 40\n", (100, 100)), Some((10, 20, 30, 40)));
        assert_eq!(parse_crop("70 0 30 100", (100, 100)), Some((70, 0, 30, 100)));
        for bad in ["", "1 2 3", "71 0 30 10", "0 0 0 5", "a b c d", "1 2 3 4 5", "4294967295 0 2 2"] {
            assert_eq!(parse_crop(bad, (100, 100)), None, "{bad:?}");
        }
        assert!(!action_keeps_region(Action::Color) && action_keeps_region(Action::Save));
    }

    #[test]
    fn reads_config_values_and_expands_home() {
        let conf = "format = jpg # small\nsave_dir=~/Shots\nformat = webp\n";
        assert_eq!(config_value(conf, "format"), Some("webp"));
        assert_eq!(config_value(conf, "save_dir"), Some("~/Shots"));
        assert_eq!(config_value(conf, "missing"), None);
        assert_eq!(expand_home("~/Shots", "/h"), Some("/h/Shots".into()));
        assert_eq!(expand_home("$HOME/a b", "/h"), Some("/h/a b".into()));
        assert_eq!(expand_home("/mnt/x", "/h"), Some("/mnt/x".into()));
        assert_eq!(expand_home("Shots", "/h"), None);
    }

    #[test]
    fn encodes_jpeg_and_webp() {
        let img = RgbaImage::from_pixel(8, 4, image::Rgba([10, 200, 30, 255]));
        let jpg = encode_jpeg(&img).unwrap();
        assert_eq!(&jpg[..3], &[0xFF, 0xD8, 0xFF]);
        let webp = encode_webp(&img).unwrap();
        assert!(webp.starts_with(b"RIFF") && &webp[8..12] == b"WEBP");
    }

    #[test]
    fn reads_config_flags() {
        let conf = "# loupe\ncapture_on_release = true\nother=1\n";
        assert!(config_flag(conf, "capture_on_release"));
        assert!(!config_flag(conf, "missing"));
        assert!(!config_flag("capture_on_release = false", "capture_on_release"));
        assert!(!config_flag("# capture_on_release = true", "capture_on_release"));
        assert!(config_flag("capture_on_release=off\ncapture_on_release = Yes # later wins", "capture_on_release"));
        assert!(!config_flag("", "capture_on_release"));
    }

    /// Needs zbar and qrencode: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn reads_qr_codes_with_zbar() {
        let qr = Command::new("qrencode").args(["-o", "-", "hello loupe"]).output().unwrap().stdout;
        assert_eq!(read_codes(&qr).unwrap(), "hello loupe");
        let blank = RgbaImage::from_pixel(40, 40, image::Rgba([255; 4]));
        let png = encode_png(&blank, 40, 40, ExtendedColorType::Rgba8).unwrap();
        assert_eq!(read_codes(&png).unwrap_err().to_string(), "no QR code or barcode found");
    }

    #[test]
    fn parses_mode_langs_and_delay() {
        let p = |a: &str| parse_args(a.split_whitespace().map(String::from).collect());
        assert_eq!(p(""), Some(("region".into(), None, 0)));
        assert_eq!(p("ocr eng+deu"), Some(("ocr".into(), Some("eng+deu".into()), 0)));
        assert_eq!(p("region --delay 3"), Some(("region".into(), None, 3)));
        assert_eq!(p("--delay 5 ocr deu"), Some(("ocr".into(), Some("deu".into()), 5)));
        assert_eq!(p("--delay 2"), Some(("region".into(), None, 2)));
        assert_eq!(p("window --delay 2"), Some(("window".into(), None, 2)));
        for bad in ["bogus", "region eng", "ocr eng extra", "region --delay", "region --delay 0", "region --delay 61", "region --delay x", "ocr ../x"] {
            assert_eq!(p(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn validates_tesseract_language_lists() {
        assert!(["eng", "eng+deu", "chi_sim+eng"].iter().all(|l| valid_langs(l)));
        assert!(!["", "eng+", "+eng", "eng deu", "../x", "eng;rm"].iter().any(|l| valid_langs(l)));
    }

    #[test]
    fn ocr_prep_inverts_dark_backgrounds_and_upscales() {
        let dark = RgbaImage::from_pixel(3, 2, image::Rgba([10, 10, 10, 255]));
        let g = ocr_prep(&dark);
        assert_eq!(g.dimensions(), (6, 4));
        assert!(g.iter().all(|&v| v > 200));
        let light = RgbaImage::from_pixel(3, 2, image::Rgba([240, 240, 240, 255]));
        assert!(ocr_prep(&light).iter().all(|&v| v > 200));
    }

    #[test]
    fn private_runtime_dir_enforces_0700_and_rejects_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let uid = unsafe { libc::geteuid() };
        let base = std::env::temp_dir().join(format!("loupe-rt-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let dir = private_runtime_dir(&base, uid).unwrap();
        assert_eq!(std::fs::symlink_metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        // Relaxed perms are tightened back to 0700.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        private_runtime_dir(&base, uid).unwrap();
        assert_eq!(std::fs::symlink_metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        // Symlink at the target path is rejected.
        std::fs::remove_dir(&dir).unwrap();
        let target = base.join("target");
        std::fs::create_dir(&target).unwrap();
        symlink(&target, &dir).unwrap();
        assert!(private_runtime_dir(&base, uid).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn run_with_stdin_reports_exit_status_on_early_exit() {
        // Large payload exceeds pipe buffer so write_all hits BrokenPipe against a failing child.
        let big = vec![b'x'; 256 * 1024];
        let err = run_with_stdin("sh", &["-c", "exit 7"], &big, Stdio::piped()).unwrap_err().to_string();
        assert!(err.contains("exited with"), "unexpected error: {err}");
    }
}
