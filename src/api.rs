//! Chat backends. [`ChatBackend`] is the seam: the app only talks to the trait, so another endpoint
//! (a different server, a remote OpenAI-compatible API through a TLS proxy, a test double) slots in beside
//! [`OpenAiCompat`], which streams `POST /v1/chat/completions` from Strata over plain local HTTP.
//!
//! Privacy: the request body and every byte read back live in [`SecureBuf`]s (locked, wiped); nothing is logged.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::attach::Picture;
use crate::media::{self, Media};
use crate::secure::{SecureBuf, SecureText};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    System,
    User,
    Assistant,
    /// a tool's answer (web search results)
    Tool,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }
}

/// One message of the request, borrowed from the session (no copies of the text are made).
pub struct ChatMessage<'a> {
    pub role: Role,
    pub content: &'a str,
    /// pictures sent with a user message
    pub images: &'a [Picture],
    /// recordings and videos sent with it
    pub media: &'a [Media],
    /// the tools an assistant message called
    pub tool_calls: &'a [ToolCall],
    /// for a [`Role::Tool`] message: the call it answers
    pub tool_call_id: Option<&'a str>,
}

impl<'a> ChatMessage<'a> {
    pub fn text(role: Role, content: &'a str) -> Self {
        Self { role, content, images: &[], media: &[], tool_calls: &[], tool_call_id: None }
    }
}

/// A tool call the model made (only `web_search` is offered).
#[derive(Clone, Default, Debug)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// the arguments, as the JSON text the model wrote
    pub args: SecureText,
}

pub struct ChatRequest<'a> {
    pub model: &'a str,
    pub messages: Vec<ChatMessage<'a>>,
    pub max_tokens: Option<u32>,
    pub thinking: Thinking,
    pub dialect: Dialect,
    /// the tools offered, as a JSON list ("": none)
    pub tools: String,
    /// temperature and the like (from the agent, then the model's options); unset ones are left to the server
    pub sampling: Sampling,
    /// the model's own chat-template switches (`conversational_mode`, …), sent to llama.cpp as
    /// `chat_template_kwargs`
    pub switches: Vec<(String, bool)>,
}

/// Sampling settings; `None` leaves the server's own.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sampling {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<u32>,
    pub min_p: Option<f64>,
    pub repeat_penalty: Option<f64>,
    pub presence_penalty: Option<f64>,
    pub max_tokens: Option<u32>,
}

impl Sampling {
    /// `self`, with what it leaves unset taken from `under`.
    pub fn over(self, under: Sampling) -> Sampling {
        Sampling {
            temperature: self.temperature.or(under.temperature),
            top_p: self.top_p.or(under.top_p),
            top_k: self.top_k.or(under.top_k),
            min_p: self.min_p.or(under.min_p),
            repeat_penalty: self.repeat_penalty.or(under.repeat_penalty),
            presence_penalty: self.presence_penalty.or(under.presence_penalty),
            max_tokens: self.max_tokens.or(under.max_tokens),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        *self == Sampling::default()
    }

    pub fn to_json(self) -> serde_json::Value {
        let mut o = serde_json::Map::new();
        if let Some(x) = self.temperature { o.insert("temperature".into(), x.into()); }
        if let Some(x) = self.top_p { o.insert("top_p".into(), x.into()); }
        if let Some(x) = self.top_k { o.insert("top_k".into(), x.into()); }
        if let Some(x) = self.min_p { o.insert("min_p".into(), x.into()); }
        if let Some(x) = self.repeat_penalty { o.insert("repeat_penalty".into(), x.into()); }
        if let Some(x) = self.presence_penalty { o.insert("presence_penalty".into(), x.into()); }
        if let Some(x) = self.max_tokens { o.insert("max_tokens".into(), x.into()); }
        serde_json::Value::Object(o)
    }

    /// Read back what [`Self::to_json`] wrote (anything out of range is dropped).
    pub fn from_json(v: &serde_json::Value) -> Sampling {
        let f = |k: &str, lo: f64, hi: f64| v[k].as_f64().filter(|x| (lo..=hi).contains(x));
        let n = |k: &str, hi: u64| v[k].as_u64().filter(|&x| x > 0 && x <= hi).map(|x| x as u32);
        Sampling { temperature: f("temperature", 0.0, 5.0), top_p: f("top_p", 0.0, 1.0), top_k: n("top_k", 1000), min_p: f("min_p", 0.0, 1.0), repeat_penalty: f("repeat_penalty", 0.5, 2.0), presence_penalty: f("presence_penalty", -2.0, 2.0), max_tokens: n("max_tokens", 1_000_000) }
    }
}

/// Tool calls the model wrote as text instead of as real calls (some models do this now and then, after a round that
/// found nothing): `<tool_call><function=web_search><parameter=query>…` or
/// `<tool_call>{"name":"web_search","arguments":{"query":…}}`. Only tools that were `offered` count. Returns where
/// the first call starts in `content`, and each call's name and arguments; the closing tags may be missing.
pub fn text_tool_calls(content: &str, offered: &dyn Fn(&str) -> bool) -> Option<(usize, Vec<(String, serde_json::Value)>)> {
    let start = content.find("<tool_call>")?;
    let mut calls = Vec::new();
    for part in content[start..].split("<tool_call>").skip(1) {
        let part = part.split("</tool_call").next().unwrap_or(part);
        let (name, args) = if let Some(rest) = part.split_once("<function=").map(|(_, r)| r) {
            let Some((name, rest)) = rest.split_once('>') else { continue };
            let mut args = serde_json::Map::new();
            for p in rest.split("<parameter=").skip(1) {
                let Some((key, v)) = p.split_once('>') else { continue };
                let v = v.split("</parameter").next().unwrap_or(v).trim();
                args.insert(key.trim().to_string(), v.into());
            }
            (name.trim().to_string(), serde_json::Value::Object(args))
        } else {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(part.trim()) else { continue };
            let args = &v["arguments"];
            let args = if let Some(s) = args.as_str() { serde_json::from_str(s).unwrap_or_default() } else { args.clone() };
            (v["name"].as_str().unwrap_or("").to_string(), args)
        };
        // (some tools need nothing said)
        let bare = matches!(name.as_str(), crate::tools::LIST | crate::tools::CLOCK | crate::tools::INFO) && args.as_object().is_none_or(|o| o.is_empty());
        if bare && offered(&name) {
            calls.push((name, serde_json::json!({})));
        } else if offered(&name) && args.as_object().is_some_and(|o| o.values().any(|v| v.as_str().is_some_and(|t| !t.trim().is_empty()))) {
            calls.push((name, args));
        }
    }
    (!calls.is_empty()).then_some((start, calls))
}

/// How much the model should think before answering, chosen per chat.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Effort {
    /// send nothing: the server's own level applies (Strata's default, which QwkTray can change)
    #[default]
    Default,
    Off,
    Low,
    High,
    /// Strata's `xhigh`
    Max,
}

