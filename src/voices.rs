//! Voices. A voice model asked with only a description makes up a new speaker each time, which is why every sentence
//! could sound like someone else. Here a voice is a short **sample** instead, sent along with each sentence:
//!
//! - the library (`voices\<id>.wav` and `.json` beside the settings, plain files): voices made from a description
//!   and kept, or recordings the user added;
//! - a voice that is only described (an agent's "Sounds like"): its sample is made once from the description, with
//!   a fixed seed so it's the same every time, and kept in memory.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::clip::{self, Clip};
use crate::secure::SecureBuf;
use crate::crop::Crop;
use crate::{audio, server};
use crate::{App, Bridge, PickItem, VoiceItem, VoiceTake, attach, banner, extensions, flash, hearing, settings, sound, swap};

/// What a new voice says as its sample: long enough to know a speaker by, in an even tone.
const SAMPLE_TEXT: &str = "Hello, it's good to hear from you. I was just thinking about that walk along the river last week, before the rain came in. We should do it again soon.";
/// The voice when nothing at all is said about it.
const PLAIN_VOICE: &str = "A clear, natural, friendly adult voice, close to the microphone, unhurried.";
/// The second voice of a scene when neither agent has one of its own.
pub const OTHER_VOICE: &str = "A deep, relaxed older man's voice, close to the microphone, a little gravelly.";
const DESIGN_SEED: u64 = 42;
/// A recording longer than this only slows every sentence down.
const MAX_SECS: f64 = 30.0;
/// The picked part of a recording, among the things that can be played.
const PART: &str = "part:";

pub struct Voice {
    pub id: String,
    pub name: String,
    pub about: String,
    pub recorded: bool,
    pub secs: f64,
    /// kept with the saved chats, or in one of their folders, instead of as plain files
    pub vault: bool,
    pub folder: u64,
}

impl Voice {
    fn sealed(&self) -> bool {
        self.vault || self.folder != 0
    }

    /// As [`crate::choices::places`] names it.
    fn place(&self) -> String {
        if self.folder != 0 { format!("{:016x}", self.folder) } else if self.vault { "vault".into() } else { String::new() }
    }
}

/// The samples of voices that aren't plain files, while they're unlocked (locked memory, never written plain).
static SEALED: Mutex<Option<HashMap<String, Sample>>> = Mutex::new(None);

fn hold(id: &str, s: Option<Sample>) {
    let mut g = SEALED.lock().unwrap();
    let m = g.get_or_insert_default();
    match s {
        Some(s) => m.insert(id.to_string(), s),
        None => m.remove(id),
    };
}

fn dir() -> PathBuf {
    settings::app_dir().join("voices")
}

fn good_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.chars().all(|c| c.is_ascii_alphanumeric())
}

pub fn load() -> Vec<Voice> {
    let Ok(rd) = std::fs::read_dir(dir()) else { return Vec::new() };
    let mut out: Vec<Voice> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            (p.extension()? == "json").then_some(())?;
            let id = p.file_stem()?.to_str()?.to_string();
            let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).ok()?).ok()?;
            (good_id(&id) && p.with_extension("wav").is_file()).then(|| Voice {
                name: v["name"].as_str().filter(|n| !n.trim().is_empty()).unwrap_or(&id).to_string(),
                about: v["about"].as_str().unwrap_or("").to_string(),
                recorded: v["recorded"].as_bool().unwrap_or(false),
                secs: v["secs"].as_f64().unwrap_or(0.0),
                vault: false,
                folder: 0,
                id,
            })
        })
        .collect();
    out.sort_by_key(|v| v.name.to_lowercase());
    out
}

/// A voice's sound, and the words said in it.
#[derive(Clone)]
pub struct Sample {
    pub wav: SecureBuf,
    pub words: String,
}

fn sample(id: &str) -> Result<Sample, String> {
    if !good_id(id) {
        return Err("that voice has an odd name".into());
    }
    if let Some(s) = SEALED.lock().unwrap().as_ref().and_then(|m| m.get(id)) {
        return Ok(s.clone());
    }
    let gone = |_| "that voice is locked, or not in the library anymore".to_string();
    let v: Value = serde_json::from_str(&std::fs::read_to_string(dir().join(format!("{id}.json"))).map_err(gone)?).map_err(|_| "that voice's file is damaged".to_string())?;
    let bytes = std::fs::read(dir().join(format!("{id}.wav"))).map_err(gone)?;
    let mut wav = SecureBuf::with_capacity(bytes.len());
    wav.extend(&bytes);
    Ok(Sample { wav: clip::playable(wav)?, words: v["words"].as_str().unwrap_or("").to_string() })
}

