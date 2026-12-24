//! Private web search: SearXNG (a metasearch engine) in Docker, on 127.0.0.1 only, started when a chat turns
//! search on and stopped when no chat needs it. The app itself still talks only to this PC: SearXNG is what
//! goes out, and it goes out the route you pick ([`Route`]): directly, through Tor, through your own WireGuard
//! VPN (gluetun, which blocks everything if the tunnel drops), or through a proxy.
//!
//! Search engines see the query and the address it came from (yours, a Tor exit's, your VPN's); they get no
//! cookies, no account and no browser fingerprint. Docker keeps no logs of it (logging is off for these
//! containers). Only the query text leaves: never the chat.
//!
//! The model can also read a page it found ([`read_page`]). `reader.py` fetches it inside the SearXNG container, so
//! it leaves by the same route, and the page's own markup is taken apart there, not on this PC. The site sees the
//! route's address, as with a search engine.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

use crate::secure::{SecureBuf, SecureText};
use crate::session::Link;
use crate::settings::{Route, Settings, app_dir};

pub const PROJECT: &str = "qwenchat-search";
const NO_WINDOW: u32 = 0x0800_0000;
/// Results handed to the model per search.
pub const RESULTS: usize = 5;

pub fn stack_dir() -> PathBuf {
    app_dir().join("search")
}

// ---- searching ------------------------------------------------------------------------------------------------

/// Percent-encode a query for the URL.
fn encode(q: &str) -> String {
    let mut out = String::with_capacity(q.len() * 3);
    for b in q.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// GET from SearXNG on 127.0.0.1 (the reply is read into locked memory).
fn get(port: u16, path: &str, timeout: Duration) -> Result<(u16, SecureBuf), String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(800)).map_err(|_| "The search engine isn't running.".to_string())?;
    let _ = s.set_read_timeout(Some(timeout));
    let head = format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nUser-Agent: QwkChat\r\n\r\n");
    s.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
    let mut buf = SecureBuf::with_capacity(64 * 1024);
    loop {
        let spare = buf.spare(16 * 1024);
        match s.read(spare) {
            Ok(0) => break,
            Ok(n) => buf.advance(n),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Err("The search took too long.".into()),
            Err(e) => return Err(e.to_string()),
        }
        if buf.len() > 8 << 20 {
            return Err("The search reply was too big.".into());
        }
    }
    let bytes = buf.as_bytes();
    let end = bytes.windows(4).position(|w| w == b"\r\n\r\n").ok_or("The search engine sent a broken reply.")?;
    let code = std::str::from_utf8(&bytes[..end]).ok().and_then(|h| h.split_whitespace().nth(1)).and_then(|c| c.parse().ok()).unwrap_or(0);
    let mut body = SecureBuf::with_capacity(bytes.len() - end);
    body.extend(&bytes[end + 4..]);
    Ok((code, body))
}

pub fn healthy(port: u16) -> bool {
    matches!(get(port, "/healthz", Duration::from_secs(2)), Ok((200, _)))
}

/// What a search found: the text the model gets, and the links the chat shows.
pub struct Found {
    pub text: SecureText,
    pub links: Vec<Link>,
}

pub fn search(port: u16, query: &str) -> Result<Found, String> {
    let query = query.trim();
    if query.is_empty() {
        return Err("The search was empty.".into());
    }
    // Right after the stack starts (more so through Tor or a VPN) SearXNG may not answer yet, or every engine
    // fails at once: try again a few times rather than tell the model there's nothing.
    let path = format!("/search?q={}&format=json", encode(query));
    let mut last = Err("The search engine isn't running.".to_string());
    for attempt in 0..5 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(2500));
        }
        let (code, body) = match get(port, &path, Duration::from_secs(30)) {
            Ok(r) => r,
            Err(e) => {
                last = Err(e);
                continue;
            }
        };
        if code != 200 {
            last = Err(format!("The search engine answered HTTP {code}{}.", if code == 403 { " (its JSON output is off)" } else { "" }));
            if code == 403 {
                break;
            }
            continue;
        }
        let v: Value = serde_json::from_slice(body.as_bytes()).map_err(|_| "The search engine sent something that isn't JSON.".to_string())?;
        let f = found(query, &v);
        let engines_failed = v["unresponsive_engines"].as_array().is_some_and(|a| !a.is_empty());
        if !f.links.is_empty() || !engines_failed {
            return Ok(f);
        }
        last = Ok(f);
    }
    last
}

