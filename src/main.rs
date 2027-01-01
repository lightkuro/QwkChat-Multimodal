#![recursion_limit = "256"]
#![windows_subsystem = "windows"]
//! QwkChat: a chat window for the models QwkTray runs on this PC (Strata or llama.cpp). Two modes:
//!
//! - **Temporary** (`--temporary`, the tray's "Private chat"): text stays in locked memory, is wiped on Clear and
//!   on close, and the model is unloaded afterwards so the server's cache of it goes too. Nothing is written to disk.
//! - **Saved** (no flag): chats are kept on disk (`vault`; encrypted if that's turned on), with a list on the left.
//!
//! `--picture` and `--speech` open with the message box making pictures or speech instead of chatting.
//!
//! Both can attach pictures, search the web privately (SearXNG in Docker or without it, off by default per chat), compact a
//! long chat into a summary, and be reached from your own devices over Tailscale (`remote`, off by default).
//!
//! Modules: `api` (chat backends), `server` (port, health, unload), `session` (one chat), `store`/`vault` (where
//! chats are kept), `attach` (pictures), `extensions` (making pictures and speech, plugins), `tools` (their commands
//! and the model's tool calls), `swap` (sharing the GPU), `clip`/`sound` (sound, the speakers and microphone),
//! `voices` (the voice library), `talk` (conversation), `hearing` (speech recognition), `theater` (two agents play a
//! scene; optional), `look` (size and colour), `search` and `web` (searches and pages), `remote` (tailnet page), `settings`, `secure`
//! (wiping allocator, locked buffers, private clipboard), `ui` (rows for the window).

mod addons;
mod agents;
mod api;
mod attach;
#[cfg_attr(unix, path = "linux/audio.rs")]
mod audio;
mod calc;
mod cert;
mod choices;
mod clip;
mod code;
mod crop;
#[cfg(feature = "trace")]
mod drive;
mod extensions;
mod files;
mod find;
mod folders;
mod friends;
mod guests;
mod hearing;
#[cfg(unix)]
mod linux;
mod look;
mod markdown;
mod math;
mod mcp;
mod media;
mod pages;
mod preload;
#[cfg_attr(unix, path = "linux/platform.rs")]
mod platform;
mod plugins;
mod profiles;
mod remote;
mod runner;
mod search;
mod web;
mod secure;
mod seats;
mod select;
mod server;
mod session;
mod settings;
mod sound;
mod store;
mod subagents;
mod swap;
mod talk;
mod theater;
mod tools;
mod ui;
mod vault;
#[cfg(feature = "video")]
#[cfg_attr(unix, path = "linux/video.rs")]
mod video;
#[cfg(not(feature = "video"))]
#[path = "no_video.rs"]
mod video;
mod voices;
mod worker;
mod phone;
mod shapes;
mod workflows;

/// What opens the chats without a password.
const LOGIN: &str = if cfg!(windows) { "Windows login" } else { "desktop login" };

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use zeroize::Zeroize;

use api::{ApiError, Cancel, ChatBackend, Effort, OpenAiCompat, Role, StreamEvent, StreamStats, Thinking, ToolCall};
use attach::Picture;
use secure::{SecureBuf, SecureText};
use server::{Current, Endpoint, Health, Kind, Server};
use session::{ChatId, Compose, Mode, Session};
use settings::{Engine, Route, Settings};
use store::{ChatStore, MemoryStore};
use vault::{Protection, Vault};

slint::include_modules!();

/// Debug builds only: step names to stderr (never chat text), for following shutdowns.
macro_rules! trace {
    ($($t:tt)*) => {
        #[cfg(any(debug_assertions, feature = "trace"))]
        trace_line(format!("[{:>8.3}] {}", START.get_or_init(Instant::now).elapsed().as_secs_f64(), format!($($t)*)));
    };
}
/// Trace builds append to %TEMP%\\qwkchat-trace.txt (step names only); debug builds use stderr.
#[cfg(any(debug_assertions, feature = "trace"))]
fn trace_line(line: String) {
    #[cfg(feature = "trace")]
    {
        use std::io::Write;
        let path = std::env::temp_dir().join("qwkchat-trace.txt");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{} {line}", std::process::id());
        }
    }
    #[cfg(not(feature = "trace"))]
    eprintln!("{line}");
}
#[cfg(any(debug_assertions, feature = "trace"))]
static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Every heap block is wiped when freed (see `secure`).
#[global_allocator]
static ALLOC: secure::ZeroOnFree = secure::ZeroOnFree;

/// Rounds of tool calls (searches, pages, pictures, speech…) in one reply before the model has to answer with what
/// it has.
const MAX_TOOL_ROUNDS: u32 = 8;
/// … in a chat with a folder.
const MAX_FILE_ROUNDS: u32 = 40;
/// Warn (and offer Compact) when a chat fills this much of the model's context.
const FULL_AT: f64 = 0.8;

const COMPACT_PROMPT: &str = "Compact our conversation so far into a summary I can continue from later, without the full history. Keep: what I'm trying to do, facts and numbers we established, decisions, names, open questions, and any code or text that is still being worked on (verbatim if short). Describe any pictures briefly. Write it as compact notes, without a preamble.";

/// What the stream thread hands over; the UI thread drains it on a timer.
#[derive(Default)]
struct Pending {
    content: SecureText,
    reasoning: SecureText,
    tools: Vec<ToolCall>,
    chunks: u64,
    first: Option<Instant>,
    result: Option<Result<StreamStats, ApiError>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Purpose {
    Reply,
    /// writing the summary for /compact (no row; the text goes to `App::compact_text`)
    Compact,
}

struct Live {
    cancel: Cancel,
    shared: Arc<Mutex<Pending>>,
    /// the reply's row (unused when compacting)
    index: usize,
    purpose: Purpose,
    /// the model wasn't loaded when we sent
    loading: bool,
    sent: Instant,
    /// the seconds last shown in the row's "Thinking… Ns"
    shown_secs: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UnloadState {
    Idle,
    /// checking right after Clear/close
    Checking,
    /// "Unload when it's free": a thread waits for Strata to go idle
    Waiting,
}

enum Outcome {
    Unloaded,
    /// the server is gone, so its memory is too
    Down,
    Busy,
    Failed(String),
    Cancelled,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SearchState {
    Off,
    Starting,
    On,
}

/// A message in line.
struct Queued {
    id: u64,
    text: SecureText,
    images: Vec<Picture>,
    media: Vec<media::Media>,
    texts: Vec<files::TextFile>,
}

struct App {
    /// which seat this is (0: the window on this PC), and the device it's for
    seat: u32,
    device: Option<Arc<seats::Device>>,
    /// replies are read aloud on that device
    aloud: bool,
    ui: ChatWindow,
    mode: Mode,
    session: Session,
    /// temporary chats
    memory: MemoryStore,
    /// saved chats, once unlocked
    vault: Option<Vault>,
    backend: Arc<dyn ChatBackend>,
    /// the server in use, shared with worker threads
    current: Arc<Current>,
    endpoint: Endpoint,
    health: Option<Health>,
    starting_since: Option<Instant>,
    fast_poll: Arc<AtomicBool>,
    stream: Option<Live>,
    /// rounds of tool calls in the current reply, and the pictures and clips it made
    rounds: u32,
    made: u32,
    compact_text: SecureText,
    /// what the user asked /compact to keep
    compact_focus: String,
    /// tokens the chat filled after its last reply (chat id and compaction count it's for, so it goes stale by itself)
    ctx_exact: Option<(ChatId, usize, u64)>,
    open_thoughts: HashSet<usize>,
    rows: Rc<VecModel<MessageView>>,
    /// pictures waiting to go with the next message
    attachments: Vec<Picture>,
    /// text files waiting to go with it
    texts: Vec<files::TextFile>,
    /// recordings and videos in the message box, the one that's open for picking a part, and what was just said to be sent
    clips: Vec<media::Draft>,
    clip_open: Option<u64>,
    clip_ids: u64,
    speaking: Vec<media::Media>,
    /// … and those of the Pictures page while another page is shown (or the other way round)
    other_pictures: Vec<Picture>,
    /// the models this window sent the chat to since they were last unloaded (id, its own server), the latest
    /// last: a temporary chat unloads each
    used: Vec<(String, Server)>,
    /// QwkTray's gateway, while it answers (and Settings allows it)
    gateway: Option<u16>,
    /// the text, voice and image models the gateway offers
    models: Vec<server::ModelInfo>,
    /// what the gateway says of a model (None: asked, no answer), per id
    details: std::collections::HashMap<String, Option<server::ModelDetails>>,
    /// each model's context: what it's given, and the most it was made for
    sizes: std::collections::HashMap<String, (u64, Option<u64>)>,
    /// shared with the server watcher
    watch: Arc<Watch>,
    agents: agents::Agents,
    profiles: Vec<profiles::Profile>,
    /// the model whose options Settings shows
    opt_model: String,
    /// the switches set in the agent editor
    ed_switches: std::collections::BTreeMap<String, bool>,
    /// what the editor held when it was opened
    ed_before: SecureText,
    unload: UnloadState,
    unload_cancel: Arc<AtomicBool>,
    closing: bool,
    pump: slint::Timer,
    flash: slint::Timer,
    dark: bool,
    last_speed: String,
    /// a link waiting for "Open"
    pending_link: Option<String>,
    /// a saved chat waiting for "Delete"
    pending_delete: Option<ChatId>,
    /// quits if a close is still unloading after a minute (nothing stays behind hidden)
    watchdog: slint::Timer,
    settings: Settings,
    search: SearchState,
    /// this window started (or used) the search containers, so it stops them
    search_used: bool,
    /// counts the starts, so one that was overtaken by a change in Settings says nothing
    search_turn: u32,
    search_idle: slint::Timer,
    remote: Option<remote::Remote>,
    hub: Arc<remote::Hub>,
    remote_dirty: bool,
    remote_pics_dirty: bool,
    /// counts the looks at the picture being drawn
    preview_no: u64,
    remote_timer: slint::Timer,
    /// reply HTML for the remote page, per row
    html_cache: Vec<Option<String>>,
    /// a picture, speech or a plugin's answer being made, or the model's tool calls running
    job: Option<extensions::Job>,
    /// the other pages' sessions (a temporary chat's, or ones with nothing to save yet)
    parked: Vec<Session>,
    /// saved chats: what each page showed last (by [`Compose`])
    last_open: [Option<ChatId>; 3],
    /// saved pictures, saved speech: there are some
    made_sets: [bool; 2],
    /// folders whose chats are listed
    folders_shown: HashSet<u64>,
    /// the Pictures page's tiles (row, which of its pictures), and their previews so they're made once
    tiles: Vec<(usize, Option<usize>)>,
    tile_images: std::collections::HashMap<(usize, usize), slint::Image>,
    /// pictures per prompt on the Pictures page
    image_count: u32,
    /// memory for models on the graphics card, GB (0: unknown)
    gpu_gb: f64,
    /// RAM free for models now, GB, as the gateway says
    ram_free: Option<f64>,
    /// the image and voice models this window used, and when last
    last_media: Vec<(String, Instant)>,
    /// the chat's model and when it last answered
    last_reply: Option<(String, Instant)>,
    /// the chat's model, unloaded to make room for a picture or speech: `swap` brings it back
    displaced: Option<String>,
    /// it's being loaded again right now
    coming_back: bool,
    back: slint::Timer,
    /// sound being played
    reading: Option<extensions::Reading>,
    /// the code plugins found in the plugins folder (on or off)
    plugins: Vec<plugins::Plugin>,
    /// a plugin waiting for "Turn on"
    pending_plugin: Option<String>,
    /// the voices there are, and what goes on in Settings › Voices
    voices: voices::Library,
    /// the reply being spoken while it's written
    live_read: Option<talk::LiveRead>,
    /// the microphone, while it's on
    mic: Option<talk::Mic>,
    /// the recognition model's server, and when it goes
    hearing: hearing::Slot,
    hear_timer: slint::Timer,
    /// said while the last turn was still ending: sent after it
    said: SecureText,
    /// when something spoken was last sent
    said_at: Option<Instant>,
    /// two agents playing a scene
    stage: theater::Stage,
    addons: addons::State,
    /// messages written while a reply was still coming, sent one after another (`queue_waits`: not by themselves,
    /// because the reply was stopped or failed)
    queue: Vec<Queued>,
    queue_waits: bool,
    /// a reply is being stopped to send the first one
    send_now: bool,
    /// a message being edited: what's sent next takes its place
    editing: Option<usize>,
    /// subagents working in the background, and how often their answers made the model go on by itself
    errands: Vec<subagents::Errand>,
    errand_timer: slint::Timer,
    onward: usize,
    /// code of the model's waiting for a yes: its row, its job
    run_wait: Option<(usize, Arc<AtomicBool>)>,
    /// you said no to its code: it isn't offered the tool again in this turn
    run_denied: bool,
    /// a change to a file, or a look or search, that waits for a yes (with `run_wait`); and what was turned down in
    /// this turn
    file_wait: Option<(usize, files::Wait)>,
    files_denied: bool,
    web_denied: bool,
    /// the model loaded because something is being typed
    preload: Option<preload::Preload>,
    preload_timer: slint::Timer,
    /// guest mode's visitors
    guests: Arc<guests::Guests>,
    /// remote access on the home network, besides `remote`'s Tailscale
    lan: Option<remote::Remote>,
    /// guests over the internet (see `friends.rs`)
    friends: friends::State,
    #[cfg(feature = "trace")]
    drive_timer: slint::Timer,
}

/// Run `f` on the app state of the seat whose turn it is (see `seats.rs`). Every entry point is queued on the event
/// loop, so this never nests.
fn app(f: impl FnOnce(&mut App)) {
    let Some(slot) = seats::slot(seats::here()) else { return };
    let Ok(mut a) = slot.try_borrow_mut() else {
        trace!("app() skipped: App already borrowed");
        return;
    };
    if let Some(a) = a.as_mut() {
        f(a);
    }
}

/// Run someone else's code on text we don't control: None if it panicked. (Any other panic ends the app: see `main`.)
pub fn guarded<T>(f: impl FnOnce() -> T) -> Option<T> {
    GUARD.with(|g| g.set(g.get() + 1));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok();
    GUARD.with(|g| g.set(g.get() - 1));
    r
}

thread_local! {
    static GUARD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// End the app. Normally the event loop stops and `main` wipes and returns; if it hasn't within two seconds
/// (its wake-up channel can be broken from outside), wipe here and end the process directly.
fn quit() {
    let _r = slint::quit_event_loop();
    trace!("quit_event_loop -> {_r:?}");
    slint::Timer::single_shot(Duration::from_secs(2), || {
        trace!("event loop still running: exiting directly");
        shutdown();
        std::process::exit(0);
    });
}

/// Wipe everything we hold before the process goes (saved chats are saved first).
fn shutdown() {
    seats::close_all();
    if let Some(a) = seats::take(seats::WINDOW) {
        put_away(a);
        trace!("wiped");
    }
    secure::forget_clipboard();
}

/// A seat ends: its chat is saved, or wiped.
fn put_away(mut a: App) {
    a.watchdog.stop();
    a.watch.gone.store(true, Ordering::Relaxed);
    if let Some(live) = a.stream.take() {
        live.cancel.cancel();
    }
    if a.mode == Mode::Saved {
        save_current(&mut a);
    }
    for r in a.remote.take().into_iter().chain(a.lan.take()) {
        r.stop();
    }
    if a.seat == seats::WINDOW {
        friends::shut(&mut a);
        addons::shut();
    }
    a.hub.wipe();
    a.guests.close();
    talk::mic_off(&mut a);
    hearing::close(&a.hearing);
    voices::stop(&mut a);
    if a.search_used {
        search::stop_later(a.settings.engine);
    }
    a.session.wipe();
    pages::wipe_others(&mut a);
    a.agents.wipe();
    a.memory.wipe();
    a.attachments.clear();
    a.texts.clear();
    media::clear(&mut a);
    a.vault = None;
    a.rows.set_vec(Vec::new());
}

fn later(f: impl FnOnce(&mut App) + Send + 'static) {
    let seat = seats::here();
    let _ = slint::invoke_from_event_loop(move || seats::within(seat, || app(f)));
}

/// Another seat saved the settings.
fn settings_changed(a: &mut App, s: &Settings) {
    if a.settings == *s {
        return;
    }
    let engine = a.settings.engine != s.engine;
    a.settings = s.clone();
    a.watch.use_gateway.store(s.use_gateway, Ordering::Relaxed);
    choices::sync_models(a);
    choices::sync_options(a);
    extensions::sync(a);
    talk::sync_voice(a);
    sync_thinking(a);
    sync_composer(a);
    sync_settings(a);
    if a.seat == seats::WINDOW {
        look::apply(a);
        look::apply_icon(a);
        look::sync_fonts(a);
        look::sync_dark(a);
        look::paint(&a.ui, &a.settings.color, a.dark);
    }
    if engine && a.session.search {
        restart_search_if_on(a);
    }
    refresh_status(a);
}

/// Another seat saved agents or voices.
fn shared_changed(a: &mut App) {
    a.agents = agents::Agents::load_plain();
    voices::read_again(a);
    if a.device.as_ref().is_none_or(|d| d.own) {
        choices::load_vault_agents(a);
    }
    choices::sync_agents(a);
    choices::sync_models(a);
}

/// Another seat saved, moved or deleted a chat, or changed the folders.
fn chats_changed(a: &mut App, chat: Option<ChatId>, gone: bool) {
    let Some(v) = a.vault.as_mut() else { return };
    v.folders_changed();
    if chat == Some(a.session.id) && !busy(a) {
        // (the same chat is open here: what was said in it elsewhere belongs to it)
        match a.vault.as_ref().map(|v| v.load(a.session.id)) {
            Some(Ok(mut s)) if !gone => {
                if let Some(v) = &a.vault {
                    v.load_sounds(&mut s);
                }
                a.session.wipe();
                a.session = s;
                a.html_cache.clear();
                show_session(a);
            }
            _ => reset_chat(a),
        }
    }
    refresh_chats(a);
    refresh_status(a);
}

/// Files dropped on the window become attachments.
struct Drops;

impl i_slint_backend_winit::CustomApplicationHandler for Drops {
    fn window_event(
        &mut self,
        _event_loop: &winit::event_loop::ActiveEventLoop,
        _window_id: winit::window::WindowId,
        _winit_window: Option<&winit::window::Window>,
        slint_window: Option<&slint::Window>,
        event: &winit::event::WindowEvent,
    ) -> i_slint_backend_winit::EventResult {
        if let Some(w) = slint_window {
            select::event(event, w.scale_factor());
        }
        if let winit::event::WindowEvent::Focused(on) = event {
            let on = *on;
            later(move |a| look::front(a, on));
        }
        if look::event(event) {
            return i_slint_backend_winit::EventResult::PreventDefault;
        }
        if let winit::event::WindowEvent::DroppedFile(path) = event {
            let path = path.clone();
            later(move |a| attach_paths(a, vec![path]));
            return i_slint_backend_winit::EventResult::PreventDefault;
        }
        i_slint_backend_winit::EventResult::Propagate
    }
}

fn main() {
    #[cfg(unix)]
    linux::begin();
    // a panic ends the app, with nothing left running half-way (as `panic = "abort"` did), except in `guarded`
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if GUARD.with(|g| g.get()) == 0 {
            hook(info);
            std::process::abort();
        }
    }));
    // Right-click menus in the app's own look (ui/menus) instead of Windows' plain ones: Slint's switch for it.
    // SAFETY: nothing else runs yet.
    unsafe { std::env::set_var("SLINT_NO_MUDA", "1") };
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(feature = "snapshot")]
    if let Some(i) = args.iter().position(|a| a == "--snapshot") {
        return snapshot::run(args.get(i + 1).map(std::path::PathBuf::from).unwrap_or_else(|| "shots".into()));
    }
    // `--temporary` (the tray's "Private chat"); anything else opens saved chats
    let mode = if args.iter().any(|a| a == "--temporary") { Mode::Temporary } else { Mode::Saved };
    // saved chats open in one window: another start brings that one to the front
    if mode == Mode::Saved && !platform::claim_saved(&settings::app_dir()) {
        platform::focus_saved_window();
        return;
    }

    let dark = look::dark(&Settings::load());
    let backend = i_slint_backend_winit::Backend::builder()
        .with_renderer_name("software")
        .with_window_attributes_hook(move |attrs| {
            // (the window's icon and its place in the dock come from the desktop file of this name)
            #[cfg(unix)]
            let attrs = {
                use winit::platform::{wayland::WindowAttributesExtWayland, x11::WindowAttributesExtX11};
                let attrs = WindowAttributesExtWayland::with_name(WindowAttributesExtX11::with_name(attrs, "qwkchat", "qwkchat"), "qwkchat", "qwkchat");
                use winit::platform::startup_notify::WindowAttributesExtStartupNotify;
                match linux::asked_for() {
                    Some(t) => attrs.with_activation_token(winit::window::ActivationToken::from_raw(t)),
                    None => attrs,
                }
            };
            #[cfg(windows)]
            use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
            #[cfg(windows)]
            let icon = |px| winit::window::Icon::from_resource(1, Some(winit::dpi::PhysicalSize::new(px, px))).ok();
            #[cfg(windows)]
            let attrs = attrs.with_window_icon(icon(32)).with_taskbar_icon(icon(48));
            attrs
                .with_theme(Some(if dark { winit::window::Theme::Dark } else { winit::window::Theme::Light }))
        })
        .with_custom_application_handler(Box::new(Drops))
        .build()
        .expect("no winit backend");
    // the winit backend as is, except that every copy goes to the clipboard privately
    slint::platform::set_platform(Box::new(platform::PrivateClipboard(backend))).expect("platform");

    let ui = ChatWindow::new().expect("window");
    shapes::install(&ui);
    let settings = Settings::load();
    look::paint(&ui, &settings.color, dark);
    // (the chat page's scenes start anywhere)
    ui.global::<Bridge>().set_scene_n(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.subsec_millis() as i32 % 5));
    seats::put(seats::WINDOW, build(seats::WINDOW, ui, mode, settings));
    for (flag, c) in [("--picture", Compose::Picture), ("--speech", Compose::Speech)] {
        if args.iter().any(|a| a == flag) {
            app(|a| a.session.compose = c);
        }
    }
    // (trace builds can skip the guard, to test the direct-exit fallback)
    #[cfg(feature = "trace")]
    let _guarded = std::env::var_os("QWKCHAT_NOGUARD").is_none() && platform::guard_event_target();
    #[cfg(not(feature = "trace"))]
    let _guarded = platform::guard_event_target();
    trace!("event target guarded: {_guarded}");
    app(|a| {
        begin(a);
        if a.mode == Mode::Saved {
            open_vault(a);
        }
        let _ = a.ui.show();
    });
    // remote access left on last time: start it once the window is up
    later(|a| {
        look::apply(a);
        look::apply_icon(a);
        look::sync_fonts(a);
        a.ui.global::<Bridge>().set_side_open(a.settings.side);
        look::sync_dark(a);
        #[cfg(feature = "trace")]
        drive::start(a);
        friends::clean_up(a);
        a.remote_timer.start(slint::TimerMode::Repeated, Duration::from_secs(4), || {
            seats::tidy();
            app(count_guests);
        });
        if a.settings.remote {
            set_remote(a, true);
        }
        if a.settings.lan {
            set_lan(a, true);
        }
    });

    let _ = slint::run_event_loop_until_quit();
    trace!("event loop ended");
    shutdown();
    trace!("main returns");
}

/// A seat's state, around its window.
fn build(seat: u32, ui: ChatWindow, mode: Mode, settings: Settings) -> App {
    let rows = Rc::new(VecModel::<MessageView>::default());
    ui.global::<Bridge>().set_messages(ModelRc::from(rows.clone()));
    ui.global::<Bridge>().set_saved_mode(mode == Mode::Saved);
    ui.global::<Theme>().set_temporary(mode != Mode::Saved);
    ui.global::<Bridge>().set_linux(cfg!(unix));
    wire(&ui);
    shapes::install(&ui);

    let mut session = Session::new(mode);
    session.model = settings.default_model.clone();
    session.create = settings.ext.model_tools;
    let watch = Watch::new(settings.use_gateway, &session.model);
    // the first answer from the watcher says whether the gateway runs; until then, the tray's current model
    let endpoint = server::discover();
    let current = Current::new(endpoint.server());
    watch.send_port.store(endpoint.port, Ordering::Relaxed);
    let fast_poll = Arc::new(AtomicBool::new(false));
    watch_server(current.clone(), fast_poll.clone(), watch.clone());

    // probe page locking once so the badge can say how private memory is
    drop(secure::SecureBuf::with_capacity(1));

    App {
        seat,
        device: None,
        aloud: false,
        queue: Vec::new(),
        queue_waits: false,
        send_now: false,
        ui,
        mode,
        session,
        memory: MemoryStore::new(),
        vault: None,
        backend: Arc::new(OpenAiCompat::local(watch.send_port.clone())),
        current,
        endpoint,
        health: None,
        starting_since: None,
        fast_poll,
        stream: None,
        rounds: 0,
        made: 0,
        compact_text: SecureText::new(),
        compact_focus: String::new(),
        ctx_exact: None,
        open_thoughts: HashSet::new(),
        rows,
        attachments: Vec::new(),
        texts: Vec::new(),
        clips: Vec::new(),
        clip_open: None,
        clip_ids: 0,
        speaking: Vec::new(),
        other_pictures: Vec::new(),
        used: Vec::new(),
        gateway: None,
        models: Vec::new(),
        details: std::collections::HashMap::new(),
        sizes: std::collections::HashMap::new(),
        watch,
        agents: agents::Agents::load_plain(),
        profiles: profiles::load(),
        opt_model: String::new(),
        ed_switches: Default::default(),
        ed_before: SecureText::new(),
        unload: UnloadState::Idle,
        unload_cancel: Arc::new(AtomicBool::new(false)),
        closing: false,
        pump: slint::Timer::default(),
        flash: slint::Timer::default(),
        dark: look::dark(&settings),
        last_speed: String::new(),
        pending_link: None,
        pending_delete: None,
        watchdog: slint::Timer::default(),
        settings,
        search: SearchState::Off,
        search_used: false,
        search_turn: 0,
        search_idle: slint::Timer::default(),
        remote: None,
        hub: remote::Hub::new(),
        remote_dirty: false,
        remote_pics_dirty: true,
        preview_no: 0,
        remote_timer: slint::Timer::default(),
        html_cache: Vec::new(),
        job: None,
        parked: Vec::new(),
        last_open: [None; 3],
        made_sets: [false; 2],
        folders_shown: HashSet::new(),
        tiles: Vec::new(),
        tile_images: std::collections::HashMap::new(),
        image_count: 1,
        // (as the tray counts it: 1 GB stays free for the desktop)
        gpu_gb: (server::gpu_gb() - 1.0).max(0.0),
        ram_free: None,
        last_media: Vec::new(),
        last_reply: None,
        displaced: None,
        coming_back: false,
        back: slint::Timer::default(),
        reading: None,
        plugins: plugins::load(),
        pending_plugin: None,
        voices: voices::Library::open(),
        live_read: None,
        mic: None,
        hearing: Default::default(),
        hear_timer: slint::Timer::default(),
        said: SecureText::new(),
        said_at: None,
        stage: Default::default(),
        editing: None,
        errands: Vec::new(),
        errand_timer: slint::Timer::default(),
        onward: 0,
        run_wait: None,
        run_denied: false,
        file_wait: None,
        files_denied: false,
        web_denied: false,
        addons: Default::default(),
        preload: None,
        preload_timer: slint::Timer::default(),
        guests: guests::Guests::new(),
        lan: None,
        friends: Default::default(),
        #[cfg(feature = "trace")]
        drive_timer: slint::Timer::default(),
    }
}

/// What a new seat shows before anything is known.
fn begin(a: &mut App) {
    set_private_tip(a);
    if a.mode == Mode::Temporary && a.device.as_ref().is_none_or(|d| d.own) {
        // agents kept in the vault, when it opens with the Windows login alone (just to read them)
        choices::load_vault_agents(a);
    }
    choices::sync_agents(a);
    choices::sync_models(a);
    choices::sync_options(a);
    extensions::sync(a);
    sync_thinking(a);
    sync_composer(a);
    sync_settings(a);
    refresh_status(a);
}

