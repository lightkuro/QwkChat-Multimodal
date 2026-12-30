//! Seats: the window on this PC is one, and every device signed in on the remote page has another. A seat is a whole
//! `App` with a window of its own that is never shown: its own chat, page, open folders, reply being written and
//! sound. What someone does on their phone is done there, and the window here doesn't follow.
//!
//! They share what's on disk: the saved chats, the agents, the voices and the settings. Whoever changes one of those
//! tells the others (`tell`), which read it again.
//!
//! Everything runs on the window's thread, so `HERE` says whose turn it is. Whatever goes on later (a thread, a timer,
//! an event) takes its seat along: `spawn`, `seated` and `later` in `main.rs` see to that.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

use slint::ComponentHandle;

use crate::remote::Hub;
use crate::session::Mode;
use crate::settings::Settings;
use crate::session::ChatId;
use crate::store::ChatStore;
use crate::{App, Bridge, ChatWindow};

/// The window on this PC.
pub const WINDOW: u32 = 0;
/// A device that hasn't asked for anything this long has left (its chat is saved; a private one is wiped).
const IDLE: Duration = Duration::from_secs(30 * 60);
const MAX: usize = 8;

type Slot = Rc<RefCell<Option<App>>>;

thread_local! {
    static HERE: Cell<u32> = const { Cell::new(WINDOW) };
    static SLOTS: RefCell<BTreeMap<u32, Slot>> = const { RefCell::new(BTreeMap::new()) };
}
static OPEN: AtomicUsize = AtomicUsize::new(0);
static NEXT: AtomicU32 = AtomicU32::new(1);

/// Whose turn it is.
pub fn here() -> u32 {
    HERE.with(|h| h.get())
}

/// A number nothing else here has.
pub fn number() -> u64 {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}

/// Do it as that seat.
pub fn within<T>(seat: u32, f: impl FnOnce() -> T) -> T {
    let was = HERE.with(|h| h.replace(seat));
    let out = f();
    HERE.with(|h| h.set(was));
    out
}

/// A thread that goes on for this seat.
pub fn spawn<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> std::thread::JoinHandle<T> {
    let seat = here();
    std::thread::spawn(move || within(seat, f))
}

