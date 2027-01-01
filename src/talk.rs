//! Conversation: replies spoken while they're still being written, the chat's own voice, and the microphone (to
//! dictate a message, or to talk back and forth).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::api::{Effort, Role};
use crate::extensions::{self, Part, SpeechWork};
use crate::secure::{SecureBuf, SecureText};
use crate::session::{Compose, Mode};
use crate::sound::{self, Heard};
use crate::tools::SpeechAsk;
use crate::{App, Bridge, banner, busy, clip, flash, hearing, media, save_current, swap, theater, voices};

// ---- speaking along -------------------------------------------------------------------------------------------

/// A reply being spoken while it's written.
pub struct LiveRead {
    tx: mpsc::Sender<Part>,
    cancel: Arc<AtomicBool>,
    index: usize,
    /// how much of the reply was handed over
    fed: usize,
}

/// Are new replies in this chat spoken by themselves?
pub fn spoken(a: &App) -> bool {
    a.session.compose == Compose::Chat && (a.session.talk || if a.seat == 0 { a.settings.ext.auto_read } else { a.aloud }) && extensions::can_speak(a)
}

/// Can the voice model work while the chat's model stays loaded?
fn side_by_side(a: &App) -> bool {
    let Some(voice) = extensions::voice_model(a, None) else { return false };
    if a.models.iter().any(|m| m.id == voice && !m.there().is_empty()) {
        return true; // (the other PC speaks)
    }
    let chat = &a.endpoint.preset;
    let now: Vec<_> = a.models.iter().map(|m| crate::server::ModelInfo { loaded: m.id == *chat, policy: "auto".into(), ..m.clone() }).collect();
    let fits = a.models.iter().find(|m| m.id == voice).is_some_and(|m| !m.large && (a.gpu_gb <= 0.0 || m.vram_gb <= a.gpu_gb));
    fits && swap::must_go(&now, &voice, &[], a.gpu_gb).is_empty()
}

/// Reply `index` is about to be written: get ready to speak along.
pub fn reply_starts(a: &mut App, index: usize) {
    let running = a.live_read.as_ref().is_some_and(|l| a.reading.as_ref().is_some_and(|r| Arc::ptr_eq(&r.cancel, &l.cancel)));
    if running {
        // (the same turn, after a tool call)
        let l = a.live_read.as_mut().unwrap();
        (l.index, l.fed) = (index, 0);
        return;
    }
    a.live_read = None;
    if !spoken(a) || !a.settings.ext.live_voice || !side_by_side(a) {
        return;
    }
    let Some(work) = SpeechWork::new(a, &SpeechAsk::default()) else { return };
    let (tx, rx) = mpsc::channel();
    let cancel = extensions::read_parts(a, index, work, rx);
    a.live_read = Some(LiveRead { tx, cancel, index, fed: 0 });
}

/// Hand over the sentences that are finished (`all`: the rest too).
pub fn feed(a: &mut App, all: bool) {
    let Some(l) = a.live_read.as_mut() else { return };
    let Some(m) = a.session.messages.get(l.index) else { return };
    let new = m.content.as_str().get(l.fed..).unwrap_or("");
    let cut = if all { new.len() } else { finished(new) };
    if cut == 0 {
        return;
    }
    let text = extensions::speech_text(&new[..cut]);
    l.fed += cut;
    if !text.is_empty() {
        let _ = l.tx.send((l.index, SecureText::from_str(&text)));
    }
}

/// The turn is over. True when its last reply is being spoken already.
pub fn reply_ended(a: &mut App, index: usize, ok: bool) -> bool {
    if a.live_read.as_ref().is_some_and(|l| l.index == index) && ok {
        feed(a, true);
    }
    let Some(l) = a.live_read.take() else { return false };
    // (dropping its sender lets the voice finish what it has)
    ok && !l.cancel.load(Ordering::SeqCst)
}

