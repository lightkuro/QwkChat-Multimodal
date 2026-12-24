//! Code plugins: programs you add yourself, each in its own folder under `%LOCALAPPDATA%\QwkChat\plugins`,
//! described by a `plugin.json`. A plugin adds slash commands. Typed, a command runs the plugin as a separate
//! process: QwkChat writes one JSON request to its input and reads one JSON answer from its output, then the
//! process ends. Nothing is written to disk on the way.
//!
//! Safety, as far as an app can give it:
//! - every plugin is off until you turn it on, after seeing what it runs and what it is sent;
//! - it is sent only the text after its command, and the chat so far only if its manifest asks (and says so);
//! - it is off in private (temporary) chats unless you allow that too;
//! - a fingerprint of its whole folder is taken when you turn it on: if any file changes, it is off again until
//!   you turn it on again;
//! - it runs with a time limit and an output limit, without a window, and is stopped with the chat's Stop.
//!
//! What an app can't give: a plugin is a program running as you. It can read your files and use the network like
//! any program you start. Only add plugins you trust.
//!
//! ```json
//! { "name": "Word count", "description": "Counts words", "version": "1.0",
//!   "run": ["wordcount.exe"],
//!   "commands": [{ "name": "wc", "args": "<text>", "help": "Count the words in some text" }],
//!   "reads_chat": false, "timeout": 60 }
//! ```
//! Request (stdin): `{"qwkchat":1,"command":"wc","input":"…","private":false,"chat":[{"role":"user","content":"…"}]}`
//! (`chat` only with `reads_chat`). Answer (stdout): `{"text":"markdown","images":[{"data":"<base64>"}],
//! "prompt":"text for the message box","error":"…"}`, every field optional.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::attach::{self, Picture};
use crate::secure::{SecureBuf, SecureText};

/// Command names QwkChat itself uses.
pub const RESERVED: [&str; 6] = ["compact", "new", "clear", "search", "image", "speak"];
const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_PLUGINS: usize = 50;
const MAX_OUTPUT: usize = 32 << 20;
/// the fingerprint reads every file of the folder; past this it refuses rather than take ages
const MAX_FOLDER: u64 = 512 << 20;
const MAX_FILES: usize = 5000;

#[derive(Clone, Debug, PartialEq)]
pub struct Cmd {
    pub name: String,
    pub args: String,
    pub help: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plugin {
    /// its folder's name
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    /// the program and its arguments (the program: a file in the folder, or a name found on PATH)
    pub run: Vec<String>,
    pub commands: Vec<Cmd>,
    /// it is sent the chat so far, not only its command's text
    pub reads_chat: bool,
    pub timeout: Duration,
    pub dir: PathBuf,
    /// what's wrong with it (it can't be turned on)
    pub error: Option<String>,
}

impl Plugin {
    /// "python -I main.py", for showing what turning it on runs.
    pub fn run_line(&self) -> String {
        self.run.iter().map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() }).collect::<Vec<_>>().join(" ")
    }

    /// What it gets, in words.
    pub fn sees(&self) -> &'static str {
        if self.reads_chat { "the text after its command, and the whole chat so far" } else { "only the text after its command" }
    }
}

pub fn dir() -> PathBuf {
    crate::settings::app_dir().join("plugins")
}

pub fn ensure_dir() -> std::io::Result<PathBuf> {
    let d = dir();
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 24 && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Every plugin folder with a `plugin.json` (sorted by folder name). Broken ones are listed with their error.
pub fn load() -> Vec<Plugin> {
    load_from(&dir())
}

pub fn load_from(root: &Path) -> Vec<Plugin> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .filter(|p| p.join("plugin.json").is_file())
        .collect();
    dirs.sort();
    dirs.truncate(MAX_PLUGINS);
    let mut out: Vec<Plugin> = dirs.iter().map(|d| parse(d)).collect();
    // a command two plugins claim goes to neither
    let mut seen = std::collections::HashMap::<String, usize>::new();
    for p in out.iter().filter(|p| p.error.is_none()) {
        for c in &p.commands {
            *seen.entry(c.name.clone()).or_default() += 1;
        }
    }
    for p in out.iter_mut().filter(|p| p.error.is_none()) {
        if let Some(c) = p.commands.iter().find(|c| seen[&c.name] > 1) {
            p.error = Some(format!("Another plugin also has /{}. Remove one of them.", c.name));
        }
    }
    out
}

