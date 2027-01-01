//! The optional parts of QwkChat: pictures (ComfyUI) and speech (a voice model), both through QwkTray's
//! gateway, and code plugins (see `plugins`). Pictures and speech only show up when the tray has a model for
//! them, and can be turned off in Settings › Pictures & voice.
//!
//! They can be asked for in three ways: by command (`/image`, `/speak`), by the message box's Picture and Speech
//! modes, and by the model itself in chats where that's allowed (tool calls). What the first two (and plugins)
//! add to a chat is shown and kept with it, but marked as an aside: it is never sent to the model. A model that
//! made something is only told so in words, never sent the picture or sound. The models used are unloaded with
//! the chat's own when a temporary chat is cleared or closed; `swap` shares the GPU between them.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use zeroize::Zeroize;

use crate::api::{Role, ToolCall};
use crate::attach::{self, Picture};
use crate::clip::Clip;
use crate::files;
use crate::plugins::{self, Plugin};
use crate::secure::{SecureBuf, SecureText};
use crate::server::{self, Kind, Server};
use crate::session::{ChatId, Compose, Message, Mode};
use crate::settings::Grant;
use crate::swap::{self, Room};
use crate::tools::{self, ImageAsk, Offer, SpeechAsk};
use crate::voices::{self, Who};
use crate::{App, Bridge, calc, PickItem, PluginItem, Purpose, banner, flash, push_row, refresh_status, search, sound, update_row};

/// Pictures and clips one reply of the model may make.
const MAX_MADE: u32 = 4;
/// Words that ask for more than one of something.
const SEVERAL: [&str; 23] = ["two", "three", "four", "several", "some", "few", "many", "multiple", "each", "every", "both", "pictures", "images", "photos", "drawings", "variations", "versions", "variants", "options", "series", "another", "more", "clips"];

/// Something being made or looked up: a picture, speech, a plugin's answer, or the model's tool calls (one after
/// another).
pub struct Job {
    /// the row the result goes in
    pub row: usize,
    /// the reply whose tool calls are being run
    pub call_row: Option<usize>,
    /// calls still to run
    queue: VecDeque<ToolCall>,
    pub chat: ChatId,
    pub cancel: Arc<AtomicBool>,
    /// "Making a picture…": the seconds are added while it runs
    status: String,
    since: Instant,
    /// a picture being made (gateway, image model, prompt), to call it back when stopped
    picture: Option<(u16, String, String)>,
    clock: slint::Timer,
}

/// Sound being played: a clip, or a reply being read aloud.
pub struct Reading {
    pub index: usize,
    pub cancel: Arc<AtomicBool>,
    /// there is sound already (not only a voice model at work)
    pub heard: bool,
}

pub const IMAGE_SIZES: [(&str, &str); 6] = [
    ("1024x1024", "Square · 1024 × 1024"),
    ("768x768", "Square, small · 768 × 768"),
    ("832x1216", "Portrait · 832 × 1216"),
    ("1216x832", "Landscape · 1216 × 832"),
    ("1024x1536", "Tall · 1024 × 1536"),
    ("1536x1024", "Wide · 1536 × 1024"),
];

/// Steps for trace builds (never chat text).
#[cfg(any(debug_assertions, feature = "trace"))]
fn tr(step: &str) {
    crate::trace_line(format!("[ext] {step}"));
}
#[cfg(not(any(debug_assertions, feature = "trace")))]
fn tr(_: &str) {}

fn s(x: &str) -> SharedString {
    x.into()
}

/// A command an extension or plugin adds (offered while typing a slash).
pub struct ExtCmd {
    pub name: String,
    pub args: String,
    pub help: String,
}

pub fn commands(a: &App) -> Vec<ExtCmd> {
    let mut out = Vec::new();
    if can_image(a) {
        out.push(ExtCmd { name: "image".into(), args: "<what to draw> [--wide --count 2 …]".into(), help: "Make a picture (type -- for its options)".into() });
    }
    if can_speak(a) {
        out.push(ExtCmd { name: "speak".into(), args: "[--style … ] [text]".into(), help: "Say something, or read the last reply aloud".into() });
    }
    if can_image(a) {
        out.push(ExtCmd { name: "create".into(), args: "[on | off]".into(), help: "Let the model make pictures itself in this chat".into() });
    }
    for p in a.plugins.iter().filter(|p| p.error.is_none() && grant(a, p).on) {
        for c in &p.commands {
            out.push(ExtCmd { name: c.name.clone(), args: c.args.clone(), help: if c.help.is_empty() { format!("{} (plugin)", p.name) } else { format!("{} · {}", c.help, p.name) } });
        }
    }
    out
}

/// Is what's typed after a command right (so the box can show it in blue)?
pub fn valid(name: &str, arg: &str, last: bool) -> bool {
    match name {
        "image" => ImageAsk::parse(arg, last.then(ImageAsk::default).as_ref()).is_ok(),
        "speak" => SpeechAsk::parse(arg).is_ok(),
        "create" => matches!(arg, "" | "on" | "off"),
        _ => true,
    }
}

fn grant(a: &App, p: &Plugin) -> Grant {
    a.settings.ext.plugins.get(&p.id).cloned().unwrap_or_default()
}

/// A command this module handles: runs it. False keeps the text in the box (something in it is wrong).
pub fn run_command(a: &mut App, name: &str, arg: &str, typed: &str) -> bool {
    match name {
        "image" => picture_asked(a, arg, typed),
        "speak" => speech_asked(a, arg, typed),
        "create" => {
            let on = match arg {
                "" => !a.session.create,
                "on" => true,
                "off" => false,
                _ => {
                    flash(a, "/create takes on or off");
                    return false;
                }
            };
            set_create(a, on);
            true
        }
        _ => {
            let Some(p) = a.plugins.iter().find(|p| p.error.is_none() && grant(a, p).on && p.commands.iter().any(|c| c.name == name)).cloned() else { return false };
            run_plugin(a, &p, name, arg, typed);
            true
        }
    }
}

/// The models of a kind the gateway offers.
fn of_kind<'a>(a: &'a App, kind: &str) -> Vec<&'a server::ModelInfo> {
    a.models.iter().filter(|m| m.kind == kind).collect()
}

pub fn can_image(a: &App) -> bool {
    a.settings.ext.images && a.gateway.is_some() && image_model(a, None).is_some()
}

/// Can the image model start from pictures (and does the tray hand them on)?
pub fn can_change(a: &App) -> bool {
    let Some(id) = image_model(a, None).filter(|_| can_image(a)) else { return false };
    let app = id.split(':').next().unwrap_or("");
    a.models.iter().any(|m| m.kind == "image" && m.takes_images && (m.id == id || m.id == app))
}

/// The pictures an ask in row `row` starts from: those of the last message before it that has any (all of the
/// user's; of made ones the last).
fn inputs_before(a: &App, row: usize) -> Vec<Picture> {
    let msgs = &a.session.messages;
    let Some(m) = msgs[..row.min(msgs.len())].iter().rev().find(|m| !m.images.is_empty()) else { return Vec::new() };
    let skip = if m.role == Role::User { 0 } else { m.images.len() - 1 };
    m.images[skip..].iter().take(MAX_INPUTS).cloned().collect()
}

/// "Change it": this picture goes in the box, and the words to come say what to change.
pub fn change_picture(a: &mut App, row: usize, k: usize) {
    if !can_change(a) {
        flash(a, NO_CHANGE);
        return;
    }
    let Some(p) = a.session.messages.get(row).and_then(|m| m.images.get(k)).cloned() else { return };
    if a.attachments.len() >= MAX_INPUTS {
        flash(a, &format!("At most {MAX_INPUTS} pictures at once"));
        return;
    }
    a.attachments.push(p);
    a.ui.global::<Bridge>().set_big_index(-1);
    crate::sync_composer(a);
    if a.session.compose == Compose::Chat {
        fill(a, "/image ");
    }
    flash(a, "Now say what to change");
}

pub fn can_speak(a: &App) -> bool {
    a.settings.ext.voice && a.gateway.is_some() && voice_model(a, None).is_some()
}

/// Does the message being answered ask for more than one picture or clip? (If not, one is what the model may make: some
/// go on making them for as long as they can.)
fn wants_several(a: &App) -> bool {
    let t = a.session.messages.iter().rev().find(|m| m.role == Role::User && m.aside.is_none()).map(|m| m.content.as_str().to_lowercase()).unwrap_or_default();
    several(&t)
}

fn several(t: &str) -> bool {
    t.split(|c: char| !c.is_alphanumeric()).any(|w| SEVERAL.contains(&w) || w.parse::<u32>().is_ok_and(|n| (2..=20).contains(&n)))
}

/// The tools the model gets with the next request.
pub fn offer(a: &App) -> Offer {
    let dirs = !a.session.dirs.is_empty();
    // (looking through a folder takes more steps than a search does)
    if a.rounds >= (if dirs { crate::MAX_FILE_ROUNDS } else { crate::MAX_TOOL_ROUNDS }) || a.stage.is_on() {
        return Offer::default();
    }
    let looks_only = files::perm(a) == files::Perm::ReadOnly;
    let make = a.made < if wants_several(a) { MAX_MADE } else { 1 };
    Offer { web: a.session.search && a.search == crate::SearchState::On && !a.web_denied, image: make && a.session.create && can_image(a), change: can_change(a), speech: make && knows_voice(a) && !crate::talk::spoken(a), small: a.settings.ext.small_tools, info: a.settings.ext.info_tool, sub: !crate::subagents::usable(a).is_empty(), run: a.settings.ext.run_code && a.settings.ext.run_tool && !a.run_denied && !looks_only, run_pc: a.settings.ext.run_on_pc, files: dirs, change_files: dirs && !looks_only && !a.files_denied, apps: crate::addons::offered(a) }
}

/// Does this chat's model know of the voice? Its own switch, or else its agent's.
pub fn knows_voice(a: &App) -> bool {
    can_speak(a) && a.session.knows_voice.unwrap_or_else(|| a.agents.for_chat(&a.session.agent).knows_voice)
}

pub fn set_knows_voice(a: &mut App, on: bool) {
    // (what the agent says already isn't written down again: then the chat follows it when it's edited)
    a.session.knows_voice = (on != a.agents.for_chat(&a.session.agent).knows_voice).then_some(on);
    sync_compose(a);
    if a.mode == crate::Mode::Saved {
        crate::save_current(a);
    }
}

/// Let the model make pictures in this chat, or not.
pub fn set_create(a: &mut App, on: bool) {
    if on && !can_image(a) {
        flash(a, "QwkTray has no image model to make pictures with");
        return;
    }
    a.session.create = on;
    sync_compose(a);
    flash(a, if on { "The model can now make pictures in this chat when you ask it to" } else { "The model no longer makes pictures in this chat; /image still works" });
}

/// The pages, and the chat's own switches for pictures and speech.
pub fn sync_compose(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    b.set_compose_options(ModelRc::new(VecModel::from(crate::pages::offered(a).into_iter().map(s).collect::<Vec<_>>())));
    crate::pages::sync_note(a);
    b.set_compose(s(a.session.compose.key()));
    b.set_create(a.session.create);
    b.set_can_change_pictures(can_change(a));
    b.set_can_create(can_image(a));
    b.set_knows_voice(knows_voice(a));
    b.set_image_count(a.image_count.to_string().into());
    b.set_voice_on(can_speak(a));
    a.remote_dirty = true;
}

