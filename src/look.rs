//! How the window looks: its colour, and how large everything is drawn (on top of Windows' own scaling).

use std::sync::atomic::{AtomicBool, Ordering};

use slint::ComponentHandle;
use slint::platform::WindowEvent;
use slint::winit_030::{WinitWindowAccessor, winit};

use crate::{App, Bridge, Theme};

const STEPS: [u32; 7] = [90, 100, 110, 125, 140, 160, 180];

/// The size that suits a window of `w` × `h` (as it would be at 100 %): larger on a large one, where small text is
/// far away.
fn auto(w: f32, h: f32) -> u32 {
    match () {
        _ if w >= 2900.0 && h >= 1500.0 => 150,
        _ if w >= 2100.0 && h >= 1100.0 => 130,
        _ if w >= 1500.0 && h >= 800.0 => 115,
        _ => 100,
    }
}

/// Draw at the chosen size. (Windows' own scaling comes back by itself when the window moves to another screen, so
/// this runs again after each change of size or scale.)
pub fn apply(a: &mut App) {
    let w = a.ui.window();
    let Some((screen, size)) = w.with_winit_window(|w| (w.scale_factor() as f32, w.inner_size())) else { return };
    if size.width == 0 || size.height == 0 {
        return; // minimised
    }
    let zoom = match a.settings.zoom {
        0 => auto(size.width as f32 / screen, size.height as f32 / screen),
        z => z,
    };
    let want = screen * zoom as f32 / 100.0;
    if (w.scale_factor() - want).abs() > 0.004 {
        w.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: want });
        w.dispatch_event(WindowEvent::Resized { size: slint::LogicalSize::new(size.width as f32 / want, size.height as f32 / want) });
        w.request_redraw();
    }
    // (formulas are drawn at the size they're shown at)
    let px = (want * 100.0) as u32;
    if crate::ui::SCALE.swap(px, Ordering::Relaxed) != px {
        crate::rebuild_rows(a);
    }
    let b = a.ui.global::<Bridge>();
    b.set_zoom_now(format!("{zoom}%").into());
    b.set_zoom(if a.settings.zoom == 0 { "auto".into() } else { a.settings.zoom.to_string().into() });
}

pub fn set_zoom(a: &mut App, id: &str) {
    a.settings.zoom = id.parse().unwrap_or(0);
    let _ = a.settings.save();
    apply(a);
}

/// One step larger or smaller (0: back to automatic).
pub fn zoom_by(a: &mut App, by: i32) {
    let now: u32 = a.ui.global::<Bridge>().get_zoom_now().trim_end_matches('%').parse().unwrap_or(100);
    a.settings.zoom = match by {
        0 => 0,
        1.. => STEPS.into_iter().find(|s| *s > now).unwrap_or(180),
        _ => STEPS.into_iter().rev().find(|s| *s < now).unwrap_or(90),
    };
    let _ = a.settings.save();
    apply(a);
    let text = format!("Size: {}{}", a.ui.global::<Bridge>().get_zoom_now(), if by == 0 { " (automatic)" } else { "" });
    crate::flash(a, &text);
}

/// Dark or light: as chosen, else as Windows is.
pub fn dark(s: &crate::settings::Settings) -> bool {
    match s.theme.as_str() {
        "dark" => true,
        "light" => false,
        _ => crate::ui::system_dark(),
    }
}

/// Show it (Windows' own setting may have changed too).
pub fn sync_dark(a: &mut App) {
    use slint::winit_030::winit::window::Theme as Frame;
    a.ui.global::<Bridge>().set_theme_mode(a.settings.theme.as_str().into());
    let dark = dark(&a.settings);
    if dark == a.dark {
        return;
    }
    a.dark = dark;
    paint(&a.ui, &a.settings.color, dark);
    crate::rebuild_rows(a);
    a.ui.window().with_winit_window(|w| w.set_theme(Some(if dark { Frame::Dark } else { Frame::Light })));
}

/// "light", "dark", "" (as Windows is), or "other": what isn't shown now. (When that's what Windows has, it's followed again.)
pub fn set_theme(a: &mut App, to: &str) {
    a.settings.theme = match to {
        "other" if a.dark == crate::ui::system_dark() => if a.dark { "light" } else { "dark" },
        "light" | "dark" => to,
        _ => "",
    }
    .to_string();
    let _ = a.settings.save();
    sync_dark(a);
}

