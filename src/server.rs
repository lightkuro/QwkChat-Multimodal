//! Finding the model server the tray runs and asking it how it is. Two kinds:
//!
//! - **Strata** (a preset name): port from Strata's launch config; `/health`; busy from `/metrics`;
//!   unload with `POST /v1/unload`.
//! - **llama.cpp `llama-server`** (a preset `llama:<name>`): port from the tray's `llama_models` entry; `/health`
//!   (503 while loading); busy from `/slots`; unload by asking the tray (`QwkTray.exe --unload`), which stops the
//!   process.
//!
//! Read-only on disk: this module reads the tray's settings and Strata's launch config, and never writes.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::api::Dialect;

pub const DEFAULT_PORT: u16 = 8080;
/// llama-server's own default port, for a `llama_models` entry without one
pub const DEFAULT_LLAMA_PORT: u16 = 8080;
pub const LLAMA_PREFIX: &str = "llama:";
/// Who we are to the gateway. The same on every request: two names would be two apps, which wait for each other.
pub const APP_HEADER: &str = "X-App: QwkChat";

/// Where QwkTray keeps its settings: on Linux not beside the program.
#[cfg(unix)]
pub fn launcher_dir() -> PathBuf {
    crate::linux::config_home().join("qwktray")
}

#[cfg(windows)]
pub fn launcher_dir() -> PathBuf {
    let here = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).unwrap_or_default();
    launcher_in(here, &PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()))
}

/// QwkTray belongs in the folder QwkChat is in (`here`). When it isn't there (e.g. running from target\), an install
/// from before the apps were renamed is still found in its folder, "Qwen Launcher".
#[cfg_attr(unix, allow(dead_code))]
fn launcher_in(here: PathBuf, home: &Path) -> PathBuf {
    if ["tray-settings.json", "QwkTray.exe", "QwenTray.exe"].iter().any(|f| here.join(f).exists()) {
        return here;
    }
    let old = home.join("Qwen Launcher");
    if old.is_dir() { old } else { here }
}

/// Beside this program, or on PATH.
#[cfg(unix)]
pub fn tray_exe() -> PathBuf {
    let here = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).unwrap_or_default();
    ["qwktray", "QwkTray"].iter().map(|n| here.join(n)).find(|p| p.is_file()).or_else(|| crate::linux::on_path("qwktray")).unwrap_or_else(|| here.join("qwktray"))
}

#[cfg(windows)]
pub fn tray_exe() -> PathBuf {
    // (it was called QwenTray.exe before)
    let dir = launcher_dir();
    let old = dir.join("QwenTray.exe");
    let new = dir.join("QwkTray.exe");
    if !new.exists() && old.exists() { old } else { new }
}

/// Start one of our own programs, QwkTray or another QwkChat, to go on by itself.
pub fn start_program(exe: &Path, args: &[&str]) -> std::io::Result<()> {
    #[cfg(unix)]
    return crate::linux::start_program(exe, args);
    #[cfg(windows)]
    std::process::Command::new(exe).args(args).spawn().map(|_| ())
}

/// QwkTray's model packs.
fn packs_dir() -> PathBuf {
    #[cfg(unix)]
    return crate::linux::data_home().join("qwktray").join("extensions");
    #[cfg(windows)]
    launcher_dir().join("extensions")
}

fn read_json(path: &PathBuf) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    Strata,
    LlamaCpp,
}

impl Kind {
    pub fn dialect(self) -> Dialect {
        match self {
            Kind::Strata => Dialect::Strata,
            Kind::LlamaCpp => Dialect::LlamaCpp,
        }
    }
}

/// Where to reach the server, and what kind it is: all the status calls need.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Server {
    pub kind: Kind,
    pub port: u16,
}

/// Which preset the tray runs, and its port. With no model picked in the tray (or no tray), the names are empty and
/// the port is the default one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// as the tray names it: a Strata preset, or `llama:<name>`
    pub preset: String,
    /// for the window: the preset, or the llama.cpp model's name
    pub name: String,
    pub port: u16,
    pub kind: Kind,
}

impl Endpoint {
    pub fn server(&self) -> Server {
        Server { kind: self.kind, port: self.port }
    }
}

/// The server in use, shared with worker threads (the watcher updates it when the tray switches models).
/// The port is its own atomic so the chat backend can follow it too.
pub struct Current {
    pub port: Arc<AtomicU16>,
    llama: AtomicBool,
}

impl Current {
    pub fn new(s: Server) -> Arc<Self> {
        Arc::new(Self { port: Arc::new(AtomicU16::new(s.port)), llama: AtomicBool::new(s.kind == Kind::LlamaCpp) })
    }

    pub fn set(&self, s: Server) {
        self.llama.store(s.kind == Kind::LlamaCpp, Ordering::Relaxed);
        self.port.store(s.port, Ordering::Relaxed);
    }

    pub fn get(&self) -> Server {
        let kind = if self.llama.load(Ordering::Relaxed) { Kind::LlamaCpp } else { Kind::Strata };
        Server { kind, port: self.port.load(Ordering::Relaxed) }
    }
}

pub fn discover() -> Endpoint {
    discover_for("")
}

/// The tray's current model (`want` empty), or the model `want` names (a Strata preset or `llama:<name>`).
pub fn discover_for(want: &str) -> Endpoint {
    let settings = read_json(&launcher_dir().join("tray-settings.json"));
    #[cfg(unix)]
    let strata = crate::linux::data_home().join("strata").join("launch");
    #[cfg(windows)]
    let strata = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Strata").join("launch");
    resolve(settings.as_ref(), want, |preset| {
        read_json(&strata.join(format!("{preset}.json")))
            .and_then(|v| v.get("port").and_then(Value::as_u64))
            .and_then(|p| u16::try_from(p).ok())
    })
}

/// The endpoint for the tray's settings (`strata_port` reads a Strata preset's launch config). `want` picks a model
/// other than the tray's current one.
fn resolve(settings: Option<&Value>, want: &str, strata_port: impl Fn(&str) -> Option<u16>) -> Endpoint {
    let preset = Some(want)
        .filter(|w| !w.is_empty())
        .or_else(|| settings.and_then(|v| v.get("preset").and_then(Value::as_str)))
        .unwrap_or_default()
        .to_string();
    if let Some(name) = preset.strip_prefix(LLAMA_PREFIX) {
        let entry = settings
            .and_then(|v| v.get("llama_models").and_then(Value::as_array))
            .and_then(|models| models.iter().find(|m| m.get("name").and_then(Value::as_str) == Some(name)));
        let port = entry
            .and_then(|m| m.get("port").and_then(Value::as_u64))
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p != 0)
            .unwrap_or(DEFAULT_LLAMA_PORT);
        return Endpoint { name: name.to_string(), preset: preset.clone(), port, kind: Kind::LlamaCpp };
    }
    let port = strata_port(&preset).unwrap_or(DEFAULT_PORT);
    Endpoint { name: preset.clone(), preset, port, kind: Kind::Strata }
}

