//! The web without Docker: a small HTTPS client, a page reader, and searches that need no SearXNG container
//! (Exa's free endpoint and DuckDuckGo's plain page, or a search service with the user's own key). `search` decides
//! when it's used.
//!
//! It goes straight out or through the user's proxy, never around it. It sends no cookies and no referrer, runs no
//! scripts and keeps nothing. A page the model asks for is never opened on this PC or the home network: names are
//! looked up here, checked, and the checked address is the one used. The page reader follows `reader.py`, which does
//! the same inside the container.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};
use url::{Host, Url};

use crate::secure::SecureBuf;

const AGENT: &str = "Mozilla/5.0 (compatible; PageReader/1.0)";
const MAX_BYTES: usize = 4 << 20;
const MAX_TEXT: usize = 200_000;
const MAX_LINKS: usize = 60;
const TIMEOUT: Duration = Duration::from_secs(25);
const PORTS: [u16; 4] = [80, 443, 8080, 8443];
const PRIVATE: &str = "that address is on a private network";
const SLOW: &str = "the site took too long";

// ---- where it may go --------------------------------------------------------------------------------------------

fn public4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_documentation() || ip.is_multicast() || a == 0 || a >= 240 || (a == 100 && (64..128).contains(&b)) || (a == 198 && (b == 18 || b == 19)) || (a, b, c) == (192, 0, 0) || (a, b, c) == (192, 88, 99))
}

fn public6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let v4 = |hi: u16, lo: u16| Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo));
    if let Some(m) = ip.to_ipv4_mapped() {
        return public4(m);
    }
    // (addresses that carry an IPv4 one: NAT64 and 6to4)
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return public4(v4(s[6], s[7]));
    }
    if s[0] == 0x2002 {
        return public4(v4(s[1], s[2]));
    }
    // the internet's own range, without Teredo and friends (2001:0::/23) and the examples in documents
    s[0] & 0xe000 == 0x2000 && !(s[0] == 0x2001 && (s[1] < 0x200 || s[1] == 0xdb8)) && !(s[0] == 0x3fff && s[1] < 0x1000)
}

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => public4(v),
        IpAddr::V6(v) => public6(v),
    }
}

/// An address or name that only means something on this PC or the home network.
pub fn at_home(u: &Url) -> bool {
    match u.host() {
        Some(Host::Ipv4(ip)) => !public4(ip),
        Some(Host::Ipv6(ip)) => !public6(ip),
        Some(Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            !d.contains('.') || [".local", ".localhost", ".internal", ".lan", ".home", ".home.arpa", ".ts.net"].iter().any(|e| d.ends_with(e))
        }
        None => true,
    }
}

/// May the model open this page?
fn check(u: &Url) -> Result<(), String> {
    if !matches!(u.scheme(), "http" | "https") || u.host().is_none() {
        return Err("only http and https pages can be read".into());
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("the address holds a login".into());
    }
    if !u.port_or_known_default().is_some_and(|p| PORTS.contains(&p)) {
        return Err("that port isn't a web page's".into());
    }
    if at_home(u) { Err(PRIVATE.into()) } else { Ok(()) }
}

// ---- the connection -----------------------------------------------------------------------------------------------

trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

fn tls() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            // (as in cert.rs: the other provider needs a C toolchain)
            #[allow(deprecated)]
            let ring = rustls::crypto::ring::default_provider();
            let c = rustls::ClientConfig::builder_with_provider(Arc::new(ring)).with_safe_default_protocol_versions().expect("tls versions");
            Arc::new(c.with_root_certificates(roots).with_no_client_auth())
        })
        .clone()
}

fn wrap(s: Box<dyn Stream>, host: &str) -> Result<Box<dyn Stream>, String> {
    let name = rustls::pki_types::ServerName::try_from(host.trim_matches(['[', ']']).to_string()).map_err(|_| "the address isn't valid".to_string())?;
    let c = rustls::ClientConnection::new(tls(), name).map_err(|e| e.to_string())?;
    Ok(Box::new(rustls::StreamOwned::new(c, s)))
}

fn words(e: std::io::Error) -> String {
    use std::io::ErrorKind::*;
    if let Some(rustls::Error::InvalidCertificate(_)) = e.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>()) {
        return "the site's security certificate isn't valid".into();
    }
    match e.kind() {
        WouldBlock | TimedOut => SLOW.into(),
        UnexpectedEof | ConnectionReset | ConnectionAborted => "the site closed the connection".into(),
        ConnectionRefused => "the site refused the connection".into(),
        _ => e.to_string(),
    }
}

fn left(until: Instant) -> Result<Duration, String> {
    until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()).ok_or_else(|| SLOW.to_string())
}

fn open(at: &[SocketAddr], until: Instant) -> Result<TcpStream, String> {
    let mut last = "there's no site at that address".to_string();
    for a in at.iter().take(4) {
        let t = left(until)?;
        match TcpStream::connect_timeout(a, t.min(Duration::from_secs(8))) {
            Ok(s) => {
                let _ = s.set_read_timeout(Some(t));
                let _ = s.set_write_timeout(Some(t));
                return Ok(s);
            }
            Err(e) => last = words(e),
        }
    }
    Err(last)
}

fn lookup(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    let mut at: Vec<SocketAddr> = (host.trim_matches(['[', ']']), port).to_socket_addrs().map_err(|_| "there's no site at that address".to_string())?.collect();
    at.sort_by_key(SocketAddr::is_ipv6);
    if at.is_empty() { Err("there's no site at that address".into()) } else { Ok(at) }
}

fn unpercent(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    out
}

fn socks5(s: &mut dyn Stream, host: &str, port: u16, user: &[u8], password: &[u8]) -> Result<(), String> {
    let bad = |e: std::io::Error| format!("the proxy didn't answer ({})", words(e));
    s.write_all(if user.is_empty() { b"\x05\x01\x00" } else { b"\x05\x02\x00\x02" }).map_err(bad)?;
    let mut b = [0u8; 2];
    s.read_exact(&mut b).map_err(bad)?;
    match b[1] {
        0 => {}
        2 if !user.is_empty() && user.len() < 256 && password.len() < 256 => {
            let mut m = vec![1, user.len() as u8];
            m.extend_from_slice(user);
            m.push(password.len() as u8);
            m.extend_from_slice(password);
            s.write_all(&m).map_err(bad)?;
            s.read_exact(&mut b).map_err(bad)?;
            if b[1] != 0 {
                return Err("the proxy refused the login".into());
            }
        }
        _ => return Err("the proxy wants a login".into()),
    }
    // the name goes to the proxy as it is: nothing is looked up here
    let h = host.as_bytes();
    if h.len() > 255 {
        return Err("the address isn't valid".into());
    }
    let mut m = vec![5, 1, 0, 3, h.len() as u8];
    m.extend_from_slice(h);
    m.extend_from_slice(&port.to_be_bytes());
    s.write_all(&m).map_err(bad)?;
    let mut r = [0u8; 4];
    s.read_exact(&mut r).map_err(bad)?;
    if r[1] != 0 {
        return Err("the proxy couldn't reach the site".into());
    }
    let more = match r[3] {
        1 => 4,
        4 => 16,
        _ => {
            let mut n = [0u8; 1];
            s.read_exact(&mut n).map_err(bad)?;
            n[0] as usize
        }
    };
    let mut rest = vec![0u8; more + 2];
    s.read_exact(&mut rest).map_err(bad)
}

