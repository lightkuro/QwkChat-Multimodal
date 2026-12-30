//! Sound and video for models that hear and see. A recording goes to the model as 16 kHz sound in parts it can take; a video
//! as pictures with their times, and its sound. What's sent was decoded and made anew here, so nothing else that was
//! in the file (where and when it was filmed, the device) goes along.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::api::{Role, json_str};
use crate::attach::{self, Picture};
use crate::audio::{self, Src};
use crate::choices;
use crate::clip::{self, Clip};
use crate::crop::Crop;
use crate::secure::SecureBuf;
use crate::session::Session;
use crate::video;
use crate::{App, Bridge, MediaItem, banner, flash, sync_composer, voices};

/// What such models listen at.
pub const RATE: u32 = 16_000;
/// The most of one recording or video that goes with a message (seconds), and what's picked of a longer one at first.
pub const LONGEST: f64 = 300.0;
const USUAL: f64 = 60.0;
/// The longest part they take at once (they were made for 30 seconds).
const PART: f64 = 28.0;
/// More than this of a file isn't read.
const READ: f64 = 45.0 * 60.0;
/// Most recordings and videos on one message.
pub const MOST: usize = 4;

const SOUNDS: [&str; 7] = ["wav", "mp3", "m4a", "aac", "flac", "wma", "weba"];
const VIDEOS: [&str; 9] = ["mp4", "m4v", "mov", "mkv", "webm", "avi", "wmv", "3gp", "mpg"];

/// The Open dialog's patterns.
pub fn patterns(video: bool) -> String {
    let list: Vec<String> = SOUNDS.iter().chain(if video { &VIDEOS[..] } else { &[] }).map(|e| format!("*.{e}")).collect();
    list.join(";")
}

fn ends_in(p: &std::path::Path, list: &[&str]) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| list.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// Is this file sound or video, by its name?
pub fn is_media(p: &std::path::Path) -> bool {
    ends_in(p, &SOUNDS) || ends_in(p, &VIDEOS)
}

fn is_video(src: &Src) -> bool {
    match src {
        Src::File(p) => ends_in(p, &VIDEOS),
        Src::Bytes(_, kind) => kind.starts_with("video/"),
    }
}

/// The video extension is in this build and turned on.
pub fn video_on(a: &App) -> bool {
    video::HERE && a.settings.ext.video
}

/// Settings › Extensions.
pub fn set_video(a: &mut App, on: bool) {
    a.settings.ext.video = on;
    let _ = a.settings.save();
    sync_composer(a);
}

/// A picture of a video, and when it's from (seconds).
#[derive(Clone)]
pub struct Frame {
    pub at: f64,
    pub picture: Picture,
}

/// A recording or video that was sent.
#[derive(Clone)]
pub struct Media {
    /// the file's name ("" for something said into the microphone)
    pub name: String,
    pub secs: f64,
    /// a WAV, one channel at [`RATE`] or less
    pub sound: Option<SecureBuf>,
    /// a video's pictures (their times count from its start)
    pub frames: Vec<Frame>,
}

