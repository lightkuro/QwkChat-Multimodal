//! Guest mode: with it on, whoever opens the remote page gets a chat of their own, without a code. A guest never
//! sees this window's chat, the saved ones, or another guest's; can only use the models and agents picked in
//! Settings; and has no tools but the clock and the calculator (no web, pictures, files or code). Their chats live
//! in memory only, and end when they leave. Typing the pairing code (or, on an encrypted connection, the password
//! of the saved chats) turns a guest into the owner.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::api::{Cancel, Role};
use crate::secure::{SecureBuf, SecureText};
use crate::session::{Message, Mode, Session};
use crate::worker::Ask;
use crate::{markdown, ui, vault};

/// A guest who hasn't been heard from this long has left.
const GONE: Duration = Duration::from_secs(15 * 60);
/// …and this long, when someone else is waiting for the place.
const AWAY: Duration = Duration::from_secs(90);
const MAX_TEXT: usize = 24_000;
const MAX_MESSAGES: usize = 200;

/// What guests may do. Rebuilt whenever Settings, the models or the agents change.
#[derive(Clone, Default)]
pub struct Rules {
    pub on: bool,
    pub max: usize,
    /// id and name; the first is what a chat starts with
    pub models: Vec<(String, String)>,
    /// id, name, and the model it brings ("": the chat's). The first is always "no agent"
    pub agents: Vec<(String, String, String)>,
    /// everything a request needs, by agent and model
    pub asks: HashMap<(String, String), Ask>,
    /// the page's colour
    pub color: String,
}

struct Guest {
    token: String,
    session: Session,
    agent: String,
    model: String,
    status: String,
    cancel: Option<Cancel>,
    version: u64,
    seen: Instant,
    /// tells one chat from the next
    chat: u64,
}

#[derive(Default)]
struct Room {
    rules: Rules,
    guests: Vec<Guest>,
}

#[derive(Default)]
pub struct Guests {
    room: Mutex<Room>,
    changed: Condvar,
}

impl Guests {
    pub fn new() -> Arc<Guests> {
        Arc::default()
    }

    pub fn set_rules(&self, r: Rules) {
        let mut room = self.room.lock().unwrap();
        if !r.on {
            leave(&mut room, |_| true);
        }
        for g in &mut room.guests {
            // what isn't allowed anymore goes
            if !r.agents.iter().any(|a| a.0 == g.agent) {
                g.agent.clear();
            }
            if !r.asks.contains_key(&(g.agent.clone(), g.model.clone())) {
                g.model = first_model(&r, &g.agent);
            }
            g.version += 1;
        }
        room.rules = r;
        self.changed.notify_all();
    }

    pub fn on(&self) -> bool {
        self.room.lock().unwrap().rules.on
    }

    /// How many are here now.
    pub fn count(&self) -> usize {
        let mut room = self.room.lock().unwrap();
        leave(&mut room, |g| g.seen.elapsed() > GONE);
        room.guests.len()
    }

    /// Everyone out (remote access was turned off).
    pub fn close(&self) {
        leave(&mut self.room.lock().unwrap(), |_| true);
        self.changed.notify_all();
    }