/// A connection to the site: through the proxy when there is one, otherwise straight. `home`: the user gave the address,
/// so it may be on the home network.
fn connect(host: &str, port: u16, proxy: &str, home: bool, until: Instant) -> Result<Box<dyn Stream>, String> {
    if proxy.is_empty() {
        let at = lookup(host, port)?;
        if !home && !at.iter().all(|a| public(a.ip())) {
            return Err(PRIVATE.into());
        }
        return Ok(Box::new(open(&at, until)?));
    }
    let p = Url::parse(proxy).map_err(|_| "the proxy's address isn't valid".to_string())?;
    let name = p.host_str().ok_or("the proxy's address isn't valid")?;
    // (Docker's name for this PC, from a proxy set up for the container)
    let name = if name.eq_ignore_ascii_case("host.docker.internal") { "127.0.0.1" } else { name };
    let at = lookup(name, p.port_or_known_default().unwrap_or(1080)).map_err(|_| "the proxy wasn't found".to_string())?;
    let mut s: Box<dyn Stream> = Box::new(open(&at, until).map_err(|_| "the proxy didn't answer".to_string())?);
    let (user, password) = (unpercent(p.username()), unpercent(p.password().unwrap_or("")));
    if p.scheme().starts_with("socks5") {
        socks5(&mut *s, host, port, &user, &password)?;
        return Ok(s);
    }
    if p.scheme() == "https" {
        s = wrap(s, name)?;
    }
    let login = if user.is_empty() { String::new() } else { format!("Proxy-Authorization: Basic {}\r\n", base64::engine::general_purpose::STANDARD.encode([&user[..], b":", &password[..]].concat())) };
    s.write_all(format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n{login}\r\n").as_bytes()).map_err(words)?;
    // (byte by byte: what follows the empty line belongs to the site)
    let (mut head, mut b) = (Vec::new(), [0u8; 1]);
    while !head.ends_with(b"\r\n\r\n") && head.len() < 16384 {
        s.read_exact(&mut b).map_err(|_| "the proxy closed the connection".to_string())?;
        head.push(b[0]);
    }
    if String::from_utf8_lossy(&head).split(' ').nth(1) != Some("200") {
        return Err("the proxy couldn't reach the site".into());
    }
    Ok(s)
}

// ---- HTTP ----------------------------------------------------------------------------------------------------------

pub struct Reply {
    pub code: u16,
    kind: String,
    to: Option<String>,
    body: SecureBuf,
    cut: bool,
}

impl Reply {
    pub fn json(&self) -> Result<Value, String> {
        serde_json::from_slice(self.body.as_bytes()).map_err(|_| "it sent something that isn't JSON".to_string())
    }
}

fn line(r: &mut impl BufRead) -> Result<String, String> {
    let mut b = Vec::new();
    r.take(32 * 1024).read_until(b'\n', &mut b).map_err(words)?;
    if b.pop() != Some(b'\n') {
        return Err("the site sent a broken reply".into());
    }
    Ok(String::from_utf8_lossy(&b).trim_end().to_string())
}

/// Read `n` bytes (None: all there is) into `out`. Returns whether it stopped at the limit instead.
fn fill(r: &mut impl Read, n: Option<usize>, out: &mut SecureBuf, until: Instant) -> Result<bool, String> {
    let mut want = n.unwrap_or(usize::MAX);
    while want > 0 {
        left(until)?;
        let room = MAX_BYTES - out.len();
        if room == 0 {
            return Ok(true);
        }
        let spare = out.spare(16 * 1024);
        let k = spare.len().min(want).min(room);
        match r.read(&mut spare[..k]) {
            Ok(0) if n.is_none() => return Ok(false),
            Ok(0) => return Err("the site closed the connection".into()),
            Ok(k) => {
                out.advance(k);
                want -= k;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            // (many sites just hang up at the end)
            Err(e) if n.is_none() && e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(e) => return Err(words(e)),
        }
    }
    Ok(false)
}

fn answer(s: impl Read, until: Instant) -> Result<Reply, String> {
    let mut r = BufReader::new(s);
    let (mut code, mut kind, mut to, mut length, mut chunked, mut packed) = (0, String::new(), None, None, false, false);
    // (100 to 199: only news, the reply still comes)
    while code < 200 {
        code = line(&mut r)?.split_whitespace().nth(1).and_then(|c| c.parse().ok()).filter(|c| *c >= 100).ok_or("the site sent a broken reply")?;
        for n in 0.. {
            left(until)?;
            let l = line(&mut r)?;
            if l.is_empty() {
                break;
            }
            if n > 200 {
                return Err("the site sent a broken reply".into());
            }
            let Some((k, v)) = l.split_once(':') else { continue };
            let v = v.trim();
            match k.trim().to_ascii_lowercase().as_str() {
                "content-type" => kind = v.to_ascii_lowercase(),
                "location" => to = Some(v.to_string()),
                "content-length" => length = v.parse::<usize>().ok(),
                "transfer-encoding" => chunked = v.to_ascii_lowercase().contains("chunked"),
                "content-encoding" => packed = !v.is_empty() && !v.eq_ignore_ascii_case("identity"),
                _ => {}
            }
        }
    }
    let mut body = SecureBuf::with_capacity(64 * 1024);
    if packed {
        return Err("the site sent it in a form this app can't read".into());
    }
    let mut cut = false;
    if chunked {
        loop {
            let l = line(&mut r)?;
            let n = usize::from_str_radix(l.split(';').next().unwrap_or("").trim(), 16).map_err(|_| "the site sent a broken reply".to_string())?;
            if n == 0 {
                break;
            }
            cut = fill(&mut r, Some(n), &mut body, until)?;
            if cut {
                break;
            }
            line(&mut r)?;
        }
    } else if !matches!(code, 204 | 304) {
        cut = fill(&mut r, length, &mut body, until)?;
    }
    Ok(Reply { code, kind, to, body, cut })
}

/// One request, without following where it points. `extra`: more header lines, each with its line end.
fn request(u: &Url, extra: &str, post: Option<&[u8]>, proxy: &str, home: bool, until: Instant) -> Result<Reply, String> {
    let host = u.host_str().ok_or("the address isn't valid")?;
    let port = u.port_or_known_default().ok_or("the address isn't valid")?;
    let mut s = connect(host, port, proxy, home, until)?;
    if u.scheme() == "https" {
        s = wrap(s, host)?;
    }
    let at = u.port().map(|p| format!("{host}:{p}")).unwrap_or_else(|| host.to_string());
    let path = &u[url::Position::BeforePath..url::Position::AfterQuery];
    let size = post.map(|p| format!("Content-Length: {}\r\n", p.len())).unwrap_or_default();
    let head = format!("{} {path} HTTP/1.1\r\nHost: {at}\r\nUser-Agent: {AGENT}\r\nAccept-Language: en,*;q=0.5\r\nAccept-Encoding: identity\r\n{extra}{size}Connection: close\r\n\r\n", if post.is_some() { "POST" } else { "GET" });
    s.write_all(head.as_bytes()).map_err(words)?;
    if let Some(p) = post {
        s.write_all(p).map_err(words)?;
    }
    s.flush().map_err(words)?;
    answer(s, until)
}

// ---- searching ------------------------------------------------------------------------------------------------------

/// DuckDuckGo's page for browsers without scripts: no account and no key. The results in SearXNG's form.
fn duckduckgo(query: &str, proxy: &str) -> Result<Value, String> {
    // it stops answering whoever asks too quickly, so searches keep a little distance
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(wait) = last.and_then(|t| Duration::from_millis(1500).checked_sub(t.elapsed())) {
            std::thread::sleep(wait);
        }
        *last = Some(Instant::now());
    }
    let mut u = Url::parse("https://html.duckduckgo.com/html/").unwrap();
    u.query_pairs_mut().append_pair("q", query);
    let r = request(&u, "Accept: text/html\r\n", None, proxy, false, Instant::now() + Duration::from_secs(15))?;
    let page = decode(&r.kind, r.body.as_bytes());
    if r.code == 202 || page.contains("anomaly-modal") {
        return Err("DuckDuckGo wants to check that a person is searching. It usually works again after a while".into());
    }
    if r.code != 200 {
        return Err(format!("DuckDuckGo answered {}", r.code));
    }
    Ok(json!({"results": results(&page)}))
}

fn results(page: &str) -> Vec<Value> {
    let (mut out, mut open): (Vec<(String, String, String)>, u8) = (Vec::new(), 0);
    for t in Tokens::new(page) {
        match t {
            Tok::Open { name, attrs, .. } if name == "a" || name == "div" || name == "td" => {
                let class = attr(attrs, "class").unwrap_or_default();
                let has = |c: &str| class.split_whitespace().any(|x| x == c);
                if has("result__a") {
                    out.push((target(&attr(attrs, "href").unwrap_or_default()), String::new(), String::new()));
                    open = 1;
                } else if has("result__snippet") {
                    open = 2;
                }
            }
            Tok::Close(name) if matches!(name.as_str(), "a" | "div" | "td") => open = 0,
            Tok::Text(t) => {
                if let Some(r) = out.last_mut() {
                    match open {
                        1 => r.1.push_str(&unescape(t)),
                        2 => r.2.push_str(&unescape(t)),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    // (an ad's link stays on DuckDuckGo's own address)
    out.into_iter().filter(|r| !r.0.is_empty()).map(|(url, title, content)| json!({"url": url, "title": title, "content": content})).collect()
}

/// Where a result really goes: the page's links pass through DuckDuckGo.
fn target(href: &str) -> String {
    let Ok(u) = Url::parse("https://duckduckgo.com/").unwrap().join(href) else { return String::new() };
    let own = |u: &Url| u.host_str().is_some_and(|h| h == "duckduckgo.com" || h.ends_with(".duckduckgo.com"));
    if !own(&u) {
        return u.to_string();
    }
    if u.path() != "/l/" {
        return String::new();
    }
    u.query_pairs().find(|(k, _)| k == "uddg").and_then(|(_, v)| Url::parse(&v).ok()).filter(|u| !own(u)).map(|u| u.to_string()).unwrap_or_default()
}

/// Exa, which answers without a key too (fewer searches then). Its endpoint speaks MCP, but one call needs no more
/// than one question and one answer. The results in SearXNG's form.
fn exa(query: &str, key: &str, count: usize, proxy: &str) -> Result<Value, String> {
    let u = Url::parse("https://mcp.exa.ai/mcp").unwrap();
    let ask = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "web_search_exa", "arguments": {"query": query, "objective": format!("Pages that answer: {query}"), "numResults": count}}}).to_string();
    let login = if key.is_empty() { String::new() } else { format!("x-api-key: {key}\r\n") };
    let r = request(&u, &format!("Accept: application/json, text/event-stream\r\nContent-Type: application/json\r\n{login}"), Some(ask.as_bytes()), proxy, false, Instant::now() + Duration::from_secs(20))?;
    match r.code {
        200 => {}
        401 | 403 if !key.is_empty() => return Err("Exa didn't accept the search key".into()),
        402 | 429 => return Err("Exa has no searches left for now".into()),
        c => return Err(format!("Exa answered {c}")),
    }
    exa_results(&String::from_utf8_lossy(r.body.as_bytes()))
}

fn exa_results(body: &str) -> Result<Value, String> {
    // (an event stream: the answer is on a line of its own)
    let v: Value = body.lines().map(|l| l.strip_prefix("data:").unwrap_or(l).trim()).filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v["result"].is_object() || v["error"].is_object()).ok_or("Exa sent something this app can't read")?;
    let text = v["result"]["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n---\n\n");
    if v["error"].is_object() || v["result"]["isError"] == true {
        return Err("Exa couldn't search just now".into());
    }
    let mut out = Vec::new();
    for part in format!("\n---\n\n{text}").split("\n---\n\nTitle:").skip(1) {
        let (head, content) = part.split_once("\nHighlights:").or_else(|| part.split_once("\nText:")).unwrap_or((part, ""));
        let mut lines = head.lines();
        let title = lines.next().unwrap_or("").trim();
        let field = |name: &str| lines.clone().find_map(|l| l.strip_prefix(name)).map(str::trim).filter(|v| *v != "N/A");
        let Some(url) = field("URL:") else { continue };
        out.push(json!({"url": url, "title": title, "content": text_of(content), "publishedDate": field("Published:")}));
    }
    // (words but no pages: it says there's nothing, or its form changed)
    if out.is_empty() && !text.trim().is_empty() && !text.to_ascii_lowercase().contains("no ") {
        return Err("Exa sent something this app can't read".into());
    }
    Ok(json!({"results": out}))
}

/// Search without an account or a key: Exa, and DuckDuckGo when that has nothing.
pub fn built_in(query: &str, count: usize, proxy: &str) -> Result<Value, String> {
    let some = |v: &Value| v["results"].as_array().is_some_and(|r| !r.is_empty());
    let first = exa(query, "", count, proxy);
    if first.as_ref().is_ok_and(some) {
        return first;
    }
    match (duckduckgo(query, proxy), first) {
        (Ok(v), _) => Ok(v),
        // (one of them did answer: there's nothing to find)
        (Err(_), Ok(v)) => Ok(v),
        (Err(b), Err(a)) if a == b => Err(a),
        (Err(b), Err(a)) => Err(format!("{a}. {b}")),
    }
}

/// The service a key is for.
pub fn service(key: &str) -> &'static str {
    if key.starts_with("tvly-") {
        "Tavily"
    } else if key.len() == 36 && key.split('-').map(str::len).eq([8, 4, 4, 4, 12]) {
        "Exa"
    } else {
        "Brave Search"
    }
}

/// A search service with the user's own key. The results in SearXNG's form.
pub fn with_key(query: &str, key: &str, count: usize, proxy: &str) -> Result<Value, String> {
    let until = Instant::now() + Duration::from_secs(20);
    let who = service(key);
    if who == "Exa" {
        return exa(query, key, count, proxy);
    }
    let tavily = who == "Tavily";
    let r = if tavily {
        let u = Url::parse("https://api.tavily.com/search").unwrap();
        let ask = json!({"query": query, "max_results": count}).to_string();
        request(&u, &format!("Accept: application/json\r\nContent-Type: application/json\r\nAuthorization: Bearer {key}\r\n"), Some(ask.as_bytes()), proxy, false, until)?
    } else {
        let mut u = Url::parse("https://api.search.brave.com/res/v1/web/search").unwrap();
        u.query_pairs_mut().append_pair("q", query).append_pair("count", &count.to_string());
        request(&u, &format!("Accept: application/json\r\nX-Subscription-Token: {key}\r\n"), None, proxy, false, until)?
    };
    match r.code {
        200 => {}
        401 | 403 | 422 => return Err(format!("{who} didn't accept the search key")),
        402 | 429 | 432 | 433 => return Err(format!("the {who} key has no searches left for now")),
        c => return Err(format!("{who} answered {c}")),
    }
    let v = r.json()?;
    let list = if tavily { &v["results"] } else { &v["web"]["results"] };
    let plain = |t: &Value| text_of(t.as_str().unwrap_or(""));
    let out: Vec<Value> = list.as_array().into_iter().flatten().map(|r| json!({"url": r["url"], "title": plain(&r["title"]), "content": plain(&r[if tavily { "content" } else { "description" }]), "publishedDate": r["page_age"]})).collect();
    Ok(json!({"results": out}))
}

/// The user's own SearXNG address, tidied: with a scheme, and ending in a slash.
pub fn own_address(text: &str) -> Result<Url, String> {
    let t = text.trim();
    let bad = || "Give your SearXNG's address, such as http://192.168.1.5:8080".to_string();
    if t.is_empty() {
        return Err(bad());
    }
    let mut u = if t.contains("://") {
        Url::parse(t).map_err(|_| bad())?
    } else {
        let u = Url::parse(&format!("http://{t}")).map_err(|_| bad())?;
        if at_home(&u) || u.port().is_some() { u } else { Url::parse(&format!("https://{t}")).map_err(|_| bad())? }
    };
    if !matches!(u.scheme(), "http" | "https") || u.host().is_none() || !u.username().is_empty() {
        return Err(bad());
    }
    u.set_query(None);
    u.set_fragment(None);
    let path = u.path().trim_end_matches('/').trim_end_matches("/search").to_string();
    u.set_path(&format!("{path}/"));
    Ok(u)
}

/// Ask the user's own SearXNG. One on the home network is asked directly, one on the internet through the proxy.
pub fn own_searxng(base: &Url, path: &str, query: &[(&str, &str)], proxy: &str, wait: Duration) -> Result<Reply, String> {
    let mut u = base.join(path).map_err(|_| "the address isn't valid".to_string())?;
    if !query.is_empty() {
        u.query_pairs_mut().extend_pairs(query);
    }
    request(&u, "Accept: application/json\r\n", None, if at_home(base) { "" } else { proxy }, true, Instant::now() + wait)
}

// ---- reading a page ---------------------------------------------------------------------------------------------------

/// A page's text, title and links, as `reader.py` gives them.
pub fn read(url: &str, proxy: &str) -> Result<Value, String> {
    let until = Instant::now() + TIMEOUT;
    let mut u = Url::parse(url).map_err(|_| "the address isn't valid".to_string())?;
    for _ in 0..6 {
        check(&u)?;
        let r = request(&u, "Accept: text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.5\r\n", None, proxy, false, until)?;
        if let (301 | 302 | 303 | 307 | 308, Some(to)) = (r.code, &r.to) {
            u = u.join(to).map_err(|_| "the site points to an address that isn't valid".to_string())?;
            continue;
        }
        if r.code >= 400 {
            return Err(format!("the site answered {}", r.code));
        }
        return page(&u, &r);
    }
    Err("the site kept redirecting".into())
}

fn page(u: &Url, r: &Reply) -> Result<Value, String> {
    let body = r.body.as_bytes();
    let start = String::from_utf8_lossy(&body[..body.len().min(512)]).trim_start_matches('\u{feff}').trim_start().to_ascii_lowercase();
    let (mut text, title, links) = if r.kind.contains("html") || start.starts_with("<!doctype html") || start.starts_with("<html") {
        html(u, &decode(&r.kind, body))
    } else if r.kind.is_empty() || r.kind.starts_with("text/") || ["json", "xml", "javascript"].iter().any(|k| r.kind.contains(k)) {
        (decode(&r.kind, body).trim().to_string(), String::new(), Vec::new())
    } else {
        return Err(format!("it isn't a text page ({})", r.kind.split(';').next().unwrap_or("")));
    };
    if text.is_empty() {
        return Err("the page has no text without running its scripts".into());
    }
    let cut = r.cut || text.len() > MAX_TEXT;
    if text.len() > MAX_TEXT {
        let mut n = MAX_TEXT;
        while !text.is_char_boundary(n) {
            n -= 1;
        }
        text.truncate(n);
    }
    Ok(json!({"url": u.as_str(), "title": title, "text": text, "links": links, "cut": cut}))
}

/// Text in whatever character set the page says it's in; Windows knows them all.
fn decode(kind: &str, body: &[u8]) -> String {
    let named = |t: &str| {
        let at = t.find("charset=")? + 8;
        let n: String = t[at..].trim_start_matches(['"', '\'', ' ']).chars().take_while(|c| c.is_ascii_alphanumeric() || "-_".contains(*c)).collect();
        (!n.is_empty()).then_some(n)
    };
    let name = named(kind).or_else(|| named(&String::from_utf8_lossy(&body[..body.len().min(4096)]).to_ascii_lowercase())).unwrap_or_default();
    let code: u32 = match name.as_str() {
        "iso-8859-1" | "latin1" | "latin-1" | "us-ascii" | "ascii" | "windows-1252" | "cp1252" => 1252,
        "shift_jis" | "shift-jis" | "sjis" | "windows-31j" => 932,
        "gb2312" | "gbk" | "gb18030" => 54936,
        "euc-kr" | "ks_c_5601-1987" => 949,
        "big5" | "big5-hkscs" => 950,
        "euc-jp" => 20932,
        "koi8-r" => 20866,
        "koi8-u" => 21866,
        n => n.strip_prefix("windows-").or(n.strip_prefix("cp")).and_then(|n| n.parse().ok()).filter(|n| (1250..=1258).contains(n)).or_else(|| n.strip_prefix("iso-8859-").and_then(|n| n.parse::<u32>().ok()).filter(|n| (2..=15).contains(n)).map(|n| 28590 + n)).unwrap_or(0),
    };
    #[cfg(unix)]
    if let Some(e) = (code != 0).then(|| encoding_rs::Encoding::for_label(name.as_bytes())).flatten() {
        return e.decode(body).0.into_owned();
    }
    #[cfg(windows)]
    if code != 0 && !body.is_empty() {
        use windows_sys::Win32::Globalization::MultiByteToWideChar;
        let n = unsafe { MultiByteToWideChar(code, 0, body.as_ptr(), body.len() as i32, std::ptr::null_mut(), 0) };
        if n > 0 {
            let mut w = vec![0u16; n as usize];
            let n = unsafe { MultiByteToWideChar(code, 0, body.as_ptr(), body.len() as i32, w.as_mut_ptr(), n) };
            return String::from_utf16_lossy(&w[..n.max(0) as usize]);
        }
    }
    String::from_utf8_lossy(body).trim_start_matches('\u{feff}').to_string()
}

// ---- markup -------------------------------------------------------------------------------------------------------------

enum Tok<'a> {
    Open { name: String, attrs: &'a str, closed: bool },
    Close(String),
    Text(&'a str),
}

/// Markup cut into tags and text. It takes anything: what isn't a tag is text.
struct Tokens<'a> {
    rest: &'a str,
    /// inside a script, style, title or textarea: everything up to its end tag is text
    raw: Option<String>,
}

impl<'a> Tokens<'a> {
    fn new(t: &'a str) -> Self {
        Self { rest: t, raw: None }
    }

    fn text(&mut self, n: usize) -> Option<Tok<'a>> {
        let (t, rest) = self.rest.split_at(n);
        self.rest = rest;
        Some(Tok::Text(t))
    }
}

