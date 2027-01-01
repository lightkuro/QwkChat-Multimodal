//! Keeping chat text private while it's in memory.
//!
//! - [`ZeroOnFree`] is the global allocator: every heap block is wiped before it goes back to Windows, and
//!   `realloc` wipes the old block after copying. That covers the copies we don't own (Slint's strings and
//!   models, serde_json values, the renderer's buffers), so freed text never lingers on the heap.
//! - [`SecureBuf`] / [`SecureText`] hold the chat itself in pages of their own that are `VirtualLock`ed, so
//!   Windows keeps them out of the pagefile. Locking fails softly: the text still lives only in memory.
//! - [`copy_private`] puts text on the clipboard marked to stay out of clipboard history and cloud sync, and
//!   [`forget_clipboard`] empties it again on Clear/exit if it still holds what we put there.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, Ordering, compiler_fence};
#[cfg(windows)]
use std::sync::atomic::AtomicU32;

#[cfg(windows)]
use windows_sys::Win32::Foundation::{ERROR_NO_SYSTEM_RESOURCES, ERROR_WORKING_SET_QUOTA, GetLastError};
#[cfg(windows)]
use windows_sys::Win32::System::DataExchange::*;
#[cfg(windows)]
use windows_sys::Win32::System::Memory::*;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessWorkingSetSize, SetProcessWorkingSetSize};
use zeroize::Zeroize;

/// Overwrite `n` bytes at `p` with zeros in a way the optimiser keeps (the block is handed to an opaque free next).
#[inline]
unsafe fn wipe(p: *mut u8, n: usize) {
    if n > 0 {
        unsafe { std::ptr::write_bytes(p, 0, n) };
        compiler_fence(Ordering::SeqCst);
    }
}

pub struct ZeroOnFree;

unsafe impl GlobalAlloc for ZeroOnFree {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe {
            wipe(ptr, layout.size());
            System.dealloc(ptr, layout)
        }
    }
    /// Never let the system move a block for us: it would leave the old copy behind unwiped.
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        unsafe {
            let new_layout = Layout::from_size_align_unchecked(new_size, layout.align());
            let new = System.alloc(new_layout);
            if !new.is_null() {
                std::ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
                self.dealloc(ptr, layout);
            }
            new
        }
    }
}

const PAGE: usize = 4096;

/// Lock pages into RAM.
#[cfg(unix)]
fn lock(p: *mut u8, n: usize) -> bool {
    let ok = crate::linux::memory::lock(p, n);
    if !ok {
        ALL_LOCKED.store(false, Ordering::Relaxed);
    }
    ok
}

/// false once any buffer couldn't be locked (shown in the badge's tooltip)
static ALL_LOCKED: AtomicBool = AtomicBool::new(true);

pub fn all_locked() -> bool {
    ALL_LOCKED.load(Ordering::Relaxed)
}

