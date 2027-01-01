//! Running code from the chat, and showing HTML pages from it. Both are off until they're turned on in Settings, as
//! code can do harm: a model can be wrong, or be talked into something by a page it read.
//!
//! - Code runs in a throwaway Docker container by default: no network, nothing of this PC's files (but the chat's
//!   attached folders, to read only), limits on memory, processor and time. "On this PC" runs it like any program you start, with your files in reach.
//! - Pages open in your browser from an address only this PC can reach, in a sandbox that keeps them away from
//!   everything else there, and offline unless that's allowed.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use crate::plugins::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::secure::SecureText;
use crate::settings::Extensions;

const NO_WINDOW: u32 = 0x0800_0000;
/// What's kept of what a program prints.
const MAX_OUT: usize = 48 * 1024;
pub const IMAGE: &str = "docker.io/library/python:3-slim";

/// How to run things (from Settings).
#[derive(Clone, Debug)]
pub struct How {
    pub on_pc: bool,
    pub image: String,
    pub net: bool,
    pub secs: u32,
    /// the chat's folders: code in a container can read them, and nothing else of this PC's
    pub dirs: Vec<crate::files::Dir>,
}

impl How {
    pub fn of(e: &Extensions) -> How {
        How { on_pc: e.run_on_pc, image: if e.run_image.trim().is_empty() { IMAGE.into() } else { e.run_image.trim().into() }, net: e.run_net, secs: e.run_secs.clamp(5, 600), dirs: Vec::new() }
    }
}

/// What came of it.
#[derive(Debug)]
pub struct Ran {
    pub out: String,
    /// None: it was stopped
    pub code: Option<i32>,
    pub secs: f32,
    pub why: &'static str,
}

impl Ran {
    /// For the chat and the model.
    pub fn text(&self) -> String {
        let end = match (self.code, self.why) {
            (Some(0), _) => format!("Finished in {:.1} s.", self.secs),
            (Some(c), _) => format!("Ended with exit code {c} after {:.1} s.", self.secs),
            (None, w) => format!("{w} after {:.1} s.", self.secs),
        };
        let out = self.out.trim_end();
        if out.is_empty() { format!("(It printed nothing.)\n\n{end}") } else { format!("{}\n\n{end}", fenced(out)) }
    }
}

/// `t` as a code block, whatever it holds.
pub fn fenced(t: &str) -> String {
    let longest = t.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let f = "`".repeat(longest.max(2) + 1);
    format!("{f}text\n{t}\n{f}")
}

fn docker(args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("docker").args(args).creation_flags(NO_WINDOW).stdin(Stdio::null()).output().map_err(|_| "Docker isn't installed. Settings › Tools › Run code can run code on this PC instead.".to_string())
}

/// Is everything there to run code in a container?
pub fn ready(how: &How) -> Result<(), String> {
    if how.on_pc {
        return Ok(());
    }
    if !docker(&["version", "--format", "{{.Server.Version}}"])?.status.success() {
        return Err("Docker isn't running. Start it, or let code run on this PC (Settings › Tools › Run code).".into());
    }
    if !docker(&["image", "inspect", &how.image])?.status.success() {
        return Err(format!("The container image {} isn't on this PC yet. Settings › Tools › Run code has a button that gets it.", how.image));
    }
    Ok(())
}

/// Download the image (asked for with a button).
pub fn get_image(how: &How) -> Result<(), String> {
    let o = docker(&["pull", &how.image])?;
    if o.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&o.stderr).trim().lines().last().unwrap_or("it couldn't be downloaded").to_string()) }
}

/// Run `code`. `lang`: python, shell, powershell or cmd.
pub fn run(how: &How, lang: &str, code: &str, cancel: &AtomicBool) -> Result<Ran, String> {
    if code.trim().is_empty() {
        return Err("there's no code".into());
    }
    if how.on_pc { on_pc(how, lang, code, cancel) } else { in_box(how, lang, code, cancel) }
}

