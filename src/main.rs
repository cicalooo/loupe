mod capture;
mod daemon;
mod icons;
mod layer;
mod markup;
mod overlay;
mod pin;
mod record;
mod redact;

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, GrayImage, ImageEncoder, RgbaImage};
use overlay::Action;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Debug)]
pub struct Picked {
    pub img: Option<RgbaImage>, // None for Action::Record
    pub at: egui::Rect,
    pub scale: f32,
    pub origin: (i32, i32),
    pub action: Action,
}

const USAGE: &str = "\
usage: loupe [region|annotate|ocr [LANGS]|pin|record|color|qr|window|last|full|daemon] [--delay SECONDS] [-o PATH|-]
  LANGS: tesseract languages, e.g. eng+deu (default: ocr_langs in loupe.conf, else eng)
  --delay: wait 1-60 s before capturing (open a menu meanwhile)
  -o, --output: write to PATH (or - for stdout on screenshot modes)
  -h, --help: show this help and exit
  -V, --version: show version and exit";

const KNOWN_KEYS: &[&str] = &[
    "capture_on_release",
    "notify",
    "save_dir",
    "format",
    "copy_only",
    "ocr_langs",
    "record_fps",
    "record_cursor",
    "record_max_seconds",
    "record_audio",
];

#[derive(Debug, PartialEq)]
enum Cli {
    Help,
    Version,
    Run { mode: String, langs: Option<String>, delay: u64, output: Option<PathBuf> },
}

fn main() {
    match parse_args(std::env::args().skip(1).collect()) {
        Some(Cli::Help) => println!("{USAGE}"),
        Some(Cli::Version) => println!("loupe {}", env!("CARGO_PKG_VERSION")),
        Some(Cli::Run { mode, langs, delay, output }) => {
            if let Err(e) = run(&mode, langs.as_deref(), delay, output.as_deref()) {
                eprintln!("loupe: {e}");
                if mode != "daemon" && config_flag(&read_config(), "notify") {
                    record::notify_info("loupe", &e.to_string());
                }
                std::process::exit(1);
            }
        }
        None => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}

/// `[MODE [LANGS]] [--delay N] [-o PATH|-]`
fn parse_args(args: Vec<String>) -> Option<Cli> {
    if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help")) {
        return Some(Cli::Help);
    }
    if args.iter().any(|a| matches!(a.as_str(), "-V" | "--version")) {
        return Some(Cli::Version);
    }
    let (mut delay, mut output, mut pos) = (0u64, None::<PathBuf>, Vec::new());
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--delay" => {
                if delay != 0 {
                    return None;
                }
                delay = it.next()?.parse().ok().filter(|d| (1..=60).contains(d))?;
            }
            "-o" | "--output" => {
                if output.is_some() {
                    return None;
                }
                output = Some(PathBuf::from(it.next()?));
            }
            _ if a.starts_with('-') => return None,
            _ => pos.push(a),
        }
    }
    let mut pos = pos.into_iter();
    let mode = pos.next().unwrap_or_else(|| "region".into());
    let langs = pos.next();
    if pos.next().is_some() {
        return None;
    }
    let valid_mode = matches!(mode.as_str(), "region" | "annotate" | "ocr" | "pin" | "record" | "color" | "qr" | "window" | "last" | "full" | "daemon");
    if !valid_mode || langs.as_deref().is_some_and(|l| mode != "ocr" || !valid_langs(l)) {
        return None;
    }
    if mode == "daemon" && delay != 0 {
        return None;
    }
    if output.is_some() && matches!(mode.as_str(), "daemon" | "ocr" | "qr" | "color" | "pin") {
        return None;
    }
    if mode == "record" && output.as_deref() == Some(Path::new("-")) {
        return None;
    }
    Some(Cli::Run { mode, langs, delay, output })
}