/// Where a tag's `>` is, past quoted values.
fn tag_end(t: &str) -> Option<usize> {
    let (mut quote, mut value) = (0u8, false);
    for (i, b) in t.bytes().enumerate() {
        match b {
            _ if quote != 0 => {
                if b == quote {
                    quote = 0;
                }
            }
            b'>' => return Some(i),
            b'=' => value = true,
            b'"' | b'\'' if value => {
                quote = b;
                value = false;
            }
            b if !b.is_ascii_whitespace() => value = false,
            _ => {}
        }
    }
    None
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Tok<'a>;

    fn next(&mut self) -> Option<Tok<'a>> {
        loop {
            if self.rest.is_empty() {
                return None;
            }
            if let Some(name) = self.raw.take() {
                let b = self.rest.as_bytes();
                let is_end = |i: usize| b[i..].starts_with(b"</") && b.get(i + 2..i + 2 + name.len()).is_some_and(|n| n.eq_ignore_ascii_case(name.as_bytes()));
                let end = memchr_lt(b, 0, is_end).unwrap_or(b.len());
                if end > 0 {
                    return self.text(end);
                }
            }
            let Some(at) = self.rest.find('<') else { return self.text(self.rest.len()) };
            if at > 0 {
                return self.text(at);
            }
            let t = self.rest;
            if let Some(c) = t.strip_prefix("<!--") {
                self.rest = c.find("-->").map(|i| &c[i + 3..]).unwrap_or("");
                continue;
            }
            let b = t.as_bytes();
            let (close, from) = if b.get(1) == Some(&b'/') { (true, 2) } else { (false, 1) };
            match b.get(from) {
                Some(c) if c.is_ascii_alphabetic() => {}
                Some(b'!' | b'?') if !close => {
                    self.rest = t.find('>').map(|i| &t[i + 1..]).unwrap_or("");
                    continue;
                }
                _ => return self.text(1),
            }
            let inner = &t[from..];
            let Some(end) = tag_end(inner) else {
                // (cut off in the middle of a tag)
                self.rest = "";
                return None;
            };
            self.rest = &inner[end + 1..];
            let inner = &inner[..end];
            let n = inner.find(|c: char| c.is_ascii_whitespace() || c == '/').unwrap_or(inner.len());
            let name = inner[..n].to_ascii_lowercase();
            if close {
                return Some(Tok::Close(name));
            }
            if matches!(name.as_str(), "script" | "style" | "title" | "textarea") {
                self.raw = Some(name.clone());
            }
            let attrs = &inner[n..];
            return Some(Tok::Open { name, attrs, closed: attrs.ends_with('/') });
        }
    }
}