fn new_id() -> String {
    let mut b = [0u8; 6];
    let _ = getrandom::fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// An id [`new_id`] made (and not a name the voice model knows).
fn looks_kept(v: &str) -> bool {
    v.len() == 12 && v.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

/// Write it as plain files.
fn keep(id: String, name: &str, about: &str, recorded: bool, s: &Sample) -> Result<String, String> {
    let io = |e: std::io::Error| format!("The voice couldn't be saved ({e}).");
    std::fs::create_dir_all(dir()).map_err(io)?;
    std::fs::write(dir().join(format!("{id}.wav")), s.wav.as_bytes()).map_err(io)?;
    let v = json!({ "name": name, "about": about, "words": s.words, "recorded": recorded, "secs": Clip { wav: s.wav.clone() }.secs() });
    std::fs::write(dir().join(format!("{id}.json")), serde_json::to_string_pretty(&v).unwrap()).map_err(io)?;
    Ok(id)
}

// ---- voices kept with the saved chats, or in one of their folders ----------------------------------------------

/// `{"voices":[…]}`, sound included, built in locked memory.
fn sealed_json(list: &[(Voice, Sample)]) -> SecureBuf {
    let mut b = SecureBuf::with_capacity(256 + list.iter().map(|v| v.1.wav.len() * 4 / 3 + 1024).sum::<usize>());
    b.extend(b"{\"voices\":[");
    for (i, (v, s)) in list.iter().enumerate() {
        if i > 0 {
            b.push(b',');
        }
        for (key, text) in [("{\"id\":", v.id.as_str()), (",\"name\":", &v.name), (",\"about\":", &v.about), (",\"words\":", &s.words)] {
            b.extend(key.as_bytes());
            crate::api::json_str(&mut b, text);
        }
        b.extend(format!(",\"recorded\":{},\"secs\":{},\"wav\":\"", v.recorded, v.secs).as_bytes());
        attach::base64_into(s.wav.as_bytes(), &mut b);
        b.extend(b"\"}");
    }
    b.extend(b"]}");
    b
}

fn from_sealed(json: &[u8], vault: bool, folder: u64) -> Result<Vec<(Voice, Sample)>, String> {
    use base64::Engine;
    let v: Value = serde_json::from_slice(json).map_err(|_| "the file they're in is damaged".to_string())?;
    let mut out = Vec::new();
    for x in v["voices"].as_array().into_iter().flatten() {
        let t = |k: &str| x[k].as_str().unwrap_or("").to_string();
        let id = t("id");
        let mut raw = base64::engine::general_purpose::STANDARD.decode(x["wav"].as_str().unwrap_or("")).map_err(|_| "the file they're in is damaged".to_string())?;
        let mut wav = SecureBuf::with_capacity(raw.len());
        wav.extend(&raw);
        zeroize::Zeroize::zeroize(&mut raw);
        if good_id(&id) {
            out.push((Voice { name: t("name"), about: t("about"), recorded: x["recorded"].as_bool().unwrap_or(false), secs: x["secs"].as_f64().unwrap_or(0.0), vault, folder, id }, Sample { wav, words: t("words") }));
        }
    }
    Ok(out)
}

/// Read the ones in `folder` (0: with the saved chats), change them, and write them back. Nothing is written when they
/// can't be read, so none is lost.
fn change_sealed(a: &App, folder: u64, f: impl FnOnce(&mut Vec<(Voice, Sample)>)) -> Result<(), String> {
    crate::choices::with_vault(a, |v| {
        let mut list = match v.load_voices(folder).map_err(|e| e.to_string())? {
            Some(j) => from_sealed(j.as_bytes(), folder == 0, folder)?,
            None => Vec::new(),
        };
        f(&mut list);
        v.save_voices(folder, (!list.is_empty()).then(|| sealed_json(&list))).map_err(|e| e.to_string())
    })
    .unwrap_or(Err("the saved chats are locked".into()))
}

/// The saved chats, or a folder of them, were opened: its voices are here again.
pub fn load_sealed(a: &mut App, folder: u64) {
    drop_sealed(a, folder);
    let r = crate::choices::with_vault(a, |v| match v.load_voices(folder) {
        Ok(Some(j)) => from_sealed(j.as_bytes(), folder == 0, folder),
        Ok(None) => Ok(Vec::new()),
        Err(e) => Err(e.to_string()),
    });
    match r {
        Some(Ok(l)) => {
            for (v, s) in l {
                hold(&v.id, Some(s));
                a.voices.list.push(v);
            }
        }
        Some(Err(e)) => crate::banner(a, "error", &format!("The voices kept with the saved chats couldn't be read ({e}).")),
        None => {}
    }
    a.voices.list.sort_by_key(|v| v.name.to_lowercase());
    sync(a);
}

/// A folder was locked (0: the saved chats, and with them every folder): its voices are forgotten.
pub fn drop_sealed(a: &mut App, folder: u64) {
    let goes = |v: &Voice| if folder == 0 { v.vault } else { v.folder == folder };
    for v in a.voices.list.iter().filter(|v| goes(v)) {
        hold(&v.id, None);
    }
    a.voices.list.retain(|v| !goes(v));
    sync(a);
}

pub fn forget_sealed(a: &mut App) {
    stop(a);
    a.voices.list.retain(|v| !v.sealed());
    *SEALED.lock().unwrap() = None;
    sync(a);
}

/// Put a voice (a new one, or one from another place) where `place` says.
fn put(a: &mut App, v: Voice, s: &Sample, place: &str) -> Result<(), String> {
    let folder = if place == "vault" || place.is_empty() { 0 } else { crate::parse_id(place).map(|c| c.0).ok_or("that folder is gone")? };
    if place.is_empty() {
        return keep(v.id, &v.name, &v.about, v.recorded, s).map(|_| ());
    }
    let id = v.id.clone();
    change_sealed(a, folder, |l| {
        l.retain(|x| x.0.id != id);
        l.push((Voice { vault: folder == 0, folder, ..v }, s.clone()));
    })
}

/// Take a voice away from where it is.
fn take_away(a: &App, id: &str, vault: bool, folder: u64) -> Result<(), String> {
    if vault || folder != 0 {
        return change_sealed(a, folder, |l| l.retain(|x| x.0.id != id));
    }
    // (overwritten before it's deleted, as far as the disk allows)
    for ext in ["json", "wav"] {
        crate::vault::shred(&dir().join(format!("{id}.{ext}")));
    }
    if dir().join(format!("{id}.wav")).exists() { Err("its plain file couldn't be deleted".into()) } else { Ok(()) }
}

/// Keep a voice somewhere else: as plain files, encrypted with the saved chats, or in a folder of them.
pub fn set_place(a: &mut App, id: &str, place: &str) {
    error(a, "");
    let Some(v) = a.voices.list.iter().find(|v| v.id == id).filter(|v| v.place() != place) else { return };
    let (vault, folder) = (v.vault, v.folder);
    let copy = Voice { id: v.id.clone(), name: v.name.clone(), about: v.about.clone(), ..*v };
    // (in the new place first: it's never in neither)
    let r = sample(id).and_then(|s| put(a, copy, &s, place)).and_then(|_| take_away(a, id, vault, folder));
    if let Err(e) = r {
        error(a, &format!("It couldn't be moved: {e}."));
    }
    reload(a);
}

/// An open folder is being deleted: its voices go to the saved chats' own.
pub fn leave_folder(a: &mut App, folder: u64) -> Result<(), String> {
    let ids: Vec<String> = a.voices.list.iter().filter(|v| v.folder == folder && folder != 0).map(|v| v.id.clone()).collect();
    for id in ids {
        let s = sample(&id)?;
        let v = a.voices.list.iter().find(|v| v.id == id).unwrap();
        let copy = Voice { id: id.clone(), name: v.name.clone(), about: v.about.clone(), ..*v };
        put(a, copy, &s, "vault")?;
    }
    Ok(())
}

// ---- which voice speaks ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum Who {
    /// of the library, by id
    Library(String),
    /// made from these words
    Described(String),
    /// one the voice model knows by name (typed after `/speak --voice`, or from before the library)
    Server(String),
}

/// One place that can say how to sound: a library voice (or a name), and words.
pub struct Say<'a> {
    pub voice: &'a str,
    pub style: &'a str,
}

/// The voice, and how to deliver it, from the first place that says anything (`from`: the chat, its agent,
/// Settings). `style` is asked for this once: with a voice that's kept it's the delivery, otherwise it describes the
/// speaker.
pub fn choose(from: &[Say], style: Option<&str>, known: &dyn Fn(&str) -> bool) -> (Who, String) {
    let style = style.unwrap_or("").trim();
    let at = from.iter().find(|s| !s.voice.is_empty() || !s.style.trim().is_empty());
    let own = at.map(|s| s.style.trim()).unwrap_or("");
    match at.map(|s| s.voice).filter(|v| !v.is_empty()) {
        Some(v) => {
            let delivery = if style.is_empty() { own } else { style }.to_string();
            (if known(v) || looks_kept(v) { Who::Library(v.to_string()) } else { Who::Server(v.to_string()) }, delivery)
        }
        None => {
            let about = if style.is_empty() { own } else { style };
            (Who::Described(if about.is_empty() { PLAIN_VOICE } else { about }.to_string()), String::new())
        }
    }
}

/// Samples made from a description in this window, by voice model and words.
pub type Designed = Arc<Mutex<HashMap<(String, String), Sample>>>;

/// How a voice model takes its sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Backend {
    Breeze,
    Drama,
    /// unknown: only a name and words
    Plain,
}

pub fn backend(model: &str) -> Backend {
    match server::voice_backend(model).as_str() {
        "breeze" => Backend::Breeze,
        "audiocpp" => Backend::Drama,
        _ if model.contains("breeze") => Backend::Breeze,
        _ if model.contains("drama") => Backend::Drama,
        _ => Backend::Plain,
    }
}

/// The sounds a voice model makes when they stand in the text, and how each writes them: (round) for Breeze,
/// [square] for Drama.
const SOUNDS: [&str; 7] = ["laugh", "chuckle", "sigh", "cough", "gasp", "clears throat", "breath"];
/// What Breeze knows of them (the others would be read out).
const BREEZE_SOUNDS: [&str; 4] = ["laugh", "sigh", "cough", "clears throat"];

/// The sound a direction names ("laughs softly" is a laugh).
fn sound_in(t: &str) -> Option<&'static str> {
    let t = t.to_lowercase();
    let has = |x: &str| t.split(|c: char| !c.is_alphabetic()).any(|w| w.starts_with(x));
    [("laugh", "laugh"), ("giggl", "laugh"), ("chuckl", "chuckle"), ("sigh", "sigh"), ("cough", "cough"), ("gasp", "gasp")]
        .into_iter()
        .find(|(stem, _)| has(stem))
        .map(|(_, s)| s)
        .or_else(|| (has("throat") && has("clear")).then_some("clears throat"))
}

/// The end of a [direction] that starts at `t`'s first character: a few words, nothing that looks like code or a list.
fn direction(t: &str) -> Option<usize> {
    let end = t.find(']')?;
    let inner = t[1..end].trim();
    let words = !inner.is_empty() && inner.chars().count() <= 120 && inner.chars().all(|c| c.is_alphanumeric() || c.is_whitespace() || ",.'’!?;:-–—…\"".contains(c));
    (words && !t[end + 1..].starts_with(['(', '['])).then_some(end + 1)
}