fn wire(ui: &ChatWindow) {
    let b = ui.global::<Bridge>();
    b.on_send(|text| {
        let mut ok = false;
        app(|a| {
            ok = send(a, text.as_str());
        });
        ok
    });
    b.on_stop(|| app(stop));
    b.on_queue_now(|id| app(|a| queue_now(a, id.parse().unwrap_or(0))));
    b.on_queue_edit(|id| app(|a| queue_drop(a, id.parse().unwrap_or(0), true)));
    b.on_queue_drop(|id| app(|a| queue_drop(a, id.parse().unwrap_or(0), false)));
    b.on_set_thinking(|label| app(|a| set_thinking(a, label.as_str())));
    b.on_set_thinking_cap(|text| {
        app(|a| {
            // digits only; empty (or 0) means no cap
            let digits: String = text.chars().filter(char::is_ascii_digit).take(7).collect();
            a.session.thinking.budget_tokens = digits.parse::<u32>().ok().filter(|&n| n > 0);
            sync_thinking(a);
        })
    });
    b.on_clear(|| app(|a| clear(a, false)));
    b.on_start_model(|| app(start_model));
    b.on_unload_later(|| app(unload_later));
    b.on_dismiss_banner(|| {
        app(|a| {
            if a.unload == UnloadState::Waiting {
                a.unload_cancel.store(true, Ordering::SeqCst);
                a.unload = UnloadState::Idle;
            }
            a.pending_link = None;
            a.pending_delete = None;
            a.editing = None;
            banner(a, "", "");
        })
    });
    b.on_close_anyway(quit);
    b.on_copy_message(|i| {
        app(|a| {
            if let Some(m) = a.session.messages.get(i as usize) {
                copied(a, secure::copy_private(m.content.as_str()));
            }
        })
    });
    b.on_copy_code(|text| {
        let ok = secure::copy_private(&text);
        app(|a| copied(a, ok));
    });
    b.on_open_link(|url| {
        app(|a| {
            let url = url.to_string();
            banner(a, "link", &format!("Open this link in your browser? {url}"));
            a.pending_link = Some(url);
        })
    });
    b.on_confirm_link(|| {
        app(|a| {
            if let Some(url) = a.pending_link.take() {
                ui::open_url(&url);
            }
            banner(a, "", "");
        })
    });
    b.on_toggle_thinking(|i| {
        app(|a| {
            let i = i as usize;
            if !a.open_thoughts.remove(&i) {
                a.open_thoughts.insert(i);
            }
            update_row(a, i);
        })
    });
    // pictures, files and folders
    b.on_attach(|| app(pick_pictures));
    b.on_attach_folder(|| app(files::pick_dir));
    b.on_remove_dir(|i| app(|a| files::remove_dir(a, i as usize)));
    b.on_remove_file(|i| app(|a| files::remove_file(a, i.max(0) as usize)));
    b.on_set_perm(|k| app(|a| files::set_perm(a, &k)));
    b.on_undo_change(|i| app(|a| files::undo(a, i as usize)));
    b.on_remove_attachment(|i| {
        app(|a| {
            let i = i as usize;
            if i < a.attachments.len() {
                a.attachments.remove(i);
                sync_composer(a);
            }
        })
    });
    b.on_open_clip(|i| {
        app(|a| {
            if let Some(id) = a.clips.get(i.max(0) as usize).map(|c| c.id) {
                media::open(a, id);
            }
        })
    });
    b.on_close_clip(|| {
        app(|a| {
            media::close(a);
            sync_composer(a);
        })
    });
    b.on_remove_clip(|i| app(|a| media::remove(a, i.max(0) as usize)));
    b.on_paste(|| {
        let mut handled = false;
        app(|a| handled = paste(a));
        handled
    });
    // compacting and search
    b.on_composer_edited(|t| app(|a| composer_edited(a, t.as_str())));
    b.on_compact(|| {
        app(|a| {
            compact(a, "");
        })
    });
    b.on_set_search(|on| app(|a| set_search(a, on)));
    // saved chats
    b.on_vault_setup(|prot, p1, p2| app(|a| vault_setup(a, prot.as_str(), p1.as_str(), p2.as_str())));
    b.on_setup_cancel(|| app(setup_cancel));
    b.on_unlock(|pass| app(|a| unlock(a, pass.as_str())));
    b.on_reset_vault(|| app(reset_vault));
    b.on_new_chat(|| app(new_chat));
    b.on_new_temporary(new_temporary);
    b.on_open_chat(|id| app(|a| open_chat(a, id.as_str())));
    b.on_delete_chat(|id| app(|a| delete_chat(a, id.as_str())));
    b.on_confirm_delete(|| app(confirm_delete));
    b.on_lock(|| app(lock));
    b.on_change_protection(|| {
        app(|a| {
            if busy(a) {
                flash(a, "Wait for this to finish (or stop it) first");
                return;
            }
            save_current(a);
            let b = a.ui.global::<Bridge>();
            b.set_setup_change(true);
            b.set_setup_error("".into());
            b.set_screen("setup".into());
        })
    });
    // settings
    b.on_set_route(|r| app(|a| set_route(a, Route::from_key(r.as_str()))));
    b.on_set_proxy(|t| {
        app(|a| {
            a.settings.proxy = t.trim().to_string();
            let _ = a.settings.save();
        })
    });
    b.on_set_engine(|e| app(|a| set_engine(a, Engine::from_key(e.as_str()))));
    b.on_set_search_fallback(|on| {
        app(|a| {
            a.settings.search_fallback = on;
            let _ = a.settings.save();
            sync_settings(a);
            // (it was in use: back to the picked engine)
            if !on && search::standing_in() {
                restart_search_if_on(a);
            }
        })
    });
    b.on_set_searxng(|t| {
        app(|a| {
            a.settings.searxng = t.trim().to_string();
            let _ = a.settings.save();
        })
    });
    b.on_use_searxng(|| app(restart_search_if_on));
    b.on_save_search_key(|k| {
        app(|a| {
            let r = search::set_key(k.as_str());
            sync_settings(a);
            match r {
                Ok(()) => restart_search_if_on(a),
                Err(e) => a.ui.global::<Bridge>().set_search_status(e.into()),
            }
        })
    });
    b.on_pick_wireguard(|| {
        app(|a| {
            attach::ask(a, "Your VPN's WireGuard file", "WireGuard config\0*.conf\0All files\0*.*\0\0", false, |a, files| {
                a.settings.wireguard = files[0].display().to_string();
                let _ = a.settings.save();
                sync_settings(a);
                restart_search_if_on(a);
            });
        })
    });
    b.on_set_remote(|on| app(|a| set_remote(a, on)));
    b.on_set_friends(|on| app(|a| friends::set_on(a, on)));
    b.on_set_friends_hours(|h| app(|a| friends::set_hours(a, &h)));
    b.on_new_friends_link(|| app(friends::new_link));
    b.on_copy_friends_link(|| app(friends::copy_link));
    b.on_allow_friends(|| app(|a| ui::open_url(a.ui.global::<Bridge>().get_friends_allow().as_str())));
    b.on_open_saved(open_saved);
    b.on_set_remote_https(|on| {
        app(|a| {
            a.settings.remote_https = on;
            let _ = a.settings.save();
            if a.remote.is_some() {
                // another address: restart (stop waits until the port is free)
                set_remote(a, false);
                set_remote(a, true);
            }
            sync_settings(a);
        })
    });
    b.on_set_code_mode(|mode| {
        app(|a| {
            a.settings.remote_no_code = mode == "Off";
            if mode != "Off" {
                a.settings.remote_use_own_code = mode == "My own code";
            }
            let _ = a.settings.save();
            apply_pairing(a);
            sync_settings(a);
        })
    });
    b.on_set_guests(|on| app(|a| set_guests(a, on)));
    b.on_set_guest_max(|n| {
        app(|a| {
            a.settings.guest_max = n.parse().unwrap_or(3).clamp(1, 10);
            let _ = a.settings.save();
            sync_settings(a);
            sync_guests(a);
        })
    });
    b.on_guest_may(|agent, id, on| {
        app(|a| {
            let list = if agent { &mut a.settings.guest_agents } else { &mut a.settings.guest_models };
            list.retain(|x| x != id.as_str());
            if on {
                list.push(id.to_string());
            }
            let _ = a.settings.save();
            sync_guests(a);
        })
    });
    b.on_set_remote_chats(|on| app(|a| {
        a.settings.remote_chats = on;
        let _ = a.settings.save();
        a.ui.global::<Bridge>().set_remote_chats(on);
    }));
    b.on_set_preload(|on| app(|a| preload::set_on(a, on)));
    b.on_set_preload_secs(|n| app(|a| preload::set_secs(a, &n)));
    b.on_set_app_icon(|id| app(|a| look::set_icon(a, &id)));
    b.on_run_code(|code, lang| app(|a| extensions::run_code(a, &code, &lang)));
    b.on_show_page(|html| app(|a| extensions::show_page(a, &html)));
    b.on_allow_run(|yes| app(|a| extensions::allow_run(a, yes)));
    b.on_use_output(|i| app(|a| extensions::use_output(a, i.max(0) as usize)));
    b.on_set_addon_who(|id, who| app(|a| addons::set_who(a, &id, &who)));
    b.on_open_addon_link(|url| app(|a| addons::open(a, &url)));
    b.on_make_addon_agent(|id| {
        app(|a| {
            addons::make_agent(a, &id);
        })
    });
    b.on_workflow_from_file(|| app(workflows::from_file));
    b.on_start_addon(|id, n| later(move |a| addons::start_chat(a, &id, n.max(0) as usize)));
    b.on_set_run(|k, v| app(|a| extensions::set_run(a, &k, &v)));
    b.on_check_runner(|| app(extensions::check_runner));
    b.on_get_run_image(|| app(extensions::get_run_image));
    b.on_open_workflows(|| app(extensions::open_workflows));
    b.on_stop_errand(|i| app(|a| subagents::stop(a, Some(i.max(0) as usize))));
    b.on_set_spare(|p1, p2| app(|a| set_spare(a, &p1, &p2)));
    b.on_unlock_with_windows(|| app(unlock_windows));
    b.on_set_own_code(|code| {
        let mut out = false;
        app(|a| out = set_own_code(a, code.as_str()));
        out
    });
    b.on_set_remote_own(|on| {
        app(|a| {
            a.settings.remote_own_devices = on;
            let _ = a.settings.save();
            // takes effect at once, no restart (narrowing it unpairs every device)
            if let Some(r) = a.remote.as_ref() {
                r.set_own_devices(on);
            }
            sync_settings(a);
        })
    });
    // models and agents
    b.on_pick_model(|id| app(|a| choices::pick_model(a, id.as_str())));
    // (these change the list the click came from, so after it)
    b.on_pin_model(|id| later(move |a| choices::pin_model(a, &id)));
    b.on_place_model(|id, f| later(move |a| choices::place_model(a, &id, &f)));
    b.on_add_model_folder(|n| later(move |a| choices::add_model_folder(a, &n)));
    b.on_rename_model_folder(|o, n| later(move |a| choices::rename_model_folder(a, &o, &n)));
    b.on_drop_model_folder(|n| later(move |a| choices::drop_model_folder(a, &n)));
    b.on_set_chat_switch(|k, on| app(|a| choices::set_chat_switch(a, k.as_str(), on)));
    b.on_pick_agent(|id| app(|a| choices::pick_agent(a, id.as_str())));
    b.on_set_default_model(|id| app(|a| choices::set_default_model(a, id.as_str())));
    b.on_set_use_gateway(|on| app(|a| choices::set_use_gateway(a, on)));
    b.on_show_model_options(|id| app(|a| choices::show_model_options(a, id.as_str())));
    b.on_set_opt_switch(|k, on| app(|a| choices::set_opt_switch(a, k.as_str(), on)));
    b.on_set_opt_sampling(|k, v| app(|a| choices::set_opt_sampling(a, k.as_str(), v.as_str())));
    b.on_set_profile_on(|id, on| app(|a| choices::set_profile_on(a, id.as_str(), on)));
    b.on_remove_profile(|id| app(|a| choices::remove_profile(a, id.as_str())));
    b.on_open_profiles(|| app(choices::open_profiles));
    b.on_reload_profiles(|| app(choices::reload_profiles));
    b.on_check_updates(|| app(choices::check_updates));
    // Settings › Extensions
    b.on_set_ext_images(|on| app(|a| extensions::set_images(a, on)));
    b.on_set_image_size(|v| app(|a| extensions::set_image_size(a, &v)));
    b.on_set_image_workflow(|v| app(|a| extensions::set_image_workflow(a, &v)));
    b.on_set_edit_workflow(|v| app(|a| extensions::set_edit_workflow(a, &v)));
    b.on_set_advanced(|on| {
        app(|a| {
            a.settings.advanced = on;
            let _ = a.settings.save();
            sync_settings(a);
        })
    });
    b.on_set_before(|on, t| {
        app(|a| {
            (a.settings.before_on, a.settings.before) = (on, t.chars().take(8000).collect());
            let _ = a.settings.save();
            a.ui.global::<Bridge>().set_before_on(on);
        })
    });
    b.on_set_ext_voice(|on| app(|a| extensions::set_voice(a, on)));
    b.on_set_voice_model(|v| app(|a| extensions::set_voice_model(a, &v)));
    b.on_set_auto_read(|on| app(|a| extensions::set_auto_read(a, on)));
    b.on_ask_plugin_on(|id| app(|a| extensions::ask_plugin_on(a, &id)));
    b.on_confirm_plugin_on(|| app(extensions::confirm_plugin_on));
    b.on_cancel_plugin_on(|| app(extensions::cancel_plugin_on));
    b.on_set_plugin_off(|id| app(|a| extensions::set_plugin_off(a, &id)));
    b.on_set_plugin_private(|id, on| app(|a| extensions::set_plugin_private(a, &id, on)));
    b.on_open_plugins(|| app(extensions::open_plugins));
    b.on_reload_plugins(|| app(extensions::reload_plugins));
    b.on_read_anew(|i| {
        app(|a| {
            extensions::stop_reading(a);
            extensions::read_aloud(a, i.max(0) as usize)
        })
    });
    b.on_read_aloud(|i| app(|a| extensions::toggle_reading(a, i.max(0) as usize)));
    b.on_set_compose(|c| {
        // the switch's labels, or the keys
        app(|a| pages::go(a, Compose::from_key(&c.to_lowercase())))
    });
    b.on_make_pictures(|| app(pages::make_pictures));
    b.on_say_it(|| app(pages::say_it));
    b.on_delete_made(|i, k| app(|a| pages::delete(a, i.max(0) as usize, k.max(0) as usize)));
    // folders
    b.on_toggle_folder(|id| app(|a| folders::toggle(a, &id)));
    b.on_edit_folder(|id| app(|a| folders::edit(a, &id)));
    b.on_save_folder(|n, g, p1, p2| app(|a| folders::save(a, &n, &g, &p1, &p2)));
    b.on_unlock_folder(|p| app(|a| folders::unlock(a, &p)));
    b.on_lock_folder(|id| app(|a| folders::lock(a, &id)));
    b.on_unprotect_folder(|| app(folders::remove_password));
    b.on_ask_delete_folder(|| app(folders::ask_delete));
    b.on_delete_folder(|| app(folders::delete));
    b.on_ask_move(|id| app(|a| folders::ask_move(a, &id)));
    b.on_move_to(|id| app(|a| folders::move_to(a, &id)));
    b.on_new_chat_in(|id| app(|a| folders::new_chat_in(a, &id)));
    b.on_close_folder_sheet(|| app(folders::close_sheet));
    b.on_drop_chat(|id, to| app(|a| folders::drop_chat(a, &id, &to)));
    b.on_ask_rename(|id| app(|a| folders::ask_rename(a, &id)));
    b.on_rename_chat(|n| app(|a| folders::rename(a, &n)));
    b.on_ask_delete_this_folder(|id| app(|a| folders::ask_delete_this(a, &id)));
    b.on_set_create(|on| app(|a| extensions::set_create(a, on)));
    b.on_set_knows_voice(|on| app(|a| extensions::set_knows_voice(a, on)));
    b.on_set_image_count(|n| app(|a| extensions::set_image_count(a, &n)));
    b.on_set_model_tools(|on| app(|a| extensions::set_model_tools(a, on)));
    b.on_set_info_tool(|on| app(|a| extensions::set_info_tool(a, on)));
    // voices, conversation, the microphone
    b.on_set_default_voice(|id| app(|a| voices::set_default(a, &id)));
    b.on_make_takes(|t| app(|a| voices::make_takes(a, &t)));
    b.on_keep_take(|i, n| app(|a| voices::keep_take(a, i.max(0) as usize, &n)));
    b.on_place_voice(|id, place| app(|a| voices::set_place(a, &id, &place)));
    b.on_play_voice(|id| app(|a| voices::play(a, &id)));
    b.on_delete_voice(|id| app(|a| voices::delete(a, &id)));
    b.on_rename_voice(|id, n| app(|a| voices::rename(a, &id, &n)));
    b.on_import_voice(|| app(voices::import));
    b.on_crop_pick(|f, t| app(|a| voices::crop(a, |c| c.pick(f as f64, t as f64))));
    b.on_crop_slide(|f| app(|a| voices::crop(a, |c| c.slide(f as f64))));
    b.on_crop_typed(|f, t| app(|a| voices::crop_typed(a, &f, &t)));
    b.on_crop_show(|m, l| app(|a| voices::crop_view(a, m as f64, l as f64)));
    b.on_crop_voice(|id| app(|a| voices::crop_voice(a, &id)));
    b.on_fetch_link(|l| app(|a| voices::fetch_link(a, &l)));
    b.on_hear_words(|| app(voices::hear_words));
    b.on_keep_import(|n, w| app(|a| voices::keep_import(a, &n, &w)));
    b.on_drop_import(|| {
        app(|a| {
            voices::stop(a);
            voices::drop_import(a);
            voices::sync(a);
        })
    });
    b.on_open_voice_site(|w| app(|a| voices::open_site(a, &w)));
    b.on_set_chat_voice(|id| app(|a| talk::set_chat_voice(a, &id)));
    b.on_set_chat_voice_model(|id| app(|a| talk::set_chat_voice_model(a, &id)));
    b.on_set_talk(|on| app(|a| talk::set_talk(a, on)));
    b.on_set_live_voice(|on| app(|a| talk::set_live_voice(a, on)));
    b.on_set_barge_in(|on| app(|a| talk::set_barge_in(a, on)));
    b.on_toggle_mic(|| app(talk::toggle_mic));
    b.on_set_hearing(|id| app(|a| hearing::set(a, &id)));
    b.on_pick_hearing_folder(|| app(hearing::pick_folder));
    b.on_pick_hearing_server(|| app(hearing::pick_server));
    b.on_set_video_on(|on| app(|a| media::set_video(a, on)));
    // theater
    b.on_set_theater_on(|on| app(|a| theater::set_offered(a, on)));
    b.on_set_theater(|on| app(|a| theater::set_on(a, on)));
    b.on_set_actor(|k, id| app(|a| theater::set_actor(a, k.max(0) as usize, &id)));
    b.on_open_cast(|k| app(|a| theater::open_cast(a, k)));
    b.on_set_cast(|key, v| app(|a| theater::set_cast(a, &key, &v)));
    b.on_edit_actor(|| app(theater::edit_actor));
    b.on_theater_go(|| app(theater::go));
    // how it looks
    b.on_set_zoom(|id| app(|a| look::set_zoom(a, &id)));
    b.on_zoom_by(|by| app(|a| look::zoom_by(a, by)));
    b.on_set_theme(|to| app(|a| look::set_theme(a, &to)));
    b.on_set_side(|on| app(|a| look::set_side(a, on)));
    b.on_pick_theme(|id| app(|a| look::set_color(a, &id)));
    b.on_set_font(|id| app(|a| look::set_font(a, false, &id)));
    b.on_set_mono_font(|id| app(|a| look::set_font(a, true, &id)));
    // pictures, large
    b.on_show_big(|i| app(|a| pages::show_big(a, i.max(0) as usize)));
    b.on_view_picture(|i, k| app(|a| pages::view(a, i.max(0) as usize, k.max(0) as usize)));
    b.on_copy_picture(|i, k| {
        app(|a| {
            let pixels = a.session.messages.get(i.max(0) as usize).and_then(|m| m.images.get(k.max(0) as usize)).and_then(|p| p.full());
            let ok = pixels.is_some_and(|t| secure::copy_private_picture(t.w, t.h, t.rgba.as_bytes()));
            copied(a, ok);
        })
    });
    // (the text element that has the selection keeps the keyboard: Ctrl+C goes to it)
    b.on_copy_selected(|| {
        app(|a| {
            let w = a.ui.as_weak();
            slint::Timer::single_shot(Duration::from_millis(30), move || {
                use slint::platform::{Key, WindowEvent};
                let Some(ui) = w.upgrade() else { return };
                for e in [WindowEvent::KeyPressed { text: Key::Control.into() }, WindowEvent::KeyPressed { text: "c".into() }, WindowEvent::KeyReleased { text: "c".into() }, WindowEvent::KeyReleased { text: Key::Control.into() }] {
                    ui.window().dispatch_event(e);
                }
            });
        })
    });
    b.on_answer_again(|i| app(|a| answer_again(a, i.max(0) as usize)));
    b.on_edit_message(|i| app(|a| edit_message(a, i.max(0) as usize)));
    // the home network
    b.on_set_lan(|on| app(|a| set_lan(a, on)));
    b.on_set_lan_https(|on| {
        app(|a| {
            a.settings.lan_https = on;
            let _ = a.settings.save();
            if a.lan.is_some() {
                set_lan(a, false);
                set_lan(a, true);
            }
            sync_settings(a);
        })
    });
    b.on_copy_firewall(|| {
        let ok = secure::copy_private(&firewall_command());
        app(|a| flash(a, if ok { if cfg!(windows) { "Copied: run it in PowerShell as administrator" } else { "Copied: run it in a terminal" } } else { "Couldn't copy" }));
    });
    b.on_leave_agent(|| app(choices::leave_agent));
    b.on_folder_agents(|id| app(|a| choices::folder_agents(a, &id)));
    b.on_pick_note(|k| {
        app(|a| {
            a.ui.global::<Bridge>().set_note_part(k);
            voices::sync_notes(a);
        })
    });
    b.on_set_note(|k, t| app(|a| voices::set_note(a, &k, Some(&t))));
    b.on_reset_note(|k| app(|a| voices::set_note(a, &k, None)));
    b.on_set_voice_style(|v| app(|a| extensions::set_voice_style(a, &v)));
    b.on_again(|i| {
        app(|a| {
            extensions::again(a, i.max(0) as usize)
        })
    });
    b.on_change_picture(|i, k| app(|a| extensions::change_picture(a, i.max(0) as usize, k.max(0) as usize)));
    b.on_edit_made(|i| app(|a| extensions::edit_made(a, i.max(0) as usize)));
    b.on_save_clip(|i| app(|a| extensions::save_clip(a, i.max(0) as usize)));
    b.on_save_picture(|i, k| app(|a| extensions::save_picture(a, i.max(0) as usize, k.max(0) as usize)));
    b.on_find_setting(|t| app(|a| find::show(a, t.as_str())));
    b.on_go_found(|i| app(|a| find::go(a, i.max(0) as usize)));
    b.on_edit_agent(|id| app(|a| choices::edit_agent(a, id.as_str())));
    b.on_agent_page(|id| app(|a| choices::agent_page(a, id.as_str())));
    b.on_set_ed_model(|id| app(|a| choices::set_ed_model(a, id.as_str())));
    b.on_set_ed_switch(|k, v| app(|a| choices::set_ed_switch(a, k.as_str(), v.as_str())));
    b.on_ed_media_picked(|| app(choices::sync_editor));
    b.on_set_image_model(|id| app(|a| extensions::set_image_model(a, &id)));
    b.on_set_small_tools(|on| app(|a| extensions::set_small_tools(a, on)));
    b.on_copy_agent(|id| app(|a| choices::copy_agent(a, &id)));
    b.on_new_agent(|| app(|a| choices::edit_agent(a, "new")));
    b.on_save_agent(|| app(choices::save_agent));
    b.on_cancel_agent(|| app(choices::cancel_agent));
    b.on_delete_agent(|| app(choices::delete_agent));
    ui.window().on_close_requested(|| {
        app(request_close);
        slint::CloseRequestResponse::KeepWindowShown
    });
}

#[cfg(windows)]
fn window_handle(a: &App) -> Option<isize> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    a.ui.window()
        .with_winit_window(|w| match w.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => Some(h.hwnd.get()),
            _ => None,
        })
        .flatten()
}

// ---- server watching -----------------------------------------------------------------------------------------

/// What the window and the server watcher share: the model the chat wants, whether to use QwkTray's gateway,
/// and where chat requests go (the gateway, or the model's own server).
struct Watch {
    want: Mutex<String>,
    use_gateway: AtomicBool,
    send_port: Arc<AtomicU16>,
    /// look again now (a model was picked)
    poked: AtomicBool,
    /// its seat has ended
    gone: AtomicBool,
}

impl Watch {
    fn new(use_gateway: bool, want: &str) -> Arc<Watch> {
        Arc::new(Watch { want: Mutex::new(want.to_string()), use_gateway: AtomicBool::new(use_gateway), send_port: Arc::new(AtomicU16::new(server::DEFAULT_PORT)), poked: AtomicBool::new(false), gone: AtomicBool::new(false) })
    }

    fn poke(&self) {
        self.poked.store(true, Ordering::Relaxed);
    }
}