/// The first `<` from `from` on that `is` says yes to.
fn memchr_lt(b: &[u8], from: usize, is: impl Fn(usize) -> bool) -> Option<usize> {
    (from..b.len()).find(|&i| b[i] == b'<' && is(i))
}

fn attr(attrs: &str, want: &str) -> Option<String> {
    let mut t = attrs;
    loop {
        t = t.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
        if t.is_empty() {
            return None;
        }
        let n = t.find(|c: char| c.is_ascii_whitespace() || c == '=' || c == '/').unwrap_or(t.len()).max(1);
        // (a stray character that isn't one byte long)
        let n = (n..=t.len()).find(|n| t.is_char_boundary(*n)).unwrap_or(t.len());
        let name = &t[..n];
        t = t[n..].trim_start();
        let mut value = "";
        if let Some(v) = t.strip_prefix('=') {
            let v = v.trim_start();
            let q = v.chars().next().filter(|c| matches!(c, '"' | '\''));
            (value, t) = match q {
                Some(q) => v[1..].split_once(q).unwrap_or((&v[1..], "")),
                None => v.split_at(v.find(|c: char| c.is_ascii_whitespace()).unwrap_or(v.len())),
            };
        }
        if name.eq_ignore_ascii_case(want) {
            return Some(unescape(value));
        }
    }
}