/// Tesseract language list like `eng` or `eng+deu+chi_sim`.
fn valid_langs(l: &str) -> bool {
    l.split('+').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

fn preview(text: &str) -> String {
    let flat: String = text.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).collect();
    let trimmed = flat.trim();
    if trimmed.chars().count() <= 120 {
        trimmed.to_owned()
    } else {
        let mut s: String = trimmed.chars().take(119).collect();
        s.push('…');
        s
    }
}

fn resolve_ocr_langs(cli: Option<&str>, conf: &str) -> Res<Option<String>> {
    if let Some(l) = cli {
        return Ok(Some(l.to_owned()));
    }
    let Some(l) = config_value(conf, "ocr_langs") else { return Ok(None) };
    if !valid_langs(l) {
        return Err(format!("loupe.conf: invalid ocr_langs {l:?}").into());
    }
    Ok(Some(l.to_owned()))
}

fn run(mode: &str, langs: Option<&str>, delay: u64, output: Option<&Path>) -> Res<()> {
    if mode == "daemon" {
        return daemon::serve();
    }
    let conf = read_config();
    for k in unknown_config_keys(&conf) {
        eprintln!("loupe: loupe.conf: unknown key {k:?}");
    }
    if mode == "record" && record::stop_running() {
        return Ok(()); // this invocation was the "stop" press
    }
    let langs = resolve_ocr_langs(langs, &conf)?;
    let notify = config_flag(&conf, "notify");
    std::thread::sleep(std::time::Duration::from_secs(delay));
    let spotlight = (mode == "record").then(record::prepare); // warm its graphics during selection
    let picked = if mode == "full" {
        Picked { img: Some(capture_rgba()?), at: egui::Rect::NOTHING, scale: 1., origin: (0, 0), action: Action::Save }
    } else if mode == "window" {
        let Some(shot) = capture::pick_window()? else {
            return Ok(()); // Esc in KWin's picker
        };
        let img = RgbaImage::from_raw(shot.width, shot.height, shot.rgba).ok_or("capture size mismatch")?;
        Picked { img: Some(img), at: egui::Rect::NOTHING, scale: 1., origin: (0, 0), action: Action::Save }
    } else if mode == "last" {
        let img = capture_rgba()?;
        let saved = runtime_file("loupe-last").ok().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        let (x, y, w, h) = parse_crop(&saved, img.dimensions()).ok_or("no previous region (select one first)")?;
        Picked { img: Some(image::imageops::crop_imm(&img, x, y, w, h).to_image()), at: egui::Rect::NOTHING, scale: 1., origin: (0, 0), action: Action::Save }
    } else {
        // The daemon (if running) has graphics warm; otherwise pay the startup here.
        let reply = match daemon::request(mode)? {
            Some(reply) => reply,
            None => select(&mut layer::Gfx::new()?, mode, langs.as_deref())?,
        };
        let Some(picked) = reply else {
            return Ok(()); // cancelled
        };
        picked
    };
    if picked.action == Action::Record {
        // shortcut: from the toolbar the spotlight warms up only now (~100 ms without dim, overlapping
        // the stream setup); warming it during every region selection would cost a GPU context each time.
        let spotlight = spotlight.unwrap_or_else(record::prepare);
        let path = match output {
            Some(p) => {
                if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent)?;
                }
                p.to_path_buf()
            }
            None => unique_path(&out_dir("VIDEOS", "Videos", "Screencasts")?, &local_stem(), "mp4")?,
        };
        let opts = record::Options::from_conf(&conf)?;
        return record::start(spotlight, picked.at, picked.scale, picked.origin, &path, &opts);
    }
    let img = picked.img.ok_or("missing captured image")?;
    if picked.action == Action::Color {
        let [r, g, b, _] = img.get_pixel(0, 0).0;
        let hex = format!("#{r:02x}{g:02x}{b:02x}");
        println!("{hex}");
        copy("text/plain;charset=utf-8", hex.as_bytes())?;
        if notify {
            record::notify_info("Colour copied", &hex);
        }
        return Ok(());
    }
    if picked.action == Action::Ocr {
        let g = ocr_prep(&img);
        let png = encode_png(&g, g.width(), g.height(), ExtendedColorType::L8)?;
        let mut args = vec!["stdin", "stdout", "--dpi", "300"];
        if let Some(l) = langs.as_deref() {
            args.extend(["-l", l]);
        }
        let text = pipe_through("tesseract", &args, &png)?;
        let text = String::from_utf8_lossy(&text);
        let text = text.trim();
        if text.is_empty() {
            return Err("no text recognized".into());
        }
        println!("{text}");
        copy("text/plain;charset=utf-8", text.as_bytes())?;
        if notify {
            record::notify_info("Text copied (OCR)", &preview(text));
        }
        return Ok(());
    }
    let png = encode_png(&img, img.width(), img.height(), ExtendedColorType::Rgba8)?;
    if picked.action == Action::Qr {
        let text = read_codes(&png)?;
        println!("{text}");
        copy("text/plain;charset=utf-8", text.as_bytes())?;
        if notify {
            record::notify_info("QR / barcode copied", &preview(&text));
        }
        return Ok(());
    }
    if picked.action == Action::Pin {
        return pin::show(&img, picked.at, &png);
    }
    if let Some(path) = save_screenshot(&img, &png, output)? {
        println!("{}", path.display());
    }
    Ok(())
}