/// Has the whole HTTP answer arrived, going by its Content-Length or its last chunk (false with neither: it ends
/// when the server closes)?
fn whole(raw: &[u8]) -> bool {
    let Some(split) = raw[..raw.len().min(16 * 1024)].windows(4).position(|w| w == b"\r\n\r\n") else { return false };
    let Ok(head) = std::str::from_utf8(&raw[..split]) else { return false };
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        return raw.ends_with(b"\r\n0\r\n\r\n");
    }
    let len = head.lines().skip(1).filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"));
    len.and_then(|(_, v)| v.trim().parse::<usize>().ok()).is_some_and(|n| raw.len() >= split + 4 + n)
}

/// A small HTTP/1.0 request to 127.0.0.1 for status calls (bodies here hold no chat text).
fn request(port: u16, method: &str, path: &str, body: Option<&str>, timeout: Duration) -> Option<(u16, Value)> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(400).min(timeout)).ok()?;
    s.set_read_timeout(Some(timeout)).ok()?;
    s.set_write_timeout(Some(timeout)).ok()?;
    let body = body.unwrap_or("");
    let head = if method == "POST" {
        format!("POST {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n{APP_HEADER}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", body.len())
    } else {
        format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n{APP_HEADER}\r\n\r\n")
    };
    s.write_all(head.as_bytes()).ok()?;
    s.write_all(body.as_bytes()).ok()?;
    let mut buf = Vec::new();
    let mut piece = [0u8; 8192];
    // up to its announced length: a server's child process can hold the connection open after the answer
    while !whole(&buf) {
        match s.read(&mut piece).ok()? {
            0 => break,
            n => buf.extend_from_slice(&piece[..n]),
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let (headers, payload) = text.split_once("\r\n\r\n")?;
    let code = headers.split_whitespace().nth(1)?.parse().ok()?;
    Some((code, serde_json::from_str(payload).unwrap_or(Value::Null)))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Health {
    pub up: bool,
    pub loaded: bool,
    /// llama-server is up but still loading its model (it answers 503 meanwhile)
    pub loading: bool,
    pub model: String,
    pub max_context: Option<u64>,
    /// the model reads pictures (Strata: the preset has its vision reader; llama.cpp: started with --mmproj)
    pub images: bool,
    /// it listens to sound (llama.cpp: its projector file has that part)
    pub sound: bool,
}

/// Does a server on this PC answer `/health`?
pub fn answers(port: u16) -> bool {
    matches!(request(port, "GET", "/health", None, Duration::from_millis(1500)), Some((200, _)))
}

pub fn health(s: Server) -> Health {
    let mut h = health_from(s.kind, request(s.port, "GET", "/health", None, Duration::from_millis(1500)));
    if s.kind == Kind::LlamaCpp && h.loaded {
        // llama-server says what it reads, and its context size, in /props
        if let Some((200, v)) = request(s.port, "GET", "/props", None, Duration::from_millis(1500)) {
            props_into(&mut h, &v);
        }
    }
    h
}

fn props_into(h: &mut Health, v: &Value) {
    h.images = v["modalities"]["vision"].as_bool().unwrap_or(false);
    h.sound = v["modalities"]["audio"].as_bool().unwrap_or(false);
    h.max_context = v["default_generation_settings"]["n_ctx"].as_u64().or(h.max_context);
}

fn health_from(kind: Kind, reply: Option<(u16, Value)>) -> Health {
    match (kind, reply) {
        (Kind::Strata, Some((200, v))) => Health {
            up: true,
            loaded: v["loaded"].as_bool().unwrap_or(false),
            loading: false,
            model: v["model"].as_str().unwrap_or_default().to_string(),
            max_context: v["max_context"].as_u64(),
            images: v["images"].as_bool().unwrap_or(false),
            sound: false,
        },
        // llama-server: 200 {"status":"ok"} when ready, 503 while loading; it has one model, loaded while it runs
        (Kind::LlamaCpp, Some((200, _))) => Health { up: true, loaded: true, ..Health::default() },
        (Kind::LlamaCpp, Some((503, _))) => Health { up: true, loading: true, ..Health::default() },
        _ => Health::default(),
    }
}

/// Is a request running or queued right now? None when the server didn't answer.
pub fn busy(s: Server) -> Option<bool> {
    match s.kind {
        Kind::Strata => {
            let (code, v) = request(s.port, "GET", "/metrics", None, Duration::from_secs(2))?;
            (code == 200).then(|| strata_busy(&v))
        }
        Kind::LlamaCpp => {
            let (code, v) = request(s.port, "GET", "/slots", None, Duration::from_secs(2))?;
            if code == 200 { slots_busy(&v) } else { None }
        }
    }
}

/// llama-server's `/slots`: busy when any slot `is_processing`. None if the reply isn't a slot list
/// (`/slots` turned off with `--no-slots`, or still loading), so the caller keeps waiting rather than guessing.
fn slots_busy(v: &Value) -> Option<bool> {
    let slots = v.as_array()?;
    Some(slots.iter().any(|s| s["is_processing"].as_bool().unwrap_or(false)))
}

/// Strata's `/metrics`: `live.running` when the server reports it, else its state (anything but idle/unloaded is
/// busy); and anything queued.
fn strata_busy(v: &Value) -> bool {
    let live = &v["live"];
    let queued = live["queued"].as_f64().unwrap_or(0.0) > 0.0;
    let running = match live["running"].as_f64() {
        Some(r) => r > 0.0,
        None => !matches!(live["state"].as_str().unwrap_or("idle"), "idle" | "unloaded" | ""),
    };
    running || queued
}

pub enum Unload {
    Done,
    /// the model wasn't loaded (it may be loading right now)
    NotLoaded,
    Busy,
    Failed(String),
}

/// Free the model, and with it the KV cache (and, in Strata, the conversations it parks in RAM for prefix reuse).
pub fn unload(s: Server) -> Unload {
    match s.kind {
        Kind::Strata => unload_strata(s.port),
        Kind::LlamaCpp => unload_llama(s),
    }
}

/// llama-server has no unload call: the tray stops the process (`QwkTray.exe --unload`). Done once the server
/// stops answering.
fn unload_llama(s: Server) -> Unload {
    if !health(s).up {
        return Unload::NotLoaded;
    }
    let exe = tray_exe();
    if let Err(e) = start_program(&exe, &["--unload"]) {
        return Unload::Failed(format!("couldn't run {}: {e}", exe.display()));
    }
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(400));
        if !health(s).up {
            return Unload::Done;
        }
    }
    Unload::Failed("the model server is still running after QwkTray was asked to stop it".into())
}

