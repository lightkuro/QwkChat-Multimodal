//! Theater: two agents play a scene with each other in one chat, and the user directs. An experiment, and
//! off until it's turned on (Settings › Extensions).
//!
//! Each line is an ordinary reply by the chat's model, asked for with the actor's instructions, settings and voice;
//! in its request the actor's own lines are the assistant's and everything else is the user's. With conversation on
//! the lines are spoken, and the next one waits until the last was heard.

use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::api::{Effort, Role, Thinking};
use crate::secure::SecureText;
use crate::session::{Actor, Compose, Message, Session};
use crate::voices::{self, OTHER_VOICE, Say, Who};
use crate::{App, Bridge, PickItem, Purpose, busy, choices, extensions, flash, push_row, update_row};

/// After this many lines the scene pauses by itself, so it never plays on in an empty room.
const PAUSE_AFTER: u32 = 40;

#[derive(Default)]
pub struct Stage {
    on: bool,
    running: bool,
    /// the two actors, with what's different about their agents here
    cast: [Actor; 2],
    /// whose settings are open in the panel
    open: Option<usize>,
    /// whose line is next
    next: usize,
    /// whose line is being written
    speaking: Option<usize>,
    lines: u32,
    /// the chat's own, while an actor's are in place
    home: Option<Home>,
    voice: Option<(Who, String)>,
    wait: slint::Timer,
}

struct Home {
    agent: String,
    model: String,
    voice_model: String,
    thinking: Thinking,
}

impl Stage {
    pub fn is_on(&self) -> bool {
        self.on
    }

    /// The voice of the actor whose line it is, and how it's delivered.
    pub fn voice(&self) -> Option<(Who, String)> {
        self.voice.clone()
    }
}

fn name(a: &App, k: usize) -> String {
    let names = [0, 1].map(|k| {
        let c = &a.stage.cast[k];
        if c.name.is_empty() { a.agents.for_chat(&c.agent).name.clone() } else { c.name.clone() }
    });
    if names[0] == names[1] { format!("{} {}", names[k], k + 1) } else { names[k].clone() }
}

pub fn sync(a: &mut App) {
    let status = if !a.stage.running {
        if a.session.messages.is_empty() { "Pick two agents, set the scene if you like, and start. Turn on Talk to hear them.".to_string() } else { "Paused. Type a direction and press Enter, or Go on.".to_string() }
    } else {
        let k = a.stage.speaking.unwrap_or(a.stage.next);
        format!("{} · line {} · type to direct them at any time", name(a, k), a.stage.lines + 1)
    };
    let b = a.ui.global::<Bridge>();
    b.set_has_theater(true);
    b.set_theater_on(a.settings.ext.theater);
    b.set_theater(a.stage.on);
    b.set_th_running(a.stage.running);
    b.set_th_a(a.agents.for_chat(&a.stage.cast[0].agent).id.as_str().into());
    b.set_th_b(a.agents.for_chat(&a.stage.cast[1].agent).id.as_str().into());
    b.set_th_tuned_a(tuned(&a.stage.cast[0]));
    b.set_th_tuned_b(tuned(&a.stage.cast[1]));
    b.set_th_status(status.into());
    b.set_th_open(a.stage.open.map_or(-1, |k| k as i32));
    if let Some(k) = a.stage.open {
        sync_cast(a, k);
    }
}

/// Is anything about them different from their agent?
fn tuned(c: &Actor) -> bool {
    *c != Actor { agent: c.agent.clone(), ..Actor::default() }
}

