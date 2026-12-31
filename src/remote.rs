//! Remote access over Tailscale: the open chat (only that one; never the list of saved chats) as a small web
//! page on this PC's Tailscale address, for your phone or laptop.
//!
//! Guards, all at once:
//! - it listens only on the Tailscale address (100.x.y.z), never on the LAN or localhost; Tailscale encrypts the
//!   traffic end to end (WireGuard), and the tailnet's own access rules apply first;
//! - "only my devices" (on by default): `tailscale whois` must say the device is signed in as the same Tailscale
//!   user as this PC (devices shared into your tailnet by others are refused);
//! - a 6-digit code shown in the app pairs a browser once (a session cookie, kept in memory only; turning remote
//!   access off forgets every pairing); 5 wrong codes and the code changes;
//! - POSTs need a custom header (no cross-site forms), the Host header must be this PC's tailnet name or address
//!   (no DNS rebinding), and the page's content policy runs no script but its own: reply HTML is made with raw
//!   HTML escaped (see `markdown::to_html`).
//!
//! The same page can be opened to the home network (LAN), for devices without Tailscale: a switch of its own, on
//! this PC's private address only, for peers with a private address only, always with the pairing code. As plain
//! http (whoever can listen in on the network can read it, and Settings says so), or as https with a certificate
//! this app makes itself, which a browser asks about once.
//!
//! Off by default. Nothing is logged.

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener};
use crate::plugins::CommandExt;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::guests::Guests;
use crate::seats::Device;
use crate::secure::{SecureBuf, SecureText};

const NO_WINDOW: u32 = 0x0800_0000;
const MAX_CONNS: usize = 24;
const MAX_ATTACH: usize = 30 << 20;
/// …and from a paired phone (a video is large).
const MAX_VIDEO: usize = 150 << 20;

/// What a remote browser asks the chat to do (run on the UI thread).
pub enum Command {
    /// a message; with a row number it takes the place of that message and what came after it
    Send(String, Option<usize>),
    /// a new chat (a temporary one is wiped)
    New,
    /// answer row n's question anew
    Again(usize),
    Model(String),
    Agent(String),
    Voice(String),
    /// make (or find) the sound of row n's reply for the page; None: never mind
    Listen(Option<usize>),
    /// write down what's said in this recording
    Hear(SecureBuf, std::sync::mpsc::Sender<Result<SecureText, String>>),
    /// yes or no to an add-on's question that waits (its number)
    Allow(u64, bool),
    Stop,
    /// a message in line: now, edit or drop
    Queue(String, u64),
    /// read replies aloud on the device
    Aloud(bool),
    /// conversation: replies are short and spoken
    Talk(bool),
    /// it has played that reading to the end
    Heard(u64),
    /// a device needs a seat (see `seats.rs`)
    Sit(Arc<Device>, std::sync::mpsc::Sender<()>),
    /// from one of the user's own devices: the saved chats, the settings, the agents (see `phone.rs`), and whether
    /// the connection is encrypted
    Own(Value, bool, std::sync::mpsc::Sender<Value>),
    Compact,
    Thinking(String),
    Search(bool),
    /// let the model make pictures and speech in this chat
    Create(bool),
    KnowsVoice(bool),
    /// what the message box makes: chat, picture or speech
    Compose(String),
    /// one of the model's own switches (`conversational_mode`, …)
    Switch(String, bool),
    /// a file, what kind it says it is, and its name
    Attach(SecureBuf, String, String),
    RemoveClip(usize),
    RemoveAttachment(usize),
    /// picture k of row n goes in the box, to be changed
    Change(usize, usize),
    /// the code changed (after wrong tries): show the new one
    /// five wrong codes in a row: pairing is locked for `secs`; a random code is replaced by `new_code`
    WrongCodes { secs: u64, new_code: Option<String> },
}

/// The chat as the page sees it: JSON plus the pictures and sounds it refers to by number.
#[derive(Default)]
struct Snapshot {
    version: u64,
    /// everything but the rows
    json: SecureBuf,
    /// which chat it is
    chat: String,
    /// the rows, one after another, and for each: where it is, a hash of it, and the version it last changed in
    rows: SecureBuf,
    index: Vec<(usize, usize, u64, u64)>,
    pictures: Vec<Media>,
}

impl Snapshot {
    /// For a page that has version `since` of chat `have`: the chat, with the rows that are new to it.
    fn page(&self, since: u64, have: &str, own: bool) -> SecureBuf {
        let since = if have == self.chat { since } else { 0 };
        let new: Vec<usize> = (0..self.index.len()).filter(|i| self.index[*i].3 > since).collect();
        let size: usize = new.iter().map(|i| self.index[*i].1 - self.index[*i].0 + 12).sum();
        let mut b = SecureBuf::with_capacity(self.json.len() + size + 128);
        b.extend(format!("{{\"version\":{},\"own\":{own},\"count\":{},\"rows\":{{", self.version, self.index.len()).as_bytes());
        for (k, i) in new.iter().enumerate() {
            b.extend(format!("{}\"{i}\":", if k > 0 { "," } else { "" }).as_bytes());
            b.extend(&self.rows.as_bytes()[self.index[*i].0..self.index[*i].1]);
        }
        b.extend(b"},\"chat\":");
        b.extend(if self.json.is_empty() { b"null" } else { self.json.as_bytes() });
        b.push(b'}');
        b
    }
}

fn hash(b: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    b.hash(&mut h);
    h.finish()
}

/// A picture or sound of the chat: the name the page asks for it by (it changes with its content), its type, itself.
pub type Media = (String, &'static str, SecureBuf);

/// What a device sees and hears of its seat.
pub struct Hub {
    /// the picture being drawn, as far as it is
    preview: Mutex<SecureBuf>,
    snap: Mutex<Snapshot>,
    cv: Condvar,
    say: Mutex<Say>,
    /// more of it is there, or it ended
    said: Condvar,
    /// when the device last asked for something, and whether the seat has ended
    seen: Mutex<Instant>,
    gone: AtomicBool,
}

/// Something being read on the device, in parts as they're made.
#[derive(Default)]
struct Say {
    /// 0: nothing
    turn: u64,
    parts: Vec<SecureBuf>,
    done: bool,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_millis() as u64)
}

impl Hub {
    pub fn new() -> Arc<Hub> {
        Arc::new(Hub { preview: Mutex::new(SecureBuf::new()), snap: Mutex::new(Snapshot { version: now_ms(), ..Snapshot::default() }), cv: Condvar::new(), say: Mutex::default(), said: Condvar::new(), seen: Mutex::new(Instant::now()), gone: AtomicBool::new(false) })
    }

    /// New state for the page: which chat, everything but its rows, the rows; `pictures` only when they changed.
    pub fn publish(&self, chat: &str, json: SecureBuf, rows: &[Value], pictures: Option<Vec<Media>>) {
        let mut buf = SecureBuf::with_capacity(self.snap.lock().unwrap().rows.len() + 4096);
        let mut ends = Vec::with_capacity(rows.len());
        for r in rows {
            let _ = serde_json::to_writer(&mut buf, r);
            ends.push(buf.len());
        }
        let mut s = self.snap.lock().unwrap();
        // (by the clock, so that a device that goes to another seat always sees a newer one)
        s.version = now_ms().max(s.version + 1);
        let (version, same) = (s.version, s.chat == chat);
        let mut from = 0;
        let index = ends
            .into_iter()
            .enumerate()
            .map(|(i, to)| {
                let h = hash(&buf.as_bytes()[from..to]);
                let was = s.index.get(i).filter(|o| same && o.2 == h).map(|o| o.3);
                let e = (from, to, h, was.unwrap_or(version));
                from = to;
                e
            })
            .collect();
        s.index = index;
        s.rows = buf;
        s.json = json;
        s.chat = chat.to_string();
        if let Some(p) = pictures {
            s.pictures = p;
        }
        self.cv.notify_all();
    }

