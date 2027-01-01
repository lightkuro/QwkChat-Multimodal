//! The desktop around the window: dark or light, links, the clipboard and file dialogs.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once};
use std::time::Duration;

use zbus::blocking::{Connection, Proxy, connection};
use zbus::zvariant::{OwnedValue, Value};

use super::CommandExt;
use crate::App;
use crate::attach::{self, Clip};
use crate::secure::SecureBuf;

const PORTAL: (&str, &str, &str) = ("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Settings");
const APPEARANCE: &str = "org.freedesktop.appearance";
const GNOME: &str = "org.gnome.desktop.interface";

fn plain<'a>(v: &'a Value<'a>) -> &'a Value<'a> {
    match v {
        Value::Value(v) => plain(v), // (older portals wrap it twice)
        v => v,
    }
}

/// One of the desktop's settings.
fn setting(space: &str, key: &str) -> Option<OwnedValue> {
    let c = connection::Builder::session().ok()?.method_timeout(Duration::from_secs(3)).build().ok()?;
    c.call_method(Some(PORTAL.0), PORTAL.1, Some(PORTAL.2), "Read", &(space, key)).ok()?.body().deserialize().ok()
}

static DARK: AtomicBool = AtomicBool::new(false);
static MOVES: AtomicBool = AtomicBool::new(true);

/// Read both once, and keep them right from then on.
fn watch() {
    static FIRST: Once = Once::new();
    if cfg!(test) {
        return;
    }
    FIRST.call_once(|| {
        let gsettings = |key: &str| {
            let o = Command::new("gsettings").args(["get", GNOME, key]).stdin(Stdio::null()).output().ok()?;
            o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
        };
        // 1 is "prefers dark"
        let dark = setting(APPEARANCE, "color-scheme").map(|v| matches!(plain(&v), Value::U32(1))).or_else(|| Some(gsettings("color-scheme")?.contains("dark")));
        let moves = setting(GNOME, "enable-animations").map(|v| !matches!(plain(&v), Value::Bool(false)));
        DARK.store(dark.unwrap_or(false), Ordering::Relaxed);
        MOVES.store(moves.unwrap_or(true), Ordering::Relaxed);
        std::thread::spawn(|| {
            let listen = || -> zbus::Result<()> {
                let c = Connection::session()?;
                for m in Proxy::new(&c, PORTAL.0, PORTAL.1, PORTAL.2)?.receive_signal("SettingChanged")? {
                    let (space, key, v): (String, String, OwnedValue) = m.body().deserialize()?;
                    match (space.as_str(), key.as_str(), plain(&v)) {
                        (APPEARANCE, "color-scheme", Value::U32(n)) => {
                            DARK.store(*n == 1, Ordering::Relaxed);
                            crate::later(crate::look::sync_dark);
                        }
                        (GNOME, "enable-animations", Value::Bool(on)) => MOVES.store(*on, Ordering::Relaxed),
                        _ => {}
                    }
                }
                Ok(())
            };
            let _ = listen(); // (no portal: it stays as it was at the start)
        });
    });
}

/// The desktop's choice of dark or light (GNOME: Settings › Appearance).
pub fn dark() -> bool {
    watch();
    DARK.load(Ordering::Relaxed)
}

/// The desktop's animations are on (GNOME: Settings › Accessibility).
pub fn animations() -> bool {
    watch();
    MOVES.load(Ordering::Relaxed)
}

/// Open a link in the default browser or mail app.
pub fn open_url(url: &str) {
    if let Ok(mut c) = Command::new("xdg-open").arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(0).spawn() {
        std::thread::spawn(move || c.wait());
    }
}

// ---- the clipboard ------------------------------------------------------------------------------------------------------

/// Kept: on Linux what was copied stays with the program it was copied in, for as long as that runs.
static CLIPBOARD: Mutex<Option<arboard::Clipboard>> = Mutex::new(None);
/// A mark of what we last copied (None: nothing of ours is there).
static OURS: Mutex<Option<u64>> = Mutex::new(None);

fn clipboard<T>(f: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>) -> Option<T> {
    let mut c = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    if c.is_none() {
        *c = arboard::Clipboard::new().ok();
    }
    f(c.as_mut()?).ok()
}

/// (made anew with each start, so it says nothing about the text)
fn mark(kind: u8, bytes: &[u8]) -> u64 {
    use std::hash::BuildHasher;
    static S: std::sync::OnceLock<std::hash::RandomState> = std::sync::OnceLock::new();
    S.get_or_init(Default::default).hash_one((kind, bytes))
}

fn ours(m: u64) {
    *OURS.lock().unwrap_or_else(|e| e.into_inner()) = Some(m);
}

/// Copy text, marked as private: clipboard managers that keep a history leave it out.
pub fn copy_text(text: String) -> bool {
    use arboard::SetExtLinux;
    let m = mark(0, text.as_bytes());
    let done = clipboard(|c| c.set().exclude_from_history().text(text)).is_some();
    if done {
        ours(m);
    }
    done
}