/// How much of `t` is whole sentences that can be spoken now: up to the last end of a sentence, never inside code
/// or a table, and not so little that it sounds clipped.
pub fn finished(t: &str) -> usize {
    // a tool call written as text is never spoken
    let t = &t[..["<tool", "<function", "<|"].iter().filter_map(|x| t.find(x)).min().unwrap_or(t.len())];
    let mut best = 0;
    let mut line = 0;
    let mut chars = t.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let next = chars.peek().map(|n| n.1);
        let at = i + c.len_utf8();
        let words = t[line..i].trim();
        let end = match c {
            '\n' => {
                line = at;
                true
            }
            // ("1. " at a line's start is a list's number; "e.g. " and "Mr. " end nothing)
            '.' => next.is_some_and(char::is_whitespace) && !words.chars().all(|d| d.is_ascii_digit()) && !["e.g", "i.e", "Mr", "Mrs", "Ms", "Dr", "vs", "etc"].iter().any(|x| words.ends_with(x)),
            '!' | '?' | '…' => next.is_some_and(char::is_whitespace),
            _ => false,
        };
        if end && t[..at].matches("```").count() % 2 == 0 && !words.starts_with('|') && t[..at].trim().chars().count() >= 12 && !open_bracket(&t[..at]) {
            best = at;
        }
    }
    best
}

/// Does it end inside a [direction]? (One that goes on for long isn't one.)
fn open_bracket(t: &str) -> bool {
    t.rfind('[').is_some_and(|i| !t[i..].contains(']') && t[i..].chars().count() < 120)
}

// ---- conversation mode and the chat's voice --------------------------------------------------------------------

pub fn set_talk(a: &mut App, on: bool) {
    if on && !extensions::can_speak(a) {
        flash(a, "Conversation needs a voice model in QwkTray");
        return;
    }
    a.session.talk = on;
    if on {
        // (nobody waits for a train of thought in a conversation)
        let quick = a.session.thinking.effort == Effort::Off || !Effort::Off.supported(a.endpoint.kind.dialect());
        if !quick {
            a.session.thinking.effort = Effort::Off;
            crate::sync_thinking(a);
        }
        flash(a, match (quick, side_by_side(a)) {
            (_, false) => "Conversation is on. This voice model doesn't fit beside the chat model, so they take turns and answers come slower.",
            (false, _) => "Conversation is on, with thinking off in this chat so answers come quickly.",
            _ => "Conversation is on: replies are short and spoken.",
        });
        warm_up(a);
    } else {
        extensions::stop_reading(a);
        flash(a, "Conversation is off");
    }
    // (the model's own switch for spoken conversation goes along)
    crate::choices::sync_models(a);
    if a.mode == Mode::Saved {
        save_current(a);
    }
    sync_voice(a);
}

/// Have the voice (and its sample) ready before the first answer needs it, when it fits beside the chat's model.
fn warm_up(a: &mut App) {
    let Some(work) = SpeechWork::new(a, &SpeechAsk::default()).filter(|_| side_by_side(a)) else { return };
    extensions::used(a, work.model());
    crate::seats::spawn(move || work.warm_up());
}

fn voice_label(a: &App, w: &voices::Who) -> String {
    match w {
        voices::Who::Library(id) => a.voices.name(id).unwrap_or("a locked voice").to_string(),
        voices::Who::Server(n) => n.clone(),
        voices::Who::Described(_) => "Default voice".into(),
    }
}

/// The voice picker in the chat, and conversation's switches.
pub fn sync_voice(a: &mut App) {
    let own = std::mem::take(&mut a.session.voice);
    let default = voice_label(a, &extensions::who(a, &SpeechAsk::default()).0);
    a.session.voice = own;
    let now = voice_label(a, &extensions::who(a, &SpeechAsk::default()).0);
    let items = voices::picks(&a.voices, a.session.folder, &if default == "Default voice" { default } else { format!("Default ({default})") }, "the agent's, or Settings'", &a.session.voice);
    let models = crate::choices::media_items(a, "voice", &a.session.voice_model, "Default model");
    let b = a.ui.global::<Bridge>();
    b.set_talk(a.session.talk);
    b.set_chat_voice(a.session.voice.as_str().into());
    b.set_chat_voice_name(now.into());
    b.set_chat_voice_items(ModelRc::new(VecModel::from(items)));
    b.set_chat_model_items(ModelRc::new(VecModel::from(models)));
    b.set_chat_voice_model(a.session.voice_model.as_str().into());
    b.set_live_voice(a.settings.ext.live_voice);
    b.set_barge_in(a.settings.ext.barge_in);
    a.remote_dirty = true;
}