/// The status line on the Pictures and Speech pages: (ready, text).
pub fn compose_status(a: &App) -> Option<(bool, String)> {
    let (what, model) = match a.session.compose {
        Compose::Chat => return None,
        Compose::Picture => ("Pictures", image_model(a, None).filter(|_| can_image(a))),
        Compose::Speech => ("Speech", voice_model(a, None).filter(|_| can_speak(a))),
    };
    Some(match model {
        Some(m) => (true, format!("{what} · {m} through QwkTray · the chat model isn't used")),
        None => (false, format!("{what} · needs QwkTray's gateway and a model for it, and one is missing right now")),
    })
}

// ---- jobs: something is being made ----------------------------------------------------------------------------

fn begin(a: &mut App, row: usize, call_row: Option<usize>, status: String) -> Arc<AtomicBool> {
    let cancel = Arc::new(AtomicBool::new(false));
    let clock = slint::Timer::default();
    clock.start(slint::TimerMode::Repeated, Duration::from_secs(1), crate::seats::seated(|| crate::app(tick)));
    a.job = Some(Job { row, call_row, queue: VecDeque::new(), chat: a.session.id, cancel: cancel.clone(), status, since: Instant::now(), picture: None, clock });
    a.back.stop();
    tick(a);
    a.ui.global::<Bridge>().set_streaming(true);
    a.ui.global::<Bridge>().set_big_index(-1);
    cancel
}

fn tick(a: &mut App) {
    let Some(j) = &a.job else { return };
    let secs = j.since.elapsed().as_secs();
    let text = if secs < 2 { j.status.clone() } else { format!("{} {secs}s", j.status) };
    a.ui.global::<Bridge>().set_status_text(text.into());
    a.remote_dirty = true;
}

/// Is the job that `cancel` belongs to still the one running (not stopped, and its chat still open)?
pub fn mine(a: &App, cancel: &Arc<AtomicBool>) -> bool {
    a.job.as_ref().is_some_and(|j| Arc::ptr_eq(&j.cancel, cancel) && j.chat == a.session.id)
}

/// From a worker: what it's doing now.
pub fn say(cancel: &Arc<AtomicBool>, text: &str) {
    let (c, t) = (cancel.clone(), text.to_string());
    crate::later(move |a| {
        if mine(a, &c) {
            a.job.as_mut().unwrap().status = t;
            tick(a);
        }
    });
}

pub fn tell(cancel: &Arc<AtomicBool>, text: &str) {
    say(cancel, text);
}

/// The command's row and the row its answer goes in (both asides); returns the answer's index.
fn start_rows(a: &mut App, typed: &str, label: &str, status: &str) -> usize {
    let mut q = Message::new(Role::User, typed);
    q.aside = Some(label.to_string());
    a.session.messages.push(q);
    push_row(a, a.session.messages.len() - 1);
    let mut r = Message::new(Role::Assistant, "");
    r.aside = Some(label.to_string());
    a.session.messages.push(r);
    let i = a.session.messages.len() - 1;
    begin(a, i, None, status.to_string());
    push_row(a, i);
    let b = a.ui.global::<Bridge>();
    b.set_scroll_end(b.get_scroll_end() + 1);
    i
}

/// Remember a model a temporary chat must unload (no server of its own to ask: the gateway does it).
pub fn used(a: &mut App, id: &str) {
    // (a light workflow, "comfyui:quick", or an app's own model, "swarmui:name", is the image app's: that's what
    // gets unloaded)
    let image = a.models.iter().any(|m| m.id == id && m.kind == "image");
    let id = if image { id.split(':').next().unwrap_or(id) } else { id };
    let here = (id.to_string(), Server { kind: Kind::Strata, port: 0 });
    a.used.retain(|u| *u != here);
    a.used.insert(0, here);
    a.last_media.retain(|m| m.0 != id);
    a.last_media.push((id.to_string(), Instant::now()));
}

/// What a job came back with. Pictures and speech have been added to the row as they came.
pub struct Done {
    pub text: SecureText,
    pub images: Vec<Picture>,
    pub prompt: Option<SecureText>,
}

fn finish(a: &mut App, cancel: &Arc<AtomicBool>, result: Result<Done, String>) {
    if !mine(a, cancel) {
        return; // stopped, or the chat was cleared or left meanwhile
    }
    no_preview(a);
    tr(match &result { Ok(_) => "job done", Err(_) => "job done: error" });
    for m in a.last_media.iter_mut() {
        m.1 = Instant::now();
    }
    let job = a.job.as_mut().unwrap();
    let (row, tool) = (job.row, job.call_row.is_some());
    job.picture = None;
    let msg = &mut a.session.messages[row];
    match result {
        Ok(d) => {
            msg.content = d.text;
            if !d.images.is_empty() {
                a.remote_pics_dirty = true;
                msg.images = d.images;
            }
            if let Some(p) = d.prompt {
                fill(a, p.as_str());
            }
        }
        Err(e) if tool => {
            let what = match msg.tool_name.as_str() {
                tools::IMAGE => "The picture couldn't be made",
                tools::SPEECH => "It couldn't be said aloud",
                tools::READ => "The page couldn't be read",
                tools::CALC => "It couldn't be worked out",
                tools::CLOCK | tools::INFO => "That couldn't be looked up",
                tools::SUB => "The subagent couldn't do it",
                tools::RUN => "The code wasn't run",
                n if crate::addons::is_tool(n) || files::is_tool(n) => "That didn't work",
                _ => "The search failed",
            };
            msg.content = SecureText::from_str(&format!("{what}: {e}"));
        }
        Err(e) => msg.note = Some(e),
    }
    if tool {
        next_call(a);
        return;
    }
    a.job = None;
    update_row(a, row);
    crate::end_turn(a);
    swap::settle(a);
    let b = a.ui.global::<Bridge>();
    b.set_scroll_end(b.get_scroll_end() + 1);
    refresh_status(a);
}

/// Put text in the message box.
pub fn fill(a: &App, text: &str) {
    let b = a.ui.global::<Bridge>();
    b.set_fill_composer(text.into());
    b.set_fill_gen(b.get_fill_gen() + 1);
}

/// End the running job without its result; a picture being made is called back.
fn drop_job(a: &mut App) -> Option<Job> {
    let mut j = a.job.take()?;
    no_preview(a);
    j.cancel.store(true, Ordering::SeqCst);
    j.clock.stop();
    if let Some((port, model, prompt)) = j.picture.take() {
        crate::seats::spawn(move || server::stop_picture(port, &model, &prompt, Duration::from_secs(150)));
    }
    Some(j)
}

/// Stop what is being made or looked up (its answer is dropped, what came already stays).
pub fn stop(a: &mut App) -> bool {
    let Some(j) = drop_job(a) else {
        let any = !a.errands.is_empty();
        crate::subagents::stop(a, None);
        return any;
    };
    ask_run(a, None);
    stop_reading(a);
    match j.call_row {
        // every call needs an answer, or the chat couldn't go on from here
        Some(call) => {
            a.session.messages[j.row].content = SecureText::from_str("The user stopped this.");
            for c in j.queue {
                push_call_row(a, &c, "The user stopped this.");
            }
            update_row(a, call);
        }
        None => a.session.messages[j.row].note = Some("Stopped.".into()),
    }
    update_row(a, j.row);
    crate::end_turn(a);
    swap::settle(a);
    refresh_status(a);
    true
}

/// The chat is being wiped or left: drop what's running. True if something was.
pub fn reset(a: &mut App) -> bool {
    let was = drop_job(a).is_some();
    crate::subagents::stop(a, None);
    a.errands.clear();
    ask_run(a, None);
    a.file_wait = None;
    crate::runner::forget_page();
    crate::math::forget();
    stop_reading(a);
    swap::forget(a);
    was
}

/// The window is closing for good: call a running picture back before the process goes.
pub fn closing(a: &mut App) {
    let Some(mut j) = a.job.take() else { return };
    j.cancel.store(true, Ordering::SeqCst);
    if let Some((port, model, prompt)) = j.picture.take() {
        server::stop_picture(port, &model, &prompt, Duration::ZERO);
    }
    if let Some(m) = a.session.messages.get_mut(j.row) {
        if j.call_row.is_none() {
            m.note = Some("Stopped.".into());
        }
    }
    for c in j.queue {
        push_call_row(a, &c, "The user stopped this.");
    }
}

// ---- the model's own calls ------------------------------------------------------------------------------------

/// The row a tool call's result goes in.
fn push_call_row(a: &mut App, c: &ToolCall, text: &str) -> usize {
    let mut m = Message::new(Role::Tool, text);
    m.tool_call_id = Some(c.id.clone());
    m.tool_name = c.name.clone();
    a.session.messages.push(m);
    let j = a.session.messages.len() - 1;
    push_row(a, j);
    j
}

/// Run the tool calls of reply `i`, one after another, then let the model go on.
pub fn run_calls(a: &mut App, i: usize) {
    let calls: VecDeque<ToolCall> = a.session.messages[i].tool_calls.iter().cloned().collect();
    begin(a, i, Some(i), "Working…".into());
    a.job.as_mut().unwrap().queue = calls;
    update_row(a, i);
    next_call(a);
}

/// What the model may know of itself and this chat.
fn about_chat(a: &App) -> String {
    let (used, max, exact) = crate::context_now(a);
    let on = |x: bool| if x { "on" } else { "off" };
    let agent = a.agents.for_chat(&a.session.agent);
    let mut l = vec![
        format!("Model: {} (id {})", crate::choices::the_model(a), a.endpoint.preset),
        "Runs: on the user's own computer, in the chat app QwkChat".to_string(),
        match max {
            Some(m) => format!("Context: {}{} of {} tokens used ({:.0}%), {} left", if exact { "" } else { "about " }, crate::thousands(used), crate::thousands(m), used as f64 * 100.0 / m.max(1) as f64, crate::thousands(m.saturating_sub(used))),
            None => format!("Context: about {} tokens used; the size isn't known", crate::thousands(used)),
        },
        format!("Messages: {} in this chat{}", a.session.messages.iter().filter(|m| m.aside.is_none() && m.role != Role::Tool).count(), match a.session.compactions.len() { 0 => String::new(), n => format!(", compacted {n} time{}", if n == 1 { "" } else { "s" }) }),
        format!("Agent: {}", if agent.is_default() { "none (default)" } else { agent.name.as_str() }),
        format!("Thinking: {}", a.session.thinking.effort.label()),
        format!("Chat: {}", if a.mode == Mode::Temporary { "temporary, nothing is saved" } else { "saved" }),
        format!("Web search: {}", on(a.session.search)),
        format!("Making pictures by yourself: {}", on(a.session.create && can_image(a))),
        format!("Making speech by yourself: {}", on(knows_voice(a))),
        format!("Spoken conversation: {}", on(a.session.talk)),
    ];
    let switches: Vec<String> = a.ui.global::<Bridge>().get_chat_switches().iter().map(|s| format!("{} {}", s.label, on(s.on))).collect();
    if !switches.is_empty() {
        l.push(format!("Model switches: {}", switches.join(", ")));
    }
    for (what, m) in [("Image model", image_model(a, None).filter(|_| can_image(a))), ("Voice model", voice_model(a, None).filter(|_| can_speak(a)))] {
        l.push(format!("{what}: {}", m.unwrap_or_else(|| "none".into())));
    }
    if let Some(h) = a.health.as_ref().filter(|h| h.up) {
        l.push(format!("You can read pictures: {}", if h.images { "yes" } else { "no" }));
    }
    l.push(format!("Now: {}", calc::clock("").unwrap_or_default()));
    l.join("\n")
}