    /// Let someone in under `token`. Err: why not.
    pub fn enter(&self, token: String) -> Result<(), &'static str> {
        let mut room = self.room.lock().unwrap();
        if !room.rules.on {
            return Err("Guests aren't let in right now.");
        }
        leave(&mut room, |g| g.seen.elapsed() > GONE);
        if room.guests.len() >= room.rules.max {
            leave(&mut room, |g| g.seen.elapsed() > AWAY && g.cancel.is_none());
        }
        if room.guests.len() >= room.rules.max {
            return Err("All guest places are taken. Try again later.");
        }
        let model = first_model(&room.rules, "");
        room.guests.push(Guest { token, session: Session::new(Mode::Temporary), agent: String::new(), model, status: String::new(), cancel: None, version: 1, seen: Instant::now(), chat: rand() });
        Ok(())
    }

    pub fn knows(&self, token: &str) -> bool {
        self.with(token, |_, _| ()).is_some()
    }

    /// Signed in as the owner, or left.
    pub fn drop_one(&self, token: &str) {
        leave(&mut self.room.lock().unwrap(), |g| g.token == token);
    }

    fn with<T>(&self, token: &str, f: impl FnOnce(&mut Guest, &Rules) -> T) -> Option<T> {
        let mut room = self.room.lock().unwrap();
        let Room { rules, guests } = &mut *room;
        let g = guests.iter_mut().find(|g| g.token == token)?;
        g.seen = Instant::now();
        let out = f(g, rules);
        Some(out)
    }

    fn change(&self, token: &str, f: impl FnOnce(&mut Guest, &Rules)) {
        self.with(token, |g, r| {
            f(g, r);
            g.version += 1;
        });
        self.changed.notify_all();
    }

    /// Their chat as the page's JSON, once it's newer than `since` (or the time is up). None: not a guest (anymore).
    pub fn state(&self, token: &str, since: u64, wait: Duration, stop: &dyn Fn() -> bool) -> Option<SecureBuf> {
        let until = Instant::now() + wait;
        let mut room = self.room.lock().unwrap();
        loop {
            let Room { rules, guests } = &mut *room;
            let g = guests.iter_mut().find(|g| g.token == token)?;
            g.seen = Instant::now();
            let left = until.saturating_duration_since(Instant::now());
            if g.version != since || left.is_zero() || stop() {
                let mut out = SecureBuf::with_capacity(8 * 1024);
                let _ = serde_json::to_writer(&mut out, &json!({"version": g.version, "chat": page(g, rules)}));
                return Some(out);
            }
            room = self.changed.wait_timeout(room, left.min(Duration::from_secs(2))).unwrap().0;
        }
    }

    pub fn send(self: &Arc<Self>, token: &str, text: &str, replace: Option<usize>) {
        if text.trim().is_empty() || text.len() > MAX_TEXT {
            return;
        }
        let start = self.with(token, |g, _| {
            if g.cancel.is_some() {
                return false;
            }
            if let Some(i) = replace.filter(|i| g.session.messages.get(*i).is_some_and(|m| m.role == Role::User)) {
                g.session.messages.truncate(i);
            }
            if g.session.messages.len() >= MAX_MESSAGES {
                g.status = "This chat is full. Start a new one.".into();
                return false;
            }
            g.session.push_user(text.trim());
            true
        });
        if start == Some(true) {
            self.answer(token);
        }
    }

    pub fn again(self: &Arc<Self>, token: &str) {
        let start = self.with(token, |g, _| {
            let last = g.session.messages.iter().rposition(|m| m.role == Role::User);
            match last {
                Some(i) if g.cancel.is_none() => {
                    g.session.messages.truncate(i + 1);
                    true
                }
                _ => false,
            }
        });
        if start == Some(true) {
            self.answer(token);
        }
    }

    /// Have their last message answered, on a thread of its own. (The gateway gives everyone their turn.)
    fn answer(self: &Arc<Self>, token: &str) {
        let cancel = Cancel::new();
        let Some(Some((ask, mut session))) = self.with(token, |g, r| {
            let ask = r.asks.get(&(g.agent.clone(), g.model.clone())).cloned();
            g.status = if ask.is_some() { format!("Asking {}…", ask.as_ref().unwrap().name) } else { "No model is available to guests right now.".into() };
            g.version += 1;
            let ask = ask?;
            g.cancel = Some(cancel.clone());
            Some((ask, g.session.clone()))
        }) else {
            self.changed.notify_all();
            return;
        };
        self.changed.notify_all();
        let (me, token) = (self.clone(), token.to_string());
        crate::seats::spawn(move || {
            let mut last = Instant::now() - Duration::from_secs(1);
            // (theirs is replaced by the worker's copy as it grows; `mine` tells whether it's still the same turn)
            let put = |s: &Session, status: &str, done: bool| {
                me.with(&token, |g, _| {
                    let mine = g.cancel.as_ref().is_some_and(|c| c.same(&cancel));
                    if !mine {
                        return;
                    }
                    g.session.messages = s.messages.clone();
                    g.status = status.to_string();
                    if done {
                        g.cancel = None;
                    }
                    g.version += 1;
                });
                me.changed.notify_all();
            };
            let r = crate::worker::reply(&ask, &mut session, &cancel, &mut |s, what| {
                if last.elapsed() > Duration::from_millis(200) || !what.is_empty() {
                    last = Instant::now();
                    let writing = s.messages.last().is_some_and(|m| !m.content.is_empty() || !m.reasoning.is_empty());
                    put(s, if !what.is_empty() { what } else if writing { "Writing…" } else { "Waiting for the model…" }, false);
                }
            });
            put(&session, "", true);
            drop(r);
        });
    }

    pub fn stop(&self, token: &str) {
        self.change(token, |g, _| {
            if let Some(c) = g.cancel.take() {
                c.cancel();
            }
            if let Some(m) = g.session.messages.last_mut().filter(|m| m.role == Role::Assistant) {
                m.note = Some("Stopped.".into());
            }
            g.status.clear();
        });
    }

    pub fn fresh(&self, token: &str) {
        self.change(token, |g, _| {
            if let Some(c) = g.cancel.take() {
                c.cancel();
            }
            g.session.wipe();
            g.session = Session::new(Mode::Temporary);
            g.chat = rand();
            g.status.clear();
        });
    }

    pub fn pick(&self, token: &str, model: Option<&str>, agent: Option<&str>) {
        self.change(token, |g, r| {
            if g.cancel.is_some() {
                return;
            }
            if let Some(a) = agent.and_then(|id| r.agents.iter().find(|a| a.0 == id)) {
                g.agent = a.0.clone();
                g.model = first_model(r, &g.agent);
            }
            if let Some(m) = model.filter(|m| r.asks.contains_key(&(g.agent.clone(), m.to_string()))) {
                g.model = m.to_string();
            }
        });
    }
}