fn unload_strata(port: u16) -> Unload {
    match request(port, "POST", "/v1/unload", Some("{}"), Duration::from_secs(30)) {
        Some((200, v)) => match v["status"].as_str() {
            Some("unloaded") | None => Unload::Done,
            Some("not loaded") => Unload::NotLoaded,
            Some("busy") => Unload::Busy,
            Some(other) => Unload::Failed(format!("Strata said: {other}")),
        },
        Some((409, _)) | Some((503, _)) => Unload::Busy,
        Some((code, v)) => Unload::Failed(v["error"]["message"].as_str().map(str::to_string).unwrap_or(format!("HTTP {code}"))),
        None => Unload::Failed("Strata didn't answer.".into()),
    }
}

// ---- QwkTray's model gateway ----------------------------------------------------------------------------------
//
// Newer trays serve a gateway on 127.0.0.1 (`gateway_port` in tray-settings.json, 0 = off). Asked for a model by
// name, the tray loads it (unloading others to make room) and forwards the request as is. Without it, QwkChat
// talks to the tray's current model directly, as before.

/// The gateway's port from the tray's settings (None: an older tray, or turned off).
pub fn gateway_port_setting() -> Option<u16> {
    let v = read_json(&launcher_dir().join("tray-settings.json"))?;
    v.get("gateway_port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).filter(|&p| p != 0)
}

/// The gateway's port if one is set and answering as QwkTray's.
pub fn gateway() -> Option<u16> {
    let port = gateway_port_setting()?;
    match request(port, "GET", "/health", None, Duration::from_millis(800)) {
        Some((200, v)) if v["gateway"] == "qwen-tray" => Some(port),
        _ => None,
    }
}

/// A model the gateway offers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelInfo {
    /// what to send as `model`: a Strata preset or `llama:<name>`
    pub id: String,
    /// as the tray shows it
    pub name: String,
    /// text, voice or image
    pub kind: String,
    pub loaded: bool,
    /// the tray's current text model
    pub current: bool,
    /// loading it unloads every other model
    pub large: bool,
    pub vram_gb: f64,
    /// memory it takes besides (0: not known), and whether part of the model itself runs from there because it
    /// doesn't fit on the card
    pub ram_gb: f64,
    pub offload: bool,
    /// auto, keep or manual (manual: the tray won't load it on request)
    pub policy: String,
    /// an image model that can start from pictures
    pub takes_images: bool,
    /// the other PC's name (QwkTray's Multi-device), for a model only that one has
    pub on: String,
    /// … and for a voice or image model here that it would run now, so that nothing has to be unloaded for it
    pub also_on: String,
}

impl ModelInfo {
    /// The PC that would do this voice or image model's work, when that's the other one. (Chat models only there are
    /// treated as they always were.)
    pub fn there(&self) -> &str {
        if self.kind == "text" { "" } else if self.on.is_empty() { &self.also_on } else { &self.on }
    }

    pub fn kind_of(&self) -> Kind {
        if self.id.starts_with(LLAMA_PREFIX) { Kind::LlamaCpp } else { Kind::Strata }
    }
}

/// Every model the gateway offers: text, voice and image (trays without `all` list only text models).
pub fn gateway_models(port: u16) -> Option<Vec<ModelInfo>> {
    match request(port, "GET", "/v1/models?all=1", None, Duration::from_millis(1500))? {
        (200, v) => {
            let mut models = models_from(&v);
            // (a voice model only the other PC has comes with no note on its backend here)
            *BACKENDS.lock().unwrap() = v["data"].as_array().into_iter().flatten().filter(|m| m["on"].is_string()).filter_map(|m| Some((m["id"].as_str()?.to_string(), m["backend"].as_str()?.to_string()))).collect();
            let settings = read_json(&launcher_dir().join("tray-settings.json")).unwrap_or(Value::Null);
            for m in models.iter_mut().filter(|m| m.kind == "text") {
                offload_into(m, &settings, &|p| std::fs::metadata(p).map(|f| f.len()).unwrap_or(0));
            }
            Some(models)
        }
        _ => None,
    }
}

/// The other PC's name, when the tray would send this request there as things are now (`GET /x/plan`). `part`: an image
/// model's workflow, or the voice. None: it runs here, or a tray that doesn't say.
pub fn gateway_sends_to(port: u16, model: &str, kind: &str, part: &str) -> Option<String> {
    let (name, voice) = match (kind, part) {
        ("image", w) if !w.is_empty() && !model.contains(':') => (format!("{model}:{w}"), ""),
        ("voice", v) => (model.to_string(), v),
        _ => (model.to_string(), ""),
    };
    let more = if voice.is_empty() { String::new() } else { format!("&voice={}", url_word(voice)) };
    match request(port, "GET", &format!("/x/plan?model={}{more}", url_word(&name)), None, Duration::from_secs(3))? {
        (200, v) => v["on"].as_str().filter(|n| !n.is_empty() && v["can_load"] == true).map(str::to_string),
        _ => None,
    }
}

/// How much RAM a model could get now, in GB, by the gateway's count (None: a tray that doesn't say).
pub fn gateway_ram(port: u16) -> Option<f64> {
    match request(port, "GET", "/x/memory", None, Duration::from_millis(1500))? {
        (200, v) => v["models"]["ram_room_gb"].as_f64(),
        _ => None,
    }
}

pub struct JobState {
    pub state: String,
    pub step: u64,
    /// 0 when the image app doesn't say
    pub steps: u64,
    /// how many looks at it there were so far (0 from trays that keep none)
    pub previews: u64,
}