const NAMED: [(&str, &str); 56] = [
    ("amp", "&"), ("lt", "<"), ("gt", ">"), ("quot", "\""), ("apos", "'"), ("nbsp", "\u{a0}"), ("copy", "©"), ("reg", "®"), ("trade", "™"), ("hellip", "…"), ("mdash", "—"), ("ndash", "–"),
    ("lsquo", "‘"), ("rsquo", "’"), ("sbquo", "‚"), ("ldquo", "“"), ("rdquo", "”"), ("bdquo", "„"), ("laquo", "«"), ("raquo", "»"), ("bull", "•"), ("middot", "·"), ("deg", "°"), ("plusmn", "±"),
    ("times", "×"), ("divide", "÷"), ("minus", "−"), ("frac12", "½"), ("frac14", "¼"), ("euro", "€"), ("pound", "£"), ("yen", "¥"), ("cent", "¢"), ("sect", "§"), ("para", "¶"), ("shy", ""),
    ("ensp", " "), ("emsp", " "), ("thinsp", " "), ("zwnj", "\u{200c}"), ("zwj", "\u{200d}"), ("larr", "←"), ("rarr", "→"), ("uarr", "↑"), ("darr", "↓"), ("le", "≤"), ("ge", "≥"), ("ne", "≠"),
    ("szlig", "ß"), ("aelig", "æ"), ("oslash", "ø"), ("aring", "å"), ("ntilde", "ñ"), ("ccedil", "ç"), ("sup2", "²"), ("infin", "∞"),
];