    /// A device comes (back) here: all of it is new to it.
    pub fn renew(&self) {
        let mut s = self.snap.lock().unwrap();
        s.version = now_ms().max(s.version + 1);
        let v = s.version;
        s.index.iter_mut().for_each(|r| r.3 = v);
    }

    /// The seat has ended.
    pub fn leave(&self) {
        self.gone.store(true, Ordering::SeqCst);
        self.hush();
        self.wipe();
    }

    pub fn gone(&self) -> bool {
        self.gone.load(Ordering::SeqCst)
    }

    /// The device has gone to another seat: a request that waits here ends.
    pub fn moved(&self) {
        let _s = self.snap.lock().unwrap();
        self.cv.notify_all();
    }

    pub fn touch(&self) {
        *self.seen.lock().unwrap() = Instant::now();
    }

    pub fn idle(&self) -> Duration {
        self.seen.lock().unwrap().elapsed()
    }

    /// Where a reading's sound goes: to the device, part by part. `done` once it was heard there (or can't have been
    /// anymore).
    pub fn player(self: Arc<Self>, cancel: Arc<AtomicBool>, done: impl FnOnce() + Send + 'static) -> std::sync::mpsc::Sender<SecureBuf> {
        let (tx, rx) = std::sync::mpsc::channel::<SecureBuf>();
        let turn = crate::seats::number();
        *self.say.lock().unwrap() = Say { turn, ..Say::default() };
        crate::seats::spawn(move || {
            let mine = || !cancel.load(Ordering::SeqCst) && !self.gone() && self.say.lock().unwrap().turn == turn;
            let dirty = || crate::later(|a| a.remote_dirty = true);
            let mut until = Instant::now();
            loop {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(wav) if mine() => {
                        until = until.max(Instant::now()) + Duration::from_secs_f64(crate::clip::Clip { wav: wav.clone() }.secs());
                        let first = {
                            let mut s = self.say.lock().unwrap();
                            s.parts.push(wav);
                            s.parts.len() == 1
                        };
                        self.said.notify_all();
                        if first {
                            dirty();
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) if mine() => {}
                    _ => break,
                }
            }
            if mine() {
                self.say.lock().unwrap().done = true;
                self.said.notify_all();
                dirty();
            }
            // (a device that has gone quiet doesn't hold things up)
            until += Duration::from_secs(12);
            let left = mine();
            while mine() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(60));
            }
            if left {
                if mine() {
                    self.hush();
                }
                dirty();
            }
            done();
        });
        tx
    }

    /// Nothing is read anymore.
    pub fn hush(&self) {
        *self.say.lock().unwrap() = Say::default();
        self.said.notify_all();
    }

    /// Piece `i` of reading `turn`, when it's there. None: that was all.
    fn piece(&self, turn: u64, i: usize) -> Option<SecureBuf> {
        let mut s = self.say.lock().unwrap();
        loop {
            if s.turn != turn || self.gone() || (s.done && i >= s.parts.len()) {
                return None;
            }
            if let Some(p) = s.parts.get(i) {
                return Some(p.clone());
            }
            s = self.said.wait_timeout(s, Duration::from_secs(1)).unwrap().0;
        }
    }

    /// The device played `turn` to its end.
    pub fn heard(&self, turn: u64) {
        let mut s = self.say.lock().unwrap();
        if s.turn == turn {
            *s = Say::default();
        }
    }

    /// What's being read, for the page.
    pub fn saying(&self) -> Value {
        let s = self.say.lock().unwrap();
        if s.turn == 0 { Value::Null } else { serde_json::json!({"turn": s.turn, "begun": !s.parts.is_empty()}) }
    }

    pub fn set_preview(&self, picture: SecureBuf) {
        *self.preview.lock().unwrap() = picture;
    }

    pub fn wipe(&self) {
        self.set_preview(SecureBuf::new());
        let mut s = self.snap.lock().unwrap();
        s.json = SecureBuf::new();
        s.rows = SecureBuf::new();
        s.index.clear();
        s.pictures.clear();
        s.version += 1;
        self.cv.notify_all();
    }
}

/// This PC on the tailnet.
#[derive(Clone, Debug)]
pub struct Tailnet {
    pub ip: IpAddr,
    /// MagicDNS name, without the final dot
    pub dns: String,
    pub user: u64,
}

pub fn tailscale_exe() -> String {
    let installed = if cfg!(windows) { r"C:\Program Files\Tailscale\tailscale.exe" } else { "/usr/bin/tailscale" };
    if std::path::Path::new(installed).is_file() { installed.into() } else { "tailscale".into() }
}

fn tailscale(args: &[&str]) -> Option<Value> {
    let out = std::process::Command::new(tailscale_exe()).args(args).creation_flags(NO_WINDOW).stdin(std::process::Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

/// Where Tailscale Serve puts the page: `https://<this PC>.ts.net/qchat/` (next to anything else served there).
pub const SERVE_PATH: &str = "/qchat";

/// Run `tailscale serve` with `args`; Err with its last line of output when it fails.
fn serve_cmd(args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new(tailscale_exe())
        .arg("serve")
        .args(args)
        .creation_flags(NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|_| "Tailscale isn't installed.".to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stderr).to_string() + &String::from_utf8_lossy(&out.stdout);
    Err(text.lines().map(str::trim).filter(|l| !l.is_empty()).last().unwrap_or("tailscale serve failed").to_string())
}

/// Hand `https://<this PC>.ts.net/qchat/` to our local port (tailnet only; nothing else served is touched).
fn serve_on(port: u16) -> Result<(), String> {
    serve_cmd(&["--bg", "--yes", "--https=443", "--set-path", SERVE_PATH, &format!("http://127.0.0.1:{port}")])
}

fn serve_off() {
    let _ = serve_cmd(&["--https=443", "--set-path", SERVE_PATH, "off"]);
}

pub fn tailnet() -> Result<Tailnet, String> {
    let v = tailscale(&["status", "--json"]).ok_or("Tailscale isn't installed or isn't running.")?;
    if v["BackendState"].as_str() != Some("Running") {
        return Err("Tailscale isn't connected.".into());
    }
    let me = &v["Self"];
    let ip = me["TailscaleIPs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str()?.parse::<IpAddr>().ok())
        .find(|ip| ip.is_ipv4())
        .ok_or("This PC has no Tailscale address.")?;
    if !in_tailnet(ip) {
        return Err("This PC's Tailscale address looks wrong.".into());
    }
    Ok(Tailnet { ip, dns: me["DNSName"].as_str().unwrap_or("").trim_end_matches('.').to_string(), user: me["UserID"].as_u64().unwrap_or(0) })
}

/// 100.64.0.0/10 or fd7a:115c:a1e0::/48
fn in_tailnet(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.octets()[0] == 100 && (v.octets()[1] & 0xC0) == 64,
        IpAddr::V6(v) => v.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

/// An address of a home or office network (never one of the internet's, nor the tailnet's).
fn in_home(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private() || v.is_link_local(),
        IpAddr::V6(_) => false,
    }
}

/// Test builds in a test run stay on this PC.
pub fn testing() -> bool {
    cfg!(feature = "trace") && std::env::var_os("QWKCHAT_TEST").is_some()
}

/// This PC's address on the home network: the one it would reach the internet from, if that's a private one (with a
/// VPN on it may not be), else one that leads to a usual home range. (Nothing is sent: a UDP socket only picks its
/// way.)
fn lan_ip() -> Option<IpAddr> {
    if testing() {
        return "127.0.0.1".parse().ok();
    }
    ["192.0.2.1", "192.168.1.1", "192.168.0.1", "10.0.0.1", "172.16.0.1"].iter().find_map(|to| {
        let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
        s.connect((*to, 9)).ok()?;
        Some(s.local_addr().ok()?.ip()).filter(|ip| in_home(*ip) && !matches!(ip, IpAddr::V4(v) if v.is_link_local()))
    })
}

/// Is the device at `ip` signed in as `user`?
fn same_user(ip: IpAddr, user: u64) -> bool {
    tailscale(&["whois", "--json", &ip.to_string()]).is_some_and(|v| v["UserProfile"]["ID"].as_u64() == Some(user) && user != 0)
}

pub fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("random");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn new_code() -> String {
    let mut b = [0u8; 4];
    getrandom::fill(&mut b).expect("random");
    format!("{:06}", u32::from_le_bytes(b) % 1_000_000)
}

/// What a device must type to pair.
#[derive(Clone)]
pub enum Secret {
    /// six digits made when remote access starts (and after five wrong tries)
    Random(String),
    /// the user's own code, kept only as an Argon2id hash (settings.json holds `salt:hash` in hex)
    Fixed { salt: Vec<u8>, hash: [u8; 32] },
    /// no code: whoever reaches the page is let in (with guest mode on, only as a guest)
    Off,
}

const FIXED_MIN: usize = 1;
const FIXED_MAX: usize = 16;

/// The code as typed: spaces don't count.
fn normalize(code: &str) -> String {
    code.chars().filter(|c| !c.is_whitespace()).collect()
}

fn hash_code(code: &str, salt: &[u8]) -> [u8; 32] {
    // OWASP's Argon2id minimum (19 MiB, 2 passes): a few tens of ms per try, and tries are rate-limited anyway
    let params = argon2::Params::new(19 * 1024, 2, 1, Some(32)).expect("params");
    let mut out = [0u8; 32];
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params).hash_password_into(code.as_bytes(), salt, &mut out).expect("argon2");
    out
}

fn from_hex(h: &str) -> Option<Vec<u8>> {
    (h.len() % 2 == 0).then_some(())?;
    (0..h.len()).step_by(2).map(|i| u8::from_str_radix(h.get(i..i + 2)?, 16).ok()).collect()
}

/// Why the user's own code is easy to guess, if it is (it's still accepted: the tailnet and the lockouts
/// after wrong codes are the main protection; the code is the second lock).
pub fn weak_code(code: &str) -> Option<&'static str> {
    let code = normalize(code);
    let first = code.chars().next()?;
    if code.len() < 6 {
        Some("Short codes are easy to guess: six digits or more is better.")
    } else if code.chars().all(|c| c == first) || "01234567890123456".contains(&code) || "98765432109876543".contains(&code) {
        Some("A row of one digit or a run like 123456 is among the first codes anyone tries.")
    } else {
        None
    }
}

/// Check the user's own code (1–16 digits) and give what settings.json keeps of it.
pub fn store_fixed(code: &str) -> Result<String, String> {
    let code = normalize(code);
    if !(FIXED_MIN..=FIXED_MAX).contains(&code.len()) || !code.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("Use digits only, up to {FIXED_MAX}."));
    }
    let salt = random_hex(16);
    let hash = hash_code(&code, &from_hex(&salt).unwrap());
    Ok(format!("{salt}:{}", hash.iter().map(|x| format!("{x:02x}")).collect::<String>()))
}