fn clip(s: &str, n: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > n { format!("{}…", s.chars().take(n).collect::<String>()) } else { s }
}

fn found(query: &str, v: &Value) -> Found {
    let mut text = SecureText::new();
    let mut links = Vec::new();
    for a in v["answers"].as_array().into_iter().flatten().take(2) {
        let answer = a.as_str().or(a["answer"].as_str()).unwrap_or("");
        if !answer.is_empty() {
            text.push_str(&format!("Instant answer: {}\n\n", clip(answer, 400)));
        }
    }
    let results = v["results"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    for (i, r) in results.iter().filter(|r| r["url"].as_str().is_some_and(|u| u.starts_with("http"))).take(RESULTS).enumerate() {
        let title = clip(r["title"].as_str().unwrap_or("(no title)"), 160);
        let url = r["url"].as_str().unwrap_or("").to_string();
        let snippet = clip(r["content"].as_str().unwrap_or(""), 500);
        let date = r["publishedDate"].as_str().map(|d| format!(" ({})", d.get(..10).unwrap_or(d))).unwrap_or_default();
        text.push_str(&format!("[{}] {title}{date}\n{url}\n{snippet}\n\n", i + 1));
        links.push(Link { title, url });
    }
    if links.is_empty() && text.is_empty() {
        let dead: Vec<&str> = v["unresponsive_engines"].as_array().into_iter().flatten().filter_map(|e| e[0].as_str()).collect();
        if dead.is_empty() {
            text.push_str(&format!("No results for \"{query}\"."));
        } else {
            text.push_str(&format!("No results for \"{query}\": the search engines didn't answer ({}). The search may work again in a moment.", dead.join(", ")));
        }
    }
    Found { text, links }
}

// ---- reading a page -------------------------------------------------------------------------------------------

const READER: &str = include_str!("reader.py");
const READER_AT: &str = "/usr/local/qwenchat/reader.py";

/// What a page says: part `part` of its text, for the model, and the page as a link for the chat.
pub fn read_page(s: &Settings, url: &str, part: usize) -> Result<Found, String> {
    let url = url.trim();
    let url = if url.contains("://") { url.to_string() } else { format!("https://{url}") };
    let proxy = match s.route {
        Route::Tor => "socks5h://tor:9050",
        Route::Proxy => s.proxy.trim(),
        _ => "",
    };
    // the link goes in through stdin: a command line can be read by other programs
    let mut run = Command::new("docker")
        .args(["exec", "-i", "--user", "65534", &format!("{PROJECT}-searxng-1"), "sh", "-c"])
        .arg(format!("p=/usr/local/searxng/.venv/bin/python3; [ -x $p ] || p=python3; exec $p -I {READER_AT}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(NO_WINDOW)
        .spawn()
        .map_err(|_| "Docker isn't installed (or isn't on PATH).".to_string())?;
    if let Some(mut i) = run.stdin.take() {
        let _ = i.write_all(json!({"url": url, "proxy": proxy}).to_string().as_bytes());
    }
    let mut buf = SecureBuf::with_capacity(64 * 1024);
    if let Some(mut o) = run.stdout.take() {
        // (the reader gives up by itself after 25 seconds, and its text is limited)
        loop {
            let spare = buf.spare(16 * 1024);
            match o.read(spare) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.advance(n),
            }
            if buf.len() > 4 << 20 {
                let _ = run.kill();
                break;
            }
        }
    }
    let _ = run.wait();
    let v: Value = serde_json::from_slice(buf.as_bytes()).map_err(|_| "private search isn't running (turn Search off and on again)".to_string())?;
    if let Some(e) = v["error"].as_str() {
        return Err(e.to_string());
    }
    Ok(page(&v, part))
}

fn page(v: &Value, part: usize) -> Found {
    let url = v["url"].as_str().unwrap_or("").to_string();
    let title = clip(v["title"].as_str().filter(|t| !t.is_empty()).unwrap_or(&url), 160);
    let (body, parts) = crate::tools::part_of(v["text"].as_str().unwrap_or(""), part);
    let k = part.clamp(1, parts);
    let mut text = SecureText::new();
    text.push_str(&format!("{title}\n{url}\n"));
    if parts > 1 {
        text.push_str(&format!("(part {k} of {parts}{})\n", if k < parts { ": ask for the next one if you need it" } else { "" }));
    }
    text.push_str("\n");
    text.push_str(body);
    let links: Vec<String> = v["links"].as_array().into_iter().flatten().take(25).filter_map(|l| Some(format!("- {}: {}", l[0].as_str()?, l[1].as_str().filter(|u| u.len() < 300)?))).collect();
    if k == 1 && !links.is_empty() {
        text.push_str(&format!("\n\nLinks on the page:\n{}", links.join("\n")));
    }
    Found { text, links: vec![Link { title, url }] }
}

// ---- the Docker stack -----------------------------------------------------------------------------------------

fn docker(args: &[&str], timeout_note: &str) -> Result<String, String> {
    let out = Command::new("docker")
        .args(args)
        .current_dir(stack_dir())
        .stdin(Stdio::null())
        .creation_flags(NO_WINDOW)
        .output()
        .map_err(|_| "Docker isn't installed (or isn't on PATH).".to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let last = err.lines().filter(|l| !l.trim().is_empty()).last().unwrap_or(timeout_note).trim().to_string();
        Err(last)
    }
}

pub fn docker_running() -> Result<(), String> {
    let _ = std::fs::create_dir_all(stack_dir());
    docker(&["info", "--format", "{{.ServerVersion}}"], "").map(|_| ()).map_err(|_| "Docker Desktop isn't running. Start it, then turn search on again.".to_string())
}

fn secret() -> String {
    let path = stack_dir().join("secret");
    if let Ok(s) = std::fs::read_to_string(&path) {
        if s.trim().len() >= 32 {
            return s.trim().to_string();
        }
    }
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("random");
    let s: String = b.iter().map(|x| format!("{x:02x}")).collect();
    let _ = std::fs::write(&path, &s);
    s
}

/// Check a route's own setting before anything starts.
pub fn check_route(s: &Settings) -> Result<(), String> {
    match s.route {
        Route::Proxy => {
            let p = s.proxy.trim();
            let ok = ["socks5h://", "socks5://", "http://", "https://"].iter().any(|scheme| p.starts_with(scheme) && p.len() > scheme.len());
            if ok { Ok(()) } else { Err("Give the proxy as socks5h://host:port (or http://host:port). A proxy on this PC is host.docker.internal.".into()) }
        }
        Route::Vpn => {
            let p = PathBuf::from(s.wireguard.trim());
            if s.wireguard.trim().is_empty() || !p.is_file() {
                Err("Pick your VPN's WireGuard .conf file (from your VPN provider's site) for the My VPN route.".into())
            } else {
                Ok(())
            }
        }
        _ => Ok(()),
    }
}

/// SearXNG's settings for a route (JSON, which YAML reads as is).
fn searxng_settings(s: &Settings, secret: &str) -> Value {
    let mut outgoing = json!({"request_timeout": 6.0, "max_request_timeout": 15.0, "enable_http2": true});
    match s.route {
        Route::Tor => {
            outgoing["proxies"] = json!({"all://": ["socks5h://tor:9050"]});
            outgoing["using_tor_proxy"] = json!(true);
            outgoing["extra_proxy_timeout"] = json!(10);
            outgoing["request_timeout"] = json!(10.0);
            outgoing["max_request_timeout"] = json!(25.0);
        }
        Route::Proxy => {
            outgoing["proxies"] = json!({"all://": [s.proxy.trim()]});
            outgoing["extra_proxy_timeout"] = json!(5);
        }
        Route::Direct | Route::Vpn => {}
    }
    json!({
        "use_default_settings": true,
        "general": {"instance_name": "QwkChat search", "enable_metrics": false, "debug": false},
        "server": {"secret_key": secret, "limiter": false, "public_instance": false, "image_proxy": false, "method": "GET"},
        "search": {"safe_search": 0, "autocomplete": "", "formats": ["html", "json"]},
        "outgoing": outgoing,
    })
}

/// The compose file for a route (JSON, which compose reads as YAML).
fn compose(s: &Settings) -> Value {
    let quiet = json!({"driver": "none"});
    let publish = json!([format!("127.0.0.1:{}:8080", s.search_port)]);
    let mut searxng = json!({
        "image": "docker.io/searxng/searxng:latest",
        "restart": "no",
        "volumes": ["./settings.yml:/etc/searxng/settings.yml:ro", format!("./reader.py:{READER_AT}:ro")],
        "environment": ["SEARXNG_BASE_URL=http://127.0.0.1:{}/".replace("{}", &s.search_port.to_string())],
        "cap_drop": ["ALL"],
        "cap_add": ["CHOWN", "SETGID", "SETUID"],
        "logging": quiet,
    });
    let mut services = serde_json::Map::new();
    match s.route {
        Route::Vpn => {
            // SearXNG shares the VPN container's network: no tunnel, no internet (gluetun's own kill switch)
            let conf = s.wireguard.trim().replace('\\', "/");
            services.insert("vpn".into(), json!({
                "image": "docker.io/qmcgaw/gluetun:v3",
                "restart": "no",
                "cap_add": ["NET_ADMIN"],
                "devices": ["/dev/net/tun:/dev/net/tun"],
                "environment": ["VPN_SERVICE_PROVIDER=custom", "VPN_TYPE=wireguard", "HTTP_CONTROL_SERVER_LOG=off"],
                "volumes": [format!("{conf}:/gluetun/wireguard/wg0.conf:ro")],
                "ports": publish,
                "logging": quiet,
            }));
            searxng["network_mode"] = json!("service:vpn");
            // gluetun's own healthcheck turns healthy once the tunnel works; `up` waits for it
            searxng["depends_on"] = json!({"vpn": {"condition": "service_healthy"}});
        }
        Route::Tor => {
            services.insert("tor".into(), json!({
                "build": "./tor",
                "image": "qwenchat-tor:local",
                "restart": "no",
                "logging": quiet,
                // healthy once Tor has built its circuits (its notices go to a file inside the container only)
                "healthcheck": {"test": ["CMD-SHELL", "grep -q 'Bootstrapped 100%' /tmp/notices.log"], "interval": "2s", "timeout": "2s", "retries": 75, "start_period": "5s"},
            }));
            searxng["ports"] = publish;
            searxng["depends_on"] = json!({"tor": {"condition": "service_healthy"}});
        }
        Route::Direct | Route::Proxy => {
            searxng["ports"] = publish;
        }
    }
    services.insert("searxng".into(), searxng);
    json!({"name": PROJECT, "services": services})
}

/// The log is cleared at every start, so the healthcheck sees this start's "Bootstrapped 100%", not a past one.
const TOR_DOCKERFILE: &str = "FROM docker.io/library/alpine:3.22\nRUN apk add --no-cache tor\nCOPY torrc /etc/tor/torrc\nUSER tor\nCMD [\"sh\", \"-c\", \"rm -f /tmp/notices.log; exec tor -f /etc/tor/torrc\"]\n";
/// Tor answers SOCKS only inside the stack's own Docker network; nothing is published on the PC.
const TORRC: &str = "SocksPort 0.0.0.0:9050\nSocksPolicy accept 172.16.0.0/12\nSocksPolicy accept 10.0.0.0/8\nSocksPolicy accept 192.168.0.0/16\nSocksPolicy reject *\nDataDirectory /var/lib/tor\nAvoidDiskWrites 1\nLog notice file /tmp/notices.log\n";

fn write_stack(s: &Settings) -> Result<(), String> {
    let dir = stack_dir();
    std::fs::create_dir_all(dir.join("tor")).map_err(|e| e.to_string())?;
    let pretty = |v: &Value| serde_json::to_string_pretty(v).unwrap();
    std::fs::write(dir.join("settings.yml"), pretty(&searxng_settings(s, &secret()))).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("reader.py"), READER).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("compose.yml"), pretty(&compose(s))).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("tor").join("Dockerfile"), TOR_DOCKERFILE).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("tor").join("torrc"), TORRC).map_err(|e| e.to_string())?;
    Ok(())
}