impl Effort {
    pub const ALL: [Effort; 5] = [Effort::Default, Effort::Off, Effort::Low, Effort::High, Effort::Max];

    pub fn label(self) -> &'static str {
        match self {
            Effort::Default => "Default",
            Effort::Off => "Off",
            Effort::Low => "Low",
            Effort::High => "High",
            Effort::Max => "Max",
        }
    }

    pub fn from_label(s: &str) -> Option<Effort> {
        // "On" is how llama.cpp models show thinking turned on
        if s == "On" {
            return Some(Effort::High);
        }
        Effort::ALL.into_iter().find(|e| e.label() == s)
    }

    /// As the window shows it for this server: llama.cpp models have only Off and On (sent as High).
    pub fn label_for(self, dialect: Dialect) -> &'static str {
        match (dialect, self) {
            (Dialect::LlamaCpp, Effort::High) => "On",
            _ => self.label(),
        }
    }

    /// Strata's `reasoning_effort` word (the Qwen4 template knows off, low, high and xhigh; "medium" is an error).
    fn strata_word(self) -> Option<&'static str> {
        match self {
            Effort::Default => None,
            Effort::Off => Some("off"),
            Effort::Low => Some("low"),
            Effort::High => Some("high"),
            Effort::Max => Some("xhigh"),
        }
    }

    /// Can this server take the level? llama.cpp only knows on (its default) and off.
    pub fn supported(self, dialect: Dialect) -> bool {
        match dialect {
            Dialect::Strata => true,
            Dialect::LlamaCpp => matches!(self, Effort::Default | Effort::Off | Effort::High),
        }
    }
}

/// The chat's thinking settings: a level and an optional cap on thinking tokens.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Thinking {
    pub effort: Effort,
    pub budget_tokens: Option<u32>,
}

/// How the server wants thinking settings spelled.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Dialect {
    /// top-level `reasoning_effort` / `reasoning_budget_tokens`
    #[default]
    Strata,
    /// llama.cpp `llama-server`: `chat_template_kwargs: {"enable_thinking": false|true}` for off and on
    LlamaCpp,
}

/// What a stream hands back as it arrives.
pub enum StreamEvent<'a> {
    /// the answer itself
    Content(&'a str),
    /// the model's thinking (`reasoning_content`), shown apart and never sent back
    Reasoning(&'a str),
    /// a piece of a tool call: calls are numbered by `index`; `id` and `name` come first, `args` in pieces
    ToolCall { index: usize, id: &'a str, name: &'a str, args: &'a str },
}

#[derive(Clone, Debug, Default)]
pub struct StreamStats {
    /// tokens generated (from `usage`, else the number of chunks)
    pub tokens: u64,
    /// decode speed: the server's own figure when it gives one, else tokens / time since the first token
    pub tok_s: Option<f64>,
    pub prompt_tokens: Option<u64>,
    pub finish: Option<String>,
}

#[derive(Clone, Debug)]
pub enum ApiError {
    /// nothing listening on the port
    Down,
    Http(u16, String),
    Protocol(String),
    Cancelled,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Down => write!(f, "The model isn't running."),
            ApiError::Http(code, msg) if msg.is_empty() => write!(f, "The model's server answered HTTP {code}."),
            ApiError::Http(code, msg) => write!(f, "The model's server answered HTTP {code}: {msg}"),
            ApiError::Protocol(msg) => write!(f, "The reply broke off: {msg}"),
            ApiError::Cancelled => write!(f, "Stopped."),
        }
    }
}

/// Stops a stream from another thread: sets the flag and shuts the socket so a blocked read returns at once.
#[derive(Clone, Default)]
pub struct Cancel(Arc<CancelInner>);