/// On a thread of its own: find the gateway, the chat's model and its server, and poll that server's `/health`.
fn watch_server(current: Arc<Current>, fast: Arc<AtomicBool>, watch: Arc<Watch>) {
    crate::seats::spawn(move || {
        while !watch.gone.load(Ordering::Relaxed) {
            watch.poked.store(false, Ordering::Relaxed);
            let want = watch.want.lock().unwrap().clone();
            let gw = if watch.use_gateway.load(Ordering::Relaxed) { server::gateway() } else { None };
            // without the gateway only the tray's current model can be reached
            let ep = if gw.is_some() { server::discover_for(&want) } else { server::discover() };
            current.set(ep.server());
            watch.send_port.store(gw.unwrap_or(ep.port), Ordering::Relaxed);
            let models = gw.and_then(server::gateway_models).unwrap_or_default();
            let h = server::health(ep.server());
            let ram = gw.and_then(server::gateway_ram);
            later(move |a| {
                addons::keep(a);
                a.ram_free = ram;
                on_health(a, Some(ep), h, gw, models);
            });
            let wait = if fast.load(Ordering::Relaxed) { 800 } else { 2500 };
            let until = Instant::now() + Duration::from_millis(wait);
            while Instant::now() < until && !watch.poked.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    });
}

fn on_health(a: &mut App, ep: Option<Endpoint>, h: Health, gw: Option<u16>, models: Vec<server::ModelInfo>) {
    trace!("health applied (up={} loaded={})", h.up, h.loaded);
    // an answer about a model the chat has since switched away from
    if let Some(ep) = &ep {
        if gw.is_some() && ep.preset != server::discover_for(&choices::want(a)).preset {
            return;
        }
    }
    let models_changed = gw != a.gateway || models != a.models;
    a.gateway = gw;
    a.models = models;
    if let Some(ep) = ep {
        let kind_changed = ep.kind != a.endpoint.kind;
        let model_changed = ep.preset != a.endpoint.preset;
        a.endpoint = ep;
        if kind_changed {
            sync_thinking(a);
        }
        if model_changed || models_changed {
            choices::sync_models(a);
        }
    } else if models_changed {
        choices::sync_models(a);
    }
    if models_changed {
        choices::fetch_sizes(a);
        extensions::sync(a);
    }
    if h.up {
        a.starting_since = None;
    } else if a.starting_since.is_some_and(|t| t.elapsed() > Duration::from_secs(150)) {
        a.starting_since = None;
    }
    a.fast_poll.store(a.starting_since.is_some(), Ordering::Relaxed);
    let pictures_before = choices::reads_pictures(a);
    a.health = Some(h);
    if pictures_before != choices::reads_pictures(a) {
        sync_composer(a);
    }
    // (Windows' light/dark setting may have changed)
    look::sync_dark(a);
    refresh_status(a);
}

fn refresh_status(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    let label = choices::model_label(a);
    let name = choices::the_model(a);
    // (at the start of a sentence)
    let start = if label.is_empty() { "The model".to_string() } else { name.clone() };
    let via = if a.gateway.is_some() { "through QwkTray".to_string() } else { format!("port {}", a.endpoint.port) };
    let manual = a.models.iter().any(|m| m.id == a.endpoint.preset && m.policy == "manual");
    let missing = choices::missing_model(a);
    let (status, text) = match (&a.health, a.starting_since) {
        // pictures and speech don't need the chat's model
        _ if a.session.compose != Compose::Chat => {
            let (ok, text) = extensions::compose_status(a).unwrap_or_default();
            (if ok { "ready" } else { "down" }, text)
        }
        _ if a.coming_back => ("starting", format!("Loading {name} again…")),
        _ if preload::loading(a) => ("unloaded", format!("Loading {name} while you type…")),
        _ if missing.is_some() => ("down", format!("This chat's model, {}, isn't in QwkTray anymore · pick another model above", missing.unwrap_or_default())),
        (Some(h), _) if h.up && h.loaded => ("ready", format!("Ready · {name} · {via}")),
        (Some(h), _) if h.up && h.loading => ("starting", format!("Loading {name}…")),
        _ if a.displaced.is_some() => ("unloaded", format!("{start} made room · it loads again in a moment, or with your next message")),
        (Some(h), _) if h.up => ("unloaded", format!("{start} is unloaded · it loads again with your first message")),
        // through the gateway a model that isn't running is started when a message needs it
        (Some(_), _) if a.gateway.is_some() && manual => ("down", format!("{start} isn't loaded, and QwkTray loads it only by hand (manual): load it from the tray")),
        (Some(_), _) if a.gateway.is_some() => ("unloaded", format!("{start} isn't loaded · QwkTray loads it with your first message")),
        (_, Some(_)) => ("starting", format!("Starting {name}…")),
        (Some(_), None) => ("down", format!("{start} isn't running (port {})", a.endpoint.port)),
        (None, None) => ("unknown", format!("Looking for {name}…")),
    };
    b.set_status(status.into());
    b.set_model(label.as_str().into());
    let busy = busy(a);
    b.set_can_clear(!a.session.is_empty() || busy || !a.attachments.is_empty() || !a.clips.is_empty() || !a.texts.is_empty() || pages::others_hold_something(a));
    b.set_can_compact(!busy && a.session.can_compact());
    sync_context(a);
    if !busy && !a.flash.running() {
        b.set_status_text(text.into());
        b.set_speed_text(a.last_speed.as_str().into());
    }
    a.remote_dirty = true;
}

fn start_model(a: &mut App) {
    match server::start_model() {
        Ok(()) => {
            a.starting_since = Some(Instant::now());
            a.fast_poll.store(true, Ordering::Relaxed);
            banner(a, "", "");
        }
        Err(e) => banner(a, "error", &e),
    }
    refresh_status(a);
}

fn banner(a: &App, kind: &str, text: &str) {
    let b = a.ui.global::<Bridge>();
    b.set_banner(kind.into());
    b.set_banner_text(text.into());
}

/// Show a note in the status line for a few seconds.
fn flash(a: &mut App, text: &str) {
    a.ui.global::<Bridge>().set_status_text(text.into());
    a.flash.start(slint::TimerMode::SingleShot, Duration::from_secs(4), seats::seated(|| app(refresh_status)));
}

fn copied(a: &mut App, ok: bool) {
    flash(a, if ok { if cfg!(windows) { "Copied · kept out of clipboard history, and cleared from the clipboard when this chat closes" } else { "Copied · marked as private, and cleared from the clipboard when this chat closes" } } else { "Couldn't copy" });
}

fn set_thinking(a: &mut App, label: &str) {
    if let Some(e) = Effort::from_label(label) {
        a.session.thinking.effort = e;
    }
    sync_thinking(a);
}

/// Show the chat's thinking settings. Levels the server can't take (llama.cpp knows only on and off) aren't
/// offered, and a chat set to one of them goes back to Default.
fn sync_thinking(a: &mut App) {
    let dialect = a.endpoint.kind.dialect();
    let t = &mut a.session.thinking;
    if !t.effort.supported(dialect) {
        t.effort = Effort::Default;
    }
    let options: Vec<slint::SharedString> = Effort::ALL.into_iter().filter(|e| e.supported(dialect)).map(|e| e.label_for(dialect).into()).collect();
    let b = a.ui.global::<Bridge>();
    b.set_thinking_options(ModelRc::new(VecModel::from(options)));
    b.set_thinking(t.effort.label_for(dialect).into());
    // the cap is Strata's (reasoning_budget_tokens), and means nothing with thinking off
    b.set_thinking_cap_enabled(dialect == api::Dialect::Strata && t.effort != Effort::Off);
    let cap = t.budget_tokens.map(|n| n.to_string()).unwrap_or_default();
    // the button: "High", or "High · ≤4k" with a cap that applies
    let capped = t.budget_tokens.filter(|_| dialect == api::Dialect::Strata && t.effort != Effort::Off);
    b.set_thinking_summary(match capped {
        Some(n) if n % 1000 == 0 => format!("{} · ≤{}k", t.effort.label_for(dialect), n / 1000),
        Some(n) => format!("{} · ≤{}", t.effort.label_for(dialect), thousands(n as u64)),
        None => t.effort.label_for(dialect).to_string(),
    }.into());
    if b.get_thinking_cap().as_str() != cap {
        b.set_thinking_cap(cap.into());
    }
    a.remote_dirty = true;
}

fn set_private_tip(a: &App) {
    let tip = match a.mode {
        Mode::Temporary => {
            let memory = if secure::all_locked() {
                "kept only in this window's memory, out of the pagefile"
            } else {
                "kept only in this window's memory (the system wouldn't keep all of it out of its swap file)"
            };
            format!("Nothing is written to disk.\nThis chat is {memory}.\nClearing or closing it wipes it, and unloads the models it used, caches too.")
        }
        Mode::Saved => match &a.vault {
            Some(v) => format!("Saved chats are {}.\nFolder: {}\nIn memory they stay in locked pages.", v.protection.describe(), settings::app_dir().join("vault").display()),
            None => "Saved chats are kept on this PC.".to_string(),
        },
    };
    a.ui.global::<Bridge>().set_private_tip(tip.into());
}

/// Files can be dropped on the window: everywhere but on Wayland.
fn can_drop() -> bool {
    cfg!(windows) || std::env::var_os("WAYLAND_DISPLAY").is_none_or(|d| d.is_empty())
}

/// The message box's pictures and switches.
fn sync_composer(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    let thumbs: Vec<slint::Image> = a.attachments.iter().map(Picture::slint_thumb).collect();
    b.set_attachments(ModelRc::new(VecModel::from(thumbs)));
    let can = can_attach(a);
    // (a chat takes text files and folders whatever its model reads)
    b.set_can_attach(can || a.session.compose == Compose::Chat);
    media::sync(a);
    files::sync(a);
    let b = a.ui.global::<Bridge>();
    let (sees, hears) = (choices::reads_pictures(a), choices::hears(a));
    let tip: &str =
        if a.session.compose == Compose::Picture {
            if can { "Start from a picture: add up to four, then say what to change" } else { "Starting from a picture needs a newer QwkTray and a ComfyUI workflow that takes pictures." }
        } else if a.session.compose == Compose::Speech {
            "Speech is made from words alone. Attach pictures in a chat."
        } else if can && hears == Some(true) {
            if sees == Some(false) { "Attach a recording for this model to hear.\nIts file name goes along, nothing else from the file." } else { if media::video_on(a) { "Attach pictures, recordings or videos.\nYou can also drop files here, or paste (Ctrl+V).\nWhat else is in the file (location, device) is removed first." } else { "Attach pictures or recordings.\nYou can also drop files here, or paste (Ctrl+V).\nWhat else is in the file (location, device) is removed first." } }
        } else if can && sees == Some(false) && hears == Some(false) {
            "This chat's model can't read pictures, but /image can change one: attach it, then type /image and what to change."
        } else if can {
            "Attach pictures.\nYou can also drop files here, or paste (Ctrl+V).\nThey're shrunk, and what else is in them (location, camera) is removed first."
        } else if a.health.as_ref().is_some_and(|h| h.up && h.loading) {
            "Wait for the model to load."
        } else {
            match a.endpoint.kind {
                Kind::Strata => "This model can't read pictures: Strata runs it without a vision file. Pick a model that has one.",
                Kind::LlamaCpp => "This model can't read pictures: llama-server was started without a vision projector (--mmproj).",
            }
        };
    // (dropping needs the window system's help, which this app's windows don't have on Wayland)
    let tip = if can_drop() { tip.to_string() } else { tip.replace("You can also drop files here, or paste (Ctrl+V).", "You can also paste: copy files or a picture, then Ctrl+V here.") };
    b.set_attach_tip(tip.into());
    b.set_can_drop(can_drop());
    b.set_attach_note(
        match (sees != Some(false) || extensions::can_change(a), hears == Some(true)) {
            (true, true) if media::video_on(a) => "Pictures, text, recordings and videos",
            (true, true) => "Pictures, text and recordings",
            (true, false) if media::video_on(a) => "Pictures, text and videos",
            (true, false) => "Pictures and text",
            (false, true) => "Text and recordings. No pictures with this model",
            (false, false) => "Text. No pictures with this model",
        }
        .into(),
    );
    b.set_search(a.session.search);
    b.set_search_state(match a.search {
        SearchState::Starting => "starting",
        SearchState::On => "on",
        SearchState::Off => "",
    }.into());
    extensions::sync_compose(a);
    let b = a.ui.global::<Bridge>();
    // (a compaction at the very start: from chats saved before compacting kept the messages)
    b.set_summary(a.session.compactions.iter().rev().find(|c| c.at == 0).map(|c| c.summary.as_str()).unwrap_or("").into());
    a.remote_dirty = true;
    a.remote_pics_dirty = true;
}

/// Pictures go only to a model that reads them. When that isn't known yet, allow it (send checks again).
fn can_attach(a: &App) -> bool {
    match a.session.compose {
        Compose::Chat => choices::reads_pictures(a) != Some(false) || choices::hears(a) != Some(false) || extensions::can_change(a),
        Compose::Picture => extensions::can_change(a),
        Compose::Speech => false,
    }
}

// ---- chatting ------------------------------------------------------------------------------------------------

fn row_streaming(a: &App, i: usize) -> bool {
    a.stream.as_ref().is_some_and(|l| l.purpose == Purpose::Reply && l.index == i) || a.job.as_ref().is_some_and(|j| j.row == i || j.call_row == Some(i)) || subagents::running(a, i)
}

/// The window's row for message `i`: faded when compacted away, with the compaction card after it if one was made
/// there.
fn row_view(a: &App, i: usize) -> MessageView {
    let mut v = ui::view(&a.session.messages[i], a.open_thoughts.contains(&i), row_streaming(a, i));
    v.faded = i < a.session.context_start();
    if !a.session.messages[i].media.is_empty() {
        v.media = media::views(&a.session.messages[i].media, i);
    }
    if let Some(c) = a.session.compaction_after(i) {
        v.compacted = c.summary.as_str().into();
    }
    v
}

fn update_row(a: &mut App, i: usize) {
    if a.session.compose != Compose::Chat {
        pages::sync(a);
    } else if i < a.session.messages.len() {
        let mut v = row_view(a, i);
        // (blocks that are the same keep their place on screen, and with it what's selected in them)
        if let Some(old) = a.rows.row_data(i) {
            v.blocks = ui::keep_blocks(&old.blocks, v.blocks);
        }
        a.rows.set_row_data(i, v);
        if let Some(c) = a.html_cache.get_mut(i) {
            *c = None;
        }
        a.remote_dirty = true;
    }
}

fn push_row(a: &mut App, i: usize) {
    if a.session.compose != Compose::Chat {
        pages::sync(a);
        return;
    }
    a.rows.push(row_view(a, i));
    a.remote_dirty = true;
}

/// Rebuild every row from the session (after loading, compacting or clearing).
fn rebuild_rows(a: &mut App) {
    // (the Pictures and Speech pages show theirs their own way)
    let n = if a.session.compose == Compose::Chat { a.session.messages.len() } else { 0 };
    let rows: Vec<MessageView> = (0..n).map(|i| row_view(a, i)).collect();
    a.rows.set_vec(rows);
    a.tile_images.clear();
    pages::sync(a);
    a.html_cache.clear();
    a.remote_dirty = true;
    a.remote_pics_dirty = true;
}

fn busy(a: &App) -> bool {
    a.stream.is_some() || a.job.is_some()
}

/// The message box: slash commands, or a message (with any attached pictures).
fn send(a: &mut App, text: &str) -> bool {
    if seats::busy_elsewhere(a.session.id) {
        flash(a, "This chat is being answered on another device. Wait for that first");
        return false;
    }
    let raw = text;
    let text = text.trim();
    trace!("send");
    if a.ui.global::<Bridge>().get_screen().as_str() == "chat" && !a.closing && !text.starts_with('/') {
        if let Some(sent) = theater::direct(a, text) {
            return sent;
        }
    }
    if a.closing || a.ui.global::<Bridge>().get_screen().as_str() != "chat" {
        return false;
    }
    if busy(a) {
        return get_in_line(a, text);
    }
    // a command only counts with its slash as the very first character (as the box shows it in blue)
    let ext = extensions::commands(a);
    if let Some((cmd, arg)) = parse_ext(raw.trim_end(), &ext) {
        if !a.clips.is_empty() {
            flash(a, "Commands don't take recordings: remove them first");
            return false;
        }
        if !a.texts.is_empty() {
            flash(a, "Commands don't take text files: remove them first");
            return false;
        }
        if a.attachments.is_empty() || cmd == "speak" || (cmd == "image" && extensions::can_change(a)) {
            let typed = raw.trim_end().to_string();
            if matches!(a.ui.global::<Bridge>().get_banner().as_str(), "info" | "error" | "full") {
                banner(a, "", "");
            }
            return extensions::run_command(a, &cmd, arg, &typed);
        }
        flash(a, "Commands don't take pictures: remove them first");
        return false;
    }
    if let Some((cmd, arg)) = parse_command(raw.trim_end()) {
        match cmd {
            "compact" => return compact(a, arg),
            "search" => {
                let on = match arg {
                    "on" => true,
                    "off" => false,
                    _ => !a.session.search,
                };
                set_search(a, on);
            }
            _ => match a.mode {
                // new, clear
                Mode::Temporary => clear(a, false),
                Mode::Saved => new_chat(a),
            },
        }
        return true;
    }
    // on the Pictures and Speech pages (from a phone; the window has their own boxes): what's typed is what to make
    if a.session.compose != Compose::Chat {
        if text.is_empty() {
            return false;
        }
        if matches!(a.ui.global::<Bridge>().get_banner().as_str(), "info" | "error" | "full") {
            banner(a, "", "");
        }
        return if a.session.compose == Compose::Picture { extensions::picture_asked(a, text, text) } else { extensions::speech_asked(a, text, text) };
    }
    if text.is_empty() && a.attachments.is_empty() && a.clips.is_empty() && a.speaking.is_empty() && a.texts.is_empty() {
        return false;
    }
    if media::working(a) {
        flash(a, "A recording is still being read…");
        return false;
    }
    if let Some(name) = choices::missing_model(a) {
        banner(a, "error", &format!("This chat's model, {name}, isn't in QwkTray anymore, so the message wasn't sent (the tray would have answered with a different model). Pick another model from the header."));
        return false;
    }
    // (llama-server refuses requests until its model is in; the gateway waits for it)
    if a.gateway.is_none() && a.health.as_ref().is_some_and(|h| !h.up || h.loading) {
        refresh_status(a);
        return false;
    }
    if !a.attachments.is_empty() && choices::reads_pictures(a) == Some(false) {
        let t = if extensions::can_change(a) {
            "This model can't read pictures, so the message wasn't sent. To change the picture, start with /image and say what to change. Or switch to a model that reads pictures."
        } else {
            "This model can't read pictures right now, so the message wasn't sent. Remove the pictures, or switch to a model that reads them."
        };
        banner(a, "error", t);
        return false;
    }
    if (!a.clips.is_empty() || !a.speaking.is_empty()) && media::takes(a) == (false, false) || (!a.speaking.is_empty() && choices::hears(a) == Some(false)) {
        banner(a, "error", media::CANT_HEAR);
        return false;
    }
    if a.search == SearchState::Starting {
        flash(a, "Private search is still starting…");
        return false;
    }
    if matches!(a.ui.global::<Bridge>().get_banner().as_str(), "info" | "error" | "full") {
        banner(a, "", "");
    }
    extensions::stop_reading(a);
    if let Some(i) = a.editing.take() {
        cut_from(a, i);
    }
    a.session.push_user(text);
    let i = a.session.messages.len() - 1;
    a.session.messages[i].images = std::mem::take(&mut a.attachments);
    let mut sent = media::take(a);
    sent.append(&mut a.speaking);
    a.session.messages[i].media = sent;
    a.session.messages[i].files = std::mem::take(&mut a.texts);
    push_row(a, i);
    sync_composer(a);
    a.rounds = 0;
    a.made = 0;
    a.onward = 0;
    a.run_denied = false;
    files::new_turn(a);
    addons::new_turn(a);
    if a.mode == Mode::Saved {
        save_current(a);
    }
    start_stream(a, Purpose::Reply);
    let b = a.ui.global::<Bridge>();
    b.set_scroll_end(b.get_scroll_end() + 1);
    true
}

/// A reply is still coming: the message waits its turn.
fn get_in_line(a: &mut App, text: &str) -> bool {
    if a.session.compose != Compose::Chat || text.starts_with('/') || a.stage.is_on() {
        flash(a, "Wait for this to finish (or stop it) first");
        return false;
    }
    if media::working(a) {
        flash(a, "A recording is still being read…");
        return false;
    }
    if text.is_empty() && a.attachments.is_empty() && a.clips.is_empty() && a.texts.is_empty() {
        return false;
    }
    let q = Queued { id: seats::number(), text: SecureText::from_str(text), images: std::mem::take(&mut a.attachments), media: media::take(a), texts: std::mem::take(&mut a.texts) };
    a.queue.push(q);
    a.queue_waits = false;
    sync_queue(a);
    sync_composer(a);
    true
}

fn sync_queue(a: &mut App) {
    let l: Vec<QueueItem> = a.queue.iter().map(|q| QueueItem { id: q.id.to_string().into(), text: q.text.as_str().into(), more: (q.images.len() + q.media.len() + q.texts.len()) as i32 }).collect();
    let b = a.ui.global::<Bridge>();
    b.set_queue(ModelRc::new(VecModel::from(l)));
    b.set_queue_waits(a.queue_waits);
    a.remote_dirty = true;
}

/// The reply is over: the next message in line goes. (After one that was stopped or failed they wait for a click.)
fn next_in_line(a: &mut App, went_well: bool) {
    if a.queue.is_empty() || busy(a) || a.closing {
        return;
    }
    if !went_well && !std::mem::take(&mut a.send_now) {
        a.queue_waits = true;
        sync_queue(a);
        return;
    }
    a.send_now = false;
    if a.session.compose != Compose::Chat {
        return;
    }
    let q = a.queue.remove(0);
    // (what's in the box now stays there)
    let box_pictures = std::mem::replace(&mut a.attachments, q.images);
    let box_clips = std::mem::take(&mut a.clips);
    let box_texts = std::mem::replace(&mut a.texts, q.texts);
    let said = std::mem::replace(&mut a.speaking, q.media);
    if send(a, q.text.as_str()) {
        a.queue_waits = false;
        a.attachments = box_pictures;
        a.texts = box_texts;
        a.speaking = said;
    } else {
        // (it couldn't go: it keeps its place, and the banner says why)
        let images = std::mem::replace(&mut a.attachments, box_pictures);
        let media = std::mem::replace(&mut a.speaking, said);
        let texts = std::mem::replace(&mut a.texts, box_texts);
        a.queue.insert(0, Queued { images, media, texts, id: q.id, text: q.text });
        a.queue_waits = true;
    }
    a.clips = box_clips;
    sync_queue(a);
    sync_composer(a);
}

/// One in line is sent now: what's being written stops for it.
fn queue_now(a: &mut App, id: u64) {
    let Some(i) = a.queue.iter().position(|q| q.id == id) else { return };
    let q = a.queue.remove(i);
    a.queue.insert(0, q);
    a.queue_waits = false;
    if busy(a) {
        a.send_now = true;
        stop(a);
        sync_queue(a);
    } else {
        next_in_line(a, true);
    }
}

/// Take one out of the line (`back`: into the message box, to change it).
fn queue_drop(a: &mut App, id: u64, back: bool) {
    let Some(i) = a.queue.iter().position(|q| q.id == id) else { return };
    let q = a.queue.remove(i);
    if back {
        a.attachments.extend(q.images);
        a.texts.extend(q.texts);
        for m in &q.media {
            media::put(a, m);
        }
        let b = a.ui.global::<Bridge>();
        b.set_fill_composer(q.text.as_str().into());
        b.set_fill_gen(b.get_fill_gen() + 1);
    }
    sync_queue(a);
    sync_composer(a);
}

/// Drop message `i` and everything after it (it's being asked anew).
fn cut_from(a: &mut App, i: usize) {
    if i >= a.session.messages.len() || i < a.session.context_start() {
        return;
    }
    extensions::stop_reading(a);
    // a subagent at work in a row that goes is stopped
    let gone: Vec<usize> = (i..a.session.messages.len()).filter(|r| subagents::running(a, *r)).collect();
    for r in gone {
        subagents::stop(a, Some(r));
        a.errands.retain(|e| e.at() != Some(r));
    }
    for mut m in a.session.messages.drain(i..) {
        m.zeroize();
    }
    a.open_thoughts.retain(|t| *t < i);
    a.ctx_exact = None;
    rebuild_rows(a);
}

/// Answer the last message again: what came after it goes.
fn answer_again(a: &mut App, i: usize) {
    if busy(a) || a.closing || a.session.compose != Compose::Chat {
        return;
    }
    let Some(q) = a.session.messages.iter().take(i + 1).rposition(|m| m.role == Role::User && m.aside.is_none()) else { return };
    if q + 1 < a.session.context_start() || choices::missing_model(a).is_some() {
        flash(a, "That can't be answered again here");
        return;
    }
    cut_from(a, q + 1);
    (a.rounds, a.made, a.onward) = (0, 0, 0);
    a.run_denied = false;
    files::new_turn(a);
    addons::new_turn(a);
    start_stream(a, Purpose::Reply);
    let b = a.ui.global::<Bridge>();
    b.set_scroll_end(b.get_scroll_end() + 1);
}

/// Put a message back in the box; sending it replaces it and what came after.
fn edit_message(a: &mut App, i: usize) {
    if busy(a) {
        return;
    }
    let Some(m) = a.session.messages.get(i) else { return };
    let (text, images, clips, texts) = (m.content.clone(), m.images.clone(), m.media.clone(), m.files.clone());
    if i >= a.session.context_start() {
        a.editing = Some(i);
        banner(a, "info", "Editing: sending this replaces the message and everything after it. Close this to keep them.");
    }
    a.attachments = images;
    a.texts = texts;
    media::clear(a);
    for c in &clips {
        media::put(a, c);
    }
    let b = a.ui.global::<Bridge>();
    b.set_fill_composer(text.as_str().into());
    b.set_fill_gen(b.get_fill_gen() + 1);
    sync_composer(a);
}

/// Ask for the next reply (or, compacting, the summary) from a copy of the chat.
fn start_stream(a: &mut App, purpose: Purpose) {
    let index = match purpose {
        Purpose::Reply => {
            let i = a.session.begin_reply();
            a.stream = None; // (set below; the row is drawn streaming once `stream` is set)
            i
        }
        Purpose::Compact => usize::MAX,
    };
    let loading = a.health.as_ref().is_none_or(|h| !h.loaded);
    // through the gateway the model is named the tray's way (it loads that one); directly, the server's own name
    let model = if a.gateway.is_some() {
        a.endpoint.preset.clone()
    } else {
        a.health.as_ref().map(|h| h.model.clone()).filter(|m| !m.is_empty()).unwrap_or_else(|| a.endpoint.name.clone())
    };
    let dialect = a.endpoint.kind.dialect();
    let (sampling, switches, instructions) = choices::request_extras(a);
    a.session.system_prompt = instructions;
    let cancel = Cancel::new();
    let shared = Arc::new(Mutex::new(Pending::default()));
    a.stream = Some(Live { cancel: cancel.clone(), shared: shared.clone(), index, purpose, loading, sent: Instant::now(), shown_secs: u64::MAX });
    if purpose == Purpose::Reply {
        push_row(a, index);
        talk::reply_starts(a, index);
    }
    // remember where the chat went (the latest last), so a temporary chat can unload each model it used
    let here = (a.endpoint.preset.clone(), a.current.get());
    a.used.retain(|u| *u != here);
    a.used.push(here);
    // the request goes from a copy (locked, wiped when the thread ends) so the window keeps its own
    let mut snapshot = a.session.for_request();
    let (sees, hears) = media::takes(a);
    media::fit(&mut snapshot, sees, hears);
    let offer = if purpose == Purpose::Reply { extensions::offer(a) } else { tools::Offer::default() };
    if purpose == Purpose::Reply {
        let speaker = extensions::voice_model(a, None).filter(|_| extensions::can_speak(a));
        let voice = speaker.as_deref().filter(|_| a.session.talk).map(voices::backend);
        // (what was written before in a way this voice can't say isn't shown as an example: its own lines, and in the
        // theater the other one's too)
        if let Some(v) = voice {
            for m in snapshot.messages.iter_mut().filter(|m| m.role == Role::Assistant && m.content.as_str().contains(['[', '*', '('])) {
                let said = voices::tagged(&voices::actions(m.content.as_str()), v).0;
                m.content = SecureText::from_str(if said.trim().is_empty() { "…" } else { &said });
            }
        }
        theater::rewrite(a, &mut snapshot);
        subagents::introduce(&mut snapshot);
        if a.session.talk {
            if !snapshot.system_prompt.is_empty() {
                snapshot.system_prompt.push_str("\n\n");
            }
            snapshot.system_prompt.push_str(&voices::note(speaker.as_deref(), a.stage.is_on(), &a.settings.ext.talk_notes));
        } else if let Some(v) = speaker.as_deref().filter(|_| extensions::knows_voice(a) && !a.stage.is_on()) {
            // (switched on for this chat or its agent: how to write for that voice, in replies that are read aloud or in
            // the clips it can make)
            let aloud = talk::spoken(a);
            let rule = voices::rule(v, &a.settings.ext.talk_notes);
            if !rule.trim().is_empty() && (aloud || offer.speech) {
                if !snapshot.system_prompt.is_empty() {
                    snapshot.system_prompt.push_str("\n\n");
                }
                snapshot.system_prompt.push_str(if aloud { "Your replies are read aloud by a voice model. " } else { "About the text you give to the speak_aloud tool, not your other replies: " });
                snapshot.system_prompt.push_str(rule.trim());
            }
        }
    }
    preload::used(a, &model);
    let more = if offer.apps { addons::tools(a) } else { Vec::new() };
    let about = if more.is_empty() { String::new() } else { addons::note(a) };
    if !about.is_empty() {
        if !snapshot.system_prompt.is_empty() {
            snapshot.system_prompt.push_str("\n\n");
        }
        snapshot.system_prompt.push_str(&about);
    }
    let about = if offer.files { files::note(a) } else { String::new() };
    if !about.is_empty() {
        if !snapshot.system_prompt.is_empty() {
            snapshot.system_prompt.push_str("\n\n");
        }
        snapshot.system_prompt.push_str(&about);
    }
    if purpose == Purpose::Reply {
        snapshot.system_prompt = a.settings.lead(&snapshot.system_prompt);
    }
    let helpers = if offer.sub { subagents::list(a) } else { Vec::new() };
    let flows = if offer.image { extensions::flows_for_model(a) } else { Default::default() };
    // a picture or voice model of ours may be in the way (when the chat's model comes back by itself, that thread
    // sees to it)
    swap::forget(a);
    let room = if a.last_media.is_empty() { None } else { swap::room(a) };
    if purpose == Purpose::Compact {
        snapshot.push_user(&a.compact_text_request());
        snapshot.thinking = Thinking { effort: Effort::Off, budget_tokens: None };
    }
    let backend = a.backend.clone();
    crate::seats::spawn(move || {
        let result = {
            if let Some(room) = room {
                swap::make_room(&room, &model, "", &|| cancel.is_cancelled(), &|_| {});
            }
            let system = snapshot.system_text(offer);
            let mut req = snapshot.request(&model, dialect, &system, offer);
            req.sampling = sampling;
            req.switches = switches;
            if offer.image {
                req.tools = tools::with_flows(&req.tools, &flows.0, &flows.1);
            }
            if offer.sub {
                req.tools = tools::with_subagents(&req.tools, &helpers);
            }
            if !more.is_empty() {
                req.tools = tools::with(&req.tools, more);
            }
            let mut on = |ev: StreamEvent| {
                let mut p = shared.lock().unwrap();
                match ev {
                    StreamEvent::Content(s) => p.content.push_str(s),
                    StreamEvent::Reasoning(s) => p.reasoning.push_str(s),
                    StreamEvent::ToolCall { index, id, name, args } => {
                        if index < 8 {
                            while p.tools.len() <= index {
                                p.tools.push(ToolCall::default());
                            }
                            let c = &mut p.tools[index];
                            c.id.push_str(id);
                            c.name.push_str(name);
                            c.args.push_str(args);
                        }
                    }
                }
                p.chunks += 1;
                p.first.get_or_insert_with(Instant::now);
            };
            backend.stream_chat(&req, &cancel, &mut on)
        };
        drop(snapshot);
        trace!("stream thread: request ended");
        shared.lock().unwrap().result = Some(result);
        later(pump);
    });

    let b = a.ui.global::<Bridge>();
    b.set_streaming(true);
    b.set_status_text(match (purpose, loading) {
        (Purpose::Compact, _) => "Compacting the chat into a summary…".into(),
        (_, true) => format!("Loading {} into memory…", choices::the_model(a)).into(),
        _ => "Reading your message…".into(),
    });
    b.set_speed_text("".into());
    b.set_can_clear(true);
    b.set_can_compact(false);
    a.pump.start(slint::TimerMode::Repeated, Duration::from_millis(60), seats::seated(|| app(pump)));
}

impl App {
    /// The instruction for /compact, with what the user asked to keep, if anything.
    fn compact_text_request(&self) -> String {
        if self.compact_focus.is_empty() {
            COMPACT_PROMPT.to_string()
        } else {
            format!("{COMPACT_PROMPT}\n\nKeep especially: {}", self.compact_focus)
        }
    }
}

/// Move what has streamed in into the session and the row; finish when the stream ended.
fn pump(a: &mut App) {
    let Some(live) = a.stream.as_mut() else {
        a.pump.stop();
        return;
    };
    let index = live.index;
    let purpose = live.purpose;
    let compacting = purpose == Purpose::Compact;
    let (changed, chunks, rate, result, think) = {
        let mut p = live.shared.lock().unwrap();
        let changed = !p.content.is_empty() || !p.reasoning.is_empty();
        let rate = p.first.and_then(|t| {
            let s = t.elapsed().as_secs_f64();
            (s > 0.5 && p.chunks > 1).then(|| (p.chunks - 1) as f64 / s)
        });
        let result = p.result.take();
        if compacting {
            p.content.drain_into(&mut a.compact_text);
            p.reasoning.clear();
            (changed, p.chunks, rate, result, None)
        } else {
            let msg = &mut a.session.messages[index];
            if !p.reasoning.is_empty() && msg.think_start.is_none() {
                msg.think_start = Some(Instant::now());
            }
            if (!p.content.is_empty() || !p.tools.is_empty()) && msg.think_secs.is_none() {
                if let Some(t) = msg.think_start {
                    msg.think_secs = Some(t.elapsed().as_secs());
                }
            }
            p.content.drain_into(&mut msg.content);
            p.reasoning.drain_into(&mut msg.reasoning);
            (changed, p.chunks, rate, result, Some((msg.think_start, msg.think_secs)))
        }
    };
    let live = a.stream.as_mut().unwrap();
    let phase = if compacting {
        format!("Compacting the chat into a summary… {}s", live.sent.elapsed().as_secs())
    } else if chunks == 0 {
        let secs = live.sent.elapsed().as_secs();
        if live.loading { format!("Loading the model into memory… {secs}s") } else { format!("Reading your message… {secs}s") }
    } else if let Some((Some(t), None)) = think {
        format!("Thinking… {}s", t.elapsed().as_secs())
    } else {
        "Writing…".to_string()
    };
    if !compacting {
        // redraw the row for new text, or when the thinking clock ticks over
        let thinking_secs = match think {
            Some((Some(t), None)) => t.elapsed().as_secs(),
            _ => u64::MAX - 1,
        };
        let tick = thinking_secs != live.shown_secs;
        live.shown_secs = thinking_secs;
        if changed || tick {
            update_row(a, index);
        }
        if changed {
            talk::feed(a, false);
        }
    }
    let b = a.ui.global::<Bridge>();
    b.set_status_text(phase.into());
    b.set_speed_text(rate.map(|r| format!("{r:.1} tok/s")).unwrap_or_default().into());
    if let Some(result) = result {
        finish(a, result);
    }
}

fn finish(a: &mut App, result: Result<StreamStats, ApiError>) {
    let Some(live) = a.stream.take() else { return };
    a.pump.stop();
    if result.is_ok() {
        a.last_reply = Some((a.endpoint.preset.clone(), Instant::now()));
    }
    if live.purpose == Purpose::Compact {
        return compacted(a, result);
    }
    let tools = std::mem::take(&mut live.shared.lock().unwrap().tools);
    let i = live.index;
    let msg = &mut a.session.messages[i];
    if let (Some(t), None) = (msg.think_start, msg.think_secs) {
        msg.think_secs = Some(t.elapsed().as_secs());
    }
    // the model asked for a search, a picture or speech: do it, then ask again with the results
    let offer = extensions::offer(a);
    let msg = &mut a.session.messages[i];
    let mut calls: Vec<ToolCall> = tools.into_iter().filter(|c| offer.has(&c.name)).collect();
    if calls.is_empty() && offer.any() {
        // a call written as text: take it out of the reply and run it like a real one
        if let Some((at, found)) = api::text_tool_calls(msg.content.as_str(), &|n| offer.has(n)) {
            msg.content.truncate(at);
            calls = found
                .iter()
                .enumerate()
                .map(|(n, (name, args))| ToolCall { id: format!("call_text_{}_{n}", a.rounds), name: name.clone(), args: SecureText::from_str(&args.to_string()) })
                .collect();
        }
    }
    if result.is_ok() && !calls.is_empty() {
        msg.tool_calls = calls;
        talk::feed(a, true);
        a.rounds += 1;
        extensions::run_calls(a, i);
        return;
    }
    let spoken = talk::reply_ended(a, i, result.is_ok());
    let msg = &mut a.session.messages[i];
    // some models have nothing to add once a tool did what was asked: no empty row then
    let silent = result.is_ok() && a.rounds > 0 && msg.content.as_str().trim().is_empty() && msg.reasoning.is_empty();
    match &result {
        Ok(st) => {
            let speed = st.tok_s.map(|t| format!("{t:.1} tok/s")).unwrap_or_default();
            let mut parts = vec![];
            if !speed.is_empty() {
                parts.push(speed.clone());
            }
            parts.push(format!("{} tokens", st.tokens));
            if st.finish.as_deref() == Some("length") {
                msg.note = Some("The reply hit the length limit.".into());
            }
            msg.stats = Some(parts.join(" · "));
            if let Some(p) = st.prompt_tokens {
                // what the next request carries: this prompt plus the reply's text (its thinking isn't sent back)
                let reply = (msg.content.len() as f64 / 3.5) as u64;
                a.ctx_exact = Some((a.session.id, a.session.compactions.len(), p + reply));
            }
            a.last_speed = if speed.is_empty() { String::new() } else { format!("Last reply {speed}") };
        }
        Err(e) => {
            msg.note = Some(e.to_string());
        }
    }
    if silent && i + 1 == a.session.messages.len() {
        a.session.messages.pop();
        a.rows.remove(i);
        a.html_cache.truncate(i);
        a.remote_dirty = true;
    }
    update_row(a, i);
    end_turn(a);
    if let Ok(st) = &result {
        warn_if_full(a, st);
        if !spoken {
            extensions::reply_done(a, i);
        }
    }
    if matches!(result, Err(ApiError::Down)) {
        a.health = Some(Health::default());
    }
    refresh_status(a);
    theater::turn_over(a, result.is_ok());
    talk::turn_over(a);
    next_in_line(a, result.is_ok());
}

/// A reply (with its searches) is over.
fn end_turn(a: &mut App) {
    match a.mode {
        Mode::Temporary => {
            let _ = a.memory.save(&a.session);
        }
        Mode::Saved => save_current(a),
    }
    a.ui.global::<Bridge>().set_streaming(false);
    set_private_tip(a);
}

/// Offer to compact when the chat fills most of the model's context.
fn warn_if_full(a: &mut App, st: &StreamStats) {
    let (Some(prompt), Some(max)) = (st.prompt_tokens, a.health.as_ref().and_then(|h| h.max_context)) else { return };
    let used = (prompt + st.tokens) as f64 / max.max(1) as f64;
    if used >= FULL_AT {
        banner(a, "full", &format!("This chat fills {:.0}% of the model's context ({} of {} tokens). Compact it to keep going: the messages so far become a short summary.", used * 100.0, prompt + st.tokens, max));
    }
}

fn stop(a: &mut App) {
    if a.live_read.is_some() {
        extensions::stop_reading(a);
    }
    if extensions::stop(a) {
        return;
    }
    if let Some(live) = a.stream.as_ref() {
        live.cancel.cancel();
        a.ui.global::<Bridge>().set_status_text("Stopping…".into());
    }
}

// ---- slash commands ------------------------------------------------------------------------------------------

/// Commands: name, what may follow it, and what it does in each mode (temporary, saved).
const COMMANDS: [(&str, &str, &str, &str); 4] = [
    ("compact", "[what to keep]", "Summarise the chat so far to free up context", "Summarise the chat so far to free up context"),
    ("new", "", "Wipe this chat and start over", "Start a new saved chat"),
    ("clear", "", "Wipe this chat and unload the model", "Start a new saved chat"),
    ("search", "[on | off]", "Turn web search on or off for this chat", "Turn web search on or off for this chat"),
];

/// A command written as one: `/name` as the very first characters, then whitespace or nothing, and an argument
/// only where the command takes one. Returns the name and the argument.
fn parse_command(text: &str) -> Option<(&'static str, &str)> {
    let rest = text.strip_prefix('/')?;
    let (word, arg) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], rest[i..].trim()),
        None => (rest, ""),
    };
    let name = COMMANDS.iter().map(|c| c.0).find(|n| *n == word)?;
    match name {
        "new" | "clear" if !arg.is_empty() => None,
        "search" if !matches!(arg, "" | "on" | "off") => None,
        _ => Some((name, arg)),
    }
}

/// A command an extension or plugin adds: `/name` first, then its text (anything, or nothing).
fn parse_ext<'t>(text: &'t str, ext: &[extensions::ExtCmd]) -> Option<(String, &'t str)> {
    let rest = text.strip_prefix('/')?;
    let (word, arg) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], rest[i..].trim()),
        None => (rest, ""),
    };
    ext.iter().find(|c| c.name == word).map(|c| (c.name.clone(), arg))
}

/// The commands to offer while the first word of the box is being typed after a slash.
fn command_menu(text: &str, mode: Mode, ext: &[extensions::ExtCmd]) -> Vec<SlashItem> {
    // the options of /image and /speak
    let flags = tools::offer_flags(text);
    if !flags.is_empty() && parse_ext(text, ext).is_some() {
        return flags.into_iter().map(|(fill, f)| SlashItem { name: f.0.into(), args: f.1.into(), desc: f.2.into(), fill: fill.into() }).collect();
    }
    let Some(word) = text.strip_prefix('/') else { return Vec::new() };
    if word.contains(char::is_whitespace) {
        return Vec::new();
    }
    let fill = |name: &str, args: &str| slint::SharedString::from(format!("/{name}{}", if args.is_empty() { "" } else { " " }));
    COMMANDS
        .iter()
        .filter(|c| c.0.starts_with(word))
        .map(|c| SlashItem { name: format!("/{}", c.0).into(), fill: fill(c.0, c.1), args: c.1.into(), desc: if mode == Mode::Saved { c.3 } else { c.2 }.into() })
        .chain(ext.iter().filter(|c| c.name.starts_with(word)).map(|c| SlashItem { name: format!("/{}", c.name).into(), fill: fill(&c.name, &c.args), args: c.args.as_str().into(), desc: c.help.as_str().into() }))
        .collect()
}

/// The box changed: offer commands, and say whether it holds a valid one (shown in blue).
fn composer_edited(a: &mut App, text: &str) {
    preload::typed(a, text);
    let b = a.ui.global::<Bridge>();
    let ext = extensions::commands(a);
    let items = command_menu(text, a.mode, &ext);
    let pick = b.get_slash_pick().clamp(0, (items.len() as i32 - 1).max(0));
    b.set_slash_pick(pick);
    b.set_slash_items(ModelRc::new(VecModel::from(items)));
    let right = parse_ext(text.trim_end(), &ext).is_some_and(|(cmd, arg)| extensions::valid(&cmd, arg, cmd == "image" && arg.len() < 200 && extensions::has_picture(a)));
    b.set_slash_valid(parse_command(text.trim_end()).is_some() || right);
}

// ---- context fill ---------------------------------------------------------------------------------------------

/// Roughly how many tokens the next request carries (3.5 characters a token; a picture about 800).
fn estimate_context(s: &Session) -> u64 {
    let sys = s.system_text(tools::Offer { web: s.search, image: s.create, speech: s.create, small: true, info: true, files: !s.dirs.is_empty(), change_files: !s.dirs.is_empty(), ..Default::default() });
    let chars: usize = sys.len() + s.in_context().iter().map(|m| if m.aside.is_some() { 0 } else { m.content.len() + m.files.iter().map(|f| f.text.len() + 40).sum::<usize>() } + m.tool_calls.iter().map(|c| c.args.len() + 40).sum::<usize>() + 30).sum::<usize>();
    let pictures: usize = s.in_context().iter().filter(|m| m.role == Role::User && m.aside.is_none()).map(|m| m.images.len()).sum();
    let media: u64 = s.in_context().iter().flat_map(|m| &m.media).map(media::Media::tokens).sum();
    (chars as f64 / 3.5) as u64 + pictures as u64 * 800 + media
}

fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "940", "7.4k", "128k"
fn short_count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1000..=99_949 => format!("{:.1}k", n as f64 / 1000.0).replace(".0k", "k"),
        _ => format!("{}k", (n + 500) / 1000),
    }
}

/// Tokens this chat fills, how many fit (None: the server doesn't say), and whether that's counted rather than
/// estimated.
fn context_now(a: &App) -> (u64, Option<u64>, bool) {
    let (used, exact) = match a.ctx_exact {
        Some((id, n, used)) if id == a.session.id && n == a.session.compactions.len() => (used, true),
        _ => (estimate_context(&a.session), false),
    };
    let max = a.health.as_ref().and_then(|h| h.max_context).or_else(|| a.details.get(&a.endpoint.preset)?.as_ref()?.ctx).filter(|&m| m > 0);
    (used, max, exact)
}

