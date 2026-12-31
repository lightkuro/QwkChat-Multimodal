//! Code plugins: programs you add yourself, each in its own folder under `%LOCALAPPDATA%\QwkChat\plugins`,
//! described by a `plugin.json`. A plugin adds slash commands. Typed, a command runs the plugin as a separate
//! process: QwkChat writes one JSON request to its input and reads one JSON answer from its output, then the
//! process ends. Nothing is written to disk on the way.
//!
//! A plugin can also offer tools to models (`"mcp"`: the program to run as an MCP server; see `addons`).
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
//! (`chat` only with `reads_chat`). `QWKTRAY_DIR` in its environment is the folder QwkTray is in. Answer (stdout): `{"text":"markdown","images":[{"data":"<base64>"}],
//! "prompt":"text for the message box","error":"…"}`, every field optional.
//!
//! For the voice library (`recordings`): more kinds of files to choose from, and a box for a link. A link goes to `run`
//! as `{"qwkchat":1,"recording":"https://…","folder":"C:\\…"}`; it puts the sound in that folder, which is deleted
//! afterwards, and answers `{"sound":"clip.m4a","name":"Its title"}` or `{"error":"…"}`.
//! ```json
//! { "name": "Clips", "run": ["clips.exe"], "timeout": 300,
//!   "recordings": { "files": ["mp4"], "link": "Or a link to a video", "button": "Get its sound", "tip": "…" } }
//! ```
//!
//! With tools (each of the last two is optional):
//! ```json
//! { "name": "Files", "mcp": ["python", "-I", "server.py"], "timeout": 60,
//!   "agent": { "name": "File helper", "instructions": "You help with …" },
//!   "starters": [{ "where": "workflows", "title": "Have a model make one", "text": "Say what you want", "prompt": "Make a " }] }
//! ```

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

/// A button that begins a chat with the plugin's tools.
#[derive(Clone, Debug, PartialEq)]
pub struct Starter {
    /// where it is ("workflows": the sheet that adds one)
    pub place: String,
    pub title: String,
    pub text: String,
    /// what the message box gets
    pub prompt: String,
}