/// Did this link come from the user (a message, the chat's instructions) or from a search or page in this chat?
fn page_given(a: &App, url: &str) -> bool {
    let msgs = a.session.messages.iter().filter(|m| m.aside.is_none() && matches!(m.role, Role::User | Role::Tool));
    let texts = msgs.flat_map(|m| std::iter::once(m.content.as_str()).chain(m.links.iter().map(|l| l.url.as_str())));
    let agent = a.agents.for_chat(&a.session.agent).instructions.as_str();
    tools::link_given(url, texts.chain([agent, a.session.summary()]))
}

fn next_call(a: &mut App) {
    let Some(j) = a.job.as_mut() else { return };
    let (call_row, done) = (j.call_row.unwrap_or(j.row), j.row);
    let Some(c) = j.queue.pop_front() else {
        a.job = None;
        update_row(a, call_row);
        update_row(a, done);
        crate::start_stream(a, Purpose::Reply);
        let b = a.ui.global::<Bridge>();
        b.set_scroll_end(b.get_scroll_end() + 1);
        return;
    };
    // (until it's done, the row says it isn't: a chat saved midway still makes sense to the model)
    let row = push_call_row(a, &c, "This wasn't finished.");
    let j = a.job.as_mut().unwrap();
    j.row = row;
    j.since = Instant::now();
    update_row(a, done);
    update_row(a, row);
    let cancel = a.job.as_ref().unwrap().cancel.clone();
    let args: serde_json::Value = serde_json::from_str(c.args.as_str()).unwrap_or_default();
    let err = |a: &mut App, e: String| finish(a, &cancel, Err(e));
    match c.name.as_str() {
        tools::CLOCK | tools::CALC if !a.settings.ext.small_tools => err(a, "it's turned off in Settings".into()),
        tools::CLOCK | tools::CALC => {
            let r = if c.name == tools::CLOCK {
                calc::clock(args["date"].as_str().unwrap_or(""))
            } else {
                // (some models send a bare number)
                let q = args["expression"].as_str().map(str::to_string).unwrap_or_else(|| args["expression"].to_string());
                calc::calculate(&q).map(|v| format!("{} = {v}", q.trim().trim_end_matches('=').trim()))
            };
            finish(a, &cancel, r.map(|t| Done { text: SecureText::from_str(&t), images: Vec::new(), prompt: None }));
        }
        tools::INFO => {
            let t = about_chat(a);
            finish(a, &cancel, Ok(Done { text: SecureText::from_str(&t), images: Vec::new(), prompt: None }));
        }
        tools::WEB | tools::READ if !(a.session.search && a.search == crate::SearchState::On) => err(a, "web search is off in this chat".into()),
        tools::WEB | tools::READ => {
            let read = c.name == tools::READ;
            if files::web_asks(a) {
                files::ask_web(a, row, &args, read, &cancel);
            } else {
                look_online(a, row, read, &args, cancel);
            }
        }
        tools::SUB if !a.settings.ext.subagents => err(a, "subagents are turned off in Settings".into()),
        tools::SUB => match crate::subagents::call(a, row, &args, &cancel) {
            Ok(Some(t)) => finish(a, &cancel, Ok(Done { text: SecureText::from_str(&t), images: Vec::new(), prompt: None })),
            Ok(None) => {}
            Err(e) => err(a, e),
        },
        tools::RUN if !(a.settings.ext.run_code && a.settings.ext.run_tool) => err(a, "running code is turned off in Settings".into()),
        tools::RUN => {
            let lang = crate::code::runs_as(args["language"].as_str().unwrap_or("python"));
            let code = args["code"].as_str().unwrap_or("").to_string();
            if code.trim().is_empty() || lang.is_empty() || lang == "html" {
                err(a, "it needs a language (python) and the code".into());
                return;
            }
            let e = &a.settings.ext;
            let act = if e.run_on_pc { files::Act::CodeHere } else if e.run_net { files::Act::CodeOnline } else { files::Act::Code };
            let rule = files::rule(files::perm(a), act);
            if rule == files::Rule::No {
                err(a, "this chat is read only. The user can change that under Permissions".into());
                return;
            }
            a.session.messages[row].made = Some(SecureText::from_str(&format!("{lang}\n{code}")));
            update_row(a, row);
            if rule == files::Rule::Ask {
                say(&cancel, "Waiting for you to allow the code…");
                ask_run(a, Some((row, cancel)));
                let b = a.ui.global::<Bridge>();
                b.set_scroll_end(b.get_scroll_end() + 1);
            } else {
                run_it(a, row, cancel);
            }
        }
        n if files::is_tool(n) => files::call(a, row, n, &args, &cancel),
        tools::IMAGE | tools::SPEECH if a.made >= MAX_MADE => err(a, format!("at most {MAX_MADE} pictures and clips fit in one reply. Answer the user now")),
        // (several asked for at once, though the user wanted one)
        tools::IMAGE | tools::SPEECH if a.made > 0 && !wants_several(a) => err(a, "the user asked for one, and has it. Don't make another; answer them now".into()),
        tools::IMAGE => match ImageAsk::from_call(&args) {
            Ok(mut ask) => {
                // (a picture came with the message, and the model didn't say what it's for: it's to be changed)
                if args["change"].is_null() && can_change(a) && a.session.messages[..row].iter().rev().find(|m| m.role == Role::User && m.aside.is_none()).is_some_and(|m| !m.images.is_empty()) {
                    ask.edit = true;
                }
                let inputs = if ask.edit { inputs_before(a, row) } else { Vec::new() };
                if ask.edit && (inputs.is_empty() || !can_change(a)) {
                    err(a, if inputs.is_empty() { "there's no picture in this chat to change".into() } else { NO_CHANGE.into() });
                    return;
                }
                a.made += 1;
                start_pictures(a, row, ask, 1, inputs);
            }
            Err(e) => err(a, e),
        },
        tools::SPEECH => match SpeechAsk::from_call(&args) {
            Ok(ask) => {
                a.made += 1;
                start_speech(a, row, ask);
            }
            Err(e) => err(a, e),
        },
        other => crate::addons::call(a, row, other, &args, &cancel),
    }
}

/// Search the web, or open a page, for the call in row `row`.
pub fn look_online(a: &mut App, row: usize, read: bool, args: &serde_json::Value, cancel: Arc<AtomicBool>) {
    let q = args[if read { "url" } else { "query" }].as_str().unwrap_or("").to_string();
    if read && !page_given(a, &q) {
        return finish(a, &cancel, Err("only links the user gave, or that a search or another page brought, can be opened. Search for it first.".into()));
    }
    say(&cancel, &if read { format!("Reading {q}…") } else { format!("Searching the web for “{q}”…") });
    let part = args["part"].as_u64().unwrap_or(1) as usize;
    let set = a.settings.clone();
    crate::seats::spawn(move || {
        let r = if read { search::read_page(&set, &q, part) } else { search::search(&set, &q) };
        crate::later(move |a| {
            if !mine(a, &cancel) {
                return;
            }
            if r.as_ref().is_ok_and(|f| f.stand_in) && !search::standing_in() {
                crate::stood_in(a);
            }
            let r = r.map(|found| {
                a.session.messages[row].links = found.links;
                Done { text: found.text, images: Vec::new(), prompt: None }
            });
            finish(a, &cancel, r);
        });
    });
}

/// A subagent the model waits for is done.
pub fn errand_done(a: &mut App, cancel: &Arc<AtomicBool>, r: Result<crate::subagents::Look, String>) {
    if !mine(a, cancel) {
        return;
    }
    let row = a.job.as_ref().unwrap().row;
    let r = r.map(|l| {
        let m = &mut a.session.messages[row];
        crate::subagents::settle(m, l);
        Done { text: m.content.clone(), images: Vec::new(), prompt: None }
    });
    finish(a, cancel, r);
}

// ---- running code ----------------------------------------------------------------------------------------------

/// Code of the model's that waits for the user's yes (None: nothing waits).
fn ask_run(a: &mut App, wait: Option<(usize, Arc<AtomicBool>)>) {
    let b = a.ui.global::<Bridge>();
    b.set_run_ask(wait.as_ref().map(|w| w.0 as i32).unwrap_or(-1));
    b.set_run_ask_title("".into());
    a.remote_dirty = true;
    a.run_wait = wait;
}

/// The end of a call to an add-on's tool.
pub fn tool_done(a: &mut App, cancel: &Arc<AtomicBool>, r: Result<Done, String>) {
    finish(a, cancel, r);
}

/// What an add-on wants to do waits for the user's yes: `made` (a language, then what will change) is shown with the
/// question. False when the reply was stopped meanwhile.
pub fn ask_tool(a: &mut App, row: usize, cancel: &Arc<AtomicBool>, made: &str, title: &str, note: &str) -> bool {
    if !mine(a, cancel) {
        return false;
    }
    a.session.messages[row].made = Some(SecureText::from_str(made));
    update_row(a, row);
    say(cancel, "Waiting for you to allow it…");
    ask_run(a, Some((row, cancel.clone())));
    let b = a.ui.global::<Bridge>();
    b.set_run_ask_title(title.into());
    b.set_run_ask_note(note.into());
    b.set_scroll_end(b.get_scroll_end() + 1);
    true
}

/// The user's answer to that.
pub fn allow_run(a: &mut App, yes: bool) {
    let Some((row, cancel)) = a.run_wait.take() else { return };
    ask_run(a, None);
    if !mine(a, &cancel) {
        return;
    }
    let name = a.session.messages[row].tool_name.as_str();
    if crate::addons::is_tool(name) {
        crate::addons::answered(a, row, cancel, yes);
    } else if files::may_wait(name) {
        files::answered(a, row, cancel, yes);
    } else if yes {
        run_it(a, row, cancel);
    } else {
        a.run_denied = true;
        finish(a, &cancel, Err("the user didn't allow it. Go on without running code".into()));
    }
}

/// Run the code of row `row` (its `made`: the language, then the program).
fn run_it(a: &mut App, row: usize, cancel: Arc<AtomicBool>) {
    let Some(made) = a.session.messages[row].made.clone() else { return };
    let mut how = crate::runner::How::of(&a.settings.ext);
    let dirs = a.session.dirs.clone();
    say(&cancel, "Running the code…");
    crate::seats::spawn(move || {
        let (lang, code) = made.as_str().split_once('\n').unwrap_or(("", ""));
        how.dirs = files::roots(&dirs);
        let r = crate::runner::run(&how, lang, code, &cancel).map(|r| Done { text: SecureText::from_str(&r.text()), images: Vec::new(), prompt: None });
        crate::later(move |a| finish(a, &cancel, r));
    });
}

/// The Run button of a code block. What it prints is shown, but only the user hands it to the model.
pub fn run_code(a: &mut App, code: &str, lang: &str) {
    if !a.settings.ext.run_code || a.closing {
        return;
    }
    if crate::busy(a) {
        flash(a, "Wait for what's running (or stop it) first");
        return;
    }
    let lang = crate::code::runs_as(lang);
    if lang.is_empty() || lang == "html" {
        return;
    }
    let mut m = Message::new(Role::Assistant, "");
    m.aside = Some("Output".into());
    m.made = Some(SecureText::from_str(&format!("{lang}\n{code}")));
    a.session.messages.push(m);
    let i = a.session.messages.len() - 1;
    let cancel = begin(a, i, None, "Running the code…".into());
    push_row(a, i);
    let b = a.ui.global::<Bridge>();
    b.set_scroll_end(b.get_scroll_end() + 1);
    run_it(a, i, cancel);
}