/// Show or hide the list of saved chats.
pub fn set_side(a: &mut App, on: bool) {
    a.settings.side = on;
    let _ = a.settings.save();
    a.ui.global::<Bridge>().set_side_open(on);
}

/// One theme's colours in light or dark, in the order of the window's `Palette`.
type Colors = [u32; 10];

/// The themes: id, name, light, dark. (White text on an accent, and an ink on its background, have a contrast of 4.5 or more.)
pub const THEMES: [(&str, &str, Colors, Colors); 6] = [
    ("blue", "Blue", [0xf7f5f1, 0xfffefc, 0xf1eee8, 0xf4f1ec, 0xfffefc, 0x3d5afe, 0x2f45e8, 0x5571ff, 0x3f56f0, 0x3450ee], [0x1f1e22, 0x2a292e, 0x34333a, 0x18171b, 0x3a3940, 0x3d5afe, 0x2f45e8, 0x5571ff, 0x3f56f0, 0x8ea2ff]),
    ("purple", "Purple", [0xf7f4f9, 0xfffeff, 0xf0ebf4, 0xf4f0f7, 0xfffeff, 0x7d45ea, 0x6430cd, 0x9262f3, 0x7841e0, 0x6a32d6], [0x201d25, 0x2b2732, 0x36313f, 0x18161c, 0x3b3644, 0x7d45ea, 0x6430cd, 0x9262f3, 0x7841e0, 0xbda0ff]),
    ("mint", "Mint", [0xf0f5f3, 0xffffff, 0xebf2ef, 0xf5f9f7, 0xffffff, 0x0b7f5c, 0x086a4c, 0x0d9068, 0x0a7655, 0x0a7454], [0x1a201e, 0x242b28, 0x2d3532, 0x121614, 0x34403b, 0x0b7f5c, 0x086a4c, 0x0d9068, 0x0a7655, 0x4fd8a8]),
    ("rose", "Rose", [0xf8f2f4, 0xffffff, 0xf6ecf0, 0xfbf7f9, 0xffffff, 0xc4356a, 0xa9285a, 0xd44a7d, 0xb93163, 0xb02c5a], [0x231e20, 0x2e272a, 0x383034, 0x181416, 0x40373b, 0xc4356a, 0xa9285a, 0xd44a7d, 0xb93163, 0xff9dbd]),
    ("paper", "Paper", [0xf4efe4, 0xfcf9f2, 0xefe8da, 0xf8f3e9, 0xfffdf8, 0x8a5a2b, 0x744a21, 0x9b6a38, 0x805227, 0x7d4f22], [0x23201b, 0x2d2a24, 0x37332c, 0x191713, 0x3f3b33, 0x8a5a2b, 0x744a21, 0x9b6a38, 0x805227, 0xe2b583]),
    ("midnight", "Midnight", [0xedf1f8, 0xffffff, 0xe6ecf6, 0xf3f6fb, 0xffffff, 0x2b6bd0, 0x1f58b3, 0x3b7ce2, 0x2a66c6, 0x215fbe], [0x0f1623, 0x182132, 0x212c40, 0x0a0f19, 0x263248, 0x2b6bd0, 0x1f58b3, 0x3b7ce2, 0x2a66c6, 0x86b8ff]),
];

fn theme(id: &str) -> &'static (&'static str, &'static str, Colors, Colors) {
    THEMES.iter().find(|t| t.0 == id).unwrap_or(&THEMES[0])
}

fn palette(c: &Colors) -> crate::Palette {
    let [bg, card, card2, code, tip, accent, accent2, hot, hot2, ink] = c.map(|c| slint::Color::from_argb_encoded(0xff00_0000 | c));
    crate::Palette { bg, card, card2, code, tip, accent, accent2, hot, hot2, ink }
}