/// Copies PNG to the clipboard (except for `-o -`) and saves to `custom_out` or the configured folder.
pub fn save_screenshot(img: &RgbaImage, png: &[u8], custom_out: Option<&Path>) -> Res<Option<PathBuf>> {
    let conf = read_config();
    if custom_out == Some(Path::new("-")) {
        let file = encode_for_format(config_value(&conf, "format").unwrap_or("png"), img, png)?;
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(&file)?;
        stdout.flush()?;
        return Ok(None);
    }
    copy("image/png", png)?; // PNG on the clipboard whatever the file format: what apps accept
    let path = if let Some(p) = custom_out {
        let fmt = p
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .filter(|e| matches!(e.as_str(), "png" | "jpg" | "jpeg" | "webp"))
            .unwrap_or_else(|| config_value(&conf, "format").unwrap_or("png").to_owned());
        let file = encode_for_format(&fmt, img, png)?;
        if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(p, &file)?;
        p.to_path_buf()
    } else {
        if config_flag(&conf, "copy_only") {
            return Ok(None);
        }
        let fmt = config_value(&conf, "format").unwrap_or("png");
        let ext = match fmt {
            "png" => "png",
            "jpg" | "jpeg" => "jpg",
            "webp" => "webp",
            f => return Err(format!("loupe.conf: unknown format {f:?} (png, jpg or webp)").into()),
        };
        let file = encode_for_format(fmt, img, png)?;
        let home = std::env::var("HOME")?;
        let dir = match config_value(&conf, "save_dir") {
            Some(d) => expand_home(d, &home).ok_or("loupe.conf: save_dir must be absolute or start with ~/")?,
            None => out_dir("PICTURES", "Pictures", "Screenshots")?,
        };
        write_unique(&dir, &local_stem(), ext, &file)?
    };
    if config_flag(&conf, "notify") {
        record::notify_saved("Screenshot saved", &path.display().to_string(), &path); // the shot is its own icon
    }
    Ok(Some(path))
}

fn encode_for_format(fmt: &str, img: &RgbaImage, png: &[u8]) -> Res<Vec<u8>> {
    match fmt {
        "png" => Ok(png.to_vec()),
        "jpg" | "jpeg" => encode_jpeg(img),
        "webp" => encode_webp(img),
        f => Err(format!("loupe.conf: unknown format {f:?} (png, jpg or webp)").into()),
    }
}