/// Put what a program printed in the message box, to send it.
pub fn use_output(a: &mut App, index: usize) {
    if let Some(m) = a.session.messages.get(index) {
        let t = format!("The code's output:\n\n{}", m.content.as_str());
        fill(a, &t);
    }
}

pub fn show_page(a: &mut App, html: &str) {
    if !a.settings.ext.html {
        return;
    }
    match crate::runner::preview(html, a.settings.ext.html_net) {
        Ok(url) => {
            tr("page shown");
            #[cfg(feature = "trace")]
            crate::trace_line(format!("[html] {url}"));
            if std::env::var_os("QWKCHAT_TEST").is_none() || !cfg!(feature = "trace") {
                crate::ui::open_url(&url);
            }
            flash(a, "Opened in your browser");
        }
        Err(e) => banner(a, "error", &format!("The page couldn't be shown ({e}).")),
    }
}

/// Is everything there to run code? Looked up when Settings shows it.
pub fn check_runner(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    if !a.settings.ext.run_code || a.settings.ext.run_on_pc {
        b.set_run_state(SharedString::new());
        return;
    }
    if b.get_run_busy() {
        return;
    }
    b.set_run_state(s("Looking for Docker…"));
    let how = crate::runner::How::of(&a.settings.ext);
    crate::seats::spawn(move || {
        let r = crate::runner::ready(&how);
        crate::later(move |a| {
            let b = a.ui.global::<Bridge>();
            let missing = r.as_ref().is_err_and(|e| e.contains("isn't on this PC yet"));
            b.set_run_no_image(missing);
            b.set_run_state(match r {
                Ok(()) => "Ready.".into(),
                Err(_) if missing => "The container image with Python isn't on this PC yet.".into(),
                Err(e) => e.into(),
            });
        });
    });
}

pub fn get_run_image(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    if b.get_run_busy() {
        return;
    }
    b.set_run_busy(true);
    let how = crate::runner::How::of(&a.settings.ext);
    b.set_run_state(format!("Downloading {}…", how.image).into());
    crate::seats::spawn(move || {
        let r = crate::runner::get_image(&how);
        crate::later(move |a| {
            a.ui.global::<Bridge>().set_run_busy(false);
            match r {
                Ok(()) => check_runner(a),
                Err(e) => a.ui.global::<Bridge>().set_run_state(format!("The download failed: {e}").into()),
            }
        });
    });
}

/// One of the switches and choices for code and pages.
pub fn set_run(a: &mut App, key: &str, value: &str) {
    let on = value == "on";
    let e = &mut a.settings.ext;
    match key {
        "run" => e.run_code = on,
        "tool" => e.run_tool = on,
        "perm" => {
            if let Some(p) = files::Perm::from_key(value) {
                e.perm = p.kept();
            }
        }
        "pc" => e.run_on_pc = on,
        "net" => e.run_net = on,
        "image" => e.run_image = value.trim().chars().filter(|c| c.is_ascii_alphanumeric() || "./:@-_".contains(*c)).take(200).collect(),
        "secs" => e.run_secs = value.parse().unwrap_or(30).clamp(5, 600),
        "html" => e.html = on,
        "html-net" => e.html_net = on,
        "subagents" => e.subagents = on,
        _ => return,
    }
    save(a);
    if matches!(key, "run" | "pc" | "image") {
        check_runner(a);
    }
}

// ---- pictures ------------------------------------------------------------------------------------------------

/// The image model to use: the one asked for, the agent's, the one chosen in Settings, else the tray's first.
pub fn image_model(a: &App, ask: Option<&str>) -> Option<String> {
    let models = of_kind(a, "image");
    let agent = &a.agents.for_chat(&a.session.agent).image_model;
    let wants = [ask.unwrap_or(agent), &a.settings.ext.image_model];
    wants.into_iter().find_map(|w| models.iter().find(|m| m.id == w)).or(models.iter().find(|m| m.on.is_empty())).or(models.first()).map(|m| m.id.clone())
}

/// The tray's workflow file for pictures (None: unknown, e.g. an older tray).
fn workflow_file(a: &App) -> Option<std::path::PathBuf> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(server::launcher_dir().join("tray-settings.json")).ok()?).ok()?;
    let dir = v["comfy_workflows"].as_str().filter(|d| !d.is_empty())?;
    let name = if a.settings.ext.image_workflow.is_empty() { v["comfy_workflow"].as_str().unwrap_or("default").to_string() } else { a.settings.ext.image_workflow.clone() };
    Some(std::path::Path::new(dir).join(format!("{name}.json")))
}

/// The tray's own workflow, and all there are: the ones that draw something new, and the ones that change a picture
/// (they take one: {{image}}).
pub fn kinds(a: &App) -> (String, Vec<String>, Vec<String>) {
    let _ = a;
    let v: serde_json::Value = std::fs::read_to_string(server::launcher_dir().join("tray-settings.json")).ok().and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok()).unwrap_or_default();
    let usual = v["comfy_workflow"].as_str().unwrap_or("default").to_string();
    let (mut draw, mut edit) = (Vec::new(), Vec::new());
    for f in std::fs::read_dir(v["comfy_workflows"].as_str().unwrap_or("")).into_iter().flatten().flatten() {
        let Some(n) = f.file_name().to_str().and_then(|n| n.strip_suffix(".json").map(str::to_string)) else { continue };
        let takes = std::fs::read_to_string(f.path()).is_ok_and(|t| t.contains("{{image}}"));
        if takes { edit.push(n) } else { draw.push(n) }
    }
    draw.sort_by_key(|n| n.to_lowercase());
    edit.sort_by_key(|n| n.to_lowercase());
    (usual, draw, edit)
}

/// The image model and workflow for this picture: one that draws for a new one, one that takes pictures for a change,
/// whatever is picked in Settings. (`by_model`: the model named the workflow, and may have named the wrong one.)
fn fitting(a: &App, model: &str, asked: Option<&str>, edit: bool, by_model: bool) -> Result<(String, Option<String>), String> {
    // (only on the other PC: its name there says which workflow it is, and the ones here don't matter)
    if a.models.iter().any(|m| m.id == model && m.kind == "image" && !m.on.is_empty()) {
        return if edit { Err(NO_CHANGE.into()) } else { Ok((model.to_string(), None)) };
    }
    let (usual, draw, change) = kinds(a);
    if draw.is_empty() && change.is_empty() {
        // (an image app without workflow files, or an older tray)
        return Ok((model.to_string(), asked.map(str::to_string).or((!a.settings.ext.image_workflow.is_empty()).then(|| a.settings.ext.image_workflow.clone()))));
    }
    pick_flow(a.settings.ext.image_workflow.as_str(), a.settings.ext.edit_workflow.as_str(), &usual, &draw, &change, model, asked, edit, by_model)
}

#[allow(clippy::too_many_arguments)]
fn pick_flow(own_draw: &str, own_edit: &str, usual: &str, draw: &[String], change: &[String], model: &str, asked: Option<&str>, edit: bool, by_model: bool) -> Result<(String, Option<String>), String> {
    let (right, wrong) = if edit { (change, draw) } else { (draw, change) };
    let has = |l: &[String], n: &str| l.iter().any(|x| x.eq_ignore_ascii_case(n));
    // "comfyui:quick": a model that is one workflow
    let (app, bound) = model.split_once(':').map_or((model, None), |(a, b)| (a, Some(b)));
    let known = bound.is_none_or(|b| has(right, b) || has(wrong, b));
    if !known {
        return Ok((model.to_string(), asked.map(str::to_string)));
    }
    if let Some(n) = asked.filter(|n| !by_model || has(right, n)) {
        if has(wrong, n) {
            return Err(if edit { format!("the workflow “{n}” only draws new pictures, it can't change one") } else { format!("the workflow “{n}” changes pictures: add one to change, or pick another workflow") });
        }
        return Ok((app.to_string(), Some(n.to_string())));
    }
    if let Some(b) = bound.filter(|b| has(right, b)) {
        return Ok((format!("{app}:{b}"), None));
    }
    let own = if edit { own_edit } else { own_draw };
    if !own.is_empty() && has(right, own) {
        return Ok((app.to_string(), Some(own.to_string())));
    }
    if has(right, usual) {
        // (the tray's own choice: nothing needs saying)
        return Ok((app.to_string(), None));
    }
    match right.first() {
        Some(n) => Ok((app.to_string(), Some(n.clone()))),
        None if edit => Err("there's no workflow that changes pictures: it needs {{image}} in it (Settings › Pictures & voice › Workflow › Add a workflow)".into()),
        None => Err("every workflow there is changes a picture, none draws a new one (Settings › Pictures & voice › Workflow › Add a workflow)".into()),
    }
}

/// For the model: the workflows it can choose from, when there's a choice.
pub fn flows_for_model(a: &App) -> (Vec<String>, Vec<String>) {
    let (_, draw, edit) = kinds(a);
    (draw, if can_change(a) { edit } else { Vec::new() })
}

/// The workflows there are to pick from: for new pictures, or for changes.
fn workflows(a: &App, edit: bool) -> Vec<PickItem> {
    let (usual, draw, change) = kinds(a);
    let names = if edit { change } else { draw };
    let own = if edit { &a.settings.ext.edit_workflow } else { &a.settings.ext.image_workflow };
    let first = if names.contains(&usual) { format!("QwkTray's default ({usual})") } else { names.first().map_or("None yet".to_string(), |n| format!("Automatic ({n})")) };
    let mut out = vec![PickItem { id: s(""), name: first.into(), note: s("") }];
    out.extend(names.iter().map(|n| PickItem { id: n.as_str().into(), name: n.as_str().into(), note: s("") }));
    if !own.is_empty() && !names.contains(own) {
        out.push(PickItem { id: own.as_str().into(), name: own.as_str().into(), note: s("not usable here") });
    }
    out
}

/// Open the folder the workflows are in.
pub fn open_workflows(a: &mut App) {
    match workflow_file(a).and_then(|f| f.parent().map(|p| p.to_path_buf())).filter(|d| d.is_dir()) {
        Some(d) => crate::ui::open_url(&d.display().to_string()),
        None => flash(a, "QwkTray has no folder for workflows set (its Settings › Pictures)"),
    }
}

/// The chat's latest picture, as it was asked for.
fn last_picture(a: &App) -> Option<ImageAsk> {
    a.session.messages.iter().rev().filter_map(|m| m.made.as_ref()?.as_str().strip_prefix("/image ")).find_map(|c| ImageAsk::parse(c, None).ok())
}

pub fn has_picture(a: &App) -> bool {
    last_picture(a).is_some()
}

/// `/image …`, or what a phone sends on the Pictures page.
pub fn picture_asked(a: &mut App, arg: &str, typed: &str) -> bool {
    if !can_image(a) {
        banner(a, "error", "Pictures are made through QwkTray's gateway, which isn't running or has no image model (ComfyUI) set up.");
        return false;
    }
    let ask = match ImageAsk::parse(arg, last_picture(a).as_ref()) {
        Ok(x) => x,
        Err(e) => {
            flash(a, &e);
            return false;
        }
    };
    make_pictures(a, ask, typed)
}