impl Secret {
    /// The stored fixed code, if it's well formed.
    pub fn fixed(stored: &str) -> Option<Secret> {
        let (salt, hash) = stored.split_once(':')?;
        let salt = from_hex(salt).filter(|s| s.len() >= 16)?;
        let hash: [u8; 32] = from_hex(hash)?.try_into().ok()?;
        Some(Secret::Fixed { salt, hash })
    }

    fn matches(&self, typed: &str) -> bool {
        match self {
            Secret::Random(c) => typed.len() == c.len() && constant_eq(typed.as_bytes(), c.as_bytes()),
            Secret::Off => false,
            Secret::Fixed { salt, hash } => (FIXED_MIN..=FIXED_MAX).contains(&typed.len()) && constant_eq(&hash_code(typed, salt), hash),
        }
    }
}

struct Auth {
    secret: Secret,
    wrong: u32,
    /// lockouts since the last good code: each one lasts twice as long (30 s up to 15 min)
    lockouts: u32,
    locked_until: Option<Instant>,
    /// each paired device, and whether it's surely the user's own (see `own_device`)
    tokens: Vec<(String, bool)>,
}

impl Auth {
    fn new(secret: Secret) -> Auth {
        Auth { secret, wrong: 0, lockouts: 0, locked_until: None, tokens: Vec::new() }
    }
}

/// How a device gets here.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Via {
    /// straight on the tailnet address
    Tailnet,
    /// behind Tailscale Serve (HTTPS at SERVE_PATH): we listen on 127.0.0.1 and tailscaled forwards
    Serve,
    /// the home network
    Lan { https: bool },
}

struct Shared {
    guests: Arc<Guests>,
    net: Tailnet,
    port: u16,
    via: Via,
    own_devices: AtomicBool,
    auth: Mutex<Auth>,
    /// the seats of those that are signed in, by token
    devices: Mutex<HashMap<String, Arc<Device>>>,
    /// (the seat it's for, and what)
    cmd: Box<dyn Fn(u32, Command) + Send + Sync>,
    stop: AtomicBool,
    conns: AtomicUsize,
}