/// The open actor's choices. (What's typed is in the boxes already.)
fn sync_cast(a: &App, k: usize) {
    let c = &a.stage.cast[k];
    let agent = a.agents.for_chat(&c.agent);
    let item = |id: &str, name: String, note: &str| PickItem { id: id.into(), name: name.into(), note: note.into() };
    let model = |id: &str| a.models.iter().find(|m| m.id == id).map(|m| m.name.clone()).unwrap_or_else(|| id.to_string());
    let of = |own: String| if own.is_empty() { "As the chat".to_string() } else { format!("As the agent ({own})") };
    let mut models = vec![item("", of(if agent.model.is_empty() { String::new() } else { model(&agent.model) }), "")];
    models.extend(a.models.iter().filter(|m| m.kind == "text").map(|m| item(&m.id, m.name.clone(), if m.loaded { "loaded" } else { "" })));
    if !c.model.is_empty() && !a.models.iter().any(|m| m.id == c.model) {
        models.push(item(&c.model, model(&c.model), "not in QwkTray now"));
    }
    let dialect = a.endpoint.kind.dialect();
    let mut levels = vec![item("", of(agent.effort.map(|e| e.label_for(dialect).to_string()).unwrap_or_default()), "")];
    levels.extend(Effort::ALL.into_iter().filter(|e| e.supported(dialect)).map(|e| item(e.label(), e.label_for(dialect).to_string(), "")));
    let voice = if !agent.voice_name.is_empty() { a.voices.name(&agent.voice_name).unwrap_or(&agent.voice_name).to_string() } else { agent.voice_style.clone() };
    let b = a.ui.global::<Bridge>();
    b.set_th_name_hint(agent.name.as_str().into());
    b.set_th_models(ModelRc::new(VecModel::from(models)));
    b.set_th_model(c.model.as_str().into());
    b.set_th_levels(ModelRc::new(VecModel::from(levels)));
    b.set_th_level(c.effort.map(|e| e.label()).unwrap_or("").into());
    b.set_th_voices(ModelRc::new(VecModel::from(voices::picks(&a.voices, a.session.folder, &if voice.is_empty() { "The chat's voice".to_string() } else { of(voice) }, "", &c.voice))));
    b.set_th_voice(c.voice.as_str().into());
    b.set_th_voice_models(ModelRc::new(VecModel::from(choices::media_items(a, "voice", &c.voice_model, &of(if agent.voice_model.is_empty() { String::new() } else { model(&agent.voice_model) })))));
    b.set_th_voice_model(c.voice_model.as_str().into());
}

/// Open an actor's settings, or close them (again, or -1).
pub fn open_cast(a: &mut App, k: i32) {
    let k = usize::try_from(k).ok().filter(|k| *k < 2 && a.stage.open != Some(*k));
    a.stage.open = k;
    let c = k.map(|k| a.stage.cast[k].clone()).unwrap_or_default();
    let b = a.ui.global::<Bridge>();
    b.set_th_name(c.name.as_str().into());
    b.set_th_part(c.part.as_str().into());
    b.set_th_style(c.style.as_str().into());
    sync(a);
}

/// Something about the open actor was changed. It counts from their next line.
pub fn set_cast(a: &mut App, key: &str, v: &str) {
    let Some(k) = a.stage.open else { return };
    let c = &mut a.stage.cast[k];
    let v = v.to_string();
    match key {
        "name" => c.name = v.trim().to_string(),
        "part" => c.part = v,
        "style" => c.style = v,
        "model" => c.model = v,
        "level" => c.effort = Effort::from_label(&v).filter(|_| !v.is_empty()),
        "voice" => c.voice = v,
        "voice_model" => c.voice_model = v,
        "reset" => {
            *c = Actor { agent: std::mem::take(&mut c.agent), ..Actor::default() };
            let b = a.ui.global::<Bridge>();
            for set in [Bridge::set_th_name, Bridge::set_th_part, Bridge::set_th_style] {
                set(&b, SharedString::new());
            }
        }
        _ => return,
    }
    sync(a);
}

/// The open actor's agent, in Settings; closing it there comes back here.
pub fn edit_actor(a: &mut App) {
    let Some(k) = a.stage.open else { return };
    let id = a.agents.for_chat(&a.stage.cast[k].agent).id.clone();
    choices::edit_agent(a, &id);
    let b = a.ui.global::<Bridge>();
    b.set_ed_back(true);
    b.set_settings_tab("agents".into());
    b.set_settings_open(true);
}

