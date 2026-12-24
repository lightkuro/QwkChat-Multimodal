//! A conversation held outside the window's own chat: a subagent's errand, or a guest's chat. It runs on a thread of
//! its own, through QwkTray's gateway (which gives models their turn), and touches nothing of the window.

use std::sync::Arc;
use std::sync::atomic::AtomicU16;

use crate::api::{ApiError, Cancel, ChatBackend, Dialect, OpenAiCompat, Role, Sampling, StreamEvent, Thinking, ToolCall};
use crate::calc;
use crate::search;
use crate::secure::SecureText;
use crate::session::{Message, Session};
use crate::settings::Settings;
use crate::tools::{self, Offer};

/// Who answers, and how.
#[derive(Clone)]
pub struct Ask {
    pub port: u16,
    /// the model's id at the gateway, and its name for people
    pub model: String,
    pub name: String,
    pub dialect: Dialect,
    pub instructions: SecureText,
    pub sampling: Sampling,
    pub switches: Vec<(String, bool)>,
    pub thinking: Thinking,
    pub offer: Offer,
    /// for reading the web (None: it can't)
    pub web: Option<Settings>,
}

/// Rounds of tool calls before it has to answer.
const ROUNDS: usize = 6;

/// Have the next reply of `s` written. It's added to `s` as it comes (tool calls and their results too); `on` runs
/// after each piece, with the session as it is.
pub fn reply(ask: &Ask, s: &mut Session, cancel: &Cancel, on: &mut dyn FnMut(&Session, &str)) -> Result<(), String> {
    let backend = OpenAiCompat::local(Arc::new(AtomicU16::new(ask.port)));
    s.system_prompt = ask.instructions.clone();
    s.thinking = ask.thinking;
    for round in 0..=ROUNDS {
        // (the last round has no tools: it has to answer)
        let offer = if round < ROUNDS { ask.offer } else { Offer::default() };
        let copy = s.for_request();
        let i = s.begin_reply();
        on(s, "");
        let system = copy.system_text(offer);
        let mut req = copy.request(&ask.model, ask.dialect, &system, offer);
        req.sampling = ask.sampling;
        req.switches = ask.switches.clone();
        let mut calls: Vec<ToolCall> = Vec::new();
        let r = backend.stream_chat(&req, cancel, &mut |ev| {
            let m = &mut s.messages[i];
            match ev {
                StreamEvent::Content(t) => {
                    if let (Some(at), None) = (m.think_start, m.think_secs) {
                        m.think_secs = Some(at.elapsed().as_secs());
                    }
                    m.content.push_str(t);
                }
                StreamEvent::Reasoning(t) => {
                    m.think_start.get_or_insert_with(std::time::Instant::now);
                    m.reasoning.push_str(t);
                }
                StreamEvent::ToolCall { index, id, name, args } if index < 8 => {
                    while calls.len() <= index {
                        calls.push(ToolCall::default());
                    }
                    calls[index].id.push_str(id);
                    calls[index].name.push_str(name);
                    calls[index].args.push_str(args);
                }
                _ => {}
            }
            on(s, "");
        });
        let m = &mut s.messages[i];
        if let (Some(at), None) = (m.think_start, m.think_secs) {
            m.think_secs = Some(at.elapsed().as_secs());
        }
        match r {
            Ok(_) => {}
            Err(ApiError::Cancelled) => {
                m.note = Some("Stopped.".into());
                return Err("stopped".into());
            }
            Err(e) => {
                m.note = Some(e.to_string());
                return Err(e.to_string());
            }
        }
        calls.retain(|c| offer.has(&c.name));
        if calls.is_empty() && offer.any() {
            if let Some((at, found)) = crate::api::text_tool_calls(m.content.as_str(), &|n| offer.has(n)) {
                m.content.truncate(at);
                calls = found.iter().enumerate().map(|(n, (name, args))| ToolCall { id: format!("call_{round}_{n}"), name: name.clone(), args: SecureText::from_str(&args.to_string()) }).collect();
            }
        }
        if calls.is_empty() {
            return if s.messages[i].content.as_str().trim().is_empty() { Err("it gave no answer".into()) } else { Ok(()) };
        }
        s.messages[i].tool_calls = calls.clone();
        for c in calls {
            let args: serde_json::Value = serde_json::from_str(c.args.as_str()).unwrap_or_default();
            let what = tools::label(&c.name, &tools::subject(&c.name, &args), true);
            on(s, &what);
            let mut m = Message::new(Role::Tool, "");
            m.tool_call_id = Some(c.id.clone());
            m.tool_name = c.name.clone();
            match run(ask, s, &c.name, &args) {
                Ok((t, links)) => {
                    m.content = t;
                    m.links = links;
                }
                Err(e) => m.content = SecureText::from_str(&format!("That didn't work: {e}")),
            }
            s.messages.push(m);
            if cancel.is_cancelled() {
                return Err("stopped".into());
            }
        }
    }
    Err("it never came to an answer".into())
}

fn run(ask: &Ask, s: &Session, name: &str, args: &serde_json::Value) -> Result<(SecureText, Vec<crate::session::Link>), String> {
    let text = |t: String| (SecureText::from_str(&t), Vec::new());
    match name {
        tools::CLOCK => calc::clock(args["date"].as_str().unwrap_or("")).map(text),
        tools::CALC => {
            let q = args["expression"].as_str().map(str::to_string).unwrap_or_else(|| args["expression"].to_string());
            calc::calculate(&q).map(|v| text(format!("{} = {v}", q.trim())))
        }
        tools::WEB => {
            let set = ask.web.as_ref().ok_or("the web is off")?;
            search::search(set.search_port, args["query"].as_str().unwrap_or("")).map(|f| (f.text, f.links))
        }
        tools::READ => {
            let set = ask.web.as_ref().ok_or("the web is off")?;
            let url = args["url"].as_str().unwrap_or("");
            let given = s.messages.iter().filter(|m| matches!(m.role, Role::User | Role::Tool));
            if !tools::link_given(url, given.flat_map(|m| std::iter::once(m.content.as_str()).chain(m.links.iter().map(|l| l.url.as_str())))) {
                return Err("only links from the task, a search or another page can be opened".into());
            }
            search::read_page(set, url, args["part"].as_u64().unwrap_or(1) as usize).map(|f| (f.text, f.links))
        }
        other => Err(format!("there's no tool called {other}")),
    }
}