pub struct Remote {
    shared: Arc<Shared>,
    pub url: String,
    /// the certificate's fingerprint (https on the home network)
    pub print: String,
    /// where it listens
    at: Option<SocketAddr>,
    /// the accept loop; joined by stop(), so the port is free again when it returns
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Remote {
    /// Serve the open chat: with `https`, through Tailscale Serve at `https://<this PC>.ts.net/qchat/`
    /// (listening on 127.0.0.1 only); otherwise at `http://<this PC>:<port>/` on the tailnet address only.
    pub fn start(net: Tailnet, port: u16, own_devices: bool, https: bool, secret: Secret, guests: Arc<Guests>, cmd: Box<dyn Fn(u32, Command) + Send + Sync>) -> Result<Remote, String> {
        if https && net.dns.is_empty() {
            return Err("HTTPS needs MagicDNS (this PC has no .ts.net name). Turn MagicDNS on in Tailscale's admin console, or use plain http.".into());
        }
        let ip: IpAddr = if https { IpAddr::from([127, 0, 0, 1]) } else { net.ip };
        let listener = TcpListener::bind(SocketAddr::new(ip, port)).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                format!("Port {port} is already in use, most likely by another QwkChat window with remote access on. Turn it off there (or close that window) first.")
            } else {
                format!("Couldn't listen on {ip}:{port} ({e}).")
            }
        })?;
        let url = if https {
            serve_on(port).map_err(|e| format!("Tailscale Serve refused ({e}). HTTPS certificates must be on for your tailnet (admin console › DNS › HTTPS Certificates), or use plain http."))?;
            format!("https://{}{SERVE_PATH}/", net.dns)
        } else {
            format!("http://{}:{port}/", if net.dns.is_empty() { net.ip.to_string() } else { net.dns.clone() })
        };
        let via = if https { Via::Serve } else { Via::Tailnet };
        Ok(Self::run(listener, net, port, via, None, own_devices, secret, guests, cmd, url, String::new()))
    }

    /// Serve the open chat on this PC's home-network address.
    pub fn start_lan(port: u16, https: bool, secret: Secret, guests: Arc<Guests>, cmd: Box<dyn Fn(u32, Command) + Send + Sync>) -> Result<Remote, String> {
        let ip = lan_ip().ok_or("This PC has no address on a home network right now (it isn't connected, or only through a VPN).")?;
        let name = std::env::var("COMPUTERNAME").unwrap_or_default().to_lowercase();
        let (tls, print) = if https {
            let (c, p) = crate::cert::server(ip, &name)?;
            (Some(c), p)
        } else {
            (None, String::new())
        };
        let listener = TcpListener::bind(SocketAddr::new(ip, port)).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse { format!("Port {port} is already in use, most likely by another QwkChat window. Turn it off there (or close that window) first.") } else { format!("Couldn't listen on {ip}:{port} ({e}).") }
        })?;
        let url = format!("{}://{ip}:{port}/", if https { "https" } else { "http" });
        // (the PC's own name counts as its address too)
        Ok(Self::run(listener, Tailnet { ip, dns: name, user: 0 }, port, Via::Lan { https }, tls, false, secret, guests, cmd, url, print))
    }

    #[allow(clippy::too_many_arguments)]
    fn run(listener: TcpListener, net: Tailnet, port: u16, via: Via, tls: Option<Arc<rustls::ServerConfig>>, own_devices: bool, secret: Secret, guests: Arc<Guests>, cmd: Box<dyn Fn(u32, Command) + Send + Sync>, url: String, print: String) -> Remote {
        let shared = Arc::new(Shared {
            guests,
            net,
            port,
            via,
            own_devices: AtomicBool::new(own_devices),
            auth: Mutex::new(Auth::new(secret)),
            devices: Mutex::default(),
            cmd,
            stop: AtomicBool::new(false),
            conns: AtomicUsize::new(0),
        });
        let sh = shared.clone();
        let at = listener.local_addr().ok();
        let thread = std::thread::spawn(move || {
            while !sh.stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    // (stop() knocks to be let go)
                    Ok(_) if sh.stop.load(Ordering::SeqCst) => {}
                    Ok((stream, peer)) => {
                        // behind Serve only tailscaled (on this PC) connects; directly, only tailnet devices, or ones
                        // on the home network
                        let allowed = match sh.via {
                            Via::Serve => peer.ip().is_loopback(),
                            Via::Tailnet => in_tailnet(peer.ip()),
                            Via::Lan { .. } => in_home(peer.ip()) || (testing() && peer.ip().is_loopback()),
                        };
                        if !allowed || sh.conns.load(Ordering::SeqCst) >= MAX_CONNS {
                            continue; // dropped
                        }
                        // on Windows an accepted socket inherits the listener's non-blocking mode: a request
                        // whose bytes hadn't all arrived yet would be read as WouldBlock and dropped
                        if stream.set_nonblocking(false).is_err() {
                            continue;
                        }
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(20)));
                        sh.conns.fetch_add(1, Ordering::SeqCst);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
                        let (sh2, tls) = (sh.clone(), tls.clone());
                        std::thread::spawn(move || {
                            match tls {
                                Some(c) => {
                                    if let Ok(conn) = rustls::ServerConnection::new(c) {
                                        let mut s = rustls::StreamOwned::new(conn, stream);
                                        let _ = handle(&sh2, &mut s, peer.ip());
                                        s.conn.send_close_notify();
                                        let _ = s.flush();
                                    }
                                }
                                None => {
                                    let mut stream = stream;
                                    let _ = handle(&sh2, &mut stream, peer.ip());
                                }
                            }
                            sh2.conns.fetch_sub(1, Ordering::SeqCst);
                        });
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(200)),
                }
            }
        });
        Remote { shared, url, print, at, thread: Mutex::new(Some(thread)) }
    }

    /// Who may pair: devices signed in as the PC's Tailscale user only, or any device on the tailnet. Narrowing
    /// it unpairs every device (one of someone else's could be paired).
    pub fn set_own_devices(&self, on: bool) {
        let was = self.shared.own_devices.swap(on, Ordering::SeqCst);
        if on && !was {
            self.shared.auth.lock().unwrap().tokens.clear();
            self.dismiss();
        }
    }

    /// Nobody is signed in anymore: their seats end.
    fn dismiss(&self) {
        let l: Vec<Arc<Device>> = self.shared.devices.lock().unwrap().drain().map(|d| d.1).collect();
        if !l.is_empty() {
            let _ = slint::invoke_from_event_loop(move || l.iter().for_each(|d| d.leave()));
        }
    }

    /// The random code to show (None with the user's own code).
    pub fn code(&self) -> Option<String> {
        match &self.shared.auth.lock().unwrap().secret {
            Secret::Random(c) => Some(c.clone()),
            Secret::Fixed { .. } | Secret::Off => None,
        }
    }

    pub fn secret(&self) -> Secret {
        self.shared.auth.lock().unwrap().secret.clone()
    }

    /// The random code changed at the other way in: take it too, keeping the pairings.
    pub fn adopt_code(&self, code: &str) {
        let mut auth = self.shared.auth.lock().unwrap();
        if let Secret::Random(c) = &mut auth.secret {
            *c = code.to_string();
        }
    }

    /// Switch between a random and the user's own code. Every paired device must pair again.
    pub fn set_secret(&self, secret: Secret) {
        *self.shared.auth.lock().unwrap() = Auth::new(secret);
        self.dismiss();
    }

    /// Stop listening and forget every pairing.
    /// Stop listening and forget every pairing; returns once the port is free (and Serve no longer points here).
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.auth.lock().unwrap().tokens.clear();
        for d in self.shared.devices.lock().unwrap().values() {
            if let Some((_, h)) = d.at() {
                h.moved();
            }
        }
        self.dismiss();
        let Some(t) = self.thread.lock().unwrap().take() else { return };
        if let Some(at) = self.at {
            let _ = std::net::TcpStream::connect_timeout(&at, Duration::from_secs(2));
        }
        let _ = t.join();
        if self.shared.via == Via::Serve {
            serve_off();
        }
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---- HTTP -----------------------------------------------------------------------------------------------------

pub struct Request {
    pub method: String,
    pub path: String,
    query: String,
    pub host: String,
    pub cookie: String,
    pub xqc: bool,
    /// "bytes=0-1": phones ask for sound in pieces
    range: String,
    /// set by Tailscale Serve: the tailnet device the request really comes from
    forwarded_for: String,
    /// what a file says it is, and its name
    kind: String,
    name: String,
    pub body: SecureBuf,
}

/// "a%20b" → "a b"
fn unescape(v: &str) -> String {
    let b = v.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A connection, plain or encrypted (its timeouts are set before it gets here).
pub trait Conn: Read + Write {}
impl<T: Read + Write> Conn for T {}

/// (`limit`: how large what comes with it may be, by path and cookie)
pub fn read_request(s: &mut dyn Conn, limit: &dyn Fn(&str, &str) -> usize) -> Option<Request> {
    let mut buf = SecureBuf::with_capacity(8192);
    let end = loop {
        let spare = buf.spare(4096);
        let n = s.read(spare).ok()?;
        if n == 0 {
            return None;
        }
        buf.advance(n);
        if let Some(p) = buf.as_bytes().windows(4).position(|w| w == b"\r\n\r\n") {
            break p;
        }
        if buf.len() > 16 * 1024 {
            return None;
        }
    };
    let head = std::str::from_utf8(&buf.as_bytes()[..end]).ok()?.to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let target = first.next()?.to_string();
    let (path, query) = target.split_once('?').map(|(p, q)| (p.to_string(), q.to_string())).unwrap_or((target, String::new()));
    let (mut host, mut cookie, mut xqc, mut len, mut forwarded_for, mut range) = (String::new(), String::new(), false, 0usize, String::new(), String::new());
    let (mut kind, mut name) = (String::new(), String::new());
    for l in lines {
        let Some((k, v)) = l.split_once(':') else { continue };
        let v = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "host" => host = v.to_string(),
            "cookie" => cookie = v.to_string(),
            "range" => range = v.to_string(),
            "x-qc" => xqc = v == "1",
            "content-type" => kind = v.to_string(),
            "x-name" => name = unescape(v),
            "x-forwarded-for" => forwarded_for = v.to_string(),
            "content-length" => len = v.parse().ok()?,
            _ => {}
        }
    }
    if len > limit(&path, &cookie) {
        return None;
    }
    let mut body = SecureBuf::with_capacity(len.max(1));
    body.extend(&buf.as_bytes()[end + 4..]);
    drop(buf);
    while body.len() < len {
        let left = len - body.len();
        let spare = body.spare(left);
        let want = left.min(spare.len());
        let n = s.read(&mut spare[..want]).ok()?;
        if n == 0 {
            return None;
        }
        body.advance(n);
    }
    body.truncate(len);
    Some(Request { method, path, query, host, cookie, xqc, range, forwarded_for, kind, name, body })
}