/// Give the window a theme's colours.
pub fn paint(ui: &crate::ChatWindow, id: &str, dark: bool) {
    let t = theme(id);
    let g = ui.global::<Theme>();
    g.set_dark(dark);
    g.set_p(palette(if dark { &t.3 } else { &t.2 }));
    crate::ui::DARK.store(dark, Ordering::Relaxed);
    let b = ui.global::<Bridge>();
    b.set_theme(t.0.into());
    b.set_themes(slint::ModelRc::new(slint::VecModel::from(THEMES.iter().map(|t| crate::ThemeItem { id: t.0.into(), name: t.1.into(), p: palette(if dark { &t.3 } else { &t.2 }) }).collect::<Vec<_>>())));
}

/// The same for the phone page, which picks light or dark itself: its CSS variables.
pub fn page_colors(id: &str) -> serde_json::Value {
    let t = theme(id);
    let one = |c: &Colors, user: &str, on: &str| {
        let h = |i: usize| format!("#{:06x}", c[i]);
        serde_json::json!({"--bg": h(0), "--card": h(1), "--raise": h(if user == "1f" { 1 } else { 2 }), "--code": h(3), "--accent": h(5), "--accent2": h(6), "--ink": h(9), "--user": h(5) + user, "--on": h(5) + on})
    };
    serde_json::json!({"light": one(&t.2, "1f", "22"), "dark": one(&t.3, "47", "45")})
}

pub fn set_color(a: &mut App, id: &str) {
    a.settings.color = theme(id).0.to_string();
    let _ = a.settings.save();
    paint(&a.ui, id, a.dark);
    a.remote_dirty = true;
    crate::sync_guests(a);
}

/// Fonts to pick: the family, what's said about it, its file in Windows ("": it's in the app), and if it's for code too
/// (or only for code).
#[cfg(windows)]
const FONTS: [(&str, &str, &str, bool, bool); 9] = [
    ("Paper Mono", "even-width, by Paper", "", true, true),
    ("Bahnschrift", "narrow and technical", "bahnschrift.ttf", true, false),
    ("Verdana", "wide, easy to read", "verdana.ttf", true, false),
    ("Trebuchet MS", "soft and friendly", "trebuc.ttf", true, false),
    ("Georgia", "a classic book face", "georgia.ttf", true, false),
    ("Sitka Text", "for long reading", "SitkaVF.ttf", true, false),
    ("Cascadia Mono", "Windows Terminal's", "CascadiaMono.ttf", true, true),
    ("Cascadia Code", "with joined symbols", "CascadiaCode.ttf", false, true),
    ("Lucida Console", "small and wide", "lucon.ttf", false, true),
];

/// On Linux: those most distributions have or offer, by the family's name.
#[cfg(unix)]
const FONTS: [(&str, &str, &str, bool, bool); 12] = [
    ("Paper Mono", "even-width, by Paper", "", true, true),
    ("Adwaita Sans", "GNOME's", "Adwaita Sans", true, false),
    ("Ubuntu Sans", "Ubuntu's", "Ubuntu Sans", true, false),
    ("Ubuntu", "Ubuntu's, before", "Ubuntu", true, false),
    ("Cantarell", "GNOME's, before", "Cantarell", true, false),
    ("Noto Sans", "plain, for every script", "Noto Sans", true, false),
    ("DejaVu Sans", "wide, easy to read", "DejaVu Sans", true, false),
    ("DejaVu Serif", "a book face", "DejaVu Serif", true, false),
    ("Adwaita Mono", "GNOME's", "Adwaita Mono", true, true),
    ("Ubuntu Sans Mono", "Ubuntu's", "Ubuntu Sans Mono", true, true),
    ("JetBrains Mono", "with joined symbols", "JetBrains Mono", false, true),
    ("Fira Code", "with joined symbols", "Fira Code", false, true),
];

/// The usual fonts: for text and for code.
#[cfg(windows)]
fn usual() -> (&'static str, &'static str) {
    ("Segoe UI Variable Text", "Consolas")
}

/// The first there is of what desktops use themselves ("": whatever fontconfig says).
#[cfg(unix)]
fn usual() -> (&'static str, &'static str) {
    static U: std::sync::OnceLock<(&str, &str)> = std::sync::OnceLock::new();
    *U.get_or_init(|| {
        let first = |l: &[&'static str]| l.iter().find(|f| families().iter().any(|x| x == *f)).copied();
        (first(&["Adwaita Sans", "Ubuntu Sans", "Ubuntu", "Cantarell", "Noto Sans", "DejaVu Sans"]).unwrap_or(""), first(&["Adwaita Mono", "Ubuntu Sans Mono", "Ubuntu Mono", "Noto Sans Mono", "DejaVu Sans Mono"]).unwrap_or("Paper Mono"))
    })
}

#[cfg(unix)]
fn families() -> &'static [String] {
    static F: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    F.get_or_init(crate::linux::font_families)
}

