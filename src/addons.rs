//! Add-ons whose tools models can use: plugins (see `plugins`) with an `"mcp"` line in their `plugin.json`. Such a
//! program is started when the plugin is on, runs as long as this window, and is talked to as `mcp` says. It may be
//! made for QwkChat, or be any MCP server that runs on this PC. There's one of each for all seats (see `seats`): the
//! window here looks after them, and a question a tool asks belongs to the seat whose chat it came up in.
//!
//! - Who gets its tools is set for each: nobody (until it's chosen), one agent, or every chat. Guests and subagents never,
//!   nor a device that isn't surely the user's own.
//! - A tool that says it only looks just runs. Any other waits for the user's yes: the add-on says what it would change
//!   and asks, or else the call itself is shown. After a no, nothing more is changed in that turn.
//! - Like every plugin: off until turned on, off in temporary chats unless allowed, and off again when its files change.
//!
//! It can also have pages to open in the browser, bring instructions for an agent of its own, and offer to start a chat.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::agents::{self, Agent};
use crate::extensions::{self, Done};
use crate::mcp::{Client, Link, Question, Reply, Step, Tool};
use crate::plugins::{self, Plugin};
use crate::secure::{SecureBuf, SecureText};
use crate::seats;
use crate::session::Mode;
use crate::{AddonStarter, App, Bridge, PickItem, attach, banner, flash, tools};

/// How often one that doesn't say is asked again what it has.
const AGAIN: Duration = Duration::from_secs(60);
/// One that says "ask me every time" isn't asked more often than this.
const LEAST: Duration = Duration::from_secs(4);
const TRIES: u32 = 3;
const UNCHANGED: &str = "Nothing is changed until you allow it.";

type Look = (Vec<Tool>, Vec<Link>, Option<Duration>);

thread_local! {
    /// the programs, by their plugin's id (everything here runs on the window's thread)
    static LIVE: RefCell<BTreeMap<String, Live>> = const { RefCell::new(BTreeMap::new()) };
}

/// A seat's own part.
#[derive(Default)]
pub struct State {
    pending: Option<(usize, Wait)>,
    /// which question is on screen (so a late tap on the phone can't allow another one)
    asks: u64,
    /// the user said no: nothing else is changed in this turn
    denied: bool,
}

struct Live {
    /// the fingerprint it was started with
    hash: String,
    tries: u32,
    stage: Stage,
}

enum Stage {
    Starting,
    Ready { it: Rc<Ready>, due: Instant, looking: bool },
    /// why, and when it's tried again
    Failed(String, Instant),
}

struct Ready {
    plugin: Plugin,
    client: Arc<Client>,
    tools: Vec<Tool>,
    links: Vec<Link>,
}

fn live<T>(f: impl FnOnce(&mut BTreeMap<String, Live>) -> T) -> T {
    LIVE.with(|l| f(&mut l.borrow_mut()))
}

/// Something about them changed: every seat shows it.
fn show(a: &mut App) {
    fn each(a: &mut App) {
        a.remote_dirty = true;
        extensions::sync(a);
    }
    each(a);
    seats::tell(each);
}

/// The window closes, and they end with it.
pub fn shut() {
    let all = live(std::mem::take);
    drop(all);
}

/// What waits for the user's yes.
enum Wait {
    /// a tool that doesn't ask by itself
    Call { client: Arc<Client>, tool: String, args: Value, patience: Duration },
    Question { client: Arc<Client>, q: Question, patience: Duration },
}

fn due(good: Option<Duration>) -> Instant {
    Instant::now() + good.map_or(AGAIN, |g| g.clamp(LEAST, Duration::from_secs(3600)))
}

// ---- running them ----------------------------------------------------------------------------------------------