/// Settings › Extensions: the chip in the chat.
pub fn set_offered(a: &mut App, on: bool) {
    a.settings.ext.theater = on;
    let _ = a.settings.save();
    if !on && a.stage.on {
        set_on(a, false);
    }
    sync(a);
}

pub fn set_on(a: &mut App, on: bool) {
    if on && a.session.compose != Compose::Chat {
        return;
    }
    if !on {
        halt(a);
    } else if a.stage.cast.iter().all(|c| c.agent.is_empty()) {
        // the first two that aren't Default
        let mut ids = a.agents.usable(a.session.folder).filter(|g| !g.is_default()).map(|g| g.id.clone());
        for c in a.stage.cast.iter_mut() {
            c.agent = ids.next().unwrap_or_default();
        }
    }
    a.stage.on = on;
    sync(a);
}

pub fn set_actor(a: &mut App, k: usize, id: &str) {
    if let Some(c) = a.stage.cast.get_mut(k) {
        c.agent = id.to_string();
    }
    sync(a);
}

/// Another chat is on screen, or this one was wiped. The next one starts with the same two and their models and
/// voices; what was written about them stays with its own chat.
pub fn reset(a: &mut App) {
    leave(a);
    a.stage.wait.stop();
    let cast = std::mem::take(&mut a.stage.cast).map(|c| Actor { name: String::new(), part: String::new(), style: String::new(), ..c });
    a.stage = Stage { cast, ..Stage::default() };
    let b = a.ui.global::<Bridge>();
    for set in [Bridge::set_th_scene, Bridge::set_th_name, Bridge::set_th_part, Bridge::set_th_style] {
        set(&b, SharedString::new());
    }
    sync(a);
}

/// A saved chat was opened: its own two are back.
pub fn opened(a: &mut App) {
    if let [x, y] = a.session.cast.as_slice() {
        a.stage.cast = [x.clone(), y.clone()];
    }
    sync(a);
}

/// Start, or stop.
pub fn go(a: &mut App) {
    if a.stage.running {
        halt(a);
        sync(a);
        return;
    }
    if busy(a) {
        return;
    }
    if let Some(m) = choices::missing_model(a) {
        flash(a, &format!("This chat's model, {m}, isn't in QwkTray anymore: pick another one"));
        return;
    }
    let b = a.ui.global::<Bridge>();
    let scene = b.get_th_scene().trim().to_string();
    if !scene.is_empty() {
        b.set_th_scene("".into());
        note(a, &format!("Scene: {scene}"));
    }
    a.stage.running = true;
    a.stage.lines = 0;
    next_line(a);
}

fn note(a: &mut App, text: &str) {
    a.session.push_user(text);
    push_row(a, a.session.messages.len() - 1);
    let b = a.ui.global::<Bridge>();
    b.set_scroll_end(b.get_scroll_end() + 1);
}

fn halt(a: &mut App) {
    a.stage.running = false;
    a.stage.wait.stop();
    if a.stage.speaking.is_some() && busy(a) {
        crate::stop(a);
    }
    extensions::stop_reading(a);
}

/// Stop the line that's being said; the scene waits for a direction.
pub fn hush(a: &mut App) {
    halt(a);
    sync(a);
}

/// What the user types while the theater is on is a direction, for both. (None: it isn't on.)
pub fn direct(a: &mut App, text: &str) -> Option<bool> {
    if !a.stage.on {
        return None;
    }
    if text.trim().is_empty() {
        return Some(false);
    }
    let was = busy(a);
    extensions::stop_reading(a);
    a.stage.running = true;
    if a.stage.lines >= PAUSE_AFTER {
        a.stage.lines = 0;
    }
    if was {
        // (the line being written ends here; the direction goes after it)
        a.said = SecureText::from_str(text);
        crate::stop(a);
    } else {
        note(a, text.trim());
        next_line(a);
    }
    sync(a);
    Some(true)
}