fn parse(d: &Path) -> Plugin {
    let id = d.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let mut p = Plugin { id: id.clone(), name: id, description: String::new(), version: String::new(), run: Vec::new(), commands: Vec::new(), reads_chat: false, timeout: Duration::from_secs(60), dir: d.to_path_buf(), error: None };
    let file = d.join("plugin.json");
    let v: Value = match std::fs::metadata(&file) {
        Ok(m) if m.len() > MAX_MANIFEST => {
            p.error = Some("plugin.json is too big.".into());
            return p;
        }
        _ => match std::fs::read_to_string(&file).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string())) {
            Ok(v) => v,
            Err(e) => {
                p.error = Some(format!("plugin.json can't be read: {e}"));
                return p;
            }
        },
    };
    let text = |k: &str, max: usize| v[k].as_str().unwrap_or("").chars().take(max).collect::<String>();
    if let Some(n) = v["name"].as_str().filter(|n| !n.trim().is_empty()) {
        p.name = n.trim().chars().take(40).collect();
    }
    p.description = text("description", 300);
    p.version = text("version", 20);
    p.reads_chat = v["reads_chat"].as_bool().unwrap_or(false);
    p.timeout = Duration::from_secs(v["timeout"].as_u64().unwrap_or(60).clamp(1, 900));
    p.run = match &v["run"] {
        Value::String(s) => vec![s.clone()],
        Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
        _ => Vec::new(),
    };
    let err = |m: &str| Some(m.to_string());
    if p.run.is_empty() || p.run[0].trim().is_empty() {
        p.error = err("plugin.json doesn't say what to run (\"run\").");
        return p;
    }
    let prog = &p.run[0];
    if prog.contains("..") || Path::new(prog).is_absolute() {
        p.error = err("\"run\" must name a file in the plugin's folder, or a program such as python.");
        return p;
    }
    if prog.contains(['/', '\\']) && !d.join(prog).is_file() {
        p.error = Some(format!("{prog} isn't in the plugin's folder."));
        return p;
    }
    for c in v["commands"].as_array().into_iter().flatten() {
        let name = c["name"].as_str().unwrap_or("").trim().trim_start_matches('/').to_ascii_lowercase();
        if !valid_name(&name) {
            p.error = Some(format!("\"{name}\" isn't a usable command name (a–z, 0–9, - and _, up to 24)."));
            return p;
        }
        if RESERVED.contains(&name.as_str()) {
            p.error = Some(format!("/{name} is one of QwkChat's own commands."));
            return p;
        }
        let s = |k: &str, max: usize| c[k].as_str().unwrap_or("").chars().take(max).collect::<String>();
        p.commands.push(Cmd { name, args: s("args", 40), help: s("help", 120) });
    }
    if p.commands.is_empty() {
        p.error = err("plugin.json lists no commands.");
    }
    p
}

/// A fingerprint of every file in the plugin's folder (names and contents). Changes when anything in it does.
pub fn fingerprint(dir: &Path) -> Result<String, String> {
    use blake2::{Blake2b512, Digest};
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).map_err(|e| e.to_string())?.flatten() {
            let t = e.file_type().map_err(|e| e.to_string())?;
            if t.is_dir() {
                stack.push(e.path());
            } else if t.is_file() || t.is_symlink() {
                files.push(e.path());
            }
            if files.len() > MAX_FILES {
                return Err(format!("it has over {MAX_FILES} files"));
            }
        }
    }
    files.sort();
    let mut h = Blake2b512::new();
    let mut total = 0u64;
    let mut buf = vec![0u8; 256 * 1024];
    for f in files {
        let rel = f.strip_prefix(dir).unwrap_or(&f).to_string_lossy().replace('\\', "/");
        h.update((rel.len() as u64).to_le_bytes());
        h.update(rel.as_bytes());
        let mut file = std::fs::File::open(&f).map_err(|e| format!("{rel}: {e}"))?;
        loop {
            let n = file.read(&mut buf).map_err(|e| format!("{rel}: {e}"))?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > MAX_FOLDER {
                return Err(format!("its folder is over {} MB", MAX_FOLDER >> 20));
            }
            h.update(&buf[..n]);
        }
        h.update([0xff]);
    }
    Ok(h.finalize().iter().take(20).map(|b| format!("{b:02x}")).collect())
}

