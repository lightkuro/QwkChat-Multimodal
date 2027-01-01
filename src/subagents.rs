//! Subagents: agents made to be called by a model rather than picked by you. The chat's model hands one a task; it
//! works on it with its own model, instructions and context, and only its answer comes back. In the chat that's one
//! folded row, which opens to show the task, its thinking and its answer.
//!
//! The model either waits for the answer (its turn goes on with it), or lets it work in the background: then the
//! errand starts once the reply is done, and its answer arrives as a message the model reads and goes on from.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use slint::ComponentHandle;

use crate::agents::Agent;
use crate::api::{Cancel, Role};
use crate::secure::SecureText;
use crate::session::{ChatId, Message, Mode, Session};
use crate::tools::{self, Offer};
use crate::worker::Ask;
use crate::{App, Bridge, Purpose, busy, choices, later, push_row, swap, update_row};

/// The part of a subagent's answer its caller gets.
const MAX_ANSWER: usize = 24_000;
/// Replies that may start by themselves from background answers, per message of the user's.
const MAX_ONWARD: usize = 3;

/// An errand in the background.
pub struct Errand {
    ask: Ask,
    who: (String, String),
    task: SecureText,
    chat: ChatId,
    /// its row, once it has started
    row: Option<usize>,
    cancel: Cancel,
}

impl Errand {
    pub fn at(&self) -> Option<usize> {
        self.row
    }
}

/// The ones a chat can call.
pub fn usable(a: &App) -> Vec<&Agent> {
    if !a.settings.ext.subagents || a.gateway.is_none() {
        return Vec::new();
    }
    a.agents.usable(a.session.folder).filter(|g| g.sub).collect()
}

/// Name and purpose, for the tool's description.
pub fn list(a: &App) -> Vec<(String, String)> {
    usable(a).iter().map(|g| (g.name.clone(), g.about.clone())).collect()
}

fn ask_of(a: &App, g: &Agent) -> Option<Ask> {
    let model = if g.model.is_empty() { a.endpoint.preset.clone() } else { g.model.clone() };
    let mut ask = choices::ask_for(a, g, &model)?;
    ask.instructions = a.settings.lead(&ask.instructions);
    ask.offer = Offer { small: a.settings.ext.small_tools, web: a.session.search && a.search == crate::SearchState::On && !crate::files::web_asks(a), ..Offer::default() };
    ask.web = ask.offer.web.then(|| a.settings.clone());
    Some(ask)
}