/// `text` as this model wants it, and whether a sound tag is in it. A [direction] is acted by Drama; the others would
/// read it out, so for them it becomes the sound it names, or goes.
pub fn tagged(text: &str, b: Backend) -> (String, bool) {
    let mut out = text.to_string();
    let mut any = false;
    for s in SOUNDS {
        for t in [format!("({s})"), format!("[{s}]"), format!("({s}s)"), format!("[{s}s]")] {
            if out.contains(&t) {
                let to = match b {
                    Backend::Breeze if BREEZE_SOUNDS.contains(&s) => format!("({s})"),
                    Backend::Breeze if s == "chuckle" => "(laugh)".into(),
                    Backend::Drama => format!("[{s}]"),
                    _ => String::new(),
                };
                any |= !to.is_empty();
                out = out.replace(&t, &to);
            }
        }
    }
    if b != Backend::Drama && out.contains('[') {
        let mut clean = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(i) = rest.find('[') {
            clean.push_str(&rest[..i]);
            // (a[0] is code, not a direction)
            let end = if clean.ends_with(|c: char| c.is_alphanumeric() || c == ']') { None } else { direction(&rest[i..]) };
            let Some(n) = end else {
                clean.push('[');
                rest = &rest[i + 1..];
                continue;
            };
            let sound = if b == Backend::Breeze { sound_in(&rest[i..i + n]).map(|s| if s == "chuckle" { "laugh" } else { s }).filter(|s| BREEZE_SOUNDS.contains(s)) } else { None };
            rest = &rest[i + n..];
            match sound {
                Some(s) => {
                    clean.push_str(&format!("({s})"));
                    any = true;
                }
                // (no gap where it stood)
                None if clean.is_empty() || clean.ends_with(char::is_whitespace) => rest = rest.trim_start_matches(' '),
                None => {}
            }
        }
        clean.push_str(rest);
        out = clean;
    }
    (out.trim().to_string(), any)
}

/// *Actions between stars* at the start of a sentence, as [directions]: they aren't said either. (Markdown, before
/// its stars are taken off; a word that's only stressed stays.)
pub fn actions(md: &str) -> String {
    const ALONE: [&str; 24] = ["smiles", "grins", "nods", "whispers", "pauses", "shrugs", "winks", "laughs", "sighs", "giggles", "chuckles", "gasps", "coughs", "frowns", "blushes", "smirks", "groans", "yawns", "sniffs", "sobs", "whispering", "laughing", "sighing", "smiling"];
    const NOT: [&str; 14] = ["always", "this", "yes", "was", "is", "his", "its", "as", "us", "perhaps", "sometimes", "does", "has", "anything"];
    let mut out = String::with_capacity(md.len());
    let mut rest = md;
    while let Some(i) = rest.find('*') {
        out.push_str(&rest[..i]);
        let stars = rest[i..].len() - rest[i..].trim_start_matches('*').len();
        let t = &rest[i + stars..];
        let starts = out.trim_end().is_empty() || out.ends_with('\n') || (out.ends_with(' ') && out.trim_end().ends_with(['.', '!', '?', '…', '"', '”', ',', ']']));
        let end = t.find('*').filter(|_| stars == 1 && starts && t.starts_with(char::is_lowercase));
        let act = end.map(|e| &t[..e]).filter(|x| x.len() <= 120 && !x.contains('\n') && !t[x.len() + 1..].starts_with('*')).filter(|x| {
            let first = x.split_whitespace().next().unwrap_or("");
            if x.trim().contains(' ') { !NOT.contains(&first) && (first.ends_with('s') || first.ends_with("ing") || first.ends_with("ly")) } else { ALONE.contains(&x.trim().trim_end_matches(['.', ',', '…'])) }
        });
        match act {
            Some(x) => {
                out.push('[');
                out.push_str(x.trim());
                out.push(']');
                rest = &t[x.len() + 1..];
            }
            None => {
                out.push_str(&rest[i..i + stars]);
                rest = t;
            }
        }
    }
    out.push_str(rest);
    out
}

/// What a model is told in a spoken chat, in parts: how to talk (in a chat, or in a scene), then what the voice model
/// can do. (key, the name in Settings, the text unless the user changed it.) The last three are where a voice model's
/// own instructions start from: those have the key `model:<its id>`.
pub const NOTES: [(&str, &str, &str); 5] = [
    ("talk", "Conversation", "This is a spoken conversation: your reply is read aloud by a voice model, and the user may be speaking to you. Talk the way people do: usually one to three short sentences, plain words, contractions, and a question back when it helps. No lists, headings, tables, emoji, links or other formatting, and write numbers and symbols the way they're said."),
    ("scene", "Theater", "Your lines are said out loud by a voice model. Write only the words you say, the way people talk: plain words, contractions, no lists, emoji, links or formatting, and numbers and symbols the way they're said."),
    ("breeze", "Added for Breeze", "Everything you write is heard, so never write actions, descriptions or stage directions, and never use [square brackets] or *stars*. The only exceptions are these four sounds, in round brackets exactly like this, where one really fits: (laugh), (sigh), (cough), (clears throat)."),
    ("drama", "Added for Drama", "Where it really fits you may write a sound or a direction in square brackets and it will be acted: [laugh], [sigh], [breath], [whispering], [excited]. Write no other actions or descriptions, and no *stars*."),
    ("other", "Added for other voices", "Everything you write is heard, so never write actions, descriptions, sounds or stage directions, in brackets or between *stars*."),
];

const MODEL: &str = "model:";

fn usual(part: &str) -> &'static str {
    let key = match part.strip_prefix(MODEL).map(backend) {
        None => part,
        Some(Backend::Breeze) => "breeze",
        Some(Backend::Drama) => "drama",
        Some(_) => "other",
    };
    NOTES.iter().find(|n| n.0 == key).map_or("", |n| n.2)
}

/// A part as it counts now: the user's text, or the usual one.
fn text_of<'a>(part: &str, own: &'a BTreeMap<String, String>) -> &'a str {
    // (these texts were kept for a kind of voice model once, not for each)
    let kind = || own.get(NOTES.iter().find(|n| n.2 == usual(part))?.0).filter(|_| part.starts_with(MODEL));
    own.get(part).or_else(kind).map_or(usual(part), |t| t.as_str())
}

/// How to write for this voice model.
pub fn rule<'a>(model: &str, own: &'a BTreeMap<String, String>) -> &'a str {
    text_of(&format!("{MODEL}{model}"), own)
}

/// What the model is told about speaking, in a chat that's spoken (`scene`: it plays a part in one). `own`: the parts
/// the user wrote.
pub fn note(model: Option<&str>, scene: bool, own: &BTreeMap<String, String>) -> String {
    let parts = [text_of(if scene { "scene" } else { "talk" }, own), model.map_or(usual("other"), |m| rule(m, own))];
    parts.into_iter().map(str::trim).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Settings: every voice model's instructions and the ones for spoken chats, and the one being looked at.
pub fn sync_notes(a: &App) {
    let b = a.ui.global::<Bridge>();
    let own = &a.settings.ext.talk_notes;
    let changed = |k: &str| text_of(k, own) != usual(k);
    let item = |id: String, name: &str| PickItem { note: if changed(&id) { "changed" } else { "" }.into(), id: id.into(), name: name.into() };
    let mut items: Vec<PickItem> = slint::Model::iter(&b.get_ext_voice_items()).filter(|v| !v.id.is_empty()).map(|v| item(format!("{MODEL}{}", v.id), &v.name)).collect();
    let models = !items.is_empty();
    items.push(item("talk".into(), "Every spoken chat"));
    if a.settings.ext.theater {
        items.push(item("scene".into(), "Theater"));
    }
    // (at first: the voice model in use)
    let mut part = b.get_note_part();
    if !items.iter().any(|i| i.id == part) {
        let used = crate::extensions::voice_model(a, None).map(|m| format!("{MODEL}{m}")).unwrap_or_default();
        part = items.iter().find(|i| i.id == used.as_str()).unwrap_or(&items[0]).id.clone();
        if models {
            b.set_note_part(part.clone());
        }
    }
    b.set_note_parts(ModelRc::new(VecModel::from(items)));
    b.set_note_changed(changed(&part));
    let text = text_of(&part, own);
    if b.get_note_text().as_str() != text {
        b.set_note_text(text.into());
    }
}

/// The user rewrote a part (`None`: back to the usual text). It counts from the next message.
pub fn set_note(a: &mut App, part: &str, text: Option<&str>) {
    let usual = usual(part);
    if usual.is_empty() {
        return;
    }
    let own = &mut a.settings.ext.talk_notes;
    own.remove(part);
    let text = text.unwrap_or(usual);
    // (what it falls back to may be another text of the user's)
    if text_of(part, own) != text {
        own.insert(part.to_string(), text.to_string());
    }
    if let Err(e) = a.settings.save() {
        flash(a, &format!("The settings couldn't be saved ({e})."));
    }
    sync_notes(a);
}

pub struct Speech<'a> {
    pub port: u16,
    pub model: &'a str,
    pub who: &'a Who,
    pub delivery: &'a str,
}

