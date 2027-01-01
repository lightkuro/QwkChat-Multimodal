//! Sharing the GPU between the chat's model and the ones that make pictures and speech.
//!
//! QwkTray's gateway decides what fits beside what: a small chat model can stay while a small voice speaks, a
//! large one has to go. But it also keeps a model that was just used on the GPU for a while (its hold time), so
//! that apps don't fight over it. Here the model in the way is usually our own chat's, which is only waiting for
//! the picture, so this window unloads its own models itself instead of sitting that time out. Models other apps
//! loaded are left to the gateway.
//!
//! With another PC (QwkTray's Multi-device), the tray may have that one make the picture or speech so that the model here
//! can stay. Before anything of ours goes, the tray is asked; a tray that doesn't say so has it made here.
//!
//! After a picture or speech the user asked for, the chat's model is loaded again once things are quiet. When the
//! model itself asked, its reply goes on, and that request loads it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use slint::ComponentHandle;

use crate::server::{self, Kind, ModelInfo};
use crate::session::Compose;
use crate::{App, Bridge, app, later};

/// Quiet time after a picture or speech before the chat's model comes back (another picture may follow).
const BACK_AFTER: Duration = Duration::from_secs(15);
/// The gateway's list of what's loaded is a few seconds old; what we used within this time counts as loaded.
const FRESH: Duration = Duration::from_secs(12);

/// What a worker thread needs to make room.
#[derive(Clone)]
pub struct Room {
    pub port: u16,
    /// models this window used, so may unload
    pub mine: Vec<String>,
    /// loaded for certain, whatever the list says
    pub fresh: Vec<String>,
    /// memory for models, GB (0: unknown)
    pub gpu: f64,
}

/// The loaded models that must go before `want` can load, by the gateway's own rules. Empty when it fits, is
/// loaded already, or can't be loaded at all (then the gateway says why).
pub fn must_go(models: &[ModelInfo], want: &str, fresh: &[String], gpu: f64) -> Vec<String> {
    let Some(w) = models.iter().find(|m| m.id == want) else { return Vec::new() };
    if w.loaded || w.policy == "manual" || (w.kind != "text" && !w.on.is_empty()) {
        return Vec::new();
    }
    let elsewhere = |m: &ModelInfo| m.kind != "text" && !m.on.is_empty();
    let others: Vec<&ModelInfo> = models.iter().filter(|m| m.id != want && !elsewhere(m) && (m.loaded || fresh.contains(&m.id))).collect();
    if w.large {
        return others.iter().map(|m| m.id.clone()).collect();
    }
    if others.iter().any(|m| m.large && m.policy == "keep") {
        return Vec::new();
    }
    let mut out: Vec<String> = others.iter().filter(|m| m.large).map(|m| m.id.clone()).collect();
    let mut small: Vec<&&ModelInfo> = others.iter().filter(|m| !m.large).collect();
    // two text models never run side by side
    if w.kind == "text" {
        out.extend(small.iter().filter(|m| m.kind == "text").map(|m| m.id.clone()));
        small.retain(|m| m.kind != "text");
    }
    // the chat's own model goes last
    small.sort_by_key(|m| m.kind == "text");
    let mut used: f64 = small.iter().map(|m| m.vram_gb).sum();
    for m in small {
        if gpu <= 0.0 || used + w.vram_gb <= gpu {
            break;
        }
        if m.policy != "keep" {
            used -= m.vram_gb;
            out.push(m.id.clone());
        }
    }
    // it can't fit even so: the gateway will say why, and nothing is unloaded in vain
    if gpu > 0.0 && used + w.vram_gb > gpu {
        return Vec::new();
    }
    out
}

/// The RAM a model could get now if the ones loaded now went: what's free, and what those hold.
pub fn ram_room(models: &[ModelInfo], free: Option<f64>) -> Option<f64> {
    free.map(|f| f + models.iter().filter(|m| m.loaded).map(|m| m.ram_gb).sum::<f64>())
}