fn in_box(how: &How, lang: &str, code: &str, cancel: &AtomicBool) -> Result<Ran, String> {
    let program: &[&str] = match lang {
        "python" => &["python3", "-u", "-"],
        "shell" => &["sh", "-s"],
        _ => return Err("the container has Python and sh. PowerShell and cmd only run on this PC (Settings › Tools › Run code)".into()),
    };
    ready(how)?;
    let mut id = [0u8; 6];
    let _ = getrandom::fill(&mut id);
    let name = format!("qwkchat-run-{}", id.iter().map(|b| format!("{b:02x}")).collect::<String>());
    // the attached folders, to read only; an empty file covers each that may hold passwords or keys
    let (mut shared, mut unshared) = (Vec::new(), Vec::new());
    let cover = std::env::temp_dir().join(format!("{name}-empty"));
    for d in &how.dirs {
        match crate::files::hidden(&d.path, cancel) {
            Ok(l) => {
                if !l.is_empty() {
                    std::fs::write(&cover, b"").map_err(|e| e.to_string())?;
                }
                let place = format!("/folders/{}", crate::files::box_name(&d.label));
                shared.push(crate::files::mount(&d.path, &place));
                shared.extend(l.iter().map(|f| crate::files::mount(&cover, &format!("{place}/{f}"))));
            }
            Err(e) => unshared.push(format!("(The code couldn't see “{}”: {e}. The file tools still can.)", d.label)),
        }
    }
    let mut c = Command::new("docker");
    c.args(["run", "--rm", "-i", "--name", &name, "--pull", "never", "--read-only", "--tmpfs", "/tmp:rw,exec,size=128m,mode=1777", "-w", "/tmp", "-e", "HOME=/tmp"])
        .args(["--memory", "768m", "--memory-swap", "768m", "--cpus", "2", "--pids-limit", "128", "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--user", "65534:65534"])
        .args(shared.iter().flat_map(|m| ["--mount", m.as_str()]))
        .args(["--network", if how.net { "bridge" } else { "none" }, "--entrypoint", program[0], &how.image])
        .args(&program[1..]);
    let n = name.clone();
    // (stopping the docker command doesn't stop the container)
    let r = watch(c, Some(code), how.secs, cancel, move || {
        let _ = docker(&["kill", &n]);
    });
    let _ = std::fs::remove_file(&cover);
    r.map(|mut r| {
        for u in unshared {
            r.out = format!("{}\n{u}", r.out.trim_end());
        }
        r
    })
}

