//! Pictures you attach to a message: from a file (button, drag and drop), the clipboard (Ctrl+V) or a phone
//! (remote access). Every picture is decoded and encoded again, which strips its metadata (EXIF: camera, GPS
//! location, dates) before the model sees it, and shrinks it to at most [`MAX_SIDE`] pixels on its long side.
//!
//! The encoded bytes and the thumbnail live in [`SecureBuf`]s (locked, wiped). The decoder's own working memory is
//! ordinary heap, which the wiping allocator clears when it is freed.

use std::path::{Path, PathBuf};

use base64::Engine;
use image::{DynamicImage, GenericImageView, ImageEncoder};

use crate::secure::SecureBuf;

/// Longest side sent to the model (models read pictures in tiles; more pixels mostly cost context).
pub const MAX_SIDE: u32 = 1600;
/// Biggest file read (before shrinking).
pub const MAX_FILE: u64 = 40 << 20;
/// Most pictures on one message.
pub const MAX_PER_MESSAGE: usize = 6;
const THUMB: u32 = 192;
const BIG: u32 = 768;

#[derive(Clone)]
pub struct Thumb {
    pub w: u32,
    pub h: u32,
    pub rgba: SecureBuf,
}

#[derive(Clone)]
pub struct Picture {
    /// image/jpeg or image/png
    pub mime: &'static str,
    /// the encoded picture the model gets
    pub data: SecureBuf,
    pub thumb: Thumb,
    /// a bigger preview, for pictures shown large in the chat (made ones)
    pub big: Option<Thumb>,
}

impl Picture {
    pub fn slint_thumb(&self) -> slint::Image {
        Self::to_slint(&self.thumb)
    }

    /// The bigger preview when there is one.
    pub fn slint_big(&self) -> slint::Image {
        Self::to_slint(self.big.as_ref().unwrap_or(&self.thumb))
    }

    fn to_slint(t: &Thumb) -> slint::Image {
        t.to_slint()
    }

    /// All of it, for looking at it large.
    pub fn full(&self) -> Option<Thumb> {
        pixels(self.data.as_bytes())
    }
}

impl Thumb {
    pub fn to_slint(&self) -> slint::Image {
        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(self.rgba.as_bytes(), self.w, self.h);
        slint::Image::from_rgba8(buf)
    }
}

/// A picture's pixels, as they are.
pub fn pixels(bytes: &[u8]) -> Option<Thumb> {
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), image::guess_format(bytes).ok()?);
    reader.limits(limits());
    let px = reader.decode().ok()?.into_rgba8();
    let mut rgba = SecureBuf::with_capacity(px.as_raw().len());
    rgba.extend(px.as_raw());
    Some(Thumb { w: px.width(), h: px.height(), rgba })
}

fn limits() -> image::Limits {
    let mut l = image::Limits::default();
    l.max_image_width = Some(20_000);
    l.max_image_height = Some(20_000);
    l.max_alloc = Some(768 << 20);
    l
}

/// Decode, shrink, strip and encode a picture.
pub fn from_bytes(bytes: &[u8]) -> Result<Picture, String> {
    from_bytes_as(bytes, false)
}

/// The same, keeping it lossless (PNG) when `png` (made pictures, and PNGs a saved chat kept).
pub fn from_bytes_as(bytes: &[u8], png: bool) -> Result<Picture, String> {
    let format = image::guess_format(bytes).map_err(|_| "That isn't a picture this app can read (PNG, JPEG, WebP, GIF or BMP).".to_string())?;
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    reader.limits(limits());
    let img = reader.decode().map_err(|e| format!("Couldn't read the picture ({e})."))?;
    encode(img, png)
}

/// A picture that was made here.
#[cfg(any(test, feature = "snapshot", feature = "video"))]
pub fn from_image(img: DynamicImage) -> Result<Picture, String> {
    encode(img, false)
}