/// Called every few seconds: start what should run, stop what shouldn't, and ask again what they have.
pub fn keep(a: &mut App) {
    if a.closing || a.seat != seats::WINDOW {
        return;
    }
    let private = a.mode == Mode::Temporary;
    let want: Vec<(Plugin, String)> = a
        .plugins
        .iter()
        .filter(|p| p.error.is_none() && !p.mcp.is_empty())
        .filter_map(|p| a.settings.ext.plugins.get(&p.id).filter(|g| g.on && (g.private || !private)).map(|g| (p.clone(), g.hash.clone())))
        .collect();
    let now = Instant::now();
    let changed = live(|all| {
        let had = all.len();
        all.retain(|id, l| want.iter().any(|(p, hash)| p.id == *id && l.hash == *hash));
        let mut changed = all.len() != had;
        for (p, hash) in want {
            let tries = match all.get_mut(&p.id) {
                None => 0,
                Some(l) => match &mut l.stage {
                    Stage::Ready { it, .. } if it.client.gone() => {
                        l.stage = Stage::Failed("it stopped running".into(), now + Duration::from_secs(5));
                        changed = true;
                        continue;
                    }
                    Stage::Ready { it, due, looking } if !*looking && (it.client.changed() || now > *due) => {
                        *looking = true;
                        look_again(p.id.clone(), it.client.clone());
                        continue;
                    }
                    Stage::Failed(_, at) if l.tries < TRIES && now > *at => l.tries,
                    _ => continue,
                },
            };
            all.insert(p.id.clone(), Live { hash: hash.clone(), tries: tries + 1, stage: Stage::Starting });
            start(p, hash);
            changed = true;
        }
        changed
    });
    if changed {
        show(a);
    }
}

fn start(p: Plugin, hash: String) {
    seats::spawn(move || {
        // it must be what was approved: any change to its folder turns it off
        let same = plugins::fingerprint(&p.dir).map(|h| h == hash);
        let r: Result<(Client, Look), String> = match &same {
            Ok(true) => plugins::open(&p).and_then(Client::start).and_then(|c| c.look().map(|l| (c, l))),
            Ok(false) => Err(String::new()),
            Err(e) => Err(format!("its folder couldn't be checked ({e})")),
        };
        crate::later(move |a| {
            if same == Ok(false) {
                return extensions::plugin_changed(a, &p.id, &p.name);
            }
            // (turned off, or started anew, meanwhile: this one ends here)
            let mine = live(|all| {
                let Some(l) = all.get_mut(&p.id).filter(|l| l.hash == hash && matches!(l.stage, Stage::Starting)) else { return false };
                l.stage = match r {
                    Ok((client, (tools, links, good))) => {
                        l.tries = 0;
                        Stage::Ready { it: Rc::new(Ready { plugin: p, client: Arc::new(client), tools, links }), due: due(good), looking: false }
                    }
                    Err(e) => Stage::Failed(e, Instant::now() + Duration::from_secs(10)),
                };
                true
            });
            if mine {
                show(a);
            }
        });
    });
}

fn look_again(id: String, client: Arc<Client>) {
    seats::spawn(move || {
        let r = client.look();
        crate::later(move |a| {
            let changed = live(|all| {
                let Some(Live { stage: Stage::Ready { it, due: at, looking }, .. }) = all.get_mut(&id) else { return false };
                if !Arc::ptr_eq(&it.client, &client) {
                    return false;
                }
                *looking = false;
                let Ok((tools, links, good)) = r else {
                    *at = Instant::now() + AGAIN;
                    return false;
                };
                *at = due(good);
                let changed = (&it.tools, &it.links) != (&tools, &links);
                if changed {
                    *it = Rc::new(Ready { plugin: it.plugin.clone(), client, tools, links });
                }
                changed
            });
            if changed {
                show(a);
            }
        });
    });
}

/// It was turned on, or the plugins were read again: a failed one gets another chance.
pub fn afresh(a: &mut App) {
    live(|all| all.retain(|_, l| !matches!(l.stage, Stage::Failed(..))));
    keep(a);
}

/// Those that run, as far as this seat's chat may have them.
fn ready(a: &App) -> Vec<Rc<Ready>> {
    if a.device.as_ref().is_some_and(|d| !d.own) {
        return Vec::new();
    }
    let may = |id: &str| a.settings.ext.plugins.get(id).is_some_and(|g| g.on && (g.private || a.mode == Mode::Saved));
    live(|all| all.iter().filter(|(id, _)| may(id)).filter_map(|(_, l)| if let Stage::Ready { it, .. } = &l.stage { Some(it.clone()) } else { None }).collect())
}

// ---- the model's side ------------------------------------------------------------------------------------------