fn on_pc(how: &How, lang: &str, code: &str, cancel: &AtomicBool) -> Result<Ran, String> {
    let mut id = [0u8; 6];
    let _ = getrandom::fill(&mut id);
    let dir = std::env::temp_dir().join(format!("qwkchat-run-{}", id.iter().map(|b| format!("{b:02x}")).collect::<String>()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let (file, program): (&str, &[&str]) = match lang {
        "python" => ("main.py", if cfg!(windows) { &["python", "-u"] } else { &["python3", "-u"] }),
        "powershell" => ("main.ps1", &["powershell", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]),
        "cmd" => ("main.bat", &["cmd", "/d", "/c"]),
        "shell" => ("main.sh", &["bash"]),
        _ => return Err(format!("{lang} can't be run")),
    };
    let path = dir.join(file);
    // (Windows PowerShell reads a file without a mark in the old encoding)
    let text = if lang == "powershell" { format!("\u{feff}{code}") } else { code.to_string() };
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    let mut c = Command::new(program[0]);
    c.args(&program[1..]).arg(file).current_dir(&dir).env("PYTHONIOENCODING", "utf-8").env("PYTHONUTF8", "1");
    let r = watch(c, None, how.secs, cancel, || {}).map_err(|e| if e.contains("start") { format!("{} isn't installed or not on PATH", program[0]) } else { e });
    let _ = std::fs::remove_dir_all(&dir);
    r
}

fn watch(mut c: Command, input: Option<&str>, secs: u32, cancel: &AtomicBool, kill: impl Fn()) -> Result<Ran, String> {
    let t0 = Instant::now();
    let mut child: Child = c.creation_flags(NO_WINDOW).stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("it couldn't start ({e})"))?;
    // everything it starts ends with it
    let tree = crate::plugins::Tree::new(&child);
    if let (Some(text), Some(mut w)) = (input, child.stdin.take()) {
        let text = SecureText::from_str(text);
        crate::seats::spawn(move || {
            let _ = w.write_all(text.as_str().as_bytes());
        });
    }
    let out = Arc::new(Mutex::new((Vec::<u8>::new(), 0usize)));
    let read = |mut r: Box<dyn Read + Send>| {
        let out = out.clone();
        crate::seats::spawn(move || {
            let mut b = [0u8; 8192];
            while let Ok(n) = r.read(&mut b) {
                if n == 0 {
                    break;
                }
                let mut o = out.lock().unwrap();
                o.1 += n;
                let room = MAX_OUT.saturating_sub(o.0.len()).min(n);
                o.0.extend_from_slice(&b[..room]);
            }
        })
    };
    let readers = [read(Box::new(child.stdout.take().unwrap())), read(Box::new(child.stderr.take().unwrap()))];
    let (code, why) = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break (Some(st.code().unwrap_or(-1)), "");
        }
        let why = if cancel.load(Ordering::SeqCst) { "Stopped" } else if t0.elapsed() > Duration::from_secs(secs as u64) { "Stopped by the time limit" } else { "" };
        if !why.is_empty() {
            kill();
            let _ = child.kill();
            let _ = child.wait();
            break (None, why);
        }
        std::thread::sleep(Duration::from_millis(40));
    };
    let secs = t0.elapsed().as_secs_f32();
    drop(tree);
    for r in readers {
        let _ = r.join();
    }
    let o = out.lock().unwrap();
    let mut text = String::from_utf8_lossy(&o.0).replace("\r\n", "\n").replace('\0', "");
    if o.1 > o.0.len() {
        text.push_str(&format!("\n… ({} KB more were left out)", (o.1 - o.0.len()) / 1024 + 1));
    }
    Ok(Ran { out: text, code, secs, why })
}

// ---- pages ----------------------------------------------------------------------------------------------------

/// The page being shown, behind an address nobody else can guess.
struct Shown {
    port: u16,
    page: Arc<Mutex<(String, SecureText, bool)>>,
}

static SHOWN: OnceLock<Shown> = OnceLock::new();

/// Put `html` where the browser can open it; returns the address.
pub fn preview(html: &str, net: bool) -> Result<String, String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| e.to_string())?;
    let word: String = b.iter().map(|x| format!("{x:02x}")).collect();
    let s = match SHOWN.get() {
        Some(s) => s,
        None => {
            let l = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
            let port = l.local_addr().map_err(|e| e.to_string())?.port();
            let page = Arc::new(Mutex::new((String::new(), SecureText::new(), false)));
            let p = page.clone();
            crate::seats::spawn(move || {
                for c in l.incoming().flatten() {
                    let p = p.clone();
                    crate::seats::spawn(move || serve(c, port, &p));
                }
            });
            SHOWN.get_or_init(|| Shown { port, page })
        }
    };
    // (an SVG on its own is wrapped, so the sandbox's rules hold for it the same way)
    *s.page.lock().unwrap() = (word.clone(), SecureText::from_str(html), net);
    Ok(format!("http://127.0.0.1:{}/{word}", s.port))
}

/// Nothing is shown anymore (the chat was cleared or locked).
pub fn forget_page() {
    if let Some(s) = SHOWN.get() {
        *s.page.lock().unwrap() = (String::new(), SecureText::new(), false);
    }
}

