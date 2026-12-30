//! Speech recognition on this PC: audio.cpp's server with a small model, on the processor (so the graphics card
//! stays with the chat). QwkChat runs it itself, on a port of its own and only while the microphone (or the voice
//! library) needs it. What's said goes to that server on 127.0.0.1 and nowhere else.
//!
//! Two kinds of model: one that writes each sentence down when it's finished (Parakeet), and one that writes along
//! while you speak (Nemotron streaming).

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::plugins::Tree;
use crate::secure::{SecureBuf, SecureText};
use crate::settings::Settings;
use crate::{App, Bridge, PickItem, attach, server};

const NO_WINDOW: u32 = 0x0800_0000;
/// The server is kept this long after its last use.
pub const LINGER: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    /// its file (or `tray:<id>`: one QwkTray runs)
    pub id: String,
    pub name: String,
    family: &'static str,
    /// it writes along while you speak
    pub live: bool,
}

/// The kinds this app knows how to ask.
fn kind(file: &str) -> Option<(&'static str, &'static str, bool)> {
    let f = file.to_ascii_lowercase();
    if !f.ends_with(".gguf") {
        None
    } else if f.contains("parakeet") {
        Some(("Parakeet", "parakeet_tdt", false))
    } else if f.contains("nemotron") && (f.contains("asr") || f.contains("speech")) {
        Some(("Nemotron streaming", "nemotron_asr", true))
    } else {
        None
    }
}

/// audio.cpp's server: the one chosen, else the one QwkTray uses for voices.
pub fn program(s: &Settings) -> Option<PathBuf> {
    let own = PathBuf::from(&s.ext.hearing_server);
    if !s.ext.hearing_server.is_empty() && own.is_file() { Some(own) } else { server::audio_server() }
}

/// The folder with the models: the one chosen, else `speech-recognition` beside the program's folder.
fn folder(s: &Settings) -> Option<PathBuf> {
    if !s.ext.hearing_folder.is_empty() {
        return Some(PathBuf::from(&s.ext.hearing_folder));
    }
    Some(program(s)?.parent()?.parent()?.join("speech-recognition")).filter(|p| p.is_dir())
}

fn models_in(dir: &Path, deep: u32, out: &mut Vec<Model>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() && deep > 0 {
            models_in(&p, deep - 1, out);
        } else if let Some((name, family, live)) = p.file_name().and_then(|n| kind(&n.to_string_lossy())) {
            out.push(Model { id: p.display().to_string(), name: name.into(), family, live });
        }
    }
}

pub fn models(a: &App) -> Vec<Model> {
    let mut out = Vec::new();
    if program(&a.settings).is_some() {
        if let Some(d) = folder(&a.settings) {
            models_in(&d, 2, &mut out);
        }
    }
    out.sort_by_key(|m| m.name.clone());
    // the tray's, when there are none here (whole sentences only: its gateway has no way to listen along)
    if out.is_empty() {
        out.extend(a.models.iter().filter(|m| m.kind == "hearing").map(|m| Model { id: format!("tray:{}", m.id), name: format!("{} (through QwkTray)", m.name), family: "", live: false }));
    }
    out
}

/// The microphone's other way: no recognition, the chat's model hears the voice itself.
pub const ITSELF: &str = "model";

pub fn direct(a: &App) -> bool {
    a.settings.ext.hearing == ITSELF
}

/// The one that writes down words: the one chosen, else the first.
pub fn chosen(a: &App) -> Option<Model> {
    let mut all = models(a);
    let i = all.iter().position(|m| m.id == a.settings.ext.hearing).unwrap_or(0);
    (!all.is_empty()).then(|| all.swap_remove(i))
}

