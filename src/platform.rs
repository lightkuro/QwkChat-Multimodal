//! Slint's winit backend, with one change: everything Slint copies (Ctrl+C / Ctrl+X in any text, selections in
//! formatted replies) goes through [`crate::secure::copy_private`], so it stays out of clipboard history and
//! cloud sync like the app's own copy buttons. Every other call is forwarded unchanged.

use std::rc::Rc;
use std::time::Duration;

use i_slint_backend_winit::Backend;
use i_slint_core::platform::{Clipboard, EventLoopProxy, Platform, PlatformError, WindowAdapter};
use i_slint_core::{InternalToken, SlintContextWeak};

pub struct PrivateClipboard(pub Backend);

impl Platform for PrivateClipboard {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        self.0.create_window_adapter()
    }
    fn run_event_loop(&self) -> Result<(), PlatformError> {
        self.0.run_event_loop()
    }
    fn process_events(&self, timeout: Option<Duration>, token: InternalToken) -> Result<core::ops::ControlFlow<()>, PlatformError> {
        self.0.process_events(timeout, token)
    }
    fn bind_context(&self, ctx: SlintContextWeak, token: InternalToken) {
        self.0.bind_context(ctx, token)
    }
    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        self.0.new_event_loop_proxy()
    }
    fn duration_since_start(&self) -> Duration {
        self.0.duration_since_start()
    }
    fn click_interval(&self) -> Duration {
        self.0.click_interval()
    }
    fn cursor_flash_cycle(&self) -> Duration {
        self.0.cursor_flash_cycle()
    }
    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        // Windows has no selection clipboard; only the normal one is written, and only privately
        if clipboard == Clipboard::DefaultClipboard {
            match crate::select::all() {
                Some(all) => crate::secure::copy_private(&all),
                None => crate::secure::copy_private(text),
            };
        }
    }
    fn clipboard_text(&self, clipboard: Clipboard) -> Option<String> {
        self.0.clipboard_text(clipboard)
    }
    fn debug_log(&self, arguments: core::fmt::Arguments) {
        self.0.debug_log(arguments)
    }
    fn open_url(&self, url: &str) -> Result<(), PlatformError> {
        self.0.open_url(url)
    }
}

/// winit keeps a hidden top-level window per UI thread ("Winit Thread Event Target") that carries every
/// `invoke_from_event_loop` and `quit_event_loop`. Anything that posts WM_CLOSE to all of a process's windows
/// (`taskkill` without /F, some window managers) destroys it, and after that the app can no longer quit or hear
/// from its worker threads. This makes that window ignore WM_CLOSE; the real window still closes normally.
pub fn guard_event_target() -> bool {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumThreadWindows, GetClassNameW, WM_CLOSE};

    unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM, _id: usize, _data: usize) -> LRESULT {
        if msg == WM_CLOSE {
            return 0;
        }
        unsafe { DefSubclassProc(h, msg, w, l) }
    }
    unsafe extern "system" fn each(h: HWND, found: LPARAM) -> windows_sys::core::BOOL {
        let mut name = [0u16; 64];
        let n = unsafe { GetClassNameW(h, name.as_mut_ptr(), name.len() as i32) }.max(0) as usize;
        if String::from_utf16_lossy(&name[..n]) == "Winit Thread Event Target"
            && unsafe { SetWindowSubclass(h, Some(proc), 0x5157_454E, 0) } != 0
        {
            unsafe { *(found as *mut bool) = true };
        }
        1
    }
    let mut found = false;
    unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(each), &mut found as *mut bool as LPARAM) };
    found
}

// ---- one window for saved chats -------------------------------------------------------------------------------

/// Hold a named mutex for the saved chats of `data_dir` for the rest of the process. False if another QwkChat
/// already holds it (that window has those chats open).
pub fn claim_saved(data_dir: &std::path::Path) -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    // one name per data folder (FNV-1a of its path), so a test folder doesn't clash with the real one
    let mut h: u64 = 0xcbf29ce484222325;
    for b in data_dir.to_string_lossy().to_lowercase().bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    // (the app's old name: an old copy and this one must not open the same chats at once)
    let name: Vec<u16> = format!("Local\\QwenChat-Saved-{h:016x}").encode_utf16().chain(Some(0)).collect();
    unsafe {
        let m = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        // (the handle is kept open on purpose: it is the claim, released when the process ends)
        !(m.is_null() || GetLastError() == ERROR_ALREADY_EXISTS)
    }
}

/// Bring another QwkChat's saved-chats window to the front. False if there is none.
pub fn focus_saved_window() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows_sys::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe extern "system" fn each(h: HWND, found: LPARAM) -> i32 {
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, &mut pid);
            if pid == GetCurrentProcessId() || IsWindowVisible(h) == 0 {
                return 1;
            }
            let mut buf = [0u16; 128];
            let n = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
            // (either name: the app was called Qwen Chat before)
            if !["QwkChat", "Qwen Chat"].contains(&String::from_utf16_lossy(&buf[..n.max(0) as usize]).as_str()) {
                return 1;
            }
            // and it really is QwkChat (not another program with that title)
            let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if p.is_null() {
                return 1;
            }
            let mut path = [0u16; 520];
            let mut len = path.len() as u32;
            let ok = QueryFullProcessImageNameW(p, 0, path.as_mut_ptr(), &mut len) != 0;
            CloseHandle(p);
            let path = String::from_utf16_lossy(&path[..len as usize]).to_lowercase();
            if !ok || !["\\qwkchat.exe", "\\qwenchat.exe"].iter().any(|e| path.ends_with(e)) {
                return 1;
            }
            *(found as *mut HWND) = h;
            0
        }
    }
    let mut found: HWND = std::ptr::null_mut();
    unsafe {
        EnumWindows(Some(each), &mut found as *mut HWND as LPARAM);
        if found.is_null() {
            return false;
        }
        if IsIconic(found) != 0 {
            ShowWindow(found, SW_RESTORE);
        }
        SetForegroundWindow(found);
    }
    true
}