/// The sample every sentence is spoken like, made now if it's a described voice that has none yet.
pub fn sample_for(s: &Speech, designed: &Designed, cancel: &AtomicBool, say: &dyn Fn(&str)) -> Result<Option<Sample>, String> {
    let b = backend(s.model);
    match s.who {
        Who::Server(_) => Ok(None),
        _ if b == Backend::Plain => Ok(None),
        Who::Library(id) => sample(id).map(Some),
        Who::Described(about) => {
            let key = (s.model.to_string(), about.clone());
            if let Some(x) = designed.lock().unwrap().get(&key) {
                return Ok(Some(x.clone()));
            }
            say("Finding the voice…");
            let x = design(s.port, s.model, about, SAMPLE_TEXT, DESIGN_SEED, cancel)?;
            designed.lock().unwrap().insert(key, x.clone());
            Ok(Some(x))
        }
    }
}

/// Make a speaker from a description: the sample sentences, said by whoever the model comes up with for this seed.
fn design(port: u16, model: &str, about: &str, words: &str, seed: u64, cancel: &AtomicBool) -> Result<Sample, String> {
    let body = match backend(model) {
        Backend::Drama => json!({ "model": model, "input": format!("[{}] {words}", about.replace(['[', ']'], "")), "response_format": "wav", "seed": seed }),
        _ => json!({ "model": model, "input": words, "instructions": about, "response_format": "wav", "seed": seed, "cfg_scale": 1.5 }),
    };
    let wav = server::gateway_post(port, "/v1/audio/speech", body.to_string().as_bytes(), Duration::from_secs(600), Some(cancel))?;
    // (a voice is spoken like its sample and the words in it, so these are kept with it)
    Ok(Sample { wav: clip::playable(wav)?, words: words.to_string() })
}

/// A voice that was just interrupted takes a moment to stop, and says it's busy until then.
fn patiently<T>(cancel: &AtomicBool, mut ask: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        match ask() {
            Err(e) if e.to_ascii_lowercase().contains("busy") && Instant::now() < until && !cancel.load(Ordering::SeqCst) => std::thread::sleep(Duration::from_millis(150)),
            r => return r,
        }
    }
}

/// Say `text`, like the sample when there is one, handing over the sound in pieces as it's made (or in one, from a
/// model that doesn't stream). `lead`: seconds to have before the first piece, so it doesn't stutter.
pub fn speak(s: &Speech, like: Option<&Sample>, text: &str, lead: f64, cancel: &AtomicBool, got: &dyn Fn(SecureBuf)) -> Result<(), String> {
    let b = backend(s.model);
    let (text, tags) = tagged(text, b);
    if text.is_empty() {
        return Ok(());
    }
    // (sound tags only fire when the model follows its instructions a little harder)
    let cfg = if tags { 2.0 } else { 1.0 };
    let wait = Duration::from_secs(600);
    let mut held = SecureBuf::with_capacity(96_000);
    let mut need = lead;
    let mut hz = 24_000;
    let mut stream = |rate: u32, pcm: &[u8]| {
        hz = rate;
        held.extend(pcm);
        let n = held.len() / 2 * 2;
        if n as f64 >= need * rate as f64 * 2.0 {
            got(clip::from_pcm(&held.as_bytes()[..n], 1, rate));
            let odd = held.as_bytes()[n..].first().copied();
            held.truncate(0);
            held.extend(odd.as_slice());
            need = 0.25;
        }
    };
    let whole = match (b, like) {
        (Backend::Breeze, Some(v)) => {
            let cfg = cfg.to_string();
            let mut fields = vec![("model", s.model), ("text", text.as_str()), ("ref_text", v.words.as_str()), ("cfg_scale", cfg.as_str()), ("response_format", "wav")];
            if !s.delivery.is_empty() {
                fields.push(("instruction", s.delivery));
            }
            let (ctype, body) = server::form(&fields, Some(("ref_audio", &v.wav)));
            patiently(cancel, || server::post_speech(s.port, &format!("/v1/audio/speech?model={}", s.model), &ctype, body.as_bytes(), wait, cancel, &mut stream))?
        }
        _ => {
            let mut body = SecureBuf::with_capacity(text.len() + 1024 + like.map_or(0, |v| v.wav.len() * 4 / 3));
            let direct = b == Backend::Drama && !s.delivery.is_empty();
            let input = if direct { format!("[{}] {text}", s.delivery.replace(['[', ']'], "")) } else { text };
            let mut v = json!({ "model": s.model, "input": input, "response_format": "wav" });
            match s.who {
                Who::Server(name) => v["voice"] = name.as_str().into(),
                Who::Described(about) if like.is_none() => v["instructions"] = about.as_str().into(),
                _ => {}
            }
            if !s.delivery.is_empty() && !direct {
                v["instructions"] = s.delivery.into();
            }
            if tags && b == Backend::Breeze {
                v["cfg_scale"] = cfg.into();
            }
            let _ = serde_json::to_writer(&mut body, &v);
            if let Some(x) = like.filter(|_| b == Backend::Drama) {
                body.truncate(body.len() - 1);
                body.extend(b",\"reference_text\":");
                let _ = serde_json::to_writer(&mut body, &x.words);
                body.extend(b",\"voice_ref\":{\"type\":\"base64\",\"data\":\"");
                attach::base64_into(x.wav.as_bytes(), &mut body);
                body.extend(b"\"}}");
            }
            patiently(cancel, || server::post_speech(s.port, "/v1/audio/speech", "application/json", body.as_bytes(), wait, cancel, &mut stream))?
        }
    };
    match whole {
        Some(wav) => got(clip::playable(wav)?),
        None if held.len() > 1 => got(clip::from_pcm(&held.as_bytes()[..held.len() / 2 * 2], 1, hz)),
        None => {}
    }
    Ok(())
}

// ---- the library's page ---------------------------------------------------------------------------------------

/// What's going on on the page.
#[derive(Default)]
pub struct Library {
    list: Vec<Voice>,
    pub designed: Designed,
    takes: Vec<Sample>,
    /// what the takes were described as
    about: String,
    /// a recording being added
    import: Option<Crop>,
    playing: Option<(String, Arc<AtomicBool>)>,
    busy: Option<Arc<AtomicBool>>,
}

impl Library {
    pub fn open() -> Library {
        Library { list: load(), ..Library::default() }
    }

    pub fn has(&self, id: &str) -> bool {
        self.list.iter().any(|v| v.id == id)
    }

    /// Is it one that's kept encrypted, or in a folder?
    pub fn sealed(&self, id: &str) -> bool {
        self.list.iter().any(|v| v.id == id && v.sealed())
    }

    pub fn by_name(&self, name: &str) -> Option<&str> {
        self.list.iter().find(|v| v.name.eq_ignore_ascii_case(name)).map(|v| v.id.as_str())
    }

    pub fn name(&self, id: &str) -> Option<&str> {
        self.list.iter().find(|v| v.id == id).map(|v| v.name.as_str())
    }
}