fn first_model(r: &Rules, agent: &str) -> String {
    let own = r.agents.iter().find(|a| a.0 == agent).map(|a| a.2.as_str()).unwrap_or("");
    if own.is_empty() { r.models.first().map(|m| m.0.clone()).unwrap_or_default() } else { own.to_string() }
}

fn leave(room: &mut Room, who: impl Fn(&Guest) -> bool) {
    for g in room.guests.iter_mut().filter(|g| who(g)) {
        if let Some(c) = g.cancel.take() {
            c.cancel();
        }
        g.session.wipe();
    }
    room.guests.retain(|g| !who(g));
}

fn rand() -> u64 {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    u64::from_le_bytes(b)
}

fn row(m: &Message, streaming: bool) -> Value {
    match m.role {
        Role::User => json!({"role": "user", "text": m.content.as_str(), "images": [], "aside": ""}),
        Role::Tool => json!({"role": "tool", "text": ui::tool_text(m), "links": []}),
        _ => json!({
            "role": "assistant", "images": [], "aside": "", "speaker": "",
            "html": markdown::to_html(m.content.as_str()),
            "thinking": m.reasoning.as_str().trim(), "thinking_label": ui::thinking_label(m, streaming),
            "search": if m.tool_calls.is_empty() { Value::Null } else { json!(m.call_label(streaming)) },
            "streaming": streaming, "note": m.note.clone().unwrap_or_default(), "stats": "",
        }),
    }
}