fn entity(name: &str) -> Option<String> {
    if let Some(n) = name.strip_prefix('#') {
        let c = if let Some(h) = n.strip_prefix(['x', 'X']) { u32::from_str_radix(h, 16).ok()? } else { n.parse().ok()? };
        return Some(char::from_u32(c).filter(|c| *c != '\0').unwrap_or('\u{fffd}').to_string());
    }
    if let Some((_, t)) = NAMED.iter().find(|(n, _)| *n == name) {
        return Some(t.to_string());
    }
    // letters with an accent: the letter, and the mark that goes on it
    let mark = [("acute", '\u{301}'), ("grave", '\u{300}'), ("circ", '\u{302}'), ("uml", '\u{308}'), ("tilde", '\u{303}'), ("caron", '\u{30c}'), ("cedil", '\u{327}')];
    let (base, m) = mark.iter().find_map(|(e, m)| Some((name.strip_suffix(e)?, *m)))?;
    (base.len() == 1 && base.as_bytes()[0].is_ascii_alphabetic()).then(|| accented(base.chars().next().unwrap(), m))
}

/// The one-character form where there is one, else the letter followed by its mark.
fn accented(c: char, mark: char) -> String {
    const PLAIN: &str = "AEIOUYaeiouyNnOoAa";
    let row = match mark {
        '\u{301}' => "ÁÉÍÓÚÝáéíóúý",
        '\u{300}' => "ÀÈÌÒÙ\0àèìòù\0",
        '\u{302}' => "ÂÊÎÔÛ\0âêîôû\0",
        '\u{308}' => "ÄËÏÖÜŸäëïöüÿ",
        '\u{303}' => "\0\0\0\0\0\0\0\0\0\0\0\0ÑñÕõÃã",
        _ => "",
    };
    PLAIN.chars().zip(row.chars()).find(|(p, r)| *p == c && *r != '\0').map(|(_, r)| r.to_string()).unwrap_or_else(|| format!("{c}{mark}"))
}

fn unescape(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let mut rest = t;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        let n = rest.bytes().take(12).take_while(|b| b.is_ascii_alphanumeric() || *b == b'#').count();
        match entity(&rest[..n]).filter(|_| rest.as_bytes().get(n) == Some(&b';')) {
            Some(c) => {
                out.push_str(&c);
                rest = &rest[n + 1..];
            }
            None => out.push('&'),
        }
    }
    out.push_str(rest);
    out
}

/// A piece of markup as one line of text.
fn text_of(markup: &str) -> String {
    let mut t = String::new();
    for k in Tokens::new(markup) {
        if let Tok::Text(x) = k {
            t.push_str(&unescape(x));
        }
    }
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

const SKIP: [&str; 11] = ["script", "style", "noscript", "template", "svg", "canvas", "iframe", "object", "select", "button", "dialog"];
const EDGES: [&str; 5] = ["nav", "footer", "aside", "form", "header"];
const BLOCK: [&str; 35] = [
    "p", "div", "section", "article", "main", "ul", "ol", "table", "tr", "blockquote", "pre", "figure", "figcaption", "dl", "dt", "dd", "br", "hr", "h1", "h2", "h3", "h4", "h5", "h6", "li", "header", "footer", "nav", "aside", "form",
    "details", "summary", "address", "fieldset", "title",
];
const VOID: [&str; 13] = ["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr"];

/// Marks around a link's words, until the menus are out.
const LINK: char = '\u{1}';
const LINK_END: char = '\u{2}';

struct Piece {
    text: String,
    /// inside main or article
    core: bool,
    /// inside a menu, header or footer
    edge: bool,
}

struct Reader<'a> {
    base: &'a Url,
    stack: Vec<String>,
    out: Vec<Piece>,
    links: Vec<(String, String)>,
    href: Option<(String, String)>,
}

impl Reader<'_> {
    fn inside(&self, names: &[&str]) -> bool {
        self.stack.iter().any(|t| names.contains(&t.as_str()))
    }

    fn put(&mut self, text: &str) {
        // (an article's own header holds its heading, so there it counts)
        let main = self.inside(&["main", "article"]);
        let edge = self.inside(if main { &EDGES[..4] } else { &EDGES });
        self.out.push(Piece { text: text.into(), core: main && !edge, edge });
    }

    fn open(&mut self, name: &str, attrs: &str) {
        if !VOID.contains(&name) {
            self.stack.push(name.to_string());
        }
        if self.stack.len() > 400 {
            self.stack.remove(0);
        }
        if self.inside(&SKIP) {
            return;
        }
        if BLOCK.contains(&name) {
            self.put("\n");
        }
        match name {
            "li" => self.put("- "),
            "td" | "th" => self.put(" | "),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => self.put(&format!("\n{} ", "#".repeat((name.as_bytes()[1] - b'0') as usize))),
            "a" => {
                self.href = attr(attrs, "href").map(|h| (h, String::new()));
                self.put(&LINK.to_string());
            }
            _ => {}
        }
    }

    fn close(&mut self, name: &str) {
        let skipped = self.inside(&SKIP);
        if name == "a" && !skipped {
            if let Some((href, words)) = self.href.take() {
                let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
                if let Ok(mut u) = self.base.join(href.trim()) {
                    u.set_fragment(None);
                    if matches!(u.scheme(), "http" | "https") && words.chars().count() > 2 && !self.inside(&EDGES) {
                        self.links.push((words.chars().take(120).collect(), u.to_string()));
                    }
                }
            }
            self.put(&LINK_END.to_string());
        }
        if let Some(i) = self.stack.iter().rposition(|t| t == name) {
            self.stack.truncate(i);
        }
        if BLOCK.contains(&name) && !skipped {
            self.put("\n");
        }
    }

    fn text(&mut self, raw: &str) {
        if self.inside(&SKIP) {
            return;
        }
        let t: String = unescape(raw).chars().filter(|c| !matches!(*c, LINK | LINK_END)).collect();
        if let Some((_, w)) = &mut self.href {
            w.push_str(&t);
        }
        if self.inside(&["pre"]) {
            self.put(&t);
            return;
        }
        let mut s = String::with_capacity(t.len());
        for c in t.chars() {
            if !c.is_whitespace() {
                s.push(c);
            } else if !s.ends_with(' ') {
                s.push(' ');
            }
        }
        self.put(&s);
    }
}