/// Make what's asked for, from the pictures in the box if there are any. False: it couldn't start.
pub fn make_pictures(a: &mut App, ask: ImageAsk, typed: &str) -> bool {
    let inputs = if a.attachments.is_empty() && ask.edit { inputs_before(a, usize::MAX) } else { a.attachments.clone() };
    if ask.edit && inputs.is_empty() {
        flash(a, "There's no picture to change yet: add one, or make one first");
        return false;
    }
    make_from(a, ask, typed, inputs)
}

fn make_from(a: &mut App, mut ask: ImageAsk, typed: &str, inputs: Vec<Picture>) -> bool {
    if !can_image(a) {
        banner(a, "error", "Pictures are made through QwkTray's gateway, which isn't running or has no image model (ComfyUI) set up.");
        return false;
    }
    ask.edit = !inputs.is_empty();
    if ask.edit && !can_change(a) {
        banner(a, "error", NO_CHANGE);
        return false;
    }
    if inputs.len() > MAX_INPUTS {
        banner(a, "error", &format!("At most {MAX_INPUTS} pictures can be used at once: remove some first."));
        return false;
    }
    a.attachments.clear();
    let count = ask.count.unwrap_or(if a.session.compose == Compose::Picture { a.image_count } else { 1 });
    let row = start_rows(a, typed, "Pictures", if ask.edit { "Changing the picture…" } else { "Making a picture…" });
    // (they stay with the words that go with them: for Again, and to see what it came from)
    a.session.messages[row - 1].images = inputs.clone();
    a.remote_pics_dirty = true;
    update_row(a, row - 1);
    crate::sync_composer(a);
    start_pictures(a, row, ask, count, inputs);
    true
}

/// While a picture is made: say how far it is and show it so far, as the gateway tells (some image apps and older
/// trays don't).
fn follow(port: u16, job: String, what: String, cancel: Arc<AtomicBool>, done: Arc<AtomicBool>) {
    crate::seats::spawn(move || {
        let over = || done.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst);
        let mut shown = what.clone();
        let mut looks = 0;
        while !over() {
            std::thread::sleep(Duration::from_millis(500));
            let Some(j) = server::gateway_job(port, &job) else { continue };
            let now = progress(&what, &j.state, j.step, j.steps);
            if now != shown && !over() {
                say(&cancel, &now);
                shown = now;
            }
            if j.previews > looks {
                looks = j.previews;
                let raw = server::gateway_preview(port, &job);
                let look = raw.as_ref().and_then(|b| attach::pixels(b.as_bytes()));
                let (c, d) = (cancel.clone(), done.clone());
                crate::later(move |a| {
                    if let Some(t) = look.filter(|_| mine(a, &c) && !d.load(Ordering::SeqCst)) {
                        let b = a.ui.global::<Bridge>();
                        b.set_preview(t.to_slint());
                        b.set_has_preview(true);
                        if a.seat != 0 {
                            a.hub.set_preview(raw.unwrap_or_default());
                            a.preview_no += 1;
                            a.remote_dirty = true;
                        }
                    }
                });
            }
        }
    });
}

/// Nothing is being drawn (anymore).
fn no_preview(a: &App) {
    let b = a.ui.global::<Bridge>();
    if b.get_has_preview() {
        b.set_has_preview(false);
        b.set_preview(Default::default());
        a.hub.set_preview(SecureBuf::new());
    }
}

fn progress(what: &str, state: &str, step: u64, steps: u64) -> String {
    // ("waiting" is also the image app starting up, so it says nothing more)
    if state == "drawing" && steps > 0 && step > 0 { format!("{what} step {step} of {steps} ·") } else { what.to_string() }
}

/// How many pictures one can start from.
const MAX_INPUTS: usize = 4;
const NO_CHANGE: &str = "Changing pictures needs a newer QwkTray and a ComfyUI workflow that takes pictures ({{image}} in it).";

struct ImageWork {
    inputs: Vec<Picture>,
    room: Room,
    model: String,
    ask: ImageAsk,
    size: String,
    count: u32,
}

impl ImageWork {
    /// Make them one by one, handing each over as it comes. Returns the seeds.
    fn run(&self, cancel: &Arc<AtomicBool>, got: &dyn Fn(Picture)) -> Result<Vec<u64>, String> {
        let room = swap::make_room(&self.room, &self.model, self.ask.workflow.as_deref().unwrap_or(""), &swap::flag(cancel), &|t| say(cancel, t));
        // "comfyui", or "comfyui on Laptop"
        let with = format!("{}{}", self.model, room.place());
        crate::later(move |a| swap::gone(a, &room.gone));
        let mut seeds = Vec::new();
        for k in 0..self.count {
            if cancel.load(Ordering::SeqCst) {
                return Err("stopped".into());
            }
            let what = if self.count > 1 { format!("Making picture {} of {} with {}…", k + 1, self.count, with) } else if self.inputs.is_empty() { format!("Making a picture with {with}…") } else { format!("Changing the picture with {with}…") };
            say(cancel, &what);
            let mut id = [0u8; 12];
            let _ = getrandom::fill(&mut id);
            let job: String = id.iter().map(|b| format!("{b:02x}")).collect();
            let q = &self.ask;
            let mut body = serde_json::json!({ "model": self.model, "prompt": q.prompt, "size": self.size, "n": 1, "job": job });
            let mut put = |key: &str, v: Option<serde_json::Value>| {
                if let Some(v) = v {
                    body[key] = v;
                }
            };
            put("seed", q.seed.map(|s| s.wrapping_add(k as u64).into()));
            put("steps", q.steps.map(Into::into));
            put("guidance", q.cfg.map(Into::into));
            put("negative_prompt", q.avoid.clone().map(Into::into));
            put("workflow", q.workflow.clone().map(Into::into));
            let mut req = SecureBuf::with_capacity(q.prompt.len() + 1024 + self.inputs.iter().map(|p| p.data.len() * 4 / 3 + 8).sum::<usize>());
            let _ = serde_json::to_writer(&mut req, &body);
            drop(body);
            if !self.inputs.is_empty() {
                let mut with = SecureBuf::with_capacity(req.len() + 64 + self.inputs.iter().map(|p| p.data.len() * 4 / 3 + 8).sum::<usize>());
                with.extend(b"{\"images\":[");
                for (n, p) in self.inputs.iter().enumerate() {
                    with.extend(if n > 0 { b",\"" } else { b"\"" });
                    attach::base64_into(p.data.as_bytes(), &mut with);
                    with.push(b'"');
                }
                with.extend(b"],");
                with.extend(&req.as_bytes()[1..]);
                req = with;
            }
            let done = Arc::new(AtomicBool::new(false));
            follow(self.room.port, job, what, cancel.clone(), done.clone());
            let out = server::gateway_post(self.room.port, "/v1/images/generations", req.as_bytes(), Duration::from_secs(16 * 60), Some(cancel));
            done.store(true, Ordering::SeqCst);
            let out = out?;
            let (pics, seed) = pictures_from(out.as_bytes())?;
            pics.into_iter().for_each(got);
            seeds.extend(seed);
        }
        Ok(seeds)
    }
}

fn start_pictures(a: &mut App, row: usize, mut ask: ImageAsk, count: u32, inputs: Vec<Picture>) {
    let cancel = a.job.as_ref().unwrap().cancel.clone();
    let (Some(room), Some(model)) = (swap::room(a), image_model(a, None)) else {
        finish(a, &cancel, Err("QwkTray's gateway isn't running or has no image model".into()));
        return;
    };
    used(a, &model);
    let (model, flow) = match fitting(a, &model, ask.workflow.as_deref(), !inputs.is_empty(), a.job.as_ref().unwrap().call_row.is_some()) {
        Ok(x) => x,
        Err(e) => {
            finish(a, &cancel, Err(e));
            return;
        }
    };
    ask.workflow = flow;
    let size = ask.size.clone().unwrap_or_else(|| a.settings.ext.image_size.clone());
    a.job.as_mut().unwrap().picture = Some((room.port, model.clone(), ask.prompt.clone()));
    a.session.messages[row].made = Some(SecureText::from_str(&ask.command(None)));
    // (the row knows now that a picture is coming, and shows it as it's drawn)
    update_row(a, row);
    let tool = a.job.as_ref().unwrap().call_row.is_some();
    let work = ImageWork { inputs, room, model, ask, size, count };
    crate::seats::spawn(move || {
        let c = cancel.clone();
        let r = work.run(&cancel, &move |p| {
            let c = c.clone();
            crate::later(move |a| {
                if mine(a, &c) {
                    no_preview(a);
                    a.session.messages[row].images.push(p);
                    a.remote_pics_dirty = true;
                    update_row(a, row);
                    let b = a.ui.global::<Bridge>();
                    b.set_scroll_end(b.get_scroll_end() + 1);
                }
            });
        });
        crate::later(move |a| {
            let r = r.map(|seeds| {
                // with its seed, so Edit can change a detail and keep the rest
                if let (true, [seed], Some(m)) = (mine(a, &cancel), seeds.as_slice(), a.session.messages.get_mut(row)) {
                    m.made = Some(SecureText::from_str(&work.ask.command(Some(*seed))));
                }
                let list = seeds.iter().map(u64::to_string).collect::<Vec<_>>().join(", ");
                let seed = if seeds.is_empty() { String::new() } else { format!(" · seed{} {list}", if seeds.len() > 1 { "s" } else { "" }) };
                let text = if !work.inputs.is_empty() {
                    if tool { "Done: the picture was changed and the user sees the new one in the chat. You can't see it yourself. Don't make it again; answer the user now.".into() } else { format!("*Changed with {}{seed}.*", work.model) }
                } else if tool {
                    format!("Done: the picture was made ({}) and the user sees it in the chat. You can't see it yourself. Don't make it again; answer the user now.", work.size)
                } else {
                    format!("*Made with {} · {}{seed}.*", work.model, work.size.replace('x', " × "))
                };
                Done { text: SecureText::from_str(&text), images: Vec::new(), prompt: None }
            });
            finish(a, &cancel, r);
        });
    });
}

fn pictures_from(bytes: &[u8]) -> Result<(Vec<Picture>, Option<u64>), String> {
    use base64::Engine;
    let v: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| "the gateway's answer wasn't readable".to_string())?;
    let mut images = Vec::new();
    for d in v["data"].as_array().into_iter().flatten() {
        let raw = base64::engine::general_purpose::STANDARD.decode(d["b64_json"].as_str().unwrap_or("")).map_err(|_| "a picture in the answer wasn't readable".to_string())?;
        let mut buf = SecureBuf::with_capacity(raw.len());
        buf.extend(&raw);
        drop(raw);
        images.push(attach::from_bytes_as(buf.as_bytes(), true)?);
    }
    if images.is_empty() {
        return Err("the image app made no picture".into());
    }
    Ok((images, v["seed"].as_u64()))
}

fn save_file(a: &mut App, mime: &str, data: &SecureBuf) {
    attach::save(a, mime, data, |a, path, r| match r {
        Ok(()) => flash(a, &format!("Saved to {}", path.display())),
        Err(e) => banner(a, "error", &format!("Couldn't save it ({e}).")),
    });
}

