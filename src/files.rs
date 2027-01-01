//! Folders and text files in a chat, and what a model may do with them and with code.
//!
//! A folder is attached to the chat. The model gets tools to list, search and read what's in it, and (as the chat's
//! permissions say) to change it; nothing of it goes into the context by itself. What the tools refuse, whatever the
//! model says:
//! - anything outside the attached folders: `..`, whole paths elsewhere, and links that lead out
//! - files that usually hold passwords or keys, until the user allows that one
//!
//! The rules are fixed ones ([`rule`]). The model never judges its own requests: a page that talks it into something
//! could talk it into approving that, too.
//!
//! A change keeps what the file held before (in the chat, with the chat's protection), so it can be undone. Deleted
//! files go to the Recycle Bin.

use std::collections::VecDeque;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;
use slint::ComponentHandle;

use crate::api::Role;
use crate::extensions::{self, Done};
use crate::secure::{SecureBuf, SecureText};
use crate::session::{Compose, Session};
use crate::tools;
use crate::{App, Bridge, flash, later, seats, sync_composer, update_row};

// ---- permissions ----------------------------------------------------------------------------------------------

/// What a model may do in a chat without asking, from least to most.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Perm {
    ReadOnly,
    #[default]
    Ask,
    Auto,
    All,
}

impl Perm {
    pub fn key(self) -> &'static str {
        match self {
            Perm::ReadOnly => "read",
            Perm::Ask => "ask",
            Perm::Auto => "auto",
            Perm::All => "all",
        }
    }

    pub fn from_key(k: &str) -> Option<Perm> {
        [Perm::ReadOnly, Perm::Ask, Perm::Auto, Perm::All].into_iter().find(|p| p.key() == k)
    }

    /// The one that's kept: "Allow all" lasts only as long as the chat stays open.
    pub fn kept(self) -> Perm {
        if self == Perm::All { Perm::Ask } else { self }
    }
}

/// What a model may want to do beyond looking into an attached folder, which it always may.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// open (or change) a file that usually holds passwords or keys
    Secret,
    /// add or change a file
    Change,
    /// change what other programs act on by themselves (.git, an editor's settings)
    Touchy,
    Delete,
    /// run code in a container that can't go online
    Code,
    CodeOnline,
    /// run code on this PC, with everything in reach
    CodeHere,
    /// search the web or open a page, after files were read: the words could carry some of them out
    Online,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    Go,
    Ask,
    No,
}

pub fn rule(p: Perm, act: Act) -> Rule {
    match (act, p) {
        (Act::Secret, _) => Rule::Ask,
        (Act::Online, Perm::All) => Rule::Go,
        (Act::Online, _) => Rule::Ask,
        (_, Perm::ReadOnly) => Rule::No,
        (_, Perm::Ask) => Rule::Ask,
        (Act::Code | Act::Change, Perm::Auto) => Rule::Go,
        (_, Perm::Auto) => Rule::Ask,
        (_, Perm::All) => Rule::Go,
    }
}

/// The chat's permissions. (Where anyone on the network gets in without a code, nothing runs unasked.)
pub fn perm(a: &App) -> Perm {
    let p = a.session.perm.unwrap_or(a.settings.ext.perm);
    if a.seat != seats::WINDOW && a.settings.remote_no_code { p.min(Perm::Ask) } else { p }
}

pub fn set_perm(a: &mut App, key: &str) {
    let Some(p) = Perm::from_key(key) else { return };
    a.session.perm = Some(p);
    sync(a);
    crate::save_current(a);
}

/// Has the model looked into the user's folders (with its tools, or with code that could)?
fn has_read(s: &Session) -> bool {
    s.messages.iter().any(|m| m.role == Role::Tool && (is_tool(&m.tool_name) || (m.tool_name == tools::RUN && !s.dirs.is_empty())))
}

/// Does a web search or page have to be allowed now?
pub fn web_asks(a: &App) -> bool {
    has_read(&a.session) && rule(perm(a), Act::Online) == Rule::Ask
}

// ---- where things are -----------------------------------------------------------------------------------------

/// An attached folder: the name the model knows it by, and where it really is.
#[derive(Clone, Debug, PartialEq)]
pub struct Dir {
    pub label: String,
    pub path: PathBuf,
}

/// The attached folders that are there now.
pub fn roots(dirs: &[PathBuf]) -> Vec<Dir> {
    let mut out: Vec<Dir> = Vec::new();
    for d in dirs {
        let Ok(path) = std::fs::canonicalize(d) else { continue };
        if !path.is_dir() {
            continue;
        }
        let name = name_of(&path);
        let taken = |l: &str| out.iter().any(|o| o.label.eq_ignore_ascii_case(l));
        let label = if taken(&name) { (2..).map(|n| format!("{name} {n}")).find(|l| !taken(l)).unwrap_or_default() } else { name };
        out.push(Dir { label, path });
    }
    out
}

/// A folder's or file's own name, for showing.
pub fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| plain(p))
}

/// A path as people write it (without the `\\?\` Windows puts before a full one).
pub fn plain(p: &Path) -> String {
    let t = p.to_string_lossy();
    match t.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => t.strip_prefix(r"\\?\").unwrap_or(&t).to_string(),
    }
}