pub fn set_chat_voice(a: &mut App, id: &str) {
    a.session.voice = id.to_string();
    changed(a);
}

pub fn set_chat_voice_model(a: &mut App, id: &str) {
    a.session.voice_model = id.to_string();
    changed(a);
}

fn changed(a: &mut App) {
    if a.mode == Mode::Saved {
        save_current(a);
    }
    sync_voice(a);
}

/// Words that come this soon after a spoken message, while it's being answered, are its second half.
const GOES_ON: Duration = Duration::from_secs(7);

// ---- the microphone -------------------------------------------------------------------------------------------

/// The microphone is on.
pub struct Mic {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
}

fn state(a: &App, s: &str) {
    a.ui.global::<Bridge>().set_mic(s.into());
}

pub fn toggle_mic(a: &mut App) {
    if a.mic.is_some() {
        if a.session.talk && (a.reading.is_some() || busy(a)) {
            interrupt(a);
        } else {
            mic_off(a);
        }
        return;
    }
    // the chat's model hears it itself, when that's chosen and it can (a scene needs the words)
    let itself = hearing::direct(a) && a.session.compose == Compose::Chat && !a.stage.is_on() && crate::choices::hears(a) != Some(false);
    let m = if itself { None } else { hearing::chosen(a) };
    if !itself && m.is_none() {
        flash(a, if hearing::direct(a) { "This chat's model can't hear, and there's no recognition model to write your words down" } else { "No speech recognition model was found: see Settings › Pictures & voice" });
        return;
    }
    if hearing::direct(a) && !itself {
        flash(a, "This chat's model can't hear, so your words are written down");
    }
    let mic = Mic { stop: Arc::new(AtomicBool::new(false)), paused: Arc::new(AtomicBool::new(false)) };
    let (stop, paused) = (mic.stop.clone(), mic.paused.clone());
    a.mic = Some(mic);
    a.hear_timer.stop();
    state(a, "starting");
    let (slot, exe, gw) = (a.hearing.clone(), hearing::program(&a.settings), a.gateway);
    // (in a conversation a pause means "your turn"; dictating, people stop to think)
    let hang = if a.session.talk { 1000 } else { 1200 };
    crate::seats::spawn(move || {
        let port = m.as_ref().map_or(Ok(0), |m| hearing::ready(&slot, exe, gw, m));
        let port = match port {
            Ok(p) if !stop.load(Ordering::SeqCst) => p,
            Ok(_) => return,
            Err(e) => return failed(stop, format!("The microphone couldn't start: {e}.")),
        };
        let (tx, rx) = mpsc::channel();
        sound::listen(stop.clone(), paused, hang, move |h| {
            let _ = tx.send(h);
        });
        on(&stop, |a| state(a, "listening"));
        listen(&rx, m.as_ref().map(|m| (port, m)), &stop);
    });
}

fn mine(a: &App, stop: &Arc<AtomicBool>) -> bool {
    a.mic.as_ref().is_some_and(|m| Arc::ptr_eq(&m.stop, stop))
}

/// Run `f` in the window's thread if this microphone is still the one that's on.
fn on(stop: &Arc<AtomicBool>, f: impl FnOnce(&mut App) + Send + 'static) {
    let s = stop.clone();
    crate::later(move |a| {
        if mine(a, &s) {
            f(a);
        }
    });
}

fn failed(stop: Arc<AtomicBool>, e: String) {
    on(&stop, move |a| {
        mic_off(a);
        banner(a, "error", &e);
    });
}