pub fn sync(a: &mut App) {
    let list = models(a);
    let pick = if direct(a) { ITSELF.to_string() } else { chosen(a).map(|m| m.id).unwrap_or_default() };
    let itself = "What you say goes to the chat's model as sound, so it hears how you say it.\nOnly for models that can hear. With any other model your words are written down.";
    // (what's missing always shows; how it works is under the (?))
    let (note, help) = match (list.is_empty(), program(&a.settings).is_some()) {
        _ if direct(a) => ("", itself),
        (false, _) => ("", "Nothing you say leaves this PC.\nRuns on the processor, only while the microphone is on.\nParakeet is the most accurate; it writes whole sentences.\nNemotron shows the words while you speak."),
        (true, true) => ("No recognition model found.\nGet Parakeet TDT or Nemotron ASR streaming as GGUF files (audio.cpp's Hugging Face page has both, about 1 GB each) and choose their folder.", ""),
        (true, false) => ("Needs audio.cpp's audiocpp_server.exe and a recognition model (Parakeet TDT or Nemotron ASR streaming, as GGUF).\nChoose the program below, under Recognition program.", ""),
    };
    let mut items: Vec<PickItem> = list.iter().map(|m| PickItem { id: m.id.as_str().into(), name: m.name.as_str().into(), note: if m.live { "words appear while you speak" } else { "whole sentences, most accurate" }.into() }).collect();
    items.push(PickItem { id: ITSELF.into(), name: "The chat's model itself".into(), note: "hears your voice, not just the words".into() });
    let b = a.ui.global::<Bridge>();
    b.set_can_dictate(!list.is_empty());
    b.set_can_mic(!list.is_empty() || direct(a));
    b.set_hearing_items(ModelRc::new(VecModel::from(items)));
    b.set_hearing(pick.into());
    b.set_hearing_note(note.into());
    b.set_hearing_help(help.into());
    b.set_hearing_server(program(&a.settings).map(|p| p.display().to_string()).unwrap_or_default().into());
}

pub fn set(a: &mut App, id: &str) {
    a.settings.ext.hearing = id.to_string();
    let _ = a.settings.save();
    crate::talk::mic_off(a);
    sync(a);
}

pub fn pick_folder(a: &mut App) {
    // (any model file in it says which folder is meant)
    let file = attach::open_dialog(crate::window_handle(a), "A speech recognition model in that folder", "Models (GGUF)\0*.gguf\0\0", false).into_iter().next();
    if let Some(dir) = file.as_ref().and_then(|f| f.parent()) {
        a.settings.ext.hearing_folder = dir.display().to_string();
        a.settings.ext.hearing = file.unwrap().display().to_string();
        let _ = a.settings.save();
        sync(a);
    }
}

pub fn pick_server(a: &mut App) {
    if let Some(p) = attach::open_dialog(crate::window_handle(a), "audio.cpp's server", "audiocpp_server\0audiocpp_server*.exe\0\0", false).into_iter().next() {
        a.settings.ext.hearing_server = p.display().to_string();
        let _ = a.settings.save();
        sync(a);
    }
}

// ---- the server -----------------------------------------------------------------------------------------------