/// May this folder be attached? Not a whole drive, the home folder or Windows (too much at once), and not where the
/// apps keep their own files (saved chats are in there).
pub fn attachable(p: &Path) -> Result<PathBuf, String> {
    let name = name_of(p);
    let path = std::fs::canonicalize(p).map_err(|e| format!("Couldn't open {name} ({e})."))?;
    if !path.is_dir() {
        return Err(format!("{name} isn't a folder."));
    }
    let real = |p: PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(|v| real(PathBuf::from(v)));
    let home = env(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let system: Vec<PathBuf> = if cfg!(windows) { env("SystemRoot").into_iter().collect() } else { ["/etc", "/proc", "/sys", "/dev", "/boot"].iter().map(PathBuf::from).collect() };
    let ours = [real(crate::settings::app_dir()), real(crate::server::launcher_dir())];
    if path.parent().is_none() || home.as_ref().is_some_and(|h| h.starts_with(&path)) || system.iter().any(|s| s.starts_with(&path)) {
        return Err(format!("“{}” is too much at once. Pick a folder inside it.", plain(&path)));
    }
    if system.iter().any(|s| path.starts_with(s)) {
        return Err("The system's own folders can't be attached.".into());
    }
    if ours.iter().any(|o| path.starts_with(o) || o.starts_with(&path)) {
        return Err("QwkChat's and QwkTray's own files are in there, so it can't be attached.".into());
    }
    Ok(path)
}

/// One file or folder in an attached one.
#[derive(Clone, Debug, PartialEq)]
struct Spot {
    full: PathBuf,
    /// "notes/2026/plan.md"
    shown: String,
    secret: bool,
    touchy: bool,
}

/// Names Windows treats in its own way (devices, streams, names it cuts short) could end up somewhere else.
fn odd_name(part: &str) -> bool {
    if part.chars().any(char::is_control) {
        return true;
    }
    if !cfg!(windows) {
        return false;
    }
    let stem = part.split('.').next().unwrap_or("").trim_end().to_ascii_lowercase();
    let device = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "conin$" | "conout$") || (stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")) && stem.ends_with(|c: char| c.is_ascii_digit()));
    device || part.contains([':', '*', '?', '"', '<', '>', '|']) || part.ends_with(['.', ' '])
}

/// Where `full` really is, if that's inside `root`. What isn't there yet goes by the nearest folder that is.
fn inside(root: &Path, full: &Path) -> Option<PathBuf> {
    let mut there = full.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    // (a link that leads nowhere counts as there, and then can't be followed)
    while std::fs::symlink_metadata(&there).is_err() {
        rest.push(there.file_name()?.to_os_string());
        there.pop();
    }
    let mut real = std::fs::canonicalize(&there).ok()?;
    if !real.starts_with(root) {
        return None;
    }
    real.extend(rest.iter().rev());
    Some(real)
}

/// Files that usually hold passwords or keys.
fn is_secret(rel: &Path) -> bool {
    let parts: Vec<String> = rel.components().filter_map(|c| if let Component::Normal(n) = c { Some(n.to_string_lossy().to_lowercase()) } else { None }).collect();
    let Some((name, dirs)) = parts.split_last() else { return false };
    if parts.iter().any(|d| matches!(d.as_str(), ".ssh" | ".gnupg" | ".aws" | ".azure" | ".kube" | ".docker")) {
        return true;
    }
    if dirs.last().is_some_and(|d| d == ".git") && name == "config" {
        return true; // (a remote's address can hold a password)
    }
    let ext = name.rsplit_once('.').map(|x| x.1).unwrap_or("");
    if name.starts_with(".env") {
        return !matches!(ext, "example" | "sample" | "template" | "dist");
    }
    matches!(ext, "env" | "pem" | "key" | "pfx" | "p12" | "kdbx" | "ppk" | "jks" | "keystore" | "tfstate" | "ovpn")
        || matches!(name.as_str(), "id_rsa" | "id_dsa" | "id_ecdsa" | "id_ed25519" | ".npmrc" | ".pypirc" | ".netrc" | "_netrc" | ".pgpass" | ".htpasswd" | ".git-credentials" | "credentials")
        || ["password", "passwort", "credentials.", "secrets."].iter().any(|w| name.contains(w)) && !matches!(ext, "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "cpp" | "h" | "cs" | "java" | "go" | "rb" | "php" | "html" | "css")
}

/// What other programs run or follow by themselves once it's changed.
fn is_touchy(rel: &Path) -> bool {
    rel.components().any(|c| matches!(c.as_os_str().to_string_lossy().to_lowercase().as_str(), ".git" | ".vscode" | ".idea" | ".husky" | ".github" | ".claude"))
}

fn spot(root: &Dir, full: PathBuf) -> Spot {
    let rel = full.strip_prefix(&root.path).map(Path::to_path_buf).unwrap_or_default();
    let mut shown = root.label.clone();
    for c in rel.components() {
        shown.push('/');
        shown.push_str(&c.as_os_str().to_string_lossy());
    }
    Spot { shown, secret: is_secret(&rel), touchy: is_touchy(&rel), full }
}

/// The file a model means by `said`.
fn find(roots: &[Dir], said: &str) -> Result<Spot, String> {
    let said = said.trim().trim_matches(['"', '\'', '`']).replace('\\', "/");
    let names = || roots.iter().map(|r| r.label.as_str()).collect::<Vec<_>>().join(", ");
    let elsewhere = || format!("only what's in the attached folders can be used: {}", names());
    // (the whole path of something in an attached folder is fine)
    let whole = roots.iter().find_map(|r| {
        let root = plain(&r.path).replace('\\', "/");
        let head = said.get(..root.len())?;
        let rest = &said[root.len()..];
        (head.eq_ignore_ascii_case(&root) && (rest.is_empty() || rest.starts_with('/'))).then(|| (r, rest.to_string()))
    });
    // (and so is the way code in a container sees it)
    let path = whole.as_ref().map(|w| w.1.as_str()).unwrap_or_else(|| said.strip_prefix(BOX).unwrap_or(&said));
    if whole.is_none() && (path.starts_with('/') || path.contains(':')) {
        return Err(elsewhere());
    }
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.iter().any(|p| *p == "..") {
        return Err(elsewhere());
    }
    if parts.iter().any(|p| odd_name(p)) {
        return Err(format!("“{path}” can't be a file name here"));
    }
    let at = |r: &Dir, parts: &[&str]| inside(&r.path, &parts.iter().fold(r.path.clone(), |p, x| p.join(x))).map(|f| spot(r, f)).ok_or_else(elsewhere);
    if let Some((r, _)) = &whole {
        return at(r, &parts);
    }
    let named = parts.first().and_then(|p| roots.iter().find(|r| r.label.eq_ignore_ascii_case(p) || box_name(&r.label).eq_ignore_ascii_case(p)));
    match (named, roots) {
        (Some(r), _) => {
            let s = at(r, &parts[1..])?;
            // (a folder in the only one may be called the same)
            if roots.len() == 1 && !s.full.exists() {
                if let Ok(other) = at(r, &parts) {
                    if other.full.exists() {
                        return Ok(other);
                    }
                }
            }
            Ok(s)
        }
        (None, [only]) => at(only, &parts),
        _ => Err(format!("start the path with the folder's name: {}", names())),
    }
}

// ---- looking --------------------------------------------------------------------------------------------------

/// The largest text file that's read, and the largest that's changed.
const MAX_READ: u64 = 4 << 20;
const MAX_CHANGE: usize = 1 << 20;
/// Characters of a file handed over at once.
const PART: usize = 16_000;
/// Files and folders gone through before a look around stops.
const MANY: usize = 50_000;
const PATIENCE: Duration = Duration::from_secs(10);

/// Folders full of what programs made for themselves.
fn noisy(name: &str) -> bool {
    matches!(name.to_lowercase().as_str(), ".git" | "node_modules" | "__pycache__" | ".venv" | "venv" | "target" | ".cache" | ".gradle" | ".next" | "$recycle.bin" | "system volume information")
}

/// Go through what's under `from`, folder by folder, links left out. `see` gets each (is it a folder, its size), and
/// says whether to go on. False: it stopped early.
fn walk(from: &Path, all: bool, cancel: &AtomicBool, see: &mut dyn FnMut(&Path, bool, u64) -> bool) -> bool {
    let until = Instant::now() + PATIENCE;
    let mut left = MANY;
    let mut next = VecDeque::from([from.to_path_buf()]);
    while let Some(dir) = next.pop_front() {
        let Ok(list) = std::fs::read_dir(&dir) else { continue };
        let mut list: Vec<_> = list.flatten().collect();
        list.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());
        for e in list {
            if left == 0 || cancel.load(Ordering::SeqCst) || Instant::now() > until {
                return false;
            }
            left -= 1;
            let Ok(t) = e.file_type() else { continue };
            if t.is_symlink() {
                continue;
            }
            let path = e.path();
            let size = if t.is_file() { e.metadata().map(|m| m.len()).unwrap_or(0) } else { 0 };
            if !see(&path, t.is_dir(), size) {
                return false;
            }
            if t.is_dir() && (all || !noisy(&e.file_name().to_string_lossy())) {
                next.push_back(path);
            }
        }
    }
    true
}

/// "3 KB"
fn size_text(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} B"),
        1024..=1_048_575 => format!("{} KB", n.div_ceil(1024)),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

/// Does `text` fit `pattern` (`*`: anything, `?`: one character)? Capitals don't matter.
fn fits(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.to_lowercase().chars().collect(), text.to_lowercase().chars().collect());
    let (mut i, mut j, mut star, mut mark) = (0, 0, None, 0);
    while j < t.len() {
        if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if i < p.len() && (p[i] == '?' || p[i] == t[j]) {
            i += 1;
            j += 1;
        } else if let Some(s) = star {
            i = s + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

/// Which of the folders a look around starts in.
fn starts(roots: &[Dir], args: &Value) -> Result<Vec<(Dir, PathBuf)>, String> {
    let said = args["path"].as_str().unwrap_or("").trim();
    if said.is_empty() || matches!(said, "." | "/" | "./" | "*") {
        return Ok(roots.iter().map(|r| (r.clone(), r.path.clone())).collect());
    }
    let s = find(roots, said)?;
    let r = roots.iter().find(|r| s.full.starts_with(&r.path)).cloned().ok_or("that isn't in an attached folder")?;
    if !s.full.exists() {
        return Err(format!("there's no {}", s.shown));
    }
    Ok(vec![(r, s.full)])
}

fn list(roots: &[Dir], args: &Value, cancel: &AtomicBool) -> Result<String, String> {
    const MOST: usize = 300;
    let pattern = args["pattern"].as_str().unwrap_or("").trim().replace('\\', "/").replace("**/", "*").replace("**", "*");
    let pattern = if pattern.is_empty() || pattern.contains(['*', '?']) { pattern } else { format!("*{pattern}*") };
    let (mut lines, mut more) = (Vec::new(), false);
    for (root, from) in starts(roots, args)? {
        if from.is_file() {
            let s = spot(&root, from.clone());
            lines.push(format!("{} ({})", s.shown, size_text(std::fs::metadata(&from).map(|m| m.len()).unwrap_or(0))));
            continue;
        }
        if pattern.is_empty() {
            lines.push(format!("{}/", spot(&root, from.clone()).shown));
        }
        let whole = walk(&from, false, cancel, &mut |p, dir, size| {
            let shown = spot(&root, p.to_path_buf()).shown;
            let name = name_of(p);
            if pattern.is_empty() || (!dir && (fits(&pattern, &name) || (pattern.contains('/') && fits(&format!("*{pattern}"), &shown)))) {
                if lines.len() >= MOST {
                    return false;
                }
                lines.push(if dir { format!("{shown}/{}", if noisy(&name) { " (not listed)" } else { "" }) } else { format!("{shown} ({})", size_text(size)) });
            }
            true
        });
        more |= !whole;
    }
    if lines.is_empty() {
        return Ok("No files like that.".into());
    }
    if more {
        lines.push("… and more. Give a path or a pattern to see the rest.".into());
    }
    Ok(lines.join("\n"))
}

/// A text file, and how it's written.
struct Text {
    text: String,
    raw: Vec<u8>,
    /// plain UTF-8, so a change can put it back as it was
    simple: bool,
}

fn decode(raw: Vec<u8>) -> Option<Text> {
    let wide = |little: bool| -> String {
        let units: Vec<u16> = raw[2..].chunks_exact(2).map(|c| if little { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&units)
    };
    let (text, simple) = if raw.starts_with(&[0xff, 0xfe]) {
        (wide(true), false)
    } else if raw.starts_with(&[0xfe, 0xff]) {
        (wide(false), false)
    } else if raw.iter().take(8192).any(|b| *b == 0) {
        return None;
    } else {
        match std::str::from_utf8(&raw) {
            Ok(t) => (t.to_string(), true),
            // an old text file in Windows' own letters reads well enough; anything stranger isn't text
            Err(_) => {
                let t = String::from_utf8_lossy(&raw).to_string();
                let odd = t.chars().take(4000).filter(|c| *c == '\u{fffd}' || (c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\u{c}'))).count();
                if odd * 12 > t.chars().take(4000).count() {
                    return None;
                }
                (t, false)
            }
        }
    };
    Some(Text { text, raw, simple })
}

fn read(p: &Path, shown: &str, most: u64) -> Result<Text, String> {
    let m = std::fs::metadata(p).map_err(|_| format!("there's no {shown}"))?;
    if m.is_dir() {
        return Err(format!("{shown} is a folder: list it instead"));
    }
    if m.len() > most {
        return Err(format!("{shown} is too large ({}). Search in it instead", size_text(m.len())));
    }
    let raw = std::fs::read(p).map_err(|e| format!("{shown} can't be read ({e})"))?;
    decode(raw).ok_or_else(|| format!("{shown} isn't a text file"))
}

fn open(s: &Spot, args: &Value) -> Result<String, String> {
    let t = read(&s.full, &s.shown, MAX_READ)?;
    let text = t.text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    if text.is_empty() {
        return Ok(format!("{} is empty.", s.shown));
    }
    let lines = text.lines().count();
    let (part, n) = tools::part_by(&text, args["part"].as_u64().unwrap_or(1) as usize, PART);
    let k = args["part"].as_u64().unwrap_or(1).clamp(1, n as u64);
    Ok(if n > 1 { format!("{} ({lines} lines), part {k} of {n}:\n\n{part}", s.shown) } else { format!("{} ({lines} lines):\n\n{part}", s.shown) })
}

fn search(roots: &[Dir], args: &Value, cancel: &AtomicBool) -> Result<String, String> {
    const MOST: usize = 80;
    let what = args["text"].as_str().or(args["query"].as_str()).unwrap_or("").trim().to_string();
    if what.is_empty() {
        return Err("it needs the text to look for".into());
    }
    let low = what.to_lowercase();
    let (mut hits, mut skipped, mut more) = (Vec::new(), 0, false);
    let mut see = |root: &Dir, p: &Path, size: u64| {
        let s = spot(root, p.to_path_buf());
        if s.secret {
            skipped += 1;
            return true;
        }
        let Some(t) = (size <= MAX_READ).then(|| std::fs::read(p).ok().and_then(decode)).flatten() else { return true };
        for (i, l) in t.text.lines().enumerate().filter(|(_, l)| l.to_lowercase().contains(&low)) {
            if hits.len() >= MOST {
                return false;
            }
            let l = l.trim();
            hits.push(format!("{}:{}: {}", s.shown, i + 1, if l.chars().count() > 220 { format!("{}…", l.chars().take(219).collect::<String>()) } else { l.to_string() }));
        }
        true
    };
    for (root, from) in starts(roots, args)? {
        if from.is_file() {
            let size = std::fs::metadata(&from).map(|m| m.len()).unwrap_or(0);
            more |= !see(&root, &from, size);
        } else {
            more |= !walk(&from, false, cancel, &mut |p, dir, size| dir || see(&root, p, size));
        }
    }
    let mut out = if hits.is_empty() { format!("“{what}” isn't in any text file there.") } else { hits.join("\n") };
    if more {
        out.push_str("\n… and maybe more: give a path to look in one place.");
    }
    if skipped > 0 {
        out.push_str(&format!("\n({skipped} file{} that may hold passwords or keys {} left out.)", if skipped == 1 { "" } else { "s" }, if skipped == 1 { "was" } else { "were" }));
    }
    Ok(out)
}

// ---- changing -------------------------------------------------------------------------------------------------

/// A change that was made: what the file held before (None: it wasn't there), and a mark of what it holds since.
#[derive(Clone)]
pub struct Undo {
    pub path: PathBuf,
    pub before: Option<SecureBuf>,
    pub mark: u64,
}

/// What a call of the model's would do.
struct Plan {
    spot: Spot,
    before: Option<Vec<u8>>,
    /// None: the file goes
    after: Option<Vec<u8>>,
    /// what changes, line by line
    shown: String,
}

/// A mark of a file's bytes (FNV-1a: the same in every version of the app, as it's kept with the chat).
pub fn mark(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ *b as u64).wrapping_mul(0x0100_0000_01b3))
}

fn plan(roots: &[Dir], name: &str, args: &Value) -> Result<Plan, String> {
    let said = args["path"].as_str().unwrap_or("");
    if said.trim().is_empty() {
        return Err("it needs the file's path".into());
    }
    let s = find(roots, said)?;
    if roots.iter().any(|r| r.path == s.full) {
        return Err(format!("{} is the attached folder itself", s.shown));
    }
    let there = s.full.exists();
    if there && s.full.is_dir() {
        return Err(format!("{} is a folder: only files can be changed", s.shown));
    }
    if name == tools::DELETE {
        if !there {
            return Err(format!("there's no {}", s.shown));
        }
        let shown = match read(&s.full, &s.shown, 64 << 10) {
            Ok(t) => diff(&t.text.replace("\r\n", "\n"), ""),
            Err(_) => s.shown.clone(),
        };
        return Ok(Plan { spot: s, before: None, after: None, shown });
    }
    let old = if there { Some(read(&s.full, &s.shown, MAX_CHANGE as u64)?) } else { None };
    if old.as_ref().is_some_and(|o| !o.simple) {
        return Err(format!("{} isn't written as UTF-8, so changing it could damage it", s.shown));
    }
    // (a file in Windows' way of ending lines stays that way)
    let crlf = old.as_ref().is_some_and(|o| o.text.contains("\r\n") && o.text.matches('\n').count() == o.text.matches("\r\n").count());
    let bom = old.as_ref().is_some_and(|o| o.text.starts_with('\u{feff}'));
    let now = old.as_ref().map(|o| {
        let t = o.text.trim_start_matches('\u{feff}');
        if crlf { t.replace("\r\n", "\n") } else { t.to_string() }
    });
    let new = if name == tools::WRITE {
        let t = args["content"].as_str().ok_or("it needs the content")?;
        if crlf { t.replace("\r\n", "\n") } else { t.to_string() }
    } else {
        let now = now.as_deref().ok_or_else(|| format!("there's no {}", s.shown))?;
        let line_ends = |t: &str| if crlf { t.replace("\r\n", "\n") } else { t.to_string() };
        let (from, to) = (line_ends(args["old_text"].as_str().unwrap_or("")), line_ends(args["new_text"].as_str().unwrap_or("")));
        if from.is_empty() {
            return Err("it needs old_text, exactly as it stands in the file".into());
        }
        match now.matches(&from).count() {
            0 => return Err(format!("old_text isn't in {}. Read the file, and give the text exactly as it is there", s.shown)),
            1 => now.replacen(&from, &to, 1),
            _ if args["all"].as_bool() == Some(true) => now.replace(&from, &to),
            n => return Err(format!("old_text is in {} {n} times. Give more of what's around it, or set all to true", s.shown)),
        }
    };
    if now.as_deref() == Some(new.as_str()) {
        return Err(format!("{} already says that: nothing would change", s.shown));
    }
    let shown = diff(now.as_deref().unwrap_or(""), &new);
    let mut after = String::with_capacity(new.len() + 3);
    if bom {
        after.push('\u{feff}');
    }
    after.push_str(&if crlf { new.replace('\n', "\r\n") } else { new });
    if after.len() > MAX_CHANGE {
        return Err(format!("that's too long for one file (at most {})", size_text(MAX_CHANGE as u64)));
    }
    Ok(Plan { spot: s, before: old.map(|o| o.raw), after: Some(after.into_bytes()), shown })
}

/// The lines that change (marked - and +), with a few around them.
fn diff(old: &str, new: &str) -> String {
    const NEAR: usize = 3;
    const MOST: usize = 400;
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let tail = a[head..].iter().rev().zip(b[head..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (x, y) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let mut out: Vec<(char, &str)> = a[..head].iter().map(|l| (' ', *l)).collect();
    if x.len() * y.len() <= 1_000_000 {
        // the longest run of lines both have, then what's between
        let w = y.len() + 1;
        let mut best = vec![0u32; (x.len() + 1) * w];
        for i in (0..x.len()).rev() {
            for j in (0..y.len()).rev() {
                best[i * w + j] = if x[i] == y[j] { best[(i + 1) * w + j + 1] + 1 } else { best[(i + 1) * w + j].max(best[i * w + j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < x.len() || j < y.len() {
            if i < x.len() && j < y.len() && x[i] == y[j] {
                out.push((' ', x[i]));
                i += 1;
                j += 1;
            } else if j == y.len() || (i < x.len() && best[(i + 1) * w + j] >= best[i * w + j + 1]) {
                out.push(('-', x[i]));
                i += 1;
            } else {
                out.push(('+', y[j]));
                j += 1;
            }
        }
    } else {
        out.extend(x.iter().map(|l| ('-', *l)));
        out.extend(y.iter().map(|l| ('+', *l)));
    }
    out.extend(a[a.len() - tail..].iter().map(|l| (' ', *l)));
    let near = |i: usize| out[i.saturating_sub(NEAR)..(i + NEAR + 1).min(out.len())].iter().any(|l| l.0 != ' ');
    let (mut lines, mut gap) = (Vec::new(), false);
    for (i, (m, l)) in out.iter().enumerate() {
        if !near(i) {
            gap = true;
            continue;
        }
        if gap && !lines.is_empty() {
            lines.push("  …".to_string());
        }
        gap = false;
        lines.push(format!("{m} {l}"));
    }
    if lines.is_empty() {
        // (only how a line ends, or an empty file)
        return if new.is_empty() && old.is_empty() { "+ (an empty file)".into() } else { "  (only the end of the last line changes)".into() };
    }
    let rest = lines.len().saturating_sub(MOST);
    lines.truncate(MOST);
    if rest > 0 {
        lines.push(format!("  … {rest} more lines"));
    }
    lines.join("\n")
}

/// Do it: what to tell the model, and how to undo it.
fn carry_out(roots: &[Dir], p: Plan) -> Result<(String, Option<Undo>), String> {
    let s = &p.spot;
    // (it was looked up before the user answered: is it all still so?)
    let root = roots.iter().find(|r| s.full.starts_with(&r.path)).ok_or("the folder isn't attached anymore")?;
    if inside(&root.path, &s.full).as_ref() != Some(&s.full) {
        return Err("the file isn't where it was".into());
    }
    let Some(after) = &p.after else {
        to_bin(&s.full)?;
        return Ok((format!("Deleted {}. It's in the {BIN}.", s.shown), None));
    };
    let now = std::fs::read(&s.full).ok();
    if now != p.before {
        return Err(format!("{} changed meanwhile. Read it again first", s.shown));
    }
    if let Some(d) = s.full.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("its folder couldn't be made ({e})"))?;
    }
    std::fs::write(&s.full, after).map_err(|e| format!("{} couldn't be written ({e})", s.shown))?;
    // (a new file in the user's folder is an ordinary one, not private like this app's own)
    #[cfg(unix)]
    if p.before.is_none() {
        crate::linux::ordinary(&s.full);
    }
    let before = p.before.map(|b| {
        let mut k = SecureBuf::with_capacity(b.len());
        k.extend(&b);
        k
    });
    let done = if before.is_some() { "Changed" } else { "Made" };
    Ok((format!("{done} {}.", s.shown), Some(Undo { path: s.full.clone(), before, mark: mark(after) })))
}

#[cfg(windows)]
const BIN: &str = "Recycle Bin";
#[cfg(unix)]
const BIN: &str = "trash";

#[cfg(windows)]
fn to_bin(p: &Path) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW};
    // (a list of names, so it ends with two zeros)
    let from: Vec<u16> = plain(p).encode_utf16().chain([0, 0]).collect();
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    // (where there's no bin, as on a network drive, Windows asks before it's gone for good)
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING) as _;
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 || op.fAnyOperationsAborted != 0 || p.exists() { Err("Windows couldn't move it to the Recycle Bin".into()) } else { Ok(()) }
}

#[cfg(unix)]
fn to_bin(p: &Path) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let r = Command::new("gio").arg("trash").arg("--").arg(p).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    if r.is_ok_and(|s| s.success()) && !p.exists() { Ok(()) } else { Err("it couldn't be moved to the trash".into()) }
}

/// Put a file back as it was before the change in message `i`.
pub fn undo(a: &mut App, i: usize) {
    let Some(u) = a.session.messages.get(i).and_then(|m| m.undo.clone()) else { return };
    if crate::busy(a) {
        return flash(a, "Wait for what's running (or stop it) first");
    }
    let inside_one = roots(&a.session.dirs).iter().any(|r| inside(&r.path, &u.path).as_ref() == Some(&u.path));
    let name = name_of(&u.path);
    if !inside_one {
        return flash(a, "Attach the folder again first, then undo it");
    }
    if std::fs::read(&u.path).map(|b| mark(&b)).ok() != Some(u.mark) {
        return flash(a, &format!("{name} was changed again since, so this can't be undone"));
    }
    let r = match &u.before {
        Some(b) => std::fs::write(&u.path, b.as_bytes()).map_err(|e| e.to_string()),
        // (made by the model just so, as the mark says: nothing of the user's is in it)
        None => std::fs::remove_file(&u.path).map_err(|e| e.to_string()),
    };
    if let Err(e) = r {
        return flash(a, &format!("{name} couldn't be put back ({e})"));
    }
    let m = &mut a.session.messages[i];
    m.undo = None;
    m.note = Some("You undid this change.".into());
    m.content.push_str("\nThe user undid this change afterwards.");
    update_row(a, i);
    crate::save_current(a);
    flash(a, &if u.before.is_some() { format!("{name} is back as it was") } else { format!("{name} is gone again") });
}

// ---- code -----------------------------------------------------------------------------------------------------

/// Where code in a container finds the folders.
const BOX: &str = "/folders/";

/// A folder's name there: plain characters only.
pub fn box_name(label: &str) -> String {
    label.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect()
}

/// What of an attached folder has to stay hidden from code: files with passwords or keys, as paths inside it. Err: it
/// can't be shared at all.
pub fn hidden(root: &Path, cancel: &AtomicBool) -> Result<Vec<String>, String> {
    const MOST: usize = 40;
    let mut found = Vec::new();
    let mut links: Vec<PathBuf> = Vec::new();
    let mut left = MANY;
    let mut next = vec![root.to_path_buf()];
    while let Some(dir) = next.pop() {
        let list = std::fs::read_dir(&dir).map_err(|_| "a part of it can't be read".to_string())?;
        for e in list.flatten() {
            if left == 0 || cancel.load(Ordering::SeqCst) {
                return Err("it holds too many files".into());
            }
            left -= 1;
            let (path, t) = (e.path(), e.file_type().map_err(|e| e.to_string())?);
            if t.is_symlink() {
                links.push(path);
            } else if t.is_dir() {
                next.push(path);
            } else if path.strip_prefix(root).is_ok_and(is_secret) {
                found.push(path.strip_prefix(root).unwrap_or(&path).components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect::<Vec<_>>().join("/"));
                if found.len() > MOST {
                    return Err("it holds many files with passwords or keys".into());
                }
            }
        }
    }
    // (Docker may follow a link where it leads on this PC)
    if links.iter().any(|l| std::fs::canonicalize(l).is_ok_and(|t| !t.starts_with(root))) {
        return Err("a link in it leads to another place".into());
    }
    Ok(found)
}

/// `--mount` for Docker: `from` on this PC, to read at `to`.
pub fn mount(from: &Path, to: &str) -> String {
    let field = |t: String| format!("\"{}\"", t.replace('"', "\"\""));
    format!("type=bind,{},{},readonly", field(format!("source={}", plain(from))), field(format!("target={to}")))
}

// ---- what the model is told -----------------------------------------------------------------------------------

/// Which folders there are, for the system message.
pub fn note(a: &App) -> String {
    let l = roots(&a.session.dirs);
    if l.is_empty() {
        return String::new();
    }
    let e = &a.settings.ext;
    let names: Vec<String> = l.iter().map(|r| format!("“{}”", r.label)).collect();
    let mut t = format!("The user attached {} to this chat: {}. Paths start with the folder's name.", if l.len() == 1 { "a folder" } else { "folders" }, names.join(", "));
    if perm(a) == Perm::ReadOnly {
        t.push_str(" This chat is read only: you can look, but not change files or run code.");
    } else if e.run_code && e.run_tool {
        let places: Vec<String> = l.iter().map(|r| if e.run_on_pc { plain(&r.path) } else { format!("{BOX}{}", box_name(&r.label)) }).collect();
        t.push_str(&format!(" Code you run finds {} at {}{}.", if l.len() == 1 { "it" } else { "them" }, places.join(", "), if e.run_on_pc { "" } else { ", to read only: to change a file, use the file tools" }));
    }
    t
}

pub fn is_tool(name: &str) -> bool {
    tools::FILES.contains(&name)
}

/// Can a call of this tool wait for the user's yes here?
pub fn may_wait(name: &str) -> bool {
    is_tool(name) || matches!(name, tools::WEB | tools::READ)
}

// ---- calls ----------------------------------------------------------------------------------------------------

/// What waits for the user's yes.
pub enum Wait {
    Change(Box<PlanBox>),
    /// a look at a file with passwords or keys
    Look(Value),
    /// a search, or a page
    Web(Value),
}

pub struct PlanBox(Plan);

fn fail(a: &mut App, cancel: &Arc<AtomicBool>, e: &str) {
    extensions::tool_done(a, cancel, Err(e.to_string()));
}

fn done(text: String) -> Done {
    Done { text: SecureText::from_str(&text), images: Vec::new(), prompt: None }
}

/// A call of one of the file tools.
pub fn call(a: &mut App, row: usize, name: &str, args: &Value, cancel: &Arc<AtomicBool>) {
    if a.session.dirs.is_empty() {
        return fail(a, cancel, "no folder is attached to this chat");
    }
    let dirs = a.session.dirs.clone();
    let (name, args, c) = (name.to_string(), args.clone(), cancel.clone());
    if matches!(name.as_str(), tools::WRITE | tools::EDIT | tools::DELETE) {
        if perm(a) == Perm::ReadOnly {
            return fail(a, cancel, "this chat is read only. The user can change that under Permissions");
        }
        if a.files_denied {
            return fail(a, cancel, "the user said no to a change. Go on without changing anything");
        }
        extensions::say(cancel, "Looking at the file…");
        seats::spawn(move || {
            let r = there(&dirs).and_then(|l| plan(&l, &name, &args));
            later(move |a| planned(a, row, c, r));
        });
        return;
    }
    look(a, row, name, args, c, false);
}

fn there(dirs: &[PathBuf]) -> Result<Vec<Dir>, String> {
    Some(roots(dirs)).filter(|l| !l.is_empty()).ok_or("the attached folder isn't there anymore".into())
}

/// List, search or read, on a thread of its own. `allowed`: the user said yes to this file.
fn look(a: &mut App, row: usize, name: String, args: Value, cancel: Arc<AtomicBool>, allowed: bool) {
    let dirs = a.session.dirs.clone();
    extensions::say(&cancel, if name == tools::FIND { "Searching the folder…" } else { "Looking into the folder…" });
    seats::spawn(move || {
        let r = there(&dirs).and_then(|l| match name.as_str() {
            tools::LIST => list(&l, &args, &cancel).map(Ok),
            tools::FIND => {
                let named = args["path"].as_str().and_then(|p| find(&l, p).ok()).filter(|s| s.secret && s.full.is_file());
                match named.filter(|_| !allowed) {
                    Some(s) => Ok(Err(s.shown)),
                    None => search(&l, &args, &cancel).map(Ok),
                }
            }
            _ => {
                let s = find(&l, args["path"].as_str().unwrap_or(""))?;
                if s.secret && !allowed && s.full.is_file() { Ok(Err(s.shown)) } else { open(&s, &args).map(Ok) }
            }
        });
        later(move |a| match r {
            Err(e) => fail(a, &cancel, &e),
            Ok(Ok(text)) => extensions::tool_done(a, &cancel, Ok(done(text))),
            Ok(Err(shown)) => {
                if extensions::ask_tool(a, row, &cancel, &format!("text\n{shown}"), "Let the model read this file", "Files like this often hold passwords or keys.") {
                    a.file_wait = Some((row, Wait::Look(args)));
                }
            }
        });
    });
}

/// It's known what a change would do: is it allowed as it is?
fn planned(a: &mut App, row: usize, cancel: Arc<AtomicBool>, r: Result<Plan, String>) {
    if !extensions::mine(a, &cancel) {
        return;
    }
    let p = match r {
        Ok(p) => p,
        Err(e) => return fail(a, &cancel, &e),
    };
    let act = if p.spot.secret {
        Act::Secret
    } else if p.after.is_none() {
        Act::Delete
    } else if p.spot.touchy {
        Act::Touchy
    } else {
        Act::Change
    };
    match rule(perm(a), act) {
        Rule::Go => go(a, row, cancel, p),
        Rule::No => fail(a, &cancel, "this chat is read only"),
        Rule::Ask => {
            let what = if p.after.is_none() { "Delete" } else if p.before.is_some() { "Change" } else { "Make" };
            let note = match act {
                Act::Delete => format!("It goes to the {BIN}."),
                Act::Secret => "Files like this often hold passwords or keys.".into(),
                Act::Touchy => "Other programs act on this file by themselves. Read it first.".into(),
                _ => "You can undo it afterwards.".to_string(),
            };
            let (shown, title) = (format!("diff\n{}", p.shown), format!("{what} {}", p.spot.shown));
            if extensions::ask_tool(a, row, &cancel, &shown, &title, &note) {
                a.file_wait = Some((row, Wait::Change(Box::new(PlanBox(p)))));
            }
        }
    }
}

fn go(a: &mut App, row: usize, cancel: Arc<AtomicBool>, p: Plan) {
    let (dirs, chat) = (a.session.dirs.clone(), a.session.id);
    seats::spawn(move || {
        // (stopped while it waited for its turn: nothing happens)
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        let shown = p.shown.clone();
        let r = there(&dirs).and_then(|l| carry_out(&l, p));
        later(move |a| {
            let r = r.map(|(text, undo)| {
                if let Some(m) = a.session.messages.get_mut(row).filter(|m| a.session.id == chat && is_tool(&m.tool_name)) {
                    m.made = Some(SecureText::from_str(&format!("diff\n{shown}")));
                    m.undo = undo;
                    // (also when it was stopped just now: it did happen)
                    m.content = SecureText::from_str(&text);
                }
                done(text)
            });
            extensions::tool_done(a, &cancel, r);
            if a.session.id == chat && row < a.session.messages.len() {
                update_row(a, row);
            }
        });
    });
}

/// A search or a page has to be allowed first.
pub fn ask_web(a: &mut App, row: usize, args: &Value, read: bool, cancel: &Arc<AtomicBool>) {
    let what = args[if read { "url" } else { "query" }].as_str().unwrap_or("").to_string();
    let title = if read { "Open this page" } else { "Search the web for this" };
    if extensions::ask_tool(a, row, cancel, &format!("text\n{what}"), title, "The model has read your files. Check that nothing private is in here.") {
        a.file_wait = Some((row, Wait::Web(args.clone())));
    }
}

/// The user's answer.
pub fn answered(a: &mut App, row: usize, cancel: Arc<AtomicBool>, yes: bool) {
    let Some((_, wait)) = a.file_wait.take().filter(|w| w.0 == row) else {
        return fail(a, &cancel, "the question is gone");
    };
    let name = a.session.messages[row].tool_name.clone();
    if !matches!(wait, Wait::Change(_)) {
        // (what was shown with the question isn't what came of it)
        a.session.messages[row].made = None;
    }
    if !yes {
        match wait {
            Wait::Change(_) => a.files_denied = true,
            Wait::Web(_) => a.web_denied = true,
            Wait::Look(_) => {}
        }
        return fail(a, &cancel, "the user didn't allow it. Don't propose it again; go on without it, or ask what they'd like instead");
    }
    match wait {
        Wait::Change(p) => {
            extensions::say(&cancel, "Doing it…");
            go(a, row, cancel, p.0);
        }
        Wait::Look(args) => {
            update_row(a, row);
            look(a, row, name, args, cancel, true);
        }
        Wait::Web(args) => {
            update_row(a, row);
            extensions::look_online(a, row, name == tools::READ, &args, cancel);
        }
    }
}

/// A new message: what was turned down before may be proposed again.
pub fn new_turn(a: &mut App) {
    a.files_denied = false;
    a.web_denied = false;
}

// ---- the message box ------------------------------------------------------------------------------------------

/// Folders attached to one chat, and text files to one message.
const MAX_DIRS: usize = 5;
const MAX_FILES: usize = 8;
/// The most text of one file that goes into a message.
const MAX_TEXT: u64 = 400 << 10;

/// A text file sent with a message: the model gets all of it.
#[derive(Clone)]
pub struct TextFile {
    pub name: String,
    pub text: SecureText,
}

impl TextFile {
    /// "12 KB of text"
    pub fn label(&self) -> String {
        format!("{} of text", size_text(self.text.len() as u64))
    }
}

/// Add what `files` say to a message's text, for the request.
pub fn into_text(text: &mut SecureText, files: &[TextFile]) {
    for f in files {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&format!("The file “{}”:\n\n", f.name));
        text.push_str(&crate::runner::fenced(f.text.as_str().trim_end()));
    }
}

/// Attach folders to the chat.
pub fn add_dirs(a: &mut App, paths: Vec<PathBuf>) {
    if a.session.compose != Compose::Chat || a.stage.is_on() {
        return flash(a, "Folders go with a chat");
    }
    for p in paths {
        match attachable(&p) {
            Err(e) => crate::banner(a, "error", &e),
            Ok(d) if a.session.dirs.contains(&d) => flash(a, "That folder is attached already"),
            Ok(_) if a.session.dirs.len() >= MAX_DIRS => flash(a, &format!("At most {MAX_DIRS} folders fit in one chat")),
            Ok(d) => {
                flash(a, &format!("The model can look into “{}” now", name_of(&d)));
                a.session.dirs.push(d);
            }
        }
    }
    sync_composer(a);
    crate::save_current(a);
}

pub fn remove_dir(a: &mut App, i: usize) {
    if i < a.session.dirs.len() {
        a.session.dirs.remove(i);
        sync_composer(a);
        crate::save_current(a);
    }
}

pub fn pick_dir(a: &mut App) {
    crate::attach::ask_dir(a, "Attach a folder", |a, p| add_dirs(a, vec![p]));
}

/// Read text files (on a thread), for the next message.
pub fn add_files(a: &mut App, paths: Vec<PathBuf>) {
    if a.session.compose != Compose::Chat {
        return flash(a, "Text files go with a chat");
    }
    seats::spawn(move || {
        let r: Vec<Result<TextFile, String>> = paths
            .iter()
            .map(|p| {
                let name = name_of(p);
                let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                if size > MAX_TEXT {
                    return Err(format!("{name} is too large to send whole (over {}). Attach its folder instead: the model then reads only what it needs.", size_text(MAX_TEXT)));
                }
                let t = std::fs::read(p).map_err(|e| format!("Couldn't read {name} ({e})."))?;
                let t = decode(t).ok_or_else(|| format!("{name} isn't a picture or a text file."))?;
                let text = SecureText::from_str(&t.text.trim_start_matches('\u{feff}').replace("\r\n", "\n"));
                if text.as_str().trim().is_empty() { Err(format!("{name} is empty.")) } else { Ok(TextFile { name, text }) }
            })
            .collect();
        later(move |a| {
            let mut errors = Vec::new();
            for r in r {
                match r {
                    Ok(f) if a.texts.len() < MAX_FILES => a.texts.push(f),
                    Ok(_) => errors.push(format!("At most {MAX_FILES} text files go with one message.")),
                    Err(e) => errors.push(e),
                }
            }
            errors.dedup();
            if !errors.is_empty() {
                crate::banner(a, "error", &errors.join(" "));
            }
            sync_composer(a);
            crate::refresh_status(a);
        });
    });
}

pub fn remove_file(a: &mut App, i: usize) {
    if i < a.texts.len() {
        a.texts.remove(i);
        sync_composer(a);
        crate::refresh_status(a);
    }
}

/// The chat's folders, its files waiting to be sent, and its permissions, for the window.
pub fn sync(a: &mut App) {
    use slint::{ModelRc, VecModel};
    let b = a.ui.global::<Bridge>();
    let item = |id: String, name: String, note: String| crate::PickItem { id: id.into(), name: name.into(), note: note.into() };
    b.set_chat_dirs(ModelRc::new(VecModel::from(a.session.dirs.iter().map(|d| item(String::new(), name_of(d), plain(d))).collect::<Vec<_>>())));
    b.set_text_files(ModelRc::new(VecModel::from(a.texts.iter().map(|f| item(String::new(), f.name.clone(), f.label())).collect::<Vec<_>>())));
    b.set_perm(perm(a).key().into());
    a.remote_dirty = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A folder of its own for one test, gone again after.
    struct Place(PathBuf);

    impl Place {
        fn new(name: &str) -> Place {
            let mut b = [0u8; 6];
            getrandom::fill(&mut b).unwrap();
            let p = std::env::temp_dir().join(format!("qwkchat-files-{name}-{:x}", mark(&b)));
            std::fs::create_dir_all(p.join("notes/sub")).unwrap();
            Place(std::fs::canonicalize(p).unwrap())
        }
        fn put(&self, name: &str, text: &str) {
            let p = self.0.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.0.join(name)).unwrap()
        }
        fn roots(&self) -> Vec<Dir> {
            roots(&[self.0.join("notes")])
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn who_may_do_what() {
        use Act::*;
        let all = [Secret, Change, Touchy, Delete, Code, CodeOnline, CodeHere, Online];
        let row = |p: Perm| all.iter().map(|a| match rule(p, *a) { Rule::Go => 'y', Rule::Ask => '?', Rule::No => '-' }).collect::<String>();
        assert_eq!(row(Perm::ReadOnly), "?------?");
        assert_eq!(row(Perm::Ask), "????????");
        assert_eq!(row(Perm::Auto), "?y??y???");
        assert_eq!(row(Perm::All), "?yyyyyyy");
        assert_eq!((Perm::All.kept(), Perm::Auto.kept(), Perm::from_key("all"), Perm::from_key("x"), Perm::default()), (Perm::Ask, Perm::Auto, Some(Perm::All), None, Perm::Ask));
        assert!(Perm::ReadOnly < Perm::Ask && Perm::Auto < Perm::All);
    }

    #[test]
    fn stays_in_the_folder() {
        let p = Place::new("paths");
        p.put("notes/a.txt", "a");
        p.put("notes/sub/b.txt", "b");
        p.put("private.txt", "canary");
        let r = p.roots();
        let shown = |t: &str| find(&r, t).map(|s| s.shown);
        for ok in ["notes/a.txt", "a.txt", "./notes/a.txt", "NOTES\\a.txt", "/folders/notes/a.txt", "\"notes/a.txt\""] {
            assert_eq!(shown(ok).as_deref(), Ok("notes/a.txt"), "{ok}");
        }
        assert_eq!(shown(&plain(&r[0].path.join("sub").join("b.txt"))).as_deref(), Ok("notes/sub/b.txt"));
        assert_eq!(shown("notes/new/c.txt").as_deref(), Ok("notes/new/c.txt"));
        let out = plain(&p.0.join("private.txt"));
        for no in ["../private.txt", "notes/../../private.txt", "notes/sub/../../../private.txt", out.as_str(), "/etc/passwd", "C:\\Windows\\win.ini", "//server/share/x"] {
            assert!(shown(no).is_err(), "{no}");
        }
        #[cfg(windows)]
        for no in ["notes/a.txt:hidden", "notes/con", "notes/nul.txt", "notes/a.txt.", "notes/com1"] {
            assert!(shown(no).is_err(), "{no}");
        }
        // two folders: the name is needed, and each has its own
        let two = roots(&[p.0.join("notes"), p.0.join("notes")]);
        assert_eq!(two.iter().map(|d| d.label.as_str()).collect::<Vec<_>>(), ["notes", "notes 2"]);
        assert!(find(&two, "a.txt").is_err() && find(&two, "notes 2/a.txt").is_ok());
        assert!(roots(&[p.0.join("gone")]).is_empty());
    }

    /// (making a link needs no special rights on Linux, and a junction needs none on Windows)
    #[test]
    fn links_that_lead_out_are_refused() {
        let p = Place::new("links");
        p.put("outside/private.txt", "canary");
        let (link, to) = (p.0.join("notes").join("way"), p.0.join("outside"));
        #[cfg(unix)]
        std::os::unix::fs::symlink(&to, &link).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(plain(&link)).arg(plain(&to)).stdout(std::process::Stdio::null()).status().unwrap().success());
        let r = p.roots();
        let no = AtomicBool::new(false);
        assert!(find(&r, "notes/way/private.txt").is_err() && find(&r, "notes/way/new.txt").is_err());
        assert!(!list(&r, &json!({}), &no).unwrap().contains("private"));
        assert!(!search(&r, &json!({"text": "canary"}), &no).unwrap().contains("private.txt"));
        assert!(plan(&r, tools::WRITE, &json!({"path": "notes/way/x.txt", "content": "x"})).is_err());
        assert!(hidden(&r[0].path, &no).is_err());
        #[cfg(windows)]
        std::fs::remove_dir(&link).unwrap(); // (the link, not what it leads to)
    }

    #[test]
    fn files_with_passwords() {
        for yes in [".env", ".env.local", "app/.env", "server.pem", "id_rsa", ".ssh/known_hosts", "my passwords.txt", "credentials.json", ".git/config", "vault.kdbx"] {
            assert!(is_secret(Path::new(yes)), "{yes}");
        }
        for no in [".env.example", "readme.md", "src/password_field.rs", "environment.txt", "keyboard.txt", "config", ""] {
            assert!(!is_secret(Path::new(no)), "{no}");
        }
        assert!(is_touchy(Path::new(".git/hooks/pre-commit")) && !is_touchy(Path::new("src/git.rs")));
        let p = Place::new("secret");
        p.put("notes/.env", "KEY=canary");
        p.put("notes/a.txt", "a canary too");
        let (r, no) = (p.roots(), AtomicBool::new(false));
        let t = search(&r, &json!({"text": "CANARY"}), &no).unwrap();
        assert!(t.contains("notes/a.txt:1: a canary too") && !t.contains("KEY=") && t.contains("1 file that may hold"), "{t}");
        assert_eq!(hidden(&r[0].path, &no).unwrap(), [".env"]);
        assert!(find(&r, ".env").unwrap().secret);
    }

    #[test]
    fn looks_around() {
        let p = Place::new("list");
        p.put("notes/a.txt", "one\ntwo\n");
        p.put("notes/sub/b.md", &"x".repeat(3000));
        p.put("notes/node_modules/x/y.js", "needle");
        std::fs::write(p.0.join("notes/pic.bin"), [0u8, 1, 2, 3]).unwrap();
        let (r, no) = (p.roots(), AtomicBool::new(false));
        let l = list(&r, &json!({}), &no).unwrap();
        assert!(l.starts_with("notes/\n") && l.contains("notes/a.txt (8 B)") && l.contains("notes/sub/b.md (3 KB)") && l.contains("notes/node_modules/ (not listed)") && !l.contains("y.js"), "{l}");
        assert_eq!(list(&r, &json!({"pattern": "*.md"}), &no).unwrap(), "notes/sub/b.md (3 KB)");
        assert_eq!(list(&r, &json!({"pattern": "**/*.md"}), &no).unwrap(), "notes/sub/b.md (3 KB)");
        assert_eq!(list(&r, &json!({"pattern": "*.zip"}), &no).unwrap(), "No files like that.");
        assert!(search(&r, &json!({"text": "needle"}), &no).unwrap().contains("isn't in any"));
        assert_eq!(open(&find(&r, "a.txt").unwrap(), &json!({})).unwrap(), "notes/a.txt (2 lines):\n\none\ntwo");
        assert!(open(&find(&r, "pic.bin").unwrap(), &json!({})).unwrap_err().contains("isn't a text file"));
        assert!(open(&find(&r, "sub").unwrap(), &json!({})).unwrap_err().contains("is a folder"));
        assert!(fits("*.TXT", "a.txt") && fits("a?c*", "abcd") && !fits("a?c", "abcd") && fits("*", "") && !fits("b*", "ab"));
        assert_eq!(decode(b"\xff\xfeh\0i\0".to_vec()).unwrap().text, "hi");
    }

    #[test]
    fn changes_and_puts_back() {
        let p = Place::new("change");
        p.put("notes/a.txt", "one\r\ntwo\r\nthree\r\n");
        let r = p.roots();
        let edit = |old: &str, new: &str| plan(&r, tools::EDIT, &json!({"path": "a.txt", "old_text": old, "new_text": new}));
        let c = edit("two\nthree", "2\nthree").unwrap();
        assert_eq!(c.shown, "  one\n- two\n+ 2\n  three");
        assert_eq!(p.read("notes/a.txt"), "one\r\ntwo\r\nthree\r\n", "nothing happens before it's allowed");
        let (said, u) = carry_out(&r, c).unwrap();
        let u = u.unwrap();
        assert_eq!((said.as_str(), p.read("notes/a.txt").as_str()), ("Changed notes/a.txt.", "one\r\n2\r\nthree\r\n"));
        assert_eq!(u.before.as_ref().unwrap().as_bytes(), b"one\r\ntwo\r\nthree\r\n");
        assert_eq!(u.mark, mark(b"one\r\n2\r\nthree\r\n"));
        assert!(edit("nine", "9").is_err() && edit("e", "E").err().unwrap().contains("times") && edit("2", "2").err().unwrap().contains("nothing would change") && edit("", "x").is_err());
        // changed by someone else while the question waited
        let c = edit("2", "two").unwrap();
        p.put("notes/a.txt", "mine");
        assert!(carry_out(&r, c).err().unwrap().contains("meanwhile") && p.read("notes/a.txt") == "mine");
        // a new one, in a new folder
        let c = plan(&r, tools::WRITE, &json!({"path": "notes/new/b.txt", "content": "hi\n"})).unwrap();
        assert!(c.before.is_none() && c.shown == "+ hi");
        let (said, u) = carry_out(&r, c).unwrap();
        assert!(said == "Made notes/new/b.txt." && u.unwrap().before.is_none() && p.read("notes/new/b.txt") == "hi\n");
        std::fs::write(p.0.join("notes/pic.bin"), [0u8, 1, 2, 3]).unwrap();
        assert!(plan(&r, tools::WRITE, &json!({"path": "pic.bin", "content": "x"})).is_err(), "what isn't text isn't written over");
        for no in ["notes", "notes/new", ""] {
            assert!(plan(&r, tools::DELETE, &json!({"path": no})).is_err(), "{no}");
        }
        assert!(plan(&r, tools::DELETE, &json!({"path": "a.txt"})).unwrap().after.is_none());
    }

    #[test]
    fn shows_only_what_changes() {
        let old: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        let new = old.replace("line 5\n", "line five\n").replace("line 25\n", "");
        let d = diff(&old, &new);
        assert_eq!(d.lines().filter(|l| l.starts_with(['-', '+'])).collect::<Vec<_>>(), ["- line 5", "+ line five", "- line 25"]);
        assert!(d.contains("  …") && !d.contains("line 15") && d.contains("  line 2\n"));
        assert_eq!((diff("", "").as_str(), diff("a", "a\n").as_str()), ("+ (an empty file)", "  (only the end of the last line changes)"));
    }

    #[test]
    fn shared_with_code_to_read_only() {
        assert_eq!(box_name("Meine Notizen (2)"), "Meine_Notizen__2_");
        assert_eq!(mount(Path::new("/a,b"), "/folders/x"), "type=bind,\"source=/a,b\",\"target=/folders/x\",readonly");
        assert_eq!(plain(Path::new(r"\\?\C:\x")), r"C:\x");
        assert_eq!(plain(Path::new(r"\\?\UNC\s\x")), r"\\s\x");
    }

    #[test]
    fn what_can_be_attached() {
        let p = Place::new("attach");
        assert!(attachable(&p.0.join("notes")).is_ok() && attachable(&p.0.join("gone")).is_err());
        let home = PathBuf::from(std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap());
        assert!(attachable(&home).is_err() && attachable(home.ancestors().last().unwrap()).is_err());
        #[cfg(windows)]
        assert!(attachable(Path::new(r"C:\Windows\System32")).is_err());
    }

    #[test]
    fn text_goes_with_the_message() {
        let mut t = SecureText::from_str("look");
        into_text(&mut t, &[TextFile { name: "a.md".into(), text: SecureText::from_str("```\nx\n```\n") }]);
        assert_eq!(t.as_str(), "look\n\nThe file “a.md”:\n\n````text\n```\nx\n```\n````");
    }
}