/// "0:07", "1:03"
pub fn length(secs: f64) -> String {
    let s = secs.round().max(1.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Where to cut sound into parts of at most [`PART`] seconds: in the quietest moment near each end, so no word is cut in two.
fn cuts(pcm: &[u8], rate: u32) -> Vec<std::ops::Range<usize>> {
    let n = pcm.len() / 2;
    let most = (PART * rate as f64) as usize;
    let step = (rate / 20).max(1) as usize;
    let mut out = Vec::new();
    let mut from = 0;
    while n - from > most {
        let quiet = |k: usize| (from + k * step..from + (k + 1) * step).map(|i| i16::from_le_bytes([pcm[i * 2], pcm[i * 2 + 1]]).unsigned_abs() as u64).sum::<u64>();
        // (in its last quarter)
        let k = (most * 3 / 4 / step..most / step).min_by_key(|k| quiet(*k)).unwrap_or(most / step - 1);
        let to = from + k * step + step / 2;
        out.push(from * 2..to * 2);
        from = to;
    }
    out.push(from * 2..n * 2);
    out
}

fn text_part(out: &mut SecureBuf, first: &mut bool, t: &str) {
    comma(out, first);
    out.extend(b"{\"type\":\"text\",\"text\":");
    json_str(out, t);
    out.push(b'}');
}

pub fn comma(out: &mut SecureBuf, first: &mut bool) {
    if !std::mem::take(first) {
        out.push(b',');
    }
}

impl Media {
    /// As the parts of a chat message (JSON), in the order they belong.
    pub fn write(&self, out: &mut SecureBuf, first: &mut bool) {
        let name = if self.name.is_empty() { String::new() } else { format!(" “{}”", self.name) };
        if !self.frames.is_empty() {
            text_part(out, first, &format!("Video{name}, {} long. Pictures from it, each with its time:", length(self.secs)));
            for f in &self.frames {
                text_part(out, first, &format!("[{}]", clock(f.at)));
                comma(out, first);
                out.extend(b"{\"type\":\"image_url\",\"image_url\":{\"url\":\"");
                attach::data_url(&f.picture, out);
                out.extend(b"\"}}");
            }
        }
        let Some(wav) = &self.sound else { return };
        let b = wav.as_bytes();
        let rate = u32::from_le_bytes(b[24..28].try_into().unwrap()).max(1);
        let pcm = &b[clip::HEAD..];
        let parts = cuts(pcm, rate);
        let what = if !self.frames.is_empty() { "The video's sound".to_string() } else if name.is_empty() && parts.len() == 1 { String::new() } else { format!("Recording{name}, {} long", length(self.secs)) };
        if !what.is_empty() {
            text_part(out, first, &if parts.len() > 1 { format!("{what}, in {} parts, in order:", parts.len()) } else { format!("{what}:") });
        }
        for r in parts {
            comma(out, first);
            out.extend(b"{\"type\":\"input_audio\",\"input_audio\":{\"format\":\"wav\",\"data\":\"");
            attach::base64_into(clip::from_pcm(&pcm[r], 1, rate).as_bytes(), out);
            out.extend(b"\"}}");
        }
    }

    /// Roughly how much of the model's context it takes, in tokens.
    pub fn tokens(&self) -> u64 {
        self.sound.as_ref().map_or(0, |_| (self.secs * 25.0) as u64) + self.frames.len() as u64 * 100
    }

    /// Roughly how many bytes it adds to a request.
    pub fn size(&self) -> usize {
        self.sound.as_ref().map_or(0, |s| s.len() * 4 / 3 + 2000) + self.frames.iter().map(|f| f.picture.data.len() * 4 / 3 + 200).sum::<usize>()
    }

    pub fn label(&self) -> String {
        let more = match (self.frames.is_empty(), self.sound.is_some()) {
            (false, true) => " · video",
            (false, false) => " · video without sound",
            _ => "",
        };
        format!("{}{more}", length(self.secs))
    }

    pub fn title(&self) -> &str {
        if self.name.is_empty() { "Voice message" } else { &self.name }
    }
}

/// "0:07", for a moment in a video
fn clock(t: f64) -> String {
    let s = t.round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Leave out what this model can't take (a chat can change its model), and tell it something was there.
pub fn fit(s: &mut Session, sees: bool, hears: bool) {
    for m in s.messages.iter_mut().filter(|m| m.role == Role::User && !m.media.is_empty()) {
        let mut gone = Vec::new();
        for x in m.media.iter_mut() {
            let what = if x.frames.is_empty() { "recording" } else { "video" };
            if !sees && !x.frames.is_empty() {
                x.frames.clear();
                gone.push(format!("the pictures of a {what} ({})", length(x.secs)));
            }
            if !hears && x.sound.take().is_some() {
                gone.push(format!("the sound of a {what} ({})", length(x.secs)));
            }
        }
        m.media.retain(|x| x.sound.is_some() || !x.frames.is_empty());
        if !gone.is_empty() {
            if !m.content.is_empty() {
                m.content.push_str("\n\n");
            }
            m.content.push_str(&format!("[Sent here, but you can't take it in: {}.]", gone.join("; ")));
        }
    }
}

// ---- in the message box ----------------------------------------------------------------------------------------

/// A recording or video in the message box: all of it, and the part that's picked.
pub struct Draft {
    pub id: u64,
    pub name: String,
    pub crop: Crop,
    /// it has sound
    sound: bool,
    /// where more of its pictures can be read (None: they're all here)
    video: Option<Arc<Src>>,
    frames: Vec<Frame>,
    /// the part `frames` was read for
    got: (f64, f64),
    working: Option<Arc<AtomicBool>>,
}

impl Drop for Draft {
    fn drop(&mut self) {
        if let Some(c) = &self.working {
            c.store(true, Ordering::SeqCst);
        }
    }
}

impl Draft {
    fn picked(&self) -> impl Iterator<Item = &Frame> {
        let (from, to) = (self.crop.from, self.crop.to);
        self.frames.iter().filter(move |f| f.at >= from - 0.01 && f.at < to.max(from + 0.02))
    }

    fn media(&self) -> Media {
        let from = self.crop.from;
        Media { name: self.name.clone(), secs: self.crop.picked(), sound: self.sound.then(|| self.crop.part()), frames: self.picked().map(|f| Frame { at: f.at - from, picture: f.picture.clone() }).collect() }
    }

    /// Something that was sent, back in the box.
    fn again(id: u64, m: &Media) -> Draft {
        let (pcm, rate) = match &m.sound {
            Some(w) => {
                let mut pcm = SecureBuf::new();
                pcm.extend(&w.as_bytes()[clip::HEAD..]);
                (pcm, u32::from_le_bytes(w.as_bytes()[24..28].try_into().unwrap()))
            }
            None => silence(m.secs),
        };
        let crop = Crop::new(pcm, rate, LONGEST, USUAL);
        Draft { id, name: m.name.clone(), got: (crop.from, crop.to), crop, sound: m.sound.is_some(), video: None, frames: m.frames.clone(), working: None }
    }

    /// The sound of the picked part, to listen to.
    pub fn listen(&self) -> Option<SecureBuf> {
        self.sound.then(|| self.crop.part())
    }
}

/// A stretch of nothing, for a video without sound (its length is all that's needed).
fn silence(secs: f64) -> (SecureBuf, u32) {
    let mut b = SecureBuf::new();
    b.extend(&vec![0u8; (secs.min(READ) * 1000.0) as usize * 2]);
    (b, 1000)
}

fn new_id(a: &mut App) -> u64 {
    a.clip_ids += 1;
    a.clip_ids
}

fn of(a: &mut App, id: u64) -> Option<&mut Draft> {
    a.clips.iter_mut().find(|c| c.id == id)
}

/// What this chat's model takes: (pictures, sound). What isn't known counts as yes: the server says so if it can't.
pub fn takes(a: &App) -> (bool, bool) {
    (choices::reads_pictures(a) != Some(false), choices::hears(a) != Some(false))
}

/// Put a recording or video in the message box.
pub fn add(a: &mut App, src: Src, name: String) {
    let (sees, hears) = takes(a);
    if !sees && !hears {
        return banner(a, "error", CANT_HEAR);
    }
    let moving = is_video(&src);
    if moving && !video_on(a) {
        return banner(a, "error", if video::HERE { "Videos are an extension that's off: turn on Video input in Settings › Extensions." } else { "This build of QwkChat has no video." });
    }
    if a.clips.len() >= MOST {
        return banner(a, "error", &format!("At most {MOST} recordings or videos go with one message."));
    }
    let id = new_id(a);
    let cancel = Arc::new(AtomicBool::new(false));
    let name: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
    a.clips.push(Draft { id, name, crop: Crop::new(SecureBuf::new(), RATE, LONGEST, USUAL), sound: false, video: None, frames: Vec::new(), got: (0.0, 0.0), working: Some(cancel.clone()) });
    sync_composer(a);
    crate::seats::spawn(move || {
        let long = if moving { video::length(&src) } else { None };
        let r = match (audio::read(&src, RATE, READ, &cancel), long) {
            (Ok(s), _) => Ok((s.pcm, s.rate, true)),
            (Err(_), Some(l)) if l > 0.0 => {
                let (pcm, rate) = silence(l);
                Ok((pcm, rate, false))
            }
            (Err(e), _) => Err(e),
        };
        let r = r.map(|(pcm, rate, sound)| (Crop::new(pcm, rate, LONGEST, USUAL), sound));
        crate::later(move |a| {
            let Some(d) = of(a, id) else { return };
            d.working = None;
            match r {
                Ok((crop, sound)) if crop.secs() >= 0.3 => {
                    if long.is_none() && !hears {
                        a.clips.retain(|c| c.id != id);
                        banner(a, "error", CANT_HEAR);
                    } else {
                        let whole = crop.secs() <= LONGEST;
                        d.crop = crop;
                        d.sound = sound;
                        d.video = long.map(|_| Arc::new(src));
                        if d.video.is_some() && sees {
                            look(a, id);
                        }
                        if !whole {
                            flash(a, "It's long: pick the part to send");
                            open(a, id);
                        }
                    }
                }
                other => {
                    a.clips.retain(|c| c.id != id);
                    banner(a, "error", &other.err().unwrap_or("There's nothing in that recording.".into()));
                }
            }
            sync_composer(a);
        });
    });
}

pub const CANT_HEAR: &str = "This chat's model can't listen to recordings. Pick one that can (its sound file must be on in QwkTray), such as Nemotron Bolt.";

/// Read the pictures of the part that's picked.
fn look(a: &mut App, id: u64) {
    if !video_on(a) {
        return;
    }
    let Some(d) = of(a, id) else { return };
    let Some(src) = d.video.clone() else { return };
    let part = (d.crop.from, d.crop.to);
    if d.got == part && !d.frames.is_empty() {
        return;
    }
    if let Some(c) = d.working.take() {
        c.store(true, Ordering::SeqCst);
    }
    let cancel = Arc::new(AtomicBool::new(false));
    d.working = Some(cancel.clone());
    d.frames.clear();
    crate::seats::spawn(move || {
        let r = video::frames(&src, &video::times(part.0, part.1), &cancel);
        crate::later(move |a| {
            let Some(d) = of(a, id).filter(|d| d.working.as_ref().is_some_and(|c| Arc::ptr_eq(c, &cancel))) else { return };
            d.working = None;
            match r {
                Ok(f) => (d.frames, d.got) = (f, part),
                Err(e) if d.sound => {
                    d.video = None;
                    banner(a, "error", &format!("{e} Only its sound will be sent."));
                }
                Err(e) => {
                    a.clips.retain(|c| c.id != id);
                    banner(a, "error", &e);
                }
            }
            sync_composer(a);
        });
    });
}

/// Something said into the microphone, or taken back from a message.
pub fn put(a: &mut App, m: &Media) {
    if a.clips.len() < MOST {
        let id = new_id(a);
        a.clips.push(Draft::again(id, m));
    }
}

pub fn working(a: &App) -> bool {
    a.clips.iter().any(|c| c.working.is_some())
}

/// Everything in the box, as it's sent.
pub fn take(a: &mut App) -> Vec<Media> {
    close(a);
    std::mem::take(&mut a.clips).iter().map(Draft::media).collect()
}

pub fn remove(a: &mut App, i: usize) {
    if i < a.clips.len() {
        if a.clip_open == Some(a.clips[i].id) {
            close(a);
        }
        voices::stop_playing(a, "draft:");
        a.clips.remove(i);
        sync_composer(a);
    }
}

/// Nothing of it stays (the chat was cleared or left).
pub fn clear(a: &mut App) {
    if a.clip_open.is_some() {
        close(a);
    }
    voices::stop_playing(a, "draft:");
    voices::stop_playing(a, "sent:");
    a.clips.clear();
    a.speaking.clear();
}

/// Show it large, to pick a part.
pub fn open(a: &mut App, id: u64) {
    if of(a, id).is_none_or(|d| d.working.is_some() && d.crop.secs() == 0.0) {
        return;
    }
    voices::stop_playing(a, "");
    a.clip_open = Some(id);
    voices::sync_crop(a, true);
    sync(a);
}

/// Done picking.
pub fn close(a: &mut App) {
    let Some(id) = a.clip_open.take() else { return };
    voices::stop_playing(a, "");
    if takes(a).0 {
        look(a, id);
    }
    // (the voice library may have a recording open too)
    voices::sync_crop(a, true);
    sync(a);
}

/// The box's recordings, and the one that's open.
pub fn sync(a: &App) {
    let b = a.ui.global::<Bridge>();
    b.set_has_video(video::HERE);
    b.set_video_on(video_on(a));
    let (sees, hears) = takes(a);
    let items: Vec<MediaItem> = a
        .clips
        .iter()
        .map(|c| {
            let pics: Vec<slint::Image> = c.picked().take(1).map(|f| f.picture.slint_thumb()).collect();
            let label = if c.working.is_some() { "Reading it…".to_string() } else { format!("{}{}", length(c.crop.picked()), if c.video.is_some() && !sees { " · only its sound" } else if !c.frames.is_empty() && !(c.sound && hears) { " · without sound" } else { "" }) };
            MediaItem { id: format!("draft:{}", c.id).into(), name: if c.name.is_empty() { "Voice message".into() } else { c.name.as_str().into() }, label: label.into(), video: c.video.is_some() || !c.frames.is_empty(), sound: c.sound, working: c.working.is_some(), pics: ModelRc::new(VecModel::from(pics)) }
        })
        .collect();
    b.set_media(ModelRc::new(VecModel::from(items)));
    let d = a.clip_open.and_then(|id| a.clips.iter().find(|c| c.id == id));
    b.set_clip_open(d.is_some());
    if let Some(d) = d {
        b.set_clip_name(if d.name.is_empty() { "Voice message".into() } else { d.name.as_str().into() });
        let n = if d.video.is_some() && sees { video::times(d.crop.from, d.crop.to).len() } else { d.picked().count() };
        let tokens = if d.sound && hears { (d.crop.picked() * 25.0) as u64 } else { 0 } + n as u64 * 100;
        let what = match (n, d.sound && hears) {
            (0, _) => "its sound".to_string(),
            (n, true) => format!("{n} picture{} and its sound", if n == 1 { "" } else { "s" }),
            (n, false) => format!("{n} picture{}", if n == 1 { "" } else { "s" }),
        };
        b.set_clip_note(format!("The model gets {what}: about {} tokens. At most {} minutes go with a message{}.", crate::thousands(tokens.max(1)), (LONGEST / 60.0) as u32, if n > 0 { ", as up to 60 pictures; a shorter part is seen in more detail" } else { "" }).into());
    }
}

/// What a sent message shows of its recordings.
pub fn views(list: &[Media], row: usize) -> ModelRc<MediaItem> {
    let items: Vec<MediaItem> = list
        .iter()
        .enumerate()
        .map(|(k, m)| {
            // (a few of its pictures, from all over it)
            let n = m.frames.len();
            let few = n.min(6);
            let pics: Vec<slint::Image> = (0..few).map(|i| m.frames[i * n / few].picture.slint_thumb()).collect();
            MediaItem { id: format!("sent:{row}:{k}").into(), name: m.title().into(), label: m.label().into(), video: n > 0, sound: m.sound.is_some(), working: false, pics: ModelRc::new(VecModel::from(pics)) }
        })
        .collect();
    ModelRc::new(VecModel::from(items))
}

/// The sound of one that was sent (`sent:row:k`) or is in the box (`draft:id`).
pub fn sound_of(a: &App, id: &str) -> Option<SecureBuf> {
    if let Some(d) = id.strip_prefix("draft:") {
        let d: u64 = d.parse().ok()?;
        return a.clips.iter().find(|c| c.id == d)?.listen();
    }
    let (row, k) = id.strip_prefix("sent:")?.split_once(':')?;
    a.session.messages.get(row.parse::<usize>().ok()?)?.media.get(k.parse::<usize>().ok()?)?.sound.clone()
}

/// What the microphone heard (16-bit, one channel at [`RATE`]).
pub fn said(pcm: &[u8]) -> Media {
    let wav = clip::from_pcm(pcm, 1, RATE);
    Media { name: String::new(), secs: Clip { wav: wav.clone() }.secs(), sound: Some(wav), frames: Vec::new() }
}

pub fn file_name(p: &PathBuf) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::session::Mode;

    pub fn tone(secs: f64, quiet: &[f64]) -> SecureBuf {
        let mut b = SecureBuf::new();
        for i in 0..(secs * RATE as f64) as usize {
            let t = i as f64 / RATE as f64;
            let v = if quiet.iter().any(|q| (t - q).abs() < 0.1) { 0 } else { 8000 - (i % 2) as i16 * 16000 };
            b.extend(&v.to_le_bytes());
        }
        b
    }

    pub fn video(secs: f64) -> Media {
        Media { name: "walk.mp4".into(), secs, sound: Some(clip::from_pcm(tone(secs, &[]).as_bytes(), 1, RATE)), frames: (0..secs as usize).map(|t| Frame { at: t as f64, picture: crate::attach::tests::tiny_picture() }).collect() }
    }

    fn parts(m: &Media) -> Vec<serde_json::Value> {
        let mut b = SecureBuf::new();
        b.push(b'[');
        m.write(&mut b, &mut true);
        b.push(b']');
        serde_json::from_slice(b.as_bytes()).unwrap()
    }

    #[test]
    fn long_sound_is_cut_where_it_is_quiet() {
        let pcm = tone(70.0, &[24.0, 47.0]);
        let c = cuts(pcm.as_bytes(), RATE);
        assert_eq!(c.len(), 3);
        let at = |i: usize| c[i].end as f64 / 2.0 / RATE as f64;
        assert!((at(0) - 24.0).abs() < 0.15 && (at(1) - 47.0).abs() < 0.15, "{} {}", at(0), at(1));
        assert!(c.windows(2).all(|w| w[0].end == w[1].start) && c[2].end == pcm.len() && c.iter().all(|r| r.start % 2 == 0));
        assert_eq!(cuts(tone(10.0, &[]).as_bytes(), RATE).len(), 1);
        assert!(cuts(tone(100.0, &[]).as_bytes(), RATE).iter().all(|r| r.len() as f64 / 2.0 / RATE as f64 <= PART));
    }

    #[test]
    fn what_the_model_gets() {
        // something said: nothing but the sound
        let p = parts(&said(tone(2.0, &[]).as_bytes()));
        assert!(p.len() == 1 && p[0]["type"] == "input_audio" && p[0]["input_audio"]["format"] == "wav");
        let long = Media { name: "talk.mp3".into(), secs: 61.0, sound: Some(clip::from_pcm(tone(61.0, &[]).as_bytes(), 1, RATE)), frames: Vec::new() };
        let p = parts(&long);
        assert_eq!((p.len(), p[0]["text"].as_str().unwrap()), (4, "Recording “talk.mp3”, 1:01 long, in 3 parts, in order:"));
        let p = parts(&video(3.0));
        let kinds: Vec<&str> = p.iter().map(|x| x["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["text", "text", "image_url", "text", "image_url", "text", "image_url", "text", "input_audio"]);
        assert_eq!((p[3]["text"].as_str().unwrap(), p[7]["text"].as_str().unwrap()), ("[0:01]", "The video's sound:"));
        assert_eq!((video(3.0).tokens(), video(3.0).label()), (375, "0:03 · video".into()));
    }

    #[test]
    fn a_model_that_cant() {
        let chat = || {
            let mut s = Session::new(Mode::Temporary);
            s.push_user("what is this?");
            s.messages[0].media = vec![video(2.0), said(tone(1.0, &[]).as_bytes())];
            s
        };
        let mut s = chat();
        fit(&mut s, true, true);
        assert!(s.messages[0].media.len() == 2 && s.messages[0].content.as_str() == "what is this?");
        fit(&mut s, true, false);
        assert!(s.messages[0].media.len() == 1 && s.messages[0].media[0].sound.is_none());
        assert_eq!(s.messages[0].content.as_str(), "what is this?\n\n[Sent here, but you can't take it in: the sound of a video (0:02); the sound of a recording (0:01).]");
        let mut s = chat();
        fit(&mut s, false, false);
        assert!(s.messages[0].media.is_empty() && s.messages[0].content.as_str().contains("the pictures of a video"));
    }

    #[test]
    fn back_in_the_box() {
        let d = Draft::again(1, &video(5.0));
        assert!(d.picked().count() == 5 && (d.crop.picked() - 5.0).abs() < 0.01);
        let mut d = d;
        d.crop.pick(1.5, 4.0);
        let m = d.media();
        assert_eq!((m.frames.len(), (m.frames[0].at * 10.0).round(), (m.secs * 10.0).round()), (2, 5.0, 25.0));
        let quiet = Media { sound: None, ..video(4.0) };
        let d = Draft::again(1, &quiet);
        assert!(d.media().sound.is_none() && d.media().frames.len() == 4);
        assert!(is_media(std::path::Path::new("a.MP4")) && !is_media(std::path::Path::new("a.png")));
    }
}