/// Save a picture of message `index` where the user picks.
pub fn save_picture(a: &mut App, index: usize, k: usize) {
    if let Some(p) = a.session.messages.get(index).and_then(|m| m.images.get(k)).cloned() {
        save_file(a, p.mime, &p.data);
    }
}

pub fn save_clip(a: &mut App, index: usize) {
    if let Some(c) = a.session.messages.get(index).and_then(|m| m.clip.clone()) {
        save_file(a, "audio/wav", &c.wav);
    }
}

/// Again: the same prompt with a new seed, or the same words said anew.
pub fn again(a: &mut App, index: usize) {
    let Some(cmd) = a.session.messages.get(index).and_then(|m| m.made.clone()) else { return };
    if crate::busy(a) || a.closing {
        flash(a, "Wait for this to finish (or stop it) first");
        return;
    }
    let cmd = cmd.as_str();
    if let Some(arg) = cmd.strip_prefix("/image ") {
        let Ok(ask) = ImageAsk::parse(arg, None) else { return };
        let ask = ImageAsk { seed: None, ..ask };
        let cmd = ask.command(None);
        if ask.edit {
            // (from the same pictures as then, not from the result)
            let inputs = inputs_before(a, index);
            if inputs.is_empty() {
                flash(a, "The picture it came from isn't here anymore");
            } else {
                make_from(a, ask, &cmd, inputs);
            }
            return;
        }
        run_command(a, "image", cmd.strip_prefix("/image ").unwrap_or(""), &cmd);
    } else if let Some(arg) = cmd.strip_prefix("/speak ") {
        run_command(a, "speak", arg, cmd);
    }
}

/// Edit: the command that made it, in the message box (or in the page's own boxes).
pub fn edit_made(a: &mut App, index: usize) {
    if let Some(cmd) = a.session.messages.get(index).and_then(|m| m.made.clone()) {
        if cmd.as_str().split_whitespace().any(|w| w == "--edit") {
            a.attachments = inputs_before(a, index);
            crate::sync_composer(a);
        }
        if a.session.compose == Compose::Chat { fill(a, cmd.as_str()) } else { crate::pages::edit(a, cmd.as_str()) }
    }
}

// ---- speech ---------------------------------------------------------------------------------------------------

/// The voice model to use, if the tray has it: the one asked for, the agent's, the one chosen in Settings; else
/// the tray's default, else its first.
pub fn voice_model(a: &App, ask: Option<&str>) -> Option<String> {
    let voices = of_kind(a, "voice");
    let agent = &a.agents.for_chat(&a.session.agent).voice_model;
    let own = if a.session.voice_model.is_empty() { agent } else { &a.session.voice_model };
    let wants = [ask.unwrap_or(own), &a.settings.ext.voice_model];
    if let Some(m) = wants.into_iter().find_map(|w| voices.iter().find(|m| m.id == w)) {
        return Some(m.id.clone());
    }
    let def = server::tray_default_voice();
    voices.iter().find(|m| m.id == def).or(voices.iter().find(|m| m.on.is_empty())).or(voices.first()).map(|m| m.id.clone())
}

/// A reply's text as it should be spoken: paragraphs, headings and list items; code and tables are skipped.
pub fn speech_text(md: &str) -> String {
    use crate::markdown::Kind as K;
    let mut out = String::new();
    for b in crate::markdown::parse(&voices::actions(md)) {
        let t = match b.kind {
            K::Para | K::Heading(_) | K::Item(_) => b.text.plain.trim().to_string(),
            _ => String::new(),
        };
        if t.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&t);
        if !t.ends_with(['.', '!', '?', ':', ';']) {
            out.push('.');
        }
        if out.len() > 20_000 {
            break;
        }
    }
    out
}

/// Pieces of up to about `max` characters, split after sentences (or lines, or words when one is longer).
pub fn chunks(text: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut sentence = String::new();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.trim().is_empty() {
            out.push(cur.trim().to_string());
        }
        cur.clear();
    };
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        sentence.push(c);
        let end = c == '\n' || (matches!(c, '.' | '!' | '?') && chars.peek().is_none_or(|n| n.is_whitespace()));
        if end || chars.peek().is_none() {
            if cur.len() + sentence.len() > max {
                flush(&mut cur, &mut out);
            }
            if sentence.len() > max {
                for w in sentence.split_whitespace() {
                    if cur.len() + w.len() + 1 > max {
                        flush(&mut cur, &mut out);
                    }
                    cur.push_str(w);
                    cur.push(' ');
                }
            } else {
                cur.push_str(&sentence);
            }
            sentence.clear();
        }
    }
    flush(&mut cur, &mut out);
    out
}

/// Something to say, and the message it belongs to.
pub type Part = (usize, SecureText);

/// Which voice speaks in this chat, and how it's delivered: what was asked for, else the chat's, its agent's, or
/// Settings'.
pub fn who(a: &App, ask: &SpeechAsk) -> (Who, String) {
    use voices::Say;
    if let (Some(w), None) = (a.stage.voice(), &ask.voice) {
        return w;
    }
    let e = &a.settings.ext;
    let agent = a.agents.for_chat(&a.session.agent);
    // (a voice typed by its name in the library)
    let asked = ask.voice.as_deref().map(|v| a.voices.by_name(v).unwrap_or(v));
    let mut from: Vec<Say> = asked.map(|v| Say { voice: v, style: "" }).into_iter().collect();
    from.extend([Say { voice: &a.session.voice, style: "" }, Say { voice: &agent.voice_name, style: &agent.voice_style }, Say { voice: &e.voice_name, style: &e.voice_style }]);
    voices::choose(&from, ask.style.as_deref(), &|v| a.voices.has(v))
}

pub struct SpeechWork {
    room: Room,
    model: String,
    who: Who,
    delivery: String,
    designed: voices::Designed,
}