/// The ring by the Compact button: how full the model's context is with this chat.
fn sync_context(a: &App) {
    let b = a.ui.global::<Bridge>();
    if a.session.in_context().is_empty() && a.session.compactions.is_empty() {
        for set in [Bridge::set_context_text, Bridge::set_context_tip, Bridge::set_context_used, Bridge::set_context_max, Bridge::set_context_left, Bridge::set_context_how] {
            set(&b, "".into());
        }
        b.set_context_level(0.0);
        return;
    }
    let (used, max, exact) = context_now(a);
    let how = if exact { "as of the last reply" } else { "estimated" };
    b.set_context_used(short_count(used).into());
    b.set_context_max(max.map(short_count).unwrap_or_default().into());
    b.set_context_left(max.map(|m| short_count(m.saturating_sub(used))).unwrap_or_default().into());
    b.set_context_how(if exact { "Counted at the last reply" } else { "An estimate until the next reply" }.into());
    match max {
        Some(max) => {
            let level = used as f64 / max as f64;
            b.set_context_text(if level < 0.01 { "<1%".to_string() } else { format!("{:.0}%", (level * 100.0).min(999.0)) }.into());
            b.set_context_level(level.min(1.0) as f32);
            b.set_context_tip(format!("Context: about {} of {} tokens ({:.0}%), {how}. When it fills up, compact the chat (Compact, or /compact): the messages stay here to read and the model gets a summary instead.", thousands(used), thousands(max), level * 100.0).into());
        }
        None => {
            b.set_context_text("?".into());
            b.set_context_level(0.0);
            b.set_context_tip(format!("Context: about {} tokens, {how} (the server doesn't say how many fit).", thousands(used)).into());
        }
    }
}

// ---- compacting ----------------------------------------------------------------------------------------------

/// Replace the messages so far with a summary the model writes (thinking off), to free context.
fn compact(a: &mut App, focus: &str) -> bool {
    if busy(a) || a.closing {
        return false;
    }
    if !a.session.can_compact() {
        flash(a, if a.session.compactions.is_empty() { "Nothing to compact yet" } else { "Nothing new to compact since the last time" });
        return false;
    }
    if a.health.as_ref().is_some_and(|h| !h.up || h.loading) {
        refresh_status(a);
        return false;
    }
    banner(a, "", "");
    a.compact_text.clear();
    a.compact_focus = focus.to_string();
    start_stream(a, Purpose::Compact);
    let b = a.ui.global::<Bridge>();
    b.set_compacting(true);
    b.set_scroll_end(b.get_scroll_end() + 1);
    true
}

fn compacted(a: &mut App, result: Result<StreamStats, ApiError>) {
    let b = a.ui.global::<Bridge>();
    b.set_streaming(false);
    b.set_compacting(false);
    let summary = a.compact_text.as_str().trim().to_string();
    match result {
        Ok(st) if !summary.is_empty() => {
            // the messages stay to read; from now on the model gets the summary in their place
            let n = a.session.in_context().len();
            trace!("compacted {n} messages into {} tokens", st.tokens);
            a.session.compact(&summary);
            rebuild_rows(a);
            sync_composer(a);
            banner(a, "", "");
            end_turn(a);
            flash(a, &format!("Compacted {n} messages: they stay here to read, and the model now gets a {}-token summary instead", st.tokens));
            let b = a.ui.global::<Bridge>();
            b.set_scroll_end(b.get_scroll_end() + 1);
        }
        Ok(_) => banner(a, "error", "Compacting didn't work: the model wrote no summary. The chat is unchanged."),
        Err(ApiError::Cancelled) => flash(a, "Compacting stopped; the chat is unchanged"),
        Err(e) => banner(a, "error", &format!("Compacting didn't work ({e}). The chat is unchanged.")),
    }
    a.compact_text.clear();
    a.compact_focus.clear();
    refresh_status(a);
}

// ---- pictures ------------------------------------------------------------------------------------------------

fn pick_pictures(a: &mut App) {
    let chat = a.session.compose == Compose::Chat;
    if !chat && !can_attach(a) {
        banner(a, "error", &a.ui.global::<Bridge>().get_attach_tip());
        return;
    }
    let (sees, hears) = if a.session.compose == Compose::Chat { media::takes(a) } else { (true, false) };
    let video = sees && media::video_on(a);
    let media = if video || hears { media::patterns(video) } else { String::new() };
    attach::pick_files(a, &media, chat, attach_paths);
}

/// Folders go to the chat, files (read and prepared on a thread) into the message box.
fn attach_paths(a: &mut App, paths: Vec<PathBuf>) {
    if a.ui.global::<Bridge>().get_screen().as_str() != "chat" {
        return;
    }
    let (dirs, paths): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| p.is_dir());
    if !dirs.is_empty() {
        files::add_dirs(a, dirs);
    }
    // (on the pictures page everything is taken for a picture, and what isn't one is told)
    let chat = a.session.compose == Compose::Chat;
    let (texts, paths): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| chat && !attach::is_picture(p) && !media::is_media(p));
    if !texts.is_empty() {
        files::add_files(a, texts);
    }
    if paths.is_empty() {
        return;
    }
    if !can_attach(a) {
        banner(a, "error", &a.ui.global::<Bridge>().get_attach_tip());
        return;
    }
    let (clips, paths): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| media::is_media(p));
    if !clips.is_empty() && a.session.compose != Compose::Chat {
        flash(a, "Recordings and videos go with a chat");
    } else {
        for p in clips {
            let name = media::file_name(&p);
            media::add(a, audio::Src::File(p), name);
        }
    }
    if paths.is_empty() {
        return;
    }
    if choices::reads_pictures(a) == Some(false) && !extensions::can_change(a) {
        return banner(a, "error", "This chat's model can't read pictures.");
    }
    flash(a, "Preparing pictures…");
    crate::seats::spawn(move || {
        let results: Vec<Result<Picture, String>> = paths.iter().map(|p| attach::from_path(p)).collect();
        later(move |a| add_pictures(a, results));
    });
}

fn add_pictures(a: &mut App, results: Vec<Result<Picture, String>>) {
    let mut errors = Vec::new();
    for r in results {
        match r {
            Ok(p) if a.attachments.len() < attach::MAX_PER_MESSAGE => a.attachments.push(p),
            Ok(_) => errors.push(format!("At most {} pictures go with one message.", attach::MAX_PER_MESSAGE)),
            Err(e) => errors.push(e),
        }
    }
    errors.dedup();
    if !errors.is_empty() {
        banner(a, "error", &errors.join(" "));
    }
    sync_composer(a);
    refresh_status(a);
}

/// Ctrl+V: a picture (or copied picture files) becomes an attachment; anything else pastes as text.
fn paste(a: &mut App) -> bool {
    match attach::from_clipboard() {
        attach::Clip::Nothing => false,
        attach::Clip::Files(files) => {
            let chat = a.session.compose == Compose::Chat;
            let files: Vec<PathBuf> = files.into_iter().filter(|p| chat || attach::is_picture(p)).collect();
            if files.is_empty() {
                return false;
            }
            attach_paths(a, files);
            true
        }
        attach::Clip::Picture(r) => {
            if !can_attach(a) {
                banner(a, "error", &a.ui.global::<Bridge>().get_attach_tip());
                return true;
            }
            add_pictures(a, vec![r]);
            true
        }
    }
}

// ---- clearing, closing, unloading (temporary chats) ----------------------------------------------------------

/// Cancel a reply or its searches. Returns (was streaming, nothing had come back while the model was loading).
fn cancel_turn(a: &mut App) -> (bool, bool) {
    let coming = a.coming_back;
    let made = extensions::reset(a);
    let (streaming, loading) = match a.stream.take() {
        Some(live) => {
            live.cancel.cancel();
            let nothing_yet = live.shared.lock().map(|p| p.chunks == 0).unwrap_or(false);
            (true, live.loading && nothing_yet)
        }
        None => (false, false),
    };
    a.pump.stop();
    a.compact_text.clear();
    a.ui.global::<Bridge>().set_streaming(false);
    a.ui.global::<Bridge>().set_compacting(false);
    (streaming || made, loading || coming)
}

/// A fresh chat in the window (same mode); thinking back to Default, search off.
fn reset_chat(a: &mut App) {
    extensions::reset(a);
    theater::reset(a);
    extensions::stop_reading(a);
    a.queue.clear();
    a.queue_waits = false;
    sync_queue(a);
    a.editing = None;
    a.said.clear();
    a.ui.global::<Bridge>().set_big_picture(Default::default());
    // (the page stays)
    let compose = a.session.compose;
    a.session.wipe();
    a.session = Session::new(a.mode);
    a.session.model = a.settings.default_model.clone();
    a.session.create = a.settings.ext.model_tools;
    a.session.compose = compose;
    choices::point_at_model(a);
    choices::sync_agents(a);
    sync_thinking(a);
    a.attachments.clear();
    a.texts.clear();
    media::clear(a);
    a.open_thoughts.clear();
    rebuild_rows(a);
    sync_composer(a);
    a.ui.global::<Bridge>().set_summary_open(false);
    search_maybe_idle(a);
}

/// Wipe the chat now; then unload the models if anything of ours may be in it.
fn clear(a: &mut App, closing: bool) {
    let (was_streaming, was_loading) = cancel_turn(a);
    a.memory.wipe();
    pages::wipe_others(a);
    pages::wipe_fields(a);
    reset_chat(a);
    a.last_speed.zeroize();
    a.last_speed.clear();
    secure::forget_clipboard();
    talk::mic_off(a);
    // (voices made up from an agent's words, too)
    a.voices.designed.lock().unwrap().clear();
    let b = a.ui.global::<Bridge>();
    b.set_speed_text("".into());
    if a.unload == UnloadState::Waiting {
        // a wait from an earlier Clear is already running; it covers this one too. When closing, the window
        // stays up saying so (with "Close now"), rather than waiting hidden.
        if closing {
            a.watchdog.stop();
            banner(a, "waiting-close", "Chat wiped. Waiting for the other app to finish with the model so it can be unloaded; then this window closes.");
            let _ = a.ui.show();
        }
        refresh_status(a);
        return;
    }
    if a.used.is_empty() {
        if closing {
            quit();
        } else {
            flash(a, "Chat wiped");
            refresh_status(a);
        }
        return;
    }
    a.unload = UnloadState::Checking;
    b.set_clearing(true);
    b.set_status_text("Wiping the chat and unloading the model…".into());
    let used = a.used.clone();
    let gw = a.gateway;
    // our own cancelled request needs a moment to end (Strata notices the closed socket at its next token)
    let grace = Duration::from_secs(if was_streaming { 25 } else { 2 });
    trace!("clear: closing={closing} streaming={was_streaming} loading={was_loading} models={}", used.len());
    crate::seats::spawn(move || {
        let out = unload_all(used, gw, grace, None, was_loading);
        later(move |a| unloaded(a, out, closing));
    });
}

/// Unload each model, one after another. Only the last (where a cancelled request may still be loading) waits to
/// settle. The first trouble is what's reported.
fn unload_all(used: Vec<(String, Server)>, gw: Option<u16>, wait: Duration, cancel: Option<Arc<AtomicBool>>, settle: bool) -> Outcome {
    let mut worst = Outcome::Unloaded;
    let n = used.len();
    for (i, (id, srv)) in used.into_iter().enumerate() {
        match unload_when_free(&id, srv, gw, wait, cancel.clone(), settle && i + 1 == n) {
            Outcome::Unloaded | Outcome::Down => {}
            Outcome::Cancelled => return Outcome::Cancelled,
            other => {
                if matches!(worst, Outcome::Unloaded) {
                    worst = other;
                }
            }
        }
    }
    worst
}

/// Unload one model as soon as nothing is running on it, trying until `wait` is up: through the gateway when it
/// runs (by the tray's id), else straight from its server. With `settle`, it keeps watching until `wait` is up: a
/// request we just cancelled may still be loading the model (or, through the gateway, waiting for room), and the
/// model should be unloaded after that.
fn unload_when_free(id: &str, srv: Server, gw: Option<u16>, wait: Duration, cancel: Option<Arc<AtomicBool>>, settle: bool) -> Outcome {
    let until = Instant::now() + wait;
    let mut done = false;
    loop {
        if cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Outcome::Cancelled;
        }
        // the gateway's count also covers requests still waiting in it; older trays: ask the server itself
        let busy = gw.and_then(|p| server::gateway_busy(p, id)).or_else(|| server::busy(srv));
        trace!("unload wait: busy={busy:?}");
        match busy {
            // its server isn't running, so nothing of ours is in it (through the gateway it may still start)
            None if !server::health(srv).up => {
                if gw.is_none() || !settle {
                    return Outcome::Down;
                }
                done = true;
            }
            None => {}
            Some(false) => {
                if !done || server::health(srv).loaded {
                    let r = match gw {
                        Some(port) => server::gateway_unload(port, id),
                        None => server::unload(srv),
                    };
                    match r {
                        // directly, a request we cancelled can't bring the model back; through the gateway it might
                        server::Unload::Done if gw.is_none() || !settle => return Outcome::Unloaded,
                        server::Unload::NotLoaded if !settle => return Outcome::Unloaded,
                        server::Unload::Done | server::Unload::NotLoaded => done = true,
                        server::Unload::Busy => {}
                        server::Unload::Failed(e) => return Outcome::Failed(e),
                    }
                }
            }
            Some(true) => {}
        }
        if Instant::now() >= until {
            return if done { Outcome::Unloaded } else { Outcome::Busy };
        }
        std::thread::sleep(Duration::from_millis(if cancel.is_some() || done { 1000 } else { 400 }));
    }
}

fn unloaded(a: &mut App, out: Outcome, closing: bool) {
    trace!("unload outcome: {}", match &out { Outcome::Unloaded => "unloaded", Outcome::Down => "down", Outcome::Busy => "busy", Outcome::Failed(_) => "failed", Outcome::Cancelled => "cancelled" });
    a.unload = UnloadState::Idle;
    a.ui.global::<Bridge>().set_clearing(false);
    let closing = closing || a.closing;
    match out {
        Outcome::Unloaded | Outcome::Down => {
            a.used.clear();
            a.last_media.clear();
            a.last_reply = None;
            if closing {
                quit();
                return;
            }
            banner(a, "", "");
            flash(a, "Chat wiped and model unloaded");
        }
        Outcome::Cancelled => {}
        Outcome::Busy => {
            let text = "The chat is wiped, but another app is using the model right now, so it wasn't unloaded. Until it is, the model's cache may still hold this conversation.";
            if closing {
                a.watchdog.stop();
                banner(a, "busy-close", text);
                let _ = a.ui.show();
            } else {
                banner(a, "busy", text);
            }
        }
        Outcome::Failed(e) => {
            let text = format!("The chat is wiped, but the model couldn't be unloaded ({e}).");
            if closing {
                a.watchdog.stop();
                banner(a, "busy-close", &text);
                let _ = a.ui.show();
            } else {
                banner(a, "error", &text);
            }
        }
    }
    refresh_status(a);
}

fn unload_later(a: &mut App) {
    a.unload = UnloadState::Waiting;
    a.unload_cancel = Arc::new(AtomicBool::new(false));
    let cancel = a.unload_cancel.clone();
    let used = a.used.clone();
    let gw = a.gateway;
    let closing = a.closing;
    if closing {
        // wait in plain sight (with "Close now"), then quit: never a hidden process
        banner(a, "waiting-close", "Chat wiped. Waiting for the other app to finish with the model so it can be unloaded; then this window closes.");
    } else {
        banner(a, "waiting", "The model will be unloaded as soon as the other app is done.");
    }
    crate::seats::spawn(move || {
        let out = unload_all(used, gw, Duration::from_secs(30 * 60), Some(cancel), false);
        later(move |a| unloaded(a, out, closing));
    });
}

fn request_close(a: &mut App) {
    trace!("close requested (closing already: {})", a.closing);
    if a.closing {
        // closed again while the "another app is using the model" choice is up: close anyway
        quit();
        return;
    }
    a.closing = true;
    let _ = a.ui.hide();
    let _ = slint::invoke_from_event_loop(seats::close_all);
    for r in a.remote.take().into_iter().chain(a.lan.take()) {
        r.stop();
    }
    friends::shut(a);
    a.hub.wipe();
    talk::mic_off(a);
    voices::stop(a);
    if a.mode == Mode::Saved {
        // saved chats stay saved (a reply cut short keeps what came, marked stopped); the model isn't unloaded
        if let Some(live) = a.stream.as_ref() {
            if live.purpose == Purpose::Reply {
                if let Some(m) = a.session.messages.get_mut(live.index) {
                    m.note = Some("Stopped.".into());
                }
            }
        }
        extensions::closing(a);
        cancel_turn(a);
        save_current(a);
        preload::closing(a);
        quit();
        return;
    }
    // the unload after a close normally takes a second or two (up to ~25 s after stopping a reply); never
    // let a hidden window outlive that
    a.watchdog.start(slint::TimerMode::SingleShot, Duration::from_secs(60), || {
        trace!("watchdog fired");
        quit();
    });
    clear(a, true);
}

// ---- saved chats ---------------------------------------------------------------------------------------------

fn screen(a: &App, name: &str) {
    a.ui.global::<Bridge>().set_screen(name.into());
}

/// At start: set up, unlock, or (Windows login) open straight away.
fn open_vault(a: &mut App) {
    let dir = vault::vault_dir();
    let b = a.ui.global::<Bridge>();
    if !Vault::exists_in(&dir) {
        // a fresh start: plain files, no questions (Settings › Security turns encryption on)
        match Vault::create(&dir, Protection::None, None) {
            Ok(v) => opened(a, v),
            Err(e) => {
                b.set_setup_change(false);
                b.set_setup_error(e.to_string().into());
                screen(a, "setup");
            }
        }
        return;
    }
    match Vault::protection_in(&dir) {
        Some(Protection::Windows | Protection::None) => match Vault::unlock(&dir, None) {
            Ok(v) => opened(a, v),
            Err(e) => {
                b.set_unlock_hint(if Vault::protection_in(&dir) == Some(Protection::None) { "Saved chats couldn't be opened." } else { if Vault::has_password(&dir) { if cfg!(windows) { "Windows couldn't open them here. The password does." } else { "The keyring couldn't open them here. The password does." } } else { "Saved chats are locked to a Windows account." } }.into());
                b.set_unlock_error(e.to_string().into());
                screen(a, "unlock");
            }
        },
        Some(p) => {
            b.set_unlock_hint(match p {
                Protection::Both => if cfg!(windows) { "Protected by your passphrase and your Windows account." } else { "Protected by your passphrase and your keyring." },
                _ => "Protected by your passphrase.",
            }.into());
            b.set_unlock_error("".into());
            screen(a, "unlock");
        }
        None => {
            b.set_unlock_hint("".into());
            b.set_unlock_error("The saved-chat key file is damaged or unreadable.".into());
            screen(a, "unlock");
        }
    }
}

fn opened(a: &mut App, v: Vault) {
    let b = a.ui.global::<Bridge>();
    trace!("vault opened: {} chats, {}", v.list().len(), v.protection.key());
    b.set_can_lock(v.protection.needs_passphrase() || v.spare);
    b.set_unlock_windows(false);
    b.set_unlock_error("".into());
    b.set_setup_error("".into());
    a.vault = Some(v);
    if a.session.mode != Mode::Saved {
        a.session = Session::new(Mode::Saved);
        a.session.model = a.settings.default_model.clone();
    }
    choices::load_vault_agents(a);
    refresh_chats(a);
    set_private_tip(a);
    sync_settings(a);
    screen(a, "chat");
    rebuild_rows(a);
    sync_composer(a);
    refresh_status(a);
}

fn vault_setup(a: &mut App, prot: &str, p1: &str, p2: &str) {
    let b = a.ui.global::<Bridge>();
    let Some(protection) = Protection::from_key(prot) else { return };
    if protection.needs_passphrase() {
        if p1.chars().count() < 8 {
            b.set_setup_error("Use at least 8 characters.".into());
            return;
        }
        if p1 != p2 {
            b.set_setup_error("The two passphrases don't match.".into());
            return;
        }
    }
    let pass = protection.needs_passphrase().then(|| SecureText::from_str(p1));
    b.set_setup_error("".into());
    b.set_working(true);
    let change = b.get_setup_change();
    // (every file is about to change: nobody else has them open meanwhile)
    let _ = slint::invoke_from_event_loop(seats::close_all);
    let existing = if change { a.vault.take() } else { None };
    crate::seats::spawn(move || {
        let dir = vault::vault_dir();
        let pass_str = pass.as_ref().map(|p| p.as_str());
        let result = match existing {
            Some(mut v) => match v.change(protection, pass_str) {
                Ok(()) => Ok(v),
                Err(e) => Err((e.to_string(), Some(v))),
            },
            None => Vault::create(&dir, protection, pass_str).map_err(|e| (e.to_string(), None)),
        };
        drop(pass);
        later(move |a| {
            let b = a.ui.global::<Bridge>();
            b.set_working(false);
            match result {
                Ok(v) => {
                    b.set_setup_change(false);
                    opened(a, v);
                    if change {
                        flash(a, "Saved chats are protected the new way");
                    }
                }
                Err((e, v)) => {
                    if let Some(v) = v {
                        a.vault = Some(v);
                        // (turning encryption on may have got part of the way)
                        sync_settings(a);
                        set_private_tip(a);
                    }
                    a.ui.global::<Bridge>().set_setup_error(e.into());
                }
            }
        });
    });
}

fn setup_cancel(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    if b.get_setup_change() {
        b.set_setup_change(false);
        screen(a, "chat");
    } else {
        // no saved chats wanted: a temporary chat instead, in place of this window
        new_temporary();
        quit();
    }
}

fn unlock(a: &mut App, pass: &str) {
    if pass.is_empty() {
        return;
    }
    let b = a.ui.global::<Bridge>();
    b.set_working(true);
    b.set_unlock_error("".into());
    let pass = SecureText::from_str(pass);
    crate::seats::spawn(move || {
        let r = Vault::unlock(&vault::vault_dir(), Some(pass.as_str()));
        drop(pass);
        later(move |a| {
            a.ui.global::<Bridge>().set_working(false);
            match r {
                Ok(v) => opened(a, v),
                Err(e) => a.ui.global::<Bridge>().set_unlock_error(e.to_string().into()),
            }
        });
    });
}

fn reset_vault(a: &mut App) {
    a.vault = None;
    Vault::reset(&vault::vault_dir());
    let b = a.ui.global::<Bridge>();
    b.set_setup_change(false);
    b.set_unlock_error("".into());
    screen(a, "setup");
}

fn save_current(a: &mut App) {
    if a.mode != Mode::Saved || a.session.is_empty() {
        return;
    }
    theater::swap_home(a);
    let saved = a.vault.as_mut().map(|v| {
        a.session.updated = session::now_secs();
        v.save(&a.session)
    });
    theater::swap_home(a);
    let Some(saved) = saved else { return };
    if let Err(e) = saved {
        let text = format!("Couldn't save this chat ({e:?}).");
        banner(a, "error", &text);
    }
    seats::chats_changed(Some(a.session.id), false);
    refresh_chats(a);
}

fn when(secs: u64) -> String {
    let ago = session::now_secs().saturating_sub(secs);
    match ago {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", ago / 60),
        3600..=86_399 => format!("{} h ago", ago / 3600),
        86_400..=172_799 => "yesterday".into(),
        _ => format!("{} days ago", ago / 86_400),
    }
}

fn refresh_chats(a: &mut App) {
    folders::refresh(a);
}

fn parse_id(s: &str) -> Option<ChatId> {
    u64::from_str_radix(s, 16).ok().map(ChatId)
}

fn new_chat(a: &mut App) {
    new_chat_at(a, a.session.folder);
}

/// (`folder`: 0 for outside any)
fn new_chat_at(a: &mut App, folder: u64) {
    if busy(a) {
        flash(a, "Wait for the reply to finish (or stop it) first");
        return;
    }
    save_current(a);
    reset_chat(a);
    banner(a, "", "");
    if folder != 0 {
        folders::stay_in(a, folder);
    }
    refresh_chats(a);
    refresh_status(a);
}

fn open_chat(a: &mut App, id: &str) {
    let Some(id) = parse_id(id) else { return };
    if id == a.session.id {
        return;
    }
    if busy(a) {
        flash(a, "Wait for the reply to finish (or stop it) first");
        return;
    }
    save_current(a);
    let loaded = match &a.vault {
        Some(v) => v.load(id),
        None => return,
    };
    match loaded {
        Ok(mut s) => {
            // (from before the pages: a chat whose box was left on Picture or Speech)
            if s.messages.iter().any(|m| m.aside.is_none()) {
                s.compose = Compose::Chat;
            }
            extensions::reset(a);
            theater::reset(a);
            if let Some(v) = &a.vault {
                v.load_sounds(&mut s);
            }
            a.session.wipe();
            a.session = s;
            a.attachments.clear();
            a.texts.clear();
            media::clear(a);
            theater::opened(a);
            show_session(a);
        }
        Err(e) => {
            banner(a, "error", &format!("Couldn't open that chat ({e:?})."));
            refresh_chats(a);
            refresh_status(a);
        }
    }
}

/// Another session is in place: show it, with its own model and agent.
fn show_session(a: &mut App) {
    a.open_thoughts.clear();
    extensions::stop_reading(a);
    a.queue.clear();
    a.queue_waits = false;
    sync_queue(a);
    a.editing = None;
    a.said.clear();
    if a.session.compose == Compose::Chat {
        choices::point_at_model(a);
    }
    choices::sync_agents(a);
    sync_thinking(a);
    rebuild_rows(a);
    refresh_chats(a);
    sync_composer(a);
    talk::sync_voice(a);
    theater::sync(a);
    a.ui.global::<Bridge>().set_summary_open(false);
    banner(a, "", "");
    if a.session.search {
        ensure_search(a);
    } else {
        search_maybe_idle(a);
    }
    let b = a.ui.global::<Bridge>();
    b.set_scroll_end(b.get_scroll_end() + 1);
    refresh_status(a);
}

fn delete_chat(a: &mut App, id: &str) {
    let Some(id) = parse_id(id) else { return };
    let title = a.vault.as_ref().and_then(|v| v.list().into_iter().find(|c| c.id == id).map(|c| c.title)).unwrap_or_else(|| a.session.title());
    a.pending_delete = Some(id);
    banner(a, "delete", &format!("Delete “{title}” for good?"));
}

fn confirm_delete(a: &mut App) {
    let Some(id) = a.pending_delete.take() else { return };
    banner(a, "", "");
    if id == a.session.id {
        if busy(a) {
            cancel_turn(a);
        }
        reset_chat(a);
    }
    if let Some(v) = a.vault.as_mut() {
        let _ = v.delete(id);
    }
    seats::chats_changed(Some(id), true);
    flash(a, "Chat deleted");
    refresh_chats(a);
    refresh_status(a);
}

/// A device's saved chats while the window's are locked: they open with the password, there too.
fn stay_locked(a: &mut App, usable: bool) {
    let b = a.ui.global::<Bridge>();
    if usable || !Vault::exists_in(&vault::vault_dir()) {
        open_vault(a);
        return;
    }
    b.set_unlock_hint(if Vault::has_password(&vault::vault_dir()) { "Your saved chats are locked." } else { "Your saved chats are locked. Unlock them on the PC." }.into());
    screen(a, "unlock");
}

/// Forget the key and every chat in memory until the passphrase is typed again.
fn lock(a: &mut App) {
    if a.seat == seats::WINDOW {
        // (the devices' copies of the key go too)
        let _ = slint::invoke_from_event_loop(seats::close_all);
    }
    cancel_turn(a);
    save_current(a);
    a.session.wipe();
    a.session = Session::new(Mode::Saved);
    pages::wipe_others(a);
    pages::wipe_fields(a);
    folders::close_sheet(a);
    a.folders_shown.clear();
    a.attachments.clear();
    a.texts.clear();
    media::clear(a);
    a.open_thoughts.clear();
    rebuild_rows(a);
    a.vault = None;
    choices::forget_locked(a);
    talk::mic_off(a);
    a.voices.designed.lock().unwrap().clear();
    refresh_chats(a);
    banner(a, "", "");
    secure::forget_clipboard();
    search_maybe_idle(a);
    if Vault::protection_in(&vault::vault_dir()) == Some(Protection::Windows) {
        // locked by hand: it opens again with the password, or a click for the Windows login
        let b = a.ui.global::<Bridge>();
        b.set_unlock_hint(format!("Type the password, or open them with your {LOGIN}.").into());
        b.set_unlock_error("".into());
        b.set_unlock_windows(true);
        screen(a, "unlock");
    } else {
        open_vault(a);
    }
    refresh_status(a);
}

/// From a temporary chat: the saved-chats window (brought to the front, or started). The temporary chat stays.
fn open_saved() {
    if !platform::focus_saved_window() {
        if let Ok(exe) = std::env::current_exe() {
            let _ = server::start_program(&exe, &[]);
        }
    }
}

fn new_temporary() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = server::start_program(&exe, &["--temporary"]);
    }
}

// ---- web search ----------------------------------------------------------------------------------------------

fn set_search(a: &mut App, on: bool) {
    a.session.search = on;
    if on {
        ensure_search(a);
    } else {
        search_maybe_idle(a);
    }
    sync_composer(a);
}

/// Get the search engine ready (starting the containers if it's the Docker one).
fn ensure_search(a: &mut App) {
    a.search_idle.stop();
    // (when the built-in engine stands in, turning Web on tries the picked one again)
    if a.search == SearchState::Starting || (a.search == SearchState::On && !search::standing_in()) {
        return;
    }
    if let Err(e) = search::check_route(&a.settings) {
        a.session.search = false;
        banner(a, "error", &e);
        sync_composer(a);
        return;
    }
    a.search = SearchState::Starting;
    a.search_used = true;
    a.search_turn += 1;
    let turn = a.search_turn;
    sync_composer(a);
    let s = a.settings.clone();
    crate::seats::spawn(move || {
        // (always through `compose up`: quick when the stack already runs as configured, and it puts a stack
        // left running with another route right)
        let r = {
            search::start(&s, &|msg| {
                if msg.is_empty() {
                    return;
                }
                let msg = msg.to_string();
                later(move |a| {
                    if a.search_turn != turn {
                        return;
                    }
                    a.ui.global::<Bridge>().set_search_status(msg.as_str().into());
                    if !busy(a) {
                        a.ui.global::<Bridge>().set_status_text(msg.into());
                    }
                });
            })
        };
        later(move |a| {
            if a.search_turn == turn {
                search_started(a, r);
            } else if a.settings.engine != s.engine {
                // (another engine was picked while this one was starting)
                search::stop_later(s.engine);
            }
        });
    });
}

/// What searches now, in a few words.
fn search_via(s: &Settings) -> String {
    match s.engine {
        Engine::Docker => format!("SearXNG in Docker · {}", s.route.label()),
        e if s.route == Route::Direct => e.label().to_string(),
        e => format!("{} · {}", e.label(), s.route.label()),
    }
}

/// The picked engine didn't answer in the middle of a chat, and the built-in one did.
fn stood_in(a: &mut App) {
    let t = format!("{} didn't answer, so built-in search was used.", a.settings.engine.label());
    a.ui.global::<Bridge>().set_search_status(t.as_str().into());
    flash(a, &t);
}

fn search_started(a: &mut App, r: Result<Option<String>, String>) {
    search::stand_in(matches!(r, Ok(Some(_))));
    trace!("search started: {}", r.as_ref().err().map(String::as_str).unwrap_or("ok"));
    match r {
        Ok(why) => {
            a.search = SearchState::On;
            let via = search_via(&a.settings);
            let status = match &why {
                Some(e) => format!("Using built-in search for now. {e}"),
                None => format!("Web search is ready ({via})."),
            };
            a.ui.global::<Bridge>().set_search_status(status.as_str().into());
            flash(a, &if why.is_some() { status } else { format!("Web search is on · {via}") });
            if !a.session.search {
                search_maybe_idle(a);
            }
        }
        Err(e) => {
            a.search = SearchState::Off;
            a.session.search = false;
            a.ui.global::<Bridge>().set_search_status(e.as_str().into());
            banner(a, "error", &format!("Web search couldn't start: {e}"));
        }
    }
    sync_composer(a);
    refresh_status(a);
}

/// No chat here needs search: stop the containers after a while (so the internet stays out unless needed).
fn search_maybe_idle(a: &mut App) {
    if a.session.search || a.search != SearchState::On {
        return;
    }
    a.search_idle.start(slint::TimerMode::SingleShot, Duration::from_secs(90), seats::seated(|| {
        app(|a| {
            if !a.session.search && a.search == SearchState::On {
                search::stop_later(a.settings.engine);
                a.search = SearchState::Off;
                let t = if a.settings.engine == Engine::Docker { "Private search is stopped (it starts again when a chat turns Web on)." } else { "" };
                a.ui.global::<Bridge>().set_search_status(t.into());
                sync_composer(a);
            }
        })
    }));
}

fn restart_search_if_on(a: &mut App) {
    if a.search != SearchState::Off {
        a.search = SearchState::Off;
        // (a start still under way no longer counts)
        a.search_turn += 1;
        if a.session.search {
            ensure_search(a);
        } else {
            search::stop_later(a.settings.engine);
        }
    }
}

fn set_engine(a: &mut App, e: Engine) {
    let before = a.settings.engine;
    if before == e {
        return;
    }
    a.settings.engine = e;
    let _ = a.settings.save();
    a.ui.global::<Bridge>().set_search_status("".into());
    sync_settings(a);
    if a.search != SearchState::Off {
        search::stop_later(before);
    }
    restart_search_if_on(a);
    sync_composer(a);
}

fn engine_note(e: Engine) -> &'static str {
    match e {
        Engine::Docker => "Your own SearXNG, which asks many search engines.\nThe most private. Needs Docker.\nPages are read inside the container.",
        Engine::Own => "A SearXNG you run on another PC or server.\nIts settings must allow JSON.\nPages are read by this app.",
        Engine::Key => "Exa, Tavily or Brave Search, with your own key.\nReliable, but searches are tied to your account there.\nPages are read by this app.",
        Engine::BuiltIn => "Nothing to install and no key.\nAsks Exa, then DuckDuckGo. They may limit how often.\nPages are read by this app.",
    }
}