#[cfg(unix)]
fn fonts(code: bool) -> Vec<crate::PickItem> {
    let u = if code { usual().1 } else { usual().0 };
    let first = crate::PickItem { id: "".into(), name: if u.is_empty() { "System font" } else { u }.into(), note: "the usual one".into() };
    let more = FONTS.iter().filter(|f| if code { f.4 } else { f.3 } && f.0 != u && (f.2.is_empty() || families().iter().any(|x| x == f.2)));
    std::iter::once(first).chain(more.map(|f| crate::PickItem { id: f.0.into(), name: f.0.into(), note: f.1.into() })).collect()
}

#[cfg(windows)]
fn fonts(code: bool) -> Vec<crate::PickItem> {
    let dir = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into())).join("Fonts");
    let usual = crate::PickItem { id: "".into(), name: if code { "Consolas" } else { "Segoe UI" }.into(), note: "the usual one".into() };
    let more = FONTS.iter().filter(|f| if code { f.4 } else { f.3 } && (f.2.is_empty() || dir.join(f.2).exists()));
    std::iter::once(usual).chain(more.map(|f| crate::PickItem { id: f.0.into(), name: f.0.into(), note: f.1.into() })).collect()
}

/// Show the chosen fonts (one that's gone from this PC: the usual one).
pub fn sync_fonts(a: &App) {
    let (b, g) = (a.ui.global::<Bridge>(), a.ui.global::<Theme>());
    let (text, code) = (fonts(false), fonts(true));
    let known = |l: &[crate::PickItem], f: &str| if l.iter().any(|i| i.id == f) { f.to_string() } else { String::new() };
    let (font, mono) = (known(&text, &a.settings.font), known(&code, &a.settings.mono));
    g.set_font(if font.is_empty() { usual().0 } else { &font }.into());
    g.set_mono(if mono.is_empty() { usual().1 } else { &mono }.into());
    b.set_font(font.into());
    b.set_mono_font(mono.into());
    b.set_fonts(slint::ModelRc::new(slint::VecModel::from(text)));
    b.set_mono_fonts(slint::ModelRc::new(slint::VecModel::from(code)));
}

pub fn set_font(a: &mut App, code: bool, id: &str) {
    if code { a.settings.mono = id.to_string() } else { a.settings.font = id.to_string() }
    let _ = a.settings.save();
    sync_fonts(a);
}

/// The window came to the front, or went behind: the scenes on empty pages move only in front, and never when Windows'
/// animation effects are off.
pub fn front(a: &App, front: bool) {
    #[cfg(unix)]
    let on = crate::linux::desktop::animations() as i32;
    #[cfg(windows)]
    let on = {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
        let mut on: i32 = 1;
        unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &mut on as *mut i32 as *mut _, 0) };
        on
    };
    a.ui.global::<Bridge>().set_lively(front && on != 0);
}

macro_rules! icon {
    ($id:literal) => {
        [include_bytes!(concat!("../assets/icons/", $id, "-32.png")), include_bytes!(concat!("../assets/icons/", $id, "-48.png")), include_bytes!(concat!("../assets/icons/", $id, "-192.png"))]
    };
}

/// The app's icons: an id, its name, and it at 32, 48 and 192 pixels. (The file's own icon, in Explorer, stays.)
pub const ICONS: [(&str, &str, [&[u8]; 3]); 7] = [
    ("purple", "Purple, like QwkTray", icon!("purple")),
    ("light", "Lilac", icon!("lilac")),
    ("soft", "Soft lilac", icon!("soft")),
    ("orchid", "Orchid", icon!("orchid")),
    ("violet", "Violet", icon!("violet")),
    ("pale", "Pale lilac, dark face", icon!("pale")),
    ("pink", "Lilac to pink", icon!("pink")),
];