fn html(base: &Url, page: &str) -> (String, String, Vec<[String; 2]>) {
    let mut r = Reader { base, stack: Vec::new(), out: Vec::new(), links: Vec::new(), href: None };
    let (mut title, mut in_title) = (String::new(), false);
    for t in Tokens::new(page) {
        match t {
            Tok::Open { name, .. } if name == "title" => in_title = !r.inside(&["svg"]),
            Tok::Close(name) if name == "title" => in_title = false,
            Tok::Text(t) if in_title => {
                if title.is_empty() {
                    title = unescape(t);
                }
            }
            Tok::Open { name, attrs, closed } => {
                r.open(&name, attrs);
                if closed && !VOID.contains(&name.as_str()) {
                    r.close(&name);
                }
            }
            Tok::Close(name) => r.close(&name),
            Tok::Text(t) => r.text(t),
        }
    }
    // the article alone when the page marks it, else everything but menus and footers, else all of it
    let picks: [fn(&Piece) -> bool; 3] = [|p| p.core, |p| !p.edge, |_| true];
    let mut text = String::new();
    for pick in picks {
        text = tidy(&r.out.iter().filter(|p| pick(p)).map(|p| p.text.as_str()).collect::<String>());
        if text.chars().count() > 400 {
            break;
        }
    }
    let mut links: Vec<[String; 2]> = Vec::new();
    for (words, u) in r.links {
        if links.len() >= MAX_LINKS {
            break;
        }
        if u != base.as_str() && links.iter().all(|k| k[1] != u) {
            links.push([words, u]);
        }
    }
    (text, title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect(), links)
}

/// A list item that is only a short link, as in a menu.
fn menu_item(l: &str) -> bool {
    let inner = l.strip_prefix('-').map(|l| l.strip_prefix(' ').unwrap_or(l)).and_then(|l| l.strip_prefix(LINK)).and_then(|l| l.trim_end().strip_suffix(LINK_END));
    inner.is_some_and(|t| t.chars().count() <= 40 && !t.contains([LINK, LINK_END]))
}