/// Anything that isn't one of QwkChat's own tools (also in older chats, whatever has become of the add-on).
pub fn is_tool(name: &str) -> bool {
    !name.is_empty() && !tools::OWN.contains(&name)
}

/// The names models know tools by: their own, unless that's taken.
fn names<'a>(all: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (id, tool) in all {
        let clean = |t: &str| t.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).take(60).collect::<String>();
        let mut name = clean(tool);
        let mut n = 1;
        while !is_tool(&name) || out.contains(&name) {
            name = clean(&if n == 1 { format!("{id}_{tool}") } else { format!("{n}_{id}_{tool}") });
            n += 1;
        }
        out.push(name);
    }
    out
}

struct Found {
    name: String,
    it: Rc<Ready>,
    tool: Tool,
}

/// The tools the model may use in this chat.
fn found(a: &App) -> Vec<Found> {
    let ready = ready(a);
    let all: Vec<(&Rc<Ready>, &Tool)> = ready.iter().flat_map(|r| r.tools.iter().map(move |t| (r, t))).collect();
    let agent = &a.agents.for_chat(&a.session.agent).id;
    let names = names(all.iter().map(|x| (x.0.plugin.id.as_str(), x.1.name.as_str())));
    let may = |p: &Plugin| a.settings.ext.plugins.get(&p.id).is_some_and(|g| g.who == "*" || (g.who == *agent && g.who != agents::DEFAULT_ID));
    names.into_iter().zip(all).filter(|(_, x)| may(&x.0.plugin)).map(|(name, (it, tool))| Found { name, it: it.clone(), tool: tool.clone() }).collect()
}

pub fn offered(a: &App) -> bool {
    !found(a).is_empty()
}

pub fn new_turn(a: &mut App) {
    a.addons.denied = false;
}

/// The tools' descriptions, for the request.
pub fn tools(a: &App) -> Vec<Value> {
    found(a)
        .into_iter()
        .filter(|f| f.tool.reads || !a.addons.denied)
        .map(|f| json!({"type": "function", "function": {"name": f.name, "description": if f.tool.about.is_empty() { &f.tool.title } else { &f.tool.about }, "parameters": f.tool.schema}}))
        .collect()
}

/// What the add-ons say about using their tools.
pub fn note(a: &App) -> String {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for f in found(a) {
        if !seen.contains(&f.it.plugin.id) {
            seen.push(f.it.plugin.id.clone());
            if !f.it.client.instructions.is_empty() {
                out.push(f.it.client.instructions.clone());
            }
        }
    }
    out.join("\n\n")
}

/// "Look at files: notes, 3", for the row of a call.
pub fn subject(name: &str, args: &Value) -> String {
    let words = name.replace(['_', '-'], " ");
    let mut c = words.trim().chars();
    let title = c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default();
    let said: Vec<String> = args
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, v)| match v {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().replace('\n', " ")),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .map(|t| if t.chars().count() > 60 { format!("{}…", t.chars().take(59).collect::<String>()) } else { t })
        .take(4)
        .collect();
    if said.is_empty() { title } else { format!("{title}: {}", said.join(", ")) }
}

fn done(r: Reply) -> Result<Done, String> {
    use base64::Engine;
    let mut images = Vec::new();
    for i in r.images.iter().take(attach::MAX_PER_MESSAGE) {
        let bytes = base64::engine::general_purpose::STANDARD.decode(i.trim()).map_err(|_| "a picture in its answer wasn't readable".to_string())?;
        let mut raw = SecureBuf::with_capacity(bytes.len());
        raw.extend(&bytes);
        images.push(attach::from_bytes_as(raw.as_bytes(), true)?);
    }
    let text = match (r.text.is_empty(), images.len()) {
        (true, 0) => "Done.".to_string(),
        (true, _) => "A picture was shown to the user.".to_string(),
        _ => r.text,
    };
    Ok(Done { text: SecureText::from_str(&text), images, prompt: None })
}

