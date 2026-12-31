//! Talking to an MCP server (Model Context Protocol): a program that offers tools to models, over its input and output,
//! one JSON message per line. `addons` starts them and decides who gets their tools.
//!
//! Both kinds are understood: those of the 2026-07-28 version, where every request says all there is to know, and older
//! ones that want an `initialize` first. Which one it is shows in how it answers `server/discover`.
//!
//! Used of it: tools, resources that are web addresses (shown as buttons), and asking the user a yes or no in the middle
//! of a call (elicitation). A form with fields to fill in is answered with "cancel": there's no such form here.
//!
//! QwkChat's own additions, under `_meta`. On a tool: `qwkchat/asks` (true: it asks by itself before it changes
//! anything, so the app doesn't have to). On a resource: `qwkchat/where` (a list of `pictures`, `workflows`: the pages
//! its button is on, besides Settings) and `qwkchat/shared` (its address for the user's other devices).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::plugins::Tree;

const MODERN: &str = "2026-07-28";
const LEGACY: &str = "2025-11-25";
/// The error of a server that knows this kind of request, but not this version of it.
const OTHER_VERSION: i64 = -32022;
/// Some need a while to start (Python, or a download the first time).
const START: Duration = Duration::from_secs(60);
/// How long an older server may leave the first question unanswered before it's asked the old way.
const PROBE: Duration = Duration::from_secs(8);
const LIST: Duration = Duration::from_secs(20);
const MAX_LINE: u64 = 48 << 20;
const MAX_TOOLS: usize = 64;
/// What one answer may put into the chat's context.
const MAX_TEXT: usize = 30_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub name: String,
    /// for people
    pub title: String,
    pub about: String,
    pub schema: Value,
    /// it only looks: nothing to ask the user about
    pub reads: bool,
    /// it asks the user itself, once it knows what would change
    pub asks: bool,
}

/// A page the server has to show, opened in the browser.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub name: String,
    pub about: String,
    pub url: String,
    /// its address for the user's other devices
    pub shared: Option<String>,
    pub places: Vec<String>,
}

/// What a tool gave back.
#[derive(Default, Debug, PartialEq)]
pub struct Reply {
    pub text: String,
    /// base64
    pub images: Vec<String>,
}

pub enum Step {
    Done(Reply),
    /// it wants a yes or no from the user first: see [`Client::answer`]
    Asks(Question),
}

pub struct Question {
    pub text: String,
    back: Back,
}

enum Back {
    /// the call is made again, with the answers and what the server wants to be reminded of
    Again { call: Value, keys: Vec<String>, state: Value },
    /// (older servers) the call is still open, and waits for the answer to a request of the server's
    Open { id: Value, call: u64, rx: Receiver<Event> },
}

enum Event {
    Answer(Result<Value, (i64, String, Value)>),
    /// a request of the server's (older ones only): its id, and what it asks
    Asks(Value, Value),
}