/// Lines without the blanks between list items, and without menus: long runs of short items that are only links.
fn tidy(text: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for l in text.split('\n') {
        let l = l.split([' ', '\t', '\r', '\u{a0}']).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
        if !l.is_empty() && l.chars().all(|c| "-|# ".contains(c) || matches!(c, LINK | LINK_END)) {
            continue;
        }
        if !l.is_empty() || lines.last().is_some_and(|p| !p.is_empty()) {
            lines.push(l);
        }
    }
    let item = |i: usize| lines.get(i).is_some_and(|l| l.starts_with("- "));
    let lines: Vec<&String> = lines.iter().enumerate().filter(|(i, l)| !(l.is_empty() && *i > 0 && item(i - 1) && item(i + 1))).map(|(_, l)| l).collect();
    let (mut out, mut i): (Vec<&String>, usize) = (Vec::new(), 0);
    while i < lines.len() {
        let run = lines[i..].iter().take_while(|l| menu_item(l)).count();
        if run < 8 {
            out.extend(&lines[i..i + run.max(1)]);
        }
        i += run.max(1);
    }
    let text = out.iter().map(|l| l.as_str()).collect::<Vec<_>>().join("\n");
    text.replace([LINK, LINK_END], "").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn home_addresses_stay_closed() {
        for a in ["http://127.0.0.1/", "http://2130706433/", "http://0x7f.1/", "http://10.1.2.3/", "http://192.168.1.1/", "http://169.254.169.254/", "http://100.100.1.1/", "http://[::1]/", "http://[::ffff:10.0.0.1]/", "http://[fd00::1]/", "http://[fe80::1]/", "http://[64:ff9b::7f00:1]/", "http://[2002:7f00:1::]/", "http://router/", "http://nas.local/", "http://my-pc.example.ts.net/", "http://host.docker.internal/", "http://localhost./"] {
            assert_eq!(check(&u(a)).unwrap_err(), PRIVATE, "{a}");
        }
        for a in ["file:///etc/passwd", "ftp://example.com/", "https://me:pw@example.com/", "http://example.com:22/"] {
            assert!(check(&u(a)).is_err(), "{a}");
        }
        for a in ["https://example.com/", "http://93.184.216.34/", "http://[2606:4700::1111]/", "https://example.com:8443/x"] {
            assert!(check(&u(a)).is_ok(), "{a}");
        }
        // a name that turns out to be this PC is refused too, after it's looked up
        assert_eq!(connect("localhost", 80, "", false, Instant::now() + TIMEOUT).err().unwrap(), PRIVATE);
    }

    #[test]
    fn pages_become_text() {
        let filler = "Words of the article. ".repeat(25);
        let menu = (0..9).map(|i| format!("<li><a href=/m{i}>Menu {i}</a></li>")).collect::<String>();
        let page = format!(
            "<!DOCTYPE html><html><head><title>A &amp; B\n page</title><style>p > a {{}}</style></head><body><nav><a href='/nav'>Navigation</a></nav><ul>{menu}</ul>\
             <article><header><h1>Caf&eacute; &#8212; <i>news</i></h1></header><!-- <p>hidden</p> --><p title=\"a > b\">{filler}</p><ul><li>one</li>\n\n<li>two</li></ul>\
             <pre>x = 1\ny = 2</pre><script>if (a < b) {{ document.write('<p>no</p>') }}</script><p>See <a href=\"../next#top\">the next page</a> 1 < 2</p></article><footer>Footer</footer>"
        );
        let (text, title, links) = html(&u("https://a.example/x/y"), &page);
        assert_eq!(title, "A & B page");
        assert!(text.starts_with("# Café — news"), "{text}");
        assert!(text.contains("- one\n- two") && text.contains("x = 1\ny = 2") && text.contains("See the next page 1 < 2"), "{text}");
        for no in ["hidden", "document", "Navigation", "Footer", "Menu", "\u{1}"] {
            assert!(!text.contains(no), "{no}: {text}");
        }
        assert!(links.contains(&["the next page".to_string(), "https://a.example/next".to_string()]));
        // broken markup never stops it
        for bad in ["<", "<a", "<a href=", "<a href='x", "</", "&", "&#", "&#x110000;", "<!--", "<p é=é>é", "<title>", "<script>x", "<é>"] {
            html(&u("https://a.example/"), bad);
        }
    }

    #[test]
    fn character_sets() {
        assert_eq!(decode("text/html; charset=iso-8859-1", b"caf\xe9"), "café");
        assert_eq!(decode("text/html", b"<meta charset=\"shift_jis\">\x93\xfa\x96\x7b"), "<meta charset=\"shift_jis\">日本");
        assert_eq!(decode("text/html", "café".as_bytes()), "café");
    }

    #[test]
    fn duckduckgo_results() {
        let page = r#"<div class="result result--ad"><a rel="nofollow" class="result__a" href="https://duckduckgo.com/y.js?ad_domain=x.example">Ad</a><a class="result__snippet">Buy</a></div>
            <div class="result"><h2><a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fa.example%2Fx%3Fy%3D1%26z%3D2&amp;rut=ab">First &amp; <b>best</b></a></h2>
            <a class="result__snippet" href="//duckduckgo.com/l/?uddg=x"><b>History</b> of it</a></div>
            <div><a class="result__a" href="https://b.example/">Second</a></div>"#;
        let r = results(page);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0], json!({"url": "https://a.example/x?y=1&z=2", "title": "First & best", "content": "History of it"}));
        assert_eq!(r[1]["url"], "https://b.example/");
    }

    #[test]
    fn own_addresses() {
        let a = |t: &str| own_address(t).map(|u| u.to_string());
        assert_eq!(a("192.168.1.5:8080").unwrap(), "http://192.168.1.5:8080/");
        assert_eq!(a(" searx.example.org ").unwrap(), "https://searx.example.org/");
        assert_eq!(a("http://nas/searxng/search?q=x").unwrap(), "http://nas/searxng/");
        assert!(a("").is_err() && a("ftp://x").is_err() && a("http://").is_err());
        assert_eq!((service("tvly-abc"), service("BSAabc"), service("01234567-89ab-cdef-0123-456789abcdef")), ("Tavily", "Brave Search", "Exa"));
    }

    #[test]
    fn exa_answers() {
        let text = "Title: First: a page\nURL: https://a.example/x\nPublished: 2026-02-08T18:17:40.000Z\nAuthor: N/A\nHighlights:\nSome <sup>[1]</sup> words\n---\nmore\n\n---\n\nTitle: Second\nURL: https://b.example/\nPublished: N/A\nAuthor: N/A\nHighlights:\nB";
        let body = format!("event: message\ndata: {}\n\n", json!({"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": text}]}}));
        let v = exa_results(&body).unwrap();
        assert_eq!(v["results"].as_array().unwrap().len(), 2);
        assert_eq!(v["results"][0], json!({"url": "https://a.example/x", "title": "First: a page", "content": "Some [1] words --- more", "publishedDate": "2026-02-08T18:17:40.000Z"}));
        assert!(v["results"][1]["publishedDate"].is_null());
        assert!(exa_results("data: {\"error\":{\"code\":1}}").is_err() && exa_results("<html>").is_err());
    }

    /// One reply from a server on this PC, and what it was sent.
    fn serve(reply: &'static [u8]) -> (u16, std::thread::JoinHandle<Vec<u8>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        (port, std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut got = Vec::new();
            let mut b = [0u8; 1];
            while !got.ends_with(b"\r\n\r\n") && s.read(&mut b).unwrap_or(0) == 1 {
                got.push(b[0]);
            }
            s.write_all(reply).unwrap();
            got
        }))
    }

    #[test]
    fn replies() {
        let ask = |reply: &'static [u8]| {
            let (port, t) = serve(reply);
            let r = own_searxng(&u(&format!("http://127.0.0.1:{port}/")), "search", &[("q", "a b&c")], "socks5h://203.0.113.1:1", Duration::from_secs(5));
            let sent = String::from_utf8(t.join().unwrap()).unwrap();
            assert!(sent.starts_with("GET /search?q=a+b%26c HTTP/1.1\r\n"), "{sent}");
            r
        };
        let r = ask(b"HTTP/1.1 103 Early Hints\r\nLink: x\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"a\":\r\n2;x=y\r\n1}\r\n0\r\n\r\n").unwrap();
        assert_eq!((r.code, r.json().unwrap()), (200, json!({"a": 1})));
        assert_eq!(ask(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}extra").unwrap().body.as_bytes(), b"{}");
        assert_eq!(ask(b"HTTP/1.0 200 OK\r\n\r\n[]").unwrap().json().unwrap(), json!([]));
        assert!(ask(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{}").is_err());
        assert!(ask(b"nonsense\r\n\r\n").is_err());
    }

    #[test]
    fn through_a_proxy() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0u8; 4];
            s.read_exact(&mut b).unwrap();
            s.write_all(&[5, 2]).unwrap();
            let mut login = [0u8; 8];
            s.read_exact(&mut login).unwrap();
            s.write_all(&[1, 0]).unwrap();
            let mut to = [0u8; 5 + 11 + 2];
            s.read_exact(&mut to).unwrap();
            s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
            let mut head = [0u8; 14];
            s.read_exact(&mut head).unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\n\r\nhello").unwrap();
            (login, to, head)
        });
        // Docker's name for this PC is this PC; the site's name is left to the proxy
        let v = read("http://example.com/x", &format!("socks5h://me:p%40w@host.docker.internal:{port}")).unwrap();
        assert_eq!(v["text"], "hello");
        let (login, to, head) = t.join().unwrap();
        assert_eq!(&login, b"\x01\x02me\x03p@w");
        assert_eq!(&to[4..16], b"\x0bexample.com");
        assert_eq!(&head, b"GET /x HTTP/1.");
        // a proxy that isn't there is an error, never a way around it
        assert_eq!(read("http://example.com/", "socks5h://127.0.0.1:1").unwrap_err(), "the proxy didn't answer");
    }

    /// Needs the internet: `cargo test live_web -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_web() {
        for r in [exa("lighthouse history", "", 5, ""), duckduckgo("lighthouse history", "")] {
            // (DuckDuckGo stops answering an address that asked a lot; the rest still counts)
            if r.as_ref().is_err_and(|e| e.contains("a person is searching")) {
                println!("DuckDuckGo wants a check");
                continue;
            }
            let v = r.unwrap();
            println!("{} results, first: {}", v["results"].as_array().unwrap().len(), v["results"][0]);
            assert!(v["results"].as_array().unwrap().len() > 3);
        }
        for url in ["https://example.com", "https://doc.rust-lang.org/std/io/trait.BufRead.html", "https://en.wikipedia.org/wiki/Lighthouse", "http://github.com/rust-lang/rust"] {
            let v = read(url, "").unwrap();
            let t = v["text"].as_str().unwrap();
            println!("\n== {url}: {} ({} bytes, {} links)\n{}", v["title"], t.len(), v["links"].as_array().unwrap().len(), t.chars().take(300).collect::<String>());
            assert!(t.len() > 100);
        }
        for url in ["https://expired.badssl.com/", "https://wrong.host.badssl.com/", "https://self-signed.badssl.com/"] {
            assert_eq!(read(url, "").unwrap_err(), "the site's security certificate isn't valid", "{url}");
        }
        assert!(with_key("lighthouse", "not-a-key", 5, "").unwrap_err().contains("didn't accept"));
        assert!(with_key("lighthouse", "tvly-not-a-key", 5, "").unwrap_err().contains("didn't accept"));
    }
}