/// Write the stack for the route and start it; then wait for SearXNG to answer (the first start downloads
/// the images, a few hundred MB).
pub fn start(s: &Settings, progress: &dyn Fn(&str)) -> Result<(), String> {
    check_route(s)?;
    docker_running()?;
    write_stack(s)?;
    progress("Starting private search…");
    let pulled = docker(&["image", "inspect", "docker.io/searxng/searxng:latest"], "").is_ok();
    if !pulled {
        progress("Downloading SearXNG for private search (first time only, about 400 MB)…");
    }
    progress(match (s.route, pulled) {
        (Route::Tor, true) => "Connecting to Tor (can take up to a minute)…",
        (Route::Vpn, true) => "Connecting your VPN…",
        _ => "",
    });
    // for Tor and the VPN this waits until they're connected (their healthchecks), so the first search works
    docker(&["compose", "-p", PROJECT, "-f", "compose.yml", "up", "-d", "--build", "--remove-orphans"], "docker compose failed").map_err(|e| match s.route {
        Route::Tor if e.contains("unhealthy") => "Tor couldn't connect within two and a half minutes.".to_string(),
        Route::Vpn if e.contains("unhealthy") => "The VPN container couldn't connect with your WireGuard file.".to_string(),
        _ => e,
    })?;
    let until = std::time::Instant::now() + Duration::from_secs(120);
    while std::time::Instant::now() < until {
        if healthy(s.search_port) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(700));
    }
    Err(match s.route {
        Route::Vpn => "Private search didn't come up: the VPN container couldn't connect with your WireGuard file.".into(),
        _ => "Private search didn't answer within two minutes.".into(),
    })
}

