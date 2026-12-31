//! Slint's winit backend, with one change: everything Slint copies (Ctrl+C / Ctrl+X in any text, selections in
//! formatted replies) goes through [`crate::secure::copy_private`], marked as private like the app's own copy buttons.
//! Every other call is forwarded unchanged. Then: one window for saved chats.

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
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
        // (what's only selected isn't put on the middle button's clipboard: chats are copied when that's asked for)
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

/// (Something Windows needs.)
pub fn guard_event_target() -> bool {
    true
}

// ---- one window for saved chats -------------------------------------------------------------------------------

/// One name per data folder (FNV-1a of its path), so a test folder doesn't clash with the real one.
fn name(data_dir: &Path) -> String {
    let h = data_dir.to_string_lossy().bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    format!("qwkchat-saved-{h:016x}")
}

fn socket(data_dir: &Path) -> PathBuf {
    crate::linux::runtime().join(name(data_dir) + ".sock")
}

/// Hold the saved chats of `data_dir` for the rest of the process. False if another QwkChat already does (that window has
/// those chats open).
pub fn claim_saved(data_dir: &Path) -> bool {
    let Some(l) = crate::linux::lock(&(name(data_dir) + ".lock"), Duration::ZERO) else { return false };
    std::mem::forget(l); // (kept on purpose: it is the claim, released when the process ends)
    let at = socket(data_dir);
    let _ = std::fs::remove_file(&at);
    if let Ok(l) = UnixListener::bind(&at) {
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut token = String::new();
                let _ = s.take(1000).read_to_string(&mut token);
                crate::later(to_front);
            }
        });
    }
    true
}

/// GNOME brings a window forward when the user asked for it there; otherwise it says that the window is ready.
fn to_front(a: &mut crate::App) {
    use slint::winit_030::winit::window::UserAttentionType;
    use slint::winit_030::WinitWindowAccessor;
    use slint::ComponentHandle;
    a.ui.window().with_winit_window(|w| {
        if w.is_minimized() == Some(true) {
            w.set_minimized(false);
        }
        w.focus_window();
        if !w.has_focus() {
            w.request_user_attention(Some(UserAttentionType::Informational));
        }
    });
}

/// Bring another QwkChat's saved-chats window to the front. False if there is none.
pub fn focus_saved_window() -> bool {
    UnixStream::connect(socket(&crate::settings::app_dir())).and_then(|mut s| s.write_all(b"front")).is_ok()
}