/// How far a picture is. None: no such job (yet), or a tray that doesn't keep count.
pub fn gateway_job(port: u16, id: &str) -> Option<JobState> {
    match request(port, "GET", &format!("/x/jobs/{}", url_word(id)), None, Duration::from_secs(3))? {
        (200, v) => Some(JobState { state: v["state"].as_str()?.to_string(), step: v["step"].as_u64().unwrap_or(0), steps: v["steps"].as_u64().unwrap_or(0), previews: v["previews"].as_u64().unwrap_or(0) }),
        _ => None,
    }
}

/// Does part of this chat model run from RAM? From how the tray starts it; how much, unless the gateway says, from
/// the size of its files.
fn offload_into(m: &mut ModelInfo, settings: &Value, size: &dyn Fn(&str) -> u64) {
    let Some(name) = m.id.strip_prefix(LLAMA_PREFIX) else {
        // Strata keeps what it uses most on the card and the rest in RAM
        m.offload = true;
        return;
    };
    let Some(e) = settings["llama_models"].as_array().into_iter().flatten().find(|x| x["name"].as_str() == Some(name)) else { return };
    m.offload = e["cpu_moe"].as_bool() == Some(true) || e["gpu_layers"].as_u64().is_some_and(|n| n < 99);
    let gguf = e["gguf"].as_str().unwrap_or("");
    if !m.offload || m.ram_gb > 0.0 || m.vram_gb <= 0.0 || gguf.is_empty() {
        return;
    }
    // a model in pieces: name-00001-of-00003.gguf
    let total = match gguf.rfind("-00001-of-").and_then(|i| Some((i, gguf.get(i + 10..i + 15)?.parse::<u32>().ok()?))) {
        Some((i, n)) => (1..=n.min(99)).map(|k| size(&format!("{}-{k:05}-of-{n:05}{}", &gguf[..i], &gguf[i + 15..]))).sum(),
        None => size(gguf),
    };
    m.ram_gb = (total as f64 / (1u64 << 30) as f64 - m.vram_gb * 0.8).max(0.0).round();
}

fn models_from(v: &Value) -> Vec<ModelInfo> {
    v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m["id"].as_str()?.to_string();
            Some(ModelInfo {
                name: m["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(&id).to_string(),
                kind: m["kind"].as_str().unwrap_or("text").to_string(),
                loaded: m["loaded"].as_bool().unwrap_or(false),
                current: m["current"].as_bool().unwrap_or(false),
                large: m["large"].as_bool().unwrap_or(false),
                vram_gb: m["vram_gb"].as_f64().unwrap_or(0.0),
                ram_gb: m["ram_gb"].as_f64().unwrap_or(0.0),
                offload: false,
                takes_images: m["takes_images"].as_bool().unwrap_or(false),
                policy: m["policy"].as_str().unwrap_or("auto").to_string(),
                on: m["on"].as_str().unwrap_or("").to_string(),
                also_on: m["also_on"].as_str().unwrap_or("").to_string(),
                id,
            })
        })
        .collect()
}

/// What the gateway knows of a model without loading it (`GET /x/info`; trays without it answer 404 → None).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelDetails {
    /// how much context it's given, and the most it was made for
    pub ctx: Option<u64>,
    pub max_ctx: Option<u64>,
    pub vision: Option<bool>,
    /// it listens to sound (None: an older tray, or its file couldn't be read)
    pub audio: Option<bool>,
    /// the switches its chat template reads, with their defaults (`conversational_mode`, …)
    pub flags: Vec<(String, bool)>,
    /// the model's own sampling defaults
    pub sampling: Vec<(String, f64)>,
}

pub fn gateway_details(port: u16, id: &str) -> Option<ModelDetails> {
    let path = format!("/x/info?model={}", url_word(id));
    match request(port, "GET", &path, None, Duration::from_millis(2500))? {
        (200, v) => Some(details_from(&v)),
        _ => None,
    }
}

/// A model id in a query string (ids are names: letters, digits, `-_.:`; anything else is escaped).
fn url_word(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.:".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// Template variables that aren't switches for the user: the template's own plumbing, and thinking (its own
/// control in the window).
const NOT_SWITCHES: [&str; 9] = ["bos_token", "eos_token", "add_generation_prompt", "messages", "tools", "enable_thinking", "preserve_thinking", "documents", "custom_tools"];

fn details_from(v: &Value) -> ModelDetails {
    let flags = v["template_flags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let name = f["name"].as_str()?;
            // only on/off switches are offered
            let default = match &f["default"] {
                Value::Bool(b) => *b,
                Value::Null => false,
                _ => return None,
            };
            (!NOT_SWITCHES.contains(&name)).then(|| (name.to_string(), default))
        })
        .collect();
    let sampling = v["sampling"].as_object().map(|o| o.iter().filter_map(|(k, x)| Some((k.clone(), x.as_f64()?))).collect()).unwrap_or_default();
    ModelDetails { ctx: v["ctx"].as_u64(), max_ctx: v["max_ctx"].as_u64(), vision: v["vision"].as_bool(), audio: v["audio"].as_bool(), flags, sampling }
}

/// The voice model QwkTray uses when a request names none.
pub fn tray_default_voice() -> String {
    read_json(&launcher_dir().join("tray-settings.json")).and_then(|v| v["default_voice"].as_str().map(str::to_string)).unwrap_or_default()
}

/// POST a JSON body to the gateway and read the whole answer into locked memory (pictures, speech). Bodies here
/// may hold chat text: they go only to 127.0.0.1, and both ways stay in [`SecureBuf`]s. An error answer comes
/// back as the gateway's message. `cancel` ends the wait early.
pub fn gateway_post(port: u16, path: &str, body: &[u8], timeout: Duration, cancel: Option<&std::sync::atomic::AtomicBool>) -> Result<crate::secure::SecureBuf, String> {
    post(port, path, "application/json", body, timeout, cancel)
}