/// A recognition model that's ready: our own process (it ends with this), or the tray's.
pub struct Server {
    pub port: u16,
    model: Model,
    /// (dropping it ends the process)
    _tree: Option<Tree>,
    child: Option<std::process::Child>,
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(c) = self.child.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// The one running, shared with the threads that use it.
pub type Slot = Arc<Mutex<Option<Server>>>;

fn start(exe: &Path, m: &Model) -> Result<Server, String> {
    let port = TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();
    let threads = std::thread::available_parallelism().map(|n| n.get() / 2).unwrap_or(4).clamp(2, 6).to_string();
    let mut child = std::process::Command::new(exe)
        .args(["--model", &m.id, "--family", m.family, "--task", "asr", "--mode", if m.live { "streaming" } else { "offline" }, "--model-id", "hearing", "--backend", "cpu", "--threads", &threads])
        .args(["--host", "127.0.0.1", "--port", &port.to_string(), "--no-ui"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(NO_WINDOW)
        .spawn()
        .map_err(|e| format!("the recognition program didn't start ({e})"))?;
    let tree = Tree::new(&child);
    let until = Instant::now() + Duration::from_secs(60);
    while !server::answers(port) {
        if let Ok(Some(_)) = child.try_wait() {
            return Err("the recognition program stopped while loading the model".into());
        }
        if Instant::now() > until {
            let _ = child.kill();
            let _ = child.wait();
            return Err("the recognition model took too long to load".into());
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    Ok(Server { port, model: m.clone(), _tree: tree, child: Some(child) })
}

/// On a worker thread: have `m` running, and say on which port.
pub fn ready(slot: &Slot, exe: Option<PathBuf>, gateway: Option<u16>, m: &Model) -> Result<u16, String> {
    let mut s = slot.lock().unwrap();
    if let Some(x) = s.as_mut() {
        let alive = x.child.as_mut().is_none_or(|c| matches!(c.try_wait(), Ok(None)));
        if x.model == *m && alive {
            return Ok(x.port);
        }
    }
    *s = None;
    let new = if m.family.is_empty() {
        Server { port: gateway.ok_or("QwkTray's gateway isn't running")?, model: m.clone(), _tree: None, child: None }
    } else {
        start(&exe.ok_or("audio.cpp's server wasn't found")?, m)?
    };
    let port = new.port;
    *s = Some(new);
    Ok(port)
}

/// End the server (not while a thread is starting one).
pub fn close(slot: &Slot) {
    if let Ok(mut s) = slot.try_lock() {
        *s = None;
    }
}

/// Write down what's said in 16 kHz mono sound.
pub fn transcribe(port: u16, m: &Model, wav: &SecureBuf) -> Result<SecureText, String> {
    let id = m.id.strip_prefix("tray:").unwrap_or("hearing");
    let (ctype, body) = server::form(&[("model", id), ("response_format", "json")], Some(("file", wav)));
    let out = server::post(port, "/v1/audio/transcriptions", &ctype, body.as_bytes(), Duration::from_secs(120), None)?;
    let v: Value = serde_json::from_slice(out.as_bytes()).map_err(|_| "its answer wasn't readable".to_string())?;
    Ok(tidy(v["text"].as_str().unwrap_or("")))
}

/// One space between words; nothing for the bare noises recognition makes of breath and clicks.
fn tidy(t: &str) -> SecureText {
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let bare = t.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    SecureText::from_str(if matches!(bare.as_str(), "" | "mm" | "mhm" | "hm" | "hmm" | "uh" | "um") { "" } else { &t })
}

/// A sentence being written down while it's spoken.
pub struct Live {
    s: TcpStream,
    reader: Option<std::thread::JoinHandle<Option<SecureText>>>,
}

impl Live {
    /// `along`: what's understood so far, each time it grows.
    pub fn open(port: u16, along: impl Fn(&str) + Send + 'static) -> Option<Live> {
        let mut s = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_secs(2)).ok()?;
        s.set_write_timeout(Some(Duration::from_secs(5))).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(75))).ok()?;
        s.write_all(format!("POST /v1/audio/transcriptions/live?model=hearing HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\n\r\n").as_bytes()).ok()?;
        let back = s.try_clone().ok()?;
        let reader = crate::seats::spawn(move || {
            let mut r = BufReader::new(back);
            let mut line = String::new();
            let mut text = SecureText::new();
            loop {
                line.clear();
                if r.read_line(&mut line).ok()? == 0 {
                    return None;
                }
                let Some(v) = line.trim().strip_prefix("data:").and_then(|d| serde_json::from_str::<Value>(d.trim()).ok()) else { continue };
                match v["type"].as_str() {
                    Some("transcript.text.delta") => {
                        text.push_str(v["delta"].as_str().unwrap_or(""));
                        along(text.as_str().trim());
                    }
                    Some("transcript.text.done") => return Some(tidy(v["text"].as_str().unwrap_or(text.as_str()))),
                    _ => {}
                }
            }
        });
        Some(Live { s, reader: Some(reader) })
    }

    pub fn send(&mut self, pcm: &[u8]) -> bool {
        self.s.write_all(format!("{:x}\r\n", pcm.len()).as_bytes()).and_then(|_| self.s.write_all(pcm)).and_then(|_| self.s.write_all(b"\r\n")).is_ok()
    }

    /// It's all said: the whole sentence (None: the connection broke).
    pub fn finish(mut self) -> Option<SecureText> {
        self.s.write_all(b"0\r\n\r\n").ok()?;
        self.reader.take()?.join().ok()?
    }
}

/// Write down one recording, then hand the words to the window's thread.
pub fn once(a: &mut App, wav: SecureBuf, then: impl FnOnce(&mut App, Result<SecureText, String>) + Send + 'static) {
    let Some(m) = chosen(a) else {
        then(a, Err("no speech recognition model was found (Settings › Pictures & voice › Microphone).".into()));
        return;
    };
    let (slot, exe, gw) = (a.hearing.clone(), program(&a.settings), a.gateway);
    crate::seats::spawn(move || {
        let r = ready(&slot, exe, gw, &m).and_then(|port| transcribe(port, &m, &wav));
        crate::later(move |a| {
            crate::talk::linger(a);
            then(a, r);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_are_told_by_their_files() {
        assert_eq!(kind("parakeet-tdt-0.6b-v3-q8_0.gguf").map(|k| (k.1, k.2)), Some(("parakeet_tdt", false)));
        assert_eq!(kind("nemotron-3.5-asr-streaming-0.6b-q8_0.gguf").map(|k| (k.1, k.2)), Some(("nemotron_asr", true)));
        assert!(kind("nemotron-bolt-Q4_K_M.gguf").is_none() && kind("parakeet.txt").is_none());
        assert_eq!((tidy(" Good evening.  Could you ").as_str(), tidy("Mm.").as_str(), tidy("Um, yes").as_str()), ("Good evening. Could you", "", "Um, yes"));
    }

    /// With the real program: `QWK_ASR="server.exe|model.gguf|16k-mono.wav" cargo test hears -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn hears() {
        let v = std::env::var("QWK_ASR").unwrap();
        let [exe, model, wav] = v.split('|').collect::<Vec<_>>()[..] else { panic!("three parts") };
        let (name, family, live) = kind(Path::new(model).file_name().unwrap().to_str().unwrap()).unwrap();
        let m = Model { id: model.into(), name: name.into(), family, live };
        let slot = Slot::default();
        let t = Instant::now();
        let port = ready(&slot, Some(exe.into()), None, &m).unwrap();
        println!("{name}: up in {:?}", t.elapsed());
        let mut raw = SecureBuf::new();
        raw.extend(&std::fs::read(wav).unwrap());
        let wav = crate::clip::mono(&crate::clip::playable(raw).unwrap(), crate::sound::MIC_RATE);
        let t = Instant::now();
        println!("whole: {:?} in {:?}", transcribe(port, &m, &wav).unwrap().as_str(), t.elapsed());
        if live {
            let parts = Arc::new(Mutex::new(Vec::new()));
            let p = parts.clone();
            let t = Instant::now();
            let mut l = Live::open(port, move |s| p.lock().unwrap().push((t.elapsed(), s.len()))).unwrap();
            for c in wav.as_bytes()[crate::clip::HEAD..].chunks(3200) {
                assert!(l.send(c));
                std::thread::sleep(Duration::from_millis(100));
            }
            let t2 = Instant::now();
            let whole = l.finish().unwrap();
            let (took, parts) = (t2.elapsed(), parts.lock().unwrap());
            println!("live: {:?}, {} growing texts, the first after {:?}, the end {:?} after the last sound", whole.as_str(), parts.len(), parts[0].0, took);
        }
        close(&slot);
        assert!(!server::answers(port));
    }
}