/// The same shape as the owner's chat (see `publish_remote`), with everything guests don't have left out.
fn page(g: &Guest, r: &Rules) -> Value {
    let busy = g.cancel.is_some();
    let last = g.session.messages.len().saturating_sub(1);
    let rows: Vec<Value> = g.session.messages.iter().enumerate().map(|(i, m)| row(m, busy && i == last)).collect();
    let name = |id: &str| r.asks.values().find(|a| a.model == id).map(|a| a.name.clone()).or_else(|| r.models.iter().find(|m| m.0 == id).map(|m| m.1.clone())).unwrap_or_default();
    let models: Vec<Value> = r.models.iter().filter(|m| r.asks.contains_key(&(g.agent.clone(), m.0.clone()))).map(|m| json!({"id": m.0, "name": m.1})).collect();
    json!({
        "guest": true, "mode": "Temporary", "title": "", "status": g.status, "streaming": busy, "rows": rows, "summary": "", "compacting": false,
        "context_used": "", "context_text": "", "level": 0, "attachments": [], "can_attach": false, "attach_tip": "",
        "thinking": "Default", "thinking_options": ["Default"], "search": false, "create": false, "can_create": false, "compose": "chat", "compose_options": [], "switches": [],
        "chat_id": format!("{:x}", vault::mark(&format!("{}{}", g.token, g.chat))), "colors": crate::look::page_colors(&r.color),
        "model": g.model, "model_name": if g.model.is_empty() { "No model yet".to_string() } else { name(&g.model) }, "models": models,
        "agent": g.agent, "agent_name": r.agents.iter().find(|a| a.0 == g.agent && !a.0.is_empty()).map(|a| a.1.as_str()).unwrap_or("Default"),
        "agents": r.agents.iter().map(|a| json!({"id": a.0, "name": a.1})).collect::<Vec<_>>(),
        "voice": "", "voices": [], "can_speak": false, "can_hear": false, "listen_failed": "", "preview": 0, "theater": false,
    })
}

/// An agent with nothing in it: what a guest's chat has unless they pick one.
pub fn no_agent() -> (String, String, String) {
    (String::new(), "No agent".into(), String::new())
}

#[allow(dead_code)]
pub fn empty_text() -> SecureText {
    SecureText::new()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::api::{Dialect, Sampling, Thinking};

    pub fn rules(max: usize) -> Rules {
        let ask = |m: &str| Ask { port: 1, model: m.into(), name: m.to_uppercase(), dialect: Dialect::LlamaCpp, instructions: SecureText::from_str("secret instructions"), sampling: Sampling::default(), switches: Vec::new(), thinking: Thinking::default(), offer: Default::default(), web: None };
        let asks = [(("".into(), "a".into()), ask("a")), (("".into(), "b".into()), ask("b")), (("w".into(), "c".into()), ask("c"))].into();
        Rules { on: true, max, models: vec![("a".into(), "A".into()), ("b".into(), "B".into())], agents: vec![no_agent(), ("w".into(), "Writer".into(), "c".into())], asks, color: "blue".into() }
    }

    fn chat(g: &Guests, t: &str) -> Value {
        serde_json::from_slice::<Value>(g.state(t, 0, Duration::ZERO, &|| false).unwrap().as_bytes()).unwrap()["chat"].clone()
    }

    #[test]
    fn places_rules_and_privacy() {
        let g = Guests::new();
        assert!(g.enter("x".into()).is_err(), "off");
        g.set_rules(rules(2));
        g.enter("one".into()).unwrap();
        g.enter("two".into()).unwrap();
        assert!(g.enter("three".into()).is_err() && g.count() == 2);
        // only what's allowed, and never another guest's or the owner's
        g.with("one", |g, _| g.session.push_user("only mine"));
        assert!(chat(&g, "one").to_string().contains("only mine") && !chat(&g, "two").to_string().contains("only mine"));
        g.pick("one", Some("zzz"), Some("nope"));
        assert_eq!(chat(&g, "one")["model"], "a");
        g.pick("one", Some("b"), None);
        assert_eq!(chat(&g, "one")["model"], "b");
        g.pick("one", None, Some("w"));
        let c = chat(&g, "one");
        assert_eq!((c["model"].as_str(), c["agent_name"].as_str(), c["models"].as_array().unwrap().len()), (Some("c"), Some("Writer"), 0));
        assert!(!c.to_string().contains("secret instructions"));
        // a model that's taken away
        let mut r = rules(2);
        r.asks.remove(&("w".to_string(), "c".to_string()));
        r.agents.pop();
        g.set_rules(r);
        assert_eq!(chat(&g, "one")["model"], "a");
        // leaving frees the place; turning it off ends every chat
        g.drop_one("two");
        g.enter("three".into()).unwrap();
        g.set_rules(Rules::default());
        assert!(g.count() == 0 && !g.knows("one"));
    }
}
