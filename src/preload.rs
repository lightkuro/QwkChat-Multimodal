//! Loading the chat's model as soon as you start typing, so less of the wait is left when you send. If nothing is
//! sent and the window is left alone for a while, the model is unloaded again.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use slint::ComponentHandle;

use crate::session::Compose;
use crate::{App, Bridge, app, busy, flash, later, server, swap};

/// Seconds since 1970 of the last key, click or turn of the wheel in the window.
static TOUCHED: AtomicU64 = AtomicU64::new(0);

/// A model loaded for something being typed, and not used yet.
pub struct Preload {
    pub model: String,
    /// it's in (or the gateway said it can't be)
    ready: bool,
}

pub fn touched() {
    TOUCHED.store(crate::session::now_secs(), Ordering::Relaxed);
}

fn idle() -> u64 {
    crate::session::now_secs().saturating_sub(TOUCHED.load(Ordering::Relaxed))
}

/// The message box changed.
pub fn typed(a: &mut App, text: &str) {
    if !a.settings.preload || text.trim().is_empty() || text.starts_with('/') || busy(a) || a.closing || a.coming_back || !a.errands.is_empty() || a.session.compose != Compose::Chat || a.stage.is_on() {
        return;
    }
    start(a);
}

fn start(a: &mut App) {
    let Some(port) = a.gateway else { return };
    let model = a.endpoint.preset.clone();
    if a.preload.as_ref().is_some_and(|p| p.model == model) || swap::chat_model_loaded(a) {
        return;
    }
    // (one the tray loads only by hand stays as it is)
    if !a.models.iter().any(|m| m.id == model && m.kind == "text" && m.policy != "manual") {
        return;
    }
    let here = (model.clone(), a.current.get());
    a.used.retain(|u| *u != here);
    a.used.push(here);
    swap::forget(a);
    let room = swap::room(a);
    touched();
    a.preload = Some(Preload { model: model.clone(), ready: false });
    a.preload_timer.start(slint::TimerMode::Repeated, Duration::from_secs(3), crate::seats::seated(|| app(tick)));
    crate::refresh_status(a);
    crate::seats::spawn(move || {
        if let Some(room) = room {
            swap::make_room(&room, &model, "", &|| false, &|_| {});
        }
        let _ok = server::gateway_load(port, &model);
        #[cfg(any(debug_assertions, feature = "trace"))]
        crate::trace_line(format!("[preload] {model}: {_ok}"));
        later(move |a| {
            if let Some(p) = a.preload.as_mut().filter(|p| p.model == model) {
                p.ready = true;
            }
            crate::refresh_status(a);
        });
    });
}

/// Is the chat's model being loaded for what's typed?
pub fn loading(a: &App) -> bool {
    a.preload.as_ref().is_some_and(|p| !p.ready && p.model == a.endpoint.preset)
}

/// A message is going to `model`: it stays, like any model that's used.
pub fn used(a: &mut App, model: &str) {
    if a.preload.as_ref().is_some_and(|p| p.model == model) {
        a.preload = None;
        a.preload_timer.stop();
    }
}

fn tick(a: &mut App) {
    let Some(p) = &a.preload else {
        a.preload_timer.stop();
        return;
    };
    if !p.ready || busy(a) || idle() < a.settings.preload_secs as u64 {
        return;
    }
    drop_it(a, true);
}

fn drop_it(a: &mut App, tell: bool) -> Option<std::thread::JoinHandle<()>> {
    let p = a.preload.take()?;
    a.preload_timer.stop();
    let port = a.gateway?;
    // (one the tray is told to keep stays)
    if a.models.iter().any(|m| m.id == p.model && m.policy == "keep") {
        return None;
    }
    if tell {
        flash(a, "Nothing was sent, so the model is unloaded again");
    }
    Some(crate::seats::spawn(move || {
        if server::gateway_busy(port, &p.model) == Some(false) {
            let _r = server::gateway_unload(port, &p.model);
            #[cfg(any(debug_assertions, feature = "trace"))]
            crate::trace_line(format!("[preload] unloaded {}: {}", p.model, matches!(_r, server::Unload::Done | server::Unload::NotLoaded)));
        }
    }))
}

/// The window closes: a model loaded for nothing goes too. (The tray does it; this only gets the word out.)
pub fn closing(a: &mut App) {
    if let Some(t) = drop_it(a, false) {
        let until = std::time::Instant::now() + Duration::from_secs(3);
        while !t.is_finished() && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

pub fn set_on(a: &mut App, on: bool) {
    a.settings.preload = on;
    let _ = a.settings.save();
    if !on {
        drop_it(a, false);
    }
    a.ui.global::<Bridge>().set_preload(on);
    let t = match a.settings.preload_secs { 30 => "30 seconds", 120 => "2 minutes", _ => "a minute" };
    flash(a, &if on { format!("The model loads as soon as you type, and is unloaded after {t} of nothing") } else { "The model loads when you send, as usual".into() });
}

pub fn set_secs(a: &mut App, id: &str) {
    a.settings.preload_secs = id.parse().ok().filter(|n| [30, 60, 120].contains(n)).unwrap_or(60);
    let _ = a.settings.save();
    a.ui.global::<Bridge>().set_preload_secs(a.settings.preload_secs.to_string().into());
}