#[derive(Default)]
struct CancelInner {
    flag: AtomicBool,
    sock: Mutex<Option<TcpStream>>,
}

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.flag.store(true, Ordering::SeqCst);
        if let Some(s) = self.0.sock.lock().unwrap().take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    pub fn same(&self, other: &Cancel) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.flag.load(Ordering::SeqCst)
    }

    fn attach(&self, s: &TcpStream) {
        if let Ok(c) = s.try_clone() {
            *self.0.sock.lock().unwrap() = Some(c);
        }
        if self.is_cancelled() {
            self.cancel();
        }
    }
}

pub trait ChatBackend: Send + Sync {
    /// Stream one reply. `on` gets each piece as it arrives; the result says how it ended.
    fn stream_chat(&self, req: &ChatRequest, cancel: &Cancel, on: &mut dyn FnMut(StreamEvent)) -> Result<StreamStats, ApiError>;
}

/// An OpenAI-compatible server on this computer (Strata), plain HTTP to 127.0.0.1.
pub struct OpenAiCompat {
    /// shared with the server watcher, which follows the preset's port
    pub port: Arc<AtomicU16>,
    pub path: &'static str,
}

impl OpenAiCompat {
    pub fn local(port: Arc<AtomicU16>) -> Self {
        Self { port, path: "/v1/chat/completions" }
    }
}

/// Append `s` as a JSON string literal.
pub fn json_str(out: &mut SecureBuf, s: &str) {
    out.push(b'"');
    let mut start = 0;
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        let esc: Option<&[u8]> = match b {
            b'"' => Some(b"\\\""),
            b'\\' => Some(b"\\\\"),
            b'\n' => Some(b"\\n"),
            b'\r' => Some(b"\\r"),
            b'\t' => Some(b"\\t"),
            0..=0x1f => None,
            _ => continue,
        };
        out.extend(&bytes[start..i]);
        match esc {
            Some(e) => out.extend(e),
            None => out.extend(format!("\\u{:04x}", b).as_bytes()),
        }
        start = i + 1;
    }
    out.extend(&bytes[start..]);
    out.push(b'"');
}

pub fn request_body(req: &ChatRequest) -> SecureBuf {
    let pictures: usize = req.messages.iter().flat_map(|m| m.images).map(|p| p.data.len() * 4 / 3 + 80).sum::<usize>() + req.messages.iter().flat_map(|m| m.media).map(Media::size).sum::<usize>();
    let size: usize = req.messages.iter().map(|m| m.content.len() + 60 + m.tool_calls.iter().map(|c| c.args.len() + 120).sum::<usize>()).sum::<usize>() + pictures + 1200;
    let mut b = SecureBuf::with_capacity(size + size / 8);
    b.extend(b"{\"model\":");
    json_str(&mut b, req.model);
    b.extend(b",\"stream\":true,\"stream_options\":{\"include_usage\":true}");
    let sampling = Sampling { max_tokens: req.max_tokens.or(req.sampling.max_tokens), ..req.sampling };
    if let serde_json::Value::Object(o) = sampling.to_json() {
        for (k, v) in o {
            b.extend(format!(",\"{k}\":{v}").as_bytes());
        }
    }
    let t = req.thinking;
    match req.dialect {
        Dialect::Strata => {
            if let Some(word) = t.effort.strata_word() {
                b.extend(format!(",\"reasoning_effort\":\"{word}\"").as_bytes());
            }
            // a cap means nothing with thinking off
            if let Some(n) = t.budget_tokens.filter(|&n| n > 0 && t.effort != Effort::Off) {
                b.extend(format!(",\"reasoning_budget_tokens\":{n}").as_bytes());
            }
        }
        Dialect::LlamaCpp => {
            let mut kw = serde_json::Map::new();
            match t.effort {
                Effort::Default => {}
                Effort::Off => {
                    kw.insert("enable_thinking".into(), false.into());
                }
                _ => {
                    kw.insert("enable_thinking".into(), true.into());
                }
            }
            for (k, on) in &req.switches {
                kw.insert(k.clone(), (*on).into());
            }
            if !kw.is_empty() {
                b.extend(b",\"chat_template_kwargs\":");
                b.extend(serde_json::Value::Object(kw).to_string().as_bytes());
            }
        }
    }
    if !req.tools.is_empty() {
        b.extend(b",\"tools\":");
        b.extend(req.tools.as_bytes());
    }
    b.extend(b",\"messages\":[");
    for (i, m) in req.messages.iter().enumerate() {
        if i > 0 {
            b.push(b',');
        }
        b.extend(b"{\"role\":\"");
        b.extend(m.role.as_str().as_bytes());
        b.extend(b"\",\"content\":");
        if m.images.is_empty() && m.media.is_empty() {
            json_str(&mut b, m.content);
        } else {
            // OpenAI content parts: recordings and videos (before what's asked about them), the text, then each
            // picture as a data URL
            b.push(b'[');
            let mut first = true;
            for x in m.media {
                x.write(&mut b, &mut first);
            }
            if !m.content.is_empty() || m.media.is_empty() {
                media::comma(&mut b, &mut first);
                b.extend(b"{\"type\":\"text\",\"text\":");
                json_str(&mut b, m.content);
                b.push(b'}');
            }
            for p in m.images {
                b.extend(b",{\"type\":\"image_url\",\"image_url\":{\"url\":\"");
                crate::attach::data_url(p, &mut b);
                b.extend(b"\"}}");
            }
            b.push(b']');
        }
        if !m.tool_calls.is_empty() {
            b.extend(b",\"tool_calls\":[");
            for (j, c) in m.tool_calls.iter().enumerate() {
                if j > 0 {
                    b.push(b',');
                }
                b.extend(b"{\"id\":");
                json_str(&mut b, &c.id);
                b.extend(b",\"type\":\"function\",\"function\":{\"name\":");
                json_str(&mut b, &c.name);
                b.extend(b",\"arguments\":");
                json_str(&mut b, c.args.as_str());
                b.extend(b"}}");
            }
            b.push(b']');
        }
        if let Some(id) = m.tool_call_id {
            b.extend(b",\"tool_call_id\":");
            json_str(&mut b, id);
        }
        b.push(b'}');
    }
    b.extend(b"]}");
    b
}