fn encode(img: DynamicImage, png: bool) -> Result<Picture, String> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return Err("The picture is empty.".into());
    }
    let img = if w.max(h) > MAX_SIDE { img.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle) } else { img };
    let (w, h) = img.dimensions();
    let mut data = SecureBuf::with_capacity((w * h) as usize / 3 + 4096);
    let alpha = png || (img.color().has_alpha() && img.to_rgba8().pixels().any(|p| p.0[3] < 255));
    let mime = if alpha {
        let px = img.to_rgba8();
        image::codecs::png::PngEncoder::new(&mut data)
            .write_image(px.as_raw(), w, h, image::ExtendedColorType::Rgba8)
            .map_err(|e| format!("Couldn't prepare the picture ({e})."))?;
        "image/png"
    } else {
        let px = img.to_rgb8();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 90)
            .write_image(px.as_raw(), w, h, image::ExtendedColorType::Rgb8)
            .map_err(|e| format!("Couldn't prepare the picture ({e})."))?;
        "image/jpeg"
    };
    let thumb = |side: u32| {
        let t = img.thumbnail(side, side).to_rgba8();
        let mut rgba = SecureBuf::with_capacity(t.as_raw().len());
        rgba.extend(t.as_raw());
        Thumb { w: t.width(), h: t.height(), rgba }
    };
    Ok(Picture { mime, thumb: thumb(THUMB), big: png.then(|| thumb(BIG)), data })
}

/// Read a picture file (into locked memory) and prepare it.
pub fn from_path(path: &Path) -> Result<Picture, String> {
    use std::io::Read;
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let mut f = std::fs::File::open(path).map_err(|e| format!("Couldn't open {name} ({e})."))?;
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    if size > MAX_FILE {
        return Err(format!("{name} is over {} MB.", MAX_FILE >> 20));
    }
    let mut buf = SecureBuf::with_capacity(size as usize + 1);
    loop {
        let spare = buf.spare(64 * 1024);
        match f.read(spare) {
            Ok(0) => break,
            Ok(n) => buf.advance(n),
            Err(e) => return Err(format!("Couldn't read {name} ({e}).")),
        }
        if buf.len() as u64 > MAX_FILE {
            return Err(format!("{name} is over {} MB.", MAX_FILE >> 20));
        }
    }
    from_bytes(buf.as_bytes()).map_err(|e| format!("{name}: {e}"))
}

/// `data:<mime>;base64,<data>` appended to `out` (straight into locked memory).
pub fn data_url(p: &Picture, out: &mut SecureBuf) {
    out.extend(b"data:");
    out.extend(p.mime.as_bytes());
    out.extend(b";base64,");
    base64_into(p.data.as_bytes(), out);
}

pub fn base64_into(bytes: &[u8], out: &mut SecureBuf) {
    let n = bytes.len().div_ceil(3) * 4;
    let spare = out.spare(n);
    let written = base64::engine::general_purpose::STANDARD.encode_slice(bytes, &mut spare[..n]).expect("room for base64");
    out.advance(written);
}

// ---- asking for files ------------------------------------------------------------------------------------------

/// Is this a picture, by its name?
pub fn is_picture(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| ["png", "jpg", "jpeg", "webp", "gif", "bmp"].contains(&e.to_ascii_lowercase().as_str()))
}

/// Ask for a file (or several), then do `done` with what was chosen; nothing when it was cancelled. `filter`:
/// name\0pattern\0…\0\0. On Windows the dialog is over when this returns; on Linux it goes on beside the window.
pub fn ask(a: &mut crate::App, title: &str, filter: &str, multi: bool, done: impl FnOnce(&mut crate::App, Vec<PathBuf>) + Send + 'static) {
    #[cfg(unix)]
    {
        let _ = a;
        crate::linux::desktop::ask(title, filter, multi, done);
    }
    #[cfg(windows)]
    {
        let files = open_dialog(crate::window_handle(a), title, filter, multi);
        if !files.is_empty() {
            done(a, files);
        }
    }
}