/// How actor `k` sounds: as set here, as their agent, as the chat, or as Settings say. Two people never share one
/// voice by accident: the second gets another when they would.
fn voice_of(a: &App, k: usize) -> (Who, String) {
    let of = |k: usize| {
        let c = &a.stage.cast[k];
        let agent = a.agents.for_chat(&c.agent);
        let e = &a.settings.ext;
        let from = [Say { voice: &c.voice, style: "" }, Say { voice: &agent.voice_name, style: &agent.voice_style }, Say { voice: &a.session.voice, style: "" }, Say { voice: &e.voice_name, style: &e.voice_style }];
        voices::choose(&from, Some(&c.style), &|v| a.voices.has(v))
    };
    let mine = of(k);
    let c = &a.stage.cast[k];
    if k == 1 && c.voice.is_empty() && c.style.trim().is_empty() && mine.0 == of(0).0 { (Who::Described(OTHER_VOICE.into()), String::new()) } else { mine }
}

/// The voice model of actor `k`, in the chat's place.
fn voice_model_of(a: &App, k: usize) -> String {
    let c = &a.stage.cast[k];
    [&c.voice_model, &a.agents.for_chat(&c.agent).voice_model].into_iter().find(|m| !m.is_empty()).unwrap_or(&a.session.voice_model).clone()
}

/// Run `f` with the voice of whoever said line `index` (reading it aloud later).
pub fn as_actor<T>(a: &mut App, index: usize, f: impl FnOnce(&mut App) -> T) -> T {
    let k = match a.session.messages.get(index).and_then(|m| m.speaker.as_ref()).map(|s| s.0.as_str()) {
        Some("a") => 0,
        Some("b") => 1,
        _ => return f(a),
    };
    if a.stage.speaking.is_some() {
        return f(a);
    }
    let voice = voice_of(a, k);
    let model = voice_model_of(a, k);
    let was = std::mem::replace(&mut a.session.voice_model, model);
    a.stage.voice = Some(voice);
    let out = f(a);
    a.stage.voice = None;
    a.session.voice_model = was;
    out
}

/// Put the actor's agent, model and voice in place, and ask for the line.
fn next_line(a: &mut App) {
    if !a.stage.running || busy(a) || a.closing {
        return;
    }
    let k = a.stage.next;
    let c = a.stage.cast[k].clone();
    let agent = a.agents.for_chat(&c.agent).clone();
    let (voice, voice_model) = (voice_of(a, k), voice_model_of(a, k));
    a.stage.speaking = Some(k);
    a.stage.voice = Some(voice);
    a.stage.home = Some(Home { agent: a.session.agent.clone(), model: a.session.model.clone(), voice_model: std::mem::replace(&mut a.session.voice_model, voice_model), thinking: a.session.thinking });
    a.session.agent = agent.id.clone();
    // (an agent's own level is for thinking things over; in a conversation nobody waits for that unless asked to here)
    if let Some(e) = c.effort.or(agent.effort.filter(|_| !a.session.talk)) {
        a.session.thinking.effort = e;
    }
    let there = |m: &String| !m.is_empty() && (a.models.is_empty() || a.models.iter().any(|x| x.id == *m));
    let model = [&c.model, &agent.model].into_iter().find(|m| there(m)).cloned().unwrap_or_default();
    if !model.is_empty() && a.gateway.is_some() && model != a.session.model {
        a.session.model = model;
        choices::point_at_model(a);
    }
    crate::start_stream(a, Purpose::Reply);
    let i = a.session.messages.len() - 1;
    a.session.messages[i].speaker = Some((["a", "b"][k].to_string(), name(a, k)));
    update_row(a, i);
    let b = a.ui.global::<Bridge>();
    b.set_scroll_end(b.get_scroll_end() + 1);
    sync(a);
}