/// `<XDG_<kind>_DIR>/<sub>/`.
fn out_dir(kind: &str, fallback: &str, sub: &str) -> Res<PathBuf> {
    let home = std::env::var("HOME")?;
    let config = std::env::var("XDG_CONFIG_HOME").unwrap_or_else(|_| format!("{home}/.config"));
    let user_dirs = std::fs::read_to_string(format!("{config}/user-dirs.dirs")).ok();
    Ok(user_dir(&home, user_dirs.as_deref(), kind, fallback).join(sub))
}

/// Local human-readable stem like `loupe-2026-12-23_15-59-20`.
fn local_stem() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return format!("loupe-{secs}");
    }
    format_timestamp(&tm)
}

fn format_timestamp(tm: &libc::tm) -> String {
    format!(
        "loupe-{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

fn candidate_path(dir: &Path, stem: &str, ext: &str, n: u32) -> PathBuf {
    if n == 0 { dir.join(format!("{stem}.{ext}")) } else { dir.join(format!("{stem}-{n}.{ext}")) }
}

/// Atomically creates and writes `<dir>/<stem>[-N].<ext>`, creating `dir` first.
fn write_unique(dir: &Path, stem: &str, ext: &str, data: &[u8]) -> Res<PathBuf> {
    std::fs::create_dir_all(dir)?;
    for n in 0..1000 {
        let path = candidate_path(dir, stem, ext, n);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                f.write_all(data)?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(format!("could not allocate a unique filename in {}", dir.display()).into())
}

/// Picks a non-existing `<dir>/<stem>[-N].<ext>`, creating `dir` first.
fn unique_path(dir: &Path, stem: &str, ext: &str) -> Res<PathBuf> {
    std::fs::create_dir_all(dir)?;
    for n in 0..1000 {
        let path = candidate_path(dir, stem, ext, n);
        if !path.exists() {
            return Ok(path);
        }
    }
    Err(format!("could not allocate a unique filename in {}", dir.display()).into())
}

/// `~`, `~/x`, `$HOME`, or `$HOME/x` under `home`, an absolute path as is; None for a relative one.
fn expand_home(p: &str, home: &str) -> Option<PathBuf> {
    let p = if p == "~" || p == "$HOME" {
        home.to_string()
    } else if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("$HOME/")) {
        format!("{home}/{rest}")
    } else {
        p.to_string()
    };
    p.starts_with('/').then(|| p.into())
}

/// `XDG_<kind>_DIR` from user-dirs.dirs (`"$HOME/..."` or absolute), else `~/<fallback>`.
fn user_dir(home: &str, user_dirs: Option<&str>, kind: &str, fallback: &str) -> PathBuf {
    let key = format!("XDG_{kind}_DIR=");
    user_dirs
        .into_iter()
        .flat_map(str::lines)
        .find_map(|l| l.trim().strip_prefix(key.as_str()))
        .map(|v| v.trim_matches('"').replace("$HOME", home))
        .filter(|v| v.starts_with('/'))
        .map_or_else(|| Path::new(home).join(fallback), Into::into)
}

fn capture_rgba() -> Res<RgbaImage> {
    let shot = capture::active_screen()?;
    Ok(RgbaImage::from_raw(shot.width, shot.height, shot.rgba).ok_or("capture size mismatch")?)
}

/// Capture, let the user select (and annotate), and return the finished selection. None if cancelled.
///
/// `region` shows the toolbar after the drag (or confirms on release with `capture_on_release = true`
/// in ~/.config/loupe/loupe.conf); `annotate` always shows it; `ocr`, `pin`, `record` confirm on release.
pub fn select(gfx: &mut layer::Gfx, mode: &str, langs: Option<&str>) -> Res<Option<Picked>> {
    let mut img = capture_rgba()?;
    let fixed = match mode {
        "ocr" => Some(Action::Ocr),
        "pin" => Some(Action::Pin),
        "record" => Some(Action::Record),
        "color" => Some(Action::Color),
        "qr" => Some(Action::Qr),
        _ => None,
    };
    let conf = read_config();
    let instant = fixed.is_some() || (mode == "region" && config_flag(&conf, "capture_on_release"));
    let ocr_langs = match langs {
        Some(l) => Some(l.to_owned()),
        None => resolve_ocr_langs(None, &conf).ok().flatten(),
    };
    let Some(sel) = overlay::select(gfx, &img, instant, mode == "color", ocr_langs.as_deref())? else {
        return Ok(None);
    };
    let (x, y, w, h) = sel.crop;
    if action_keeps_region(sel.action) && let Ok(p) = runtime_file("loupe-last") {
        let _ = std::fs::write(p, format!("{x} {y} {w} {h}\n")); // for `loupe last`
    }
    let action = if sel.action == Action::Color { Action::Color } else { fixed.unwrap_or(sel.action) }; // C works in every mode
    let scale = w as f32 / sel.at.width().max(1e-3);
    if action == Action::Record {
        return Ok(Some(Picked { img: None, at: sel.at, scale, origin: sel.origin, action }));
    }
    if action != Action::Color && !sel.redact.is_empty() {
        markup::redact_all(&mut img, &sel.redact);
    }
    let mut img = image::imageops::crop_imm(&img, x, y, w, h).to_image();
    if action != Action::Color && let Some(layer) = sel.marks {
        markup::blend_premul(&mut img, &layer);
    }
    Ok(Some(Picked { img: Some(img), at: sel.at, scale, origin: sel.origin, action }))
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
pub fn runtime_file(name: &str) -> std::io::Result<PathBuf> {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") && dir.starts_with('/') {
        return Ok(Path::new(&dir).join(name));
    }
    let uid = unsafe { libc::geteuid() };
    Ok(private_runtime_dir(Path::new("/tmp"), uid)?.join(name))
}

/// Creates or verifies a non-symlink 0700 directory `<base>/loupe-<uid>` owned by `uid`.
fn private_runtime_dir(base: &Path, uid: u32) -> std::io::Result<PathBuf> {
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

/// Strips a `# ...` comment only when `#` starts the line or follows whitespace, preserving `#` in paths.
fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return &line[..i];
        }
    }
    line
}