fn route_note(r: Route) -> &'static str {
    match r {
        Route::Direct => "Search engines see this PC's internet address,\nor your VPN's if the whole PC uses one.\nThe fastest.",
        Route::Tor => "Search engines see a Tor address, never yours.\nSlower. Some engines refuse Tor, the others still answer.",
        Route::Vpn => "Uses your own WireGuard VPN, in a container (gluetun).\nIf the VPN drops, searches stop. Nothing goes around it.",
        Route::Proxy => "A SOCKS5 or HTTP proxy, such as your VPN provider's.\nsocks5h:// also looks up names through the proxy.\nFor a proxy on this PC with Docker, use host.docker.internal.",
    }
}

fn set_route(a: &mut App, r: Route) {
    if a.settings.route == r {
        return;
    }
    a.settings.route = r;
    let _ = a.settings.save();
    sync_settings(a);
    restart_search_if_on(a);
}

/// The one-time command that lets devices on the home network in (it needs an administrator, so the user runs it).
/// For the firewall that's here: Ubuntu's, or the one of Fedora and others.
#[cfg(unix)]
fn firewall_command() -> String {
    let port = Settings::load().remote_port;
    if linux::on_path("firewall-cmd").is_some() {
        return format!("sudo firewall-cmd --permanent --add-port={port}/tcp && sudo firewall-cmd --reload");
    }
    format!("for net in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16; do sudo ufw allow proto tcp from $net to any port {port}; done")
}

#[cfg(windows)]
fn firewall_command() -> String {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default().replace('\'', "''");
    format!("New-NetFirewallRule -DisplayName 'QwkChat on the home network' -Direction Inbound -Action Allow -Protocol TCP -LocalPort {} -RemoteAddress LocalSubnet -Profile Private -Program '{exe}'", Settings::load().remote_port)
}

fn sync_settings(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    let s = &a.settings;
    b.set_lan_on(a.lan.is_some());
    b.set_lan_https(s.lan_https);
    b.set_lan_url(a.lan.as_ref().map(|r| r.url.as_str()).unwrap_or("").into());
    b.set_lan_print(a.lan.as_ref().map(|r| r.print.as_str()).unwrap_or("").into());
    b.set_lan_firewall(firewall_command().into());
    b.set_engine_options(ModelRc::new(VecModel::from(Engine::ALL.iter().map(|e| slint::SharedString::from(e.label())).collect::<Vec<_>>())));
    b.set_engine(s.engine.label().into());
    b.set_engine_note(engine_note(s.engine).into());
    b.set_search_via(search_via(s).into());
    b.set_search_fallback(s.search_fallback);
    b.set_search_can_fall_back(!matches!(s.route, Route::Tor | Route::Vpn));
    b.set_search_key_for(search::key_service().unwrap_or("").into());
    if b.get_searxng().as_str() != s.searxng {
        b.set_searxng(s.searxng.as_str().into());
    }
    // (Tor and the VPN are containers)
    let routes = Route::ALL.iter().filter(|r| s.engine == Engine::Docker || matches!(r, Route::Direct | Route::Proxy));
    b.set_route_options(ModelRc::new(VecModel::from(routes.map(|r| slint::SharedString::from(r.label())).collect::<Vec<_>>())));
    b.set_route(s.route.label().into());
    b.set_route_note(route_note(s.route).into());
    if b.get_proxy().as_str() != s.proxy {
        b.set_proxy(s.proxy.as_str().into());
    }
    b.set_wireguard(s.wireguard.as_str().into());
    b.set_remote_own(s.remote_own_devices);
    b.set_remote_chats(s.remote_chats);
    b.set_code_mode(if s.remote_no_code { "Off" } else if s.remote_use_own_code { "My own code" } else { "New each start" }.into());
    b.set_guests(s.guests);
    if b.get_version().is_empty() {
        b.set_version(env!("CARGO_PKG_VERSION").into());
    }
    b.set_advanced(s.advanced);
    b.set_before_on(s.before_on);
    if b.get_before().as_str() != s.before {
        b.set_before(s.before.as_str().into());
    }
    b.set_guest_max(s.guest_max.to_string().into());
    friends::sync(a);
    b.set_preload(s.preload);
    b.set_preload_secs(s.preload_secs.to_string().into());
    b.set_app_icon(s.icon.as_str().into());
    b.set_has_spare(a.vault.as_ref().is_some_and(|v| v.spare));
    b.set_can_spare(a.vault.as_ref().is_some_and(|v| v.protection == Protection::Windows));
    b.set_has_password(vault::Vault::has_password(&vault::vault_dir()));
    b.set_own_code_set(remote::Secret::fixed(&s.remote_own_code).is_some());
    b.set_own_code_weak(s.remote_own_code_weak && remote::Secret::fixed(&s.remote_own_code).is_some());
    b.set_remote_https(s.remote_https);
    b.set_remote_on(a.remote.is_some());
    match &a.remote {
        Some(r) => {
            b.set_remote_url(r.url.as_str().into());
        }
        None => {
            b.set_remote_url("".into());
        }
    }
    b.set_remote_code(a.remote.as_ref().or(a.lan.as_ref()).and_then(|r| r.code()).map(|c| spaced(&c)).unwrap_or_default().into());
    b.set_protection_text(match &a.vault {
        Some(v) if !v.protection.encrypts() => "Saved chats are plain files on this PC, not encrypted. Any program you run, and anyone who copies them, can read them. Folders with a password are encrypted all the same.".into(),
        Some(v) if v.spare => "Saved chats are encrypted.".into(),
        Some(v) => format!("Saved chats are {}.", v.protection.describe()).into(),
        None => "".into(),
    });
}

// ---- remote access -------------------------------------------------------------------------------------------

fn set_remote(a: &mut App, on: bool) {
    let b = a.ui.global::<Bridge>();
    b.set_remote_error("".into());
    if !on {
        if let Some(r) = a.remote.take() {
            r.stop();
        }
        nobody_watches(a);
        sync_guests(a);
        a.settings.remote = false;
        let _ = a.settings.save();
        sync_settings(a);
        return;
    }
    if a.remote.is_some() {
        return;
    }
    let started = remote::tailnet().and_then(|net| {
        let cmd = remote_door();
        remote::Remote::start(net, a.settings.remote_port, a.settings.remote_own_devices, a.settings.remote_https, shared_secret(a), a.guests.clone(), cmd)
    });
    match started {
        Ok(r) => {
            // test builds only: the pairing code, so a script can pair (never in a normal build)
            #[cfg(feature = "trace")]
            trace!("remote on, code {}", r.code().unwrap_or_else(|| "(own)".into()));
            a.remote = Some(r);
            a.settings.remote = true;
            let _ = a.settings.save();
            sync_guests(a);
        }
        Err(e) => {
            b.set_remote_error(e.into());
        }
    }
    sync_settings(a);
}

/// What the remote page asks goes to the seat of the device that asked, on the window's thread.
fn remote_door() -> Box<dyn Fn(u32, remote::Command) + Send + Sync> {
    use remote::Command as C;
    Box::new(|seat, c| {
        let _ = slint::invoke_from_event_loop(move || match c {
            C::Sit(d, tx) => {
                seats::sit(&d);
                let _ = tx.send(());
            }
            // (another chat or page, while this one is busy: it goes on by itself)
            C::New => {
                let mut folder = 0;
                seats::within(seat, || app(|a| folder = if a.mode == Mode::Saved { a.session.folder } else { 0 }));
                let s = seats::step_aside(seat);
                seats::within(s, || {
                    app(|a| {
                        remote_command(a, C::New);
                        // (beside one that's still being answered, too, it starts in the same folder)
                        if s != seat && folder != 0 && a.session.folder != folder {
                            folders::stay_in(a, folder);
                            a.remote_dirty = true;
                        }
                    })
                });
            }
            C::Compose(p) => {
                if !seats::go_to_page(seat, &p) {
                    let s = seats::step_aside(seat);
                    seats::within(s, || app(|a| remote_command(a, C::Compose(p))));
                }
            }
            C::Own(ask, safe, tx) => phone::answer(seat, ask, safe, tx),
            c => seats::within(seat, || {
                app(|a| {
                    remote_command(a, c);
                    if a.remote_dirty {
                        publish_remote(a);
                    }
                })
            }),
        });
    })
}

/// Keep the copy of this seat's chat that its device sees up to date.
fn watch_remote(a: &mut App) {
    a.remote_dirty = true;
    a.remote_pics_dirty = true;
    publish_remote(a);
    a.remote_timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), seats::seated(|| {
        app(|a| {
            if a.remote_dirty {
                publish_remote(a);
            }
        })
    }));
}

/// (the window's: how many visitors there are)
fn count_guests(a: &mut App) {
    let n = a.guests.count() as i32;
    let b = a.ui.global::<Bridge>();
    if b.get_guest_count() != n {
        b.set_guest_count(n);
    }
}

/// Neither way in is open anymore: guests and the devices' seats go.
fn nobody_watches(a: &mut App) {
    if a.remote.is_none() && a.lan.is_none() {
        if !a.friends.is_open() {
            a.guests.close();
        }
        let _ = slint::invoke_from_event_loop(seats::close_all);
    }
}

/// The page on the home network's address, for devices without Tailscale.
fn set_lan(a: &mut App, on: bool) {
    let b = a.ui.global::<Bridge>();
    b.set_lan_error("".into());
    if on && a.lan.is_none() {
        let cmd = remote_door();
        match remote::Remote::start_lan(a.settings.remote_port, a.settings.lan_https, shared_secret(a), a.guests.clone(), cmd) {
            Ok(r) => {
                #[cfg(feature = "trace")]
                trace!("lan on, code {}", r.code().unwrap_or_else(|| "(own)".into()));
                a.lan = Some(r);
                sync_guests(a);
            }
            Err(e) => b.set_lan_error(e.into()),
        }
    } else if !on {
        if let Some(r) = a.lan.take() {
            r.stop();
        }
        nobody_watches(a);
        sync_guests(a);
    }
    a.settings.lan = a.lan.is_some() || (on && a.settings.lan);
    let _ = a.settings.save();
    sync_settings(a);
}

/// Both ways in take the same code: the one that's open already has it.
fn shared_secret(a: &App) -> remote::Secret {
    a.remote.as_ref().or(a.lan.as_ref()).map(|r| r.secret()).unwrap_or_else(|| pairing_secret(&a.settings))
}

/// "123456" → "123 456", as the code is shown.
fn spaced(code: &str) -> String {
    if code.len() == 6 { format!("{} {}", &code[..3], &code[3..]) } else { code.to_string() }
}

/// The user's own code when chosen and set, else a new random one.
fn pairing_secret(s: &Settings) -> remote::Secret {
    if s.remote_no_code {
        return remote::Secret::Off;
    }
    match remote::Secret::fixed(&s.remote_own_code) {
        Some(own) if s.remote_use_own_code => own,
        _ => remote::Secret::Random(remote::new_code()),
    }
}

/// After the code choice changed: if remote access runs and the kind of code changed, use the new one (devices
/// pair again).
fn apply_pairing(a: &mut App) {
    let Some(r) = a.remote.as_ref().or(a.lan.as_ref()) else { return };
    let want = pairing_secret(&a.settings);
    if std::mem::discriminant(&want) == std::mem::discriminant(&r.secret()) {
        return;
    }
    let off = matches!(want, remote::Secret::Off);
    new_secret(a, want);
    flash(a, if off { "The pairing code is off" } else { "Pairing code changed: devices pair again with the new one" });
}

fn new_secret(a: &App, s: remote::Secret) {
    for r in a.remote.iter().chain(a.lan.iter()) {
        r.set_secret(s.clone());
    }
}

/// Save the user's own pairing code (as a hash). True when saved.
fn set_guests(a: &mut App, on: bool) {
    a.settings.guests = on;
    if !on {
        friends::set_on(a, false);
    }
    if on && a.settings.guest_models.is_empty() && a.settings.guest_agents.is_empty() {
        // something to start with: this chat's model
        a.settings.guest_models.push(a.endpoint.preset.clone());
    }
    let _ = a.settings.save();
    sync_guests(a);
    // with the code off, everyone so far was let in as the owner: they come in again, as guests
    if on && a.settings.remote_no_code {
        new_secret(a, remote::Secret::Off);
    }
    sync_settings(a);
}

/// What guests may do now, and the lists Settings shows for it.
fn sync_guests(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    let check = |id: &str, name: &str, note: &str, on: bool| CheckItem { id: id.into(), name: name.into(), note: note.into(), on };
    let texts: Vec<(String, String)> = a.models.iter().filter(|m| m.kind == "text").map(|m| (m.id.clone(), m.name.clone())).collect();
    let mut models: Vec<CheckItem> = texts.iter().map(|(id, n)| check(id, n, "", a.settings.guest_models.contains(id))).collect();
    for id in a.settings.guest_models.iter().filter(|id| !texts.iter().any(|t| t.0 == **id)) {
        models.push(check(id, id, "not in QwkTray now", true));
    }
    // (only plain ones: an encrypted agent is never offered)
    let agents: Vec<agents::Agent> = a.agents.list.iter().filter(|g| !g.vault && g.folder == 0 && !g.sub && !g.is_default()).cloned().collect();
    let name_of = |id: &str| texts.iter().find(|t| t.0 == id).map(|t| t.1.clone()).unwrap_or_else(|| id.to_string());
    b.set_guest_models(ModelRc::new(VecModel::from(models)));
    b.set_guest_agents(ModelRc::new(VecModel::from(agents.iter().map(|g| check(&g.id, &g.name, &if g.model.is_empty() { "any allowed model".to_string() } else { format!("always {}", name_of(&g.model)) }, a.settings.guest_agents.contains(&g.id))).collect::<Vec<_>>())));
    let on = a.settings.guests && (a.remote.is_some() || a.lan.is_some() || a.friends.is_open()) && !a.closing;
    let mut r = guests::Rules { on, max: a.settings.guest_max as usize, color: a.settings.color.clone(), ..Default::default() };
    if on {
        r.models = a.settings.guest_models.iter().filter_map(|id| texts.iter().find(|t| t.0 == *id).cloned()).collect();
        r.agents = vec![guests::no_agent()];
        let offer = tools::Offer { small: a.settings.ext.small_tools, ..Default::default() };
        let plain = agents::Agent::new("");
        let allowed: Vec<&agents::Agent> = agents.iter().filter(|g| a.settings.guest_agents.contains(&g.id)).collect();
        for g in std::iter::once(&plain).chain(allowed) {
            let own = std::ptr::eq(g, &plain);
            let id = if own { String::new() } else { g.id.clone() };
            if !own {
                r.agents.push((id.clone(), g.name.clone(), g.model.clone()));
            }
            let models: Vec<String> = if g.model.is_empty() { r.models.iter().map(|m| m.0.clone()).collect() } else { vec![g.model.clone()] };
            for m in models {
                choices::fetch_details(a, &m);
                if let Some(mut ask) = choices::ask_for(a, g, &m) {
                    ask.offer = offer;
                    r.asks.insert((id.clone(), m), ask);
                }
            }
        }
    }
    a.guests.set_rules(r);
}

/// Settings › Security: a password that opens the chats too (two empty boxes: take it away).
fn set_spare(a: &mut App, p1: &str, p2: &str) {
    let b = a.ui.global::<Bridge>();
    let off = p1.is_empty() && p2.is_empty();
    let err = if off { "" } else if p1.chars().count() < 8 { "Use at least 8 characters." } else if p1 != p2 { "The two passwords don't match." } else { "" };
    b.set_spare_error(err.into());
    if !err.is_empty() {
        return;
    }
    let Some(mut v) = a.vault.take() else { return };
    let pass = SecureText::from_str(p1);
    // (hashing it takes a moment)
    let r = v.set_spare(if off { None } else { Some(pass.as_str()) });
    a.vault = Some(v);
    match r {
        Ok(()) => {
            b.set_can_lock(!off);
            b.set_spare_done(b.get_spare_done() + 1);
            flash(a, &if off { format!("The password is gone: only your {LOGIN} opens the chats") } else { format!("Your {LOGIN} or the password now opens the chats") });
        }
        Err(e) => b.set_spare_error(e.to_string().into()),
    }
    sync_settings(a);
}

/// The unlock page's "Open with Windows".
fn unlock_windows(a: &mut App) {
    match Vault::unlock(&vault::vault_dir(), None) {
        Ok(v) => opened(a, v),
        Err(e) => a.ui.global::<Bridge>().set_unlock_error(e.to_string().into()),
    }
}

fn set_own_code(a: &mut App, code: &str) -> bool {
    let b = a.ui.global::<Bridge>();
    match remote::store_fixed(code) {
        Ok(stored) => {
            b.set_own_code_error("".into());
            a.settings.remote_own_code = stored;
            a.settings.remote_own_code_weak = remote::weak_code(code).is_some();
            a.settings.remote_use_own_code = true;
            a.settings.remote_no_code = false;
            let _ = a.settings.save();
            if a.remote.is_some() || a.lan.is_some() {
                new_secret(a, pairing_secret(&a.settings));
                flash(a, "Own pairing code saved: devices pair again with it");
            } else {
                flash(a, "Own pairing code saved");
            }
            sync_settings(a);
            true
        }
        Err(e) => {
            b.set_own_code_error(e.into());
            false
        }
    }
}

fn remote_command(a: &mut App, c: remote::Command) {
    use remote::Command;
    if a.closing {
        return;
    }
    let on_chat = a.ui.global::<Bridge>().get_screen().as_str() == "chat";
    match c {
        Command::WrongCodes { secs, new_code } => {
            let fresh = new_code.is_some();
            if let Some(c) = new_code {
                a.ui.global::<Bridge>().set_remote_code(spaced(&c).into());
                // (the other way in keeps its pairings, and takes the new code too)
                for r in a.remote.iter().chain(a.lan.iter()) {
                    r.adopt_code(&c);
                }
            }
            let wait = if secs >= 120 { format!("{} min", secs / 60) } else { format!("{secs} s") };
            banner(a, "error", &format!("Five wrong pairing codes were typed on the remote page, so pairing is locked for {wait}{}.", if fresh { " and the code was changed (Settings shows the new one)" } else { "" }));
        }
        _ if !on_chat => {}
        Command::Send(text, replace) => {
            if let Some(i) = replace.filter(|i| !busy(a) && a.session.messages.get(*i).is_some_and(|m| m.role == Role::User)) {
                a.editing = Some(i);
            }
            send(a, &text);
            // (the page showed it already: it hears either way what became of it)
            a.remote_dirty = true;
        }
        Command::New => {
            if busy(a) || a.session.messages.is_empty() {
            } else if a.mode == Mode::Saved {
                new_chat(a);
            } else {
                clear(a, false);
            }
        }
        Command::Again(i) => answer_again(a, i),
        // (only what the page lists)
        Command::Model(id) => {
            if a.ui.global::<Bridge>().get_model_items().iter().any(|m| m.id == id.as_str()) {
                choices::pick_model(a, &id);
            }
        }
        Command::Agent(id) => {
            if remote_agents(a).iter().any(|g| g.0 == id) {
                choices::pick_agent(a, &id);
            }
        }
        Command::Voice(id) => {
            if !a.voices.sealed(&id) && a.ui.global::<Bridge>().get_chat_voice_items().iter().any(|v| v.id == id.as_str()) {
                talk::set_chat_voice(a, &id);
            }
        }
        Command::Listen(Some(i)) => extensions::toggle_reading(a, i),
        Command::Listen(None) => {
            extensions::stop_reading(a);
        }
        Command::Heard(turn) => a.hub.heard(turn),
        Command::Talk(on) => talk::set_talk(a, on),
        Command::Aloud(on) => {
            a.aloud = on;
            if !on && !a.session.talk {
                extensions::stop_reading(a);
            }
            a.remote_dirty = true;
        }
        Command::Hear(sound, tx) => match clip::playable(sound) {
            Ok(wav) => hearing::once(a, clip::mono(&wav, sound::MIC_RATE), move |_, r| {
                let _ = tx.send(r);
            }),
            Err(e) => {
                let _ = tx.send(Err(e));
            }
        },
        Command::Compose(c) => pages::go(a, Compose::from_key(&c)),
        Command::Create(on) => extensions::set_create(a, on),
        Command::KnowsVoice(on) => extensions::set_knows_voice(a, on),
        Command::Allow(ask, yes) => addons::phone_answer(a, ask, yes),
        Command::Queue(what, id) => match what.as_str() {
            "now" => queue_now(a, id),
            "edit" => queue_drop(a, id, true),
            _ => queue_drop(a, id, false),
        },
        Command::Stop => {
            // (a reply being read for the phone stops with it)
            extensions::stop_reading(a);
            stop(a);
        }
        // (these never get here: see `remote_door`)
        Command::Own(..) | Command::Sit(..) => {}
        Command::Compact => {
            compact(a, "");
        }
        Command::Thinking(t) => set_thinking(a, &t),
        Command::Search(on) => set_search(a, on),
        Command::Switch(key, on) => {
            // only a switch this chat's model has (the page lists them)
            if a.ui.global::<Bridge>().get_chat_switches().iter().any(|s| s.key == key.as_str()) {
                choices::set_chat_switch(a, &key, on);
            }
        }
        Command::RemoveClip(i) => media::remove(a, i),
        Command::Attach(bytes, kind, name) if kind.starts_with("audio/") || kind.starts_with("video/") => {
            if a.session.compose == Compose::Chat {
                media::add(a, audio::Src::Bytes(bytes, kind), name);
            }
        }
        Command::Attach(bytes, ..) => {
            if can_attach(a) {
                crate::seats::spawn(move || {
                    let r = attach::from_bytes(bytes.as_bytes());
                    drop(bytes);
                    later(move |a| add_pictures(a, vec![r]));
                });
            }
        }
        Command::Change(i, k) => {
            if !busy(a) {
                extensions::change_picture(a, i, k);
            }
        }
        Command::RemoveAttachment(i) => {
            if i < a.attachments.len() {
                a.attachments.remove(i);
                sync_composer(a);
            }
        }
    }
}

/// The agents the remote page may offer: never the names of ones that are kept encrypted, except this chat's own.
fn remote_agents(a: &App) -> Vec<(String, String)> {
    let current = a.agents.for_chat(&a.session.agent).id.clone();
    a.agents.usable(a.session.folder).filter(|g| (!g.vault && g.folder == 0) || g.id == current).map(|g| (g.id.clone(), g.name.clone())).collect()
}

/// A name for a picture or sound that stays the same while its content does, so the page fetches it once.
fn media_id(b: &SecureBuf) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let b = b.as_bytes();
    b.len().hash(&mut h);
    // (a few thousand bytes from all over it: this runs at every update)
    for c in b.chunks((b.len() / 64).max(64)) {
        c[..c.len().min(64)].hash(&mut h);
    }
    format!("{:016x}", h.finish())
}