/// Server-sent events, fed raw bytes as they arrive. Keeps the partial line in a [`SecureBuf`].
pub struct SseParser {
    buf: SecureBuf,
    pub done: bool,
    pub stats: StreamStats,
    chunks: u64,
    first: Option<Instant>,
    server_tok_s: Option<f64>,
    usage_tokens: Option<u64>,
}

impl SseParser {
    pub fn new() -> Self {
        Self { buf: SecureBuf::with_capacity(16 * 1024), done: false, stats: StreamStats::default(), chunks: 0, first: None, server_tok_s: None, usage_tokens: None }
    }

    /// Room to read straight into.
    pub fn spare(&mut self) -> &mut [u8] {
        self.buf.spare(8 * 1024)
    }

    /// `n` bytes were written into [`Self::spare`]: handle every complete line.
    pub fn commit(&mut self, n: usize, on: &mut dyn FnMut(StreamEvent)) -> Result<(), ApiError> {
        self.buf.advance(n);
        self.drain(on)
    }

    pub fn feed(&mut self, bytes: &[u8], on: &mut dyn FnMut(StreamEvent)) -> Result<(), ApiError> {
        self.buf.extend(bytes);
        self.drain(on)
    }

    fn drain(&mut self, on: &mut dyn FnMut(StreamEvent)) -> Result<(), ApiError> {
        while let Some(nl) = self.buf.as_bytes().iter().position(|&b| b == b'\n') {
            let result = {
                let line = &self.buf.as_bytes()[..nl];
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                let payload = line.strip_prefix(b"data:").map(|p| p.strip_prefix(b" ").unwrap_or(p));
                match payload {
                    Some(b"[DONE]") => {
                        self.done = true;
                        Ok(())
                    }
                    Some(p) if !p.is_empty() => match serde_json::from_slice::<Value>(p) {
                        Ok(v) => Self::event(&mut self.stats, &mut self.chunks, &mut self.first, &mut self.server_tok_s, &mut self.usage_tokens, &v, on),
                        Err(e) => Err(ApiError::Protocol(format!("bad event ({e})"))),
                    },
                    _ => Ok(()), // ": keep-alive" comments, event:/id: fields, blank separators
                }
            };
            self.buf.consume(nl + 1);
            result?;
        }
        Ok(())
    }

    fn event(stats: &mut StreamStats, chunks: &mut u64, first: &mut Option<Instant>, server_tok_s: &mut Option<f64>,
             usage_tokens: &mut Option<u64>, v: &Value, on: &mut dyn FnMut(StreamEvent)) -> Result<(), ApiError> {
        if let Some(err) = v.get("error") {
            let msg = err["message"].as_str().or(err.as_str()).unwrap_or("the server reported an error");
            return Err(ApiError::Http(500, msg.to_string()));
        }
        if let Some(choice) = v["choices"].get(0) {
            let delta = &choice["delta"];
            for (key, reasoning) in [("reasoning_content", true), ("reasoning", true), ("content", false)] {
                if let Some(s) = delta[key].as_str().filter(|s| !s.is_empty()) {
                    *chunks += 1;
                    first.get_or_insert_with(Instant::now);
                    on(if reasoning { StreamEvent::Reasoning(s) } else { StreamEvent::Content(s) });
                }
            }
            if let Some(calls) = delta["tool_calls"].as_array() {
                for (n, c) in calls.iter().enumerate() {
                    let f = &c["function"];
                    *chunks += 1;
                    first.get_or_insert_with(Instant::now);
                    on(StreamEvent::ToolCall {
                        index: c["index"].as_u64().map(|i| i as usize).unwrap_or(n),
                        id: c["id"].as_str().unwrap_or(""),
                        name: f["name"].as_str().unwrap_or(""),
                        args: f["arguments"].as_str().unwrap_or(""),
                    });
                }
            }
            if let Some(f) = choice["finish_reason"].as_str() {
                stats.finish = Some(f.to_string());
            }
        }
        if let Some(t) = v["timings"]["predicted_per_second"].as_f64() {
            *server_tok_s = Some(t);
        }
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            *usage_tokens = u["completion_tokens"].as_u64();
            stats.prompt_tokens = u["prompt_tokens"].as_u64();
        }
        Ok(())
    }

    /// Tokens so far and the live speed (tokens since the first one / time since then).
    pub fn live(&self) -> (u64, Option<f64>) {
        let rate = self.first.and_then(|t| {
            let s = t.elapsed().as_secs_f64();
            (s > 0.3 && self.chunks > 1).then(|| (self.chunks - 1) as f64 / s)
        });
        (self.chunks, rate)
    }

    pub fn finish(mut self) -> StreamStats {
        let (chunks, live) = self.live();
        self.stats.tokens = self.usage_tokens.unwrap_or(chunks);
        self.stats.tok_s = self.server_tok_s.or(live);
        self.stats
    }
}