/// The library as choices. `none`: what the first one ("") says; `current`: kept in the list when it's no library
/// voice.
pub fn picks(l: &Library, folder: u64, none: &str, note: &str, current: &str) -> Vec<PickItem> {
    let s = SharedString::from;
    let mut out = vec![PickItem { id: s(""), name: s(none), note: s(note) }];
    let list = l.list.iter().filter(|v| v.folder == 0 || v.folder == folder || v.id == current);
    out.extend(list.map(|v| PickItem { id: s(&v.id), name: s(&v.name), note: s(if v.folder != 0 { "this folder's own" } else if v.vault { "encrypted" } else if v.recorded { "recording" } else { "" }) }));
    if looks_kept(current) && !l.has(current) {
        out.push(PickItem { id: s(current), name: s("A locked voice"), note: s("unlock the folder or chats it's in, or pick another") });
    } else if !current.is_empty() && !l.has(current) {
        out.push(PickItem { id: s(current), name: s(current), note: s("by its name in the voice model") });
    }
    out
}

fn len_label(secs: f64) -> String {
    let n = secs.round().max(1.0) as u64;
    format!("{}:{:02}", n / 60, n % 60)
}

pub fn sync(a: &mut App) {
    let extra = extras(a).map(|(p, _)| &p.recordings);
    let (link, button, tip) = extra.clone().find(|r| !r.link.is_empty()).map(|r| (r.link.clone(), r.button.clone(), r.tip.clone())).unwrap_or_default();
    let files = extra.clone().any(|r| !r.files.is_empty());
    drop(extra);
    let b = a.ui.global::<Bridge>();
    b.set_vo_files(files);
    b.set_vo_link(link.into());
    b.set_vo_link_button(button.into());
    b.set_vo_link_tip(tip.into());
    b.set_vo_sample_usual(SAMPLE_TEXT.into());
    // (only models that can make a speaker from a description)
    let makers: Vec<PickItem> = a.models.iter().filter(|m| m.kind == "voice" && backend(&m.id) != Backend::Plain).map(|m| PickItem { id: m.id.as_str().into(), name: m.name.as_str().into(), note: Default::default() }).collect();
    if !makers.iter().any(|m| m.id == b.get_vo_model()) {
        b.set_vo_model(extensions::voice_model(a, None).unwrap_or_default().into());
    }
    b.set_vo_model_items(ModelRc::new(VecModel::from(makers)));
    let l = &a.voices;
    let items: Vec<VoiceItem> = l
        .list
        .iter()
        .map(|v| VoiceItem { id: v.id.as_str().into(), name: v.name.as_str().into(), about: if v.about.is_empty() { if v.recorded { "a recording".into() } else { "".into() } } else { v.about.as_str().into() }, length: len_label(v.secs).into(), recorded: v.recorded, place: v.place().into(), sealed: v.sealed() })
        .collect();
    b.set_voices(ModelRc::new(VecModel::from(items)));
    let takes: Vec<VoiceTake> = l.takes.iter().enumerate().map(|(i, _)| VoiceTake { id: format!("take:{i}").into(), label: format!("Take {}", i + 1).into() }).collect();
    b.set_vo_takes(ModelRc::new(VecModel::from(takes)));
    b.set_vo_playing(l.playing.as_ref().map(|p| p.0.as_str()).unwrap_or("").into());
    b.set_vo_busy(l.busy.is_some());
    b.set_vo_places(ModelRc::new(VecModel::from(crate::choices::places(a))));
    let ed_folder = crate::parse_id(&b.get_ed_place()).map(|c| c.0).unwrap_or(0);
    // the pickers in Settings, on the Speech page and in the agent editor
    b.set_voice_picks(ModelRc::new(VecModel::from(picks(l, 0, "From the description", "made from the words beside or below; the same each time", &a.settings.ext.voice_name))));
    b.set_ed_voice_picks(ModelRc::new(VecModel::from(picks(l, ed_folder, "Default", "Settings' voice, or the one you describe below", b.get_ed_voice_name().as_str()))));
    b.set_default_voice(a.settings.ext.voice_name.as_str().into());
    crate::talk::sync_voice(a);
}

/// Another seat changed them (the ones kept with the chats are read by `load_vault_agents`).
pub fn read_again(a: &mut App) {
    a.voices.list = load();
}

fn reload(a: &mut App) {
    crate::seats::tell(crate::shared_changed);
    a.voices.list = load();
    let folders: Vec<u64> = a.vault.as_ref().map(|v| v.folders().iter().map(|f| f.id).filter(|f| v.folder_open(*f)).collect()).unwrap_or_default();
    for f in std::iter::once(0).chain(folders) {
        load_sealed(a, f);
    }
}

pub fn error(a: &App, text: &str) {
    a.ui.global::<Bridge>().set_vo_error(text.into());
}

/// The page was closed or the app wipes: stop what it plays or makes.
pub fn stop(a: &mut App) {
    for c in a.voices.playing.take().map(|p| p.1).into_iter().chain(a.voices.busy.take()) {
        c.store(true, Ordering::SeqCst);
    }
}