/// The value of the last `key = value` line.
fn config_value<'a>(conf: &'a str, key: &str) -> Option<&'a str> {
    conf.lines()
        .filter_map(|l| strip_comment(l).split_once('='))
        .rfind(|(k, _)| k.trim() == key)
        .map(|(_, v)| v.trim())
}

/// Keys present in `conf` that are not in `KNOWN_KEYS` (helps catch typos).
fn unknown_config_keys(conf: &str) -> Vec<&str> {
    conf.lines()
        .filter_map(|l| strip_comment(l).split_once('='))
        .map(|(k, _)| k.trim())
        .filter(|k| !k.is_empty() && !KNOWN_KEYS.contains(k))
        .collect()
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

/// Reads plain text from the Wayland clipboard via wl-paste.
pub fn paste_text() -> Option<String> {
    let out = Command::new("wl-paste")
        .args(["--no-newline", "--type", "text/plain;charset=utf-8"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .or_else(|| Command::new("wl-paste").args(["--no-newline"]).output().ok().filter(|o| o.status.success()))?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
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
        assert_eq!(pics(Some(f)), Path::new("/h/Bilder"));
        assert_eq!(pics(Some("XDG_PICTURES_DIR=\"/mnt/pics\"")), Path::new("/mnt/pics"));
        assert_eq!(pics(None), Path::new("/h/Pictures"));
        assert_eq!(pics(Some("XDG_PICTURES_DIR=\"rel\"")), Path::new("/h/Pictures"));
        assert_eq!(user_dir("/h", Some(f), "VIDEOS", "Videos"), Path::new("/h/Videos"));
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
    fn reads_config_values_expands_home_and_flags_typos() {
        let conf = "format = jpg # small\nsave_dir=~/Shots/#work # keep hash\nformat = webp\nocr_langs = eng+deu\n";
        assert_eq!(config_value(conf, "format"), Some("webp"));
        assert_eq!(config_value(conf, "save_dir"), Some("~/Shots/#work"));
        assert_eq!(config_value(conf, "ocr_langs"), Some("eng+deu"));
        assert_eq!(config_value(conf, "missing"), None);
        assert!(unknown_config_keys(conf).is_empty());
        assert_eq!(unknown_config_keys("formt = png\nnotify = true\n"), ["formt"]);
        assert_eq!(expand_home("~", "/h"), Some("/h".into()));
        assert_eq!(expand_home("$HOME", "/h"), Some("/h".into()));
        assert_eq!(expand_home("~/Shots", "/h"), Some("/h/Shots".into()));
        assert_eq!(expand_home("$HOME/a b", "/h"), Some("/h/a b".into()));
        assert_eq!(expand_home("/mnt/x", "/h"), Some("/mnt/x".into()));
        assert_eq!(expand_home("Shots", "/h"), None);
    }

    #[test]
    fn formats_timestamps_and_suffixes_collisions() {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_year = 126; // 2026
        tm.tm_mon = 11; // December
        tm.tm_mday = 23;
        tm.tm_hour = 9;
        tm.tm_min = 5;
        tm.tm_sec = 7;
        assert_eq!(format_timestamp(&tm), "loupe-2026-12-23_09-05-07");

        let dir = std::env::temp_dir().join(format!("loupe-uniq-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p0 = write_unique(&dir, "shot", "png", b"a").unwrap();
        let p1 = write_unique(&dir, "shot", "png", b"b").unwrap();
        let p2 = write_unique(&dir, "shot", "png", b"c").unwrap();
        assert_eq!(p0.file_name().unwrap(), "shot.png");
        assert_eq!(p1.file_name().unwrap(), "shot-1.png");
        assert_eq!(p2.file_name().unwrap(), "shot-2.png");
        let _ = std::fs::remove_dir_all(&dir);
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
    fn parses_mode_langs_delay_and_flags() {
        let p = |a: &str| parse_args(a.split_whitespace().map(String::from).collect());
        let run = |mode: &str, langs: Option<&str>, delay: u64, output: Option<&str>| {
            Some(Cli::Run { mode: mode.into(), langs: langs.map(String::from), delay, output: output.map(PathBuf::from) })
        };
        assert_eq!(p("-h"), Some(Cli::Help));
        assert_eq!(p("--help"), Some(Cli::Help));
        assert_eq!(p("-V"), Some(Cli::Version));
        assert_eq!(p("--version"), Some(Cli::Version));
        assert_eq!(p(""), run("region", None, 0, None));
        assert_eq!(p("ocr eng+deu"), run("ocr", Some("eng+deu"), 0, None));
        assert_eq!(p("region --delay 3"), run("region", None, 3, None));
        assert_eq!(p("--delay 5 ocr deu"), run("ocr", Some("deu"), 5, None));
        assert_eq!(p("--delay 2"), run("region", None, 2, None));
        assert_eq!(p("window --delay 2"), run("window", None, 2, None));
        assert_eq!(p("full -o /tmp/a.png"), run("full", None, 0, Some("/tmp/a.png")));
        assert_eq!(p("full -o -"), run("full", None, 0, Some("-")));
        assert_eq!(p("record --output /tmp/v.mp4"), run("record", None, 0, Some("/tmp/v.mp4")));
        for bad in [
            "bogus",
            "region eng",
            "ocr eng extra",
            "region --delay",
            "region --delay 0",
            "region --delay 61",
            "region --delay x",
            "ocr ../x",
            "daemon --delay 5",
            "daemon -o /tmp/a",
            "ocr -o /tmp/a",
            "record -o -",
            "full -o",
            "full --unknown",
        ] {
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