/// A call of the model's: what only looks runs, a change waits for the user.
pub fn call(a: &mut App, row: usize, name: &str, args: &Value, cancel: &Arc<AtomicBool>) {
    let fail = |a: &mut App, e: &str| extensions::tool_done(a, cancel, Err(e.to_string()));
    let Some(f) = found(a).into_iter().find(|f| f.name == name) else {
        return fail(a, &format!("there's no tool called {name} in this chat"));
    };
    if a.addons.denied && !f.tool.reads {
        return fail(a, "the user said no to a change. Go on without changing anything");
    }
    let (client, tool, patience, args) = (f.it.client.clone(), f.tool, f.it.plugin.timeout, args.clone());
    let label = f.it.plugin.name.clone();
    if tool.reads || tool.asks {
        extensions::say(cancel, &format!("Asking {label}…"));
        return go(row, cancel.clone(), client.clone(), patience, move |c, stop| c.call(&tool.name, &args, patience, stop));
    }
    let shown = format!("json\n{}", serde_json::to_string_pretty(&args).unwrap_or_default());
    let note = "This is all it says about what it will do. Allow it if you know this add-on.";
    if extensions::ask_tool(a, row, cancel, &shown, &format!("Let {label} do “{}”", tool.title), note) {
        a.addons.asks += 1;
        a.addons.pending = Some((row, Wait::Call { client, tool: tool.name, args, patience }));
    }
}

/// Do something with an add-on on a thread of its own, and see to what comes of it.
fn go(row: usize, cancel: Arc<AtomicBool>, client: Arc<Client>, patience: Duration, f: impl FnOnce(&Client, &AtomicBool) -> Result<Step, String> + Send + 'static) {
    seats::spawn(move || {
        let r = match f(&client, &cancel) {
            Ok(Step::Done(r)) => done(r),
            Err(e) => Err(e),
            Ok(Step::Asks(q)) => {
                crate::later(move |a| {
                    let (title, shown, note) = parts(&q.text);
                    if extensions::ask_tool(a, row, &cancel, &shown, &title, &note) {
                        a.addons.asks += 1;
                        a.addons.pending = Some((row, Wait::Question { client, q, patience }));
                    }
                });
                return;
            }
        };
        crate::later(move |a| {
            extensions::tool_done(a, &cancel, r);
            extensions::sync(a); // (it may have added something that's in a dropdown: a workflow)
        });
    });
}

/// A question as it's shown: its first line, what's between ``` marks (as a language, then the text), and the rest.
fn parts(text: &str) -> (String, String, String) {
    let (title, rest) = text.trim().split_once('\n').unwrap_or((text.trim(), ""));
    let title: String = title.trim().trim_end_matches('?').chars().take(160).collect();
    let (mut lang, mut code, mut around, mut inside) = ("text", Vec::new(), Vec::new(), false);
    for l in rest.lines() {
        match l.strip_prefix("```") {
            // (only bare marks end it: what's shown may hold some with a language)
            Some("") if inside => inside = false,
            Some(what) if !inside && code.is_empty() => {
                inside = true;
                lang = if what.trim().is_empty() { "text" } else { what.trim() };
            }
            _ if inside => code.push(l),
            _ => around.push(l),
        }
    }
    let around = around.join("\n").trim().to_string();
    let (shown, note) = if code.is_empty() { (if around.is_empty() { title.clone() } else { around }, String::new()) } else { (code.join("\n"), around) };
    (title, format!("{lang}\n{shown}"), if note.is_empty() { UNCHANGED.into() } else { note })
}

/// The number of the question in row `row`, when it waits and a paired device may answer it too. (Without a pairing
/// code anyone on the network could: then only this PC can.)
pub fn phone_ask(a: &App, row: usize) -> Option<u64> {
    (!a.settings.remote_no_code && a.run_wait.as_ref().is_some_and(|w| w.0 == row) && a.addons.pending.as_ref().is_some_and(|p| p.0 == row)).then_some(a.addons.asks)
}

pub fn phone_answer(a: &mut App, ask: u64, yes: bool) {
    let Some(row) = a.addons.pending.as_ref().map(|p| p.0) else { return };
    if phone_ask(a, row) == Some(ask) {
        extensions::allow_run(a, yes);
    }
}

