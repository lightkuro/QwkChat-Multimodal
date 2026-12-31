//! Friends over the internet: guest chats at a public address, through Tailscale Funnel. Off until it's turned on, and
//! it closes by itself after a while and with QwkChat.
//!
//! This is a door of its own, not another way into `remote.rs`: it serves the page's files, takes an invite, and
//! passes on what a guest may do (`remote::guest`). There's nothing here that could pair a device, show the chat in
//! the window or change a setting: a code or password typed here leads nowhere.
//!
//! Funnel gets a port of its own (8443, or 10000), because everything served at a port is public with it: what the
//! user serves at 443 for their own devices stays theirs. The traffic is encrypted up to Tailscale on this PC, which
//! hands it to us at 127.0.0.1.

use std::io::Read;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use slint::ComponentHandle;

use crate::guests::Guests;
use crate::remote::{self, Request, constant_eq, random_hex, read_request, respond};
use crate::{App, Bridge, flash, later, sync_guests};

const PORTS: [u16; 2] = [8443, 10000];
/// Where Funnel finds us on this PC.
const INSIDE: u16 = 8766;
const MAX_CONNS: usize = 32;
const MAX_BODY: usize = 160 * 1024;
const COOKIE: &str = "__Host-qg";
const GONE: &[u8] = b"{\"pair\":true,\"invite\":true,\"error\":\"This link doesn't work any more. Ask for a new one.\"}";

struct Door {
    guests: Arc<Guests>,
    /// the addresses it answers to
    host: String,
    invite: Mutex<String>,
    /// the guests who came in here
    mine: Mutex<Vec<String>>,
    until: Mutex<SystemTime>,
    stop: AtomicBool,
    conns: AtomicUsize,
}

impl Door {
    fn open(&self) -> bool {
        !self.stop.load(Ordering::SeqCst) && SystemTime::now() < *self.until.lock().unwrap()
    }

    /// Everyone who came in here leaves.
    fn empty(&self) {
        for t in self.mine.lock().unwrap().drain(..) {
            self.guests.drop_one(&t);
        }
    }
}

pub struct Friends {
    door: Arc<Door>,
    at: Option<std::net::SocketAddr>,
    /// the public port (0: none, in a test)
    port: u16,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Why it didn't open, and the page where Tailscale allows it.
pub struct Trouble {
    pub text: String,
    pub allow: Option<String>,
}

impl From<&str> for Trouble {
    fn from(t: &str) -> Trouble {
        Trouble { text: t.into(), allow: None }
    }
}

impl Friends {
    /// (Takes a few seconds: not on the window's thread. `opening` is told the public port before it's opened.)
    fn start(guests: Arc<Guests>, time: Duration, opening: &dyn Fn(u16)) -> Result<Friends, Trouble> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, INSIDE)).map_err(|_| Trouble::from("Another QwkChat window has it open already, or a program uses port 8766."))?;
        // (test runs stay on this PC)
        let (host, port) = if remote::testing() {
            (format!("127.0.0.1:{INSIDE}"), 0)
        } else {
            let net = remote::tailnet().map_err(|e| Trouble::from(e.as_str()))?;
            if net.dns.is_empty() {
                return Err("It needs MagicDNS: turn it on in Tailscale's admin console, under DNS.".into());
            }
            let port = free_port(&status()).ok_or(Trouble::from("The ports Funnel can use (8443 and 10000) already serve something else on this PC."))?;
            (format!("{}:{port}", net.dns), port)
        };
        let door = Arc::new(Door { guests, host, invite: Mutex::new(random_hex(16)), mine: Mutex::default(), until: Mutex::new(SystemTime::now() + time), stop: AtomicBool::new(false), conns: AtomicUsize::new(0) });
        let d = door.clone();
        let at = listener.local_addr().ok();
        let thread = std::thread::spawn(move || listen(d, listener));
        // (from here on, dropping it closes everything)
        let f = Friends { door, at, port, thread: Some(thread) };
        if port != 0 {
            opening(port);
            let (ok, said) = tailscale(&["funnel", "--bg", "--yes", &format!("--https={port}"), &target()], Duration::from_secs(12));
            if let Some(link) = allow_link(&said) {
                return Err(Trouble { text: "Your Tailscale account doesn't allow Funnel yet. Allow it, then turn this on again.".into(), allow: Some(link) });
            }
            if !ok || !is_public(&status(), port) {
                let last = said.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("no answer").to_string();
                return Err(Trouble { text: format!("Tailscale didn't open it ({last})."), allow: None });
            }
        }
        Ok(f)
    }

    pub fn link(&self) -> String {
        // (after the #: browsers never send that part anywhere, and it isn't in any server's log)
        format!("{}://{}/#{}", if self.port == 0 { "http" } else { "https" }, self.door.host, self.door.invite.lock().unwrap())
    }
}