/// The chat gets its own agent, model and the rest back.
fn leave(a: &mut App) {
    a.stage.speaking = None;
    a.stage.voice = None;
    if let Some(h) = a.stage.home.take() {
        a.session.agent = h.agent;
        a.session.voice_model = h.voice_model;
        a.session.thinking = h.thinking;
        if a.session.model != h.model {
            a.session.model = h.model;
            choices::point_at_model(a);
        }
    }
}

/// While the chat is saved it has its own agent and model, whoever is on stage.
pub fn swap_home(a: &mut App) {
    if let Some(h) = a.stage.home.as_mut() {
        std::mem::swap(&mut a.session.agent, &mut h.agent);
        std::mem::swap(&mut a.session.model, &mut h.model);
        std::mem::swap(&mut a.session.voice_model, &mut h.voice_model);
        std::mem::swap(&mut a.session.thinking, &mut h.thinking);
    }
    // (the two are kept with a chat they play in)
    if a.stage.on {
        a.session.cast = a.stage.cast.to_vec();
    }
}

/// A line's request: as this actor sees the scene.
pub fn rewrite(a: &App, s: &mut Session) {
    let Some(k) = a.stage.speaking.filter(|_| a.stage.on) else { return };
    let (me, other) = (name(a, k), name(a, 1 - k));
    let text = format!(
        "You are {me}, in a scene with {other}. Speak only as {me}: write just your next line or two (at most about sixty words), as you would say it, and leave {other}'s words and actions to {other}. Don't start with your name. A part that starts with \"{DIRECTION}\" is the director talking: follow it, but never mention, answer or write one yourself; nobody in the scene heard it. Move the scene on: react, disagree, ask, reveal."
    );
    if !s.system_prompt.is_empty() {
        s.system_prompt.push_str("\n\n");
    }
    s.system_prompt.push_str(&text);
    let part = a.stage.cast[k].part.trim();
    if !part.is_empty() {
        s.system_prompt.push_str(&format!("\n\nAbout {me} in this scene: {part}"));
    }
    s.messages = lines(&s.messages[s.context_start()..], ["a", "b"][k]);
    let summary = s.summary().to_string();
    s.compactions.clear();
    if !summary.is_empty() {
        s.compactions.push(crate::session::Compaction { at: 0, summary: SecureText::from_str(&summary) });
    }
}

/// How what the director says starts. (Not in brackets: the actors would pick those up, and a voice reads them out.)
const DIRECTION: &str = "Direction:";

/// The scene as `me` sees it: their own lines are the assistant's; turns alternate, starting and ending with the
/// others'.
fn lines(all: &[Message], me: &str) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::new();
    for m in all.iter().filter(|m| m.aside.is_none() && m.role != Role::Tool && !m.content.is_empty()) {
        let own = m.role == Role::Assistant && m.speaker.as_ref().is_some_and(|s| s.0 == me);
        let role = if own { Role::Assistant } else { Role::User };
        let text = match m.role {
            Role::User => format!("{DIRECTION} {}", m.content.as_str()),
            _ => m.content.as_str().to_string(),
        };
        if out.is_empty() && own {
            out.push(Message::new(Role::User, "Direction: The scene begins."));
        }
        match out.last_mut().filter(|l| l.role == role) {
            Some(l) => {
                l.content.push_str("\n\n");
                l.content.push_str(&text);
            }
            None => out.push(Message::new(role, &text)),
        }
    }
    if out.last().is_none_or(|l| l.role == Role::Assistant) {
        out.push(Message::new(Role::User, if out.is_empty() { "Direction: The scene begins. You speak first." } else { "Direction: Go on." }));
    }
    out
}