/// Three speakers for a description, each its own person.
pub fn make_takes(a: &mut App, about: &str) {
    let about = about.trim().to_string();
    error(a, "");
    if about.is_empty() || a.voices.busy.is_some() {
        return;
    }
    let words = a.ui.global::<Bridge>().get_vo_sample().split_whitespace().collect::<Vec<_>>().join(" ");
    let words = if words.is_empty() { SAMPLE_TEXT.to_string() } else { words };
    if !(20..=400).contains(&words.chars().count()) {
        error(a, "The sample needs one to four sentences: 20 to 400 characters, about 5 to 15 seconds.");
        return;
    }
    let (Some(room), Some(model)) = (swap::room(a), extensions::voice_model(a, Some(a.ui.global::<Bridge>().get_vo_model().as_str()).filter(|m| !m.is_empty())).filter(|_| extensions::can_speak(a))) else {
        error(a, "Making a voice goes through QwkTray's gateway, which isn't running or has no voice model.");
        return;
    };
    if crate::busy(a) {
        error(a, "Wait for the reply to finish first.");
        return;
    }
    extensions::used(a, &model);
    let cancel = Arc::new(AtomicBool::new(false));
    a.voices.busy = Some(cancel.clone());
    a.voices.takes.clear();
    a.voices.about = about.clone();
    sync(a);
    let mine = |a: &App, c: &Arc<AtomicBool>| a.voices.busy.as_ref().is_some_and(|b| Arc::ptr_eq(b, c));
    let status = |text: String| crate::later(move |a| a.ui.global::<Bridge>().set_vo_status(text.into()));
    status("Loading the voice model…".into());
    crate::seats::spawn(move || {
        let gone = swap::make_room(&room, &model, &swap::flag(&cancel), &|t| status(t.to_string()));
        crate::later(move |a| swap::gone(a, &gone));
        let mut seed = [0u8; 4];
        let _ = getrandom::fill(&mut seed);
        let seed = u32::from_le_bytes(seed) as u64 / 2;
        let mut failed = None;
        for k in 0..3 {
            status(format!("Making take {} of 3…", k + 1));
            match design(room.port, &model, &about, &words, seed + k * 1009, &cancel) {
                Ok(s) => {
                    let c = cancel.clone();
                    crate::later(move |a| {
                        if mine(a, &c) {
                            a.voices.takes.push(s);
                            sync(a);
                        }
                    });
                }
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }
        crate::later(move |a| {
            if !mine(a, &cancel) {
                return;
            }
            a.voices.busy = None;
            let b = a.ui.global::<Bridge>();
            b.set_vo_status(if failed.is_none() { "Listen, and keep the one you like." } else { "" }.into());
            if let Some(e) = failed {
                error(a, &format!("The voice couldn't be made: {e}."));
            }
            sync(a);
            swap::settle(a);
        });
    });
}

pub fn keep_take(a: &mut App, i: usize, name: &str) {
    let Some(s) = a.voices.takes.get(i).cloned() else { return };
    let about = a.voices.about.clone();
    let name = if name.trim().is_empty() { short(&about) } else { name.trim().to_string() };
    let place = a.ui.global::<Bridge>().get_vo_place().to_string();
    let v = Voice { id: new_id(), name: name.clone(), about, recorded: false, secs: Clip { wav: s.wav.clone() }.secs(), vault: false, folder: 0 };
    match put(a, v, &s, &place) {
        Ok(_) => {
            a.voices.takes.clear();
            let b = a.ui.global::<Bridge>();
            b.set_vo_name("".into());
            // (its description stays, for another try or a voice like it)
            b.set_vo_status(format!("“{name}” is in your library: pick it in a chat, an agent or as the default.").into());
            error(a, "");
            reload(a);
        }
        Err(e) => error(a, &e),
    }
}

/// A name from a description's first words.
fn short(about: &str) -> String {
    let t: String = about.split([',', '.', ';']).next().unwrap_or("").trim().chars().take(32).collect();
    let mut c = t.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_else(|| "Voice".into())
}

/// Listen to a voice's sample or a take; again to stop.
/// Stop what plays, if its id starts with this.
pub fn stop_playing(a: &mut App, what: &str) {
    if let Some((_, c)) = a.voices.playing.take_if(|p| p.0.starts_with(what)) {
        c.store(true, Ordering::SeqCst);
        a.ui.global::<Bridge>().set_vo_playing("".into());
    }
}

pub fn play(a: &mut App, id: &str) {
    let was = a.voices.playing.take();
    if let Some((_, c)) = &was {
        c.store(true, Ordering::SeqCst);
    }
    if was.is_some_and(|w| w.0 == id) {
        sync(a);
        return;
    }
    let part = if id == PART { cropping(a).map(Crop::part) } else { crate::media::sound_of(a, id) }.map(|wav| Sample { wav, words: String::new() });
    if part.is_none() && (id.starts_with("sent:") || id.starts_with("draft:")) {
        return sync(a);
    }
    let s = match id.strip_prefix("take:").and_then(|n| n.parse::<usize>().ok()) {
        Some(i) => a.voices.takes.get(i).cloned().ok_or("that take is gone".to_string()),
        None => part.map_or_else(|| sample(id), Ok),
    };
    let s = match s {
        Ok(s) => s,
        Err(e) => return error(a, &e),
    };
    extensions::stop_reading(a);
    let cancel = Arc::new(AtomicBool::new(false));
    a.voices.playing = Some((id.to_string(), cancel.clone()));
    let c = cancel.clone();
    let ended = move || {
        crate::later(move |a| {
            if a.voices.playing.as_ref().is_some_and(|p| Arc::ptr_eq(&p.1, &c)) {
                a.voices.playing = None;
                sync(a);
            }
        });
    };
    let tx = if a.seat != 0 { a.hub.clone().player(cancel, ended) } else { sound::player(cancel, ended) };
    let _ = tx.send(s.wav);
    sync(a);
}

pub fn delete(a: &mut App, id: &str) {
    if !good_id(id) {
        return;
    }
    stop(a);
    let Some((vault, folder)) = a.voices.list.iter().find(|v| v.id == id).map(|v| (v.vault, v.folder)) else { return };
    if let Err(e) = take_away(a, id, vault, folder) {
        error(a, &format!("It couldn't be deleted ({e})."));
    }
    if a.settings.ext.voice_name == id {
        a.settings.ext.voice_name.clear();
        let _ = a.settings.save();
    }
    reload(a);
}

pub fn rename(a: &mut App, id: &str, name: &str) {
    let (p, name) = (dir().join(format!("{id}.json")), name.trim());
    if !good_id(id) || name.is_empty() {
        return;
    }
    if let Some((_, folder)) = a.voices.list.iter().find(|v| v.id == id && v.sealed()).map(|v| (v.vault, v.folder)) {
        let r = change_sealed(a, folder, |l| l.iter_mut().filter(|v| v.0.id == id).for_each(|v| v.0.name = name.to_string()));
        if let Err(e) = r {
            error(a, &format!("It couldn't be renamed ({e})."));
        }
    } else if let Some(mut v) = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        v["name"] = name.into();
        if let Err(e) = std::fs::write(&p, serde_json::to_string_pretty(&v).unwrap()) {
            error(a, &format!("It couldn't be renamed ({e})."));
        }
    }
    reload(a);
}

/// Pick a recording to add.
/// More than this of a file isn't read (seconds).
const MOST: f64 = 45.0 * 60.0;

/// What a file or a link gives: its sound, a name for it, and its words if they're known.
type Source = (audio::Sound, String, String);

/// The sound of a file.
pub fn read_source(p: &std::path::Path, cancel: &AtomicBool) -> Result<audio::Sound, String> {
    // (a plain WAV needs no decoder)
    if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav")) && std::fs::metadata(p).is_ok_and(|m| m.len() < 80 << 20) {
        let mut raw = SecureBuf::new();
        raw.extend(&std::fs::read(p).map_err(|e| format!("That file couldn't be read ({e})."))?);
        if let Ok(w) = clip::playable(raw) {
            let w = clip::mono(&w, audio::RATE);
            let b = w.as_bytes();
            let mut pcm = SecureBuf::with_capacity(b.len());
            pcm.extend(&b[clip::HEAD..]);
            return Ok(audio::Sound { pcm, rate: u32::from_le_bytes(b[24..28].try_into().unwrap()), cut: false });
        }
    }
    audio::read(&audio::Src::File(p.to_path_buf()), audio::RATE, MOST, cancel)
}

/// Get a recording on a thread and open it for cropping. `get` may say what it's doing.
pub fn open_source(a: &mut App, what: &str, get: impl FnOnce(&AtomicBool, &dyn Fn(&str)) -> Result<Source, String> + Send + 'static) {
    stop(a);
    drop_import(a);
    error(a, "");
    let cancel = Arc::new(AtomicBool::new(false));
    a.voices.busy = Some(cancel.clone());
    a.ui.global::<Bridge>().set_vo_status(what.into());
    sync(a);
    crate::seats::spawn(move || {
        let mine = cancel.clone();
        let r = get(&cancel, &|t| {
            let (t, c) = (t.to_string(), mine.clone());
            crate::later(move |a| {
                if a.voices.busy.as_ref().is_some_and(|b| Arc::ptr_eq(b, &c)) {
                    a.ui.global::<Bridge>().set_vo_status(t.into());
                }
            });
        });
        // (its waveform is worked out here too)
        let r = r.map(|(s, name, words)| (s.cut, Crop::new(s.pcm, s.rate, MAX_SECS, 12.0), name, words));
        crate::later(move |a| {
            if !a.voices.busy.as_ref().is_some_and(|b| Arc::ptr_eq(b, &cancel)) {
                return;
            }
            a.voices.busy = None;
            a.ui.global::<Bridge>().set_vo_status("".into());
            match r {
                Ok((_, c, ..)) if c.secs() < 1.0 => error(a, "That's shorter than a second: 5 to 15 seconds are best."),
                Ok((cut, c, name, words)) => {
                    // (its words go with all of it)
                    let whole = c.picked() >= c.secs();
                    a.voices.import = Some(c);
                    let b = a.ui.global::<Bridge>();
                    b.set_vo_name(name.as_str().into());
                    b.set_vo_words(if whole { words.trim().into() } else { "".into() });
                    if cut {
                        b.set_vo_status(format!("It's long: only the first {:.0} minutes were read.", MOST / 60.0).into());
                    }
                    sync_crop(a, true);
                    show_it(a);
                }
                Err(e) => error(a, &e),
            }
            sync(a);
        });
    });
}

/// Bring the recording into view.
fn show_it(a: &App) {
    let b = a.ui.global::<Bridge>();
    b.set_vo_shown(b.get_vo_shown() + 1);
}

/// The plugins that add to this page, and may now: each with the fingerprint it was approved with.
fn extras(a: &App) -> impl Iterator<Item = (&crate::plugins::Plugin, &str)> + Clone {
    let private = a.mode == crate::session::Mode::Temporary;
    a.plugins.iter().filter(|p| p.error.is_none()).filter_map(move |p| a.settings.ext.plugins.get(&p.id).filter(|g| g.on && (g.private || !private)).map(|g| (p, g.hash.as_str())))
}