impl Drop for Friends {
    fn drop(&mut self) {
        if self.port != 0 {
            close(self.port);
        }
        self.door.stop.store(true, Ordering::SeqCst);
        self.door.empty();
        if let Some(t) = self.thread.take() {
            if let Some(at) = self.at {
                let _ = TcpStream::connect_timeout(&at, Duration::from_secs(2));
            }
            let _ = t.join();
        }
    }
}

// ---- Tailscale ---------------------------------------------------------------------------------------------------

fn target() -> String {
    format!("http://127.0.0.1:{INSIDE}")
}

/// Run it, for at most `wait`: whether it went well, and all it said. (Without permission `funnel` prints a link and
/// waits for the user to follow it.)
fn tailscale(args: &[&str], wait: Duration) -> (bool, String) {
    let child = std::process::Command::new(remote::tailscale_exe()).args(args).creation_flags(0x0800_0000).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let Ok(mut child) = child else { return (false, "Tailscale isn't installed".into()) };
    let said = Arc::new(Mutex::new(Vec::new()));
    let read = |mut from: Box<dyn Read + Send>| {
        let said = said.clone();
        std::thread::spawn(move || {
            let mut b = [0u8; 2048];
            while let Ok(n) = from.read(&mut b) {
                if n == 0 {
                    break;
                }
                said.lock().unwrap().extend_from_slice(&b[..n]);
            }
        })
    };
    let readers = [child.stdout.take().map(|o| read(Box::new(o))), child.stderr.take().map(|o| read(Box::new(o)))];
    let end = Instant::now() + wait;
    let ok = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s.success(),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    readers.into_iter().flatten().for_each(|r| drop(r.join()));
    let text = String::from_utf8_lossy(&said.lock().unwrap()).into_owned();
    (ok, text)
}

fn status() -> Value {
    serde_json::from_str(&tailscale(&["serve", "status", "--json"], Duration::from_secs(6)).1).unwrap_or(Value::Null)
}

fn at_port(v: &Value, port: u16) -> Vec<&Value> {
    let end = format!(":{port}");
    v["Web"].as_object().into_iter().flatten().filter(|(k, _)| k.ends_with(&end)).map(|(_, x)| x).collect()
}

/// Is what's served at this port ours, and nothing but ours?
fn is_ours(v: &Value, port: u16) -> bool {
    let all: Vec<&Value> = at_port(v, port).into_iter().flat_map(|w| w["Handlers"].as_object().into_iter().flatten().map(|(_, h)| h)).collect();
    !all.is_empty() && all.iter().all(|h| h["Proxy"].as_str() == Some(target().as_str()))
}

/// A port Funnel can have, that serves nothing of the user's.
fn free_port(v: &Value) -> Option<u16> {
    PORTS.into_iter().find(|p| is_ours(v, *p) || (at_port(v, *p).is_empty() && v["TCP"][p.to_string()].is_null()))
}

fn is_public(v: &Value, port: u16) -> bool {
    let end = format!(":{port}");
    v["AllowFunnel"].as_object().into_iter().flatten().any(|(k, on)| k.ends_with(&end) && on == true)
}

fn allow_link(said: &str) -> Option<String> {
    said.split_whitespace().find(|w| w.starts_with("https://login.tailscale.com/")).map(str::to_string)
}