/// Some models sign their lines all the same.
fn unsigned(text: &str, name: &str) -> usize {
    let t = text.trim_start();
    let bare = t.trim_start_matches(['*', '_', '"']);
    match bare.get(..name.len()) {
        Some(n) if n.eq_ignore_ascii_case(name) => {
            let rest = &bare[name.len()..];
            let after = rest.trim_start_matches(['*', '_', ' ']);
            after.strip_prefix(':').map(|r| text.len() - r.trim_start_matches(['*', '_', ' ']).len()).unwrap_or(0)
        }
        _ => 0,
    }
}

/// A line ended: the next one, once this one was heard or could be read.
pub fn turn_over(a: &mut App, ok: bool) {
    let Some(k) = a.stage.speaking else { return };
    if let Some(i) = a.session.messages.len().checked_sub(1).filter(|_| ok) {
        let who = name(a, k);
        let m = &mut a.session.messages[i];
        let cut = unsigned(m.content.as_str(), &who);
        if cut > 0 && a.reading.is_none() {
            m.content = SecureText::from_str(&m.content.as_str()[cut..].to_string());
            update_row(a, i);
        }
    }
    leave(a);
    if !a.said.is_empty() {
        let t = std::mem::replace(&mut a.said, SecureText::new());
        note(a, t.as_str());
        a.stage.next = 1 - k;
        next_line(a);
        return;
    }
    if ok {
        a.stage.next = 1 - k;
        a.stage.lines += 1;
    } else {
        a.stage.running = false;
    }
    if a.stage.running && a.stage.lines >= PAUSE_AFTER {
        a.stage.running = false;
        flash(a, "The scene paused by itself: press Go on to keep it going");
    }
    if a.stage.running && a.reading.is_none() {
        cue(a, 1500);
    }
    sync(a);
}

/// What was being spoken has been heard.
pub fn quiet(a: &mut App) {
    if a.stage.running && a.stage.speaking.is_none() && !busy(a) {
        cue(a, 300);
    }
}

fn cue(a: &mut App, ms: u64) {
    a.stage.wait.start(slint::TimerMode::SingleShot, Duration::from_millis(ms), || {
        crate::app(|a| {
            if a.reading.is_none() {
                next_line(a);
            }
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_actor_sees_the_scene_their_way() {
        let line = |who: &str, t: &str| {
            let mut m = Message::new(Role::Assistant, t);
            m.speaker = Some((who.into(), who.into()));
            m
        };
        let all = vec![Message::new(Role::User, "Scene: a ferry at night"), line("a", "Cold out here."), line("b", "It's the sea."), Message::new(Role::User, "a horn sounds"), line("a", "What was that?")];
        let show = |me: &str| lines(&all, me).iter().map(|m| (m.role, m.content.as_str().to_string())).collect::<Vec<_>>();
        assert_eq!(show("a"), [(Role::User, "Direction: Scene: a ferry at night".to_string()), (Role::Assistant, "Cold out here.".into()), (Role::User, "It's the sea.\n\nDirection: a horn sounds".into()), (Role::Assistant, "What was that?".into()), (Role::User, "Direction: Go on.".into())]);
        assert_eq!(show("b"), [(Role::User, "Direction: Scene: a ferry at night\n\nCold out here.".to_string()), (Role::Assistant, "It's the sea.".into()), (Role::User, "Direction: a horn sounds\n\nWhat was that?".into())]);
        assert_eq!(lines(&[], "a")[0].content.as_str(), "Direction: The scene begins. You speak first.");
        assert_eq!(lines(&all[1..2], "a")[0].content.as_str(), "Direction: The scene begins.");
    }

    #[test]
    fn names_are_taken_off() {
        let off = |t: &str| t[unsigned(t, "Mara")..].to_string();
        assert_eq!((off("Mara: Hello."), off("**Mara:** Hello."), off("Mara, wait."), off("Hello, Mara: hi")), ("Hello.".into(), "Hello.".into(), "Mara, wait.".into(), "Hello, Mara: hi".to_string()));
    }
}