pub fn copy_picture(w: u32, h: u32, rgba: &[u8]) -> bool {
    use arboard::SetExtLinux;
    let img = arboard::ImageData { width: w as usize, height: h as usize, bytes: rgba.to_vec().into() };
    let done = clipboard(|c| c.set().exclude_from_history().image(img)).is_some();
    if done {
        ours(mark(1, rgba));
    }
    done
}

/// Empty the clipboard if it still holds what we last copied.
pub fn forget() {
    let Some(m) = OURS.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    let text = clipboard(|c| c.get().text()).is_some_and(|t| mark(0, t.as_bytes()) == m);
    if text || clipboard(|c| c.get().image()).is_some_and(|i| mark(1, &i.bytes) == m) {
        let _ = clipboard(|c| c.clear());
    }
}

/// A picture (or copied picture files) on the clipboard; Nothing lets Ctrl+V paste text as usual.
pub fn from_clipboard() -> Clip {
    if let Some(files) = clipboard(|c| c.get().file_list()).filter(|f| !f.is_empty()) {
        return Clip::Files(files);
    }
    let Some(i) = clipboard(|c| c.get().image()) else { return Clip::Nothing };
    let px = image::RgbaImage::from_raw(i.width as u32, i.height as u32, i.bytes.into_owned());
    match px {
        Some(p) => Clip::Picture(attach::from_image(image::DynamicImage::ImageRgba8(p))),
        None => Clip::Picture(Err("The copied picture is in a form this app can't read.".into())),
    }
}

// ---- file dialogs -------------------------------------------------------------------------------------------------------

/// One at a time.
static ASKING: AtomicBool = AtomicBool::new(false);

/// Windows' list of kinds ("Pictures\0*.png;*.jpg\0All files\0*.*\0\0") for the desktop's dialog.
fn kinds(filter: &str) -> Vec<(String, Vec<String>)> {
    let parts: Vec<&str> = filter.split('\0').take_while(|p| !p.is_empty()).collect();
    parts
        .chunks_exact(2)
        .map(|p| (p[0].to_string(), p[1].split(';').map(|e| e.rsplit_once('.').map_or("*", |x| x.1).to_string()).collect()))
        .collect()
}

/// The desktop's own dialog, on a thread of its own: the window goes on meanwhile. `done` runs once files were chosen.
pub fn ask(title: &str, filter: &str, multi: bool, done: impl FnOnce(&mut App, Vec<PathBuf>) + Send + 'static) {
    if ASKING.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut d = rfd::FileDialog::new().set_title(title);
    for (name, ends) in kinds(filter) {
        d = d.add_filter(name, &ends);
    }
    crate::seats::spawn(move || {
        let files = if multi { d.pick_files() } else { d.pick_file().map(|f| vec![f]) };
        ASKING.store(false, Ordering::SeqCst);
        if let Some(f) = files.filter(|f| !f.is_empty()) {
            crate::later(move |a| done(a, f));
        }
    });
}

/// The same for a folder.
pub fn ask_dir(title: &str, done: impl FnOnce(&mut App, PathBuf) + Send + 'static) {
    if ASKING.swap(true, Ordering::SeqCst) {
        return;
    }
    let d = rfd::FileDialog::new().set_title(title);
    crate::seats::spawn(move || {
        let dir = d.pick_folder();
        ASKING.store(false, Ordering::SeqCst);
        if let Some(p) = dir {
            crate::later(move |a| done(a, p));
        }
    });
}

/// Save what was made where the user says.
pub fn save(mime: &str, data: &SecureBuf, done: impl FnOnce(&mut App, PathBuf, std::io::Result<()>) + Send + 'static) {
    if ASKING.swap(true, Ordering::SeqCst) {
        return;
    }
    let (title, kind, ext, name) = match mime {
        "image/png" => ("Save picture", "PNG picture", "png", "picture.png"),
        "audio/wav" => ("Save sound", "Sound", "wav", "speech.wav"),
        _ => ("Save picture", "JPEG picture", "jpg", "picture.jpg"),
    };
    let d = rfd::FileDialog::new().set_title(title).add_filter(kind, &[ext]).set_file_name(name);
    let data = data.clone();
    crate::seats::spawn(move || {
        let path = d.save_file();
        ASKING.store(false, Ordering::SeqCst);
        let Some(p) = path else { return };
        let p = if p.extension().is_none() { p.with_extension(ext) } else { p };
        let new = !p.exists();
        let r = std::fs::write(&p, data.as_bytes());
        if new && r.is_ok() {
            super::ordinary(&p);
        }
        crate::later(move |a| done(a, p, r));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_of_files() {
        let k = kinds("Pictures\0*.png;*.jpg\0All files\0*.*\0\0");
        assert_eq!(k, [("Pictures".to_string(), vec!["png".to_string(), "jpg".into()]), ("All files".into(), vec!["*".into()])]);
        assert_eq!(kinds("audiocpp_server\0audiocpp_server*.exe\0\0").len(), 1);
    }
}