struct Wire {
    out: Mutex<Option<Box<dyn Write + Send>>>,
    /// the calls that wait for an answer, and whether each is a tool's
    waits: Mutex<HashMap<u64, (Sender<Event>, bool)>>,
    next: AtomicU64,
    gone: AtomicBool,
    /// it said its lists changed
    changed: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Wire {
    fn write(&self, v: &Value) -> Result<(), String> {
        let mut line = v.to_string().into_bytes();
        line.push(b'\n');
        let mut out = lock(&self.out);
        let ended = || "it isn't running any more".to_string();
        let w = out.as_mut().ok_or_else(ended)?;
        w.write_all(&line).and_then(|_| w.flush()).map_err(|_| ended())
    }

    /// Everything the server says, until it ends.
    fn listen(&self, from: impl Read) {
        let mut r = BufReader::new(from);
        let mut line = Vec::new();
        loop {
            line.clear();
            match (&mut r).take(MAX_LINE).read_until(b'\n', &mut line) {
                Ok(n) if n > 0 && (n as u64) < MAX_LINE => {}
                _ => break,
            }
            let Ok(v) = serde_json::from_slice::<Value>(&line) else { continue }; // (some print other things too)
            match (v["method"].as_str(), v.get("id")) {
                (None, Some(id)) => {
                    let answer = match v.get("error") {
                        Some(e) => Err((e["code"].as_i64().unwrap_or(0), e["message"].as_str().unwrap_or("it failed").chars().take(400).collect(), e["data"].clone())),
                        None => Ok(v["result"].clone()),
                    };
                    if let Some((tx, _)) = id.as_u64().and_then(|id| lock(&self.waits).remove(&id)) {
                        let _ = tx.send(Event::Answer(answer));
                    }
                }
                (Some("ping"), Some(id)) => drop(self.write(&json!({"jsonrpc": "2.0", "id": id, "result": {}}))),
                (Some("elicitation/create"), Some(id)) => {
                    // it belongs to the call that's open
                    // (with two open at once, from two devices, there's no telling whose it is: nobody is asked)
                    let call = {
                        let w = lock(&self.waits);
                        let mut open = w.values().filter(|w| w.1).map(|w| w.0.clone());
                        open.next().filter(|_| open.next().is_none())
                    };
                    if call.is_none_or(|tx| tx.send(Event::Asks(id.clone(), v["params"].clone())).is_err()) {
                        let _ = self.write(&json!({"jsonrpc": "2.0", "id": id, "result": {"action": "cancel"}}));
                    }
                }
                (Some(_), Some(id)) => drop(self.write(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "not supported"}}))),
                (Some(m), None) if m.ends_with("/list_changed") => self.changed.store(true, Ordering::SeqCst),
                _ => {}
            }
        }
        self.gone.store(true, Ordering::SeqCst);
        // whoever still waits finds the other end closed
        lock(&self.waits).clear();
    }
}

pub struct Client {
    wire: Arc<Wire>,
    modern: bool,
    /// what the server says about using it, for the model
    pub instructions: String,
    tools: bool,
    resources: bool,
    program: Option<(Child, Option<Tree>)>,
}

impl Drop for Client {
    fn drop(&mut self) {
        // its input ends: it should stop by itself, and is stopped if it doesn't (with what it started)
        drop(lock(&self.wire.out).take());
        if let Some((mut child, tree)) = self.program.take() {
            std::thread::spawn(move || {
                let until = Instant::now() + Duration::from_secs(2);
                while Instant::now() < until && matches!(child.try_wait(), Ok(None)) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                let _ = child.kill();
                let _ = child.wait();
                drop(tree);
            });
        }
    }
}

type Failure = (i64, String, Value);

impl Client {
    /// Get to know a server that was just started, with its input and output piped.
    pub fn start(mut child: Child) -> Result<Client, String> {
        let tree = Tree::new(&child);
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else { return Err("it has no input or output".into()) };
        // the last thing it complained about, for when it doesn't start
        let said = Arc::new(Mutex::new(String::new()));
        if let Some(err) = child.stderr.take() {
            let said = said.clone();
            std::thread::spawn(move || {
                for l in BufReader::new(err).split(b'\n').map_while(Result::ok) {
                    let l = String::from_utf8_lossy(&l).trim().chars().take(200).collect::<String>();
                    if !l.is_empty() {
                        *lock(&said) = l;
                    }
                }
            });
        }
        let mut c = Client::over(input, output);
        c.program = Some((child, tree));
        c.greet().map_err(|e| {
            std::thread::sleep(Duration::from_millis(100));
            let said = lock(&said).clone();
            if said.is_empty() { e } else { format!("{e}: {said}") }
        })?;
        Ok(c)
    }