pub fn respond(s: &mut dyn Conn, code: u16, ctype: &str, extra: &str, body: &[u8]) {
    let reason = match code {
        200 => "OK",
        204 => "No Content",
        206 => "Partial Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\nContent-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' blob:; media-src 'self'; connect-src 'self'; manifest-src 'self'; base-uri 'self'; form-action 'none'; frame-ancestors 'none'\r\nConnection: close\r\n{extra}\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
}

fn param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v))
}

/// The first and last byte asked for by a "bytes=…" range of `len` bytes (None: the whole thing).
fn byte_range(range: &str, len: usize) -> Option<(usize, usize)> {
    let (from, to) = range.strip_prefix("bytes=")?.split_once('-')?;
    let from: usize = from.trim().parse().ok()?;
    let to = if to.trim().is_empty() { len.checked_sub(1)? } else { to.trim().parse::<usize>().ok()?.min(len.checked_sub(1)?) };
    (from <= to).then_some((from, to))
}

fn host_ok(sh: &Shared, host: &str) -> bool {
    if sh.via == Via::Serve {
        // through Serve the browser used https://<this PC>.ts.net/…
        let name = host.strip_suffix(":443").unwrap_or(host);
        return !sh.net.dns.is_empty() && name.eq_ignore_ascii_case(&sh.net.dns);
    }
    let name = if let Some(rest) = host.strip_prefix('[') { rest.split(']').next().unwrap_or("") } else { host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host) };
    let port_ok = host.ends_with(&format!(":{}", sh.port));
    let short = sh.net.dns.split('.').next().unwrap_or("");
    port_ok && (name == sh.net.ip.to_string() || (!sh.net.dns.is_empty() && name.eq_ignore_ascii_case(&sh.net.dns)) || (!short.is_empty() && name.eq_ignore_ascii_case(short)))
}

fn token_of(cookie: &str) -> Option<&str> {
    cookie.split(';').find_map(|c| c.trim().strip_prefix("qc="))
}

/// The page's own files: type and content. (The same for everyone, and nothing of the user's in them.)
pub fn file(path: &str, base: &str) -> Option<(&'static str, std::borrow::Cow<'static, [u8]>)> {
    Some(match path {
        "/" => ("text/html; charset=utf-8", PAGE.replace("%BASE%", base).into_bytes().into()),
        "/app.js" => ("text/javascript; charset=utf-8", script().as_bytes().into()),
        "/app.css" => ("text/css; charset=utf-8", STYLE.as_bytes().into()),
        "/app.webmanifest" => ("application/manifest+json", MANIFEST.as_bytes().into()),
        "/icon.png" => ("image/png", (*ICON.lock().unwrap()).into()),
        _ => return None,
    })
}