/// The open chat as JSON for the remote page (written into locked memory), and its pictures when they changed.
fn publish_remote(a: &mut App) {
    use serde_json::json;
    a.remote_dirty = false;
    if a.seat == seats::WINDOW {
        return;
    }
    let on_chat = a.ui.global::<Bridge>().get_screen().as_str() == "chat";
    if !on_chat {
        // locked or being set up: all the page can do is unlock it
        let b = a.ui.global::<Bridge>();
        let v = json!({"locked": true, "hint": b.get_unlock_hint().as_str(), "error": b.get_unlock_error().as_str(), "working": b.get_working(), "colors": look::page_colors(&a.settings.color)});
        let mut out = SecureBuf::with_capacity(1024);
        let _ = serde_json::to_writer(&mut out, &v);
        a.hub.publish("", out, &[], Some(Vec::new()));
        return;
    }
    let pics_changed = std::mem::take(&mut a.remote_pics_dirty);
    a.html_cache.resize(a.session.messages.len(), None);
    let mut pics: Vec<remote::Media> = Vec::new();
    let mut add = |mime: &'static str, data: &SecureBuf| {
        let id = media_id(data);
        if pics_changed && pics.iter().all(|p| p.0 != id) {
            pics.push((id.clone(), mime, data.clone()));
        }
        id
    };
    let mut rows = Vec::with_capacity(a.session.messages.len());
    for (i, m) in a.session.messages.iter().enumerate() {
        let streaming = row_streaming(a, i);
        // (a reply's own reading stays here: the page has no use for it, and copies would add up)
        let clip = m.clip.as_ref().filter(|_| !streaming && !m.is_reading()).map(|c| json!({"id": add("audio/wav", &c.wav), "label": c.label()}));
        let images: Vec<String> = m.images.iter().map(|p| add(p.mime, &p.data)).collect();
        let row = match m.role {
            _ if subagents::is_one(m) || m.tool_name == tools::RUN || (m.made.is_some() && (m.aside.as_deref() == Some("Output") || addons::is_tool(&m.tool_name) || files::may_wait(&m.tool_name))) => {
                let v = ui::view(m, false, streaming);
                json!({"role": "sub", "label": v.search.as_str(), "task": v.text.as_str(), "code": !subagents::is_one(m), "change": addons::is_tool(&m.tool_name) || files::is_tool(&m.tool_name), "undo": m.undo.is_some() && !streaming, "ask": addons::phone_ask(a, i), "ask_title": a.ui.global::<Bridge>().get_run_ask_title().as_str(), "thinking": m.reasoning.as_str().trim(), "html": markdown::to_html(m.content.as_str()), "streaming": streaming, "note": m.note.clone().unwrap_or_default()})
            }
            Role::User => json!({"role": "user", "text": m.content.as_str(), "images": images, "files": m.files.iter().map(|x| json!({"name": x.name, "label": x.label()})).collect::<Vec<_>>(), "media": m.media.iter().map(|x| json!({
                "name": x.title(), "label": x.label(), "video": !x.frames.is_empty(), "sound": x.sound.as_ref().map(|w| add("audio/wav", w)),
                "pics": (0..x.frames.len().min(6)).map(|k| { let p = &x.frames[k * x.frames.len() / x.frames.len().min(6)].picture; add(p.mime, &p.data) }).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(), "aside": m.aside.clone().unwrap_or_default()}),
            Role::Tool if m.made.is_some() || m.tool_name == tools::IMAGE || m.tool_name == tools::SPEECH => {
                let done = !m.images.is_empty() || m.clip.is_some() || streaming;
                json!({"role": "assistant", "images": images, "note": if done { "" } else { m.content.as_str() }})
            }
            Role::Tool => json!({"role": "tool", "text": if m.links.is_empty() { ui::tool_text(m) } else { String::new() }, "links": m.links.iter().map(|l| json!({"title": l.title, "url": l.url})).collect::<Vec<_>>()}),
            _ => {
                let html = match &a.html_cache[i] {
                    Some(h) => h.clone(),
                    None => {
                        let h = markdown::to_html(m.content.as_str());
                        a.html_cache[i] = Some(h.clone());
                        h
                    }
                };
                json!({
                    "role": "assistant",
                    "images": images,
                    "aside": m.aside.clone().unwrap_or_default(),
                    "html": html,
                    "speaker": m.speaker.as_ref().map(|s| s.1.as_str()).unwrap_or(""),
                    "thinking": m.reasoning.as_str().trim(),
                    "thinking_label": ui::thinking_label(m, streaming),
                    "search": if m.tool_calls.is_empty() { serde_json::Value::Null } else { json!(m.call_label(streaming)) },
                    "streaming": streaming,
                    "note": m.note.clone().unwrap_or_default(),
                    "stats": m.stats.clone().unwrap_or_default(),
                })
            }
        };
        let mut row = row;
        if let Some(c) = clip {
            row["clip"] = c;
        }
        if streaming && m.made.as_ref().is_some_and(|c| c.as_str().starts_with("/image")) {
            row["drawing"] = json!(true);
            row["streaming"] = json!(true);
        }
        if i < a.session.context_start() {
            row["faded"] = json!(true);
        }
        if let Some(c) = a.session.compaction_after(i) {
            row["compacted"] = json!(c.summary.as_str());
        }
        rows.push(row);
    }
    let attachments: Vec<String> = a.attachments.iter().map(|p| add(p.mime, &p.data)).collect();
    let b = a.ui.global::<Bridge>();
    let dialect = a.endpoint.kind.dialect();
    let chat_id = format!("{:x}", vault::mark(&format!("{:?}{:?}", a.session.id, a.session.compose)));
    let v = json!({
        "mode": if a.mode == Mode::Saved { "Saved" } else { "Temporary" },
        "title": if a.mode == Mode::Saved { a.session.title() } else { String::new() },
        "status": b.get_status_text().as_str(),
        "streaming": busy(a),
        "summary": a.session.compactions.iter().rev().find(|c| c.at == 0).map(|c| c.summary.as_str()).unwrap_or(""),
        "compacting": b.get_compacting(),
        "context_used": b.get_context_used().as_str(),
        "context_text": b.get_context_text().as_str(),
        "level": b.get_context_level(),
        "context_max": b.get_context_max().as_str(),
        "context_left": b.get_context_left().as_str(),
        "context_how": b.get_context_how().as_str(),
        "can_compact": b.get_can_compact(),
        "attachments": attachments,
        "clips": b.get_media().iter().map(|c| json!({"name": c.name.as_str(), "label": c.label.as_str(), "video": c.video, "working": c.working})).collect::<Vec<_>>(),
        "takes_sound": a.session.compose == Compose::Chat && media::takes(a).1,
        "takes_video": a.session.compose == Compose::Chat && media::video_on(a),
        "hears_itself": hearing::direct(a) && a.session.compose == Compose::Chat && !a.stage.is_on() && choices::hears(a) != Some(false),
        "can_attach": can_attach(a),
        "can_change": extensions::can_change(a),
        "thinking": a.session.thinking.effort.label(),
        "thinking_options": Effort::ALL.into_iter().filter(|e| e.supported(dialect)).map(|e| e.label()).collect::<Vec<_>>(),
        "search": a.session.search,
        "create": a.session.create,
        "knows_voice": extensions::knows_voice(a),
        "can_create": b.get_can_create(),
        "compose": a.session.compose.key(),
        "compose_options": b.get_compose_options().iter().map(|o| o.to_string()).collect::<Vec<_>>(),
        "switches": b.get_chat_switches().iter().map(|s| json!({"key": s.key.as_str(), "label": s.label.as_str(), "help": s.help.as_str(), "on": s.on})).collect::<Vec<_>>(),
        // (tells one chat from another, and nothing else)
        "chat_id": chat_id,
        "colors": look::page_colors(&a.settings.color),
        "icon": a.settings.icon,
        "model": b.get_model_id().as_str(),
        "model_name": choices::model_label(a),
        "models": b.get_model_items().iter().map(|p| json!({"id": p.id.as_str(), "name": p.name.as_str(), "note": p.note.as_str()})).collect::<Vec<_>>(),
        "agent": a.agents.for_chat(&a.session.agent).id,
        "agent_name": b.get_agent_name().as_str(),
        "agents": remote_agents(a).iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
        "voice": a.session.voice,
        // (an encrypted voice isn't named there, like an encrypted agent, unless the chat has it already)
        "voices": b.get_chat_voice_items().iter().filter(|p| !a.voices.sealed(&p.id) || p.id == a.session.voice.as_str()).map(|p| json!({"id": p.id.as_str(), "name": p.name.as_str()})).collect::<Vec<_>>(),
        "can_speak": extensions::can_speak(a),
        "can_hear": b.get_can_mic(),
        "aloud": a.aloud,
        "talk": a.session.talk,
        // the reply being read here: which, whether it's still being made, and its sound so far, in parts
        "reading": b.get_reading_index(),
        "say": a.hub.saying(),
        "banner": if matches!(b.get_banner().as_str(), "" | "delete") { String::new() } else { b.get_banner_text().to_string() },
        "folder_id": if a.session.folder == 0 { String::new() } else { format!("{:016x}", a.session.folder) },
        "folder": a.vault.as_ref().and_then(|v| v.folder(a.session.folder)).map(|f| f.name.as_str()).unwrap_or(""),
        "queue": a.queue.iter().map(|q| json!({"id": q.id, "text": q.text.as_str(), "more": q.images.len() + q.media.len() + q.texts.len()})).collect::<Vec<_>>(),
        "queue_waits": a.queue_waits,
        "run_ask": b.get_run_ask(),
        "preview": if b.get_has_preview() { a.preview_no } else { 0 },
        "attach_tip": b.get_attach_tip().as_str(),
        "theater": b.get_theater(),
        "apps": addons::links(a),
        "guest_count": a.guests.count(),
    });
    let mut out = SecureBuf::with_capacity(16 * 1024);
    let _ = serde_json::to_writer(&mut out, &v);
    drop(v);
    a.hub.publish(&chat_id, out, &rows, pics_changed.then_some(pics));
}

// ---- design check: render states to PNGs without a window or a server (cargo run --features snapshot -- --snapshot dir)

#[cfg(feature = "snapshot")]
mod snapshot {
    use super::*;
    use api::Role;
    use session::Message;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};
    use std::cell::Cell;
    use std::path::PathBuf;

    struct Headless {
        window: Rc<MinimalSoftwareWindow>,
        now: Rc<Cell<Duration>>,
    }
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.window.clone())
        }
        fn duration_since_start(&self) -> Duration {
            self.now.get()
        }
    }

    fn sample() -> Vec<Message> {
        let q = Message::new(Role::User, "How do I read a file line by line in Rust? Keep it short.");
        let mut r = Message::new(Role::Assistant, "## Reading lines\n\nUse a **`BufReader`** and its `lines()` iterator, *buffered* so it doesn't read byte by byte:\n\n```rust\nuse std::fs::File;\nuse std::io::{BufRead, BufReader};\n\nfn main() -> std::io::Result<()> {\n    let file = File::open(\"notes.txt\")?;\n    for line in BufReader::new(file).lines() {\n        println!(\"{}\", line?);\n    }\n    Ok(())\n}\n```\n\nThings to know:\n\n1. Each `line` is an `io::Result<String>`, so `?` passes errors up.\n2. Line endings are stripped:\n   - `\\n` and `\\r\\n` both\n   - the last line needs no newline\n3. For a small file, `read_to_string` is ~~harder~~ simpler.\n\n> Tip: see [the std docs](https://doc.rust-lang.org/std/io/trait.BufRead.html) for `read_line`.\n\n| Method | Allocates | Best for |\n|---|---|---|\n| `lines()` | per line | big files |\n| `read_to_string` | once | small files |\n\n---\n\nThat's it.");
        r.reasoning.push_str("The user wants a short answer. BufReader::lines is the standard way; mention read_to_string as the simple alternative.");
        r.think_secs = Some(4);
        r.stats = Some("71.4 tok/s · 186 tokens".into());
        let q2 = Message::new(Role::User, "And if the file isn't UTF-8?");
        let mut r2 = Message::new(Role::Assistant, "Then `lines()` returns an error for the bad line. Read bytes with `read_until(b'\\n', &mut buf)` and decode with **`String::from_utf8_lossy`** — the half-written `code");
        r2.reasoning.push_str("lines() yields InvalidData on non-UTF-8 input.");
        r2.think_start = Some(std::time::Instant::now() - Duration::from_secs(12));
        vec![q, r, q2, r2]
    }

    fn picture(seed: u32, w: u32, h: u32) -> Picture {
        let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([((x * 255) / w) as u8 ^ (seed as u8 * 40), ((y * 255) / h) as u8, (120 + seed * 50) as u8]));
        attach::from_image(image::DynamicImage::ImageRgb8(img)).unwrap()
    }

    /// The new screens' state for a shot (everything is reset first).
    fn extra(ui: &ChatWindow, name: &str) {
        let b = ui.global::<Bridge>();
        b.set_saved_mode(false);
        b.set_screen("chat".into());
        b.set_chats(ModelRc::default());
        b.set_chat_id("".into());
        b.set_chat_title("".into());
        b.set_attachments(ModelRc::default());
        b.set_summary("".into());
        b.set_summary_open(false);
        b.set_search(false);
        b.set_search_state("".into());
        b.set_settings_open(false);
        b.set_can_attach(true);
        b.set_can_compact(true);
        b.set_attach_tip("Attach pictures".into());
        b.set_remote_on(false);
        b.set_compacting(false);
        b.set_context_text("".into());
        b.set_context_used("".into());
        b.set_context_max("".into());
        b.set_context_level(0.0);
        b.set_lan_on(false);
        b.set_lan_https(false);
        b.set_lan_firewall("New-NetFirewallRule -DisplayName 'QwkChat on the home network' …".into());
        b.set_voices_open(false);
        b.set_zoom("auto".into());
        b.set_zoom_now("115%".into());
        b.set_vo_takes(ModelRc::default());
        b.set_vo_file("".into());
        b.set_vo_status("".into());
        b.set_vo_error("".into());
        b.set_vo_playing("".into());
        b.set_vo_busy(false);
        b.set_mic("".into());
        b.set_mic_text("".into());
        b.set_mic_level(0.0);
        b.set_talk(false);
        b.set_live_voice(true);
        b.set_has_theater(true);
        b.set_theater_on(name.contains("theater") || name.contains("extensions"));
        b.set_theater(false);
        b.set_th_running(false);
        b.set_has_preview(false);
        b.set_big_picture(Default::default());
        b.set_ed_leaving(false);
        b.set_ext_info_tool(true);
        b.set_slash_items(ModelRc::default());
        b.set_slash_valid(false);
        b.set_slash_pick(0);
        b.set_chat_dirs(ModelRc::default());
        b.set_text_files(ModelRc::default());
        b.set_perm("ask".into());
        b.set_perm_new("ask".into());
        b.set_attach_note("Pictures and text".into());
        ui.set_think_open(false);
        // models and agents, as through the gateway
        let pick = |id: &str, name: &str, note: &str| PickItem { id: id.into(), name: name.into(), note: note.into() };
        b.set_model_items(ModelRc::new(VecModel::from(vec![
            pick("", "QwkTray's current model", "now Qwen4 35B"),
            pick("qwen4-35b", "Qwen4 35B", "loaded · 256K context · 11 GB"),
            pick("llama:muse-glimmer-1.5-30b", "Muse Glimmer 1.5 30B", "64K context · 11 GB · unloads others"),
            pick("llama:gemma4-12b", "Gemma4 12B", "7.5 GB"),
        ])));
        {
            let list = |v: Vec<PickItem>| ModelRc::new(VecModel::from(v));
            b.set_model_pinned(list(vec![pick("qwen4-35b", "Qwen4 35B", "loaded · 256K context · 11 GB")]));
            b.set_model_folders(ModelRc::new(VecModel::from(vec![
                ModelFolder { name: "Small and quick".into(), current: false, items: list(vec![pick("llama:gemma4-12b", "Gemma4 12B", "7.5 GB"), pick("x1", "Ministral 8B", "5.2 GB")]) },
                ModelFolder { name: "Writing".into(), current: false, items: list(vec![pick("x2", "Muse Glimmer 1.5 30B", "64K context · 11 GB")]) },
            ])));
            b.set_model_rest(list(vec![pick("", "QwkTray's current model", "now Qwen4 35B"), pick("llama:muse-glimmer-1.5-30b", "Muse Glimmer 1.5 30B Instruct abliterated", "64K context · 11 GB · unloads others")]));
            let place = |id: &str, name: &str, pinned, folder: &str| ModelPlace { id: id.into(), name: name.into(), pinned, folder: folder.into() };
            b.set_model_places(ModelRc::new(VecModel::from(vec![place("qwen4-35b", "Qwen4 35B", true, ""), place("llama:muse-glimmer-1.5-30b", "Muse Glimmer 1.5 30B", false, ""), place("llama:gemma4-12b", "Gemma4 12B", false, "Small and quick")])));
            b.set_model_folder_items(list(vec![pick("", "No folder", ""), pick("Small and quick", "Small and quick", ""), pick("Writing", "Writing", "")]));
        }
        b.set_workflow_add(name.starts_with("workflow-add"));
        if name == "streaming-queue" {
            b.set_streaming(true);
            b.set_queue(ModelRc::new(VecModel::from(vec![QueueItem { id: "1".into(), text: "And how do I do it without loading the whole file?".into(), more: 0 }, QueueItem { id: "2".into(), text: "Compare it with this picture".into(), more: 1 }])));
        }
        b.set_settings_sub("".into());
        b.set_find_text("".into());
        b.set_advanced(false);
        b.set_unfolded(name == "settings-folds" || std::env::var_os("QWKCHAT_UNFOLD").is_some());
        if name.starts_with("workflow-add") {
            b.set_workflow_links(ModelRc::new(VecModel::from(vec![PickItem { id: "c".into(), name: "ComfyUI".into(), note: "".into() }])));
            b.set_workflow_starters(ModelRc::new(VecModel::from(vec![AddonStarter { plugin: "p".into(), n: 0, title: "Have a model make one".into(), text: "Say what you want. You approve it before it's saved".into() }])));
        }
        b.set_can_switch_models(true);
        b.set_models_note("Each chat picks its model.\nQwkTray loads it, and unloads others when there isn't room.".into());
        b.set_model_id("".into());
        b.set_default_model("".into());
        b.set_agent_items(ModelRc::new(VecModel::from(vec![
            pick("default", "Default", "every chat without an agent"),
            pick("a1", "Writing coach", "Qwen4 35B · thinking High"),
            pick("a2", "Voice buddy", "Gemma4 12B · thinking Off · in the vault"),
        ])));
        b.set_all_agents(b.get_agent_items());
        b.set_fs_agents(b.get_agent_items());
        let voices = vec![pick("", "Default (Nora)", "the agent's, or Settings'"), pick("v1", "Nora", ""), pick("v2", "Old sailor", "recording")];
        b.set_voice_picks(ModelRc::new(VecModel::from(voices.clone())));
        b.set_default_voice("v1".into());
        b.set_chat_voice_items(ModelRc::new(VecModel::from(voices)));
        b.set_ed_voice_picks(b.get_chat_voice_items());
        b.set_chat_voice("".into());
        b.set_chat_voice_name("Nora".into());
        b.set_chat_model_items(ModelRc::new(VecModel::from(vec![pick("", "Default model", ""), pick("breeze", "breeze", "4.5 GB")])));
        b.set_voices(ModelRc::new(VecModel::from(vec![
            VoiceItem { id: "v1".into(), name: "Nora".into(), about: "Warm older woman, slight rasp, unhurried".into(), length: "0:09".into(), recorded: false, ..Default::default() },
            VoiceItem { id: "v2".into(), name: "Old sailor".into(), about: "a recording".into(), length: "0:14".into(), recorded: true, ..Default::default() },
        ])));
        b.set_hearing_items(ModelRc::new(VecModel::from(vec![pick("p", "Parakeet", "whole sentences, most accurate"), pick("n", "Nemotron streaming", "words appear while you speak")])));
        b.set_hearing("p".into());
        b.set_hearing_help("Runs on the processor, only while the microphone is on; nothing you say leaves this PC. Parakeet writes a sentence when it's finished and is the most accurate. Nemotron shows the words while you speak.".into());
        b.set_hearing_server(r"C:\Tools\audio.cpp\audiocpp_server.exe".into());
        b.set_ed_places(ModelRc::new(VecModel::from(vec![pick("", "All chats", "a plain file on this PC"), pick("vault", "All chats, encrypted", "with your saved chats"), pick("w", "Only in “Work”", "encrypted with the folder's password")])));
        b.set_ed_place("".into());
        b.set_agent_id("default".into());
        b.set_agent_name("Default".into());
        b.set_chat_switches(ModelRc::default());
        b.set_settings_tab("models".into());
        b.set_ed_id("".into());
        b.set_vault_open(true);
        b.set_agents_note("".into());
        let sw = SwitchItem { key: "conversational_mode".into(), label: "Conversational mode".into(), help: "The model's own spoken-conversation mode: short, direct answers, as if talking. Good with voice.".into(), on: true };
        b.set_opt_switches(ModelRc::new(VecModel::from(vec![sw.clone()])));
        b.set_opt_model("llama:gemma4-12b".into());
        b.set_opt_temp("".into());
        b.set_opt_top_k("".into());
        b.set_profile_items(ModelRc::new(VecModel::from(vec![
            ProfileItem { id: "nemotron".into(), name: "Nemotron 3.5 Bolt".into(), note: "built in · for models named nemotron · Conversational mode".into(), on: true, builtin: true, error: "".into() },
            ProfileItem { id: "my-model".into(), name: "my-model".into(), note: "".into(), on: true, builtin: false, error: "not valid JSON: expected value at line 1 column 1".into() },
        ])));
        b.set_own_code_error("".into());
        b.set_own_code_weak(false);
        // extensions
        b.set_voice_on(false);
        b.set_reading_index(-1);
        b.set_compose("chat".into());
        b.set_compose_options(ModelRc::new(VecModel::from(["Chat", "Pictures", "Speech"].map(slint::SharedString::from).to_vec())));
        b.set_can_create(true);
        b.set_create(false);
        b.set_encrypted(!matches!(name, "empty" | "saved-plain" | "folders"));
        b.set_fs_mode("".into());
        b.set_gallery(ModelRc::default());
        b.set_clips(ModelRc::default());
        b.set_big_index(-1);
        b.set_pg_more(false);
        b.set_pg_prompt("".into());
        b.set_setup_change(false);
        b.set_ext_small_tools(true);
        b.set_ed_switches(ModelRc::new(VecModel::from(vec![EdSwitch { key: "conversational_mode".into(), label: "Conversational mode".into(), help: "The model's own spoken-conversation mode: short, direct answers, as if talking. Good with voice.".into(), value: "On".into(), options: ModelRc::new(VecModel::from(["As the model (off)", "On", "Off"].map(slint::SharedString::from).to_vec())) }])));
        b.set_ed_thinking_items(ModelRc::new(VecModel::from(vec![pick("", "Leave the chat's", ""), pick("Default", "Default", ""), pick("Off", "Off", "")])));
        b.set_ed_image_items(ModelRc::new(VecModel::from(vec![pick("", "Default (Settings › Pictures & voice)", ""), pick("comfyui", "comfyui", "8 GB")])));
        b.set_ed_image_model("comfyui".into());
        b.set_ed_voice_items(ModelRc::new(VecModel::from(vec![pick("", "Default (Settings › Pictures & voice)", ""), pick("breeze", "breeze", "4.5 GB")])));
        b.set_ed_voice_model("breeze".into());
        b.set_ed_fit_kind("swap".into());
        b.set_ed_fit("Chat: Gemma4 12B · 7.5 GB VRAM\nPictures: comfyui · 8.0 GB VRAM\nSpeech: breeze · 4.5 GB VRAM\nGemma4 12B unloads while comfyui draws, then comes back".into());
        b.set_image_count("1".into());
        b.set_ext_model_tools(false);
        b.set_ext_voice_style("".into());
        b.set_plugin_pending("".into());
        b.set_ext_images(true);
        b.set_ext_images_help("Uses comfyui through QwkTray. Type /image and what to draw.".into());
        b.set_ext_image_size("1024x1024".into());
        b.set_ext_image_sizes(ModelRc::new(VecModel::from(extensions::IMAGE_SIZES.iter().map(|(id, n)| pick(id, n, "")).collect::<Vec<_>>())));
        b.set_ext_voice(true);
        b.set_ext_voice_help("A speaker button under each reply reads it aloud with breeze, through QwkTray. The sound stays in memory; nothing is saved.".into());
        b.set_ext_voice_items(ModelRc::new(VecModel::from(vec![pick("", "QwkTray's default voice", ""), pick("breeze", "breeze", "4.5 GB"), pick("drama-3", "drama-3", "9.0 GB")])));
        b.set_ext_voice_model("".into());
        b.set_ext_auto_read(false);
        b.set_plugins_dir(r"C:\Users\you\AppData\Local\QwkChat\plugins".into());
        b.set_plugin_items(ModelRc::new(VecModel::from(vec![
            PluginItem { id: "wc".into(), name: "Word count 1.0".into(), note: "Counts words and characters · /wc".into(), runs: "Runs python -I main.py · gets only the text after its command".into(), on: true, private: false, error: "".into(), ..Default::default() },
            PluginItem { id: "notes".into(), name: "Notes".into(), note: "Keeps notes from the chat in a file · /note".into(), runs: "Runs notes.exe · gets the text after its command, and the whole chat so far".into(), on: false, private: false, error: "".into(), ..Default::default() },
            PluginItem { id: "bad".into(), name: "bad".into(), note: "".into(), runs: "".into(), on: false, private: false, error: "/compact is one of QwkChat's own commands.".into(), ..Default::default() },
        ])));
        b.set_thinking_summary("Default".into());
        b.set_thinking_cap("".into());
        ui.set_side_over(false);
        let rows = |msgs: Vec<(Message, bool)>| ModelRc::new(VecModel::from(msgs.iter().map(|(m, s)| ui::view(m, false, *s)).collect::<Vec<_>>()));
        let chats = || {
            let items = [("How do I read a file line by line in Rust?", "just now", true), ("Trip ideas for Iceland in March", "2 h ago", false), ("What is in this picture?", "yesterday", false), ("Summarise this contract clause", "3 days ago", false), ("A long title that will not fit in the sidebar at all, really", "12 days ago", false)];
            ModelRc::new(VecModel::from(items.iter().map(|(t, w, c)| ChatItem { id: "1".into(), title: (*t).into(), when: (*w).into(), current: *c, ..Default::default() }).collect::<Vec<_>>()))
        };
        match name {
            "pictures" | "pictures-light" => {
                let mut q = Message::new(Role::User, "What's the difference between these two charts?");
                q.images = vec![picture(1, 800, 500), picture(2, 400, 600)];
                let r = Message::new(Role::Assistant, "The **first** chart is wider and shifts from dark to light left to right; the **second** is a tall gradient with more blue.");
                b.set_messages(rows(vec![(q, false), (r, false)]));
                b.set_attachments(ModelRc::new(VecModel::from(vec![picture(3, 300, 300).slint_thumb(), picture(4, 640, 360).slint_thumb()])));
            }
            "search" | "searching" => {
                let q = Message::new(Role::User, "What changed in the latest Rust release?");
                let mut call = Message::new(Role::Assistant, "");
                call.reasoning.push_str("I should look this up.");
                call.think_secs = Some(2);
                call.tool_calls.push(ToolCall { id: "c1".into(), name: "web_search".into(), args: SecureText::from_str("{\"query\":\"Rust latest release notes\"}") });
                let mut res = Message::new(Role::Tool, "[1] ...");
                for (t, u) in [("Announcing Rust 1.92.0 | Rust Blog", "https://blog.rust-lang.org/"), ("Rust Changelogs", "https://releases.rs/"), ("Release notes · rust-lang/rust", "https://github.com/rust-lang/rust/releases")] {
                    res.links.push(session::Link { title: t.into(), url: u.into() });
                }
                let a = Message::new(Role::Assistant, "According to the [Rust blog](https://blog.rust-lang.org/), the latest release stabilises several APIs and improves diagnostics [1].");
                if name == "searching" {
                    b.set_messages(rows(vec![(q, false), (call, true)]));
                    b.set_search_state("on".into());
                } else {
                    b.set_messages(rows(vec![(q, false), (call, false), (res, false), (a, false)]));
                }
                b.set_search(true);
            }
            "temp-side" | "temp-side-light" => ui.set_side_over(true),
            "saved" | "saved-light" | "saved-narrow" | "saved-plain" | "delete" => {
                b.set_saved_mode(true);
                b.set_chats(chats());
                b.set_chat_id("1".into());
                b.set_chat_title("How do I read a file line by line in Rust? Keep it short.".into());
                if name == "saved-narrow" {
                    ui.set_side_over(true);
                }
                if name == "delete" {
                    b.set_banner_text("Delete “Trip ideas for Iceland in March” for good?".into());
                }
            }
            "setup" | "setup-change" | "setup-typed" => {
                b.set_saved_mode(true);
                b.set_setup_change(name != "setup");
                b.set_encrypted(name == "setup");
                b.set_screen("setup".into());
            }
            "unlock" => {
                b.set_saved_mode(true);
                b.set_screen("unlock".into());
                b.set_unlock_hint(if cfg!(windows) { "Protected by your passphrase and your Windows account." } else { "Protected by your passphrase and your keyring." }.into());
                b.set_unlock_error("That passphrase is wrong.".into());
            }
            "settings" | "settings-vpn-light" => {
                b.set_saved_mode(name == "settings");
                b.set_settings_open(true);
                b.set_route(if name == "settings" { "Tor".into() } else { "My VPN".into() });
                b.set_route_note(if name == "settings" { route_note(Route::Tor).into() } else { route_note(Route::Vpn).into() });
                b.set_search_status("Private search is running (Tor).".into());
                b.set_remote_on(name == "settings");
                b.set_remote_url("http://my-pc.example.ts.net:8765/".into());
                b.set_remote_code("418 302".into());
                b.set_remote_own(true);
                b.set_protection_text(if cfg!(windows) { "Saved chats are encrypted with your passphrase and locked to your Windows account on this PC." } else { "Saved chats are encrypted with your passphrase and locked to your keyring on this PC." }.into());
            }
            "settings-own" => {
                b.set_settings_open(true);
                b.set_remote_on(true);
                b.set_remote_url("http://my-pc.example.ts.net:8765/".into());
                b.set_remote_code("".into());
                b.set_remote_own(true);
                b.set_code_mode("My own code".into());
                b.set_own_code_set(true);
                b.set_own_code_error("Pick a code that isn't a row of the same digit or a run like 123456.".into());
                b.set_route_note(route_note(Route::Direct).into());
            }
            "compacted" | "compacted-light" | "compacting" => {
                let mut s = Session::new(Mode::Temporary);
                s.push_user("Help me plan a weekend in Porto.");
                let i = s.begin_reply();
                s.messages[i].content.push_str("Day one: **Ribeira** and the bridge. Day two: a port cellar in Gaia and the beach at Foz.");
                s.messages[i].stats = Some("70.2 tok/s · 64 tokens".into());
                if name != "compacting" {
                    s.compact("- Weekend in Porto: day one Ribeira and the bridge, day two Gaia port cellars and Foz.");
                    s.push_user("What should I eat there?");
                    let j = s.begin_reply();
                    s.messages[j].content.push_str("Try a **francesinha**, grilled sardines and pastéis de nata.");
                }
                let rows: Vec<MessageView> = (0..s.messages.len())
                    .map(|k| {
                        let mut v = ui::view(&s.messages[k], false, false);
                        v.faded = k < s.context_start();
                        if let Some(c) = s.compaction_after(k) {
                            v.compacted = c.summary.as_str().into();
                        }
                        v
                    })
                    .collect();
                b.set_messages(ModelRc::new(VecModel::from(rows)));
                if name == "compacting" {
                    b.set_compacting(true);
                    b.set_status_text("Compacting the chat into a summary… 6s".into());
                    b.set_context_text("84%".into()); b.set_context_used("27.7k".into()); b.set_context_max("33k".into());
                    b.set_context_level(0.84);
                } else {
                    b.set_context_text("3%".into()); b.set_context_used("1k".into()); b.set_context_max("33k".into());
                    b.set_context_level(0.03);
                }
            }
            n if n.starts_with("width-") => {
                b.set_saved_mode(n.ends_with("saved"));
                if n.ends_with("saved") {
                    b.set_chats(chats());
                b.set_chat_id("1".into());
                b.set_chat_title("How do I read a file line by line in Rust? Keep it short.".into());
                }
                b.set_search(true);
                b.set_thinking_summary("High · ≤4k".into());
                b.set_context_text("47%".into()); b.set_context_used("15.5k".into()); b.set_context_max("33k".into());
                b.set_context_level(0.47);
            }
            // a folder and a text file, and the permissions in the menu
            "perm-menu" | "perm-menu-all-light" => {
                ui.set_think_open(true);
                b.set_run_on(true);
                b.set_run_tool(name == "perm-menu");
                b.set_perm(if name == "perm-menu" { "auto" } else { "all" }.into());
                b.set_chat_dirs(ModelRc::new(VecModel::from(vec![pick("", "Travel notes", "C:\\Users\\you\\Documents\\Travel notes"), pick("", "website", "D:\\website")])));
                b.set_text_files(ModelRc::new(VecModel::from(vec![pick("", "packing list.md", "2 KB of text")])));
            }
            // what the model did with a folder: looked, asks to change a file, changed one
            "folder-work" | "folder-work-light" => {
                b.set_chat_dirs(ModelRc::new(VecModel::from(vec![pick("", "Travel notes", "C:\\Users\\you\\Documents\\Travel notes")])));
                b.set_run_ask(3);
                b.set_run_ask_title("Change Travel notes/packing list.md".into());
                b.set_run_ask_note("You can undo it afterwards.".into());
                let mut q = Message::new(Role::User, "Add a raincoat to the packing list, and fix the date in the plan.");
                q.files.push(files::TextFile { name: "weather.txt".into(), text: SecureText::from_str("Rain on Tuesday.") });
                let mut c = Message::new(Role::Assistant, "");
                c.tool_calls.push(ToolCall { id: "c".into(), name: tools::OPEN.into(), args: SecureText::from_str("{\"path\":\"Travel notes/packing list.md\"}") });
                let mut l = Message::new(Role::Tool, "Travel notes/packing list.md (3 lines):\n\n- socks");
                l.tool_name = tools::OPEN.into();
                let change = |text: &str, lines: &str| {
                    let mut m = Message::new(Role::Tool, text);
                    m.tool_name = tools::EDIT.into();
                    m.made = Some(SecureText::from_str(&format!("diff\n{lines}")));
                    m
                };
                let w = change("", "  - socks\n+ - raincoat\n  - camera");
                let mut d = change("Changed Travel notes/plan.md.", "- Leave on 3 May\n+ Leave on 5 May");
                d.undo = Some(files::Undo { path: "x".into(), before: None, mark: 0 });
                let v: Vec<MessageView> = [(q, false, false), (c, false, false), (l, false, false), (w, false, true), (d, true, false)].iter().map(|(m, open, on)| ui::view(m, *open, *on)).collect();
                b.set_messages(ModelRc::new(VecModel::from(v)));
            }
            "think-menu" | "think-menu-custom-light" => {
                ui.set_think_open(true);
                b.set_thinking("High".into());
                b.set_thinking_cap(if name == "think-menu" { "4000" } else { "2500" }.into());
                b.set_thinking_summary(if name == "think-menu" { "High · ≤4k" } else { "High · ≤2,500" }.into());
                if name == "think-menu" {
                    let sw = SwitchItem { key: "conversational_mode".into(), label: "Conversational mode".into(), help: "The model's own spoken-conversation mode: short, direct answers, as if talking. Good with voice.".into(), on: true };
                    b.set_chat_switches(ModelRc::new(VecModel::from(vec![sw])));
                    b.set_switch_summary("Conversational mode".into());
                }
                b.set_context_text("12%".into()); b.set_context_used("4k".into()); b.set_context_max("33k".into());
                b.set_context_level(0.12);
            }
            "settings-media" | "settings-media-light" | "voices" | "voices-light" | "voices-crop" => {
                b.set_settings_open(true);
                b.set_settings_tab("media".into());
                b.set_voices_open(name.starts_with("voices"));
                let place = |id: &str, name: &str| PickItem { id: id.into(), name: name.into(), note: "".into() };
                b.set_vo_places(ModelRc::new(VecModel::from(vec![place("", "All chats"), place("vault", "All chats, encrypted"), place("00000000000000f1", "Only in “Stories”")])));
                b.set_ext_image_workflows(ModelRc::new(VecModel::from(vec![place("", "QwkTray's default (quick)"), place("quick", "quick")])));
                b.set_ext_edit_workflows(ModelRc::new(VecModel::from(vec![place("", "Automatic (edit)"), place("edit", "edit")])));
                let mut l: Vec<VoiceItem> = b.get_voices().iter().collect();
                if let Some(v) = l.first_mut() {
                    (v.place, v.sealed) = ("vault".into(), true);
                }
                b.set_voices(ModelRc::new(VecModel::from(l)));
                if name == "voices" {
                    b.set_vo_takes(ModelRc::new(VecModel::from((0..3).map(|i| VoiceTake { id: format!("take:{i}").into(), label: format!("Take {}", i + 1).into() }).collect::<Vec<_>>())));
                    b.set_vo_status("Listen, and keep the one you like.".into());
                    b.set_vo_about("Warm older woman, slight rasp, unhurried".into());
                    b.set_vo_playing("take:1".into());
                    b.set_vo_model("d".into());
                    b.set_vo_model_items(ModelRc::new(VecModel::from(vec![PickItem { id: "b".into(), name: "breeze".into(), note: "".into() }, PickItem { id: "d".into(), name: "drama-3".into(), note: "".into() }])));
                    b.set_vo_sample("Hello, it's good to hear from you.".into());
                } else if name == "voices-crop" {
                    let mut pcm = SecureBuf::new();
                    for i in 0..24_000 * 180 {
                        let t = i as f64 / 24_000.0;
                        let v = (t * 9.0).sin().abs() * (0.4 + 0.6 * (t * 1.3).sin().abs()) * if (t % 7.0) < 5.5 { 1.0 } else { 0.03 };
                        pcm.extend(&((v * 14_000.0 * (t * 900.0).sin()) as i16).to_le_bytes());
                    }
                    let c = crop::Crop::new(pcm, 24_000, 30.0, 12.0);
                    b.set_vo_file("3:00.0 · 12.0 s picked".into());
                    b.set_crop_label("3:00.0 · 12.0 s picked".into());
                    b.set_vo_name("Harbour talk".into());
                    b.set_vo_words("The harbour was quiet that morning.".into());
                    b.set_vo_error("".into());
                    b.set_crop_all(c.secs() as f32);
                    b.set_crop_from(c.from as f32 + 14.0);
                    b.set_crop_to(c.to as f32 + 14.0);
                    b.set_crop_view(c.view.0 as f32);
                    b.set_crop_long(c.view.1 as f32);
                    b.set_crop_from_text("0:14.0".into());
                    b.set_crop_to_text("0:26.0".into());
                    b.set_crop_wave(c.draw(1100, 96));
                    b.set_vo_shown(b.get_vo_shown() + 1);
                } else {
                    b.set_vo_file("sailor.wav · 0:14".into());
                    b.set_vo_words("The harbour was quiet that morning.".into());
                    b.set_vo_error("That recording is 44 seconds long. Cut it to between 5 and 15 seconds (at most 30).".into());
                }
            }
            "settings-tools" | "settings-display-lilac" | "settings-display-papermono" | "settings-display-mid-papermono" | "settings-display-small" | "settings-security" => {
                b.set_saved_mode(true);
                b.set_settings_open(true);
                b.set_settings_tab(if name.contains("tools") { "tools" } else if name.contains("display") { "display" } else { "vault" }.into());
                b.set_route_note(route_note(Route::Direct).into());
            }
            "settings-lan" | "settings-lan-light" => {
                b.set_settings_open(true);
                b.set_settings_tab("remote".into());
                b.set_lan_on(true);
                b.set_lan_https(name == "settings-lan");
                b.set_lan_print(if name == "settings-lan" { (0..32).map(|i| format!("{:02X}", i * 7)).collect::<Vec<_>>().join(":") } else { String::new() }.into());
                b.set_lan_url(if name == "settings-lan" { "https://192.168.1.20:8765/" } else { "http://192.168.1.20:8765/" }.into());
                b.set_remote_code("418 302".into());
            }
            "talk" | "talk-light" => {
                b.set_talk(true);
                b.set_mic("hearing".into());
                b.set_mic_level(0.6);
                b.set_mic_text("And what if it rains on".into());
                b.set_voice_on(true);
                b.set_reading_index(1);
                b.set_context_text("23%".into());
                b.set_context_used("7.6k".into());
                b.set_context_max("33k".into());
                b.set_context_level(0.23);
            }
            "theater" | "theater-running-light" | "theater-cast" => {
                b.set_theater(true);
                b.set_talk(true);
                b.set_th_running(name == "theater-running-light");
                b.set_th_a("a1".into());
                b.set_th_b("a2".into());
                if name == "theater-cast" {
                    let p = |id: &str, n: &str, t: &str| PickItem { id: id.into(), name: n.into(), note: t.into() };
                    let list = |v: Vec<PickItem>| ModelRc::new(VecModel::from(v));
                    b.set_th_open(1);
                    b.set_th_tuned_b(true);
                    b.set_th_name_hint("Voice buddy".into());
                    b.set_th_name("Mara".into());
                    b.set_th_part("The keeper's sister, back after ten years. Dry, hides that she's worried.".into());
                    b.set_th_models(list(vec![p("", "As the chat", "")]));
                    b.set_th_levels(list(vec![p("", "As the chat", "")]));
                    b.set_th_voices(list(vec![p("", "As the agent (Old sailor)", ""), p("v", "Warm older woman", "")]));
                    b.set_th_voice("v".into());
                    b.set_th_voice_models(list(vec![p("", "As the chat", "")]));
                }
                b.set_th_status(if name == "theater" { "Pick two agents, set the scene if you like, and start. Turn on Talk to hear them." } else { "Voice buddy · line 3 · type to direct them at any time" }.into());
                if name != "theater" {
                    let line = |who: &str, name: &str, t: &str| {
                        let mut m = Message::new(Role::Assistant, t);
                        m.speaker = Some((who.into(), name.into()));
                        m
                    };
                    b.set_messages(rows(vec![(Message::new(Role::User, "Scene: a lighthouse kitchen, late, the radio has just died."), false), (line("a", "Writing coach", "Did you hear that? It went quiet in the middle of the forecast."), false), (line("b", "Voice buddy", "It does that. Give it a tap, and put the kettle on while you're up."), false)]));
                }
            }
            "preview" => {
                let q = Message::new(Role::User, "/image a lighthouse at dusk");
                let mut m = Message::new(Role::Assistant, "");
                m.aside = Some("Pictures".into());
                m.made = Some(SecureText::from_str("/image a lighthouse at dusk"));
                b.set_messages(rows(vec![(q, false), (m, true)]));
                b.set_preview(picture(2, 512, 512).slint_big());
                b.set_has_preview(true);
                b.set_status_text("Drawing with comfyui… step 12 of 30".into());
            }
            "big" => {
                b.set_gallery(ModelRc::new(VecModel::from((0..3).map(|i| GalleryItem { row: i, k: 0, made: true, prompt: "A lighthouse on a rocky coast at dusk, watercolour, warm light in the lantern room".into(), info: "Made with comfyui · 1216 × 832 · seed 48213".into(), ..Default::default() }).collect::<Vec<_>>())));
                b.set_big_picture(picture(2, 1216, 832).full().unwrap().to_slint());
                b.set_big_index(1);
            }
            "chat" | "chat-light" | "temp-chat" | "temp-chat-light" | "chat-papermono" | "chat-georgia-light" | "narrow" | "narrow-papermono" | "wide" | "chat-lilac" | "chat-lilac-light" => {
                b.set_context_text("23%".into()); b.set_context_used("7.6k".into()); b.set_context_max("33k".into());
                b.set_context_level(0.23);
                b.set_context_tip("About 7,400 of 32,768 tokens".into());
            }
            // (a page of the settings: page-<tab>, page-<tab>-<page inside it>, and +adv for Advanced)
            n if n.starts_with("page-") => {
                let (n, adv) = n[5..].strip_suffix("+adv").map_or((&n[5..], false), |n| (n, true));
                let (n, look) = n.strip_suffix("+find").map_or((n, false), |n| (n, true));
                let (tab, sub) = n.split_once('-').unwrap_or((n, ""));
                if look {
                    b.set_unfolded(true);
                    b.set_find_text("voice".into());
                    let l = find::matches("voice").into_iter().map(|i| PickItem { id: "".into(), name: find::SETTINGS[i].0.into(), note: "Pictures & voice".into() }).collect::<Vec<_>>();
                    b.set_found(ModelRc::new(VecModel::from(l)));
                }
                b.set_settings_tab(tab.into());
                b.set_settings_sub(sub.into());
                b.set_advanced(adv);
                b.set_ed_id("".into());
                b.set_voices_open(false);
                b.set_ext_voice(true);
                b.set_ext_images(true);
                b.set_before_on(true);
                b.set_run_on(n == "tools-code");
                let p = |id: &str, n: &str, note: &str| PickItem { id: id.into(), name: n.into(), note: note.into() };
                b.set_note_parts(ModelRc::new(VecModel::from(vec![p("model:breeze", "breeze", ""), p("model:drama-3", "drama-3", "changed"), p("talk", "Every spoken chat", "")])));
                b.set_note_part("model:drama-3".into());
                b.set_note_changed(true);
                b.set_note_text(voices::NOTES[3].2.into());
                b.set_settings_open(true);
            }
            "settings-basic" | "settings-basic-light" => {
                b.set_settings_open(true);
                b.set_route_note(route_note(Route::Direct).into());
            }
            "settings-folds" => {
                b.set_settings_open(true);
                b.set_opt_temp("0.8".into());
                b.set_opt_top_k("64".into());
                b.set_route_note(route_note(Route::Direct).into());
            }
            "settings-direct" => {
                b.set_settings_open(true);
                b.set_can_switch_models(false);
                b.set_model_items(ModelRc::new(VecModel::from(vec![PickItem { id: "".into(), name: "QwkTray's current model".into(), note: "now Qwen4 35B".into() }])));
                b.set_models_note("Using QwkTray's current model (Qwen4 35B). To switch models from here, turn on the gateway in QwkTray's settings (newer trays).".into());
                b.set_agent_items(ModelRc::new(VecModel::from(vec![PickItem { id: "default".into(), name: "Default".into(), note: "no instructions".into() }])));
                b.set_agents_note("Agents kept in the encrypted vault aren't listed here: the vault needs your passphrase. Use them from Saved chats.".into());
                b.set_route_note(route_note(Route::Direct).into());
            }
            "agent-new" => {
                b.set_settings_open(true);
                b.set_settings_tab("agents".into());
                b.set_ed_id("new".into());
                b.set_ed_default(false);
                b.set_ed_name("".into());
                b.set_ed_instructions("".into());
                b.set_ed_model("".into());
                b.set_ed_place("".into());
            }
            "select-drag" => {
                let text = "First paragraph of the answer, with **bold** words in it.\n\nSecond paragraph, a bit longer so that it wraps onto another line in the window when it is shown at this width, which it should by now.\n\n- one apple\n- two pears\n\n1. first step\n2. second step\n\n| Name | Size |\n|---|---|\n| ball | big |\n\n```python\nprint(\"hi\")\nx = 1\n```\n\nLast words here.";
                b.set_messages(rows(vec![(Message::new(Role::User, "hello there"), false), (Message::new(Role::Assistant, text), false)]));
            }
            "select-scroll" => {
                let text = (1..41).map(|i| format!("Paragraph number {i} says something short.")).collect::<Vec<_>>().join("\n\n");
                b.set_messages(rows(vec![(Message::new(Role::Assistant, &text), false)]));
            }
            "agent-editor" | "agent-editor-light" => {
                b.set_settings_open(true);
                b.set_settings_tab("agents".into());
                b.set_ed_id("a2".into());
                b.set_ed_default(false);
                b.set_ed_name("Voice buddy".into());
                b.set_ed_instructions("You're a friendly voice assistant. Keep answers to two or three sentences and ask a question back when it helps. No lists or markdown: everything you write is read aloud.".into());
                b.set_ed_model("llama:gemma4-12b".into());
                b.set_ed_thinking("Off".into());
                b.set_ed_place("w".into());
                b.set_ed_leaving(name == "agent-editor-light");
                b.set_ed_temp("0.9".into());
                b.set_ed_error("".into());
            }
            "agent-default" => {
                b.set_settings_open(true);
                b.set_settings_tab("agents".into());
                b.set_ed_id("default".into());
                b.set_ed_default(true);
                b.set_ed_instructions("".into());
                b.set_vault_open(false);
            }
            "model-menu" | "agent-menu" | "usage-menu" | "usage-menu-light" => {
                if name.starts_with("usage") {
                    b.set_context_text("23%".into()); b.set_context_used("7.6k".into()); b.set_context_max("33k".into()); b.set_context_left("25.2k".into());
                    b.set_context_level(0.23);
                    b.set_context_how("Counted at the last reply".into());
                }
                b.set_model("Gemma4 12B".into());
                b.set_model_id("llama:gemma4-12b".into());
                b.set_chat_switches(ModelRc::new(VecModel::from(vec![SwitchItem { key: "conversational_mode".into(), label: "Conversational mode".into(), help: "The model's own spoken-conversation mode: short, direct answers, as if talking.".into(), on: false }])));
                b.set_agent_id("a2".into());
                b.set_agent_name("Voice buddy".into());
            }
            "settings-agents" => {
                b.set_settings_open(true);
                b.set_settings_tab("agents".into());
            }
            "settings-extensions" | "settings-extensions-light" => {
                b.set_settings_open(true);
                b.set_settings_tab("extensions".into());
                if name == "settings-extensions" {
                    b.set_plugin_pending("notes".into());
                    b.set_plugin_pending_text(r"Turn on Notes? It runs notes.exe as you, from C:\Users\you\AppData\Local\QwkChat\plugins\notes: like any program you start, it can read your files and use the network. QwkChat sends it the text after its command, and the whole chat so far. Only turn on plugins you trust.".into());
                }
            }
            "work" | "work-light" => {
                b.set_run_on(true);
                b.set_html_on(true);
                b.set_run_ask(5);
                b.set_preload(true);
                let q = Message::new(Role::User, "How many cans are left, and can you check it?");
                let mut c = Message::new(Role::Assistant, "Let me ask for a check first.");
                c.tool_calls.push(ToolCall { id: "c".into(), name: tools::SUB.into(), args: SecureText::from_str("{\"name\":\"Checker\"}") });
                let mut s1 = Message::new(Role::Tool, "The total is **12,403** cans, as $N \\bmod 13 = 0$.");
                s1.tool_name = tools::SUB.into();
                s1.speaker = Some(("x".into(), "Checker".into()));
                s1.made = Some(SecureText::from_str("Check this count and say whether it divides by 13."));
                s1.reasoning = SecureText::from_str("Divide by 13 and look at the remainder.");
                s1.think_secs = Some(4);
                let mut s2 = Message::new(Role::User, "");
                s2.speaker = Some(("x".into(), "Writer".into()));
                s2.made = Some(SecureText::from_str("x"));
                s2.aside = Some("Subagent".into());
                let r = Message::new(Role::Assistant, "The number of cans is $1000239839392$, so $N-1$ is odd:\n\n1. **Halve it: $\\frac{N}{2}$** and keep $x_{n+1} \\le \\sqrt{2}\\,x_n$.\n2. Costs \\$5 to \\$10 stay as text.\n\n$$x = \\frac{-b \\pm \\sqrt{b^2-4ac}}{2a} \\qquad \\sum_{k=1}^{n} k = \\frac{n(n+1)}{2}$$\n\n\\[ A = \\begin{pmatrix} 1 & 2 \\\\ 3 & 4 \\end{pmatrix} \\]\n\n```python\n# count what is left\ndef left(total: int, used=0) -> int:\n    \"\"\"Never below zero.\"\"\"\n    return max(total - used, 0)\n\nprint(left(12_403, 3), 'cans')\n```\n\n```html\n<h1 class=\"big\">Cans</h1>\n```");
                let mut a1 = Message::new(Role::Tool, "");
                a1.tool_name = tools::RUN.into();
                a1.made = Some(SecureText::from_str("python\nprint(12403 % 13)"));
                let mut o = Message::new(Role::Assistant, &runner::Ran { out: "12400 cans".into(), code: Some(0), secs: 0.8, why: "" }.text());
                o.aside = Some("Output".into());
                o.made = Some(SecureText::from_str("python\nprint(1)"));
                let mut v: Vec<MessageView> = [(q, false), (c, false), (s1, true), (s2, true), (r, false), (a1, true), (o, false)].iter().map(|(m, st)| ui::view(m, false, *st && m.tool_name != tools::SUB)).collect();
                v[2].thinking_open = true;
                b.set_messages(ModelRc::new(VecModel::from(v)));
            }
            "app-ask" | "app-ask-light" => {
                b.set_run_ask(2);
                b.set_run_ask_title("Replace the ComfyUI workflow “quick”".into());
                b.set_run_ask_note("Nothing is changed until you allow it.".into());
                let q = Message::new(Role::User, "Make the quick workflow use 12 steps.");
                let mut l = Message::new(Role::Tool, "Workflow “quick”:\n{}");
                l.tool_name = "workflow_look".into();
                let mut c = Message::new(Role::Tool, "");
                c.tool_name = "workflow_change".into();
                c.made = Some(SecureText::from_str("diff\n      \"seed\": \"{{seed}}\",\n-     \"steps\": \"{{steps:25}}\",\n+     \"steps\": \"{{steps:12}}\",\n      \"cfg\": \"{{cfg:1}}\""));
                let mut d = Message::new(Role::Tool, "Saved the workflow “quick”. The one before is kept beside it as a .bak file.");
                d.tool_name = "workflow_change".into();
                d.made = c.made.clone();
                let v: Vec<MessageView> = [(&q, false), (&l, false), (&c, true), (&d, false)].iter().map(|(m, st)| ui::view(m, false, *st)).collect();
                b.set_messages(ModelRc::new(VecModel::from(v)));
            }
            "audio" => {
                b.set_voice_on(true);
                b.set_has_theater(true);
                b.set_theater_on(true);
                b.set_can_create(true);
                b.set_talk(false);
                b.set_chat_voice_name("Harbour".into());
                let p = |id: &str, n: &str, note: &str| PickItem { id: id.into(), name: n.into(), note: note.into() };
                b.set_chat_voice_items(ModelRc::new(VecModel::from(vec![p("", "Default", "Settings' voice"), p("h", "Harbour", "deep, calm older man")])));
                b.set_ext_voice_items(ModelRc::new(VecModel::from(vec![p("", "Default", ""), p("b", "breeze", ""), p("d", "drama-3", "")])));
                b.set_chat_model_items(ModelRc::new(VecModel::from(vec![p("", "Default", ""), p("b", "breeze", "5.1 GB"), p("d", "drama-3", "9 GB")])));
                ui.set_voice_open(true);
            }
            "settings-guests" | "settings-guests-light" => {
                b.set_settings_open(true);
                b.set_settings_tab("remote".into());
                b.set_lan_on(true);
                b.set_lan_url("http://192.168.1.20:8765/".into());
                b.set_guests(name == "settings-guests");
                b.set_friends_on(true);
                b.set_friends_note("Closes by itself in 7 h 52 min".into());
                b.set_friends_link("https://my-pc.example.ts.net:8443/#…".into());
                b.set_guest_count(2);
                b.set_code_mode("Off".into());
                b.set_has_password(true);
                let c = |id: &str, n: &str, note: &str, on: bool| CheckItem { id: id.into(), name: n.into(), note: note.into(), on };
                b.set_guest_models(ModelRc::new(VecModel::from(vec![c("a", "Muse Glimmer 1.5 30B", "", true), c("b", "Gemma4 12B", "", false)])));
                b.set_guest_agents(ModelRc::new(VecModel::from(vec![c("w", "Writer", "always Gemma4 12B", true)])));
            }
            "settings-apps" => {
                b.set_settings_open(true);
                b.set_settings_tab("extensions".into());
                b.set_run_on(false);
                b.set_html_on(false);
                let p = |id: &str, n: &str| PickItem { id: id.into(), name: n.into(), note: "".into() };
                b.set_addon_who(ModelRc::new(VecModel::from(vec![p("", "Nobody")])));
                b.set_plugin_items(ModelRc::new(VecModel::from(vec![PluginItem { id: "files".into(), name: "Files 1.0".into(), note: "Finds and sorts files".into(), runs: "Runs python server.py · gets only what a model writes to its tools".into(), on: true, tools: true, can_make: true, status: "Tools: Find files, Read a file, Move a file".into(), links: ModelRc::new(VecModel::from(vec![p("c", "its page")])), ..Default::default() }])));
            }
            "settings-code" => {
                b.set_settings_open(true);
                b.set_settings_tab("tools".into());
                b.set_sub_on(true);
                b.set_run_on(true);
                b.set_run_tool(true);
                b.set_perm_new("ask".into());
                b.set_html_on(true);
                b.set_run_no_image(true);
                b.set_run_state("The container image docker.io/library/python:3-slim isn't on this PC yet. Settings › Tools › Run code has a button that gets it.".into());
            }
            "settings-either" => {
                b.set_settings_open(true);
                b.set_settings_tab("vault".into());
                b.set_saved_mode(true);
                b.set_encrypted(true);
                b.set_can_spare(true);
                b.set_protection_text(format!("Saved chats are encrypted with your {LOGIN}.").into());
            }
            "settings-icons" => {
                b.set_settings_open(true);
                b.set_settings_tab("display".into());
                b.set_app_icon("orchid".into());
                b.set_app_icons(ModelRc::new(VecModel::from(crate::look::icon_items())));
            }
            "unlock-either" => {
                b.set_screen("unlock".into());
                b.set_unlock_windows(true);
                b.set_unlock_hint(format!("Type the password, or open them with your {LOGIN}.").into());
            }
            "made-tools" | "made-tools-light" => {
                b.set_create(true);
                b.set_reading_index(5);
                let call = |name: &str, args: &str| ToolCall { id: "c".into(), name: name.into(), args: SecureText::from_str(args) };
                let q = Message::new(Role::User, "Draw me a lighthouse at dusk, then say good night to it.");
                let mut c1 = Message::new(Role::Assistant, "");
                c1.tool_calls.push(call(tools::IMAGE, "{\"prompt\":\"A lighthouse on a rocky coast at dusk, watercolour, warm light in the lantern room\"}"));
                let mut t1 = Message::new(Role::Tool, "made");
                t1.tool_name = tools::IMAGE.into();
                t1.made = Some(SecureText::from_str("/image --seed 5 x"));
                t1.images.push(picture(4, 1216, 832));
                let mut c2 = Message::new(Role::Assistant, "There it is. Now the good night.");
                c2.tool_calls.push(call(tools::SPEECH, "{\"text\":\"Good night, lighthouse.\"}"));
                let mut t2 = Message::new(Role::Tool, "made");
                t2.tool_name = tools::SPEECH.into();
                t2.made = Some(SecureText::from_str("/speak x"));
                let mut wav = SecureBuf::new();
                wav.extend(b"RIFF\x2c\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x02\0\0\0\x04\0\0\0\x02\0\x10\0data\x0c\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0");
                t2.clip = Some(clip::Clip::from_wav(wav).unwrap());
                let mut t3 = Message::new(Role::Tool, "The picture couldn't be made: ComfyUI didn't start");
                t3.tool_name = tools::IMAGE.into();
                let end = Message::new(Role::Assistant, "Both done. Sleep well!");
                b.set_messages(rows(vec![(q, false), (c1, false), (t1, false), (t3, false), (c2, false), (t2, false), (end, false)]));
            }
            "page-pictures" | "page-pictures-narrow" | "page-pictures-empty" | "page-pictures-big" => {
                b.set_compose("picture".into());
                b.set_saved_mode(name != "page-pictures-narrow");
                b.set_encrypted(true);
                b.set_chats(chats());
                b.set_chat_id("1".into());
                b.set_chat_title("How do I read a file line by line in Rust? Keep it short.".into());
                b.set_image_count("2".into());
                b.set_pg_need(Need { model: "comfyui".into(), vram: "8.0 GB (50%)".into(), ram: "6 GB".into(), kind: "swap".into(), fit: "Needs swap\nUnloads Muse Glimmer 1.5 30B".into() });
                b.set_status_text("Making picture 2 of 2 with comfyui… 14s".into());
                if name != "page-pictures-empty" {
                    b.set_pg_prompt("a red bicycle by a stone wall, morning light".into());
                    b.set_pg_more(name == "page-pictures");
                    let item = |i: u32, state: &str, info: &str| GalleryItem { row: i as i32, k: 0, made: true, picture: if state.is_empty() { picture(i, 1024, if i % 2 == 0 { 1024 } else { 768 }).slint_big() } else { Default::default() }, state: state.into(), prompt: "a red bicycle by a stone wall, morning light, long shadows, film grain".into(), info: info.into() };
                    let making = name == "page-pictures";
                    let mut l = if making { vec![item(9, "making", "")] } else { vec![] };
                    l.extend((1..6).map(|i| item(i, "", "Made with comfyui · 1024 × 1024 · seed 48213.")));
                    l.push(item(7, "failed", "ComfyUI didn't start in time."));
                    b.set_gallery(ModelRc::new(VecModel::from(l)));
                    b.set_streaming(making);
                    b.set_big_index(if name == "page-pictures-big" { 1 } else { -1 });
                }
            }
            "page-speech" | "page-speech-narrow" => {
                b.set_compose("speech".into());
                b.set_pg_need(Need { model: "breeze".into(), vram: "4.5 GB (28%)".into(), ram: "".into(), kind: "ok".into(), fit: "Fits".into() });
                b.set_pg_say("Good evening. Here is what's left for today.".into());
                b.set_reading_index(5);
                let item = |row: i32, text: &str, info: &str, length: &str, making: bool| ClipItem { row, text: text.into(), info: info.into(), length: length.into(), making };
                b.set_clips(ModelRc::new(VecModel::from(vec![
                    item(7, "And one more thing before you go.", "", "", true),
                    item(5, "Good evening. Here is what's left for today: water the plants, call the dentist, and finish the report, which is a longer job than it looks and may well take the whole evening, so start with it.", "Spoken with breeze · calm, warm narrator", "0:12", false),
                    item(3, "Hello there", "Stopped.", "", false),
                ])));
                b.set_status_text("Speaking… 3s".into());
            }
            "folders" | "folders-light" | "folder-new" | "folder-unlock" | "folder-move" | "folder-edit" | "folder-typed" => {
                b.set_saved_mode(true);
                let row = |title: &str, when: &str, folder: bool, open: bool, lock: &str, inside: bool, current: bool| ChatItem { id: "1".into(), title: title.into(), when: when.into(), current, folder, open, lock: lock.into(), inside, last: inside && title.contains("clause"), folder_id: "1".into(), draft: title == "New chat" };
                b.set_chats(ModelRc::new(VecModel::from(vec![
                    row("Diary", "locked · 4 items", true, false, "locked", false, false),
                    row("Private ideas", "1 item", true, true, "open", false, false),
                    row("A title in a folder that is quite long", "2 h ago", false, false, "", true, false),
                    row("Work", "2 items", true, true, "", false, false),
                    row("New chat", "nothing sent yet", false, false, "", true, true),
                    row("How do I read a file line by line in Rust?", "just now", false, false, "", true, false),
                    row("Summarise this contract clause", "3 days ago", false, false, "", true, false),
                    row("Trip ideas for Iceland in March", "yesterday", false, false, "", false, false),
                ])));
                b.set_fs_name("Work".into());
                b.set_fs_agent("a1".into());
                b.set_fs_lock(if name == "folder-edit" { "open" } else { "" }.into());
                b.set_fs_text("How do I read a file line by line in Rust?".into());
                b.set_fs_current("w".into());
                b.set_fs_folders(ModelRc::new(VecModel::from(vec![pick("", "No folder", ""), pick("d", "Diary", "locked: unlock it first"), pick("w", "Work", "")])));
                b.set_fs_error(if name == "folder-unlock" { "That password is wrong.".into() } else { "".into() });
                b.set_fs_mode(if name == "folder-typed" { "new" } else { name.strip_prefix("folder-").unwrap_or("") }.into());
            }
            "picture-reply" | "picture-reply-light" => {
                use crate::session::Message;
                b.set_voice_on(true);
                b.set_reading_index(1);
                let img = image::RgbImage::from_fn(1024, 1024, |x, y| image::Rgb([(x / 4) as u8, (y / 4) as u8, 160]));
                let mut png = Vec::new();
                image::DynamicImage::ImageRgb8(img).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
                let pic = attach::from_bytes_as(&png, true).unwrap();
                let msgs = sample();
                let mut q = Message::new(Role::User, "/image a lighthouse at dusk, watercolour");
                q.aside = Some("Pictures".into());
                let mut r = Message::new(Role::Assistant, "*Made with ComfyUI · seed 48213.*");
                r.aside = Some("Pictures".into());
                r.made = Some(SecureText::from_str("/image a lighthouse"));
                r.images.push(pic);
                r.stats = None;
                let mut short = Message::new(Role::Assistant, "Use a `BufReader` and its `lines()` iterator; each line comes back as an `io::Result<String>`.");
                short.stats = Some("71.4 tok/s · 28 tokens".into());
                let rows = vec![ui::view(&msgs[0], false, false), ui::view(&short, false, false), ui::view(&q, false, false), ui::view(&r, false, false)];
                b.set_messages(ModelRc::new(VecModel::from(rows)));
            }
            "settings-search" | "settings-search-key" | "settings-search-own" => {
                let e = match name {
                    "settings-search" => Engine::Docker,
                    "settings-search-own" => Engine::Own,
                    _ => Engine::Key,
                };
                b.set_settings_open(true);
                b.set_settings_tab("tools".into());
                b.set_settings_sub("".into());
                b.set_engine(e.label().into());
                b.set_engine_note(engine_note(e).into());
                b.set_route_note(route_note(Route::Direct).into());
                if e != Engine::Docker {
                    b.set_route_options(ModelRc::new(VecModel::from(vec!["Direct".into(), "Proxy".into()])));
                }
                b.set_search_status("Using built-in search for now. Docker isn't running.".into());
            }
            "settings-remote" => {
                b.set_settings_open(true);
                b.set_settings_tab("remote".into());
                b.set_remote_on(true);
                b.set_remote_https(true);
                b.set_remote_url("https://my-pc.example.ts.net/qchat/".into());
                b.set_remote_code("418 302".into());
                b.set_remote_own(true);
                b.set_code_mode("My own code".into());
                b.set_own_code_set(true);
                b.set_own_code_weak(true);
                b.set_route_note(route_note(Route::Direct).into());
            }
            "long-thought" => {
                let q = Message::new(Role::User, "Plan a three-day trip.");
                let mut r = Message::new(Role::Assistant, "Here is a plan: day one in the old town, day two by the coast, day three in the hills.");
                for n in 1..=14 {
                    r.reasoning.push_str(&format!("Step {n}: weighing travel times, opening hours and how tired a person gets after a long walk on the previous day.\n"));
                }
                r.think_secs = Some(21);
                b.set_messages(ModelRc::new(VecModel::from(vec![ui::view(&q, false, false), ui::view(&r, true, false)])));
            }
            "summary" => {
                b.set_summary("- User is planning a 5-day trip to Iceland in March.\n- Budget about 2,000 EUR; prefers guesthouses.\n- Decided: Golden Circle day 2, south coast days 3-4.".into());
                b.set_summary_open(true);
                b.set_banner_text("This chat fills 83% of the model's context (54,210 of 65,536 tokens). Compact it to keep going: the messages so far become a short summary.".into());
            }
            _ => {}
        }
    }

    /// Tooltips must go away when their element is clicked, changes its tip, or disappears under the pointer.
    fn tip_check(ui: &ChatWindow, window: &Rc<MinimalSoftwareWindow>, now: &Rc<Cell<Duration>>) {
        use slint::platform::{PointerEventButton, WindowEvent};
        let b = ui.global::<Bridge>();
        let tip = ui.global::<TipState>();
        // close a header menu left open by the last shot
        let off = slint::LogicalPosition::new(700.0, 640.0);
        window.dispatch_event(WindowEvent::PointerPressed { position: off, button: PointerEventButton::Left });
        window.dispatch_event(WindowEvent::PointerReleased { position: off, button: PointerEventButton::Left });
        extra(ui, "settings");
        b.set_settings_tab("remote".into());
        b.set_remote_on(false);
        window.set_size(slint::PhysicalSize::new(1125, 1125));
        let settle = |ms: u64| {
            for _ in 0..(ms / 50).max(1) {
                now.set(now.get() + Duration::from_millis(50));
                slint::platform::update_timers_and_animations();
            }
            window.request_redraw();
            window.draw_if_needed(|_| {});
        };
        settle(100);
        let away = slint::LogicalPosition::new(450.0, 30.0);
        let to = |p: slint::LogicalPosition| window.dispatch_event(WindowEvent::PointerMoved { position: p });
        // the switch moves when remote access turns on (the sheet grows and stays centred): find it each way
        let find = |on: bool| {
            b.set_remote_on(on);
            settle(100);
            let mut at = None;
            'scan: for x in (320..400).step_by(10) {
                for y in (100..500).step_by(10) {
                    to(away);
                    settle(60);
                    let p = slint::LogicalPosition::new(x as f32, y as f32);
                    to(p);
                    settle(500);
                    if tip.get_shown() && tip.get_text().starts_with("Turn remote access") {
                        at = Some(p);
                        break 'scan;
                    }
                }
            }
            to(away);
            settle(100);
            at.expect("remote access switch")
        };
        let toggle_on = find(true);
        let toggle = find(false);
        let mut results = Vec::new();
        let mut check = |what: &str, ok: bool| results.push(format!("{} {what}", if ok { "ok  " } else { "FAIL" }));

        // the reported bug: the tip is up, the switch turns on (its tip changes and it moves away), the pointer moves
        to(toggle);
        settle(600);
        check("hovering the switch shows its tip", tip.get_shown() && tip.get_text().starts_with("Turn remote access on"));
        b.set_remote_on(true);
        settle(100);
        to(slint::LogicalPosition::new(toggle.x + 1.0, toggle.y));
        settle(100);
        if toggle_on == toggle {
            check("switch stays put with a new tip: the tip follows", !tip.get_shown() || tip.get_text().starts_with("Turn remote access off"));
        } else {
            check("switch moved away with a new tip, pointer moves: the tip goes (the reported bug)", !tip.get_shown());
        }

        // clicking
        b.set_remote_on(false);
        to(away);
        settle(100);
        to(toggle);
        settle(600);
        window.dispatch_event(WindowEvent::PointerPressed { position: toggle, button: PointerEventButton::Left });
        window.dispatch_event(WindowEvent::PointerReleased { position: toggle, button: PointerEventButton::Left });
        b.set_remote_on(true);
        settle(100);
        check("clicking hides it", !tip.get_shown());
        settle(1000);
        check("it doesn't come back without leaving", !tip.get_shown());

        // the tip follows its element's text while shown
        to(away);
        settle(100);
        to(toggle_on);
        settle(600);
        check("hovering again shows the new tip", tip.get_shown() && tip.get_text().starts_with("Turn remote access off"));
        b.set_remote_on(false);
        settle(100);
        check("a tip that changes while shown is updated", tip.get_shown() && tip.get_text().starts_with("Turn remote access on"));
        to(away);
        settle(100);
        check("leaving hides it", !tip.get_shown());

        // the element disappears under the pointer
        to(toggle);
        settle(600);
        let shown = tip.get_shown();
        b.set_settings_open(false);
        settle(100);
        check("closing the sheet under the pointer hides it", shown && !tip.get_shown());

        // last resort
        b.set_settings_open(true);
        settle(100);
        to(away);
        settle(100);
        to(toggle);
        settle(600);
        let shown = tip.get_shown();
        settle(6500);
        check("a tip hides itself after 6 s", shown && !tip.get_shown());
        // the (?) beside each sampling number says what it does
        to(away);
        b.set_settings_open(false);
        settle(100);
        b.set_unfolded(true);
        b.set_settings_tab("models".into());
        extra(ui, "settings-folds");
        b.set_settings_sub("sampling".into());
        // (without the list of models above them the numbers are in view)
        b.set_model_places(Default::default());
        settle(200);
        let starts = ["How adventurous the wo", "Drops the least likely", "Picks from this many o", "Drops words far less l", "Makes recently used wo", "Nudges it toward words", "The longest a reply ca"];
        let mut seen = [false; 7];
        for y in (100..1200).step_by(12) {
            // (a (?) is 18 wide)
            for x in (160..700).step_by(14) {
                if seen.iter().all(|s| *s) {
                    break;
                }
                to(slint::LogicalPosition::new(x as f32, y as f32));
                settle(500);
                if tip.get_shown() {
                    let t = tip.get_text();
                    if std::env::var_os("QWKCHAT_TIPS").is_some() {
                        println!("tip at {x},{y}: {}", t.lines().next().unwrap_or(""));
                    }
                    starts.iter().enumerate().filter(|(_, s)| t.starts_with(**s)).for_each(|(i, _)| seen[i] = true);
                }
            }
        }
        if let Some(i) = seen.iter().position(|s| !*s) {
            println!("not explained: {:?}, first {}", starts.iter().zip(seen).filter(|s| !s.1).map(|s| *s.0).collect::<Vec<_>>(), starts[i]);
        }
        check("every sampling number explains itself", seen.iter().all(|s| *s));
        b.set_unfolded(false);
        b.set_settings_open(false);
        for r in results {
            println!("tip check: {r}");
        }
    }

    pub fn run(dir: PathBuf) {
        let _ = std::fs::create_dir_all(&dir);
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let now = Rc::new(Cell::new(Duration::from_secs(1)));
        slint::platform::set_platform(Box::new(Headless { window: window.clone(), now: now.clone() })).unwrap();
        let scale = 1.25f32;
        window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: scale });
        let ui = ChatWindow::new().unwrap();
        crate::shapes::install(&ui);
        ui.show().unwrap();
        let b = ui.global::<Bridge>();
        b.set_model("Qwen4 35B".into());
        b.set_private_tip("This chat is kept only in this window's memory, in locked pages that stay out of the pagefile.".into());
        let msgs = sample();
        // (name, light, status, banner, streaming, messages, thoughts open, size)
        type Shot<'s> = (&'s str, bool, &'s str, &'s str, bool, usize, bool, (u32, u32));
        let shots: &[Shot] = &[
            ("empty", false, "unloaded", "", false, 0, false, (780, 820)),
            ("chat", false, "ready", "", false, 4, false, (780, 820)),
            ("chat-thoughts", false, "ready", "", false, 2, true, (780, 820)),
            ("streaming", false, "ready", "", true, 4, false, (780, 820)),
            ("down", false, "down", "", false, 0, false, (780, 820)),
            ("starting", false, "starting", "", false, 0, false, (780, 820)),
            ("busy", false, "ready", "busy", false, 0, false, (780, 820)),
            ("busy-close", false, "ready", "busy-close", false, 0, false, (780, 820)),
            ("waiting", false, "ready", "waiting", false, 0, false, (780, 820)),
            ("chat-light", true, "ready", "", false, 4, false, (780, 820)),
            ("empty-light", true, "down", "", false, 0, false, (780, 820)),
            ("narrow", false, "ready", "", false, 4, false, (460, 700)),
            ("thinking", false, "ready", "", true, 3, false, (780, 820)),
            ("link", false, "ready", "link", false, 2, false, (780, 820)),
            ("waiting-close", false, "ready", "waiting-close", false, 0, false, (780, 820)),
            ("spin-a", false, "starting", "", false, 0, false, (780, 300)),
            ("spin-b", false, "starting", "", false, 0, false, (780, 300)),
            ("think-max", false, "ready", "", false, 2, false, (780, 820)),
            ("think-llama", false, "ready", "", false, 2, false, (780, 820)),
            ("think-narrow-light", true, "ready", "", false, 2, false, (460, 700)),
            ("pictures", false, "ready", "", false, 0, false, (780, 820)),
            ("pictures-light", true, "ready", "", false, 0, false, (780, 820)),
            ("search", false, "ready", "", false, 0, false, (780, 820)),
            ("searching", false, "ready", "", true, 0, false, (780, 820)),
            ("saved", false, "ready", "", false, 4, false, (1080, 820)),
            ("saved-light", true, "ready", "", false, 4, false, (1080, 820)),
            ("temp-side", false, "ready", "", false, 2, false, (780, 700)),
            ("temp-side-light", true, "ready", "", false, 2, false, (460, 640)),
            ("saved-narrow", false, "ready", "", false, 4, false, (560, 760)),
            ("setup", false, "ready", "", false, 0, false, (780, 820)),
            ("unlock", true, "ready", "", false, 0, false, (900, 720)),
            ("settings", false, "ready", "", false, 2, false, (900, 900)),
            ("settings-vpn-light", true, "ready", "", false, 2, false, (780, 820)),
            ("summary", false, "ready", "full", false, 2, false, (780, 820)),
            ("delete", false, "ready", "delete", false, 4, false, (1080, 820)),
            ("settings-own", false, "ready", "", false, 2, false, (900, 1000)),
            ("long-thought", false, "ready", "", false, 0, false, (780, 820)),
            ("compacted", false, "ready", "", false, 0, false, (780, 820)),
            ("compacted-light", true, "ready", "", false, 0, false, (780, 820)),
            ("compacting", false, "ready", "", true, 0, false, (780, 820)),
            ("slash", false, "ready", "", false, 2, false, (780, 820)),
            ("slash-valid", false, "ready", "", false, 2, false, (780, 820)),
            ("width-440", false, "ready", "", false, 2, false, (440, 640)),
            ("width-520-light", true, "ready", "", false, 2, false, (520, 640)),
            ("width-620", false, "ready", "", false, 2, false, (620, 640)),
            ("width-700-saved", false, "ready", "", false, 2, false, (700, 640)),
            ("width-860-saved", false, "ready", "", false, 2, false, (860, 640)),
            ("think-menu", false, "ready", "", false, 2, false, (780, 820)),
            ("perm-menu", false, "ready", "", false, 2, false, (780, 820)),
            ("perm-menu-all-light", true, "ready", "", false, 2, false, (440, 520)),
            ("folder-work", false, "ready", "", false, 0, false, (780, 820)),
            ("folder-work-light", true, "ready", "", false, 0, false, (440, 900)),
            ("think-menu-custom-light", true, "ready", "", false, 2, false, (440, 700)),
            ("settings-remote", false, "ready", "", false, 2, false, (780, 1000)),
            ("settings-basic", false, "ready", "", false, 2, false, (780, 900)),
            ("page-models", false, "ready", "", false, 2, false, (860, 620)),
            ("page-models+adv", true, "ready", "", false, 2, false, (860, 620)),
            ("page-models-sampling", false, "ready", "", false, 2, false, (860, 700)),
            ("page-agents", true, "ready", "", false, 2, false, (860, 620)),
            ("page-agents+find", false, "ready", "", false, 2, false, (860, 620)),
            ("page-media", true, "ready", "", false, 2, false, (860, 700)),
            ("page-media+adv", false, "ready", "", false, 2, false, (860, 620)),
            ("page-media-low", true, "ready", "", false, 2, false, (860, 1250)),
            ("page-tools-code+adv", true, "ready", "", false, 2, false, (460, 1000)),
            ("page-tools", false, "ready", "", false, 2, false, (560, 620)),
            ("page-extensions", true, "ready", "", false, 2, false, (860, 700)),
            ("page-tools-code+adv", false, "ready", "", false, 2, false, (860, 900)),
            ("page-remote", true, "ready", "", false, 2, false, (860, 700)),
            ("page-remote-connection+adv", false, "ready", "", false, 2, false, (860, 700)),
            ("page-vault", false, "ready", "", false, 2, false, (860, 620)),
            ("page-display", true, "ready", "", false, 2, false, (860, 700)),
            ("settings-agents", false, "ready", "", false, 2, false, (780, 900)),
            ("settings-search", true, "ready", "", false, 2, false, (780, 900)),
            ("settings-search-key", false, "ready", "", false, 2, false, (780, 900)),
            ("settings-search-own", true, "ready", "", false, 2, false, (520, 900)),
            ("settings-basic-light", true, "ready", "", false, 2, false, (520, 900)),
            ("settings-folds", false, "ready", "", false, 2, false, (780, 1250)),
            ("settings-direct", false, "ready", "", false, 2, false, (780, 900)),
            ("agent-new", true, "ready", "", false, 2, false, (780, 900)),
            ("select-drag", true, "ready", "", false, 2, false, (780, 900)),
            ("select-scroll", true, "ready", "", false, 1, false, (780, 700)),
            ("theater-cast", true, "ready", "", false, 2, false, (780, 800)),
            ("agent-editor", false, "ready", "", false, 2, false, (780, 1100)),
            ("agent-editor-light", true, "ready", "", false, 2, false, (560, 1000)),
            ("settings-extensions", false, "ready", "", false, 2, false, (780, 1100)),
            ("settings-extensions-light", true, "ready", "", false, 2, false, (560, 900)),
            ("made-tools", false, "ready", "", false, 2, false, (780, 1000)),
            ("made-tools-light", true, "ready", "", false, 2, false, (440, 900)),
            ("page-pictures", false, "ready", "", false, 0, false, (1080, 760)),
            ("page-pictures-narrow", true, "ready", "", false, 0, false, (440, 760)),
            ("page-pictures-empty", true, "ready", "", false, 0, false, (900, 640)),
            ("page-pictures-big", false, "ready", "", false, 0, false, (900, 700)),
            ("page-speech", false, "ready", "", true, 0, false, (780, 700)),
            ("page-speech-narrow", true, "ready", "", false, 0, false, (440, 700)),
            ("folders", false, "ready", "", false, 2, false, (900, 640)),
            ("folders-light", true, "ready", "", false, 2, false, (900, 640)),
            ("folder-new", false, "ready", "", false, 2, false, (780, 640)),
            ("folder-edit", true, "ready", "", false, 2, false, (440, 640)),
            ("folder-typed", false, "ready", "", false, 2, false, (780, 640)),
            ("folder-unlock", false, "ready", "", false, 2, false, (780, 500)),
            ("folder-move", true, "ready", "", false, 2, false, (780, 500)),
            ("saved-plain", true, "ready", "", false, 0, false, (1080, 700)),
            ("setup-change", false, "ready", "", false, 0, false, (780, 820)),
            ("setup-typed", false, "ready", "", false, 0, false, (780, 820)),
            ("picture-reply", false, "ready", "", false, 2, false, (780, 1000)),
            ("picture-reply-light", true, "ready", "", false, 2, false, (520, 900)),
            ("agent-default", false, "ready", "", false, 2, false, (780, 900)),
            ("settings-media", false, "ready", "", false, 2, false, (900, 1500)),
            ("settings-media-light", true, "ready", "", false, 2, false, (560, 900)),
            ("voices", false, "ready", "", false, 2, false, (900, 1000)),
            ("voices-crop", true, "ready", "", false, 2, false, (900, 900)),
            ("voices-light", true, "ready", "", false, 2, false, (560, 1000)),
            ("settings-tools", false, "ready", "", false, 2, false, (900, 800)),
            ("settings-display-lilac", false, "ready", "", false, 2, false, (900, 700)),
            ("settings-security", true, "ready", "", false, 2, false, (900, 800)),
            ("work", false, "ready", "", false, 2, false, (900, 1500)),
            ("work-light", true, "ready", "", false, 2, false, (620, 1650)),
            ("audio", false, "ready", "", false, 2, false, (900, 800)),
("streaming-queue", false, "ready", "", true, 2, false, (780, 820)),
                        ("settings-guests", false, "ready", "", false, 2, false, (900, 1700)),
            ("settings-guests-light", true, "ready", "", false, 2, false, (900, 1200)),
            ("app-ask", false, "ready", "", false, 2, false, (900, 760)),
            ("app-ask-light", true, "ready", "", false, 2, false, (560, 760)),
            ("settings-apps", false, "ready", "", false, 2, false, (900, 1200)),
            ("settings-code", false, "ready", "", false, 2, false, (900, 1700)),
            ("settings-either", true, "ready", "", false, 2, false, (900, 700)),
            ("settings-icons", false, "ready", "", false, 2, false, (900, 600)),
            ("unlock-either", false, "ready", "", false, 2, false, (900, 700)),
            ("settings-lan", false, "ready", "", false, 2, false, (900, 1000)),
            ("settings-lan-light", true, "ready", "", false, 2, false, (900, 1000)),
            ("talk", false, "ready", "", false, 2, false, (780, 820)),
            ("talk-light", true, "ready", "", false, 2, false, (440, 700)),
            ("theater", false, "ready", "", false, 0, false, (780, 820)),
            ("theater-running-light", true, "ready", "", true, 0, false, (780, 700)),
            ("preview", false, "ready", "", true, 0, false, (780, 820)),
            ("big", false, "ready", "", false, 2, false, (900, 700)),
            ("wide", false, "ready", "", false, 4, false, (1700, 900)),
            ("temp-chat", false, "ready", "", false, 4, false, (780, 820)),
            ("temp-chat-light", true, "ready", "", false, 4, false, (780, 820)),
            ("scene-hush", true, "ready", "", false, 0, false, (900, 640)),
            ("theme-blue-light", true, "ready", "", false, 0, false, (900, 640)),
            ("theme-blue", false, "ready", "", false, 0, false, (900, 640)),
            ("scene-chat", false, "ready", "", false, 0, false, (560, 520)),
            ("scene-computer", true, "ready", "", false, 0, false, (560, 520)),
            ("scene-read", false, "ready", "", false, 0, false, (560, 520)),
            ("scene-type", true, "ready", "", false, 0, false, (560, 520)),
            ("scene-write", false, "ready", "", false, 0, false, (560, 520)),
            ("scene-paint", true, "ready", "", false, 0, false, (560, 820)),
            ("scene-sing", false, "ready", "", false, 0, false, (560, 820)),
            ("theme-mint", false, "ready", "", false, 0, false, (900, 640)),
            ("theme-rose-light", true, "ready", "", false, 0, false, (900, 640)),
            ("theme-paper-light", true, "ready", "", false, 0, false, (900, 640)),
            ("theme-midnight", false, "ready", "", false, 0, false, (900, 640)),
            ("folded", true, "ready", "", false, 0, false, (900, 640)),
            ("narrow-papermono", false, "ready", "", false, 4, false, (460, 700)),
            ("scene-narrow", true, "ready", "", false, 0, false, (460, 560)),
            ("chat-papermono", false, "ready", "", false, 4, false, (780, 820)),
            ("chat-georgia-light", true, "ready", "", false, 4, false, (780, 820)),
            ("settings-display-small", false, "ready", "", false, 2, false, (560, 640)),
            ("settings-display-mid-papermono", false, "ready", "", false, 2, false, (780, 640)),
            ("settings-display-papermono", true, "ready", "", false, 2, false, (900, 700)),
            ("chat-lilac", false, "ready", "", false, 4, false, (780, 820)),
            ("chat-lilac-light", true, "ready", "", false, 4, false, (780, 820)),
            ("app-menu", false, "ready", "", false, 2, false, (780, 700)),
            ("app-menu-light", true, "ready", "", false, 2, false, (780, 700)),
            ("usage-menu", false, "ready", "", false, 2, false, (780, 700)),
            ("usage-menu-light", true, "ready", "", false, 2, false, (780, 700)),
            ("workflow-add", true, "ready", "", false, 2, false, (780, 700)),
            ("workflow-add-dark", false, "ready", "", false, 2, false, (460, 640)),
            ("model-menu", false, "ready", "", false, 2, false, (780, 700)),
            ("agent-menu", true, "ready", "", false, 2, false, (780, 700)),
        ];
        // QWKCHAT_SHOTS=made,compose: only the shots whose name holds one of these
        let only = std::env::var("QWKCHAT_SHOTS").unwrap_or_default();
        for (name, light, status, ban, streaming, n, open, (w, h)) in shots {
            if !only.is_empty() && !only.split(',').any(|o| name.contains(o)) {
                continue;
            }
            crate::look::paint(&ui, if name.contains("lilac") { "purple" } else { name.strip_prefix("theme-").and_then(|n| n.split('-').next()).unwrap_or("blue") }, !light);
            let g = ui.global::<Theme>();
            g.set_font(if name.contains("papermono") { "Paper Mono" } else if name.contains("georgia") { "Georgia" } else { "Segoe UI Variable Text" }.into());
            g.set_mono(if name.contains("papermono") { "Paper Mono" } else { "Consolas" }.into());
            b.set_side_open(*name != "folded");
            crate::ui::SCALE.store(125, Ordering::Relaxed);
            ui.set_voice_open(false);
            b.set_status((*status).into());
            b.set_banner((*ban).into());
            b.set_banner_text(match *ban {
                "busy" | "busy-close" => "The chat is wiped, but another app is using the model right now, so it wasn't unloaded. Until it is, the model's cache may still hold this conversation.".into(),
                "waiting" => "The model will be unloaded as soon as the other app is done.".into(),
                "waiting-close" => "Chat wiped. Waiting for the other app to finish with the model so it can be unloaded; then this window closes.".into(),
                "link" => "Open this link in your browser? https://doc.rust-lang.org/std/io/trait.BufRead.html".into(),
                _ => "".into(),
            });
            b.set_streaming(*streaming);
            b.set_can_clear(*n > 0);
            let all: Vec<slint::SharedString> = Effort::ALL.into_iter().map(|e| e.label().into()).collect();
            let (options, level, cap, cap_on) = match *name {
                "think-max" => (all, "Max", "2000", true),
                "think-llama" => (vec!["Default".into(), "Off".into()], "Off", "", false),
                "think-narrow-light" => (all, "Low", "", true),
                _ => (all, "Default", "", true),
            };
            b.set_thinking_options(ModelRc::new(VecModel::from(options)));
            b.set_thinking(level.into());
            b.set_thinking_cap(cap.into());
            b.set_thinking_cap_enabled(cap_on);
            let mut thinking_only = msgs[3].clone();
            thinking_only.content.clear();
            let rows: Vec<MessageView> = msgs
                .iter()
                .take(*n)
                .chain((*name == "thinking").then_some(&thinking_only))
                .enumerate()
                .map(|(i, m)| ui::view(m, (*open && i == 1) || *name == "thinking" && i == 3, *streaming && (i + 1 == *n || *name == "thinking")))
                .collect();
            b.set_messages(ModelRc::new(VecModel::from(rows)));
            b.set_status_text(match *status {
                "ready" if *streaming => "Writing…".into(),
                "ready" => "Ready · Qwen4 35B · through QwkTray".into(),
                "unloaded" => "Qwen4 35B is unloaded · it loads again with your first message".into(),
                "starting" => "Starting Qwen4 35B…".into(),
                _ => "Qwen4 35B isn't running (port 8080)".into(),
            });
            b.set_speed_text(if *streaming { "68.2 tok/s".into() } else if *n > 0 { "Last reply 71.4 tok/s".into() } else { "".into() });
            extra(&ui, name);
            // the scenes on empty pages, at QWKCHAT_SCENE_AT seconds
            b.set_scene_at(std::env::var("QWKCHAT_SCENE_AT").ok().and_then(|t| t.parse().ok()).unwrap_or(-1.0));
            b.set_scene_n(0);
            if let Some(k) = name.strip_prefix("scene-") {
                b.set_compose(match k { "paint" => "picture", "sing" => "speech", _ => "chat" }.into());
                b.set_voice_on(true);
                b.set_scene_n(["chat", "computer", "write", "read", "type"].iter().position(|x| *x == k).unwrap_or(0) as i32);
            }
            if name.starts_with("theme-") || *name == "folded" || (name.starts_with("scene-") && *name != "scene-hush") || matches!(*name, "chat" | "chat-light" | "wide" | "narrow") {
                b.set_saved_mode(true);
                b.set_voice_on(true);
            }
            ui.global::<Theme>().set_temporary(!b.get_saved_mode());
            if name.starts_with("slash") {
                use slint::platform::{PointerEventButton, WindowEvent};
                let p = slint::LogicalPosition::new(300.0, 733.0);
                window.dispatch_event(WindowEvent::PointerPressed { position: p, button: PointerEventButton::Left });
                window.dispatch_event(WindowEvent::PointerReleased { position: p, button: PointerEventButton::Left });
                for _ in 0..30 {
                    window.dispatch_event(WindowEvent::KeyPressed { text: slint::platform::Key::Backspace.into() });
                    window.dispatch_event(WindowEvent::KeyReleased { text: slint::platform::Key::Backspace.into() });
                }
                let text = if *name == "slash" { "/c" } else { "/compact keep the names" };
                for ch in text.chars() {
                    window.dispatch_event(WindowEvent::KeyPressed { text: ch.to_string().into() });
                    window.dispatch_event(WindowEvent::KeyReleased { text: ch.to_string().into() });
                }
                b.set_slash_items(ModelRc::new(VecModel::from(command_menu(if *name == "slash" { "/c" } else { "" }, Mode::Temporary, &[]))));
                b.set_slash_valid(parse_command(text).is_some());
            }
            b.set_scroll_end(b.get_scroll_end() + 1);
            let (pw, ph) = ((*w as f32 * scale) as u32, (*h as f32 * scale) as u32);
            window.set_size(slint::PhysicalSize::new(pw, ph));
            #[cfg(feature = "trace")]
            if name.starts_with("select-") {
                let draw = || {
                    let mut tmp = vec![slint::Rgb8Pixel::default(); (pw * ph) as usize];
                    window.request_redraw();
                    window.draw_if_needed(|r| {
                        r.render(&mut tmp, pw as usize);
                    });
                };
                draw();
                draw();
                let look = || -> serde_json::Value { serde_json::from_str(&crate::select::report(&ui)).unwrap() };
                // (left top, right bottom, middle: a little inside)
                let find = |t: &str| {
                    let v = look();
                    let k = v["scale"].as_f64().unwrap() as f32;
                    let x = v["texts"].as_array().unwrap().iter().find(|x| x["text"].as_str().unwrap().starts_with(t)).unwrap_or_else(|| panic!("no {t}")).clone();
                    let at = |i: usize| x["at"][i].as_f64().unwrap() as f32 / k;
                    ((at(0) + 1.0, at(1) + 7.0), (at(2) - 1.0, at(3) - 6.0), (at(0) + 60.0, (at(1) + at(3)) / 2.0))
                };
                let check = |what: &str, ok: bool, saw: String| println!("select: {} {what}{}", if ok { "ok  " } else { "FAIL" }, if ok { String::new() } else { format!(": {saw}") });
                let drag = |from: (f32, f32), to: &[(f32, f32)]| {
                    crate::select::pretend(&ui, from, to);
                    draw();
                    look()
                };
                let picked = |v: &serde_json::Value| v["texts"].as_array().unwrap().iter().filter(|x| !x["sel"].is_null()).count();
                let all = |v: &serde_json::Value| v["all"].as_str().unwrap_or("").to_string();
                if *name == "select-drag" {
                    let (a, z) = (find("First"), find("Second"));
                    let v = drag(find("one apple").0, &[find("two pears").2, find("second step").1]);
                    check("a list with its marks", all(&v) == "• one apple\n• two pears\n1. first step\n2. second step", v["all"].to_string());
                    let v = drag(z.1, &[a.2, a.0]);
                    check("upwards", all(&v).starts_with("First") && all(&v).contains("\n\nSecond paragraph") && picked(&v) == 2, v["all"].to_string());
                    let v = drag(find("Name").0, &[find("big").1]);
                    check("a table", all(&v) == "Name\tSize\nball\tbig", v["all"].to_string());
                    let v = drag(find("print").0, &[find("Last").1]);
                    check("code and text", all(&v).contains("print(\"hi\")\nx = 1") && all(&v).ends_with("here."), v["all"].to_string());
                    let v = drag(find("hello").0, &[a.2, z.1]);
                    check("question and answer", all(&v).starts_with("hello there") && all(&v).contains("First paragraph") && all(&v).ends_with("now."), v["all"].to_string());
                    let v = drag(a.2, &[z.2, (a.2.0 + 90.0, a.2.1)]);
                    check("there and back leaves one", v["all"].is_null() && picked(&v) == 1, v.to_string());
                    let v = drag(a.0, &[z.2]);
                    check("down into the middle", all(&v).starts_with("First") && picked(&v) == 2 && !all(&v).ends_with("now."), v["all"].to_string());
                    let v = drag((a.2.0 + 40.0, a.2.1), &[(a.2.0 + 40.0, a.2.1)]);
                    check("a click clears", v["all"].is_null() && picked(&v) == 0, v.to_string());
                    drag(a.0, &[z.2, find("second step").1]);
                    // the same reply, with more of it written
                    let old = b.get_messages().row_data(1).unwrap();
                    let text = "First paragraph of the answer, with **bold** words in it.\n\nSecond paragraph, a bit longer so that it wraps onto another line in the window when it is shown at this width, which it should by now.\n\n- one apple\n- two pears\n\n1. first step\n2. second step\n\nAnd it goes on";
                    let mut new = ui::view(&Message::new(Role::Assistant, text), false, true);
                    new.blocks = ui::keep_blocks(&old.blocks, new.blocks);
                    let before = all(&look());
                    b.get_messages().set_row_data(1, new);
                    draw();
                    let v = look();
                    check("it stays while the reply goes on", !before.is_empty() && all(&v) == before && v.to_string().contains("goes on"), v.to_string());
                } else {
                    let v = look();
                    let k = v["scale"].as_f64().unwrap();
                    let seen: Vec<_> = v["texts"].as_array().unwrap().iter().filter(|x| (150.0..500.0).contains(&(x["at"][1].as_f64().unwrap() / k))).map(|x| x["text"].as_str().unwrap().to_string()).collect();
                    let last = find(seen.last().unwrap());
                    let up: Vec<_> = (0..40).map(|_| (last.0.0 + 30.0, 5.0)).collect();
                    let v = drag((last.0.0 + 30.0, last.0.1), &up);
                    check("past the edge it scrolls on", all(&v).matches("Paragraph number").count() > seen.len() + 3, format!("{} of {}", all(&v).matches("Paragraph number").count(), seen.len()));
                }
            }
            if *name == "folder-typed" || *name == "setup-typed" {
                // a new folder's password, typed twice (the second field appears with the first letter)
                use slint::platform::{Key, PointerEventButton, WindowEvent};
                let draw = || {
                    let mut tmp = vec![slint::Rgb8Pixel::default(); (pw * ph) as usize];
                    window.request_redraw();
                    window.draw_if_needed(|r| {
                        r.render(&mut tmp, pw as usize);
                    });
                };
                let click = |x: f32, y: f32| {
                    let position = slint::LogicalPosition::new(x, y);
                    window.dispatch_event(WindowEvent::PointerMoved { position });
                    window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
                    window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
                    draw();
                };
                let press = |s: slint::SharedString| {
                    window.dispatch_event(WindowEvent::KeyPressed { text: s.clone() });
                    window.dispatch_event(WindowEvent::KeyReleased { text: s });
                    draw();
                };
                let got = Rc::new(std::cell::RefCell::new(None));
                let g = got.clone();
                b.on_save_folder(move |_, _, p1, p2| *g.borrow_mut() = Some((p1.to_string(), p2.to_string())));
                let g = got.clone();
                b.on_vault_setup(move |_, p1, p2| *g.borrow_mut() = Some((p1.to_string(), p2.to_string())));
                draw();
                if *name == "folder-typed" {
                    click(390.0, 357.0);
                } else {
                    click(390.0, 458.0); // "Encrypted with a passphrase"
                    press(Key::Tab.into());
                }
                "abcd".chars().for_each(|c| press(c.to_string().into()));
                press(Key::Tab.into());
                "abcd".chars().for_each(|c| press(c.to_string().into()));
                press(Key::Return.into());
                let ok = *got.borrow() == Some(("abcd".to_string(), "abcd".to_string()));
                println!("password check: {} {name}: both fields arrive", if ok { "ok  " } else { "FAIL" });
            }
            if ["model-menu", "agent-menu", "usage-menu", "usage-menu-light", "app-menu", "app-menu-light"].contains(name) {
                // open the header's menu with a click (draw once first so the layout is in place)
                use slint::platform::{PointerEventButton, WindowEvent};
                let mut tmp = vec![slint::Rgb8Pixel::default(); (pw * ph) as usize];
                window.request_redraw();
                window.draw_if_needed(|r| {
                    r.render(&mut tmp, pw as usize);
                });
                // (a click elsewhere first closes a menu left open by the shot before)
                let off = slint::LogicalPosition::new(700.0, 640.0);
                window.dispatch_event(WindowEvent::PointerPressed { position: off, button: PointerEventButton::Left });
                window.dispatch_event(WindowEvent::PointerReleased { position: off, button: PointerEventButton::Left });
                let p = slint::LogicalPosition::new(if name.starts_with("app") { 28.0 } else if name.starts_with("usage") { 635.0 } else if *name == "model-menu" { 580.0 } else { 450.0 }, 25.0);
                window.dispatch_event(WindowEvent::PointerMoved { position: p });
                window.dispatch_event(WindowEvent::PointerPressed { position: p, button: PointerEventButton::Left });
                window.dispatch_event(WindowEvent::PointerReleased { position: p, button: PointerEventButton::Left });
            }
            // QWKCHAT_AT=x,y clicks there first (a (?), say); with an h in front it only points, with an r it's
            // the right button
            // (several, one after another, with a ; between)
            for at in std::env::var("QWKCHAT_AT").unwrap_or_default().split(';').filter(|a| !a.is_empty()) {
                use slint::platform::{PointerEventButton, WindowEvent};
                let at_xy: Vec<f32> = at.trim_start_matches(['h', 'r']).split(',').filter_map(|n| n.trim().parse().ok()).collect();
                if let [x, y] = at_xy[..] {
                    let mut tmp = vec![slint::Rgb8Pixel::default(); (pw * ph) as usize];
                    for _ in 0..3 {
                        now.set(now.get() + Duration::from_millis(200));
                        slint::platform::update_timers_and_animations();
                        window.request_redraw();
                        window.draw_if_needed(|r| {
                            r.render(&mut tmp, pw as usize);
                        });
                    }
                    let p = slint::LogicalPosition::new(x, y);
                    window.dispatch_event(WindowEvent::PointerMoved { position: p });
                    if !at.starts_with('h') {
                        let button = if at.starts_with('r') { PointerEventButton::Right } else { PointerEventButton::Left };
                        window.dispatch_event(WindowEvent::PointerPressed { position: p, button });
                        window.dispatch_event(WindowEvent::PointerReleased { position: p, button });
                    }
                }
            }
            let mut buf = vec![slint::Rgb8Pixel::default(); (pw * ph) as usize];
            // spin-b is spin-a 300 ms later: the spinner must have moved
            let step = if *name == "spin-b" { 75 } else { 500 };
            for _ in 0..4 {
                now.set(now.get() + Duration::from_millis(step));
                slint::platform::update_timers_and_animations();
                window.request_redraw();
                window.draw_if_needed(|r| {
                    r.render(&mut buf, pw as usize);
                });
                b.set_scroll_end(b.get_scroll_end() + 1);
            }
            let file = std::fs::File::create(dir.join(format!("{name}.png"))).unwrap();
            let mut enc = png::Encoder::new(std::io::BufWriter::new(file), pw, ph);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let bytes: Vec<u8> = buf.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
            enc.write_header().unwrap().write_image_data(&bytes).unwrap();
            println!("{name}.png {pw}x{ph}");
            // QWKCHAT_SWEEP=1: the pointer goes all over the window while only what changed is drawn, as in the real
            // window. What's left then has to be what a full drawing gives.
            if std::env::var_os("QWKCHAT_SWEEP").is_some() {
                use slint::platform::WindowEvent;
                let pass = |buf: &mut Vec<slint::Rgb8Pixel>| {
                    for _ in 0..4 {
                        now.set(now.get() + Duration::from_millis(60));
                        slint::platform::update_timers_and_animations();
                        window.draw_if_needed(|r| {
                            r.render(buf, pw as usize);
                        });
                    }
                };
                window.draw_if_needed(|_| {});
                window.request_redraw();
                window.draw_if_needed(|r| {
                    r.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
                    r.render(&mut buf, pw as usize);
                });
                // (a few steps between two drawings, near each other: that's what leaves several changed areas that
                // overlap)
                let mut seed = 7u32;
                let mut rnd = |n: u32| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 8) % n.max(1)
                };
                let mut wrong = 0;
                for _ in 0..260 {
                    let (cx, cy) = (rnd(*w), rnd(*h));
                    for _ in 0..3 {
                        for _ in 0..2 {
                            let (x, y) = ((cx + rnd(120)).min(w - 1), (cy + rnd(70)).min(h - 1));
                            window.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(x as f32, y as f32) });
                            if rnd(3) == 0 {
                                b.set_status_text(format!("{}", rnd(1000)).into());
                                b.set_context_level(rnd(100) as f32 / 100.0);
                            }
                        }
                        pass(&mut buf);
                    }
                    let mut whole = vec![slint::Rgb8Pixel::default(); (pw * ph) as usize];
                    window.request_redraw();
                    window.draw_if_needed(|r| {
                        r.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                        r.render(&mut whole, pw as usize);
                        r.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
                    });
                    let off: Vec<(u32, u32)> = (0..buf.len()).filter(|&i| buf[i].r.abs_diff(whole[i].r) > 3 || buf[i].g.abs_diff(whole[i].g) > 3 || buf[i].b.abs_diff(whole[i].b) > 3).map(|i| (i as u32 % pw, i as u32 / pw)).collect();
                    if !off.is_empty() {
                        wrong += 1;
                        if wrong < 5 {
                            let (x, y) = (off.iter().map(|p| p.0), off.iter().map(|p| p.1));
                            println!("sweep {name}: {} pixels at x {}-{} y {}-{}", off.len(), x.clone().min().unwrap(), x.max().unwrap(), y.clone().min().unwrap(), y.max().unwrap());
                        }
                        buf.copy_from_slice(&whole);
                    }
                }
                println!("sweep {name}: wrong {wrong} times of 260");
                window.dispatch_event(WindowEvent::PointerExited);
                for _ in 0..4 {
                    pass(&mut buf);
                }
                let mut whole = vec![slint::Rgb8Pixel::default(); (pw * ph) as usize];
                window.request_redraw();
                window.draw_if_needed(|r| {
                    r.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                    r.render(&mut whole, pw as usize);
                });
                let far = |a: u8, b: u8| a.abs_diff(b) > 3;
                let bad: Vec<usize> = (0..buf.len()).filter(|&i| far(buf[i].r, whole[i].r) || far(buf[i].g, whole[i].g) || far(buf[i].b, whole[i].b)).collect();
                let (xs, ys): (Vec<u32>, Vec<u32>) = bad.iter().map(|&i| (i as u32 % pw, i as u32 / pw)).unzip();
                match bad.len() {
                    0 => println!("sweep {name}: clean"),
                    n => println!("sweep {name}: {n} pixels left wrong, x {}-{} y {}-{}", xs.iter().min().unwrap(), xs.iter().max().unwrap(), ys.iter().min().unwrap(), ys.iter().max().unwrap()),
                }
            }
            // QWKCHAT_FILM=skip,step,count (milliseconds): the same window as time goes on, one picture a step
            if let Ok(film) = std::env::var("QWKCHAT_FILM") {
                let v: Vec<u64> = film.split(',').filter_map(|n| n.trim().parse().ok()).collect();
                if let [skip, step, count] = v[..] {
                    b.set_scene_at(-1.0);
                    b.set_lively(true);
                    let pass = |ms: u64| {
                        for _ in 0..ms / 20 {
                            now.set(now.get() + Duration::from_millis(20));
                            slint::platform::update_timers_and_animations();
                        }
                    };
                    pass(skip);
                    for k in 0..count {
                        pass(step);
                        window.request_redraw();
                        window.draw_if_needed(|r| {
                            r.render(&mut buf, pw as usize);
                        });
                        let file = std::fs::File::create(dir.join(format!("{name}-film-{k:03}.png"))).unwrap();
                        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), pw, ph);
                        enc.set_color(png::ColorType::Rgb);
                        enc.set_depth(png::BitDepth::Eight);
                        let bytes: Vec<u8> = buf.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
                        enc.write_header().unwrap().write_image_data(&bytes).unwrap();
                    }
                }
            }
        }
        tip_check(&ui, &window, &now);
    }
}