/// Take our address off the internet again. (Only when what's there is ours.)
fn close(port: u16) {
    if is_ours(&status(), port) {
        tailscale(&["funnel", &format!("--https={port}"), "off"], Duration::from_secs(8));
    }
}

// ---- the door ----------------------------------------------------------------------------------------------------

fn listen(door: Arc<Door>, listener: TcpListener) {
    while !door.stop.load(Ordering::SeqCst) {
        match listener.accept() {
            // (closing knocks to be let go)
            Ok(_) if door.stop.load(Ordering::SeqCst) => {}
            Ok((stream, peer)) => {
                if !peer.ip().is_loopback() || door.conns.load(Ordering::SeqCst) >= MAX_CONNS || stream.set_nonblocking(false).is_err() {
                    continue; // dropped
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(20)));
                door.conns.fetch_add(1, Ordering::SeqCst);
                let d = door.clone();
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let _ = handle(&d, &mut stream);
                    d.conns.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

fn token_of(cookie: &str) -> Option<&str> {
    cookie.split(';').find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

fn handle(door: &Door, s: &mut TcpStream) -> Option<()> {
    let req = read_request(s, &|_, _| MAX_BODY)?;
    if !door.open() || !req.host.eq_ignore_ascii_case(&door.host) {
        respond(s, 403, "text/plain", "", b"Nothing is open here.");
        return Some(());
    }
    if req.method == "GET" {
        if let Some((kind, body)) = remote::file(&req.path, "/") {
            respond(s, 200, kind, "", &body);
            return Some(());
        }
    } else if !req.xqc {
        respond(s, 403, "text/plain", "", b"");
        return Some(());
    }
    let ways = json!({"pair": true, "code": false, "guest": true, "open": false, "password": false, "invite": true}).to_string();
    let token = token_of(&req.cookie).filter(|t| door.mine.lock().unwrap().iter().any(|m| m == t) && door.guests.knows(t));
    match (req.method.as_str(), req.path.as_str(), token) {
        ("GET", "/api/ways", _) => respond(s, 200, "application/json", "", ways.as_bytes()),
        ("POST", "/api/guest", Some(_)) => respond(s, 204, "text/plain", "", b""),
        ("POST", "/api/guest", None) => enter(door, s, &req),
        (_, _, Some(t)) => return remote::guest(&door.guests, &|| !door.open(), s, &req, t),
        _ => respond(s, 401, "application/json", "", ways.as_bytes()),
    }
    Some(())
}

fn enter(door: &Door, s: &mut TcpStream, req: &Request) {
    let v: Value = serde_json::from_slice(req.body.as_bytes()).unwrap_or(Value::Null);
    if !constant_eq(v["invite"].as_str().unwrap_or("").as_bytes(), door.invite.lock().unwrap().as_bytes()) {
        respond(s, 403, "application/json", "", GONE);
        return;
    }
    let token = random_hex(32);
    match door.guests.enter(token.clone()) {
        Ok(()) => {
            let mut mine = door.mine.lock().unwrap();
            mine.retain(|t| door.guests.knows(t));
            mine.push(token.clone());
            drop(mine);
            respond(s, 204, "text/plain", &format!("Set-Cookie: {COOKIE}={token}; Path=/; Secure; HttpOnly; SameSite=Strict\r\n"), b"");
        }
        Err(e) => respond(s, 503, "application/json", "", json!({ "error": e }).to_string().as_bytes()),
    }
}

// ---- Settings › Remote access ------------------------------------------------------------------------------------

/// What the window keeps of it.
#[derive(Default)]
pub struct State {
    open: Option<Friends>,
    /// it's being opened
    busy: bool,
    timer: slint::Timer,
}

impl State {
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }
}

fn time(a: &App) -> Duration {
    Duration::from_secs(a.settings.friends_hours as u64 * 3600)
}

pub fn set_on(a: &mut App, on: bool) {
    let b = a.ui.global::<Bridge>();
    b.set_friends_error("".into());
    b.set_friends_allow("".into());
    if !on {
        shut(a);
        return;
    }
    if a.friends.is_open() || a.friends.busy || !a.settings.guests || a.closing {
        return;
    }
    a.friends.busy = true;
    sync(a);
    let (guests, time) = (a.guests.clone(), time(a));
    std::thread::spawn(move || {
        // (kept in the settings before it opens: if QwkChat is killed, the next start closes it)
        let r = Friends::start(guests, time, &|port| later(move |a| left(a, port)));
        later(move |a| {
            a.friends.busy = false;
            let b = a.ui.global::<Bridge>();
            match r {
                // (turned off, or guest mode, meanwhile)
                Ok(f) if a.closing || !a.settings.guests => drop(f),
                Ok(f) => {
                    #[cfg(feature = "trace")]
                    crate::trace_line(format!("friends: {}", f.link()));
                    a.friends.open = Some(f);
                    a.friends.timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), || crate::app(tick));
                    sync_guests(a);
                }
                Err(t) => {
                    b.set_friends_error(t.text.into());
                    b.set_friends_allow(t.allow.unwrap_or_default().into());
                    left(a, 0);
                }
            }
            sync(a);
        });
    });
}

fn left(a: &mut App, port: u16) {
    a.settings.friends_left = port;
    let _ = a.settings.save();
}

pub fn shut(a: &mut App) {
    a.friends.timer.stop();
    if a.friends.open.take().is_some() {
        left(a, 0);
        if a.remote.is_none() && a.lan.is_none() {
            a.guests.close();
        }
        sync_guests(a);
    }
    sync(a);
}

/// QwkChat ended without closing it: do that now. (Not while another window has it open.)
pub fn clean_up(a: &mut App) {
    let port = std::mem::take(&mut a.settings.friends_left);
    if port == 0 || TcpListener::bind((Ipv4Addr::LOCALHOST, INSIDE)).is_err() {
        return;
    }
    let _ = a.settings.save();
    std::thread::spawn(move || close(port));
}

fn tick(a: &mut App) {
    if a.friends.open.as_ref().is_some_and(|f| !f.door.open()) {
        shut(a);
        flash(a, "Friends over the internet: time's up, it's closed");
        return;
    }
    sync(a);
    let n = a.guests.count() as i32;
    let b = a.ui.global::<Bridge>();
    if b.get_guest_count() != n {
        b.set_guest_count(n);
    }
}

pub fn set_hours(a: &mut App, hours: &str) {
    a.settings.friends_hours = hours.parse().ok().filter(|h| [1, 8, 24].contains(h)).unwrap_or(8);
    let _ = a.settings.save();
    if let Some(f) = &a.friends.open {
        *f.door.until.lock().unwrap() = SystemTime::now() + time(a);
    }
    sync(a);
}

/// Another invite: the old one, and everyone who came in with it, is out.
pub fn new_link(a: &mut App) {
    if let Some(f) = &a.friends.open {
        *f.door.invite.lock().unwrap() = random_hex(16);
        f.door.empty();
        flash(a, "New link made. The old one doesn't work any more.");
    }
    sync(a);
}

pub fn copy_link(a: &mut App) {
    if let Some(f) = &a.friends.open {
        let ok = crate::secure::copy_private(&f.link());
        flash(a, if ok { "Link copied: send it only to people you trust" } else { "Couldn't copy" });
    }
}

/// "7 h 5 min"
fn left_text(d: Duration) -> String {
    let m = d.as_secs().div_ceil(60);
    if m >= 60 { format!("{} h {} min", m / 60, m % 60) } else { format!("{m} min") }
}

pub fn sync(a: &App) {
    let b = a.ui.global::<Bridge>();
    let f = a.friends.open.as_ref();
    b.set_friends_on(f.is_some() || a.friends.busy);
    b.set_friends_busy(a.friends.busy);
    b.set_friends_link(f.map(|f| f.link()).unwrap_or_default().into());
    b.set_friends_hours(a.settings.friends_hours.to_string().into());
    let note = f.map(|f| format!("Closes by itself in {}", left_text(f.door.until.lock().unwrap().duration_since(SystemTime::now()).unwrap_or_default()))).unwrap_or_default();
    if b.get_friends_note() != note.as_str() {
        b.set_friends_note(note.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_only_takes_a_port_that_is_free_or_ours() {
        let own = json!({"TCP": {"443": {"HTTPS": true}}, "Web": {"pc.x.ts.net:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:7801"}}}}});
        assert_eq!(free_port(&own), Some(8443));
        assert_eq!(free_port(&Value::Null), Some(8443));
        let theirs = json!({"TCP": {"8443": {"HTTPS": true}}, "Web": {"pc.x.ts.net:8443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:3000"}}}}});
        assert!(free_port(&theirs) == Some(10000) && !is_ours(&theirs, 8443));
        let raw = json!({"TCP": {"8443": {"TCPForward": "127.0.0.1:22"}, "10000": {"TCPForward": "127.0.0.1:23"}}});
        assert_eq!(free_port(&raw), None);
        let mut ours = json!({"TCP": {"8443": {"HTTPS": true}}, "Web": {"pc.x.ts.net:8443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:8766"}}}}, "AllowFunnel": {"pc.x.ts.net:8443": true}});
        assert!(is_ours(&ours, 8443) && is_public(&ours, 8443) && !is_public(&ours, 443) && free_port(&ours) == Some(8443));
        // someone added a page of their own next to it: not ours to close
        ours["Web"]["pc.x.ts.net:8443"]["Handlers"]["/mine"] = json!({"Proxy": "http://127.0.0.1:3000"});
        assert!(!is_ours(&ours, 8443) && !is_ours(&own, 8443));
    }

    #[test]
    fn small_things() {
        assert_eq!(allow_link("Funnel is not enabled on your tailnet.\nTo enable, visit:\n\n\t https://login.tailscale.com/f/funnel?node=abc\n").as_deref(), Some("https://login.tailscale.com/f/funnel?node=abc"));
        assert_eq!(allow_link("visit https://evil.example/f/funnel"), None);
        assert_eq!((left_text(Duration::from_secs(8 * 3600)), left_text(Duration::from_secs(61))), ("8 h 0 min".into(), "2 min".into()));
        assert!(token_of("a=b; __Host-qg=abc") == Some("abc") && token_of("qc=abc").is_none());
    }

    /// A door on a free port of this PC, without Tailscale.
    fn door(max: usize) -> (Friends, u16) {
        let guests = Guests::new();
        guests.set_rules(crate::guests::tests::rules(max));
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = l.local_addr().ok();
        let at = l.local_addr().unwrap().port();
        let door = Arc::new(Door { guests, host: format!("127.0.0.1:{at}"), invite: Mutex::new(random_hex(16)), mine: Mutex::default(), until: Mutex::new(SystemTime::now() + Duration::from_secs(600)), stop: AtomicBool::new(false), conns: AtomicUsize::new(0) });
        let d = door.clone();
        (Friends { door, at: addr, port: 0, thread: Some(std::thread::spawn(move || listen(d, l))) }, at)
    }

    /// The answer's number, all of it, and the cookie it sets.
    fn web(at: u16, line: &str, cookie: &str, more: &str, body: &str) -> (u16, String, String) {
        use std::io::Write;
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, at)).unwrap();
        let host = if more.contains("Host:") { String::new() } else { format!("Host: 127.0.0.1:{at}\r\n") };
        let len = if more.contains("Content-Length:") { String::new() } else { format!("Content-Length: {}\r\n", body.len()) };
        write!(s, "{line} HTTP/1.1\r\n{host}Cookie: {cookie}\r\n{more}{len}\r\n{body}").unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        let code = out.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        let set = out.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap_or("").to_string();
        (code, out, set.split(';').next().unwrap_or("").to_string())
    }

    const X: &str = "X-QC: 1\r\n";

    fn come_in(f: &Friends, at: u16) -> (u16, String, String) {
        let invite = f.link().split('#').nth(1).unwrap().to_string();
        web(at, "POST /api/guest", "", X, &json!({ "invite": invite }).to_string())
    }

    #[test]
    fn only_an_invite_opens_it_and_only_to_a_guest_chat() {
        let (f, at) = door(2);
        assert_eq!(web(at, "GET /", "", "", "").0, 200);
        assert_eq!(web(at, "GET /", "", "Host: evil.example\r\n", "").0, 403);
        let ways = web(at, "GET /api/ways", "", "", "").1;
        assert!(ways.contains("\"invite\":true") && ways.contains("\"code\":false") && ways.contains("\"password\":false"));
        // without the invite, or with a wrong one
        assert_eq!(web(at, "GET /api/state", "", "", "").0, 401);
        for b in ["", "{}", "{\"invite\":\"\"}", "{\"invite\":\"0123456789abcdef0123456789abcdef\"}", "{\"invite\":null}", "[]"] {
            let r = web(at, "POST /api/guest", "", X, b);
            assert!(r.0 == 403 && r.2.is_empty(), "{b}: {}", r.0);
        }
        assert_eq!(come_in(&f, at).0, 204);
        let (code, all, me) = come_in(&f, at);
        assert!(code == 204 && me.starts_with("__Host-qg=") && ["Secure", "HttpOnly", "SameSite=Strict", "Path=/;"].iter().all(|x| all.contains(x)), "{all}");
        assert_eq!(come_in(&f, at).0, 503, "both places are taken");
        let chat = web(at, "GET /api/state?since=0", &me, "", "").1;
        assert!(chat.contains("\"guest\":true") && !chat.contains("secret instructions") && !chat.contains("\"own\""));
        // nothing of the owner's is here: not with a guest's cookie, not with a code or password
        let q = me.replace("__Host-qg", "qc");
        for path in ["/api/pair", "/api/own", "/api/listen", "/api/hear", "/api/attach", "/api/allow", "/api/compact", "/api/change", "/api/unattach"] {
            for c in [me.as_str(), q.as_str(), ""] {
                let r = web(at, &format!("POST {path}"), c, X, "{\"code\":\"123456\",\"password\":\"x\",\"do\":\"\"}");
                assert!(matches!(r.0, 401 | 403) && r.2.is_empty(), "{path} {c}: {}", r.0);
            }
        }
        for path in ["/api/img?id=1", "/api/preview", "/api/silence", "/qchat/", "/../settings.json", "/settings.json"] {
            assert!(matches!(web(at, &format!("GET {path}"), &me, "", "").0, 401 | 403), "{path}");
        }
        // another site's page can't use a guest's cookie, and a flood of text isn't read
        assert_eq!(web(at, "POST /api/new", &me, "", "").0, 403);
        assert_eq!(web(at, "POST /api/new", &me, X, "").0, 204);
        assert_eq!(web(at, "POST /api/send", &me, "X-QC: 1\r\nContent-Length: 99999999\r\n", "").0, 0);
    }

    #[test]
    fn a_guest_of_another_door_is_none_here_and_everyone_can_be_sent_away() {
        let (f, at) = door(5);
        f.door.guests.enter("fromthetailnet".into()).unwrap();
        assert_eq!(web(at, "GET /api/state", "__Host-qg=fromthetailnet", "", "").0, 401);
        let me = come_in(&f, at).2;
        assert_eq!(web(at, "GET /api/state", &me, "", "").0, 200);
        // a new link: the old one and its guests are out, the others stay
        let old = f.link();
        *f.door.invite.lock().unwrap() = random_hex(16);
        f.door.empty();
        assert!(web(at, "GET /api/state", &me, "", "").0 == 401 && f.door.guests.knows("fromthetailnet"));
        let b = json!({ "invite": old.split('#').nth(1) }).to_string();
        assert!(old != f.link() && web(at, "POST /api/guest", "", X, &b).0 == 403);
        // time's up
        let me = come_in(&f, at).2;
        *f.door.until.lock().unwrap() = SystemTime::now() - Duration::from_secs(1);
        assert!(web(at, "GET /api/state", &me, "", "").0 == 403 && web(at, "GET /", "", "", "").0 == 403 && come_in(&f, at).0 == 403);
        let g = f.door.guests.clone();
        drop(f);
        assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, at)).is_err() && g.count() == 1);
    }

    /// For looking at it in a browser: `cargo test hold_the_door -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn hold_the_door() {
        let (f, _) = door(3);
        println!("{}", f.link());
        std::thread::sleep(Duration::from_secs(150));
    }
}