/// The model's call: `row` is where the result goes. Returns the errand to wait for, or what to tell the model.
pub fn call(a: &mut App, row: usize, args: &serde_json::Value, cancel: &Arc<AtomicBool>) -> Result<Option<String>, String> {
    let name = args["name"].as_str().unwrap_or("").trim().to_string();
    let task = args["task"].as_str().unwrap_or("").trim().to_string();
    if task.is_empty() {
        return Err("the task is missing".into());
    }
    let g = usable(a).into_iter().find(|g| g.name.eq_ignore_ascii_case(&name)).cloned();
    let Some(g) = g else {
        let names: Vec<String> = usable(a).iter().map(|g| g.name.clone()).collect();
        return Err(format!("there's no subagent called “{name}”. There are: {}", names.join(", ")));
    };
    let ask = ask_of(a, &g).ok_or_else(|| format!("its model isn't in QwkTray ({})", g.model))?;
    let who = (g.id.clone(), g.name.clone());
    if ask.model != a.endpoint.preset {
        // (so it makes room for the chat's model again, and a temporary chat unloads it)
        crate::extensions::used(a, &ask.model);
    }
    if args["wait"].as_bool() == Some(false) {
        a.errands.push(Errand { ask, who, task: SecureText::from_str(&task), chat: a.session.id, row: None, cancel: Cancel::new() });
        a.errand_timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), crate::seats::seated(|| crate::app(tick)));
        return Ok(Some(format!("{} has the task and will work on it once this reply is finished. Its answer comes to you as a message later. Don't guess what it will say.", g.name)));
    }
    let m = &mut a.session.messages[row];
    m.speaker = Some(who);
    m.made = Some(SecureText::from_str(&task));
    update_row(a, row);
    let (room, c, chat) = (swap::room(a), cancel.clone(), a.session.id);
    let api = Cancel::new();
    // Stop reaches it while it waits for its first word, too
    let over = Arc::new(AtomicBool::new(false));
    let (o, api2, c2) = (over.clone(), api.clone(), cancel.clone());
    crate::seats::spawn(move || {
        while !o.load(Ordering::SeqCst) {
            if c2.load(Ordering::SeqCst) {
                api2.cancel();
                return;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    });
    crate::extensions::tell(cancel, &format!("{} is working on it ({})…", g.name, ask.name));
    crate::seats::spawn(move || {
        let r = work(&ask, &task, room, &api, &|look| {
            let c = c.clone();
            later(move |a| {
                if a.session.id == chat && a.job.as_ref().is_some_and(|j| Arc::ptr_eq(&j.cancel, &c)) {
                    show(a, row, look);
                }
            });
        });
        over.store(true, Ordering::SeqCst);
        later(move |a| crate::extensions::errand_done(a, &c, r));
    });
    Ok(None)
}

/// What there is to see of an errand so far.
pub struct Look {
    thinking: SecureText,
    answer: SecureText,
    secs: Option<u64>,
}

fn look_of(s: &Session) -> Look {
    let mut l = Look { thinking: SecureText::new(), answer: SecureText::new(), secs: None };
    for m in &s.messages {
        match m.role {
            Role::Assistant => {
                if !m.reasoning.as_str().trim().is_empty() {
                    if !l.thinking.is_empty() {
                        l.thinking.push_str("\n\n");
                    }
                    l.thinking.push_str(m.reasoning.as_str().trim());
                }
                if !m.tool_calls.is_empty() {
                    if !l.thinking.is_empty() {
                        l.thinking.push_str("\n\n");
                    }
                    l.thinking.push_str(&format!("[{}]", m.call_label(false)));
                }
                l.secs = m.think_secs.map(|x| x + l.secs.unwrap_or(0)).or(l.secs);
                l.answer = m.content.clone();
            }
            _ => {}
        }
    }
    l
}

fn show(a: &mut App, row: usize, l: Look) {
    if let Some(m) = a.session.messages.get_mut(row) {
        m.reasoning = l.thinking;
        m.content = l.answer;
        m.think_secs = l.secs;
        update_row(a, row);
        a.remote_dirty = true;
    }
}

/// On a worker thread: do the task. Err: why there's no answer.
fn work(ask: &Ask, task: &str, room: Option<swap::Room>, cancel: &Cancel, seen: &dyn Fn(Look)) -> Result<Look, String> {
    if let Some(room) = room {
        swap::make_room(&room, &ask.model, "", &|| cancel.is_cancelled(), &|_| {});
    }
    let mut s = Session::new(Mode::Temporary);
    s.push_user(task);
    let mut last = Instant::now();
    crate::worker::reply(ask, &mut s, cancel, &mut |s, _| {
        if last.elapsed() > Duration::from_millis(250) {
            last = Instant::now();
            seen(look_of(s));
        }
    })?;
    let mut l = look_of(&s);
    let n = l.answer.len();
    l.answer.truncate(MAX_ANSWER);
    if n > MAX_ANSWER {
        l.answer.push_str("\n\n[cut off here]");
    }
    Ok(l)
}

/// Put a finished errand's parts in its row.
pub fn settle(m: &mut Message, l: Look) {
    m.reasoning = l.thinking;
    m.content = l.answer;
    m.think_secs = l.secs;
}

// ---- in the background ----------------------------------------------------------------------------------------

/// Called every half second while there are errands: starts the next once the chat is quiet.
pub fn tick(a: &mut App) {
    // a chat that was left takes its errands along
    let here = a.session.id;
    a.errands.retain(|e| {
        if e.chat != here {
            e.cancel.cancel();
        }
        e.chat == here
    });
    if a.errands.is_empty() {
        a.errand_timer.stop();
        crate::refresh_status(a);
        return;
    }
    if busy(a) || a.closing || a.errands.iter().any(|e| e.row.is_some()) {
        return;
    }
    let e = &a.errands[0];
    let (ask, who, task, cancel, chat) = (e.ask.clone(), e.who.clone(), e.task.clone(), e.cancel.clone(), e.chat);
    // (an aside until it's done: the model isn't sent a half-finished one)
    let mut m = Message::new(Role::User, "");
    m.speaker = Some(who.clone());
    m.made = Some(task.clone());
    m.aside = Some("Subagent".into());
    m.note = Some("This wasn't finished.".into());
    a.session.messages.push(m);
    let row = a.session.messages.len() - 1;
    a.errands[0].row = Some(row);
    push_row(a, row);
    let b = a.ui.global::<Bridge>();
    b.set_scroll_end(b.get_scroll_end() + 1);
    b.set_status_text(format!("{} is working in the background…", who.1).into());
    let room = swap::room(a);
    crate::seats::spawn(move || {
        let r = work(&ask, task.as_str(), room, &cancel, &|look| {
            later(move |a| {
                if a.session.id == chat && a.errands.iter().any(|e| e.row == Some(row)) {
                    show(a, row, look);
                }
            })
        });
        later(move |a| done(a, chat, row, r));
    });
}

fn done(a: &mut App, chat: ChatId, row: usize, r: Result<Look, String>) {
    if a.session.id != chat || !a.errands.iter().any(|e| e.row == Some(row)) {
        return;
    }
    a.errands.retain(|e| e.row != Some(row));
    let Some(m) = a.session.messages.get_mut(row) else { return };
    m.aside = None;
    m.note = None;
    match r {
        Ok(l) => settle(m, l),
        Err(e) => {
            m.content = SecureText::from_str(&format!("It couldn't be done: {e}."));
            m.note = Some(if e == "stopped" { "Stopped.".into() } else { e });
        }
    }
    let stopped = m.note.as_deref() == Some("Stopped.");
    update_row(a, row);
    a.remote_dirty = true;
    crate::refresh_status(a);
    // the model goes on from it by itself, unless you're in the middle of something else
    let last = row + 1 == a.session.messages.len();
    if last && !busy(a) && !stopped && a.errands.is_empty() && a.onward < MAX_ONWARD && a.session.compose == crate::session::Compose::Chat {
        a.onward += 1;
        a.rounds = 0;
        crate::start_stream(a, Purpose::Reply);
        let b = a.ui.global::<Bridge>();
        b.set_scroll_end(b.get_scroll_end() + 1);
    } else {
        crate::end_turn(a);
    }
}

pub fn running(a: &App, row: usize) -> bool {
    a.errands.iter().any(|e| e.row == Some(row))
}

/// Stop the one in `row`, or all of them.
pub fn stop(a: &mut App, row: Option<usize>) {
    for e in a.errands.iter().filter(|e| row.is_none() || e.row == row) {
        e.cancel.cancel();
    }
    a.errands.retain(|e| e.row.is_some());
}

/// Is this message a subagent's (and not a line of a scene)?
pub fn is_one(m: &Message) -> bool {
    m.speaker.is_some() && m.made.is_some() && (m.role == Role::User || m.tool_name == tools::SUB) && m.made.as_ref().is_some_and(|t| !t.as_str().starts_with("/image "))
}

/// For the model: who a background answer is from.
pub fn introduce(s: &mut Session) {
    for m in s.messages.iter_mut().filter(|m| m.role == Role::User && is_one(m)) {
        let mut t = SecureText::from_str(&format!("[From the app, not the user: the subagent “{}” finished the task you gave it. Its answer:]\n\n", m.speaker.as_ref().unwrap().1));
        t.push_str(m.content.as_str());
        m.content = t;
    }
}