#[cfg(test)]
mod command_tests {
    use super::*;

    #[test]
    fn commands_only_count_at_the_very_start() {
        assert_eq!(parse_command("/compact"), Some(("compact", "")));
        assert_eq!(parse_command("/compact keep the names"), Some(("compact", "keep the names")));
        assert_eq!(parse_command("/new"), Some(("new", "")));
        assert_eq!(parse_command("/search off"), Some(("search", "off")));
        assert_eq!(parse_command(" /new"), None, "a space first: not a command");
        assert_eq!(parse_command("please /compact"), None);
        assert_eq!(parse_command("/new chat please"), None, "/new takes nothing after it");
        assert_eq!(parse_command("/search maybe"), None);
        assert_eq!(parse_command("/compactx"), None);
        assert_eq!(parse_command("/Compact"), None);
        assert_eq!(parse_command("/"), None);
        assert_eq!(parse_command("/web"), None);
    }

    #[test]
    fn the_menu_follows_the_first_word() {
        let names = |t: &str| command_menu(t, Mode::Temporary, &[]).iter().map(|c| c.name.to_string()).collect::<Vec<_>>();
        assert_eq!(names("/"), ["/compact", "/new", "/clear", "/search"]);
        assert_eq!(names("/c"), ["/compact", "/clear"]);
        assert_eq!(names("/se"), ["/search"]);
        assert!(names("/compact ").is_empty(), "gone once the argument starts");
        assert!(names("/x").is_empty() && names("hi /c").is_empty() && names("").is_empty());
        assert_eq!(command_menu("/new", Mode::Saved, &[])[0].desc.as_str(), "Start a new saved chat");
    }

    #[test]
    fn options_are_offered_and_filled_in() {
        let ext = [extensions::ExtCmd { name: "image".into(), args: "<what>".into(), help: String::new() }];
        let menu = |t: &str| command_menu(t, Mode::Temporary, &ext).iter().map(|c| (c.name.to_string(), c.fill.to_string())).collect::<Vec<_>>();
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(menu("/im"), [pair("/image", "/image ")]);
        assert_eq!(menu("/image a cat --wi"), [pair("--wide", "/image a cat --wide ")]);
        assert!(menu("a cat --wi").is_empty() && menu("/speak --st").is_empty(), "/speak isn't there");
        assert!(extensions::valid("image", "a cat --wide", false) && !extensions::valid("image", "a cat --wi", false) && !extensions::valid("image", "", false) && extensions::valid("image", "", true));
    }

    #[test]
    fn context_estimate_counts_only_what_is_sent() {
        let mut s = Session::new(Mode::Temporary);
        s.push_user(&"word ".repeat(700));
        let before = estimate_context(&s);
        assert!((900..1200).contains(&before), "{before}");
        s.compact("short");
        assert!(estimate_context(&s) < 100);
        assert_eq!(thousands(65536), "65,536");
        assert_eq!(thousands(999), "999");
    }
}