/// A form with a file in it (speech recognition, voice samples): its content type and its body.
pub fn form(fields: &[(&str, &str)], file: Option<(&str, &crate::secure::SecureBuf)>) -> (String, crate::secure::SecureBuf) {
    let mut id = [0u8; 16];
    let _ = getrandom::fill(&mut id);
    let edge: String = id.iter().map(|b| format!("{b:02x}")).collect();
    let mut b = crate::secure::SecureBuf::with_capacity(1024 + fields.iter().map(|f| f.1.len() + 120).sum::<usize>() + file.map_or(0, |f| f.1.len()));
    for (name, value) in fields {
        b.extend(format!("--{edge}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes());
        b.extend(value.as_bytes());
        b.extend(b"\r\n");
    }
    if let Some((name, wav)) = file {
        b.extend(format!("--{edge}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"sound.wav\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes());
        b.extend(wav.as_bytes());
        b.extend(b"\r\n");
    }
    b.extend(format!("--{edge}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={edge}"), b)
}

/// The newest look at a picture being made (PNG or JPEG bytes), from a tray that keeps them.
pub fn gateway_preview(port: u16, id: &str) -> Option<crate::secure::SecureBuf> {
    ask(port, &format!("GET /x/jobs/{}/preview HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n{APP_HEADER}\r\n\r\n", url_word(id)), &[], Duration::from_secs(4), None).ok().filter(|b| b.len() > 16)
}

/// The backends of the voice models only the other PC has, as the tray last listed them.
static BACKENDS: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

/// The backend a voice model runs on ("breeze", "audiocpp"), by the tray's own note on it; "" when it has none.
pub fn voice_backend(id: &str) -> String {
    let safe = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) && !id.contains("..");
    let v = if safe { read_json(&packs_dir().join(format!("{id}.json"))) } else { None };
    let there = || BACKENDS.lock().unwrap().iter().find(|b| b.0 == id).map(|b| b.1.clone());
    v.and_then(|v| v["backend"].as_str().map(str::to_string)).or_else(there).unwrap_or_default()
}

/// The program that runs speech recognition here, if the tray knows one (it's the same that runs some voices).
pub fn audio_server() -> Option<std::path::PathBuf> {
    std::fs::read_dir(packs_dir()).ok()?.flatten().filter_map(|e| read_json(&e.path())).filter(|v| v["backend"] == "audiocpp").find_map(|v| Some(std::path::PathBuf::from(v["exe"].as_str()?))).filter(|p| p.is_file())
}

/// POST a body to a server on this PC, as [`gateway_post`] says.
pub fn post(port: u16, path: &str, ctype: &str, body: &[u8], timeout: Duration, cancel: Option<&std::sync::atomic::AtomicBool>) -> Result<crate::secure::SecureBuf, String> {
    let head = format!("POST {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n{APP_HEADER}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\n\r\n", body.len());
    ask(port, &head, body, timeout, cancel)
}

fn ask(port: u16, head: &str, body: &[u8], timeout: Duration, cancel: Option<&std::sync::atomic::AtomicBool>) -> Result<crate::secure::SecureBuf, String> {
    use crate::secure::SecureBuf;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|_| "QwkTray's gateway didn't answer".to_string())?;
    s.set_write_timeout(Some(Duration::from_secs(30))).ok();
    // short reads, so a cancel is noticed while the tray works
    s.set_read_timeout(Some(Duration::from_millis(500))).ok();
    s.write_all(head.as_bytes()).and_then(|_| s.write_all(body)).map_err(|e| format!("couldn't send to the gateway ({e})"))?;
    let until = Instant::now() + timeout;
    let mut buf = SecureBuf::with_capacity(64 * 1024);
    // (until the announced length is here: the connection may stay open after it, held by a model server that the
    // tray started meanwhile)
    while !whole(buf.as_bytes()) {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err("stopped".into());
        }
        if Instant::now() > until {
            return Err("QwkTray took too long".into());
        }
        if buf.len() > 96 << 20 {
            return Err("the answer was too big".into());
        }
        let spare = buf.spare(64 * 1024);
        match s.read(spare) {
            Ok(0) => break,
            Ok(n) => buf.advance(n),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(format!("the gateway's answer broke off ({e})")),
        }
    }
    answer(buf.as_bytes())
}

/// The body of a whole answer, or what its error says.
fn answer(raw: &[u8]) -> Result<crate::secure::SecureBuf, String> {
    use crate::secure::SecureBuf;
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("the gateway's answer was cut short")?;
    let headers = String::from_utf8_lossy(&raw[..split]).to_ascii_lowercase();
    let code: u16 = headers.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    let payload = &raw[split + 4..];
    let mut out = SecureBuf::with_capacity(payload.len());
    if headers.contains("transfer-encoding: chunked") {
        dechunk(payload, &mut out);
    } else {
        out.extend(payload);
    }
    if code != 200 {
        let v: Value = serde_json::from_slice(out.as_bytes()).unwrap_or(Value::Null);
        let msg = v["error"]["message"].as_str().or(v["error"].as_str()).map(str::to_string).unwrap_or_else(|| format!("HTTP {code}"));
        return Err(msg);
    }
    Ok(out)
}

/// POST something to be spoken. A voice server that streams raw samples (16-bit mono, `audio/pcm`) has them handed to
/// `got` as they come, with their rate; any other answer comes back whole.
pub fn post_speech(port: u16, path: &str, ctype: &str, body: &[u8], timeout: Duration, cancel: &std::sync::atomic::AtomicBool, got: &mut dyn FnMut(u32, &[u8])) -> Result<Option<crate::secure::SecureBuf>, String> {
    use crate::secure::SecureBuf;
    let head = format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{APP_HEADER}\r\nConnection: close\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\n\r\n", body.len());
    let mut s = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_secs(2)).map_err(|_| "QwkTray's gateway didn't answer".to_string())?;
    s.set_write_timeout(Some(Duration::from_secs(30))).ok();
    s.set_read_timeout(Some(Duration::from_millis(100))).ok();
    s.set_nodelay(true).ok();
    s.write_all(head.as_bytes()).and_then(|_| s.write_all(body)).map_err(|e| format!("couldn't send to the gateway ({e})"))?;
    let until = Instant::now() + timeout;
    let mut buf = SecureBuf::with_capacity(256 * 1024);
    // where the body starts, and the rate and whether it's chunked when it is a stream of samples
    let mut stream: Option<(u32, bool)> = None;
    let mut at = 0;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("stopped".into());
        }
        if Instant::now() > until || buf.len() > 96 << 20 {
            return Err("the voice took too long".into());
        }
        let mut ended = false;
        match s.read(buf.spare(32 * 1024)) {
            Ok(0) => ended = true,
            Ok(n) => buf.advance(n),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(format!("the voice's answer broke off ({e})")),
        }
        if at == 0 {
            if let Some(i) = buf.as_bytes().windows(4).position(|w| w == b"\r\n\r\n") {
                at = i + 4;
                let h = String::from_utf8_lossy(&buf.as_bytes()[..i]).to_ascii_lowercase();
                let value = |name: &str| h.lines().find_map(|l| l.strip_prefix(name)).map(str::trim);
                if h.split_whitespace().nth(1) == Some("200") && value("content-type:").is_some_and(|c| c.starts_with("audio/pcm")) {
                    let rate = value("x-sample-rate:").and_then(|r| r.parse().ok()).unwrap_or(24_000);
                    stream = Some((rate, value("transfer-encoding:") == Some("chunked")));
                }
            }
        }
        match stream {
            Some((rate, true)) => loop {
                // (whole chunks only; they're a fraction of a second each)
                let rest = &buf.as_bytes()[at..];
                let Some(i) = rest.windows(2).position(|w| w == b"\r\n") else { break };
                let size = usize::from_str_radix(String::from_utf8_lossy(&rest[..i]).split(';').next().unwrap_or("").trim(), 16).map_err(|_| "the voice's answer was garbled".to_string())?;
                if size == 0 {
                    return Ok(None);
                }
                if rest.len() < i + 4 + size {
                    break;
                }
                got(rate, &rest[i + 2..i + 2 + size]);
                at += i + 4 + size;
            },
            Some((rate, false)) => {
                got(rate, &buf.as_bytes()[at..]);
                at = buf.len();
            }
            None if at > 0 && (ended || whole(buf.as_bytes())) => return answer(buf.as_bytes()).map(Some),
            None => {}
        }
        if ended {
            return if stream.is_some_and(|x| !x.1) { Ok(None) } else { Err("the voice's answer was cut short".into()) };
        }
    }
}