/// Ask for a folder, then do `done` with it; nothing when it was cancelled.
pub fn ask_dir(a: &mut crate::App, title: &str, done: impl FnOnce(&mut crate::App, PathBuf) + Send + 'static) {
    #[cfg(unix)]
    {
        let _ = a;
        crate::linux::desktop::ask_dir(title, done);
    }
    #[cfg(windows)]
    if let Some(p) = folder_dialog(crate::window_handle(a), title) {
        done(a, p);
    }
}

/// Windows' dialog for picking a folder. Kept out of Windows' recent places.
#[cfg(windows)]
fn folder_dialog(owner: Option<isize>, title: &str) -> Option<PathBuf> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
    use windows::Win32::UI::Shell::{FOS_DONTADDTORECENT, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    use windows::core::HSTRING;
    unsafe {
        let ready = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let pick = || -> windows::core::Result<PathBuf> {
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            d.SetOptions(d.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_DONTADDTORECENT)?;
            d.SetTitle(&HSTRING::from(title))?;
            // (cancelling it is an error, too)
            d.Show(owner.map(|h| HWND(h as *mut _)))?;
            let name = d.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = PathBuf::from(name.to_string().unwrap_or_default());
            CoTaskMemFree(Some(name.0 as *const _));
            Ok(path)
        };
        let r = pick();
        if ready {
            CoUninitialize();
        }
        r.ok().filter(|p| !p.as_os_str().is_empty())
    }
}

/// Ask where to save a picture or sound, and write it there.
pub fn save(a: &mut crate::App, mime: &str, data: &SecureBuf, done: impl FnOnce(&mut crate::App, PathBuf, std::io::Result<()>) + Send + 'static) {
    #[cfg(unix)]
    {
        let _ = a;
        crate::linux::desktop::save(mime, data, done);
    }
    #[cfg(windows)]
    if let Some(p) = save_dialog(crate::window_handle(a), mime) {
        let r = std::fs::write(&p, data.as_bytes());
        done(a, p, r);
    }
}

#[cfg(unix)]
pub use crate::linux::desktop::from_clipboard;

// ---- Windows: the file dialog and the clipboard ---------------------------------------------------------------

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The Open dialog for pictures (several at once), and text files, recordings and videos too (`text`: in a chat;
/// `media`: the patterns of those the model takes).
pub fn pick_files(a: &mut crate::App, media: &str, text: bool, done: impl FnOnce(&mut crate::App, Vec<PathBuf>) + Send + 'static) {
    const PICTURES: &str = "*.png;*.jpg;*.jpeg;*.webp;*.gif;*.bmp";
    if !text {
        return ask(a, "Attach pictures", &format!("Pictures\0{PICTURES}\0All files\0*.*\0\0"), true, done);
    }
    // (text files have too many endings to list: what isn't one is told when it's read)
    let media = if media.is_empty() { String::new() } else { format!("Sound and video\0{media}\0") };
    ask(a, "Attach files", &format!("All files\0*.*\0Pictures\0{PICTURES}\0{media}\0"), true, done)
}

#[cfg(windows)]
/// A Windows Open dialog (`filter`: name\0pattern\0…\0\0). Kept out of Windows' recent files.
pub fn open_dialog(owner: Option<isize>, title: &str, filter: &str, multi: bool) -> Vec<PathBuf> {
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let filter: Vec<u16> = filter.encode_utf16().collect();
    let title = wide(title);
    let mut buf = vec![0u16; 32 * 1024];
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner.unwrap_or(0) as _;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = (if multi { OFN_ALLOWMULTISELECT } else { 0 }) | OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_DONTADDTORECENT | OFN_HIDEREADONLY;
    if unsafe { GetOpenFileNameW(&mut ofn) } == 0 {
        return Vec::new();
    }
    // one file: the full path; several: the folder, then each name, each ended by a 0, the list by two
    let parts: Vec<String> = buf.split(|&c| c == 0).take_while(|p| !p.is_empty()).map(String::from_utf16_lossy).collect();
    match parts.as_slice() {
        [] => Vec::new(),
        [one] => vec![PathBuf::from(one)],
        [dir, names @ ..] => names.iter().map(|n| Path::new(dir).join(n)).collect(),
    }
}

#[cfg(windows)]
/// A Windows Save dialog for one picture. Kept out of Windows' recent files; asks before replacing a file.
pub fn save_dialog(owner: Option<isize>, mime: &str) -> Option<PathBuf> {
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let (filter, ext, name) = match mime {
        "image/png" => ("PNG picture\0*.png\0\0", "png", "picture.png"),
        "audio/wav" => ("Sound\0*.wav\0\0", "wav", "speech.wav"),
        _ => ("JPEG picture\0*.jpg\0\0", "jpg", "picture.jpg"),
    };
    let filter: Vec<u16> = filter.encode_utf16().collect();
    let title = wide(if mime.starts_with("audio") { "Save sound" } else { "Save picture" });
    let ext = wide(ext);
    let mut buf = vec![0u16; 4096];
    for (i, c) in name.encode_utf16().enumerate() {
        buf[i] = c;
    }
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner.unwrap_or(0) as _;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.lpstrDefExt = ext.as_ptr();
    ofn.Flags = OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_DONTADDTORECENT | OFN_HIDEREADONLY;
    if unsafe { GetSaveFileNameW(&mut ofn) } == 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..end])))
}