/// Turn what the microphone brings into words, on a worker thread, until it's off.
/// (`by`: who writes them down; nobody when the chat's model hears it itself.)
fn listen(rx: &mpsc::Receiver<Heard>, by: Option<(u16, &hearing::Model)>, stop: &Arc<AtomicBool>) {
    let mut said = SecureBuf::new();
    let mut live: Option<hearing::Live> = None;
    while let Ok(h) = rx.recv() {
        match h {
            Heard::Level(l) => on(stop, move |a| level(a, l)),
            Heard::Start => {
                said = SecureBuf::with_capacity(256 * 1024);
                if let Some((port, _)) = by.filter(|(_, m)| m.live) {
                    let s = stop.clone();
                    live = hearing::Live::open(port, move |t| {
                        let t = t.to_string();
                        on(&s, move |a| a.ui.global::<Bridge>().set_mic_text(t.into()));
                    });
                }
                on(stop, |a| {
                    state(a, "hearing");
                    // (with headphones: talking over the app stops it)
                    if a.settings.ext.barge_in && a.session.talk && a.reading.as_ref().is_some_and(|r| r.heard) {
                        interrupt(a);
                    }
                });
            }
            Heard::Sound(f) => {
                said.extend(f.as_bytes());
                if live.as_mut().is_some_and(|l| !l.send(f.as_bytes())) {
                    live = None;
                }
            }
            Heard::End => {
                on(stop, |a| state(a, "working"));
                let all = std::mem::replace(&mut said, SecureBuf::new());
                let along = live.take().and_then(|l| l.finish());
                // (less than a third of a second is a knock, not a word; the pause at the end counts too)
                let short = all.len() < sound::MIC_RATE as usize * 2 * 13 / 10;
                let Some((port, m)) = by else {
                    on(stop, move |a| if short { state(a, "listening") } else { heard_sound(a, all) });
                    continue;
                };
                let text = match along {
                    Some(t) => Ok(t),
                    None if short => Ok(SecureText::new()),
                    None => hearing::transcribe(port, m, &clip::from_pcm(all.as_bytes(), 1, sound::MIC_RATE)),
                };
                match text {
                    Ok(t) => on(stop, move |a| heard(a, t)),
                    Err(e) => return failed(stop.clone(), format!("The recognition model stopped answering ({e}).")),
                }
            }
            Heard::Failed(e) => return failed(stop.clone(), e),
        }
    }
}

fn level(a: &mut App, l: f32) {
    // the app doesn't listen to itself: without headphones the microphone hears the speakers
    // (until its voice is really heard the user may go on talking)
    let speaking = a.reading.as_ref().is_some_and(|r| r.heard);
    let rest = speaking && !a.settings.ext.barge_in;
    if let Some(m) = &a.mic {
        m.paused.store(rest, Ordering::SeqCst);
    }
    a.ui.global::<Bridge>().set_mic_level(if rest { 0.0 } else { l });
}

/// Words were understood: in a conversation they're sent, otherwise they go in the message box.
fn heard(a: &mut App, text: SecureText) {
    state(a, "listening");
    let b = a.ui.global::<Bridge>();
    b.set_mic_text("".into());
    if text.is_empty() || a.closing || b.get_screen().as_str() != "chat" {
        return;
    }
    if !a.session.talk || a.session.compose != Compose::Chat {
        b.set_dictated(text.as_str().into());
        b.set_dictate_gen(b.get_dictate_gen() + 1);
        return;
    }
    if a.stage.is_on() {
        say(a, text);
        return;
    }
    let answering = busy(a) || a.reading.is_some();
    // someone who only paused goes on talking: it belongs to what they said a moment ago, answered as one
    let last = a.session.messages.iter().rposition(|m| m.role == Role::User && m.aside.is_none());
    let mut text = text;
    if let (true, Some(i), true) = (answering, last, a.said_at.is_some_and(|t| t.elapsed() < GOES_ON)) {
        let mut whole = SecureText::from_str(if a.said.is_empty() { a.session.messages[i].content.as_str() } else { a.said.as_str() });
        whole.push_str(" ");
        whole.push_str(text.as_str());
        text = whole;
        if a.attachments.is_empty() {
            a.attachments = a.session.messages[i].images.clone();
        }
        a.editing = Some(i);
    }
    if answering {
        interrupt(a);
    }
    if busy(a) {
        // (sent as soon as that has ended)
        a.said = text;
        return;
    }
    say(a, text);
}

/// The chat's model hears it itself: in a conversation it's sent, otherwise it goes in the message box.
fn heard_sound(a: &mut App, pcm: SecureBuf) {
    state(a, "listening");
    if a.closing || a.ui.global::<Bridge>().get_screen().as_str() != "chat" || a.session.compose != Compose::Chat {
        return;
    }
    let said = media::said(pcm.as_bytes());
    if !a.session.talk {
        media::put(a, &said);
        crate::sync_composer(a);
        return;
    }
    let answering = busy(a) || a.reading.is_some();
    let last = a.session.messages.iter().rposition(|m| m.role == Role::User && m.aside.is_none());
    if let (true, Some(i), true, true) = (answering, last, a.said_at.is_some_and(|t| t.elapsed() < GOES_ON), a.speaking.is_empty()) {
        // (it goes on from what was said a moment ago: answered as one)
        a.speaking = a.session.messages[i].media.clone();
        a.editing = Some(i);
    }
    a.speaking.push(said);
    if answering {
        interrupt(a);
    }
    if !busy(a) {
        say_sound(a);
    }
}