    fn over(input: impl Write + Send + 'static, output: impl Read + Send + 'static) -> Client {
        let wire = Arc::new(Wire { out: Mutex::new(Some(Box::new(input))), waits: Mutex::default(), next: AtomicU64::new(1), gone: AtomicBool::new(false), changed: AtomicBool::new(false) });
        let w = wire.clone();
        std::thread::spawn(move || w.listen(output));
        Client { wire, modern: true, instructions: String::new(), tools: false, resources: false, program: None }
    }

    /// Which kind of server is it, and what has it got?
    fn greet(&mut self) -> Result<(), String> {
        let about = match self.ask("server/discover", json!({}), PROBE, None) {
            Ok(v) if v["supportedVersions"].as_array().is_some_and(|l| l.iter().any(|x| x == MODERN)) => v,
            Ok(v) if v["supportedVersions"].is_array() => return Err("it only speaks other versions of MCP".into()),
            Err((OTHER_VERSION, ..)) => return Err("it only speaks other versions of MCP".into()),
            _ if self.gone() => return Err("it ended right away".into()),
            // anything else, or no answer: an older one
            _ => {
                self.modern = false;
                let hello = json!({"protocolVersion": LEGACY, "capabilities": {"elicitation": {}}, "clientInfo": who()});
                let v = self.ask("initialize", hello, START, None).map_err(|e| e.1)?;
                self.wire.write(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
                v
            }
        };
        self.instructions = about["instructions"].as_str().unwrap_or("").trim().chars().take(2000).collect();
        self.tools = about["capabilities"]["tools"].is_object();
        self.resources = about["capabilities"]["resources"].is_object();
        Ok(())
    }

    pub fn gone(&self) -> bool {
        self.wire.gone.load(Ordering::SeqCst)
    }

    /// Did it say that its lists changed? (Asked once.)
    pub fn changed(&self) -> bool {
        self.wire.changed.swap(false, Ordering::SeqCst)
    }

    fn send(&self, method: &str, mut params: Value) -> Result<(u64, Receiver<Event>), Failure> {
        if self.modern {
            params["_meta"] = json!({
                "io.modelcontextprotocol/protocolVersion": MODERN,
                "io.modelcontextprotocol/clientInfo": who(),
                "io.modelcontextprotocol/clientCapabilities": {"elicitation": {"form": {}}},
            });
        }
        let id = self.wire.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = channel();
        lock(&self.wire.waits).insert(id, (tx, method == "tools/call"));
        // (it may have ended just before the line above: then nobody would ever take that entry out)
        let sent = if self.gone() { Err("it isn't running any more".to_string()) } else { self.wire.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})) };
        if let Err(e) = sent {
            lock(&self.wire.waits).remove(&id);
            return Err((0, e, Value::Null));
        }
        Ok((id, rx))
    }

    fn wait(&self, id: u64, rx: &Receiver<Event>, patience: Duration, cancel: Option<&AtomicBool>) -> Result<Event, Failure> {
        let until = Instant::now() + patience;
        let given_up = |why: &str| {
            lock(&self.wire.waits).remove(&id);
            let _ = self.wire.write(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id, "reason": why}}));
            Err((0, why.to_string(), Value::Null))
        };
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(e) => return Ok(e),
                Err(RecvTimeoutError::Disconnected) => return Err((0, "it ended in the middle of this".into(), Value::Null)),
                Err(RecvTimeoutError::Timeout) if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) => return given_up("stopped"),
                Err(RecvTimeoutError::Timeout) if Instant::now() > until => return given_up("it took too long"),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn ask(&self, method: &str, params: Value, patience: Duration, cancel: Option<&AtomicBool>) -> Result<Value, Failure> {
        let (id, rx) = self.send(method, params)?;
        match self.wait(id, &rx, patience, cancel)? {
            Event::Answer(r) => r,
            Event::Asks(..) => Err((0, "it asked something at the wrong time".into(), Value::Null)),
        }
    }

    /// All pages of a list, and for how long it's good (None: until it says otherwise).
    fn list(&self, method: &str, key: &str) -> Result<(Vec<Value>, Option<Duration>), String> {
        let (mut out, mut good, mut cursor) = (Vec::new(), None, Value::Null);
        for _ in 0..20 {
            let params = if cursor.is_null() { json!({}) } else { json!({"cursor": cursor}) };
            let v = self.ask(method, params, LIST, None).map_err(|e| e.1)?;
            out.extend(v[key].as_array().cloned().unwrap_or_default());
            good = v["ttlMs"].as_u64().map(Duration::from_millis).or(good);
            cursor = v["nextCursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        Ok((out, good))
    }

    /// What it offers now: tools, pages, and when to look again.
    pub fn look(&self) -> Result<(Vec<Tool>, Vec<Link>, Option<Duration>), String> {
        let (tools, a) = if self.tools { self.list("tools/list", "tools")? } else { Default::default() };
        let (pages, b) = if self.resources { self.list("resources/list", "resources")? } else { Default::default() };
        let good = match (a, b) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        Ok((tools.iter().filter_map(tool).take(MAX_TOOLS).collect(), pages.iter().filter_map(link).take(12).collect(), good))
    }

    /// Run a tool.
    pub fn call(&self, name: &str, args: &Value, patience: Duration, cancel: &AtomicBool) -> Result<Step, String> {
        let args = if args.is_object() { args.clone() } else { json!({}) };
        self.go(json!({"name": name, "arguments": args}), Map::new(), patience, cancel)
    }

    /// Go on after a question of the server's, with the user's answer.
    pub fn answer(&self, q: Question, yes: bool, patience: Duration, cancel: &AtomicBool) -> Result<Step, String> {
        let said = if yes { json!({"action": "accept", "content": {}}) } else { json!({"action": "decline"}) };
        match q.back {
            Back::Again { call, keys, state } => {
                let mut more = Map::new();
                more.insert("inputResponses".into(), keys.into_iter().map(|k| (k, said.clone())).collect::<Map<_, _>>().into());
                if !state.is_null() {
                    more.insert("requestState".into(), state);
                }
                self.go(call, more, patience, cancel)
            }
            Back::Open { id, call, rx } => {
                self.wire.write(&json!({"jsonrpc": "2.0", "id": id, "result": said}))?;
                self.come_back(call, rx, &Value::Null, patience, cancel)
            }
        }
    }

    fn go(&self, call: Value, more: Map<String, Value>, patience: Duration, cancel: &AtomicBool) -> Result<Step, String> {
        let mut params = call.clone();
        params.as_object_mut().unwrap().extend(more);
        let (id, rx) = self.send("tools/call", params).map_err(|e| e.1)?;
        self.come_back(id, rx, &call, patience, cancel)
    }

    fn come_back(&self, id: u64, rx: Receiver<Event>, call: &Value, patience: Duration, cancel: &AtomicBool) -> Result<Step, String> {
        loop {
            match self.wait(id, &rx, patience, Some(cancel)).map_err(|e| e.1)? {
                Event::Asks(from, asked) => match question(&asked) {
                    Some(text) => return Ok(Step::Asks(Question { text, back: Back::Open { id: from, call: id, rx } })),
                    None => self.wire.write(&json!({"jsonrpc": "2.0", "id": from, "result": {"action": "cancel"}}))?,
                },
                Event::Answer(Err(e)) => return Err(e.1),
                Event::Answer(Ok(v)) if v["resultType"] == "input_required" => {
                    let asked = v["inputRequests"].as_object().cloned().unwrap_or_default();
                    let texts: Option<Vec<String>> = asked.values().map(|r| if r["method"] == "elicitation/create" { question(&r["params"]) } else { None }).collect();
                    // (nothing asked at all would only mean "try again": no use for that here)
                    let Some(text) = texts.filter(|t| !t.is_empty()).map(|t| t.join("\n\n")) else { return Err("it wants something this app can't give it".into()) };
                    return Ok(Step::Asks(Question { text, back: Back::Again { call: call.clone(), keys: asked.keys().cloned().collect(), state: v["requestState"].clone() } }));
                }
                Event::Answer(Ok(v)) => {
                    let r = reply(&v);
                    return if v["isError"] == true { Err(if r.text.is_empty() { "it failed".into() } else { r.text }) } else { Ok(Step::Done(r)) };
                }
            }
        }
    }
}

fn who() -> Value {
    json!({"name": "QwkChat", "version": env!("CARGO_PKG_VERSION")})
}

/// What a question says, if a yes or no is all it needs.
fn question(p: &Value) -> Option<String> {
    let form = p["mode"].is_null() || p["mode"] == "form";
    let fields = p["requestedSchema"]["properties"].as_object().is_some_and(|f| !f.is_empty());
    let text = p["message"].as_str().unwrap_or("").trim();
    (form && !fields && !text.is_empty()).then(|| text.to_string())
}

fn short(v: &Value, max: usize) -> String {
    v.as_str().unwrap_or("").trim().chars().take(max).collect()
}

fn tool(v: &Value) -> Option<Tool> {
    let name = v["name"].as_str().filter(|n| !n.is_empty() && n.len() <= 128)?.to_string();
    let title = [&v["title"], &v["annotations"]["title"]].into_iter().map(|t| short(t, 60)).find(|t| !t.is_empty()).unwrap_or_else(|| name.replace(['_', '-'], " "));
    let schema = if v["inputSchema"].is_object() { v["inputSchema"].clone() } else { json!({"type": "object"}) };
    Some(Tool { title, about: short(&v["description"], 4000), schema, reads: v["annotations"]["readOnlyHint"] == true, asks: v["_meta"]["qwkchat/asks"] == true, name })
}

/// Only plain web addresses: they're opened in the browser, and become links on the phone page.
fn web(v: &Value) -> Option<String> {
    v.as_str().filter(|u| (u.starts_with("http://") || u.starts_with("https://")) && u.len() < 500 && !u.contains(|c: char| c.is_whitespace() || c.is_control() || "\"'<>".contains(c))).map(str::to_string)
}

fn link(v: &Value) -> Option<Link> {
    let url = web(&v["uri"])?;
    let name = [&v["title"], &v["name"]].into_iter().map(|t| short(t, 40)).find(|t| !t.is_empty())?;
    let places = v["_meta"]["qwkchat/where"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(str::to_string)).collect();
    Some(Link { name, about: short(&v["description"], 120), url, shared: web(&v["_meta"]["qwkchat/shared"]), places })
}

fn reply(v: &Value) -> Reply {
    let mut r = Reply::default();
    let mut texts: Vec<String> = Vec::new();
    for c in v["content"].as_array().into_iter().flatten() {
        match c["type"].as_str().unwrap_or("") {
            "text" => texts.push(c["text"].as_str().unwrap_or("").to_string()),
            "image" => r.images.extend(c["data"].as_str().map(str::to_string)),
            "resource" => texts.extend(c["resource"]["text"].as_str().map(str::to_string)),
            "resource_link" => texts.push(format!("{}: {}", c["name"].as_str().unwrap_or("Link"), c["uri"].as_str().unwrap_or(""))),
            _ => {}
        }
    }
    texts.retain(|t| !t.trim().is_empty());
    if texts.is_empty() && !v["structuredContent"].is_null() {
        texts.push(v["structuredContent"].to_string());
    }
    r.text = texts.join("\n\n");
    if let Some((at, _)) = r.text.char_indices().nth(MAX_TEXT) {
        r.text.truncate(at);
        r.text.push_str("\n… (cut here: it was longer)");
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server in this program: `f` gets each message, and what it returns is sent back.
    fn server(mut f: impl FnMut(&Value) -> Vec<Value> + Send + 'static) -> Client {
        let (from_client, to_server) = std::io::pipe().unwrap();
        let (from_server, mut to_client) = std::io::pipe().unwrap();
        std::thread::spawn(move || {
            for l in BufReader::new(from_client).lines().map_while(Result::ok) {
                for v in f(&serde_json::from_str(&l).unwrap()) {
                    // (a server may print a stray line)
                    let _ = writeln!(to_client, "hello\n{v}");
                }
            }
        });
        Client::over(to_server, from_server)
    }

    fn ok(m: &Value, result: Value) -> Vec<Value> {
        vec![json!({"jsonrpc": "2.0", "id": m["id"], "result": result})]
    }

    const SOON: Duration = Duration::from_secs(10);

    fn done(s: Result<Step, String>) -> Reply {
        match s {
            Ok(Step::Done(r)) => r,
            Ok(Step::Asks(q)) => panic!("asked: {}", q.text),
            Err(e) => panic!("{e}"),
        }
    }

    fn asked(s: Result<Step, String>) -> Question {
        match s {
            Ok(Step::Asks(q)) => q,
            _ => panic!("didn't ask"),
        }
    }

    #[test]
    fn a_server_of_the_new_kind() {
        let mut c = server(|m| {
            assert_eq!(m["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"], MODERN);
            match m["method"].as_str().unwrap() {
                "server/discover" => ok(m, json!({"supportedVersions": [MODERN], "capabilities": {"tools": {}, "resources": {}}, "instructions": " Be nice. "})),
                "tools/list" if m["params"]["cursor"].is_null() => ok(m, json!({"tools": [{"name": "look_up", "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": true}}], "nextCursor": "2", "ttlMs": 9000})),
                "tools/list" => ok(m, json!({"tools": [{"name": "change", "title": "Change it", "description": "d", "_meta": {"qwkchat/asks": true}}, {"title": "no name"}], "ttlMs": 9000})),
                "resources/list" => ok(m, json!({"resources": [
                    {"uri": "http://127.0.0.1:7871/", "name": "App", "_meta": {"qwkchat/where": ["pictures"], "qwkchat/shared": "javascript:alert(1)"}},
                    {"uri": "file:///c:/x", "name": "File"}, {"uri": "http://a b", "name": "Bad"}], "ttlMs": 5000})),
                "tools/call" => {
                    let p = &m["params"];
                    match (p["name"].as_str().unwrap(), p["inputResponses"]["ok"]["action"].as_str()) {
                        ("look_up", _) => ok(m, json!({"content": [{"type": "text", "text": "found"}, {"type": "image", "data": "aGk="}]})),
                        ("bad", _) => ok(m, json!({"content": [{"type": "text", "text": "no such thing"}], "isError": true})),
                        (_, None) => ok(m, json!({"resultType": "input_required", "requestState": "s1", "inputRequests": {"ok": {"method": "elicitation/create", "params": {"message": "Change it?", "requestedSchema": {"type": "object", "properties": {}}}}}})),
                        (_, Some(a)) => {
                            assert_eq!((p["requestState"].as_str(), p["arguments"]["x"].as_i64()), (Some("s1"), Some(1)));
                            ok(m, json!({"content": [{"type": "text", "text": a}]}))
                        }
                    }
                }
                x => panic!("{x}"),
            }
        });
        c.greet().unwrap();
        assert!(c.modern && c.instructions == "Be nice.");
        let (tools, links, good) = c.look().unwrap();
        assert_eq!((tools.len(), tools[0].title.as_str(), tools[0].reads, tools[0].asks, tools[1].reads, tools[1].asks), (2, "look up", true, false, false, true));
        assert_eq!((links.len(), links[0].name.as_str(), links[0].shared.as_deref(), links[0].places.as_slice()), (1, "App", None, ["pictures".to_string()].as_slice()));
        assert_eq!(good, Some(Duration::from_secs(5)));
        let on = AtomicBool::new(false);
        assert_eq!(done(c.call("look_up", &json!({}), SOON, &on)), Reply { text: "found".into(), images: vec!["aGk=".into()] });
        assert_eq!(c.call("bad", &Value::Null, SOON, &on).err().as_deref(), Some("no such thing"));
        for (yes, says) in [(true, "accept"), (false, "decline")] {
            let q = asked(c.call("change", &json!({"x": 1}), SOON, &on));
            assert_eq!(q.text, "Change it?");
            assert_eq!(done(c.answer(q, yes, SOON, &on)).text, says);
        }
    }

    #[test]
    fn a_server_of_the_old_kind() {
        let mut open = Value::Null;
        let mut c = server(move |m| match m["method"].as_str() {
            Some("server/discover") => vec![json!({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32601, "message": "?"}})],
            Some("initialize") => {
                assert!(m["params"]["_meta"].is_null());
                ok(m, json!({"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}}))
            }
            Some("notifications/initialized") => vec![json!({"jsonrpc": "2.0", "id": "p", "method": "ping"}), json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"})],
            Some("tools/list") => ok(m, json!({"tools": [{"name": "t"}]})),
            Some("tools/call") => {
                open = m["id"].clone();
                vec![json!({"jsonrpc": "2.0", "id": 77, "method": "elicitation/create", "params": {"message": "Sure?"}})]
            }
            None if m["id"] == "p" => vec![],
            None => {
                assert_eq!(m["id"], 77);
                vec![json!({"jsonrpc": "2.0", "id": open, "result": {"content": [{"type": "text", "text": m["result"]["action"]}]}})]
            }
            x => panic!("{x:?}"),
        });
        c.greet().unwrap();
        assert!(!c.modern);
        let (tools, links, good) = c.look().unwrap();
        assert!(tools.len() == 1 && links.is_empty() && good.is_none() && c.changed() && !c.changed());
        let on = AtomicBool::new(false);
        let q = asked(c.call("t", &json!({}), SOON, &on));
        assert_eq!(q.text, "Sure?");
        assert_eq!(done(c.answer(q, true, SOON, &on)).text, "accept");
    }

    #[test]
    fn stopping_and_ending() {
        let (tx, told) = channel();
        let c = server(move |m| {
            if m["method"] == "notifications/cancelled" {
                let _ = tx.send(m["params"]["requestId"].clone());
            }
            vec![]
        });
        let e = c.call("slow", &json!({}), SOON, &AtomicBool::new(true)).err();
        assert_eq!((e.as_deref(), told.recv_timeout(SOON).unwrap()), (Some("stopped"), json!(1)));
        assert_eq!(c.call("slow", &json!({}), Duration::from_millis(80), &AtomicBool::new(false)).err().as_deref(), Some("it took too long"));
        // one that ends while it's asked something
        let (from_client, to_server) = std::io::pipe().unwrap();
        let (from_server, to_client) = std::io::pipe().unwrap();
        std::thread::spawn(move || {
            let _ = BufReader::new(from_client).read_line(&mut String::new());
            drop(to_client);
        });
        let c = Client::over(to_server, from_server);
        assert_eq!(c.call("x", &json!({}), SOON, &AtomicBool::new(false)).err().as_deref(), Some("it ended in the middle of this"));
        assert!(c.gone() && c.call("x", &json!({}), SOON, &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn questions_and_long_answers() {
        assert_eq!(question(&json!({"message": " Go? ", "requestedSchema": {"type": "object", "properties": {}}})).as_deref(), Some("Go?"));
        assert!(question(&json!({"message": "Name?", "requestedSchema": {"properties": {"name": {"type": "string"}}}})).is_none());
        assert!(question(&json!({"mode": "url", "message": "Go there", "url": "https://x"})).is_none());
        let long = reply(&json!({"content": [{"type": "text", "text": "é".repeat(MAX_TEXT + 5)}]})).text;
        assert!(long.ends_with("it was longer)") && long.chars().filter(|c| *c == 'é').count() == MAX_TEXT);
        assert_eq!(reply(&json!({"content": [], "structuredContent": {"a": 1}})).text, "{\"a\":1}");
    }
}