impl SpeechWork {
    pub fn new(a: &App, ask: &SpeechAsk) -> Option<SpeechWork> {
        let (who, delivery) = who(a, ask);
        Some(SpeechWork { room: swap::room(a)?, model: voice_model(a, ask.model.as_deref())?, who, delivery, designed: a.voices.designed.clone() })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// Load the voice model and let it take in the voice's sample, by speaking a word nobody hears.
    pub fn warm_up(&self) {
        let no = AtomicBool::new(false);
        let s = voices::Speech { port: self.room.port, model: &self.model, who: &self.who, delivery: &self.delivery };
        let _r = voices::sample_for(&s, &self.designed, &no, &|_| {}).and_then(|like| voices::speak(&s, like.as_ref(), "Hello.", 0.0, &no, &|_| {}));
        tr(&format!("voice warmed up: {:?}", _r.err()));
    }

    /// Tells this voice from others (what a kept sound was spoken with).
    fn by(&self) -> String {
        format!("{:016x}", crate::vault::mark(&format!("{}|{:?}|{}", self.model, self.who, self.delivery)))
    }

    /// Speak what comes in, sentence by sentence in the same voice, handing each piece over as it's done.
    fn run(&self, parts: Receiver<Part>, cancel: &AtomicBool, say: &dyn Fn(&str), got: &dyn Fn(usize, SecureBuf)) -> Result<(), String> {
        let named = if let Who::Server(name) = &self.who { name.as_str() } else { "" };
        let room = swap::make_room(&self.room, &self.model, named, &swap::flag(cancel), say);
        say(&format!("Speaking with {}{}…", self.model, room.place()));
        crate::later(move |a| swap::gone(a, &room.gone));
        let s = voices::Speech { port: self.room.port, model: &self.model, who: &self.who, delivery: &self.delivery };
        let like = voices::sample_for(&s, &self.designed, cancel, say)?;
        let mut first = true;
        while let Ok((index, text)) = parts.recv() {
            // (a short first piece, so it starts sooner)
            for mut piece in chunks(text.as_str(), if first { 160 } else { 320 }) {
                if cancel.load(Ordering::SeqCst) {
                    return Err("stopped".into());
                }
                let r = voices::speak(&s, like.as_ref(), &piece, if first { 0.6 } else { 0.25 }, cancel, &|wav| got(index, wav));
                piece.zeroize();
                r?;
                first = false;
            }
        }
        Ok(())
    }
}

/// All of a text at once, as [`SpeechWork::run`] takes it.
fn whole(index: usize, text: &str) -> Receiver<Part> {
    let (tx, rx) = channel();
    let _ = tx.send((index, SecureText::from_str(text)));
    rx
}

/// `/speak`, or the Speech page: the text given becomes a clip in the chat; with no text, the last reply
/// is read aloud.
pub fn speech_asked(a: &mut App, arg: &str, typed: &str) -> bool {
    if !can_speak(a) {
        banner(a, "error", "Speech goes through QwkTray's gateway, which isn't running or has no voice model set up.");
        return false;
    }
    let ask = match SpeechAsk::parse(arg) {
        Ok(x) => x,
        Err(e) => {
            flash(a, &e);
            return false;
        }
    };
    if let Some(m) = &ask.model {
        let voices = of_kind(a, "voice");
        if !voices.iter().any(|v| &v.id == m) {
            let list = voices.iter().map(|v| v.id.as_str()).collect::<Vec<_>>().join(", ");
            let text = format!("There's no voice model called {m}. There are: {list}");
            flash(a, &text);
            return false;
        }
    }
    if ask.text.is_empty() {
        match a.session.messages.iter().rposition(|m| m.role == Role::Assistant && m.aside.is_none() && !m.content.is_empty()) {
            Some(i) => {
                read_with(a, i, ask);
                return true;
            }
            None => {
                flash(a, "There's no reply to read yet: say what to speak, e.g. /speak Hello there");
                return false;
            }
        }
    }
    let row = start_rows(a, typed, "Speech", "Speaking…");
    start_speech(a, row, ask);
    true
}

fn start_speech(a: &mut App, row: usize, ask: SpeechAsk) {
    let cancel = a.job.as_ref().unwrap().cancel.clone();
    let made = ask.command();
    let Some(work) = SpeechWork::new(a, &ask) else {
        finish(a, &cancel, Err("QwkTray's gateway isn't running or has no voice model".into()));
        return;
    };
    used(a, &work.model);
    a.session.messages[row].made = Some(SecureText::from_str(&made));
    let tool = a.job.as_ref().unwrap().call_row.is_some();
    // played as it comes, unless it was asked for from a phone (it plays there)
    let sound = Some(start_player(a, row));
    let model = work.model.clone();
    let parts = whole(row, &ask.text);
    drop(ask);
    crate::seats::spawn(move || {
        let c = cancel.clone();
        let r = work.run(parts, &cancel, &|t| say(&cancel, t), &move |_, piece| {
            if let Some(tx) = &sound {
                let _ = tx.send(piece.clone());
            }
            let c = c.clone();
            crate::later(move |a| {
                if mine(a, &c) {
                    let m = &mut a.session.messages[row];
                    match &mut m.clip {
                        Some(clip) => clip.append(&piece),
                        None => m.clip = Some(Clip { wav: piece }),
                    }
                    update_row(a, row);
                }
            });
        });
        tr(&format!("speech made: {}", if r.is_ok() { "ok" } else { "error" }));
        crate::later(move |a| {
            if mine(a, &cancel) {
                a.remote_pics_dirty = true;
            }
            let text = if tool { "Done: it is being said aloud to the user, and the clip is in the chat.".to_string() } else { format!("*Spoken with {model}.*") };
            finish(a, &cancel, r.map(|_| Done { text: SecureText::from_str(&text), images: Vec::new(), prompt: None }));
        });
    });
}

/// Start playing for row `index` (what plays already stops): send it the pieces, drop it after the last.
fn start_player(a: &mut App, index: usize) -> std::sync::mpsc::Sender<SecureBuf> {
    stop_reading(a);
    let cancel = Arc::new(AtomicBool::new(false));
    a.reading = Some(Reading { index, cancel: cancel.clone(), heard: true });
    a.ui.global::<Bridge>().set_reading_index(index as i32);
    let c = cancel.clone();
    let ended = move || {
        tr("sound ended");
        crate::later(move |a| {
            if a.reading.as_ref().is_some_and(|r| Arc::ptr_eq(&r.cancel, &c)) {
                a.reading = None;
                a.ui.global::<Bridge>().set_reading_index(-1);
                crate::theater::quiet(a);
            }
        });
    };
    // (a device hears it itself: see `remote::Hub`)
    if a.seat != 0 { a.hub.clone().player(cancel, ended) } else { sound::player(cancel, ended) }
}

/// The speaker button of row `index`: play its clip or read the reply, or stop if it's the one playing.
pub fn toggle_reading(a: &mut App, index: usize) {
    if a.reading.as_ref().is_some_and(|r| r.index == index) {
        stop_reading(a);
        return;
    }
    let voice = crate::theater::as_actor(a, index, |a| SpeechWork::new(a, &SpeechAsk::default())).map(|w| w.by());
    let Some(m) = a.session.messages.get(index) else { return };
    match &m.clip {
        // (read with another voice before: anew with this one)
        Some(c) if !m.is_reading() || voice.is_none_or(|v| v == m.heard) => {
            let wav = c.wav.clone();
            let _ = start_player(a, index).send(wav);
        }
        _ => read_aloud(a, index),
    }
}

/// Read a reply aloud. Unlike `/speak <text>` this adds nothing to the chat but its sound, kept to play it again.
pub fn read_aloud(a: &mut App, index: usize) {
    read_with(a, index, SpeechAsk::default());
}

fn read_with(a: &mut App, index: usize, ask: SpeechAsk) {
    let Some(m) = a.session.messages.get(index) else { return };
    let text = speech_text(m.content.as_str());
    if text.trim().is_empty() {
        flash(a, "Nothing to read aloud");
        return;
    }
    let Some(work) = crate::theater::as_actor(a, index, |a| SpeechWork::new(a, &ask)) else {
        banner(a, "error", "Reading aloud goes through QwkTray's gateway, which isn't running or has no voice model set up.");
        return;
    };
    flash(a, "Reading aloud…");
    read_parts(a, index, work, whole(index, &text));
}

/// Speak what comes through `parts`, starting at row `index`. Each reply keeps its sound once all of it was spoken.
pub fn read_parts(a: &mut App, index: usize, work: SpeechWork, parts: Receiver<Part>) -> Arc<AtomicBool> {
    used(a, &work.model);
    a.back.stop();
    let sound = start_player(a, index);
    let reading = a.reading.as_mut().unwrap();
    reading.heard = false;
    let cancel = reading.cancel.clone();
    let c = cancel.clone();
    let chat = a.session.id;
    crate::seats::spawn(move || {
        let kept: std::cell::RefCell<Vec<(usize, Clip)>> = Default::default();
        let at = std::cell::Cell::new(index);
        let quiet = std::cell::Cell::new(true);
        let r = work.run(parts, &cancel, &|t| {
            let t = t.to_string();
            crate::later(move |a| {
                if !crate::busy(a) {
                    flash(a, &t);
                }
            });
        }, &|i, piece| {
            if at.replace(i) != i || quiet.replace(false) {
                let c = cancel.clone();
                crate::later(move |a| {
                    if let Some(r) = a.reading.as_mut().filter(|r| Arc::ptr_eq(&r.cancel, &c)) {
                        r.index = i;
                        r.heard = true;
                        a.ui.global::<Bridge>().set_reading_index(i as i32);
                    }
                });
            }
            let mut k = kept.borrow_mut();
            match k.iter_mut().find(|k| k.0 == i) {
                Some(k) => k.1.append(&piece),
                None => k.push((i, Clip { wav: piece.clone() })),
            }
            let _ = sound.send(piece);
        });
        drop(sound);
        let by = work.by();
        let whole = r.is_ok() && !cancel.load(Ordering::SeqCst);
        crate::later(move |a| {
            tr(&format!("reading made: {:?}", r.as_ref().err()));
            for m in a.last_media.iter_mut() {
                m.1 = Instant::now();
            }
            if whole && a.session.id == chat {
                keep_sounds(a, kept.into_inner(), &by);
            }
            swap::settle(a);
            if let Err(e) = r {
                if e != "stopped" {
                    banner(a, "error", &format!("Couldn't read it aloud: {e}"));
                }
            }
        });
    });
    c
}

/// Keep what was read with its replies (in saved chats, in their sound file), so it's played again without a model.
fn keep_sounds(a: &mut App, clips: Vec<(usize, Clip)>, by: &str) {
    let mut rows = Vec::new();
    for (i, c) in clips {
        if let Some(m) = a.session.messages.get_mut(i).filter(|m| m.role == Role::Assistant && m.aside.is_none() && m.made.is_none()) {
            m.clip = Some(c);
            m.heard = by.to_string();
            rows.push(i);
        }
    }
    if rows.is_empty() {
        return;
    }
    if let (Mode::Saved, Some(v)) = (a.mode, &a.vault) {
        // (a sound that can't be kept is only made anew next time)
        let _r = v.save_sounds(&a.session);
        tr(&format!("sound kept: {}", _r.is_ok()));
    }
    for i in rows {
        update_row(a, i);
    }
}

pub fn stop_reading(a: &mut App) {
    if let Some(r) = a.reading.take() {
        r.cancel.store(true, Ordering::SeqCst);
        a.ui.global::<Bridge>().set_reading_index(-1);
        a.hub.hush();
        a.remote_dirty = true;
    }
}

/// A reply finished: read it aloud if that's turned on.
pub fn reply_done(a: &mut App, index: usize) {
    if crate::talk::spoken(a) && a.session.messages.get(index).is_some_and(|m| !m.content.is_empty()) {
        read_aloud(a, index);
    }
}

// ---- code plugins ----------------------------------------------------------------------------------------------

fn run_plugin(a: &mut App, p: &Plugin, cmd: &str, arg: &str, typed: &str) {
    let g = grant(a, p);
    if a.mode == Mode::Temporary && !g.private {
        banner(a, "error", &format!("{} is off in private chats. To allow it, turn on “In private chats” for it in Settings › Extensions › Plugins.", p.name));
        return;
    }
    // the request, built in locked memory
    let mut req = SecureBuf::with_capacity(arg.len() + 512);
    req.extend(b"{\"qwkchat\":1,\"command\":");
    let _ = serde_json::to_writer(&mut req, cmd);
    req.extend(b",\"input\":");
    let _ = serde_json::to_writer(&mut req, arg);
    req.extend(format!(",\"private\":{}", a.mode == Mode::Temporary).as_bytes());
    if p.reads_chat {
        req.extend(b",\"chat\":[");
        let mut first = true;
        for m in a.session.in_context().iter().filter(|m| m.aside.is_none() && matches!(m.role, Role::User | Role::Assistant) && !m.content.is_empty()) {
            if !first {
                req.push(b',');
            }
            first = false;
            req.extend(b"{\"role\":");
            let _ = serde_json::to_writer(&mut req, m.role.as_str());
            req.extend(b",\"content\":");
            let _ = serde_json::to_writer(&mut req, m.content.as_str());
            req.push(b'}');
        }
        req.push(b']');
    }
    req.push(b'}');
    start_rows(a, typed, &p.name, &format!("Running {}…", p.name));
    let cancel = a.job.as_ref().unwrap().cancel.clone();
    let p = p.clone();
    let want = g.hash;
    crate::seats::spawn(move || {
        // the plugin must be what was approved: any change to its folder turns it off
        let r = match plugins::fingerprint(&p.dir) {
            Ok(h) if h == want => plugins::run(&p, &req, &cancel).map(|ans| Done { text: ans.text, images: ans.images, prompt: ans.prompt }).map_err(|e| format!("{} {e}.", p.name)),
            Ok(_) => Err(format!("{} changed since you turned it on, so it didn't run and is off now. Look over the change, then turn it on again in Settings › Extensions › Plugins.", p.name)),
            Err(e) => Err(format!("{} couldn't be checked ({e}), so it didn't run.", p.name)),
        };
        let changed = r.as_ref().err().is_some_and(|e| e.contains("changed since"));
        let id = p.id.clone();
        crate::later(move |a| {
            if changed {
                set_plugin_off(a, &id);
            }
            finish(a, &cancel, r);
        });
    });
}

/// An add-on's files aren't what was approved: it's off now.
pub fn plugin_changed(a: &mut App, id: &str, name: &str) {
    set_plugin_off(a, id);
    banner(a, "error", &format!("{name} changed since you turned it on, so it's off now. Look over the change, then turn it on again in Settings › Extensions › Plugins."));
}

// ---- Settings › Extensions -------------------------------------------------------------------------------------

pub fn sync(a: &mut App) {
    let e = a.settings.ext.clone();
    // (what's missing, and what it does)
    let (images_note, images_help) = match (a.gateway, image_model(a, None)) {
        (None, _) => ("Needs QwkTray's gateway (it isn't running, or is off in Settings › Models).".to_string(), ""),
        (Some(_), None) => ("QwkTray has no image model (ComfyUI) set up.".to_string(), ""),
        (Some(_), Some(m)) => match workflow_file(a) {
            Some(f) if !f.is_file() => (format!("{m} needs a workflow first. In ComfyUI: Workflow › Export (API), with {{{{prompt}}}} where the prompt goes, saved as\n{}", f.display()), ""),
            _ => (String::new(), "Type /image and what to draw, or use the Pictures page.\nThe chat's model never sees them.\nClosing a temporary chat unloads the picture model too."),
        },
    };
    let voices: Vec<PickItem> = std::iter::once(PickItem { id: s(""), name: s("QwkTray's default voice"), note: SharedString::new() })
        .chain(of_kind(a, "voice").iter().map(|m| PickItem { id: m.id.as_str().into(), name: m.name.as_str().into(), note: if m.vram_gb > 0.0 { format!("{:.1} GB", m.vram_gb).into() } else { SharedString::new() } }))
        .collect();
    let (voice_note, voice_help) = match (a.gateway, voice_model(a, None)) {
        (None, _) => ("Needs QwkTray's gateway (it isn't running, or is off in Settings › Models).", ""),
        (Some(_), None) => ("QwkTray has no voice model set up.", ""),
        (Some(_), Some(_)) => ("", "Use the speaker under a reply, /speak, or the Speech page.\nThe chat's model never hears it.\nClosing a temporary chat unloads the voice model too."),
    };
    let items: Vec<PluginItem> = a
        .plugins
        .iter()
        .map(|p| {
            let g = grant(a, p);
            let (status, links) = crate::addons::row(p);
            let cmds = p.commands.iter().map(|c| format!("/{}", c.name)).collect::<Vec<_>>().join(", ");
            PluginItem {
                id: p.id.as_str().into(),
                name: if p.version.is_empty() { p.name.as_str().into() } else { format!("{} {}", p.name, p.version).into() },
                note: [p.description.as_str(), cmds.as_str()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" · ").into(),
                runs: format!("Runs {} · gets {}", p.run_line(), p.sees()).into(),
                on: g.on,
                private: g.private,
                error: p.error.clone().unwrap_or_default().into(),
                tools: !p.mcp.is_empty(),
                can_make: crate::addons::can_make(a, p),
                who: g.who.as_str().into(),
                status: status.into(),
                links,
            }
        })
        .collect();
    let b = a.ui.global::<Bridge>();
    b.set_ext_images(e.images);
    b.set_ext_image_items(ModelRc::new(VecModel::from(crate::choices::media_items(a, "image", &e.image_model, "QwkTray's default"))));
    b.set_ext_image_model(e.image_model.as_str().into());
    b.set_ext_small_tools(e.small_tools);
    b.set_ext_images_note(images_note.into());
    b.set_ext_images_help(images_help.into());
    b.set_ext_image_size(e.image_size.as_str().into());
    b.set_ext_image_sizes(ModelRc::new(VecModel::from(IMAGE_SIZES.iter().map(|(id, n)| PickItem { id: s(id), name: s(n), note: SharedString::new() }).collect::<Vec<_>>())));
    b.set_ext_image_workflow(e.image_workflow.as_str().into());
    b.set_ext_voice(e.voice);
    b.set_ext_voice_note(voice_note.into());
    b.set_ext_voice_help(voice_help.into());
    b.set_ext_voice_items(ModelRc::new(VecModel::from(voices)));
    b.set_ext_voice_model(e.voice_model.as_str().into());
    b.set_ext_auto_read(e.auto_read);
    b.set_ext_model_tools(e.model_tools);
    b.set_ext_info_tool(e.info_tool);
    if b.get_ext_voice_style().as_str() != e.voice_style {
        b.set_ext_voice_style(e.voice_style.as_str().into());
    }
    voices::sync_notes(a);
    b.set_sub_on(e.subagents);
    b.set_run_on(e.run_code);
    b.set_run_tool(e.run_tool);
    b.set_perm_new(e.perm.key().into());
    b.set_run_pc(e.run_on_pc);
    b.set_run_net(e.run_net);
    b.set_run_secs(e.run_secs.to_string().into());
    if b.get_run_image().as_str() != e.run_image {
        b.set_run_image(e.run_image.as_str().into());
    }
    b.set_html_on(e.html);
    b.set_html_net(e.html_net);
    b.set_ext_image_workflows(ModelRc::new(VecModel::from(workflows(a, false))));
    b.set_ext_edit_workflows(ModelRc::new(VecModel::from(workflows(a, true))));
    b.set_ext_edit_workflow(a.settings.ext.edit_workflow.as_str().into());
    b.set_plugin_items(ModelRc::new(VecModel::from(items)));
    b.set_plugins_dir(plugins::dir().display().to_string().into());
    voices::sync(a);
    crate::hearing::sync(a);
    crate::theater::sync(a);
    crate::media::sync(a);
    crate::addons::sync(a);
    sync_compose(a);
    crate::choices::sync_editor(a);
}

fn save(a: &mut App) {
    let _ = a.settings.save();
    sync(a);
}

pub fn set_images(a: &mut App, on: bool) {
    a.settings.ext.images = on;
    save(a);
}

pub fn set_image_model(a: &mut App, id: &str) {
    a.settings.ext.image_model = id.to_string();
    save(a);
}

pub fn set_small_tools(a: &mut App, on: bool) {
    a.settings.ext.small_tools = on;
    save(a);
}

pub fn set_image_size(a: &mut App, size: &str) {
    // a size of its own, or one of the list
    if tools::size(size).is_some() || IMAGE_SIZES.iter().any(|(id, _)| *id == size) {
        a.settings.ext.image_size = size.to_string();
        save(a);
    }
}

pub fn set_image_workflow(a: &mut App, name: &str) {
    let n = name.trim();
    if n.contains(['/', '\\']) || n.contains("..") || n.len() > 80 {
        return;
    }
    a.settings.ext.image_workflow = n.trim_end_matches(".json").to_string();
    save(a);
}

pub fn set_edit_workflow(a: &mut App, name: &str) {
    let n = name.trim();
    if n.contains(['/', '\\']) || n.contains("..") || n.len() > 80 {
        return;
    }
    a.settings.ext.edit_workflow = n.to_string();
    save(a);
}

pub fn set_voice(a: &mut App, on: bool) {
    a.settings.ext.voice = on;
    if !on {
        stop_reading(a);
    }
    save(a);
}

pub fn set_voice_model(a: &mut App, id: &str) {
    a.settings.ext.voice_model = id.to_string();
    save(a);
}

pub fn set_auto_read(a: &mut App, on: bool) {
    a.settings.ext.auto_read = on;
    save(a);
}

/// Whether new chats let the model make pictures.
pub fn set_model_tools(a: &mut App, on: bool) {
    a.settings.ext.model_tools = on;
    // an empty chat is a new one
    if a.session.is_empty() {
        a.session.create = on;
    }
    save(a);
}

pub fn set_info_tool(a: &mut App, on: bool) {
    a.settings.ext.info_tool = on;
    save(a);
}

pub fn set_voice_style(a: &mut App, style: &str) {
    a.settings.ext.voice_style = style.trim().to_string();
    let _ = a.settings.save();
}

/// How many pictures each prompt makes on the Pictures page.
pub fn set_image_count(a: &mut App, n: &str) {
    a.image_count = n.parse().unwrap_or(1).clamp(1, tools::MAX_COUNT);
    sync_compose(a);
}

/// The switch of a plugin was turned on: ask first, showing what it runs and gets.
pub fn ask_plugin_on(a: &mut App, id: &str) {
    let Some(p) = a.plugins.iter().find(|p| p.id == id).cloned() else { return };
    if let Some(e) = &p.error {
        flash(a, e);
        sync(a);
        return;
    }
    let text = format!(
        "Turn on {}? It runs {} as you, from {}: like any program you start, it can read your files and use the network. QwkChat sends it {}. Only turn on plugins you trust.",
        p.name,
        p.run_line(),
        p.dir.display(),
        p.sees()
    );
    a.pending_plugin = Some(id.to_string());
    let b = a.ui.global::<Bridge>();
    b.set_plugin_pending(id.into());
    b.set_plugin_pending_text(text.into());
}

pub fn confirm_plugin_on(a: &mut App) {
    let Some(id) = a.pending_plugin.take() else { return };
    a.ui.global::<Bridge>().set_plugin_pending(s(""));
    let Some(p) = a.plugins.iter().find(|p| p.id == id).cloned() else { return };
    flash(a, &format!("Checking {}…", p.name));
    crate::seats::spawn(move || {
        let h = plugins::fingerprint(&p.dir);
        crate::later(move |a| match h {
            Ok(hash) => {
                let g = a.settings.ext.plugins.entry(id).or_default();
                g.on = true;
                g.hash = hash;
                save(a);
                crate::addons::afresh(a);
                flash(a, &format!("{} is on", p.name));
            }
            Err(e) => banner(a, "error", &format!("{} couldn't be turned on: {e}.", p.name)),
        });
    });
}

pub fn cancel_plugin_on(a: &mut App) {
    a.pending_plugin = None;
    a.ui.global::<Bridge>().set_plugin_pending(s(""));
    sync(a);
}

pub fn set_plugin_off(a: &mut App, id: &str) {
    if let Some(g) = a.settings.ext.plugins.get_mut(id) {
        g.on = false;
    }
    save(a);
    crate::addons::keep(a);
}

pub fn set_plugin_private(a: &mut App, id: &str, on: bool) {
    let g = a.settings.ext.plugins.entry(id.to_string()).or_default();
    g.private = on;
    save(a);
    crate::addons::keep(a);
}

pub fn open_plugins(a: &mut App) {
    match plugins::ensure_dir() {
        Ok(d) => crate::ui::open_url(&d.display().to_string()),
        Err(e) => flash(a, &format!("Couldn't make the plugins folder ({e})")),
    }
}

pub fn reload_plugins(a: &mut App) {
    a.plugins = plugins::load();
    save(a);
    crate::addons::afresh(a);
    flash(a, &format!("{} plugin{} found", a.plugins.len(), if a.plugins.len() == 1 { "" } else { "s" }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pictures_steps_show() {
        let w = "Making a picture with comfyui…";
        assert_eq!(progress(w, "drawing", 7, 20), "Making a picture with comfyui… step 7 of 20 ·");
        assert_eq!((progress(w, "waiting", 0, 0), progress(w, "drawing", 0, 0)), (w.to_string(), w.to_string()));
    }

    #[test]
    fn speech_text_and_chunks() {
        let t = speech_text("# Title\n\nFirst line here\n\n```rust\nfn x() {}\n```\n\n- one\n- two!\n\n| a | b |\n|---|---|\n| 1 | 2 |\n");
        assert_eq!(t, "Title.\nFirst line here.\none.\ntwo!");
        let c = chunks("One. Two is longer! Three? Four", 16);
        assert_eq!(c, vec!["One.", "Two is longer!", "Three? Four"]);
        let long = "word ".repeat(100);
        assert!(chunks(&long, 50).iter().all(|p| p.len() <= 50));
    }

    #[test]
    fn the_workflow_fits_what_is_asked() {
        let l = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (draw, edit) = (l(&["default", "slow"]), l(&["edit"]));
        let go = |own: &str, own_edit: &str, model: &str, asked: Option<&str>, change: bool, by_model: bool| pick_flow(own, own_edit, "default", &draw, &edit, model, asked, change, by_model);
        let yes = |m: &str, f: Option<&str>| Ok((m.to_string(), f.map(str::to_string)));
        // whatever is picked, a new picture is drawn and a change takes the picture
        assert_eq!(go("", "", "comfyui", None, false, true), yes("comfyui", None));
        assert_eq!(go("slow", "", "comfyui", None, false, true), yes("comfyui", Some("slow")));
        assert_eq!(go("edit", "", "comfyui", None, false, true), yes("comfyui", None));
        assert_eq!(go("slow", "", "comfyui", None, true, true), yes("comfyui", Some("edit")));
        assert_eq!(go("", "", "comfyui:edit", None, false, false), yes("comfyui", None));
        assert_eq!(go("", "", "comfyui:slow", None, false, false), yes("comfyui:slow", None));
        assert_eq!(go("", "", "comfyui:slow", None, true, false), yes("comfyui", Some("edit")));
        // a model that names the wrong one gets the right one; the user is told
        assert_eq!(go("", "", "comfyui", Some("edit"), false, true), yes("comfyui", None));
        assert_eq!(go("", "", "comfyui", Some("slow"), false, true), yes("comfyui", Some("slow")));
        assert!(go("", "", "comfyui", Some("edit"), false, false).is_err() && go("", "", "comfyui", Some("slow"), true, false).is_err());
        assert_eq!(go("", "", "swarmui:some-model", None, false, false), yes("swarmui:some-model", None));
        assert!(pick_flow("", "", "default", &draw, &[], "comfyui", None, true, true).is_err());
    }

    #[test]
    fn one_picture_unless_more_are_asked_for() {
        assert!(!several("draw me a lighthouse at dusk") && !several("make a picture of 1 cat") && !several("photo of a dog in 1999"));
        assert!(several("make two pictures of a cat") && several("3 variations please") && several("a few images of boats") && several("one more"));
    }
}