/// Have a plugin get the sound a link leads to, and open it for cropping.
pub fn fetch_link(a: &mut App, link: &str) {
    let link = link.trim().to_string();
    let Some((p, hash)) = extras(a).find(|(p, _)| !p.recordings.link.is_empty()).map(|(p, h)| (p.clone(), h.to_string())) else { return sync(a) };
    if link.is_empty() {
        return;
    }
    open_source(a, "Fetching its sound…", move |cancel, say| {
        if crate::plugins::fingerprint(&p.dir)? != hash {
            let why = format!("{} changed since you turned it on.", p.name);
            crate::later(move |a| crate::extensions::plugin_changed(a, &p.id, &p.name));
            return Err(why);
        }
        let mut b = [0u8; 8];
        let _ = getrandom::fill(&mut b);
        let dir = std::env::temp_dir().join(format!("qwkchat-clip-{:016x}", u64::from_le_bytes(b)));
        std::fs::create_dir(&dir).map_err(|e| format!("There's no room for it ({e})."))?;
        let got = crate::plugins::recording(&p, &link, &dir, cancel).map_err(|e| if e == "stopped" { e } else { format!("{}: {e}", p.name) }).and_then(|(file, title)| {
            say("Reading it…");
            read_source(&file, cancel).map(|s| (s, title, String::new()))
        });
        let _ = std::fs::remove_dir_all(&dir);
        got
    });
}

pub fn import(a: &mut App) {
    error(a, "");
    let more: String = extras(a).flat_map(|(p, _)| &p.recordings.files).map(|k| format!(";*.{k}")).collect();
    let kinds = format!("Sound\0*.wav;*.mp3;*.m4a;*.aac;*.flac;*.wma{more}\0All files\0*.*\0\0");
    let Some(p) = attach::open_dialog(crate::window_handle(a), "A recording of one person speaking", &kinds, false).into_iter().next() else { return };
    open_file(a, p);
}

pub fn open_file(a: &mut App, p: std::path::PathBuf) {
    open_source(a, "Reading it…", move |cancel, _| {
        let s = read_source(&p, cancel)?;
        // (a text beside it with the same name holds its words in many collections)
        let words = std::fs::read_to_string(p.with_extension("txt")).ok().filter(|t| t.len() < 2000).unwrap_or_default();
        Ok((s, p.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), words))
    });
}

/// Make another voice from part of one that's in the library; the first stays as it is.
pub fn crop_voice(a: &mut App, id: &str) {
    let Some((name, place)) = a.voices.list.iter().find(|v| v.id == id).map(|v| (v.name.clone(), if v.folder != 0 { format!("{:016x}", v.folder) } else if v.vault { "vault".into() } else { String::new() })) else { return };
    let s = match sample(id) {
        Ok(s) => s,
        Err(e) => return error(a, &e),
    };
    let taken = |t: &str| a.voices.list.iter().any(|v| v.name.eq_ignore_ascii_case(t));
    let name = (2..).map(|n| format!("{name} {n}")).find(|t| !taken(t)).unwrap_or_default();
    // (kept where the first one is: a copy of an encrypted voice is encrypted too)
    a.ui.global::<Bridge>().set_vo_place(place.into());
    open_source(a, "Reading it…", move |_, _| {
        let w = clip::mono(&s.wav, audio::RATE);
        let b = w.as_bytes();
        let mut pcm = SecureBuf::with_capacity(b.len());
        pcm.extend(&b[clip::HEAD..]);
        Ok((audio::Sound { pcm, rate: u32::from_le_bytes(b[24..28].try_into().unwrap()), cut: false }, name, s.words))
    });
}

/// The recording being cropped: one in the message box that's open, else the voice library's.
fn cropping(a: &App) -> Option<&Crop> {
    match a.clip_open {
        Some(id) => a.clips.iter().find(|c| c.id == id).map(|c| &c.crop),
        None => a.voices.import.as_ref(),
    }
}

fn cropping_mut(a: &mut App) -> Option<&mut Crop> {
    match a.clip_open {
        Some(id) => a.clips.iter_mut().find(|c| c.id == id).map(|c| &mut c.crop),
        None => a.voices.import.as_mut(),
    }
}

/// The recording's waveform and what's picked of it (`typed`: the two times are written anew as well).
pub fn sync_crop(a: &App, typed: bool) {
    let b = a.ui.global::<Bridge>();
    let Some(c) = cropping(a) else { return };
    let label = format!("{} · {:.1} s picked", crate::crop::clock(c.secs()), c.picked());
    b.set_crop_label(label.as_str().into());
    if a.clip_open.is_none() {
        b.set_vo_file(label.into());
    }
    let most = if a.clip_open.is_some() { crate::media::LONGEST } else { MAX_SECS };
    b.set_crop_all(c.secs() as f32);
    b.set_crop_from(c.from as f32);
    b.set_crop_to(c.to as f32);
    b.set_crop_view(c.view.0 as f32);
    b.set_crop_long(c.view.1 as f32);
    b.set_crop_fits((1.0..=most + 0.05).contains(&c.picked()) || (a.clip_open.is_some() && c.picked() < 1.0));
    if typed {
        b.set_crop_from_text(crate::crop::clock(c.from).into());
        b.set_crop_to_text(crate::crop::clock(c.to).into());
        b.set_crop_wave(c.draw(1100, 96));
    }
}

/// The picked part is changed. (Words written for the old part may not fit the new one.)
pub fn crop(a: &mut App, f: impl FnOnce(&mut Crop)) {
    let chat = a.clip_open.is_some();
    let Some(c) = cropping_mut(a) else { return };
    let was = (c.from, c.to);
    f(c);
    let now = (c.from, c.to);
    if a.voices.playing.as_ref().is_some_and(|p| p.0 == PART) {
        play(a, PART);
    }
    let b = a.ui.global::<Bridge>();
    if was != now && !chat && !b.get_vo_words().is_empty() {
        b.set_vo_status("The part changed: make the words match it again.".into());
    }
    b.set_crop_from_text(crate::crop::clock(now.0).into());
    b.set_crop_to_text(crate::crop::clock(now.1).into());
    sync_crop(a, false);
    if chat {
        // (one that's too long is cut to what may be sent)
        let most = crate::media::LONGEST;
        if let Some(c) = cropping_mut(a).filter(|c| c.picked() > most) {
            let from = if now.0 != was.0 { now.1 - most } else { now.0 };
            c.pick(from, from + most);
            sync_crop(a, true);
        }
        crate::media::sync(a);
    }
}

/// The two times as typed. (Asked before the part is used too, so a time counts without Enter.)
pub fn crop_typed(a: &mut App, from: &str, to: &str) {
    use crate::crop::clock;
    if cropping(a).is_none_or(|c| clock(c.from) == from.trim() && clock(c.to) == to.trim()) {
        return;
    }
    match (crate::crop::time(from), crate::crop::time(to)) {
        (Some(f), Some(t)) if f < t => {
            crop(a, |c| {
                c.pick(f, t);
                if c.from < c.view.0 || c.to > c.view.0 + c.view.1 {
                    c.show((c.from + c.to) / 2.0, c.view.1.max(c.picked() * 1.5));
                }
            });
            sync_crop(a, true);
        }
        _ => sync_crop(a, true),
    }
}

/// Show `long` seconds of it around `middle`.
pub fn crop_view(a: &mut App, middle: f64, long: f64) {
    if let Some(c) = cropping_mut(a) {
        c.show(middle, long);
        sync_crop(a, true);
    }
}

pub fn drop_import(a: &mut App) {
    if a.voices.playing.as_ref().is_some_and(|p| p.0 == PART) {
        play(a, PART);
    }
    a.voices.import = None;
    let b = a.ui.global::<Bridge>();
    b.set_vo_file("".into());
    b.set_vo_words("".into());
    b.set_vo_name("".into());
    b.set_vo_status("".into());
    b.set_crop_wave(Default::default());
}

/// Why the picked part can't be a sample.
fn misfit(c: &Crop) -> Option<String> {
    (!(1.0..=MAX_SECS + 0.05).contains(&c.picked())).then(|| format!("{:.0} seconds are picked. 5 to 15 are best, {MAX_SECS:.0} at most.", c.picked()))
}