/// What a plugin answered.
#[derive(Default)]
pub struct Answer {
    pub text: SecureText,
    pub images: Vec<Picture>,
    /// text for the message box (not sent until you send it)
    pub prompt: Option<SecureText>,
}

/// Run a plugin once: `request` (JSON) on its input, its answer read from its output. `cancel` stops it.
pub fn run(p: &Plugin, request: &SecureBuf, cancel: &Arc<AtomicBool>) -> Result<Answer, String> {
    let mut cmd = Command::new(resolve_program(p));
    cmd.args(&p.run[1..]).current_dir(&p.dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).env("QWKCHAT_PLUGIN", "1");
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("couldn't start {} ({e})", p.run[0]))?;
    // the plugin and anything it starts end together: on Stop, on the time limit, and when it's done
    let _tree = Tree::new(&child);
    let mut stdin = child.stdin.take().unwrap();
    let req = request.clone();
    // writing and reading on their own threads, so a plugin that reads late (or not at all) can't block us
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(req.as_bytes());
    });
    let mut stdout = child.stdout.take().unwrap();
    let too_big = Arc::new(AtomicBool::new(false));
    let flag = too_big.clone();
    let reader = std::thread::spawn(move || -> Result<SecureBuf, String> {
        let mut out = SecureBuf::with_capacity(16 * 1024);
        loop {
            let spare = out.spare(64 * 1024);
            match stdout.read(spare) {
                Ok(0) => return Ok(out),
                Ok(n) => out.advance(n),
                Err(e) => return Err(e.to_string()),
            }
            if out.len() > MAX_OUTPUT {
                flag.store(true, Ordering::SeqCst);
                return Err(format!("its answer was over {} MB", MAX_OUTPUT >> 20));
            }
        }
    });
    let mut stderr = child.stderr.take().unwrap();
    let err_reader = std::thread::spawn(move || {
        let mut e = Vec::new();
        let _ = (&mut stderr).take(4096).read_to_end(&mut e);
        String::from_utf8_lossy(&e).trim().lines().last().unwrap_or("").chars().take(200).collect::<String>()
    });
    let until = Instant::now() + p.timeout;
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("stopped".into());
        }
        if too_big.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("its answer was over {} MB, so it was stopped", MAX_OUTPUT >> 20));
        }
        if Instant::now() > until {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("it took over {} s, so it was stopped", p.timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let _ = writer.join();
    let out = reader.join().map_err(|_| "its answer couldn't be read".to_string())??;
    let errtext = err_reader.join().unwrap_or_default();
    if out.len() == 0 {
        return Err(if !status.success() && !errtext.is_empty() { format!("it failed: {errtext}") } else { format!("it gave no answer (exit code {})", status.code().unwrap_or(-1)) });
    }
    parse_answer(out.as_bytes())
}

/// A Windows job object holding a plugin's process and its children: dropping it ends them all.
pub struct Tree(windows_sys::Win32::Foundation::HANDLE);

// SAFETY: a job handle may be used and closed from any thread.
unsafe impl Send for Tree {}

impl Tree {
    pub fn new(child: &std::process::Child) -> Option<Tree> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::*;
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as *const _, std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32) != 0
                && AssignProcessToJobObject(job, child.as_raw_handle() as _) != 0;
            let tree = Tree(job);
            ok.then_some(tree)
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// A program named without a folder (`python`) is found on PATH; one in the plugin's folder by its full path.
fn resolve_program(p: &Plugin) -> PathBuf {
    let local = p.dir.join(&p.run[0]);
    if local.is_file() { local } else { PathBuf::from(&p.run[0]) }
}

pub fn parse_answer(bytes: &[u8]) -> Result<Answer, String> {
    let v: Value = serde_json::from_slice(bytes).map_err(|_| "its answer wasn't JSON".to_string())?;
    if let Some(e) = v["error"].as_str().filter(|e| !e.is_empty()) {
        return Err(e.chars().take(300).collect());
    }
    let mut a = Answer { text: SecureText::from_str(v["text"].as_str().unwrap_or("")), ..Answer::default() };
    for img in v["images"].as_array().into_iter().flatten().take(attach::MAX_PER_MESSAGE) {
        let data = img["data"].as_str().or(img.as_str()).unwrap_or("");
        let data = data.split_once(";base64,").map(|x| x.1).unwrap_or(data);
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).map_err(|_| "a picture in its answer wasn't base64".to_string())?;
        let mut raw = SecureBuf::with_capacity(bytes.len());
        raw.extend(&bytes);
        drop(bytes);
        a.images.push(attach::from_bytes_as(raw.as_bytes(), true)?);
    }
    a.prompt = v["prompt"].as_str().filter(|p| !p.is_empty()).map(SecureText::from_str);
    if a.text.is_empty() && a.images.is_empty() && a.prompt.is_none() {
        return Err("its answer was empty".into());
    }
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("qc-plugins-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn manifests_and_fingerprints() {
        let root = tmp("load");
        let good = root.join("wc");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(good.join("plugin.json"), r#"{"name":"Word count","run":["python","-I","main.py"],"commands":[{"name":"/WC","args":"<text>","help":"Count words"}],"reads_chat":true,"timeout":5000}"#).unwrap();
        std::fs::write(good.join("main.py"), "print('{}')").unwrap();
        let bad = root.join("bad");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("plugin.json"), r#"{"run":"..\\evil.exe","commands":[{"name":"x"}]}"#).unwrap();
        let own = root.join("own");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("plugin.json"), r#"{"run":"python","commands":[{"name":"compact"}]}"#).unwrap();
        let ps = load_from(&root);
        assert_eq!(ps.len(), 3);
        let wc = ps.iter().find(|p| p.id == "wc").unwrap();
        assert_eq!((wc.error.as_deref(), wc.commands[0].name.as_str(), wc.reads_chat, wc.timeout.as_secs()), (None, "wc", true, 900));
        assert_eq!(wc.run_line(), "python -I main.py");
        assert!(ps.iter().find(|p| p.id == "bad").unwrap().error.is_some());
        assert!(ps.iter().find(|p| p.id == "own").unwrap().error.as_deref().unwrap().contains("own commands"));
        // the fingerprint follows any file
        let a = fingerprint(&good).unwrap();
        assert_eq!(a, fingerprint(&good).unwrap());
        std::fs::write(good.join("main.py"), "print('{} ')").unwrap();
        assert_ne!(a, fingerprint(&good).unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn answers() {
        let a = parse_answer(br#"{"text":"**hi**","prompt":"ask this"}"#).unwrap();
        assert_eq!((a.text.as_str(), a.prompt.unwrap().as_str()), ("**hi**", "ask this"));
        assert_eq!(parse_answer(br#"{"error":"no"}"#).err().unwrap(), "no");
        assert!(parse_answer(b"{}").is_err());
        assert!(parse_answer(b"not json").is_err());
    }

    #[test]
    fn runs_with_limits() {
        // cmd.exe stands in for a plugin program: it echoes a fixed answer
        let d = tmp("run");
        let mut p = parse(&d);
        p.error = None;
        std::fs::write(d.join("answer.cmd"), "@echo {\"text\":\"done\"}\r\n").unwrap();
        std::fs::write(d.join("slow.cmd"), "@ping -n 30 127.0.0.1 >nul\r\n").unwrap();
        p.run = vec!["cmd".into(), "/c".into(), ".\\answer.cmd".into()];
        let cancel = Arc::new(AtomicBool::new(false));
        let a = run(&p, &SecureBuf::new(), &cancel).unwrap();
        assert_eq!(a.text.as_str(), "done");
        p.run = vec!["cmd".into(), "/c".into(), ".\\slow.cmd".into()];
        p.timeout = Duration::from_secs(1);
        let t = Instant::now();
        assert!(run(&p, &SecureBuf::new(), &cancel).err().unwrap().contains("took over"));
        assert!(t.elapsed() < Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&d);
    }
}