fn handle(sh: &Shared, s: &mut dyn Conn, peer: IpAddr) -> Option<()> {
    let known = |cookie: &str| token_of(cookie).is_some_and(|t| sh.auth.lock().unwrap().tokens.iter().any(|k| k.0 == t));
    let req = read_request(s, &|path, cookie| match path {
        "/api/attach" if known(cookie) => MAX_VIDEO,
        "/api/attach" | "/api/hear" => MAX_ATTACH,
        _ => 256 * 1024,
    })?;
    if !host_ok(sh, &req.host) {
        respond(s, 403, "text/plain", "", b"Use the address QwkChat shows.");
        return Some(());
    }
    // behind Serve the connection is tailscaled's; the device is the one it names (first X-Forwarded-For entry)
    let peer = if sh.via == Via::Serve {
        match req.forwarded_for.split(',').next().and_then(|ip| ip.trim().parse::<IpAddr>().ok()).filter(|ip| in_tailnet(*ip)) {
            Some(ip) => ip,
            None => {
                respond(s, 403, "text/plain", "", b"Only through Tailscale.");
                return Some(());
            }
        }
    } else {
        peer
    };
    // static files need no pairing (they hold nothing)
    if req.method == "GET" {
        // every link in the page is relative to <base>: /qchat/ behind Serve (also when opened as /qchat)
        let base = if sh.via == Via::Serve { format!("{SERVE_PATH}/") } else { "/".to_string() };
        if let Some((kind, body)) = file(&req.path, &base) {
            respond(s, 200, kind, "", &body);
            return Some(());
        }
    }
    if req.method == "POST" && !req.xqc {
        respond(s, 403, "text/plain", "", b"");
        return Some(());
    }
    if (req.method.as_str(), req.path.as_str()) == ("POST", "/api/pair") {
        return pair(sh, s, &req, peer);
    }
    if (req.method.as_str(), req.path.as_str()) == ("POST", "/api/guest") {
        return let_guest_in(sh, s, &req, peer);
    }
    // what this device can do to get in: a code, coming in as a guest, straight in, the password
    let ways = || {
        let guests = sh.guests.on();
        let off = matches!(sh.auth.lock().unwrap().secret, Secret::Off);
        // (a device in the user's own Tailscale account is theirs, guest mode or not)
        let open = off && (!guests || my_account(sh, peer));
        serde_json::json!({"pair": true, "code": !off, "guest": guests, "open": open, "password": guests && password_ok(sh)}).to_string()
    };
    if (req.method.as_str(), req.path.as_str()) == ("GET", "/api/ways") {
        respond(s, 200, "application/json", "", ways().as_bytes());
        return Some(());
    }
    let authed = known(&req.cookie);
    if !authed {
        if let Some(t) = token_of(&req.cookie).filter(|t| sh.guests.knows(t)) {
            return guest(&sh.guests, &|| sh.stop.load(Ordering::SeqCst), s, &req, t);
        }
        respond(s, 401, "application/json", "", ways().as_bytes());
        return Some(());
    }
    let json = |req: &Request| serde_json::from_slice::<Value>(req.body.as_bytes()).unwrap_or(Value::Null);
    let own = token_of(&req.cookie).is_some_and(|t| sh.auth.lock().unwrap().tokens.iter().any(|k| k.0 == t && k.1));
    let token = token_of(&req.cookie).unwrap_or("").to_string();
    let device = sh.devices.lock().unwrap().entry(token).or_insert_with(|| Device::new(own)).clone();
    if device.at().is_none() {
        let (tx, rx) = std::sync::mpsc::channel();
        (sh.cmd)(0, Command::Sit(device.clone(), tx));
        let _ = rx.recv_timeout(Duration::from_secs(20));
    }
    let Some((seat, hub)) = device.at() else {
        respond(s, 503, "application/json", "", b"{\"error\":\"The PC didn't answer.\"}");
        return Some(());
    };
    hub.touch();
    let cmd = |c: Command| (sh.cmd)(seat, c);
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/state") => {
            let since: u64 = param(&req.query, "since").and_then(|v| v.parse().ok()).unwrap_or(0);
            let until = Instant::now() + Duration::from_secs(20);
            let there;
            let mut snap = hub.snap.lock().unwrap();
            let here = |h: &Arc<Hub>| device.at().is_some_and(|n| Arc::ptr_eq(&n.1, h));
            while snap.version <= since && !sh.stop.load(Ordering::SeqCst) && here(&hub) {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                snap = hub.cv.wait_timeout(snap, left).unwrap().0;
            }
            hub.touch();
            there = device.at();
            // (it went to another chat's seat: that one's state is the answer)
            if let Some((_, h)) = there.as_ref().filter(|n| !Arc::ptr_eq(&n.1, &hub)) {
                drop(snap);
                h.touch();
                snap = h.snap.lock().unwrap();
            }
            if sh.stop.load(Ordering::SeqCst) {
                drop(snap);
                respond(s, 401, "application/json", "", b"{\"pair\":true}");
                return Some(());
            }
            let body = snap.page(since, param(&req.query, "chat").unwrap_or(""), own);
            drop(snap);
            respond(s, 200, "application/json", "", body.as_bytes());
        }
        ("GET", "/api/img") => {
            let id = param(&req.query, "id").unwrap_or("");
            let snap = hub.snap.lock().unwrap();
            match snap.pictures.iter().find(|p| p.0 == id) {
                Some((_, mime, data)) => {
                    let mut body = SecureBuf::with_capacity(data.len());
                    body.extend(data.as_bytes());
                    let mime = *mime;
                    drop(snap);
                    match byte_range(&req.range, body.len()) {
                        Some((from, to)) => {
                            let extra = format!("Accept-Ranges: bytes\r\nContent-Range: bytes {from}-{to}/{}\r\n", body.len());
                            respond(s, 206, mime, &extra, &body.as_bytes()[from..=to]);
                        }
                        None => respond(s, 200, mime, "Accept-Ranges: bytes\r\n", body.as_bytes()),
                    }
                }
                None => {
                    drop(snap);
                    respond(s, 404, "text/plain", "", b"");
                }
            }
        }
        ("POST", "/api/send") => {
            let v = json(&req);
            let text = v["text"].as_str().unwrap_or("").to_string();
            cmd(Command::Send(text, v["replace"].as_u64().map(|n| n as usize)));
            respond(s, 204, "text/plain", "", b"");
        }
        ("POST", "/api/new") => {
            cmd(Command::New);
            respond(s, 204, "text/plain", "", b"");
        }
        ("POST", "/api/again") => {
            if let Some(n) = json(&req)["n"].as_u64() {
                cmd(Command::Again(n as usize));
            }
            respond(s, 204, "text/plain", "", b"");
        }
        ("POST", "/api/listen") => {
            cmd(Command::Listen(json(&req)["n"].as_u64().map(|n| n as usize)));
            respond(s, 204, "text/plain", "", b"");
        }
        ("POST", "/api/hear") => {
            let (tx, rx) = std::sync::mpsc::channel();
            cmd(Command::Hear(req.body, tx));
            // (the first time the recognition model is loaded for it)
            let mut out = SecureBuf::with_capacity(4096);
            let code = match rx.recv_timeout(Duration::from_secs(90)) {
                Ok(Ok(t)) => {
                    out.extend(b"{\"text\":");
                    let _ = serde_json::to_writer(&mut out, t.as_str());
                    200
                }
                e => {
                    let e = if let Ok(Err(e)) = e { e } else { "It took too long.".into() };
                    out.extend(b"{\"error\":");
                    let _ = serde_json::to_writer(&mut out, &e);
                    503
                }
            };
            out.push(b'}');
            respond(s, code, "application/json", "", out.as_bytes());
        }
        ("GET", "/api/preview") => {
            let p = hub.preview.lock().unwrap().clone();
            let mime = if p.as_bytes().starts_with(b"\x89PNG") { "image/png" } else { "image/jpeg" };
            respond(s, if p.is_empty() { 404 } else { 200 }, mime, "", p.as_bytes());
        }
        // (a phone lets the page play sound later only if it played some when it was tapped)
        ("GET", "/api/silence") => {
            let wav = crate::clip::from_pcm(&[0; 3200], 1, 16_000);
            match byte_range(&req.range, wav.len()) {
                Some((from, to)) => respond(s, 206, "audio/wav", &format!("Accept-Ranges: bytes\r\nContent-Range: bytes {from}-{to}/{}\r\n", wav.len()), &wav.as_bytes()[from..=to]),
                None => respond(s, 200, "audio/wav", "Accept-Ranges: bytes\r\n", wav.as_bytes()),
            }
        }
        ("POST", "/api/allow") => {
            let v = json(&req);
            if let (Some(n), Some(yes)) = (v["ask"].as_u64(), v["yes"].as_bool()) {
                cmd(Command::Allow(n, yes));
            }
            respond(s, 204, "text/plain", "", b"");
        }
        ("POST", "/api/own") if own => {
            let (tx, rx) = std::sync::mpsc::channel();
            cmd(Command::Own(json(&req), sh.via != Via::Lan { https: false }, tx));
            match rx.recv_timeout(Duration::from_secs(20)) {
                Ok(v) => {
                    let mut body = SecureBuf::with_capacity(16 * 1024);
                    let _ = serde_json::to_writer(&mut body, &v);
                    respond(s, 200, "application/json", "", body.as_bytes());
                }
                Err(_) => respond(s, 503, "application/json", "", b"{\"error\":\"The PC didn't answer.\"}"),
            }
        }
        // a reading, for as long as it takes: each piece as its length (4 bytes) and itself (a WAV file)
        ("GET", "/api/sound") => {
            let turn = param(&req.query, "turn").and_then(|v| v.parse().ok()).unwrap_or(0);
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n").ok()?;
            let mut i = 0;
            while let Some(p) = hub.piece(turn, i) {
                hub.touch();
                s.write_all(&(p.len() as u32).to_le_bytes()).ok()?;
                s.write_all(p.as_bytes()).ok()?;
                s.flush().ok()?;
                i += 1;
            }
        }
        ("POST", "/api/heard") => {
            cmd(Command::Heard(json(&req)["turn"].as_u64().unwrap_or(0)));
            respond(s, 204, "text/plain", "", b"");
        }
        ("POST", "/api/queue") => {
            let v = json(&req);
            cmd(Command::Queue(v["do"].as_str().unwrap_or("").to_string(), v["id"].as_u64().unwrap_or(0)));
            respond(s, 204, "text/plain", "", b"");
        }
        ("POST", "/api/stop") => {
            cmd(Command::Stop);
            respond(s, 204, "text/plain", "", b"");
        }
        ("POST", "/api/compact") => {
            cmd(Command::Compact);
            respond(s, 204, "text/plain", "", b"");
        }
        ("POST", "/api/settings") => {
            let v = json(&req);
            if let Some(t) = v["thinking"].as_str() {
                cmd(Command::Thinking(t.to_string()));
            }
            if let Some(b) = v["search"].as_bool() {
                cmd(Command::Search(b));
            }
            if let Some(b) = v["create"].as_bool() {
                cmd(Command::Create(b));
            }
            if let Some(on) = v["knows_voice"].as_bool() {
                cmd(Command::KnowsVoice(on));
            }
            if let Some(on) = v["aloud"].as_bool() {
                cmd(Command::Aloud(on));
            }
            if let Some(on) = v["talk"].as_bool() {
                cmd(Command::Talk(on));
            }
            for (key, make) in [("model", Command::Model as fn(String) -> Command), ("agent", Command::Agent), ("voice", Command::Voice)] {
                if let Some(id) = v[key].as_str().filter(|x| x.len() <= 200) {
                    cmd(make(id.to_string()));
                }
            }
            if let Some(c) = v["compose"].as_str() {
                cmd(Command::Compose(c.to_string()));
            }
            if let (Some(k), Some(on)) = (v["switch"].as_str(), v["on"].as_bool()) {
                if k.len() <= 64 {
                    cmd(Command::Switch(k.to_string(), on));
                }
            }
            respond(s, 204, "text/plain", "", b"");
        }
        ("POST", "/api/attach") => {
            let kind: String = req.kind.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            cmd(Command::Attach(req.body, kind, req.name));
            respond(s, 204, "text/plain", "", b"");
        }
        ("POST", "/api/change") => {
            let v = json(&req);
            if let (Some(n), Some(k)) = (v["n"].as_u64(), v["k"].as_u64()) {
                cmd(Command::Change(n as usize, k as usize));
            }
            respond(s, 204, "text/plain", "", b"");
        }
        ("POST", "/api/unclip") => {
            if let Some(n) = json(&req)["n"].as_u64() {
                cmd(Command::RemoveClip(n as usize));
            }
            respond(s, 204, "text/plain", "", b"");
        }
        ("POST", "/api/unattach") => {
            if let Some(n) = json(&req)["n"].as_u64() {
                cmd(Command::RemoveAttachment(n as usize));
            }
            respond(s, 204, "text/plain", "", b"");
        }
        _ => respond(s, 404, "text/plain", "", b""),
    }
    Some(())
}

/// Can the password of the saved chats be typed here? Only over an encrypted connection.
fn password_ok(sh: &Shared) -> bool {
    sh.via != Via::Lan { https: false } && crate::vault::Vault::has_password(&crate::vault::vault_dir())
}