/// What a plugin adds to the voice library.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recordings {
    /// kinds of files to choose from, by the end of their name ("mp4")
    pub files: Vec<String>,
    /// what's in the box for a link ("": no box), the button beside it, and what that does
    pub link: String,
    pub button: String,
    pub tip: String,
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
    /// the same for the MCP server whose tools it offers (empty: none)
    pub mcp: Vec<String>,
    /// an agent made for those tools: its name and instructions
    pub agent: Option<(String, String)>,
    pub starters: Vec<Starter>,
    pub recordings: Recordings,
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
        let line = |l: &[String]| l.iter().map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() }).collect::<Vec<_>>().join(" ");
        [&self.run, &self.mcp].into_iter().filter(|l| !l.is_empty()).map(|l| line(l)).collect::<Vec<_>>().join(" and ")
    }

    /// What it gets, in words.
    pub fn sees(&self) -> String {
        let mut l = Vec::new();
        if !self.commands.is_empty() {
            l.push("the text after its command");
            if self.reads_chat {
                l.push("the whole chat so far");
            }
        }
        if !self.mcp.is_empty() {
            l.push("what a model writes to its tools");
        }
        if !self.recordings.link.is_empty() {
            l.push("the links you give it for a voice");
        }
        let all = l.join(", and ");
        if self.reads_chat && !self.commands.is_empty() { all } else { format!("only {all}") }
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
    let mut p = Plugin { id: id.clone(), name: id, description: String::new(), version: String::new(), run: Vec::new(), mcp: Vec::new(), agent: None, starters: Vec::new(), recordings: Recordings::default(), commands: Vec::new(), reads_chat: false, timeout: Duration::from_secs(60), dir: d.to_path_buf(), error: None };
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
    let line = |k: &str| match &v[k] {
        Value::String(s) => vec![s.clone()],
        Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
        _ => Vec::new(),
    };
    (p.run, p.mcp) = (line("run"), line("mcp"));
    let err = |m: &str| Some(m.to_string());
    let named = |l: &Vec<String>| l.first().is_some_and(|x| !x.trim().is_empty());
    if !named(&p.run) && !named(&p.mcp) {
        p.error = err("plugin.json doesn't say what to run (\"run\", or \"mcp\" for tools).");
        return p;
    }
    let wrong = [("run", &p.run), ("mcp", &p.mcp)].into_iter().find_map(|(key, l)| {
        let prog = l.first()?;
        if prog.trim().is_empty() || prog.contains("..") || Path::new(prog).is_absolute() {
            return Some(format!("\"{key}\" must name a file in the plugin's folder, or a program such as python."));
        }
        (prog.contains(['/', '\\']) && !d.join(prog).is_file()).then(|| format!("{prog} isn't in the plugin's folder."))
    });
    if wrong.is_some() {
        p.error = wrong;
        return p;
    }
    let some = |v: &Value, max: usize| v.as_str().unwrap_or("").trim().chars().take(max).collect::<String>();
    p.agent = Some((some(&v["agent"]["name"], 40), some(&v["agent"]["instructions"], 8000))).filter(|g| !g.0.is_empty() && !g.1.is_empty());
    // (a space at the end of its prompt is wanted: the user types on from there)
    p.starters = v["starters"].as_array().into_iter().flatten().take(4).map(|s| Starter { place: some(&s["where"], 20), title: some(&s["title"], 60), text: some(&s["text"], 120), prompt: s["prompt"].as_str().unwrap_or("").chars().take(400).collect() }).filter(|s| !s.title.is_empty()).collect();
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
    let r = &v["recordings"];
    let kind = |k: &str| k.trim_start_matches('.').to_ascii_lowercase();
    p.recordings = Recordings {
        files: r["files"].as_array().into_iter().flatten().filter_map(|k| k.as_str().map(kind)).filter(|k| !k.is_empty() && k.len() <= 8 && k.bytes().all(|b| b.is_ascii_alphanumeric())).take(20).collect(),
        link: some(&r["link"], 60),
        button: Some(some(&r["button"], 30)).filter(|b| !b.is_empty()).unwrap_or_else(|| "Get its sound".into()),
        tip: some(&r["tip"], 160),
    };
    if p.commands.is_empty() && p.mcp.is_empty() && p.recordings.link.is_empty() {
        p.error = err("plugin.json lists no commands.");
    } else if p.run.is_empty() && !(p.commands.is_empty() && p.recordings.link.is_empty()) {
        p.error = err("plugin.json doesn't say what to run for its commands or links (\"run\").");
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

#[cfg(unix)]
pub use crate::linux::CommandExt;
#[cfg(windows)]
pub use std::os::windows::process::CommandExt;

/// What a plugin answered.
#[derive(Default)]
pub struct Answer {
    pub text: SecureText,
    pub images: Vec<Picture>,
    /// text for the message box (not sent until you send it)
    pub prompt: Option<SecureText>,
}

/// Start one of a plugin's programs, without a window and with its input and output here.
fn spawn(p: &Plugin, line: &[String]) -> Result<std::process::Child, String> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new(resolve_program(p, &line[0]));
    cmd.args(&line[1..]).current_dir(&p.dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.env("QWKCHAT_PLUGIN", "1").env("QWKTRAY_DIR", crate::server::launcher_dir()).creation_flags(CREATE_NO_WINDOW);
    cmd.spawn().map_err(|e| format!("couldn't start {} ({e})", line[0]))
}

/// Start its MCP server.
pub fn open(p: &Plugin) -> Result<std::process::Child, String> {
    spawn(p, &p.mcp)
}

/// Run a plugin's command once.
pub fn run(p: &Plugin, request: &SecureBuf, cancel: &AtomicBool) -> Result<Answer, String> {
    parse_answer(exchange(p, request, cancel)?.as_bytes())
}

/// Have a plugin fetch what a link leads to, into `folder`: the file, and its title.
pub fn recording(p: &Plugin, link: &str, folder: &Path, cancel: &AtomicBool) -> Result<(PathBuf, String), String> {
    let mut req = SecureBuf::with_capacity(1024);
    let _ = serde_json::to_writer(&mut req, &serde_json::json!({"qwkchat": 1, "recording": link, "folder": folder.display().to_string()}));
    sound_in(exchange(p, &req, cancel)?.as_bytes(), folder)
}

fn sound_in(answer: &[u8], folder: &Path) -> Result<(PathBuf, String), String> {
    let v: Value = serde_json::from_slice(answer).map_err(|_| "its answer wasn't JSON".to_string())?;
    if let Some(e) = v["error"].as_str().filter(|e| !e.is_empty()) {
        return Err(e.chars().take(300).collect());
    }
    // (only a file in that folder, whatever it says)
    let name = v["sound"].as_str().and_then(|s| Path::new(s).file_name()).ok_or("it gave no sound")?;
    let file = folder.join(name);
    if !file.is_file() {
        return Err("it left no sound".into());
    }
    Ok((file, v["name"].as_str().unwrap_or("").trim().chars().take(60).collect()))
}

/// `request` (JSON) on its input, its answer read from its output. `cancel` stops it.
fn exchange(p: &Plugin, request: &SecureBuf, cancel: &AtomicBool) -> Result<SecureBuf, String> {
    let mut child = spawn(p, &p.run)?;
    // the plugin and anything it starts end together: on Stop, on the time limit, and when it's done
    let _tree = Tree::new(&child);
    let mut stdin = child.stdin.take().unwrap();
    let req = request.clone();
    // writing and reading on their own threads, so a plugin that reads late (or not at all) can't block us
    let writer = crate::seats::spawn(move || {
        let _ = stdin.write_all(req.as_bytes());
    });
    let mut stdout = child.stdout.take().unwrap();
    let too_big = Arc::new(AtomicBool::new(false));
    let flag = too_big.clone();
    let reader = crate::seats::spawn(move || -> Result<SecureBuf, String> {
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
    let err_reader = crate::seats::spawn(move || {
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
    Ok(out)
}

/// A process and what it started: dropping it ends them all.
#[cfg(unix)]
pub struct Tree(u32);

#[cfg(unix)]
impl Tree {
    pub fn new(child: &std::process::Child) -> Option<Tree> {
        Some(Tree(child.id()))
    }
}

#[cfg(unix)]
impl Drop for Tree {
    fn drop(&mut self) {
        crate::linux::proc::end_tree(self.0);
    }
}

#[cfg(windows)]
/// A Windows job object holding a plugin's process and its children: dropping it ends them all.
pub struct Tree(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
// SAFETY: a job handle may be used and closed from any thread, and nothing is done with a shared one.
unsafe impl Send for Tree {}
#[cfg(windows)]
unsafe impl Sync for Tree {}

#[cfg(windows)]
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

#[cfg(windows)]
impl Drop for Tree {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// A program named without a folder (`python`) is found on PATH; one in the plugin's folder by its full path.
fn resolve_program(p: &Plugin, name: &str) -> PathBuf {
    let local = p.dir.join(name);
    if local.is_file() {
        return local;
    }
    #[cfg(unix)]
    return PathBuf::from(name);
    #[cfg(windows)]
    {
        // (Windows only looks for .exe files by itself, and npx and the like are scripts)
        let script = || {
            let path = std::env::var_os("PATH")?;
            let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
            let at = |ext: &str| dirs.iter().map(|d| d.join(format!("{name}{ext}"))).find(|f| f.is_file());
            if Path::new(name).extension().is_some() || at(".exe").is_some() { None } else { at(".cmd").or_else(|| at(".bat")) }
        };
        script().unwrap_or_else(|| PathBuf::from(name))
    }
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
        let tools = root.join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::write(tools.join("plugin.json"), r#"{"name":"Files","mcp":["python","s.py"],"agent":{"name":"Helper","instructions":"Help."},"starters":[{"where":"workflows","title":"Go","prompt":"Make a "},{"title":""}]}"#).unwrap();
        for (id, text) in [("t2", r#"{"mcp":["..\x.exe"]}"#), ("t3", r#"{"mcp":["x"],"commands":[{"name":"y"}]}"#)] {
            std::fs::create_dir_all(root.join(id)).unwrap();
            std::fs::write(root.join(id).join("plugin.json"), text).unwrap();
        }
        let ps = load_from(&root);
        assert_eq!(ps.len(), 6);
        let t = ps.iter().find(|p| p.id == "tools").unwrap();
        assert_eq!((t.error.as_deref(), t.run_line().as_str(), t.starters.len(), t.starters[0].prompt.as_str()), (None, "python s.py", 1, "Make a "));
        std::fs::create_dir_all(root.join("clips")).unwrap();
        std::fs::write(root.join("clips").join("plugin.json"), r#"{"run":"clips.exe","recordings":{"files":[".MP4","a b","webm"],"link":"Or a link"}}"#).unwrap();
        let c = load_from(&root).into_iter().find(|p| p.id == "clips").unwrap();
        assert_eq!((c.error.as_deref(), c.recordings.files.join(" ").as_str(), c.recordings.button.as_str(), c.sees().as_str()), (None, "mp4 webm", "Get its sound", "only the links you give it for a voice"));
        std::fs::write(root.join("clip.m4a"), "x").unwrap();
        let sound = |t: &str| sound_in(t.as_bytes(), &root);
        assert_eq!(sound(r#"{"sound":"clip.m4a","name":" A title "}"#).unwrap(), (root.join("clip.m4a"), "A title".to_string()));
        assert_eq!(sound(if cfg!(windows) { r#"{"sound":"C:\\Windows\\clip.m4a"}"# } else { r#"{"sound":"/etc/clip.m4a"}"# }).unwrap().0, root.join("clip.m4a"));
        assert!(sound(r#"{"sound":"../x/none.m4a"}"#).is_err() && sound(r#"{"sound":".."}"#).is_err() && sound(r#"{"error":"no such video"}"#).unwrap_err() == "no such video");
        assert!(t.agent.as_ref().is_some_and(|g| g.0 == "Helper") && t.sees().contains("tools"));
        assert!(ps.iter().filter(|p| p.id == "t2" || p.id == "t3").all(|p| p.error.is_some()));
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
        // (on Linux, sh does)
        std::fs::write(d.join("answer.cmd"), if cfg!(windows) { "@echo {\"text\":\"done\"}\r\n" } else { "echo '{\"text\":\"done\"}'\n" }).unwrap();
        std::fs::write(d.join("slow.cmd"), if cfg!(windows) { "@ping -n 30 127.0.0.1 >nul\r\n" } else { "sleep 30\n" }).unwrap();
        let script = |name: &str| if cfg!(windows) { vec!["cmd".into(), "/c".into(), format!(".\\{name}")] } else { vec!["sh".into(), name.to_string()] };
        p.run = script("answer.cmd");
        let cancel = Arc::new(AtomicBool::new(false));
        let a = run(&p, &SecureBuf::new(), &cancel).unwrap();
        assert_eq!(a.text.as_str(), "done");
        p.run = script("slow.cmd");
        p.timeout = Duration::from_secs(1);
        let t = Instant::now();
        assert!(run(&p, &SecureBuf::new(), &cancel).err().unwrap().contains("took over"));
        assert!(t.elapsed() < Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&d);
    }
}