fn short_of_ram(m: &ModelInfo, room: Option<f64>) -> Option<String> {
    let room = room.filter(|r| m.ram_gb > r + 1.0)?;
    Some(format!("low on RAM ({room:.0} GB free)"))
}

/// What an agent's (or a page's) models take, line by line, and whether they can work side by side. `kind`: "ok",
/// "swap" (one makes room for another, which takes time) or "no" (one doesn't fit at all).
///
/// `ram`: what's free for models now, with those loaded now gone (None: not known). A model that needs more is "ram".
pub fn fit(models: &[ModelInfo], text: &str, others: &[&str], gpu: f64, ram: Option<f64>) -> (&'static str, Vec<String>) {
    let find = |id: &str| models.iter().find(|m| m.id == id);
    let mut kind = "ok";
    let mut out = Vec::new();
    let chat = if text.is_empty() { models.iter().find(|m| m.kind == "text" && m.current) } else { find(text) };
    let list: Vec<&ModelInfo> = chat.into_iter().chain(others.iter().filter_map(|id| find(id))).collect();
    for m in &list {
        let what = match m.kind.as_str() { "image" => "Pictures", "voice" => "Speech", _ => "Chat" };
        let mut line = format!("{what}: {}", m.name);
        if !m.there().is_empty() {
            out.push(format!("{line} · on {}", m.there()));
            continue;
        }
        if m.vram_gb > 0.0 {
            line.push_str(&format!(" · {:.1} GB VRAM", m.vram_gb));
        }
        match (m.offload, m.ram_gb) {
            (true, r) if r >= 0.5 => line.push_str(&format!(" + {r:.0} GB RAM")),
            (true, _) => line.push_str(" · the rest runs from RAM"),
            (false, r) if r >= 0.5 => line.push_str(&format!(" + {r:.0} GB RAM")),
            _ => {}
        }
        if gpu > 0.0 && m.vram_gb > gpu + 0.5 {
            line.push_str(&format!(" · more than the card's {gpu:.0} GB"));
            kind = "no";
        }
        if let Some(short) = short_of_ram(m, ram) {
            line.push_str(&format!(" · {short}"));
            if kind == "ok" {
                kind = "ram";
            }
        }
        out.push(line);
    }
    let Some(chat) = chat else { return (kind, out) };
    for m in list.iter().filter(|m| m.id != chat.id) {
        if !m.there().is_empty() {
            continue; // (the card here has no part in it)
        }
        // as if only the chat's model were loaded
        let now: Vec<ModelInfo> = models.iter().map(|x| ModelInfo { loaded: x.id == chat.id, policy: "auto".into(), ..x.clone() }).collect();
        let doing = if m.kind == "image" { "draws" } else { "speaks" };
        if must_go(&now, &m.id, &[], gpu).contains(&chat.id) {
            if kind == "ok" {
                kind = "swap";
            }
            out.push(format!("{} unloads while {} {doing}, then comes back", chat.name, m.name));
        } else if kind != "no" {
            let sum = chat.vram_gb + m.vram_gb;
            out.push(format!("{} stays loaded while {} {doing}{}", chat.name, m.name, if gpu > 0.0 { format!(" ({sum:.1} of {gpu:.0} GB)") } else { String::new() }));
        }
    }
    (kind, out)
}

/// What a model needs, for the Pictures and Speech pages: its name, its share of the memory, and in a few words whether
/// it fits now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Need {
    pub model: String,
    pub vram: String,
    pub ram: String,
    /// "ok", "swap" (others go first), "ram" (short of it) or "no" (more than the card has)
    pub kind: &'static str,
    pub fit: String,
}