fn say_sound(a: &mut App) {
    a.said_at = Some(Instant::now());
    // (words and pictures of the message it belongs to stay with it)
    let (text, images) = match a.editing.and_then(|i| a.session.messages.get(i)) {
        Some(m) => (m.content.clone(), m.images.clone()),
        None => (SecureText::new(), Vec::new()),
    };
    if a.attachments.is_empty() {
        a.attachments = images;
    }
    if !crate::send(a, text.as_str()) {
        // (it couldn't go now: it waits in the box)
        for m in std::mem::take(&mut a.speaking) {
            media::put(a, &m);
        }
        crate::sync_composer(a);
    }
}

fn say(a: &mut App, text: SecureText) {
    a.said_at = Some(Instant::now());
    if !crate::send(a, text.as_str()) {
        // (it couldn't go now: the words aren't lost)
        let b = a.ui.global::<Bridge>();
        b.set_dictated(text.as_str().into());
        b.set_dictate_gen(b.get_dictate_gen() + 1);
    }
}

/// A turn ended: send what was said meanwhile.
pub fn turn_over(a: &mut App) {
    if !a.said.is_empty() && !busy(a) {
        let t = std::mem::replace(&mut a.said, SecureText::new());
        say(a, t);
    }
    if !a.speaking.is_empty() && !busy(a) {
        say_sound(a);
    }
}

/// Stop what it's saying (and writing), to say something else.
pub fn interrupt(a: &mut App) {
    if a.stage.is_on() {
        theater::hush(a);
        return;
    }
    if busy(a) {
        crate::stop(a);
    }
    extensions::stop_reading(a);
}

pub fn mic_off(a: &mut App) {
    if let Some(m) = a.mic.take() {
        m.stop.store(true, Ordering::SeqCst);
        linger(a);
    }
    let b = a.ui.global::<Bridge>();
    b.set_mic("".into());
    b.set_mic_text("".into());
    b.set_mic_level(0.0);
}

/// Keep the recognition model a little longer, in case the microphone comes back on.
pub fn linger(a: &mut App) {
    a.hear_timer.start(slint::TimerMode::SingleShot, hearing::LINGER, crate::seats::seated(|| {
        crate::app(|a| {
            if a.mic.is_none() {
                hearing::close(&a.hearing);
            }
        })
    }));
}

pub fn set_live_voice(a: &mut App, on: bool) {
    a.settings.ext.live_voice = on;
    let _ = a.settings.save();
    sync_voice(a);
}

pub fn set_barge_in(a: &mut App, on: bool) {
    a.settings.ext.barge_in = on;
    let _ = a.settings.save();
    sync_voice(a);
}

#[cfg(test)]
mod tests {
    use super::finished;

    #[test]
    fn only_whole_sentences_are_spoken() {
        let upto = |t: &str| t[..finished(t)].to_string();
        assert_eq!(upto("Sure, that works. And then we"), "Sure, that works.");
        assert_eq!(upto("Sure, that works"), "");
        // too short to stand alone: it waits for the next one
        assert_eq!(upto("Hi. How"), "");
        assert_eq!(upto("Hi. How are you today? I"), "Hi. How are you today?");
        assert_eq!(upto("Ask Dr. Weber about it, e.g. on"), "");
        assert_eq!(upto("It costs 3.50 euros in all"), "");
        assert_eq!(upto("First things first:\n1. Wash"), "First things first:\n");
        // not inside code, a table, or a tool call written as text
        assert_eq!(upto("Look at this one.\n```\nlet a = 1. ;\nfoo! bar"), "Look at this one.\n");
        assert_eq!(upto("Here is a table.\n| a. b | c |\n| d"), "Here is a table.\n");
        assert_eq!(upto("I will look it up. <tool_call>{\"a\": 1}\nx "), "I will look it up.");
        assert_eq!(upto(""), "");
    }
}