/// Stop the stack (its containers stay, so the next start is quick). Doesn't wait.
pub fn stop_later() {
    let _ = Command::new("docker")
        .args(["compose", "-p", PROJECT, "stop", "-t", "3"])
        .current_dir(stack_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(NO_WINDOW)
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_encoding() {
        assert_eq!(encode("rust 1.90 & co/é"), "rust+1.90+%26+co%2F%C3%A9");
    }

    #[test]
    fn results_to_text_and_links() {
        let v = json!({
            "answers": ["42"],
            "results": [
                {"url": "https://a.example/x", "title": "A  title", "content": "first\nsnippet", "publishedDate": "2026-01-02T00:00:00"},
                {"url": "javascript:alert(1)", "title": "bad"},
                {"url": "https://b.example/", "title": "B", "content": ""}
            ]
        });
        let f = found("q", &v);
        assert_eq!(f.links.len(), 2);
        assert_eq!(f.links[0].title, "A title");
        let t = f.text.as_str();
        assert!(t.starts_with("Instant answer: 42"));
        assert!(t.contains("[1] A title (2026-01-02)\nhttps://a.example/x\nfirst snippet"));
        assert!(t.contains("[2] B\nhttps://b.example/"));
        assert!(!t.contains("javascript"));
        assert!(found("nothing", &json!({"results": []})).text.as_str().starts_with("No results"));
    }

    #[test]
    fn pages_to_text() {
        let long = "A line of the page.\n".repeat(700);
        let v = json!({"url": "https://a.example/x", "title": "A  page", "text": long, "links": [["Next page", "https://a.example/y"]], "cut": false});
        let f = page(&v, 1);
        assert_eq!((f.links[0].title.as_str(), f.links[0].url.as_str()), ("A page", "https://a.example/x"));
        assert!(f.text.as_str().starts_with("A page\nhttps://a.example/x\n(part 1 of 2: ask") && f.text.as_str().ends_with("- Next page: https://a.example/y"));
        let last = page(&v, 9);
        assert!(last.text.as_str().contains("(part 2 of 2)") && !last.text.as_str().contains("Links on the page"));
        assert!(READER.contains("def public(ip)"));
    }

    #[test]
    fn stacks_per_route() {
        let mut s = Settings::default();
        let c = compose(&s);
        assert_eq!(c["services"]["searxng"]["ports"][0], "127.0.0.1:8888:8080");
        assert_eq!(c["services"]["searxng"]["logging"]["driver"], "none");
        assert!(c["services"].get("tor").is_none());
        assert!(searxng_settings(&s, "k")["outgoing"].get("proxies").is_none());
        s.route = Route::Tor;
        let c = compose(&s);
        assert_eq!(c["services"]["tor"]["build"], "./tor");
        assert_eq!(searxng_settings(&s, "k")["outgoing"]["proxies"]["all://"][0], "socks5h://tor:9050");
        s.route = Route::Vpn;
        s.wireguard = r"C:\keys\wg0.conf".into();
        let c = compose(&s);
        assert_eq!(c["services"]["searxng"]["network_mode"], "service:vpn");
        assert!(c["services"]["searxng"].get("ports").is_none());
        assert_eq!(c["services"]["vpn"]["ports"][0], "127.0.0.1:8888:8080");
        assert_eq!(c["services"]["vpn"]["volumes"][0], "C:/keys/wg0.conf:/gluetun/wireguard/wg0.conf:ro");
        s.route = Route::Proxy;
        s.proxy = "ftp://x".into();
        assert!(check_route(&s).is_err());
        s.proxy = "socks5h://host.docker.internal:1080".into();
        assert!(check_route(&s).is_ok());
        assert_eq!(searxng_settings(&s, "k")["outgoing"]["proxies"]["all://"][0], "socks5h://host.docker.internal:1080");
    }

    /// Needs Docker (and the internet): `QWKCHAT_DATA=<scratch> cargo test live_page -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_page() {
        // (QWKCHAT_ROUTE=tor: through Tor)
        let route = Route::from_key(&std::env::var("QWKCHAT_ROUTE").unwrap_or_default());
        let s = Settings { route, ..Settings::default() };
        start(&s, &|m| println!("{m}")).unwrap();
        for url in ["https://example.com", "https://doc.rust-lang.org/std/io/trait.BufRead.html", "en.wikipedia.org/wiki/Lighthouse"] {
            let f = read_page(&s, url, 1).unwrap();
            println!("{url}: {} characters, {} links", f.text.as_str().len(), f.links.len());
            assert!(f.text.as_str().len() > 100);
        }
        // the container's own network, this PC and the search engine itself stay out of reach
        for url in ["http://searxng:8080/", "http://127.0.0.1:8080/", "http://host.docker.internal:8090/v1/models", "http://192.168.1.1/", "file:///etc/passwd"] {
            let e = read_page(&s, url, 1).err().unwrap_or_else(|| panic!("{url} was read"));
            println!("{url}: {e}");
        }
        assert!(!search(s.search_port, "lighthouse history").unwrap().links.is_empty());
        stop_later();
    }
}