/// The user's answer.
pub fn answered(a: &mut App, row: usize, cancel: Arc<AtomicBool>, yes: bool) {
    let Some((_, wait)) = a.addons.pending.take().filter(|p| p.0 == row) else {
        return extensions::tool_done(a, &cancel, Err("the question is gone".into()));
    };
    if !yes {
        a.addons.denied = true;
        if let Wait::Question { client, q, patience } = wait {
            // (it's told, but what it says to that is of no use)
            std::thread::spawn(move || drop(client.answer(q, false, patience, &AtomicBool::new(false))));
        }
        return extensions::tool_done(a, &cancel, Err("the user didn't allow it. Don't propose it again; ask what they'd like instead".into()));
    }
    extensions::say(&cancel, "Doing it…");
    match wait {
        Wait::Call { client, tool, args, patience } => go(row, cancel, client, patience, move |c, stop| c.call(&tool, &args, patience, stop)),
        Wait::Question { client, q, patience } => go(row, cancel, client, patience, move |c, stop| c.answer(q, true, patience, stop)),
    }
}

// ---- the window ------------------------------------------------------------------------------------------------

/// For the page on your own devices: the pages that are shared with them.
pub fn links(a: &App) -> Value {
    ready(a).iter().flat_map(|r| &r.links).filter_map(|l| Some(json!({"name": l.name, "url": l.shared.as_ref()?}))).collect()
}

/// What a plugin's row in the settings says of it: how it's doing, and its pages.
pub fn row(p: &Plugin) -> (String, ModelRc<PickItem>) {
    let item = |l: &Link| PickItem { id: l.url.as_str().into(), name: l.name.as_str().into(), note: l.about.as_str().into() };
    let (says, links) = live(|all| match all.get(&p.id).map(|l| &l.stage) {
        Some(Stage::Starting) => ("Starting…".to_string(), Vec::new()),
        Some(Stage::Failed(e, _)) => (format!("It isn't running: {e}"), Vec::new()),
        Some(Stage::Ready { it, .. }) => (
            match it.tools.iter().map(|t| t.title.as_str()).collect::<Vec<_>>().as_slice() {
                [] => "Has no tools just now".to_string(),
                t if t.len() <= 4 => format!("Tools: {}", t.join(", ")),
                t => format!("Tools: {} and {} more", t[..3].join(", "), t.len() - 3),
            },
            it.links.iter().map(item).collect(),
        ),
        None => (String::new(), Vec::new()),
    });
    (says, ModelRc::new(VecModel::from(links)))
}

/// Can an agent be made for it? (It brings one, and nobody has its tools yet.)
pub fn can_make(a: &App, p: &Plugin) -> bool {
    let who = a.settings.ext.plugins.get(&p.id).map(|g| g.who.as_str()).unwrap_or("");
    p.agent.is_some() && (who.is_empty() || who == "*" || a.agents.get(who).is_none())
}

pub fn sync(a: &mut App) {
    let item = |id: &str, name: &str, note: &str| PickItem { id: id.into(), name: name.into(), note: note.into() };
    let mut who = vec![item("", "Nobody", ""), item("*", "Every chat", "smaller models may get confused")];
    who.extend(a.agents.usable(0).filter(|g| !g.sub && !g.is_default()).map(|g| item(&g.id, &g.name, "")));
    for g in a.settings.ext.plugins.values() {
        if !who.iter().any(|w| w.id == g.who.as_str()) {
            who.push(item(&g.who, "An agent that isn't here", "locked or deleted"));
        }
    }
    let at = |place: &str| -> Vec<PickItem> { ready(a).iter().flat_map(|r| &r.links).filter(|l| l.places.iter().any(|p| p == place)).map(|l| item(&l.url, &l.name, &l.about)).collect() };
    let starters: Vec<AddonStarter> = ready(a)
        .iter()
        .filter(|r| !r.tools.is_empty())
        .flat_map(|r| r.plugin.starters.iter().enumerate().filter(|(_, s)| s.place == "workflows").map(|(n, s)| AddonStarter { plugin: r.plugin.id.as_str().into(), n: n as i32, title: s.title.as_str().into(), text: s.text.as_str().into() }))
        .collect();
    let b = a.ui.global::<Bridge>();
    b.set_picture_links(ModelRc::new(VecModel::from(at("pictures"))));
    b.set_workflow_links(ModelRc::new(VecModel::from(at("workflows"))));
    b.set_workflow_starters(ModelRc::new(VecModel::from(starters)));
    b.set_addon_who(ModelRc::new(VecModel::from(who)));
}