/// What the clipboard holds that could be attached.
pub enum Clip {
    Picture(Result<Picture, String>),
    Files(Vec<PathBuf>),
    Nothing,
}

#[cfg(windows)]
/// A picture (or copied picture files) on the clipboard; Nothing lets Ctrl+V paste text as usual.
pub fn from_clipboard() -> Clip {
    use windows_sys::Win32::System::DataExchange::*;
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const CF_DIB: u32 = 8;
    const CF_HDROP: u32 = 15;
    unsafe {
        let png = RegisterClipboardFormatW(wide("PNG").as_ptr());
        let has = |f: u32| f != 0 && IsClipboardFormatAvailable(f) != 0;
        let (want_png, want_dib, want_files) = (has(png), has(CF_DIB), has(CF_HDROP));
        if !(want_png || want_dib || want_files) {
            return Clip::Nothing;
        }
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Clip::Nothing;
        }
        let read = |fmt: u32| -> Option<SecureBuf> {
            let h = GetClipboardData(fmt);
            if h.is_null() {
                return None;
            }
            let p = GlobalLock(h) as *const u8;
            if p.is_null() {
                return None;
            }
            let n = GlobalSize(h);
            let mut b = SecureBuf::with_capacity(n + 14);
            b.extend(std::slice::from_raw_parts(p, n));
            GlobalUnlock(h);
            Some(b)
        };
        let out = if want_files {
            let h = GetClipboardData(CF_HDROP);
            let files = if h.is_null() { Vec::new() } else { drop_files(h as _) };
            Clip::Files(files)
        } else if want_png {
            match read(png) {
                Some(b) => Clip::Picture(from_bytes(b.as_bytes())),
                None => Clip::Nothing,
            }
        } else {
            match read(CF_DIB) {
                Some(dib) => Clip::Picture(dib_to_bmp(&dib).ok_or("The copied picture is in a form this app can't read.".to_string()).and_then(|bmp| from_bytes(bmp.as_bytes()))),
                None => Clip::Nothing,
            }
        };
        CloseClipboard();
        out
    }
}