/// Undoes `Transfer-Encoding: chunked` as bytes arrive, in place: chunk data is handed on as slices of the
/// input, so no copy of the text is made here.
#[derive(Default)]
struct Dechunk {
    state: ChunkState,
    size: usize,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum ChunkState {
    /// reading the hex size
    #[default]
    Size,
    /// skipping a chunk extension (`;name=value`) up to the line end
    Ext,
    /// `size` bytes of data left
    Data,
    /// the CRLF after the data
    DataEnd,
    /// the 0-size chunk was read: skip trailers, the reply is over
    Done,
}

impl Dechunk {
    fn ended(&self) -> bool {
        self.state == ChunkState::Done
    }

    fn feed(&mut self, mut input: &[u8], out: &mut dyn FnMut(&[u8]) -> Result<(), ApiError>) -> Result<(), ApiError> {
        let bad = || ApiError::Protocol("bad chunked framing".into());
        while !input.is_empty() {
            match self.state {
                ChunkState::Data => {
                    let n = self.size.min(input.len());
                    out(&input[..n])?;
                    input = &input[n..];
                    self.size -= n;
                    if self.size == 0 {
                        self.state = ChunkState::DataEnd;
                    }
                    continue;
                }
                ChunkState::Done => return Ok(()),
                _ => {}
            }
            let c = input[0];
            input = &input[1..];
            match (self.state, c) {
                (ChunkState::Size, b'0'..=b'9' | b'a'..=b'f' | b'A'..=b'F') => {
                    let d = (c as char).to_digit(16).unwrap() as usize;
                    self.size = self.size.checked_mul(16).and_then(|v| v.checked_add(d)).filter(|&v| v < 1 << 30).ok_or_else(bad)?;
                }
                (ChunkState::Size, b';') => self.state = ChunkState::Ext,
                (ChunkState::Size | ChunkState::Ext, b'\r') | (ChunkState::Size, b' ' | b'\t') | (ChunkState::Ext, _) if c != b'\n' => {}
                (ChunkState::Size | ChunkState::Ext, b'\n') => {
                    self.state = if self.size == 0 { ChunkState::Done } else { ChunkState::Data };
                }
                (ChunkState::DataEnd, b'\r') => {}
                (ChunkState::DataEnd, b'\n') => {
                    self.state = ChunkState::Size;
                    self.size = 0;
                }
                _ => return Err(bad()),
            }
        }
        Ok(())
    }
}

impl ChatBackend for OpenAiCompat {
    fn stream_chat(&self, req: &ChatRequest, cancel: &Cancel, on: &mut dyn FnMut(StreamEvent)) -> Result<StreamStats, ApiError> {
        let port = self.port.load(Ordering::Relaxed);
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(1500)).map_err(|_| ApiError::Down)?;
        cancel.attach(&s);
        // long: the model may be loading before the first byte (Strata sends keep-alive comments meanwhile)
        let _ = s.set_read_timeout(Some(Duration::from_secs(600)));
        let _ = s.set_write_timeout(Some(Duration::from_secs(30)));
        let _ = s.set_nodelay(true);
        let body = request_body(req);
        // HTTP/1.0: Strata answers with a plain stream closed at the end; llama.cpp's server may still send chunked
        let head = format!(
            "POST {} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n{app}\r\nContent-Type: application/json\r\nAccept: text/event-stream\r\nContent-Length: {}\r\n\r\n",
            self.path,
            body.len(),
            app = crate::server::APP_HEADER
        );
        let io = |e: std::io::Error| if cancel.is_cancelled() { ApiError::Cancelled } else { ApiError::Protocol(e.to_string()) };
        s.write_all(head.as_bytes()).map_err(io)?;
        s.write_all(body.as_bytes()).map_err(io)?;
        drop(body);