fn policy(net: bool) -> String {
    let more = if net { " https:" } else { "" };
    format!("sandbox allow-scripts allow-modals allow-pointer-lock; default-src 'unsafe-inline' 'unsafe-eval' data: blob:{more}; connect-src {}; form-action 'none'; base-uri 'none'", if net { "https:" } else { "'none'" })
}

fn serve(mut c: TcpStream, port: u16, page: &Mutex<(String, SecureText, bool)>) -> Option<()> {
    let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
    let mut b = [0u8; 8192];
    let mut n = 0;
    while n < b.len() && !b[..n].windows(4).any(|w| w == b"\r\n\r\n") {
        match c.read(&mut b[n..]).ok()? {
            0 => return None,
            k => n += k,
        }
    }
    let head = String::from_utf8_lossy(&b[..n]).to_string();
    let path = head.strip_prefix("GET /")?.split(' ').next()?.to_string();
    let host = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("host:").map(|h| h.trim().to_string()))?;
    let p = page.lock().unwrap();
    if p.0.is_empty() || path != p.0 || host != format!("127.0.0.1:{port}") {
        let _ = c.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return Some(());
    }
    let _ = c.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: {}\r\nConnection: close\r\n\r\n", p.1.as_str().len(), policy(p.2)).as_bytes());
    let _ = c.write_all(p.1.as_str().as_bytes());
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn runs_and_stops_on_this_pc() {
        let how = How { on_pc: true, image: String::new(), net: false, secs: 20, dirs: Vec::new() };
        let no = AtomicBool::new(false);
        let r = run(&how, "shell", "echo a$((1+1)) ü; exit 3", &no).unwrap();
        assert!(r.out.starts_with("a2 ü") && r.code == Some(3), "{r:?}");
        assert_eq!(run(&how, "python", "print(6 * 7)", &no).unwrap().out.trim(), "42");
        // what it leaves in the background ends with it, and stopping doesn't wait
        let r = run(&How { secs: 5, ..how.clone() }, "shell", "sleep 61 & sleep 62", &AtomicBool::new(true)).unwrap();
        assert!(r.code.is_none() && r.secs < 4.0);
        assert!(run(&how, "python", "  ", &no).is_err());
        assert_eq!(fenced("a ``` b"), "````text\na ``` b\n````");
    }

    #[cfg(windows)]
    #[test]
    fn runs_and_stops_on_this_pc() {
        let how = How { on_pc: true, image: String::new(), net: false, secs: 20, dirs: Vec::new() };
        let no = AtomicBool::new(false);
        let r = run(&how, "powershell", "Write-Output ('a' + 'b'); Write-Output 'ü'; exit 3", &no).unwrap();
        assert!(r.out.starts_with("ab") && r.code == Some(3), "{r:?}");
        assert!(r.text().contains("exit code 3"));
        let r = run(&How { secs: 5, ..how.clone() }, "cmd", "@ping -n 60 127.0.0.1 >nul", &AtomicBool::new(true)).unwrap();
        assert!(r.code.is_none() && r.secs < 4.0);
        assert!(run(&how, "python", "  ", &no).is_err());
        assert_eq!(fenced("a ``` b"), "````text\na ``` b\n````");
    }

    #[test]
    fn a_page_is_shown_to_its_own_address_only() {
        let url = preview("<h1>hi</h1>", false).unwrap();
        let (host, word) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
        let get = |path: &str, h: &str| {
            let mut c = TcpStream::connect(host).unwrap();
            c.write_all(format!("GET /{path} HTTP/1.1\r\nHost: {h}\r\n\r\n").as_bytes()).unwrap();
            let mut s = String::new();
            let _ = c.read_to_string(&mut s);
            s
        };
        let ok = get(word, host);
        assert!(ok.contains("<h1>hi</h1>") && ok.contains("sandbox allow-scripts") && !ok.contains("allow-same-origin") && ok.contains("connect-src 'none'"));
        assert!(get("", host).starts_with("HTTP/1.1 404") && get(word, "evil.example").starts_with("HTTP/1.1 404"));
        assert!(!policy(false).contains("https:"));
    }
}