/// A chunked body, joined.
fn dechunk(mut b: &[u8], out: &mut crate::secure::SecureBuf) {
    while let Some(i) = b.windows(2).position(|w| w == b"\r\n") {
        let size = usize::from_str_radix(String::from_utf8_lossy(&b[..i]).split(';').next().unwrap_or("").trim(), 16).unwrap_or(0);
        if size == 0 || b.len() < i + 2 + size {
            break;
        }
        out.extend(&b[i + 2..i + 2 + size]);
        b = &b[(i + 4 + size).min(b.len())..];
    }
}

/// Is the model working, by the gateway's count (its own requests and leases on it, and what the model's server
/// reports)? None: no answer (an older tray).
pub fn gateway_busy(port: u16, id: &str) -> Option<bool> {
    let path = format!("/x/busy?model={}", url_word(id));
    match request(port, "GET", &path, None, Duration::from_secs(3))? {
        (200, v) if v["model"].as_str() == Some(id) => v["busy"].as_bool(),
        _ => None,
    }
}

/// Ask the gateway to unload a model. It waits for the model to be idle first (up to 10 min), so call it once
/// [`gateway_busy`] says it is.
pub fn gateway_unload(port: u16, id: &str) -> Unload {
    let mut body = String::from("{\"model\":");
    body.push_str(&serde_json::to_string(id).unwrap());
    body.push('}');
    match request(port, "POST", "/x/unload", Some(&body), Duration::from_secs(90)) {
        // it names the model it acted on: an id it didn't know means its current model, which isn't what we asked
        Some((200, v)) if v["model"].as_str() == Some(id) => {
            if v["loaded"].as_bool() == Some(false) { Unload::Done } else { Unload::Failed("QwkTray says it's still loaded".into()) }
        }
        Some((200, v)) => Unload::Failed(format!("QwkTray unloaded {} instead", v["model"].as_str().unwrap_or("another model"))),
        Some((409, _)) => Unload::Busy,
        // a tray that knows the id no more (it was removed): nothing of it can be loaded
        Some((404, _)) => Unload::NotLoaded,
        Some((code, v)) => Unload::Failed(v["error"]["message"].as_str().map(str::to_string).unwrap_or(format!("HTTP {code}"))),
        None => Unload::Failed("QwkTray's gateway didn't answer.".into()),
    }
}

/// Ask the gateway to load a model, making room as needed, and wait for it.
pub fn gateway_load(port: u16, id: &str) -> bool {
    let body = serde_json::json!({ "model": id }).to_string();
    matches!(request(port, "POST", "/x/load", Some(&body), Duration::from_secs(600)), Some((200, v)) if v["model"].as_str() == Some(id))
}

/// Strata's server may run without its model: put it in memory now rather than with the next message.
pub fn load_strata(port: u16) -> bool {
    matches!(request(port, "POST", "/v1/load", Some("{}"), Duration::from_secs(600)), Some((200, _)))
}

/// Take a picture back that ComfyUI is making or has queued: the job whose workflow holds `prompt`. Other jobs
/// (ComfyUI may be the user's own, open beside this) aren't touched. Keeps looking while the gateway may still be
/// about to start it, up to `wait`.
///
/// (Newer trays stop it themselves when the request is closed. Another image app than ComfyUI is left to them:
/// asking for ComfyUI's queue would start ComfyUI.)
pub fn stop_picture(port: u16, model: &str, prompt: &str, wait: Duration) {
    if !model.starts_with("comfyui") {
        return;
    }
    let until = Instant::now() + wait;
    let ours = |job: &Value| holds(&job[2], prompt);
    loop {
        // (asking ComfyUI itself starts it when it isn't running, so only while it works)
        if gateway_busy(port, model) == Some(true) {
            if let Some((200, q)) = request(port, "GET", "/comfy/queue", None, Duration::from_secs(5)) {
                if let Some(job) = q["queue_pending"].as_array().into_iter().flatten().find(|j| ours(j)) {
                    let body = serde_json::json!({ "delete": [job[1]] }).to_string();
                    let _ = request(port, "POST", "/comfy/queue", Some(&body), Duration::from_secs(5));
                    return;
                }
                if let Some(job) = q["queue_running"].as_array().into_iter().flatten().find(|j| ours(j)) {
                    let body = serde_json::json!({ "prompt_id": job[1] }).to_string();
                    let _ = request(port, "POST", "/comfy/interrupt", Some(&body), Duration::from_secs(5));
                    return;
                }
            }
        }
        if Instant::now() >= until {
            return;
        }
        std::thread::sleep(Duration::from_millis(1000));
    }
}

/// Is `text` one of the strings in `v`?
fn holds(v: &Value, text: &str) -> bool {
    match v {
        Value::String(s) => s.contains(text),
        Value::Array(a) => a.iter().any(|x| holds(x, text)),
        Value::Object(o) => o.values().any(|x| holds(x, text)),
        _ => false,
    }
}

#[cfg(unix)]
pub use crate::linux::gpu_gb;