fn cookie(sh: &Shared, token: &str) -> String {
    // behind Serve the cookie stays under /qchat/ (other apps served on the same name never see it), https only
    let scope = match sh.via {
        Via::Serve => format!("Path={SERVE_PATH}/; Secure"),
        Via::Lan { https: true } => "Path=/; Secure".to_string(),
        _ => "Path=/".to_string(),
    };
    format!("Set-Cookie: qc={token}; HttpOnly; SameSite=Strict; {scope}\r\n")
}

/// Guest mode: a place, if there's one left.
fn let_guest_in(sh: &Shared, s: &mut dyn Conn, req: &Request, peer: IpAddr) -> Option<()> {
    if sh.own_devices.load(Ordering::SeqCst) && !same_user(peer, sh.net.user) {
        respond(s, 403, "application/json", "", OTHERS);
        return Some(());
    }
    // (also one that has just signed in as the owner: an older request of its page may still ask for this, and a
    // guest's cookie would take the place of the owner's)
    if token_of(&req.cookie).is_some_and(|t| sh.guests.knows(t) || sh.auth.lock().unwrap().tokens.iter().any(|k| k.0 == t)) {
        respond(s, 204, "text/plain", "", b"");
        return Some(());
    }
    let token = random_hex(32);
    match sh.guests.enter(token.clone()) {
        Ok(()) => respond(s, 204, "text/plain", &cookie(sh, &token), b""),
        Err(e) => respond(s, 503, "application/json", "", serde_json::json!({ "error": e }).to_string().as_bytes()),
    }
    Some(())
}

/// What a guest can do: only with the chat of their own (see `guests`).
pub fn guest(guests: &Arc<Guests>, stop: &dyn Fn() -> bool, s: &mut dyn Conn, req: &Request, token: &str) -> Option<()> {
    let v = || serde_json::from_slice::<Value>(req.body.as_bytes()).unwrap_or(Value::Null);
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/state") => {
            let since: u64 = param(&req.query, "since").and_then(|v| v.parse().ok()).unwrap_or(0);
            match guests.state(token, since, Duration::from_secs(20), stop) {
                Some(b) => respond(s, 200, "application/json", "", b.as_bytes()),
                None => respond(s, 401, "application/json", "", b"{\"pair\":true}"),
            }
            return Some(());
        }
        ("POST", "/api/send") => {
            let v = v();
            guests.send(token, v["text"].as_str().unwrap_or(""), v["replace"].as_u64().map(|n| n as usize));
        }
        ("POST", "/api/new") => guests.fresh(token),
        ("POST", "/api/again") => guests.again(token),
        ("POST", "/api/stop") => guests.stop(token),
        ("POST", "/api/settings") => {
            let v = v();
            guests.pick(token, v["model"].as_str(), v["agent"].as_str());
        }
        ("POST", "/api/leave") => guests.drop_one(token),
        _ => {
            respond(s, 403, "text/plain", "", b"");
            return Some(());
        }
    }
    respond(s, 204, "text/plain", "", b"");
    Some(())
}

/// One code or password is checked at a time, for all the pages together. Otherwise many tries sent at once would all
/// be checked before the first wrong one counts.
static CHECKING: Mutex<()> = Mutex::new(());

const OTHERS: &[u8] = b"{\"error\":\"This device isn't signed in to Tailscale as the same user as the PC. (QwkChat's settings can allow other tailnet devices.)\"}";

/// Is this surely the user's own device? It typed the code or the password, or it's signed in to the same Tailscale
/// account. (With the code off anyone who can reach the page gets the open chat, but not more.)
fn own_device(sh: &Shared, peer: IpAddr, typed: bool) -> bool {
    typed || my_account(sh, peer)
}

/// Is it signed in to the Tailscale account this PC is signed in to? (Never true on the home network, where nothing
/// proves who's asking.)
fn my_account(sh: &Shared, peer: IpAddr) -> bool {
    !matches!(sh.via, Via::Lan { .. }) && same_user(peer, sh.net.user)
}

fn pair(sh: &Shared, s: &mut dyn Conn, req: &Request, peer: IpAddr) -> Option<()> {
    if sh.own_devices.load(Ordering::SeqCst) && !same_user(peer, sh.net.user) {
        respond(s, 403, "application/json", "", OTHERS);
        return Some(());
    }
    // the code as shown ("418 302") or typed without the space
    let typed = serde_json::from_slice::<Value>(req.body.as_bytes()).unwrap_or(Value::Null);
    let code: String = typed["code"].as_str().map(normalize).unwrap_or_default();
    let password = SecureText::from_str(typed["password"].as_str().unwrap_or(""));
    drop(typed);
    // (until the result is counted; never while answering, which a slow device could draw out)
    let turn = CHECKING.lock().unwrap_or_else(|e| e.into_inner());
    let secret = {
        let auth = sh.auth.lock().unwrap();
        if auth.locked_until.is_some_and(|t| Instant::now() < t) {
            drop(auth);
            drop(turn);
            respond(s, 429, "application/json", "", b"{\"error\":\"Too many wrong codes. Pairing is locked for a while; QwkChat on the PC says how long.\"}");
            return Some(());
        }
        auth.secret.clone()
    };
    // (hashed outside the lock: an own code takes a few tens of ms)
    let guests = sh.guests.on();
    let ok = if !password.is_empty() {
        guests && password_ok(sh) && crate::vault::Vault::check_password(&crate::vault::vault_dir(), password.as_str())
    } else {
        // (the code is off: straight in, but with guest mode only the user's own devices)
        secret.matches(&code) || (matches!(secret, Secret::Off) && (!guests || my_account(sh, peer)))
    };
    let own = ok && own_device(sh, peer, !matches!(secret, Secret::Off) || !password.is_empty());
    let mut auth = sh.auth.lock().unwrap();
    if ok {
        let token = random_hex(32);
        auth.tokens.push((token.clone(), own));
        auth.wrong = 0;
        auth.lockouts = 0;
        drop(auth);
        drop(turn);
        if let Some(t) = token_of(&req.cookie) {
            // a guest until now
            sh.guests.drop_one(t);
        }
        respond(s, 204, "text/plain", &cookie(sh, &token), b"");
    } else {
        auth.wrong += 1;
        if auth.wrong >= 5 {
            auth.wrong = 0;
            auth.lockouts += 1;
            let secs = (30u64 << (auth.lockouts - 1).min(5)).min(15 * 60);
            auth.locked_until = Some(Instant::now() + Duration::from_secs(secs));
            let new_code = match auth.secret {
                Secret::Random(_) => {
                    let c = new_code();
                    auth.secret = Secret::Random(c.clone());
                    Some(c)
                }
                Secret::Fixed { .. } | Secret::Off => None,
            };
            (sh.cmd)(0, Command::WrongCodes { secs, new_code });
        }
        drop(auth);
        drop(turn);
        respond(s, 401, "application/json", "", if password.is_empty() { b"{\"error\":\"That code is wrong.\"}" } else { b"{\"error\":\"That password is wrong.\"}" });
    }
    Some(())
}

pub fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ---- the page -------------------------------------------------------------------------------------------------

// The page itself (src/page): it needs no build step and loads nothing from anywhere else.
const PAGE: &str = include_str!("page/index.html");
const STYLE: &str = include_str!("page/app.css");
const SCRIPT: &str = include_str!("page/app.js");

/// The page's script, in this system's words.
fn script() -> &'static str {
    static S: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if cfg!(windows) { SCRIPT } else { S.get_or_init(|| SCRIPT.replace("Windows login", "desktop login")) }
}
/// So it can be put on a phone's home screen.
const MANIFEST: &str = include_str!("page/app.webmanifest");
static ICON: Mutex<&[u8]> = Mutex::new(include_bytes!("../assets/icon-192.png"));