pub fn page_need(models: &[ModelInfo], id: &str, fresh: &[String], gpu: f64, ram: Option<f64>) -> Option<Need> {
    let m = models.iter().find(|m| m.id == id)?;
    let share = if gpu > 0.0 { format!(" ({:.0}%)", m.vram_gb / gpu * 100.0) } else { String::new() };
    let mut n = Need { model: m.name.clone(), ..Need::default() };
    if !m.on.is_empty() && m.kind != "text" {
        (n.kind, n.fit) = ("ok", format!("Runs on {}", m.on));
        return Some(n);
    }
    if m.vram_gb > 0.0 {
        n.vram = format!("{:.1} GB{share}", m.vram_gb);
    }
    if m.ram_gb >= 0.5 {
        n.ram = format!("{:.0} GB", m.ram_gb);
    }
    let name = |id: &String| models.iter().find(|m| m.id == *id).map(|m| m.name.clone()).unwrap_or_else(|| id.clone());
    let go: Vec<String> = must_go(models, id, fresh, gpu).iter().map(name).collect();
    (n.kind, n.fit) = if m.loaded {
        ("ok", "Loaded".into())
    } else if !m.there().is_empty() {
        ("ok", format!("{} makes it\nNothing unloads here", m.there()))
    } else if gpu > 0.0 && m.vram_gb > gpu + 0.5 {
        ("no", "Too big for this graphics card".into())
    } else if let Some(room) = ram.filter(|r| m.ram_gb > r + 1.0) {
        ("ram", format!("Low on RAM ({room:.0} GB free)\nMay be slow or not load"))
    } else if go.is_empty() {
        ("ok", "Fits".into())
    } else {
        ("swap", format!("Needs swap\nUnloads {}", go.join(" and ")))
    };
    Some(n)
}

/// On a worker thread: unload our own models that are in the way of `want`. Returns every model in the way (the
/// gateway unloads the rest).
pub fn make_room(r: &Room, want: &str, part: &str, cancel: &dyn Fn() -> bool, say: &dyn Fn(&str)) -> Cleared {
    let Some(models) = server::gateway_models(r.port) else { return Cleared::default() };
    let go = must_go(&models, want, &r.fresh, r.gpu);
    let w = models.iter().find(|m| m.id == want || Some(m.id.as_str()) == want.split(':').next());
    if let Some(w) = w.filter(|w| w.kind != "text") {
        // (one that only the other PC has never needs room here, also when that PC can't take it now: then the tray says why)
        let only_there = !w.on.is_empty();
        let on = if only_there || !go.is_empty() { server::gateway_sends_to(r.port, want, &w.kind, part) } else { None };
        if let Some(on) = on.or(only_there.then(String::new)) {
            #[cfg(any(debug_assertions, feature = "trace"))]
            crate::trace_line(format!("[swap] {want} runs elsewhere ({on}): nothing unloads"));
            return Cleared { gone: Vec::new(), on };
        }
    }
    for id in go.iter().filter(|id| r.mine.contains(id)) {
        // our own request on it has just ended: give the gateway a moment to notice. Busy after that means
        // another app is using it, and it keeps its turn.
        let until = Instant::now() + Duration::from_secs(4);
        while server::gateway_busy(r.port, id) == Some(true) && Instant::now() < until && !cancel() {
            std::thread::sleep(Duration::from_millis(250));
        }
        if cancel() {
            break;
        }
        if server::gateway_busy(r.port, id) == Some(false) {
            say(&format!("Unloading {} to make room…", id.trim_start_matches(server::LLAMA_PREFIX)));
            let _r = server::gateway_unload(r.port, id);
            #[cfg(any(debug_assertions, feature = "trace"))]
            crate::trace_line(format!("[swap] unloaded {id} for {want}: {}", matches!(_r, server::Unload::Done | server::Unload::NotLoaded)));
        }
    }
    Cleared { gone: go, on: String::new() }
}

/// What came of making room: the models in the way (gone, if they were ours), and the other PC that does it instead
/// ("": it's done here).
#[derive(Default)]
pub struct Cleared {
    pub gone: Vec<String>,
    pub on: String,
}