/// The graphics card's memory in GB, from its driver's registry entry (the card with the most wins; 0: unknown).
#[cfg(windows)]
pub fn gpu_gb() -> f64 {
    use windows_sys::Win32::System::Registry::*;
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let mut best = 0u64;
    for i in 0..10 {
        let key = wide(&format!(r"SYSTEM\CurrentControlSet\Control\Class\{{4d36e968-e325-11ce-bfc1-08002be10318}}\{i:04}"));
        let (mut mem, mut len) = (0u64, 8u32);
        let rc = unsafe {
            RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), wide("HardwareInformation.qwMemorySize").as_ptr(), RRF_RT_REG_QWORD | RRF_RT_REG_BINARY,
                         std::ptr::null_mut(), &mut mem as *mut u64 as *mut _, &mut len)
        };
        if rc == 0 {
            best = best.max(mem);
        }
    }
    best as f64 / (1u64 << 30) as f64
}

/// Ask the tray to start its current model (`QwkTray.exe --start`; a running tray takes the command over).
pub fn start_model() -> Result<(), String> {
    let exe = tray_exe();
    if !exe.is_file() {
        return Err(if cfg!(windows) { "QwkChat needs QwkTray to run models, and it isn't here. Put QwkChat.exe in the same folder as QwkTray.exe." } else { "QwkChat needs QwkTray to run models, and it isn't installed." }.into());
    }
    start_program(&exe, &["--start"])
        .map_err(|e| format!("Couldn't run {}: {e}", exe.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolves_strata_and_llama_presets() {
        let strata = |p: &str| (p == "qwen4-35b").then_some(8085).or((p == "other").then_some(8090));
        // no settings, or no model picked yet: no name, and the default port
        let none = Endpoint { preset: String::new(), name: String::new(), port: DEFAULT_PORT, kind: Kind::Strata };
        assert_eq!(resolve(None, "", strata), none);
        assert_eq!(resolve(Some(&json!({"preset": null})), "", strata), none);
        // a Strata preset reads its launch config
        assert_eq!(resolve(Some(&json!({"preset": "qwen4-35b"})), "", strata).port, 8085);
        assert_eq!(resolve(Some(&json!({"preset": "other"})), "", strata).port, 8090);
        assert_eq!(resolve(Some(&json!({"preset": "unknown"})), "", strata).port, DEFAULT_PORT);

        let settings = json!({
            "preset": "llama:gemma-12b",
            "llama_models": [
                {"name": "phi", "gguf": "C:/m/phi.gguf", "ctx": 4096, "gpu_layers": 99, "port": 8091},
                {"name": "gemma-12b", "gguf": "C:/m/gemma.gguf", "ctx": 8192, "gpu_layers": 40, "port": 8092}
            ]
        });
        let ep = resolve(Some(&settings), "", strata);
        // a chat can ask for another model than the tray's current one
        assert_eq!(resolve(Some(&settings), "llama:phi", strata).port, 8091);
        assert_eq!(resolve(Some(&settings), "other", strata), Endpoint { preset: "other".into(), name: "other".into(), port: 8090, kind: Kind::Strata });
        assert_eq!(ep, Endpoint { preset: "llama:gemma-12b".into(), name: "gemma-12b".into(), port: 8092, kind: Kind::LlamaCpp });
        assert_eq!(ep.server(), Server { kind: Kind::LlamaCpp, port: 8092 });
        assert_eq!(ep.kind.dialect(), Dialect::LlamaCpp);
        // a llama preset with no matching entry (or no port) falls back to llama-server's default port
        let missing = resolve(Some(&json!({"preset": "llama:gone", "llama_models": []})), "", strata);
        assert_eq!((missing.kind, missing.port, missing.name.as_str()), (Kind::LlamaCpp, DEFAULT_LLAMA_PORT, "gone"));
    }

    #[test]
    fn the_trays_folder() {
        let d = std::env::temp_dir().join(format!("qwkchat-launcher-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (here, home) = (d.join("here"), d.join("home"));
        std::fs::create_dir_all(&here).unwrap();
        // nothing anywhere: beside this program, where QwkTray belongs
        assert_eq!(launcher_in(here.clone(), &home), here);
        // an install from before the rename
        std::fs::create_dir_all(home.join("Qwen Launcher")).unwrap();
        assert_eq!(launcher_in(here.clone(), &home), home.join("Qwen Launcher"));
        // beside the tray: always that one
        std::fs::write(here.join("QwkTray.exe"), "").unwrap();
        assert_eq!(launcher_in(here.clone(), &home), here);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn what_runs_from_ram() {
        let settings = json!({"llama_models": [
            {"name": "small", "gguf": "C:/m/small.gguf", "gpu_layers": 999, "cpu_moe": false},
            {"name": "moe", "gguf": "C:/m/moe-00001-of-00002.gguf", "gpu_layers": 999, "cpu_moe": true},
            {"name": "big", "gguf": "C:/m/big.gguf", "gpu_layers": 29}]});
        let size = |p: &str| match p { "C:/m/big.gguf" => 18u64 << 30, "C:/m/moe-00001-of-00002.gguf" | "C:/m/moe-00002-of-00002.gguf" => 10 << 30, _ => 4 << 30 };
        let of = |id: &str, vram_gb: f64| {
            let mut m = ModelInfo { id: id.into(), vram_gb, ..Default::default() };
            offload_into(&mut m, &settings, &size);
            (m.offload, m.ram_gb)
        };
        assert_eq!(of("llama:small", 5.0), (false, 0.0));
        assert_eq!(of("llama:moe", 10.0), (true, 12.0));
        assert_eq!(of("llama:big", 11.0), (true, 9.0));
        assert_eq!(of("qwen4", 11.0), (true, 0.0));
        assert_eq!(of("llama:gone", 5.0), (false, 0.0));
    }

    #[test]
    fn llama_health_and_slots() {
        let ready = health_from(Kind::LlamaCpp, Some((200, json!({"status": "ok"}))));
        assert!(ready.up && ready.loaded && !ready.loading);
        let loading = health_from(Kind::LlamaCpp, Some((503, json!({"error": {"code": 503, "message": "Loading model", "type": "unavailable_error"}}))));
        assert!(loading.up && !loading.loaded && loading.loading);
        assert!(!health_from(Kind::LlamaCpp, None).up);
        // Strata's /health is read as before
        let s = health_from(Kind::Strata, Some((200, json!({"loaded": true, "model": "qwen4", "max_context": 32768}))));
        assert!(s.up && s.loaded && s.model == "qwen4" && s.max_context == Some(32768));

        let idle = json!([{"id": 0, "n_ctx": 8192, "is_processing": false}, {"id": 1, "n_ctx": 8192, "is_processing": false}]);
        let working = json!([{"id": 0, "n_ctx": 8192, "is_processing": false}, {"id": 1, "n_ctx": 8192, "is_processing": true, "next_token": {"n_decoded": 12}}]);
        assert_eq!(slots_busy(&idle), Some(false));
        assert_eq!(slots_busy(&working), Some(true));
        assert_eq!(slots_busy(&json!({"error": {"code": 501, "message": "This server does not support slots endpoint."}})), None);
    }

    #[test]
    fn strata_metrics_busy() {
        assert!(!strata_busy(&json!({"live": {"state": "idle", "queued": 0}})));
        assert!(!strata_busy(&json!({"live": {"state": "unloaded"}})));
        assert!(strata_busy(&json!({"live": {"state": "generating"}})));
        assert!(strata_busy(&json!({"live": {"state": "idle", "queued": 1}})));
        assert!(strata_busy(&json!({"live": {"running": 1, "state": "idle"}})));
        assert!(!strata_busy(&json!({"live": {"running": 0, "state": "generating"}})));
    }

    #[test]
    fn pictures_from_health_and_props() {
        let h = health_from(Kind::Strata, Some((200, json!({"loaded": false, "model": "m", "images": true, "max_context": 65536}))));
        assert!(h.images && h.max_context == Some(65536));
        assert!(!health_from(Kind::Strata, Some((200, json!({"loaded": true})))).images);
        let mut l = health_from(Kind::LlamaCpp, Some((200, json!({"status": "ok"}))));
        props_into(&mut l, &json!({"modalities": {"vision": true, "audio": false}, "default_generation_settings": {"n_ctx": 16384}}));
        assert!(l.images && l.max_context == Some(16384));
        let mut l = health_from(Kind::LlamaCpp, Some((200, json!({"status": "ok"}))));
        props_into(&mut l, &json!({"default_generation_settings": {}}));
        assert!(!l.images);
    }

    #[test]
    fn gateway_models_and_details() {
        let v = json!({"object":"list","data":[
            {"id":"qwen4-35b","name":"qwen4-35b","kind":"text","loaded":false,"policy":"auto","large":true,"vram_gb":11.0,"current":true},
            {"id":"llama:gemma4-12b","name":"gemma4-12b","kind":"text","loaded":true,"policy":"auto","large":false,"vram_gb":5.5,"current":false},
            {"id":"breeze","kind":"voice"}]});
        let m = models_from(&v);
        assert_eq!(m.len(), 3);
        assert!(m[0].current && m[0].large && !m[0].loaded && m[0].kind_of() == Kind::Strata);
        assert!(m[1].loaded && m[1].name == "gemma4-12b" && m[1].kind_of() == Kind::LlamaCpp);
        assert_eq!((m[2].name.as_str(), m[2].kind.as_str()), ("breeze", "voice"));
        assert!(models_from(&json!({"error": "x"})).is_empty());
        // models of the other PC
        let m = models_from(&json!({"data":[{"id":"breeze","kind":"voice","on":"Laptop"},{"id":"comfyui","kind":"image","also_on":"Laptop"},{"id":"llama:x","kind":"text","on":"Laptop"},{"id":"drama-3","kind":"voice"}]}));
        assert_eq!(m.iter().map(ModelInfo::there).collect::<Vec<_>>(), ["Laptop", "Laptop", "", ""]);

        let d = details_from(&json!({"ctx": 32768, "vision": false,
            "template_flags": [{"name": "conversational_mode", "default": false}, {"name": "enable_thinking", "default": false},
                               {"name": "add_generation_prompt", "default": null}, {"name": "style", "default": "x"}, {"name": "terse"}],
            "sampling": {"temp": 1.0, "top_p": 0.95, "top_k": 64}}));
        assert_eq!(d.flags, vec![("conversational_mode".to_string(), false), ("terse".to_string(), false)]);
        assert_eq!(d.ctx, Some(32768));
        assert_eq!(d.vision, Some(false));
        assert!(d.sampling.contains(&("top_k".to_string(), 64.0)));
        // the tray's own reply for Nemotron (2026-12-19)
        let live = details_from(&json!({"id":"llama:gemma4-12b","name":"gemma4-12b","kind":"text","backend":"llama","ctx":32768,"max_ctx":65536,"vision":false,
            "sampling":{"temp":1,"top_k":64,"top_p":0.95},
            "template_flags":[{"name":"conversational_mode","default":false},{"name":"enable_thinking","default":false},{"name":"preserve_thinking","default":false}],
            "thinking":"template-flag","loaded":false,"current":true,"arch":"gemma4"}));
        assert_eq!(live.flags, vec![("conversational_mode".to_string(), false)]);
        assert_eq!((live.ctx, live.vision), (Some(32768), Some(false)));
        assert!(live.sampling.contains(&("top_p".to_string(), 0.95)));
        // a Strata preset: nothing to switch
        let strata = details_from(&json!({"id":"qwen4-35b","kind":"text","backend":"strata","ctx":65536,"max_ctx":null,"vision":false,"sampling":{},"template_flags":[],"thinking":"strata-effort"}));
        assert!(strata.flags.is_empty() && strata.sampling.is_empty());
        assert_eq!(url_word("llama:gemma4-12b"), "llama:gemma4-12b");
        assert_eq!(url_word("a b&c"), "a%20b%26c");
    }

    #[test]
    fn an_answer_ends_at_its_length() {
        assert!(!whole(b"HTTP/1.1 200 OK\r\nContent-Le"));
        assert!(!whole(b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nabcd"));
        assert!(whole(b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nabcde"));
        assert!(whole(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n0\r\n\r\n") && !whole(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n"));
        assert!(!whole(b"HTTP/1.1 200 OK\r\n\r\nabcde"), "no length: until it closes");
        // a server that answers and never closes
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for _ in 0..2 {
                let (mut s, _) = l.accept().unwrap();
                let _ = s.read(&mut [0u8; 4096]);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"ok\":true}");
                held.push(s);
            }
            let _ = rx.recv();
        });
        let t = Instant::now();
        assert_eq!(gateway_post(port, "/x", b"{}", Duration::from_secs(20), None).unwrap().as_bytes(), b"{\"ok\":true}");
        assert_eq!(request(port, "GET", "/x", None, Duration::from_secs(20)).unwrap().1["ok"], true);
        assert!(t.elapsed() < Duration::from_secs(5));
        drop(tx);
    }
}