        // status line and headers
        let mut head_buf = SecureBuf::with_capacity(4096);
        let header_end = loop {
            let spare = head_buf.spare(2048);
            let n = s.read(spare).map_err(io)?;
            if n == 0 {
                return Err(if cancel.is_cancelled() { ApiError::Cancelled } else { ApiError::Protocol("the connection closed".into()) });
            }
            head_buf.advance(n);
            if let Some(p) = head_buf.as_bytes().windows(4).position(|w| w == b"\r\n\r\n") {
                break p + 4;
            }
            if head_buf.len() > 64 * 1024 {
                return Err(ApiError::Protocol("headers too long".into()));
            }
        };
        let headers = String::from_utf8_lossy(&head_buf.as_bytes()[..header_end]).to_string();
        let code: u16 = headers.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        let chunked = headers.to_ascii_lowercase().contains("transfer-encoding: chunked");
        if code != 200 {
            let mut rest = SecureBuf::new();
            rest.extend(&head_buf.as_bytes()[header_end..]);
            // (to its announced length: the connection can stay open after it)
            let len = headers.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.trim().parse::<usize>().ok()).unwrap_or(usize::MAX);
            while rest.len() < len {
                let spare = rest.spare(4096);
                match s.read(spare) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => rest.advance(n),
                }
                if rest.len() > 256 * 1024 {
                    break;
                }
            }
            let msg = serde_json::from_slice::<Value>(rest.as_bytes())
                .ok()
                .and_then(|v| v["error"]["message"].as_str().or(v["error"].as_str()).or(v["detail"].as_str()).map(str::to_string))
                .unwrap_or_default();
            return Err(ApiError::Http(code, msg));
        }

        let mut sse = SseParser::new();
        if chunked {
            // undo the chunk framing on the way in: raw bytes go through a locked buffer, wiped after each read
            let mut dechunk = Dechunk::default();
            let mut raw = SecureBuf::with_capacity(8 * 1024);
            dechunk.feed(&head_buf.as_bytes()[header_end..], &mut |d| sse.feed(d, on))?;
            drop(head_buf);
            while !sse.done && !dechunk.ended() {
                raw.clear();
                let spare = raw.spare(8 * 1024);
                match s.read(spare) {
                    Ok(0) => break,
                    Ok(n) => {
                        raw.advance(n);
                        dechunk.feed(raw.as_bytes(), &mut |d| sse.feed(d, on))?;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(io(e)),
                }
                if cancel.is_cancelled() {
                    return Err(ApiError::Cancelled);
                }
            }
        } else {
            sse.feed(&head_buf.as_bytes()[header_end..], on)?;
            drop(head_buf);
            while !sse.done {
                let spare = sse.spare();
                match s.read(spare) {
                    Ok(0) => break,
                    Ok(n) => sse.commit(n, on)?,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(io(e)),
                }
                if cancel.is_cancelled() {
                    return Err(ApiError::Cancelled);
                }
            }
        }
        if cancel.is_cancelled() {
            return Err(ApiError::Cancelled);
        }
        let _ = s.shutdown(Shutdown::Both);
        Ok(sse.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_escapes_text() {
        let req = ChatRequest {
            model: "m",
            messages: vec![ChatMessage::text(Role::User, "a \"quote\"\nnew\\line\u{1}é")],
            max_tokens: Some(5),
            thinking: Thinking::default(),
            dialect: Dialect::Strata,
            tools: String::new(),
            sampling: Sampling::default(),
            switches: Vec::new(),
        };
        let body = request_body(&req);
        let v: Value = serde_json::from_slice(body.as_bytes()).unwrap();
        assert_eq!(v["messages"][0]["content"], "a \"quote\"\nnew\\line\u{1}é");
        assert_eq!(v["stream"], true);
        assert_eq!(v["max_tokens"], 5);
        // Default sends no thinking fields at all, so the server's own level applies
        assert!(v.get("reasoning_effort").is_none() && v.get("reasoning_budget_tokens").is_none() && v.get("chat_template_kwargs").is_none());
        assert!(v.get("tools").is_none());
    }

    #[test]
    fn body_tools_pictures_and_tool_messages() {
        let pic = crate::attach::tests::tiny_picture();
        let call = ToolCall { id: "call_1".into(), name: "web_search".into(), args: SecureText::from_str("{\"query\":\"x\"}") };
        let calls = [call];
        let pics = [pic];
        let req = ChatRequest {
            model: "m",
            messages: vec![
                ChatMessage { role: Role::User, content: "what is this?", images: &pics, media: &[], tool_calls: &[], tool_call_id: None },
                ChatMessage { role: Role::Assistant, content: "", images: &[], media: &[], tool_calls: &calls, tool_call_id: None },
                ChatMessage { role: Role::Tool, content: "[1] result", images: &[], media: &[], tool_calls: &[], tool_call_id: Some("call_1") },
            ],
            max_tokens: None,
            thinking: Thinking::default(),
            dialect: Dialect::Strata,
            tools: crate::tools::Offer { web: true, ..Default::default() }.json(),
            sampling: Sampling::default(),
            switches: Vec::new(),
        };
        let v: Value = serde_json::from_slice(request_body(&req).as_bytes()).unwrap();
        assert_eq!(v["tools"][0]["function"]["name"], "web_search");
        let parts = &v["messages"][0]["content"];
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[0]["text"], "what is this?");
        let url = parts[1]["image_url"]["url"].as_str().unwrap();
        assert!(url.starts_with("data:image/png;base64,iVBOR"), "{}", &url[..40]);
        assert_eq!(v["messages"][1]["tool_calls"][0]["function"]["arguments"], "{\"query\":\"x\"}");
        assert_eq!(v["messages"][1]["tool_calls"][0]["id"], "call_1");
        assert_eq!(v["messages"][2]["role"], "tool");
        assert_eq!(v["messages"][2]["tool_call_id"], "call_1");
    }

    #[test]
    fn tool_calls_written_as_text() {
        let xml = "Let me look.\n<tool_call>\n<function=web_search>\n<parameter=query>\nPython latest release\n</parameter>\n</function>\n</tool_call";
        let web = |n: &str| n == "web_search";
        let q = |t: &str| ("web_search".to_string(), serde_json::json!({"query": t}));
        assert_eq!(text_tool_calls(xml, &web), Some((13, vec![q("Python latest release")])));
        let js = "<tool_call>\n{\"name\": \"web_search\", \"arguments\": {\"query\": \"a b\"}}\n</tool_call>\n<tool_call>{\"name\":\"web_search\",\"arguments\":\"{\\\"query\\\":\\\"c\\\"}\"}</tool_call>";
        assert_eq!(text_tool_calls(js, &web), Some((0, vec![q("a b"), q("c")])));
        // other tools, with several parameters; one that wasn't offered isn't run
        let img = "<tool_call><function=make_image><parameter=prompt>a cat</parameter><parameter=shape>wide</parameter></function></tool_call>";
        assert_eq!(text_tool_calls(img, &|n| n == "make_image"), Some((0, vec![("make_image".to_string(), serde_json::json!({"prompt": "a cat", "shape": "wide"}))])));
        assert_eq!(text_tool_calls(img, &web), None);
        assert_eq!(text_tool_calls("<tool_call>{\"name\":\"other\",\"arguments\":{}}</tool_call>", &web), None);
        assert_eq!(text_tool_calls("plain answer", &web), None);
        // a tool that needs nothing said
        let l = |n: &str| n == "list_files";
        for bare in ["{\"name\":\"list_files\",\"arguments\":{}}", "{\"name\":\"list_files\"}", "<function=list_files></function>"] {
            assert_eq!(text_tool_calls(&format!("<tool_call>{bare}</tool_call>"), &l), Some((0, vec![("list_files".to_string(), serde_json::json!({}))])), "{bare}");
        }
    }

    #[test]
    fn sse_tool_call_pieces() {
        let stream = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_9\",\"type\":\"function\",\"function\":{\"name\":\"web_search\",\"arguments\":\"\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"query\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"rust\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let mut p = SseParser::new();
        let (mut id, mut name, mut args) = (String::new(), String::new(), String::new());
        p.feed(stream.as_bytes(), &mut |e| {
            if let StreamEvent::ToolCall { index, id: i, name: n, args: a } = e {
                assert_eq!(index, 0);
                id.push_str(i);
                name.push_str(n);
                args.push_str(a);
            }
        })
        .unwrap();
        assert_eq!((id.as_str(), name.as_str(), args.as_str()), ("call_9", "web_search", "{\"query\":\"rust\"}"));
        assert_eq!(p.finish().finish.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn dechunk_feeds_sse_split_anywhere() {
        let events = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hm\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        // framing as cpp-httplib writes it, with an extension and a trailer thrown in
        let (a, b) = events.split_at(30);
        let wire = format!("{:x}\r\n{a}\r\n{:X};ext=1\r\n{b}\r\n0\r\nX-Trailer: y\r\n\r\n", a.len(), b.len());
        for step in [1, 3, 7, 64, wire.len()] {
            let mut d = Dechunk::default();
            let mut p = SseParser::new();
            let (mut content, mut thinking) = (String::new(), String::new());
            let mut on = |ev: StreamEvent| match ev {
                StreamEvent::Content(s) => content.push_str(s),
                StreamEvent::Reasoning(s) => thinking.push_str(s),
                StreamEvent::ToolCall { .. } => {}
            };
            for piece in wire.as_bytes().chunks(step) {
                d.feed(piece, &mut |x| p.feed(x, &mut on)).unwrap();
            }
            assert!(p.done && d.ended(), "step {step}");
            assert_eq!((content.as_str(), thinking.as_str()), ("Hello", "hm"), "step {step}");
        }
        let mut d = Dechunk::default();
        assert!(d.feed(b"zz\r\n", &mut |_| Ok(())).is_err());
    }

    fn body_for(effort: Effort, cap: Option<u32>, dialect: Dialect) -> Value {
        let req = ChatRequest {
            model: "m",
            messages: vec![ChatMessage::text(Role::User, "hi")],
            max_tokens: None,
            thinking: Thinking { effort, budget_tokens: cap },
            dialect,
            tools: String::new(),
            sampling: Sampling::default(),
            switches: Vec::new(),
        };
        serde_json::from_slice(request_body(&req).as_bytes()).unwrap()
    }

    #[test]
    fn body_thinking_strata() {
        let words = [(Effort::Off, "off"), (Effort::Low, "low"), (Effort::High, "high"), (Effort::Max, "xhigh")];
        for (effort, word) in words {
            let v = body_for(effort, None, Dialect::Strata);
            assert_eq!(v["reasoning_effort"], word, "{effort:?}");
            assert!(v.get("reasoning_budget_tokens").is_none());
            assert!(v.get("chat_template_kwargs").is_none());
        }
        // the cap goes with any level that thinks, Default included; never "medium"
        assert_eq!(body_for(Effort::Default, Some(200), Dialect::Strata)["reasoning_budget_tokens"], 200);
        assert!(body_for(Effort::Default, Some(200), Dialect::Strata).get("reasoning_effort").is_none());
        assert_eq!(body_for(Effort::Max, Some(4096), Dialect::Strata)["reasoning_budget_tokens"], 4096);
        assert!(body_for(Effort::Off, Some(200), Dialect::Strata).get("reasoning_budget_tokens").is_none());
        assert!(body_for(Effort::Low, Some(0), Dialect::Strata).get("reasoning_budget_tokens").is_none());
        for e in Effort::ALL {
            assert_ne!(body_for(e, None, Dialect::Strata)["reasoning_effort"], "medium");
        }
    }

    #[test]
    fn body_thinking_llama_cpp() {
        let off = body_for(Effort::Off, Some(200), Dialect::LlamaCpp);
        assert_eq!(off["chat_template_kwargs"]["enable_thinking"], false);
        assert!(off.get("reasoning_effort").is_none() && off.get("reasoning_budget_tokens").is_none());
        let def = body_for(Effort::Default, Some(200), Dialect::LlamaCpp);
        assert!(def.get("chat_template_kwargs").is_none() && def.get("reasoning_effort").is_none() && def.get("reasoning_budget_tokens").is_none());
        // On (High) turns the template's thinking on; there are no levels or caps
        let on = body_for(Effort::High, Some(200), Dialect::LlamaCpp);
        assert_eq!(on["chat_template_kwargs"]["enable_thinking"], true);
        assert!(on.get("reasoning_effort").is_none() && on.get("reasoning_budget_tokens").is_none());
        assert!(Effort::Off.supported(Dialect::LlamaCpp) && Effort::High.supported(Dialect::LlamaCpp) && !Effort::Low.supported(Dialect::LlamaCpp) && !Effort::Max.supported(Dialect::LlamaCpp));
        assert_eq!((Effort::High.label_for(Dialect::LlamaCpp), Effort::High.label_for(Dialect::Strata)), ("On", "High"));
        assert_eq!(Effort::from_label("On"), Some(Effort::High));
    }

    #[test]
    fn body_sampling_and_switches() {
        let mut req = ChatRequest {
            model: "llama:gemma4-12b",
            messages: vec![ChatMessage::text(Role::User, "hi")],
            max_tokens: None,
            thinking: Thinking { effort: Effort::Off, budget_tokens: None },
            dialect: Dialect::LlamaCpp,
            tools: String::new(),
            sampling: Sampling { temperature: Some(0.7), top_k: Some(40), max_tokens: Some(512), ..Sampling::default() },
            switches: vec![("conversational_mode".into(), true)],
        };
        let v: Value = serde_json::from_slice(request_body(&req).as_bytes()).unwrap();
        assert_eq!(v["temperature"], 0.7);
        assert_eq!(v["top_k"], 40);
        assert_eq!(v["max_tokens"], 512);
        assert!(["top_p", "min_p", "repeat_penalty", "presence_penalty"].iter().all(|k| v.get(k).is_none()));
        let both = Sampling { repeat_penalty: Some(1.05), presence_penalty: Some(-0.5), ..Sampling::default() };
        assert_eq!(both.to_json(), serde_json::json!({"repeat_penalty": 1.05, "presence_penalty": -0.5}));
        assert_eq!(Sampling::from_json(&both.to_json()), both);
        assert_eq!(Sampling { repeat_penalty: Some(1.2), ..Sampling::default() }.over(both), Sampling { repeat_penalty: Some(1.2), ..both });
        assert_eq!(v["chat_template_kwargs"], serde_json::json!({"enable_thinking": false, "conversational_mode": true}));
        // the request's own max_tokens wins; switches are llama.cpp's only
        req.max_tokens = Some(9);
        req.dialect = Dialect::Strata;
        let v: Value = serde_json::from_slice(request_body(&req).as_bytes()).unwrap();
        assert_eq!(v["max_tokens"], 9);
        assert!(v.get("chat_template_kwargs").is_none());

        let s = Sampling { temperature: Some(0.2), ..Sampling::default() }.over(Sampling { temperature: Some(1.0), top_p: Some(0.9), ..Sampling::default() });
        assert_eq!((s.temperature, s.top_p), (Some(0.2), Some(0.9)));
        assert_eq!(Sampling::from_json(&s.to_json()), s);
        assert!(Sampling::from_json(&serde_json::json!({"temperature": 9.0, "top_k": 0})).is_empty());
    }

    #[test]
    fn sse_splits_across_reads() {
        let stream = concat!(
            ": keep-alive\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hm\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"},\"finish_reason\":\"stop\"}],\"timings\":{\"predicted_per_second\":70.5}}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":3}}\n\n",
            "data: [DONE]\n\n"
        );
        let mut p = SseParser::new();
        let (mut content, mut thinking) = (String::new(), String::new());
        for piece in stream.as_bytes().chunks(7) {
            p.feed(piece, &mut |e| match e {
                StreamEvent::Content(s) => content.push_str(s),
                StreamEvent::Reasoning(s) => thinking.push_str(s),
                StreamEvent::ToolCall { .. } => {}
            })
            .unwrap();
        }
        assert!(p.done);
        assert_eq!(content, "Hello");
        assert_eq!(thinking, "hm");
        let st = p.finish();
        assert_eq!(st.tokens, 3);
        assert_eq!(st.tok_s, Some(70.5));
        assert_eq!(st.finish.as_deref(), Some("stop"));
    }

    #[test]
    fn sse_error_event() {
        let mut p = SseParser::new();
        let r = p.feed(b"data: {\"error\":{\"message\":\"context too long\"}}\n\n", &mut |_| {});
        assert!(matches!(r, Err(ApiError::Http(_, m)) if m == "context too long"));
    }
}