#[cfg(windows)]
/// Lock pages into RAM; if the working-set quota is the limit, raise it once and retry.
fn lock(p: *mut u8, n: usize) -> bool {
    unsafe {
        if VirtualLock(p as _, n) != 0 {
            return true;
        }
        // (the second is what a thread gets while another one is raising the quota: it passes)
        if matches!(GetLastError(), ERROR_WORKING_SET_QUOTA | ERROR_NO_SYSTEM_RESOURCES) {
            // one thread at a time raises the quota (two at once would both start from the same size, and one
            // would lose its room), and each try asks for more: threads that lock without waiting here may use up what
            // was just made
            static RAISE: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _g = RAISE.lock().unwrap_or_else(|e| e.into_inner());
            let h = GetCurrentProcess();
            for k in 1..=12usize {
                if VirtualLock(p as _, n) != 0 {
                    return true;
                }
                let (mut min, mut max) = (0usize, 0usize);
                if GetProcessWorkingSetSize(h, &mut min, &mut max) == 0 {
                    break;
                }
                let extra = (n + 64 * PAGE) * k.min(6);
                SetProcessWorkingSetSize(h, min + extra, max.max(min + extra) + extra);
                if k > 4 {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            if VirtualLock(p as _, n) != 0 {
                return true;
            }
        }
    }
    ALL_LOCKED.store(false, Ordering::Relaxed);
    false
}

/// A byte buffer in its own locked pages, wiped when cleared, grown or dropped.
pub struct SecureBuf {
    ptr: *mut u8,
    cap: usize,
    len: usize,
    locked: bool,
}

// The buffer is uniquely owned, like a Vec<u8>.
unsafe impl Send for SecureBuf {}
unsafe impl Sync for SecureBuf {}

impl SecureBuf {
    pub const fn new() -> Self {
        Self { ptr: std::ptr::null_mut(), cap: 0, len: 0, locked: false }
    }

    pub fn with_capacity(n: usize) -> Self {
        let mut b = Self::new();
        b.reserve(n);
        b
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_bytes(&self) -> &[u8] {
        if self.ptr.is_null() { &[] } else { unsafe { std::slice::from_raw_parts(self.ptr, self.len) } }
    }

    pub fn as_mut_bytes(&mut self) -> &mut [u8] {
        if self.ptr.is_null() { &mut [] } else { unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) } }
    }

    /// Room for `extra` more bytes. Moves to new pages (and wipes the old ones) when it must grow.
    pub fn reserve(&mut self, extra: usize) {
        let need = self.len + extra;
        if need <= self.cap {
            return;
        }
        let cap = need.max(self.cap * 2).max(PAGE).div_ceil(PAGE) * PAGE;
        #[cfg(unix)]
        let p = crate::linux::memory::pages(cap);
        #[cfg(windows)]
        let p = unsafe { VirtualAlloc(std::ptr::null(), cap, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as *mut u8;
        if p.is_null() {
            std::alloc::handle_alloc_error(Layout::from_size_align(cap, PAGE).unwrap());
        }
        let locked = lock(p, cap);
        let len = self.len;
        if !self.ptr.is_null() {
            unsafe { std::ptr::copy_nonoverlapping(self.ptr, p, len) };
            self.release();
        }
        self.ptr = p;
        self.cap = cap;
        self.len = len;
        self.locked = locked;
    }

    pub fn extend(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.reserve(bytes.len());
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.ptr.add(self.len), bytes.len()) };
        self.len += bytes.len();
    }

    pub fn push(&mut self, b: u8) {
        self.extend(&[b]);
    }

    /// Writable spare room after the contents (at least `min` bytes); commit what was written with [`Self::advance`].
    pub fn spare(&mut self, min: usize) -> &mut [u8] {
        self.reserve(min);
        unsafe { std::slice::from_raw_parts_mut(self.ptr.add(self.len), self.cap - self.len) }
    }

    pub fn advance(&mut self, n: usize) {
        assert!(self.len + n <= self.cap);
        self.len += n;
    }

    /// Drop the first `n` bytes, moving the rest to the front and wiping what's left behind.
    pub fn consume(&mut self, n: usize) {
        let n = n.min(self.len);
        if n == 0 {
            return;
        }
        let rest = self.len - n;
        unsafe {
            std::ptr::copy(self.ptr.add(n), self.ptr, rest);
            wipe(self.ptr.add(rest), n);
        }
        self.len = rest;
    }

    pub fn truncate(&mut self, n: usize) {
        if n < self.len {
            unsafe { wipe(self.ptr.add(n), self.len - n) };
            self.len = n;
        }
    }

    pub fn clear(&mut self) {
        self.truncate(0);
    }

    fn release(&mut self) {
        if self.ptr.is_null() {
            return;
        }
        unsafe {
            let s = std::slice::from_raw_parts_mut(self.ptr, self.cap);
            s.zeroize();
            #[cfg(unix)]
            crate::linux::memory::give_back(self.ptr, self.cap);
            #[cfg(windows)]
            if self.locked {
                VirtualUnlock(self.ptr as _, self.cap);
            }
            #[cfg(windows)]
            VirtualFree(self.ptr as _, 0, MEM_RELEASE);
        }
        self.ptr = std::ptr::null_mut();
        self.cap = 0;
        self.len = 0;
        self.locked = false;
    }
}

/// So encoders and serializers can write straight into locked memory.
impl std::io::Write for SecureBuf {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.extend(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Default for SecureBuf {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for SecureBuf {
    fn clone(&self) -> Self {
        let mut b = Self::with_capacity(self.len);
        b.extend(self.as_bytes());
        b
    }
}

impl Zeroize for SecureBuf {
    fn zeroize(&mut self) {
        self.release();
    }
}

impl Drop for SecureBuf {
    fn drop(&mut self) {
        self.release();
    }
}

/// UTF-8 text in a [`SecureBuf`] (only ever appended to with whole `&str`s, so it stays valid UTF-8).
#[derive(Clone, Default)]
pub struct SecureText(SecureBuf);

impl SecureText {
    pub const fn new() -> Self {
        Self(SecureBuf::new())
    }

    pub fn from_str(s: &str) -> Self {
        let mut t = Self::new();
        t.push_str(s);
        t
    }

    pub fn push_str(&mut self, s: &str) {
        self.0.extend(s.as_bytes());
    }

    pub fn as_str(&self) -> &str {
        unsafe { std::str::from_utf8_unchecked(self.0.as_bytes()) }
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Cut to `n` bytes (rounded down to a character boundary).
    #[allow(dead_code)]
    pub fn truncate(&mut self, mut n: usize) {
        let s = self.as_str();
        while n < s.len() && !s.is_char_boundary(n) {
            n -= 1;
        }
        self.0.truncate(n);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Move the contents out into `dst` and leave this empty (wiped).
    pub fn drain_into(&mut self, dst: &mut SecureText) {
        dst.push_str(self.as_str());
        self.clear();
    }
}

/// Never shows the text.
impl std::fmt::Debug for SecureText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecureText({} bytes)", self.0.len())
    }
}

impl PartialEq for SecureText {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Zeroize for SecureText {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

/// Copy text, marked so that it stays out of clipboard histories.
#[cfg(unix)]
pub fn copy_private(text: &str) -> bool {
    // (coloured code is shown with hard spaces: they're copied as the plain ones they stand for)
    crate::linux::desktop::copy_text(text.replace('\u{a0}', " "))
}

#[cfg(unix)]
pub fn copy_private_picture(w: u32, h: u32, rgba: &[u8]) -> bool {
    w > 0 && h > 0 && rgba.len() == w as usize * h as usize * 4 && crate::linux::desktop::copy_picture(w, h, rgba)
}

#[cfg(unix)]
pub use crate::linux::desktop::forget as forget_clipboard;

// ---- clipboard ----------------------------------------------------------------------------------------------

#[cfg(windows)]
/// The clipboard's sequence number right after our last copy (0: nothing of ours there).
static OUR_CLIP: AtomicU32 = AtomicU32::new(0);

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
unsafe fn global_copy(bytes: &[u8]) -> *mut core::ffi::c_void {
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
        if !mem.is_null() {
            let p = GlobalLock(mem) as *mut u8;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            }
            GlobalUnlock(mem);
        }
        mem
    }
}

#[cfg(windows)]
/// Copy text so that Windows keeps it out of clipboard history (Win+V) and doesn't sync it to other devices.
pub fn copy_private(text: &str) -> bool {
    // (coloured code is shown with hard spaces: they're copied as the plain ones they stand for)
    let mut w: Vec<u16> = text.encode_utf16().map(|c| if c == 0xa0 { 0x20 } else { c }).collect();
    w.push(0);
    let bytes = unsafe { std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2) };
    let ok = copy_as(13 /* CF_UNICODETEXT */, bytes);
    w.zeroize();
    ok
}

#[cfg(windows)]
/// The same for a picture (RGBA pixels), as every app takes one: a 32-bit bitmap.
pub fn copy_private_picture(w: u32, h: u32, rgba: &[u8]) -> bool {
    if w == 0 || h == 0 || rgba.len() != w as usize * h as usize * 4 {
        return false;
    }
    let mut dib = SecureBuf::with_capacity(40 + rgba.len());
    // BITMAPINFOHEADER: its size, width, height (bottom row first), planes, bits
    dib.extend(&40u32.to_le_bytes());
    dib.extend(&w.to_le_bytes());
    dib.extend(&h.to_le_bytes());
    dib.extend(&1u16.to_le_bytes());
    dib.extend(&32u16.to_le_bytes());
    dib.extend(&[0u8; 24]);
    for row in rgba.chunks_exact(w as usize * 4).rev() {
        for p in row.chunks_exact(4) {
            // (on white where it's see-through: most apps don't know transparency in a bitmap)
            let on_white = |c: u8| ((c as u32 * p[3] as u32 + 255 * (255 - p[3] as u32)) / 255) as u8;
            dib.extend(&[on_white(p[2]), on_white(p[1]), on_white(p[0]), 255]);
        }
    }
    copy_as(8 /* CF_DIB */, dib.as_bytes())
}

#[cfg(windows)]
fn copy_as(format: u32, bytes: &[u8]) -> bool {
    let ok = unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            false
        } else {
            EmptyClipboard();
            let ok = !SetClipboardData(format, global_copy(bytes)).is_null();
            let zero = 0u32.to_ne_bytes();
            for name in ["ExcludeClipboardContentFromMonitorProcessing", "CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"] {
                let fmt = RegisterClipboardFormatW(wide(name).as_ptr());
                if fmt != 0 {
                    SetClipboardData(fmt, global_copy(&zero));
                }
            }
            CloseClipboard();
            ok
        }
    };
    if ok {
        OUR_CLIP.store(unsafe { GetClipboardSequenceNumber() }, Ordering::Relaxed);
    }
    ok
}

#[cfg(windows)]
/// Empty the clipboard if it still holds the text we last copied.
pub fn forget_clipboard() {
    let ours = OUR_CLIP.swap(0, Ordering::Relaxed);
    unsafe {
        if ours != 0 && GetClipboardSequenceNumber() == ours && OpenClipboard(std::ptr::null_mut()) != 0 {
            EmptyClipboard();
            CloseClipboard();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffers_are_locked() {
        // Linux lets a user lock 8 MB or so in all, which the tests beside this one take a part of: a process of its own
        #[cfg(unix)]
        if std::env::var_os("QWKCHAT_TEST_LOCKS").is_none() {
            let me = std::env::current_exe().unwrap();
            let o = std::process::Command::new(me).args(["--exact", "secure::tests::buffers_are_locked"]).env("QWKCHAT_TEST_LOCKS", "1").output().unwrap();
            return assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
        }
        // 64 buffers of 64 KiB: past the default working-set minimum, so the quota bump gets exercised
        let bufs: Vec<SecureBuf> = (0..64).map(|_| SecureBuf::with_capacity(64 * 1024)).collect();
        assert!(bufs.iter().all(|b| b.locked), "VirtualLock failed");
        assert!(all_locked());
    }

    #[test]
    fn many_threads_get_their_locks() {
        let all: Vec<_> = (0..8).map(|_| std::thread::spawn(|| (0..60).all(|i| SecureBuf::with_capacity(32 * 1024 * (1 + i % 5)).locked))).collect();
        assert!(all.into_iter().all(|t| t.join().unwrap()));
    }

    #[test]
    fn secure_text_grows_and_consumes() {
        let mut t = SecureText::new();
        for _ in 0..2000 {
            t.push_str("héllo ");
        }
        assert_eq!(t.len(), 2000 * 7);
        t.truncate(9); // "héllo " is 7 bytes; byte 9 falls inside the second 'é', so it rounds down to 8
        assert_eq!(t.as_str(), "héllo h");
        let mut b = SecureBuf::new();
        b.extend(b"line one\nline two\n");
        b.consume(9);
        assert_eq!(b.as_bytes(), b"line two\n");
    }
}