/// For timers: what's called goes on for this seat.
pub fn seated(mut f: impl FnMut() + 'static) -> impl FnMut() + 'static {
    let seat = here();
    move || within(seat, &mut f)
}

pub fn slot(seat: u32) -> Option<Slot> {
    SLOTS.with(|s| s.borrow().get(&seat).cloned())
}

pub fn put(seat: u32, a: App) {
    SLOTS.with(|s| s.borrow_mut().insert(seat, Rc::new(RefCell::new(Some(a)))));
    OPEN.fetch_add(1, Ordering::SeqCst);
}

pub fn take(seat: u32) -> Option<App> {
    let a = slot(seat)?.try_borrow_mut().ok()?.take();
    SLOTS.with(|s| s.borrow_mut().remove(&seat));
    if a.is_some() {
        OPEN.fetch_sub(1, Ordering::SeqCst);
    }
    a
}

/// The window's first.
pub fn all() -> Vec<u32> {
    SLOTS.with(|s| s.borrow().keys().copied().collect())
}

/// Something everyone shares has changed: tell the other seats (a moment later, each as itself).
pub fn tell(f: impl Fn(&mut App) + Send + 'static) {
    if OPEN.load(Ordering::SeqCst) < 2 {
        return;
    }
    let me = here();
    let _ = slint::invoke_from_event_loop(move || {
        for s in all().into_iter().filter(|s| *s != me) {
            within(s, || crate::app(&f));
        }
    });
}

/// The settings were saved: the others take them over.
pub fn settings_saved(s: &Settings) {
    if OPEN.load(Ordering::SeqCst) >= 2 {
        let s = s.clone();
        tell(move |a| crate::settings_changed(a, &s));
    }
}

/// A chat was saved (`gone`: deleted), or the folders changed.
pub fn chats_changed(chat: Option<ChatId>, gone: bool) {
    tell(move |a| crate::chats_changed(a, chat, gone));
}

/// Is another seat writing in this chat right now?
pub fn busy_elsewhere(chat: ChatId) -> bool {
    let me = here();
    all().into_iter().filter(|s| *s != me).filter_map(slot).any(|s| s.try_borrow().is_ok_and(|a| a.as_ref().is_some_and(|a| a.session.id == chat && crate::busy(a))))
}

/// A signed-in device: the seat it's at now, and the ones it left to finish something.
pub struct Device {
    /// it's surely the user's own (any other gets a private chat, and nothing of the user's)
    pub own: bool,
    now: Mutex<Option<(u32, Arc<Hub>)>>,
    seats: Mutex<Vec<u32>>,
    /// the saved chat it had open last
    last: Mutex<Option<ChatId>>,
}

impl Device {
    pub fn new(own: bool) -> Arc<Device> {
        Arc::new(Device { own, now: Mutex::new(None), seats: Mutex::default(), last: Mutex::new(None) })
    }

    pub fn at(&self) -> Option<(u32, Arc<Hub>)> {
        self.now.lock().unwrap().clone().filter(|n| !n.1.gone())
    }

    /// Go to that seat: the page it's showing is told by its request ending.
    fn go(&self, seat: u32, hub: Arc<Hub>) {
        hub.renew();
        let was = self.now.lock().unwrap().replace((seat, hub));
        if let Some((_, h)) = was {
            h.moved();
        }
    }

    /// Its seats that are still there (the one it's at last).
    fn mine(&self) -> Vec<u32> {
        let mut l = self.seats.lock().unwrap();
        l.retain(|s| slot(*s).is_some());
        let now = self.at().map(|n| n.0);
        let mut l = l.clone();
        l.sort_by_key(|s| Some(*s) == now);
        l
    }

    /// It signed out, or the way in was closed.
    pub fn leave(&self) {
        self.mine().into_iter().for_each(close);
    }
}

/// A seat for a device that has none (it just came, or was away for long).
pub fn sit(d: &Arc<Device>) {
    if d.at().is_none() {
        let last = *d.last.lock().unwrap();
        open(d, false, last, None);
    }
}

fn peek<T>(seat: u32, f: impl FnOnce(&App) -> T) -> Option<T> {
    let s = slot(seat)?;
    let a = s.try_borrow().ok()?;
    a.as_ref().map(f)
}

/// Before the device at `seat` goes to another chat or page: when something is still being written or made there, it
/// goes on by itself, and the device moves to a new seat. Returns the seat to go on with.
pub fn step_aside(seat: u32) -> u32 {
    let Some((true, Some(d), private)) = peek(seat, |a| (crate::busy(a) || !a.queue.is_empty(), a.device.clone(), a.mode == Mode::Temporary)) else { return seat };
    open(&d, private, None, Some(seat)).unwrap_or(seat)
}

/// Is `chat` being answered at another seat of this device? Then that's where it goes.
pub fn go_to(seat: u32, chat: &str) -> bool {
    let Some(Some(d)) = peek(seat, |a| a.device.clone()) else { return false };
    let to = d.mine().into_iter().filter(|s| *s != seat).find(|s| peek(*s, |a| a.mode == Mode::Saved && format!("{:016x}", a.session.id.0) == chat).unwrap_or(false));
    let Some(to) = to else { return false };
    let Some(hub) = peek(to, |a| a.hub.clone()) else { return false };
    d.go(to, hub);
    within(to, || crate::app(|a| a.remote_dirty = true));
    true
}

/// The Chat, Pictures or Speech page: the seat that's still busy with it, if there's one.
pub fn go_to_page(seat: u32, page: &str) -> bool {
    let Some((Some(d), mode)) = peek(seat, |a| (a.device.clone(), a.mode)) else { return false };
    let to = d.mine().into_iter().filter(|s| *s != seat).find(|s| peek(*s, |a| a.mode == mode && a.session.compose.key() == page && (crate::busy(a) || (mode == Mode::Temporary && !a.session.is_empty()))).unwrap_or(false));
    let Some((to, hub)) = to.and_then(|t| Some((t, peek(t, |a| a.hub.clone())?))) else { return false };
    d.go(to, hub);
    within(to, || crate::app(|a| a.remote_dirty = true));
    true
}

/// A private chat beside the saved ones (nothing of it is kept), and back.
pub fn set_private(seat: u32, on: bool) {
    let Some((Some(d), mode)) = peek(seat, |a| (a.device.clone(), a.mode)) else { return };
    if !d.own || on == (mode == Mode::Temporary) {
        return;
    }
    let of = |m: Mode| d.mine().into_iter().filter(|s| peek(*s, |a| a.mode == m).unwrap_or(false)).collect::<Vec<_>>();
    if on {
        open(&d, true, None, Some(seat));
        return;
    }
    let private = of(Mode::Temporary);
    match of(Mode::Saved).last().and_then(|s| Some((*s, peek(*s, |a| a.hub.clone())?))) {
        Some((s, hub)) => {
            d.go(s, hub);
            within(s, || crate::app(|a| a.remote_dirty = true));
        }
        None => {
            let last = *d.last.lock().unwrap();
            open(&d, false, last, None);
        }
    }
    for s in private {
        // (wiped as in the window: the model that read it is unloaded, too)
        within(s, || crate::app(|a| crate::clear(a, false)));
        close(s);
    }
}

/// The chats this seat's device has busy in other seats (as their ids in the list).
pub fn working(seat: u32) -> Vec<String> {
    all().into_iter().filter(|s| *s != seat).filter_map(|s| peek(s, |a| (crate::busy(a) && a.mode == Mode::Saved).then(|| format!("{:016x}", a.session.id.0)))?).collect()
}

/// `private`: for a chat that isn't kept; `last`: the chat to open; `from`: the seat it comes from (with its open
/// folders and page).
fn open(d: &Arc<Device>, private: bool, last: Option<ChatId>, from: Option<u32>) -> Option<u32> {
    let mut at = None;
    within(WINDOW, || {
        crate::app(|a| {
            if !a.closing {
                at = Some((a.settings.clone(), a.mode, a.vault.as_ref().map(|v| v.twin()), a.ui.global::<Bridge>().get_screen() == "chat"));
            }
        })
    });
    let (settings, mode, mut vault, usable) = at?;
    let own = d.own;
    let (mut shown, mut compose) = (Default::default(), Default::default());
    if let Some(Some((v, f, c))) = from.map(|s| peek(s, |a| (a.vault.as_ref().map(|v| v.twin_open()), a.folders_shown.clone(), a.session.compose))) {
        (shown, compose) = (f, c);
        vault = v.or(vault);
    }
    make_room();
    let mode = if own && !private && mode == Mode::Saved { Mode::Saved } else { Mode::Temporary };
    let seat = NEXT.fetch_add(1, Ordering::SeqCst);
    within(seat, || {
        let ui = ChatWindow::new().ok()?;
        put(seat, crate::build(seat, ui, mode, settings));
        let mut hub = None;
        crate::app(|a| {
            a.device = Some(d.clone());
            a.folders_shown = shown;
            a.session.compose = compose;
            crate::begin(a);
            if mode == Mode::Saved {
                match vault {
                    Some(v) => crate::opened(a, v),
                    None => crate::stay_locked(a, usable),
                }
                if let Some(id) = last.filter(|id| a.vault.as_ref().is_some_and(|v| v.load(*id).is_ok())) {
                    crate::open_chat(a, &format!("{:016x}", id.0));
                }
            }
            crate::watch_remote(a);
            hub = Some(a.hub.clone());
        });
        d.seats.lock().unwrap().push(seat);
        d.go(seat, hub?);
        Some(seat)
    })
}

/// Its device left, or signed out.
pub fn close(seat: u32) {
    if seat == WINDOW {
        return;
    }
    within(seat, || {
        let mut searched = false;
        crate::app(|a| {
            if let (Some(d), Mode::Saved, false) = (&a.device, a.mode, a.session.is_empty()) {
                *d.last.lock().unwrap() = Some(a.session.id);
            }
            crate::cancel_turn(a);
            searched = std::mem::take(&mut a.search_used);
            a.hub.leave();
        });
        if let Some(a) = take(seat) {
            crate::put_away(a);
        }
        if searched {
            // (the search containers are the window's to stop: it may be using them)
            within(WINDOW, || crate::app(|a| a.search_used = true));
        }
    });
}

pub fn close_all() {
    all().into_iter().for_each(close);
}

fn idle(seat: u32) -> Option<Duration> {
    let s = slot(seat)?;
    let a = s.try_borrow().ok()?;
    let a = a.as_ref()?;
    (!crate::busy(a)).then(|| a.hub.idle())
}

/// Every now and then: the ones nobody has used for a while go.
pub fn tidy() {
    for s in all().into_iter().filter(|s| *s != WINDOW) {
        // (one that was left to finish something has)
        let left = peek(s, |a| a.mode == Mode::Saved && a.queue.is_empty() && a.device.as_ref().is_none_or(|d| d.at().is_none_or(|n| n.0 != s))).unwrap_or(false);
        if idle(s).is_some_and(|t| left || t > IDLE) {
            close(s);
        }
    }
}

fn make_room() {
    let mut l: Vec<(Duration, u32)> = all().into_iter().filter(|s| *s != WINDOW).filter_map(|s| Some((idle(s)?, s))).collect();
    if l.len() >= MAX {
        l.sort();
        if let Some((_, s)) = l.pop() {
            close(s);
        }
    }
}