/// The chosen icon's pictures.
pub fn icon_files(id: &str) -> [&'static [u8]; 3] {
    ICONS.iter().find(|i| i.0 == id).unwrap_or(&ICONS[0]).2
}

pub fn icon_items() -> Vec<crate::IconItem> {
    ICONS.iter().filter_map(|i| Some(crate::IconItem { id: i.0.into(), name: i.1.into(), picture: crate::attach::pixels(i.2[2])?.to_slint() })).collect()
}

/// Show the chosen icon: on the window and the taskbar, in the header, and on the phone page.
pub fn apply_icon(a: &App) {
    #[cfg(windows)]
    use slint::winit_030::winit::platform::windows::WindowExtWindows;
    let files = icon_files(&a.settings.icon);
    let icon = |b: &[u8]| {
        let t = crate::attach::pixels(b)?;
        winit::window::Icon::from_rgba(t.rgba.as_bytes().to_vec(), t.w, t.h).ok()
    };
    let b = a.ui.global::<Bridge>();
    if let Some(t) = crate::attach::pixels(files[2]) {
        b.set_logo(t.to_slint());
    }
    b.set_app_icon(a.settings.icon.as_str().into());
    b.set_app_icons(slint::ModelRc::new(slint::VecModel::from(icon_items())));
    a.ui.window().with_winit_window(|w| {
        w.set_window_icon(icon(files[0]));
        #[cfg(windows)]
        w.set_taskbar_icon(icon(files[1]));
    });
    crate::remote::set_icon(files[2]);
}

pub fn set_icon(a: &mut App, id: &str) {
    if ICONS.iter().any(|i| i.0 == id) {
        a.settings.icon = id.to_string();
        let _ = a.settings.save();
        apply_icon(a);
        a.remote_dirty = true;
    }
}

static CTRL: AtomicBool = AtomicBool::new(false);

/// The window's own events: its size changed, or Ctrl with + - 0. True when it was a key for this.
pub fn event(e: &winit::event::WindowEvent) -> bool {
    use winit::event::WindowEvent as E;
    if matches!(e, E::KeyboardInput { .. } | E::MouseInput { .. } | E::MouseWheel { .. } | E::Ime(_)) {
        crate::preload::touched();
    }
    match e {
        E::Resized(_) | E::ScaleFactorChanged { .. } => {
            crate::later(apply);
        }
        E::ModifiersChanged(m) => {
            // (AltGr is Ctrl+Alt, and types things)
            CTRL.store(m.state().control_key() && !m.state().alt_key(), Ordering::Relaxed);
        }
        E::KeyboardInput { event, .. } if CTRL.load(Ordering::Relaxed) => {
            let winit::keyboard::Key::Character(c) = &event.logical_key else { return false };
            if c.eq_ignore_ascii_case("b") {
                if event.state.is_pressed() && !event.repeat {
                    crate::later(|a| {
                        // (in a small window and a temporary chat the sidebar opens over the chat)
                        if a.ui.global::<Bridge>().get_saved_mode() && !a.ui.get_narrow() {
                            set_side(a, !a.settings.side);
                        } else {
                            a.ui.set_side_over(!a.ui.get_side_over());
                        }
                    });
                }
                return true;
            }
            // (in Settings: to its "Find a setting")
            if c.eq_ignore_ascii_case("f") {
                if event.state.is_pressed() && !event.repeat {
                    crate::later(|a| {
                        let b = a.ui.global::<Bridge>();
                        if b.get_settings_open() {
                            b.set_find_focus(b.get_find_focus() + 1);
                        }
                    });
                }
                return true;
            }
            let by = match c.as_str() {
                "+" | "=" => 1,
                "-" | "_" => -1,
                "0" => 0,
                _ => return false,
            };
            if event.state.is_pressed() {
                crate::later(move |a| zoom_by(a, by));
            }
            return true;
        }
        _ => {}
    }
    false
}

#[cfg(test)]
mod tests {
    use super::auto;

    #[test]
    fn a_large_window_gets_larger_text() {
        assert_eq!((auto(900.0, 700.0), auto(1920.0, 1000.0), auto(2560.0, 1380.0), auto(1900.0, 600.0), auto(3840.0, 2100.0)), (100, 115, 130, 100, 150));
    }
}