impl Cleared {
    /// " on Laptop", for saying where it's made.
    pub fn place(&self) -> String {
        if self.on.is_empty() { String::new() } else { format!(" on {}", self.on) }
    }
}

/// Is everything in the way ours? (Bringing our model back is a convenience, not worth another app's model.)
fn only_ours(go: &[String], mine: &[String]) -> bool {
    go.iter().all(|id| mine.contains(id))
}

pub fn room(a: &App) -> Option<Room> {
    let port = a.gateway?;
    let mut fresh: Vec<String> = a.last_media.iter().filter(|(_, t)| t.elapsed() < FRESH).map(|(id, _)| id.clone()).collect();
    if chat_model_loaded(a) {
        fresh.push(a.endpoint.preset.clone());
    }
    Some(Room { port, mine: a.used.iter().map(|u| u.0.clone()).collect(), fresh, gpu: a.gpu_gb })
}

/// (the health reading is a few seconds old too: a model that has just answered is loaded)
pub fn chat_model_loaded(a: &App) -> bool {
    a.displaced.is_none() && (a.health.as_ref().is_some_and(|h| h.up && h.loaded) || a.last_reply.as_ref().is_some_and(|(id, t)| *id == a.endpoint.preset && t.elapsed() < FRESH))
}

/// The chat's model went to make room for something the user asked for: it comes back after.
pub fn gone(a: &mut App, ids: &[String]) {
    // (`ids` holds only models that were loaded, by the gateway's list or because we had just used them)
    if a.displaced.is_none() && ids.contains(&a.endpoint.preset) {
        a.displaced = Some(a.endpoint.preset.clone());
        a.last_reply = None;
        if let Some(h) = a.health.as_mut() {
            h.loaded = false;
        }
    }
}

/// A picture or speech is done: bring the chat's model back soon, unless this chat only makes pictures or speech.
pub fn settle(a: &mut App) {
    if a.displaced.is_none() || a.session.compose != Compose::Chat || a.closing {
        return;
    }
    a.back.start(slint::TimerMode::SingleShot, BACK_AFTER, crate::seats::seated(|| app(bring_back)));
}

/// Nothing to bring back anymore (a message loads the model itself, or the chat is gone).
pub fn forget(a: &mut App) {
    a.back.stop();
    a.displaced = None;
}

fn bring_back(a: &mut App) {
    if crate::busy(a) || a.reading.is_some() {
        settle(a);
        return;
    }
    let Some(id) = a.displaced.clone() else { return };
    // the chat may have switched models meanwhile
    let (Some(room), true) = (room(a), id == a.endpoint.preset && a.session.compose == Compose::Chat && !a.closing) else {
        a.displaced = None;
        return;
    };
    let srv = a.current.get();
    a.displaced = None;
    a.coming_back = true;
    a.ui.global::<Bridge>().set_status_text(format!("Loading {} again…", crate::choices::the_model(a)).into());
    crate::seats::spawn(move || {
        // another app may have taken the GPU meanwhile: then it keeps it, and the next message loads our model
        let free = server::gateway_models(room.port).is_some_and(|l| only_ours(&must_go(&l, &id, &room.fresh, room.gpu), &room.mine));
        if free {
            make_room(&room, &id, "", &|| false, &|_| {});
        }
        let ok = free && server::gateway_load(room.port, &id);
        // Strata loads its model with the first request unless told to
        if ok && srv.kind == Kind::Strata {
            server::load_strata(srv.port);
        }
        #[cfg(any(debug_assertions, feature = "trace"))]
        crate::trace_line(format!("[swap] brought {id} back: {ok}"));
        later(|a| {
            a.coming_back = false;
            a.watch.poke();
        });
    });
}