#[cfg(windows)]
unsafe fn drop_files(h: windows_sys::Win32::UI::Shell::HDROP) -> Vec<PathBuf> {
    use windows_sys::Win32::UI::Shell::DragQueryFileW;
    unsafe {
        let n = DragQueryFileW(h, u32::MAX, std::ptr::null_mut(), 0);
        (0..n)
            .filter_map(|i| {
                let len = DragQueryFileW(h, i, std::ptr::null_mut(), 0) as usize;
                let mut buf = vec![0u16; len + 1];
                DragQueryFileW(h, i, buf.as_mut_ptr(), buf.len() as u32);
                (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
            })
            .collect()
    }
}

#[cfg(windows)]
/// A clipboard DIB as a .bmp file (the decoder reads files): the 14-byte file header in front.
fn dib_to_bmp(dib: &SecureBuf) -> Option<SecureBuf> {
    let d = dib.as_bytes();
    if d.len() < 40 {
        return None;
    }
    let u32_at = |i: usize| u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
    let header = u32_at(0) as usize;
    let bits = u16::from_le_bytes([d[14], d[15]]) as u32;
    let compression = u32_at(16);
    let used = u32_at(32);
    let masks = if header == 40 && compression == 3 /* BI_BITFIELDS */ { 12 } else { 0 };
    let colors = if used != 0 { used } else if bits <= 8 { 1 << bits } else { 0 } as u32;
    let offset = 14 + header + masks + colors as usize * 4;
    let mut out = SecureBuf::with_capacity(d.len() + 14);
    out.extend(b"BM");
    out.extend(&((d.len() + 14) as u32).to_le_bytes());
    out.extend(&[0, 0, 0, 0]);
    out.extend(&(offset as u32).to_le_bytes());
    out.extend(d);
    Some(out)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A 2x2 picture with see-through pixels (so it stays a PNG).
    pub fn tiny_picture() -> Picture {
        let mut img = image::RgbaImage::new(2, 2);
        img.put_pixel(0, 0, image::Rgba([255, 0, 0, 128]));
        from_image(DynamicImage::ImageRgba8(img)).unwrap()
    }

    #[test]
    fn shrinks_strips_and_encodes() {
        // a big opaque picture becomes a JPEG at most MAX_SIDE wide, with a small thumbnail
        let img = image::RgbImage::from_fn(3200, 1000, |x, _| image::Rgb([(x % 256) as u8, 40, 90]));
        let mut png = Vec::new();
        DynamicImage::ImageRgb8(img).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let p = from_bytes(&png).unwrap();
        assert_eq!(p.mime, "image/jpeg");
        let back = image::load_from_memory(p.data.as_bytes()).unwrap();
        assert_eq!((back.width(), back.height()), (1600, 500));
        assert!(p.data.as_bytes().starts_with(&[0xFF, 0xD8]));
        assert!(p.thumb.w <= THUMB && p.thumb.h <= THUMB && p.thumb.rgba.len() == (p.thumb.w * p.thumb.h * 4) as usize);
        // see-through pixels keep it a PNG
        let t = tiny_picture();
        assert_eq!(t.mime, "image/png");
        let mut url = SecureBuf::new();
        data_url(&t, &mut url);
        let text = std::str::from_utf8(url.as_bytes()).unwrap();
        let b64 = text.strip_prefix("data:image/png;base64,").unwrap();
        assert_eq!(base64::engine::general_purpose::STANDARD.decode(b64).unwrap(), t.data.as_bytes());
        assert!(from_bytes(b"not a picture").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn clipboard_dib_becomes_bmp() {
        // a 1x1 24-bit DIB: 40-byte header, then one padded row
        let mut d = vec![0u8; 44];
        d[0] = 40;
        d[4] = 1; // width
        d[8] = 1; // height
        d[12] = 1; // planes
        d[14] = 24; // bits
        d[40..43].copy_from_slice(&[10, 20, 30]);
        let mut dib = SecureBuf::new();
        dib.extend(&d);
        let bmp = dib_to_bmp(&dib).unwrap();
        let img = image::load_from_memory(bmp.as_bytes()).unwrap().to_rgb8();
        assert_eq!(img.get_pixel(0, 0).0, [30, 20, 10]);
    }
}