/// The icon picked in Settings, for the page and a phone's home screen.
pub fn set_icon(png: &'static [u8]) {
    *ICON.lock().unwrap() = png;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailnet_ranges() {
        assert!(in_tailnet("100.64.0.10".parse().unwrap()));
        assert!(in_tailnet("100.127.255.255".parse().unwrap()));
        assert!(!in_tailnet("100.128.0.1".parse().unwrap()));
        assert!(!in_tailnet("192.168.1.5".parse().unwrap()));
        assert!(!in_tailnet("127.0.0.1".parse().unwrap()));
        assert!(in_tailnet("fd7a:115c:a1e0::1".parse().unwrap()));
        assert!(!in_tailnet("fd7a:115c:a1e1::1".parse().unwrap()));
    }

    fn sh_clone(sh: &Shared) -> Shared {
        Shared {
            guests: Guests::new(),
            net: Tailnet { ip: sh.net.ip, dns: sh.net.dns.clone(), user: sh.net.user },
            port: sh.port,
            via: sh.via,
            own_devices: AtomicBool::new(true),
            auth: Mutex::new(Auth::new(Secret::Random("123456".into()))),
            devices: Mutex::default(),
            cmd: Box::new(|_, _| {}),
            stop: AtomicBool::new(false),
            conns: AtomicUsize::new(0),
        }
    }

    #[test]
    fn host_and_cookie_checks() {
        let sh = Shared {
            guests: Guests::new(),
            net: Tailnet { ip: "100.64.0.10".parse().unwrap(), dns: "my-pc.example.ts.net".into(), user: 1 },
            port: 8765,
            via: Via::Tailnet,
            own_devices: AtomicBool::new(true),
            auth: Mutex::new(Auth::new(Secret::Random("123456".into()))),
            devices: Mutex::default(),
            cmd: Box::new(|_, _| {}),
            stop: AtomicBool::new(false),
            conns: AtomicUsize::new(0),
        };
        assert!(host_ok(&sh, "100.64.0.10:8765"));
        assert!(host_ok(&sh, "my-pc.example.ts.net:8765"));
        assert!(host_ok(&sh, "My-PC:8765"));
        assert!(!host_ok(&sh, "evil.example:8765"));
        assert!(!host_ok(&sh, "100.64.0.10:80"));
        assert!(!host_ok(&sh, "100.64.0.10"));
        assert_eq!(token_of("a=b; qc=abc; c=d"), Some("abc"));
        // behind Serve: only the .ts.net name, on 443
        let served = Shared { via: Via::Serve, ..sh_clone(&sh) };
        assert!(host_ok(&served, "my-pc.example.ts.net") && host_ok(&served, "my-pc.example.ts.net:443"));
        assert!(!host_ok(&served, "100.64.0.10:8765") && !host_ok(&served, "127.0.0.1:8765") && !host_ok(&served, "My-PC"));
        // the page's links are all relative to its <base>
        assert!(PAGE.contains(r#"<base href="%BASE%">"#) && !PAGE.contains(r#"="/"#) && !SCRIPT.contains(r#""/api/"#) && !MANIFEST.contains(r#""/"#));
        // phones fetch sound in pieces
        assert_eq!((byte_range("bytes=0-1", 10), byte_range("bytes=4-", 10), byte_range("bytes=4-99", 10)), (Some((0, 1)), Some((4, 9)), Some((4, 9))));
        assert!(byte_range("", 10).is_none() && byte_range("bytes=12-", 10).is_none() && byte_range("bytes=0-", 0).is_none());
        assert!(constant_eq(b"123456", b"123456") && !constant_eq(b"123456", b"123457"));
        let c = new_code();
        assert!(c.len() == 6 && c.chars().all(|ch| ch.is_ascii_digit()));
    }

    #[test]
    fn many_tries_at_once_dont_get_past_the_lockout() {
        struct Wire(Vec<u8>);
        impl Read for Wire {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Ok(0)
            }
        }
        impl Write for Wire {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        // (an own code, so that each check takes a while)
        let sh = Shared {
            guests: Guests::new(),
            net: Tailnet { ip: "100.64.0.10".parse().unwrap(), dns: String::new(), user: 1 },
            port: 8765,
            via: Via::Lan { https: true },
            own_devices: AtomicBool::new(false),
            auth: Mutex::new(Auth::new(Secret::fixed(&store_fixed("4829173").unwrap()).unwrap())),
            devices: Mutex::default(),
            cmd: Box::new(|_, _| {}),
            stop: AtomicBool::new(false),
            conns: AtomicUsize::new(0),
        };
        let start = std::sync::Barrier::new(24);
        let answers: Vec<String> = std::thread::scope(|s| {
            let tries: Vec<_> = (0..24)
                .map(|i| {
                    let (sh, start) = (&sh, &start);
                    s.spawn(move || {
                        let mut body = SecureBuf::new();
                        body.extend(format!("{{\"code\":\"{}\"}}", 1_000_000 + i).as_bytes());
                        let text = String::new;
                        let req = Request { method: "POST".into(), path: "/api/pair".into(), query: text(), host: text(), cookie: text(), xqc: true, range: text(), forwarded_for: text(), kind: text(), name: text(), body };
                        let mut wire = Wire(Vec::new());
                        start.wait();
                        pair(sh, &mut wire, &req, "192.168.1.30".parse().unwrap());
                        String::from_utf8_lossy(&wire.0).into_owned()
                    })
                })
                .collect();
            tries.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let of = |code: &str| answers.iter().filter(|a| a.starts_with(&format!("HTTP/1.1 {code}"))).count();
        assert_eq!((of("401"), of("429")), (5, 19));
        assert!(sh.auth.lock().unwrap().tokens.is_empty());
    }

    #[test]
    fn home_addresses() {
        for ok in ["192.168.1.20", "10.1.2.3", "172.20.0.4"] {
            assert!(in_home(ok.parse().unwrap()), "{ok}");
        }
        for no in ["8.8.8.8", "100.64.0.10", "172.32.0.1", "127.0.0.1", "::1"] {
            assert!(!in_home(no.parse().unwrap()), "{no}");
        }
    }

    #[test]
    fn restarting_at_once_frees_the_port() {
        // (what switching settings back and forth did: stop, then start on the same port right away)
        let net = || Tailnet { ip: "127.0.0.1".parse().unwrap(), dns: String::new(), user: 1 };
        let port = 18765;
        for _ in 0..4 {
            let r = Remote::start(net(), port, true, false, Secret::Random(new_code()), Guests::new(), Box::new(|_, _| {})).expect("starts");
            r.set_own_devices(false);
            r.set_own_devices(true);
            r.stop();
        }
        // a second one on a port in use says why
        let a = Remote::start(net(), port, true, false, Secret::Random(new_code()), Guests::new(), Box::new(|_, _| {})).unwrap();
        let e = Remote::start(net(), port, true, false, Secret::Random(new_code()), Guests::new(), Box::new(|_, _| {})).err().unwrap();
        assert!(e.contains("another QwkChat window"), "{e}");
        drop(a);
    }

    #[test]
    fn own_code_is_hashed_and_checked() {
        assert!(store_fixed("").is_err() && store_fixed("12a456").is_err() && store_fixed("12345678901234567").is_err());
        // weak codes are accepted, with a warning
        for weak in ["1234", "777777", "123456", "654321"] {
            assert!(store_fixed(weak).is_ok() && weak_code(weak).is_some(), "{weak}");
        }
        assert!(weak_code("482 9173").is_none());
        let stored = store_fixed("482 9173").unwrap();
        assert!(!stored.contains("4829173"));
        let again = store_fixed("4829173").unwrap();
        assert_ne!(stored, again, "salted");
        let s = Secret::fixed(&stored).unwrap();
        assert!(s.matches(&normalize("482 9173")));
        assert!(s.matches("4829173") && !s.matches("4829174") && !s.matches(""));
        assert!(Secret::fixed("zz:00").is_none() && Secret::fixed("").is_none());
        assert!(Secret::Random("123456".into()).matches("123456") && !Secret::Random("123456".into()).matches("12345"));
    }
}