/// [`make_room`]'s `cancel` for a flag.
pub fn flag(c: &AtomicBool) -> impl Fn() -> bool + '_ {
    || c.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: &str, kind: &str, vram: f64, large: bool, loaded: bool) -> ModelInfo {
        ModelInfo { id: id.into(), name: id.into(), kind: kind.into(), loaded, current: false, large, vram_gb: vram, ram_gb: 0.0, offload: false, takes_images: false, policy: "auto".into(), on: String::new(), also_on: String::new() }
    }

    #[test]
    fn the_other_pc_leaves_the_card_here_alone() {
        let mut l = vec![m("big", "text", 11.0, true, true), m("breeze", "voice", 4.5, false, false), m("comfyui", "image", 8.0, true, false)];
        assert_eq!((must_go(&l, "breeze", &[], 11.0), must_go(&l, "comfyui", &[], 11.0)), (vec!["big".to_string()], vec!["big".to_string()]));
        // only there: nothing goes, and it takes no room here when it's loaded there
        l[1].on = "Laptop".into();
        assert!(must_go(&l, "breeze", &[], 11.0).is_empty());
        assert_eq!(page_need(&l, "breeze", &[], 11.0, None).unwrap().fit, "Runs on Laptop");
        l[1].loaded = true;
        assert_eq!(must_go(&l, "comfyui", &[], 11.0), ["big"]);
        // on both: the tray is asked first; the page and the agent's editor go by what it lists
        l[2].also_on = "Laptop".into();
        let n = page_need(&l, "comfyui", &[], 11.0, None).unwrap();
        assert!(n.kind == "ok" && n.fit.starts_with("Laptop makes it"));
        let (kind, lines) = fit(&l, "big", &["comfyui", "breeze"], 11.0, None);
        assert!(kind == "ok" && lines.iter().any(|x| x == "Pictures: comfyui · on Laptop") && !lines.iter().any(|x| x.contains("unloads")), "{lines:?}");
        assert_eq!(Cleared { on: "Laptop".into(), gone: vec![] }.place(), " on Laptop");
    }

    #[test]
    fn what_an_agent_takes() {
        let mut l = vec![m("bolt", "text", 5.3, false, false), m("breeze", "voice", 4.5, false, false), m("comfyui", "image", 8.0, true, false), m("big", "text", 11.0, true, false)];
        l[3].offload = true;
        l[3].ram_gb = 16.0;
        let (k, t) = fit(&l, "bolt", &["breeze"], 11.0, None);
        assert_eq!((k, t), ("ok", vec!["Chat: bolt · 5.3 GB VRAM".to_string(), "Speech: breeze · 4.5 GB VRAM".into(), "bolt stays loaded while breeze speaks (9.8 of 11 GB)".into()]));
        let (k, t) = fit(&l, "bolt", &["comfyui", "breeze"], 11.0, None);
        assert_eq!((k, t[3].as_str()), ("swap", "bolt unloads while comfyui draws, then comes back"));
        let (k, t) = fit(&l, "big", &["breeze", ""], 11.0, None);
        assert_eq!((k, t[0].as_str()), ("swap", "Chat: big · 11.0 GB VRAM + 16 GB RAM"));
        assert_eq!(fit(&l, "big", &[], 6.0, None).0, "no");
        // more RAM than there is just now, unless what holds it goes
        let (k, t) = fit(&l, "big", &[], 11.0, Some(9.0));
        assert_eq!((k, t[0].ends_with("low on RAM (9 GB free)")), ("ram", true));
        assert_eq!(fit(&l, "big", &[], 11.0, Some(15.5)).0, "ok");
        assert_eq!((ram_room(&l, None), ram_room(&l, Some(9.0))), (None, Some(9.0)));
        l[3].loaded = true;
        assert_eq!(ram_room(&l, Some(9.0)), Some(25.0));
        l[3].loaded = false;
        let n = page_need(&l, "big", &[], 11.0, Some(9.0)).unwrap();
        assert_eq!((n.kind, n.vram.as_str(), n.ram.as_str()), ("ram", "11.0 GB (100%)", "16 GB"));
        assert_eq!(page_need(&l, "big", &[], 6.0, None).unwrap().kind, "no");
        // no model picked: the tray's current one
        l[0].current = true;
        assert!(fit(&l, "", &["breeze"], 11.0, None).1[0].contains("bolt"));
        assert_eq!(fit(&[], "", &[], 11.0, None), ("ok", vec![]));
        // the pages' card
        let n = page_need(&l, "comfyui", &[], 11.0, None).unwrap();
        assert_eq!((n.kind, n.fit.as_str(), n.vram.as_str(), n.ram.as_str()), ("ok", "Fits", "8.0 GB (73%)", ""));
        l[0].loaded = true;
        let n = page_need(&l, "comfyui", &[], 11.0, None).unwrap();
        assert_eq!((n.kind, n.fit.as_str()), ("swap", "Needs swap\nUnloads bolt"));
        assert_eq!(page_need(&l, "bolt", &[], 0.0, None).unwrap().fit, "Loaded");
        assert_eq!(page_need(&l, "gone", &[], 11.0, None), None);
    }

    #[test]
    fn small_ones_stay_and_large_ones_go() {
        // a small chat model stays beside a small voice
        let mut l = vec![m("bolt", "text", 5.3, false, true), m("breeze", "voice", 4.5, false, false), m("comfyui", "image", 8.0, true, false), m("big", "text", 11.0, true, false)];
        assert!(must_go(&l, "breeze", &[], 11.0).is_empty());
        // the image model wants the whole GPU
        assert_eq!(must_go(&l, "comfyui", &[], 11.0), ["bolt"]);
        // on a smaller card the voice needs the chat model's room
        assert_eq!(must_go(&l, "breeze", &[], 8.0), ["bolt"]);
        // unknown card: leave it to the gateway
        assert!(must_go(&l, "breeze", &[], 0.0).is_empty());
        // a large chat model goes for a small voice
        l[0].loaded = false;
        l[3].loaded = true;
        assert_eq!(must_go(&l, "breeze", &[], 11.0), ["big"]);
        // unless it's kept loaded: then the gateway refuses, and nothing is unloaded in vain
        l[3].policy = "keep".into();
        assert!(must_go(&l, "breeze", &[], 11.0).is_empty());
        l[3].policy = "auto".into();
        // the list lags: what we just used counts as loaded
        l[3].loaded = false;
        assert_eq!(must_go(&l, "big", &["comfyui".into()], 11.0), ["comfyui"]);
        // loaded already, manual, unknown
        l[1].loaded = true;
        assert!(must_go(&l, "breeze", &["big".into()], 11.0).is_empty());
        l[2].policy = "manual".into();
        assert!(must_go(&l, "comfyui", &[], 11.0).is_empty() && must_go(&l, "nope", &[], 11.0).is_empty());
    }

    #[test]
    fn another_apps_model_keeps_the_gpu() {
        let l = vec![m("bolt", "text", 5.3, false, false), m("comfyui", "image", 8.0, true, true), m("other", "text", 11.0, true, false)];
        let mine = ["bolt".to_string(), "comfyui".to_string()];
        assert!(only_ours(&must_go(&l, "bolt", &[], 11.0), &mine));
        let l = vec![m("bolt", "text", 5.3, false, false), m("comfyui", "image", 8.0, true, false), m("other", "text", 11.0, true, true)];
        assert!(!only_ours(&must_go(&l, "bolt", &[], 11.0), &mine));
    }

    #[test]
    fn a_text_model_replaces_the_other_but_keeps_the_voice() {
        let l = vec![m("bolt", "text", 5.3, false, true), m("gemma", "text", 4.0, false, false), m("breeze", "voice", 4.5, false, true)];
        assert_eq!(must_go(&l, "gemma", &[], 11.0), ["bolt"]);
    }
}