pub fn keep_import(a: &mut App, name: &str, words: &str) {
    let Some(c) = &a.voices.import else { return };
    if let Some(e) = misfit(c) {
        return error(a, &e);
    }
    let wav = c.part();
    let name = if name.trim().is_empty() { "Recording" } else { name.trim() };
    let place = a.ui.global::<Bridge>().get_vo_place().to_string();
    let v = Voice { id: new_id(), name: name.to_string(), about: String::new(), recorded: true, secs: Clip { wav: wav.clone() }.secs(), vault: false, folder: 0 };
    match put(a, v, &Sample { wav, words: words.split_whitespace().collect::<Vec<_>>().join(" ") }, &place) {
        Ok(_) => {
            drop_import(a);
            error(a, "");
            a.ui.global::<Bridge>().set_vo_status(format!("“{name}” is in your library.").into());
            reload(a);
        }
        Err(e) => error(a, &e),
    }
}

/// Have the recognition model write down what's said in the recording.
pub fn hear_words(a: &mut App) {
    let Some(c) = &a.voices.import else { return };
    if let Some(e) = misfit(c) {
        return error(a, &e);
    }
    let wav = c.part();
    error(a, "");
    let cancel = Arc::new(AtomicBool::new(false));
    a.voices.busy = Some(cancel.clone());
    a.ui.global::<Bridge>().set_vo_status("Listening to it…".into());
    sync(a);
    hearing::once(a, clip::mono(&wav, sound::MIC_RATE), move |a, r| {
        if !a.voices.busy.as_ref().is_some_and(|b| Arc::ptr_eq(b, &cancel)) {
            return;
        }
        a.voices.busy = None;
        let b = a.ui.global::<Bridge>();
        b.set_vo_status("".into());
        match r {
            Ok(t) => {
                b.set_vo_words(t.as_str().into());
                b.set_vo_status("Check that these are exactly the words said, then add it.".into());
            }
            Err(e) => error(a, &format!("It couldn't be written down: {e}")),
        }
        sync(a);
    });
}

/// Where free voices are. (Fixed addresses, opened in the browser when the user asks.)
pub fn open_site(a: &mut App, which: &str) {
    crate::ui::open_url(if which == "listen" { "https://kyutai.org/tts" } else { "https://huggingface.co/kyutai/tts-voices/tree/main/voice-donations" });
    flash(a, "Opened in your browser");
}

pub fn set_default(a: &mut App, id: &str) {
    a.settings.ext.voice_name = id.to_string();
    if let Err(e) = a.settings.save() {
        banner(a, "error", &format!("Settings couldn't be saved ({e})."));
    }
    sync(a);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_voices_round_trip() {
        let wav = |n: usize| clip::from_pcm(&vec![7u8; n], 1, 24_000);
        let v = |id: &str| Voice { id: id.into(), name: "Old \"sailor\"".into(), about: "gruff".into(), recorded: true, secs: 1.5, vault: true, folder: 0 };
        let j = sealed_json(&[(v("abc"), Sample { wav: wav(4800), words: "Ahoy\nthere".into() }), (v("def"), Sample { wav: wav(96), words: String::new() })]);
        let l = from_sealed(j.as_bytes(), false, 9).unwrap();
        assert_eq!((l.len(), l[0].0.name.as_str(), l[0].1.words.as_str(), l[0].0.folder, l[0].0.vault, l[0].0.secs), (2, "Old \"sailor\"", "Ahoy\nthere", 9, false, 1.5));
        assert_eq!(l[0].1.wav.as_bytes(), wav(4800).as_bytes());
        assert!(from_sealed(b"nonsense", true, 0).is_err() && looks_kept(&new_id()) && !looks_kept("narrator"));
        // one that's locked is asked for as itself, never handed to the voice model as a name
        assert_eq!(choose(&[Say { voice: "0a1b2c3d4e5f", style: "" }], None, &|_| false).0, Who::Library("0a1b2c3d4e5f".into()));
        assert!(sample("0a1b2c3d4e5f").is_err());
    }

    #[test]
    fn the_first_place_that_says_anything_decides() {
        let known = |v: &str| v == "lib1";
        let say = |voice, style| Say { voice, style };
        // nothing anywhere: the plain voice
        assert_eq!(choose(&[say("", ""), say("", "")], None, &known).0, Who::Described(PLAIN_VOICE.into()));
        // an agent that's described wins over Settings' library voice
        assert_eq!(choose(&[say("", ""), say("", "old wizard"), say("lib1", "slow")], None, &known), (Who::Described("old wizard".into()), String::new()));
        // the chat's own voice doesn't take the agent's description along
        assert_eq!(choose(&[say("lib1", ""), say("", "old wizard")], None, &known), (Who::Library("lib1".into()), String::new()));
        // a style asked for once: the delivery of a kept voice, or the speaker itself
        assert_eq!(choose(&[say("lib1", "slow")], Some("angry"), &known), (Who::Library("lib1".into()), "angry".into()));
        assert_eq!(choose(&[say("", "old wizard")], Some("a child"), &known).0, Who::Described("a child".into()));
        assert_eq!(choose(&[say("narrator", "")], None, &known).0, Who::Server("narrator".into()));
    }

    #[test]
    fn the_prompt_can_be_changed() {
        let none = BTreeMap::new();
        let n = note(Some("breeze"), false, &none);
        assert!(n.starts_with("This is a spoken conversation") && n.contains("the way they're said. Everything you write is heard") && n.ends_with("(clears throat)."), "{n}");
        assert!(note(Some("drama-3"), true, &none).starts_with("Your lines are said") && note(None, true, &none).ends_with("*stars*."));
        let own = [("talk".to_string(), " Be brief.\n".to_string()), ("breeze".to_string(), String::new())].into();
        assert_eq!(note(Some("breeze"), false, &own), "Be brief.");
        assert!(note(Some("drama-3"), false, &own).starts_with("Be brief. Where it really fits"));
        assert_eq!(note(Some("breeze"), true, &own), usual("scene"));
        // a voice model's own come first
        let own = [("drama".to_string(), "Any drama.".to_string()), ("model:drama-3".to_string(), "Use [gasp] too.".to_string())].into();
        assert_eq!((rule("drama-3", &own), rule("drama-4", &own), rule("breeze", &own)), ("Use [gasp] too.", "Any drama.", usual("breeze")));
    }

    #[test]
    fn sound_tags_suit_the_model() {
        assert_eq!(tagged("[laugh] Well (sigh) then.", Backend::Breeze), ("(laugh) Well (sigh) then.".into(), true));
        assert_eq!(tagged("(laughs) Well.", Backend::Drama), ("[laugh] Well.".into(), true));
        assert_eq!(tagged("(gasp) Well.", Backend::Breeze), ("Well.".into(), false));
        assert_eq!(tagged("A (small) note.", Backend::Drama), ("A (small) note.".into(), false));
        let b = |t: &str| tagged(t, Backend::Breeze);
        assert_eq!(b("[whispering] Come here. [He looks away.] Now."), ("Come here. Now.".into(), false));
        assert_eq!(b("Oh, [laughs softly] stop."), ("Oh, (laugh) stop.".into(), true));
        assert_eq!(b("See a[0], [this](x) and [ ] that."), ("See a[0], [this](x) and [ ] that.".into(), false));
        assert_eq!(tagged("[sighs] Fine. [quietly] Go.", Backend::Plain), ("Fine. Go.".into(), false));
        assert_eq!(tagged("[whispering] Come here.", Backend::Drama), ("[whispering] Come here.".into(), false));
        assert_eq!(actions("*leans closer* I know. *sighs* It's *really* late, **stop**. *Never* do that. *always there*"), "[leans closer] I know. [sighs] It's *really* late, **stop**. *Never* do that. *always there*");
        assert_eq!(actions("* one\n* two *smiles*\n3 * 4 * 5"), "* one\n* two *smiles*\n3 * 4 * 5");
        assert_eq!((short("warm older woman, slight rasp"), short("")), ("Warm older woman".into(), "Voice".to_string()));
        assert!(good_id("ab12") && !good_id("../x") && !good_id(""));
    }
}