pub fn set_who(a: &mut App, id: &str, who: &str) {
    a.settings.ext.plugins.entry(id.to_string()).or_default().who = who.to_string();
    let _ = a.settings.save();
    extensions::sync(a);
}

/// One of the pages, in this PC's browser.
pub fn open(a: &mut App, url: &str) {
    // (this PC's browser: nothing for someone at another device)
    let name = ready(a).iter().filter(|_| a.seat == seats::WINDOW).flat_map(|r| &r.links).find(|l| l.url == url).map(|l| l.name.clone());
    if let Some(name) = name {
        crate::ui::open_url(url);
        flash(a, &format!("Opening {name} in your browser"));
    }
}

/// The agent an add-on brings, made and given its tools.
pub fn make_agent(a: &mut App, id: &str) -> bool {
    let Some((first, about)) = a.plugins.iter().find(|p| p.id == id).and_then(|p| p.agent.clone()) else { return false };
    let mut name = first.clone();
    let mut n = 2;
    while a.agents.list.iter().any(|g| g.name.eq_ignore_ascii_case(&name)) {
        name = format!("{first} {n}");
        n += 1;
    }
    let mut g = Agent::new(&name);
    g.instructions = SecureText::from_str(&about);
    let agent = g.id.clone();
    a.agents.put(g);
    if let Err(e) = crate::choices::store_agents(a) {
        banner(a, "error", &format!("The agent couldn't be saved ({e})"));
        return false;
    }
    crate::choices::sync_agents(a);
    set_who(a, id, &agent);
    flash(a, &format!("“{name}” is in your agents: pick it for a chat"));
    true
}

/// A new chat that can use the add-on (with its own agent, unless every chat can), its first message begun.
pub fn start_chat(a: &mut App, id: &str, n: usize) {
    if crate::busy(a) {
        flash(a, "Wait for the reply to finish (or stop it) first");
        return;
    }
    let Some(p) = a.plugins.iter().find(|p| p.id == id).cloned() else { return };
    let Some(s) = p.starters.get(n) else { return };
    let who = |a: &App| a.settings.ext.plugins.get(id).map(|g| g.who.clone()).unwrap_or_default();
    if who(a) != "*" && a.agents.get(&who(a)).is_none_or(|g| g.is_default()) && !make_agent(a, id) {
        flash(a, &format!("Choose who may use {}'s tools first, in Settings › Extensions › Plugins", p.name));
        return;
    }
    let b = a.ui.global::<Bridge>();
    b.set_workflow_add(false);
    b.set_settings_open(false);
    crate::pages::go(a, crate::session::Compose::Chat);
    if !a.session.messages.is_empty() {
        crate::new_chat(a);
    }
    let who = who(a);
    if who != "*" {
        crate::choices::pick_agent(a, &who);
    }
    extensions::sync(a);
    crate::sync_composer(a);
    extensions::fill(a, &s.prompt);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_never_clash() {
        let n = names([("a", "look.up"), ("b", "look_up"), ("b", "run_code"), ("c", "look_up"), ("b", "look_up")].into_iter());
        assert_eq!(n, ["look_up", "b_look_up", "b_run_code", "c_look_up", "2_b_look_up"]);
        assert!(is_tool("x") && !is_tool("") && tools::OWN.iter().all(|t| !is_tool(t)));
    }

    #[test]
    fn calls_and_questions_in_words() {
        assert_eq!(subject("image_look", &json!({"app": "one", "n": 3, "on": true, "x": {"a": 1}})), "Image look: one, 3");
        assert_eq!(subject("go", &json!({})), "Go");
        assert_eq!(parts("Replace “a”?\n```diff\n- 1\n+ 2\n```"), ("Replace “a”".into(), "diff\n- 1\n+ 2".into(), UNCHANGED.into()));
        assert_eq!(parts("Go?\nThis can't be undone."), ("Go".into(), "text\nThis can't be undone.".into(), UNCHANGED.into()));
        assert_eq!(parts("T\nCareful.\n```\nx\n```json\ny\n```\nReally."), ("T".into(), "text\nx\n```json\ny".into(), "Careful.\nReally.".into()));
        assert_eq!(parts("Sure?").1, "text\nSure");
    }
}
