//! The chat's model and agent, and the settings behind them: the header's pickers, the model's own switches,
//! Settings › Models (options, profiles) and Settings › Agents (the editor). Everything here acts on [`App`].

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::agents::{self, Agent};
use crate::api::{Effort, Sampling};
use crate::secure::SecureText;
use crate::server::{self, Kind};
use crate::session::Mode;
use crate::vault::{Protection, Vault};
use crate::{App, Bridge, EdSwitch, ModelFolder, ModelPlace, PickItem, ProfileItem, SwitchItem, flash, refresh_status, save_current, sync_composer, sync_thinking};

fn s(x: &str) -> SharedString {
    x.into()
}

// ---- the chat's model ---------------------------------------------------------------------------------------

/// Some models have a mode of their own for spoken conversation.
const SPOKEN: &str = "conversational_mode";

/// The model id this chat asks for ("" = QwkTray's current one). Only honoured through the gateway.
pub fn want(a: &App) -> String {
    a.session.model.clone()
}

/// The chat's model when QwkTray no longer has it (removed or renamed there). The gateway would quietly answer
/// with its current model instead, so such a chat doesn't send until another model is picked.
pub fn missing_model(a: &App) -> Option<String> {
    let want = &a.session.model;
    if want.is_empty() || a.gateway.is_none() || a.models.is_empty() || a.models.iter().any(|m| &m.id == want) {
        return None;
    }
    Some(want.trim_start_matches(server::LLAMA_PREFIX).to_string())
}

/// The model's name as the tray shows it, for the header ("" while no model has been picked).
pub fn model_label(a: &App) -> String {
    if let Some(name) = missing_model(a) {
        return format!("{name} (missing)");
    }
    if a.gateway.is_some() {
        if let Some(m) = a.models.iter().find(|m| m.id == a.endpoint.preset) {
            return m.name.clone();
        }
        return a.endpoint.name.clone();
    }
    match &a.health {
        Some(h) if !h.model.is_empty() && a.endpoint.kind == Kind::Strata => h.model.clone(),
        _ => a.endpoint.name.clone(),
    }
}

/// The model's name for the middle of a sentence.
pub fn the_model(a: &App) -> String {
    Some(model_label(a)).filter(|n| !n.is_empty()).unwrap_or_else(|| "the model".into())
}

fn gb(x: f64) -> String {
    if x >= 10.0 { format!("{x:.0} GB") } else { format!("{x:.1} GB") }
}

/// "32K", "1M"
fn tokens(n: u64) -> String {
    let k = if n % 1000 == 0 { 1000 } else { 1024 };
    match (n + k / 2) / k {
        0 => n.to_string(),
        t if t >= 1000 && t % k == 0 => format!("{}M", t / k),
        t => format!("{t}K"),
    }
}

/// Ask the gateway how much context each model has, for the list. (Again whenever the list changes, as it does when a
/// model loads: the size may have been set anew in QwkTray.)
pub fn fetch_sizes(a: &mut App) {
    let Some(port) = a.gateway else { return };
    let ids: Vec<String> = a.models.iter().filter(|m| m.kind == "text").map(|m| m.id.clone()).collect();
    crate::seats::spawn(move || {
        let sizes: std::collections::HashMap<_, _> = ids.into_iter().filter_map(|id| server::gateway_details(port, &id).and_then(|d| Some((d.ctx.filter(|&c| c > 0)?, d.max_ctx))).map(|s| (id, s))).collect();
        crate::later(move |a| {
            // (an answer that didn't come takes nothing away)
            let before = a.sizes.clone();
            a.sizes.extend(sizes);
            if a.sizes != before {
                sync_models(a);
                sync_options(a);
            }
        });
    });
}

fn model_items(a: &App) -> Vec<PickItem> {
    let current = a.models.iter().find(|m| m.current).map(|m| m.name.clone()).unwrap_or_else(|| if a.gateway.is_some() { String::new() } else { a.endpoint.name.clone() });
    let mut out = vec![PickItem {
        id: s(""),
        name: s("QwkTray's current model"),
        note: if current.is_empty() { s("whichever the tray has chosen") } else { format!("now {current}").into() },
    }];
    for m in a.models.iter().filter(|m| m.kind == "text") {
        let mut note = Vec::new();
        if m.loaded {
            note.push("loaded".to_string());
        }
        if let Some((ctx, _)) = a.sizes.get(&m.id) {
            note.push(format!("{} context", tokens(*ctx)));
        }
        if m.vram_gb > 0.0 {
            note.push(gb(m.vram_gb));
        }
        if m.large && !m.loaded {
            note.push("unloads others".into());
        }
        if m.policy == "manual" && !m.loaded {
            note.push("manual: load it from QwkTray".into());
        }
        out.push(PickItem { id: m.id.as_str().into(), name: m.name.as_str().into(), note: note.join(" · ").into() });
    }
    if let Some(name) = missing_model(a) {
        out.push(PickItem { id: a.session.model.as_str().into(), name: name.into(), note: s("no longer in QwkTray · pick another model") });
    }
    out
}

/// The menu's three parts: pinned models, folders (name, models) and the rest. A pinned model isn't in its folder
/// too; the chat's own model is always somewhere, and a folder keeps ids of models that aren't there now.
fn arrange(items: &[PickItem], pinned: &[String], folders: &[(String, Vec<String>)]) -> (Vec<PickItem>, Vec<(String, Vec<PickItem>)>, Vec<PickItem>) {
    let find = |id: &String| items.iter().find(|m| !id.is_empty() && m.id.as_str() == id).cloned();
    let top: Vec<PickItem> = pinned.iter().filter_map(find).collect();
    let folders: Vec<(String, Vec<PickItem>)> = folders.iter().map(|(n, ids)| (n.clone(), ids.iter().filter(|id| !pinned.contains(id)).filter_map(find).collect())).collect();
    let rest = items.iter().filter(|m| !top.iter().any(|p| p.id == m.id) && !folders.iter().any(|(_, l)| l.iter().any(|p| p.id == m.id))).cloned().collect();
    (top, folders, rest)
}

fn sync_menu(a: &App, items: &[PickItem]) {
    let b = a.ui.global::<Bridge>();
    let s = &a.settings;
    let (top, folders, rest) = arrange(items, &s.pinned, &s.model_folders);
    let list = |v: Vec<PickItem>| ModelRc::new(VecModel::from(v));
    b.set_model_pinned(list(top));
    b.set_model_rest(list(rest));
    let names = std::iter::once(PickItem { id: "".into(), name: "No folder".into(), note: "".into() });
    b.set_model_folder_items(list(names.chain(s.model_folders.iter().map(|(n, _)| PickItem { id: n.as_str().into(), name: n.as_str().into(), note: "".into() })).collect()));
    let current = a.session.model.as_str();
    b.set_model_folders(ModelRc::new(VecModel::from(
        folders.into_iter().map(|(n, l)| ModelFolder { name: n.into(), current: l.iter().any(|m| m.id.as_str() == current), items: list(l) }).collect::<Vec<_>>(),
    )));
    b.set_model_places(ModelRc::new(VecModel::from(
        items
            .iter()
            .filter(|m| !m.id.is_empty())
            .map(|m| ModelPlace {
                id: m.id.clone(),
                name: m.name.clone(),
                pinned: s.pinned.iter().any(|p| p == m.id.as_str()),
                folder: s.model_folders.iter().find(|(_, l)| l.iter().any(|p| p == m.id.as_str())).map(|(n, _)| n.as_str()).unwrap_or("").into(),
            })
            .collect::<Vec<_>>(),
    )));
}

fn menu_changed(a: &mut App) {
    let _ = a.settings.save();
    sync_menu(a, &model_items(a));
}

pub fn pin_model(a: &mut App, id: &str) {
    let p = &mut a.settings.pinned;
    match p.iter().position(|x| x == id) {
        Some(i) => drop(p.remove(i)),
        None => p.push(id.to_string()),
    }
    menu_changed(a);
}

/// Put a model in a folder ("" takes it out).
pub fn place_model(a: &mut App, id: &str, folder: &str) {
    for (n, l) in a.settings.model_folders.iter_mut() {
        l.retain(|x| x != id);
        if n == folder {
            l.push(id.to_string());
        }
    }
    menu_changed(a);
}

fn folder_name(a: &App, name: &str) -> Option<String> {
    let name: String = name.trim().chars().take(40).collect();
    (!name.is_empty() && !a.settings.model_folders.iter().any(|(n, _)| *n == name)).then_some(name)
}

pub fn add_model_folder(a: &mut App, name: &str) {
    if let Some(name) = folder_name(a, name) {
        a.settings.model_folders.push((name, Vec::new()));
        menu_changed(a);
    }
}

pub fn rename_model_folder(a: &mut App, old: &str, name: &str) {
    if let Some(name) = folder_name(a, name) {
        if let Some(f) = a.settings.model_folders.iter_mut().find(|(n, _)| n == old) {
            f.0 = name;
        }
    }
    menu_changed(a);
}

pub fn drop_model_folder(a: &mut App, name: &str) {
    a.settings.model_folders.retain(|(n, _)| n != name);
    menu_changed(a);
}

/// The header's model picker and the model's own switches.
pub fn sync_models(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    let items = model_items(a);
    sync_menu(a, &items);
    b.set_model_items(ModelRc::new(VecModel::from(items)));
    b.set_model_id(a.session.model.as_str().into());
    b.set_can_switch_models(a.gateway.is_some());
    let now = if a.endpoint.name.is_empty() { String::new() } else { format!(" ({})", a.endpoint.name) };
    b.set_models_note(
        match a.gateway {
            Some(_) => "Each chat picks its model.\nQwkTray loads it, and unloads others when there isn't room.".to_string(),
            None if !a.settings.use_gateway => format!("Gateway off in Settings: using QwkTray's current model{now}."),
            None => format!("Using QwkTray's current model{now}.\nTo switch here, turn on the gateway in QwkTray's settings (newer versions have it)."),
        }
        .into(),
    );
    b.set_default_model(a.settings.default_model.as_str().into());
    let switches = agent_switches(a);
    let on: Vec<String> = switches.iter().filter(|s| s.on).map(|s| s.label.to_string()).collect();
    b.set_switch_summary(on.join(", ").into());
    b.set_chat_switches(ModelRc::new(VecModel::from(switches)));
    b.set_model(model_label(a).into());
    fetch_details(a, &a.endpoint.preset.clone());
    a.remote_dirty = true;
}

/// A model's switches with their values (only llama.cpp models take them).
fn chat_switches(a: &App, id: &str) -> Vec<SwitchItem> {
    let (kind, name) = match a.models.iter().find(|m| m.id == id) {
        Some(m) => (m.kind_of(), m.name.clone()),
        None if id == a.endpoint.preset => (a.endpoint.kind, a.endpoint.name.clone()),
        None => (if id.starts_with(server::LLAMA_PREFIX) { Kind::LlamaCpp } else { Kind::Strata }, id.trim_start_matches(server::LLAMA_PREFIX).to_string()),
    };
    if kind != Kind::LlamaCpp {
        return Vec::new();
    }
    let found = a.details.get(id).and_then(|d| d.as_ref()).map(|d| d.flags.clone()).unwrap_or_default();
    let opts = a.settings.models.get(id);
    crate::profiles::switches_for(&a.profiles, &a.settings.profiles_off, id, &name, &found)
        .into_iter()
        .map(|sw| {
            let on = opts.and_then(|o| o.switches.get(&sw.key).copied()).unwrap_or(sw.default);
            SwitchItem { key: sw.key.into(), label: sw.label.into(), help: sw.help.into(), on }
        })
        .collect()
}

/// The same, as this chat has them: its agent may set some itself.
fn agent_switches(a: &App) -> Vec<SwitchItem> {
    let id = &a.endpoint.preset;
    let agent = a.agents.for_chat(&a.session.agent);
    let mut list = chat_switches(a, id);
    for sw in list.iter_mut() {
        if a.session.talk && sw.key == SPOKEN && !sw.on {
            sw.on = true;
            sw.help = format!("{} (on with Talk)", sw.help).into();
        }
        if let Some(on) = agent.switch(id, &sw.key) {
            sw.on = on;
            sw.help = format!("{} (set by the agent {})", sw.help, agent.name).into();
        }
    }
    list
}

/// Ask the gateway once what it knows of a model (its template switches, context, pictures).
pub fn fetch_details(a: &mut App, id: &str) {
    let Some(port) = a.gateway else { return };
    if id.is_empty() || a.details.contains_key(id) {
        return;
    }
    a.details.insert(id.to_string(), None);
    let id = id.to_string();
    crate::seats::spawn(move || {
        let d = server::gateway_details(port, &id);
        crate::later(move |a| {
            if d.is_some() {
                a.details.insert(id, d);
                sync_models(a);
                sync_options(a);
                sync_editor(a);
                sync_composer(a);
            }
        });
    });
}

/// Switch this chat to a model (through the gateway; it loads with the next message).
pub fn pick_model(a: &mut App, id: &str) {
    if crate::busy(a) {
        flash(a, "Wait for the reply to finish (or stop it) first");
        return;
    }
    if a.gateway.is_none() && !id.is_empty() {
        flash(a, "Switching models needs QwkTray's gateway");
        return;
    }
    a.session.model = id.to_string();
    point_at_model(a);
    if a.mode == Mode::Saved {
        save_current(a);
    }
}

/// Follow the chat's model now (the watcher keeps it up to date after).
pub fn point_at_model(a: &mut App) {
    let want = want(a);
    *a.watch.want.lock().unwrap() = want.clone();
    if a.gateway.is_some() {
        let ep = server::discover_for(&want);
        a.current.set(ep.server());
        let kind_changed = ep.kind != a.endpoint.kind;
        let model_changed = ep.preset != a.endpoint.preset;
        a.endpoint = ep;
        if model_changed {
            a.health = None;
            a.ctx_exact = None;
        }
        if kind_changed {
            sync_thinking(a);
        }
    }
    a.watch.poke();
    sync_models(a);
    sync_composer(a);
    refresh_status(a);
}

/// A model switch from the header menu: saved for every chat with that model, or with the chat's agent when that
/// one sets the switch itself.
pub fn set_chat_switch(a: &mut App, key: &str, on: bool) {
    let id = a.endpoint.preset.clone();
    let mut agent = a.agents.for_chat(&a.session.agent).clone();
    if agent.switch(&id, key).is_some() {
        agent.switches.insert(key.to_string(), on);
        let text = format!("Changed for the agent {}", agent.name);
        let folder = agent.folder;
        a.agents.put(agent);
        match store_agents(a).and_then(|_| store_folder(a, folder)) {
            Ok(()) => flash(a, &text),
            Err(e) => flash(a, &format!("Couldn't save the agents ({e})")),
        }
        sync_models(a);
        return;
    }
    set_switch(a, &id, key, on);
}

fn set_switch(a: &mut App, id: &str, key: &str, on: bool) {
    let default = crate::profiles::switches_for(&a.profiles, &a.settings.profiles_off, id, id, &a.details.get(id).and_then(|d| d.as_ref()).map(|d| d.flags.clone()).unwrap_or_default())
        .into_iter()
        .find(|s| s.key == key)
        .map(|s| s.default)
        .unwrap_or(false);
    let o = a.settings.models.entry(id.to_string()).or_default();
    if on == default {
        o.switches.remove(key);
    } else {
        o.switches.insert(key.to_string(), on);
    }
    let _ = a.settings.save();
    sync_models(a);
    sync_options(a);
}

/// What a request adds for this chat: sampling (the agent's, then the model's), the model's switches that differ
/// from their defaults, and the instructions (the agent's, or Default's).
pub fn request_extras(a: &App) -> (Sampling, Vec<(String, bool)>, SecureText) {
    let agent = a.agents.for_chat(&a.session.agent);
    let id = &a.endpoint.preset;
    let opts = a.settings.models.get(id);
    let sampling = agent.sampling.over(opts.map(|o| o.sampling).unwrap_or_default());
    let mut switches = Vec::new();
    if a.endpoint.kind == Kind::LlamaCpp {
        let found = a.details.get(id).and_then(|d| d.as_ref()).map(|d| d.flags.clone()).unwrap_or_default();
        for sw in crate::profiles::switches_for(&a.profiles, &a.settings.profiles_off, id, &a.endpoint.name, &found) {
            let talk = (a.session.talk && sw.key == SPOKEN).then_some(true);
            let on = agent.switch(id, &sw.key).or(talk).or_else(|| opts.and_then(|o| o.switches.get(&sw.key).copied())).unwrap_or(sw.default);
            if on != sw.default {
                switches.push((sw.key, on));
            }
        }
    }
    (sampling, switches, agent.instructions.clone())
}

/// Everything a conversation outside the window needs, for `agent` on `model` (None: the gateway doesn't have it).
pub fn ask_for(a: &App, agent: &Agent, model: &str) -> Option<crate::worker::Ask> {
    let port = a.gateway?;
    let info = a.models.iter().find(|m| m.id == model && m.kind == "text")?;
    let kind = info.kind_of();
    let opts = a.settings.models.get(model);
    let mut switches = Vec::new();
    if kind == Kind::LlamaCpp {
        let found = a.details.get(model).and_then(|d| d.as_ref()).map(|d| d.flags.clone()).unwrap_or_default();
        for sw in crate::profiles::switches_for(&a.profiles, &a.settings.profiles_off, model, &info.name, &found) {
            let on = agent.switch(model, &sw.key).or_else(|| opts.and_then(|o| o.switches.get(&sw.key).copied())).unwrap_or(sw.default);
            if on != sw.default {
                switches.push((sw.key, on));
            }
        }
    }
    let effort = agent.effort.filter(|e| e.supported(kind.dialect())).unwrap_or_default();
    Some(crate::worker::Ask {
        port,
        model: model.to_string(),
        name: info.name.clone(),
        dialect: kind.dialect(),
        instructions: agent.instructions.clone(),
        sampling: agent.sampling.over(opts.map(|o| o.sampling).unwrap_or_default()),
        switches,
        thinking: crate::api::Thinking { effort, budget_tokens: None },
        offer: Default::default(),
        web: None,
    })
}

/// Does the chat's model read pictures? None: not known (the model isn't running and the gateway didn't say).
pub fn reads_pictures(a: &App) -> Option<bool> {
    match &a.health {
        // Strata says so loaded or not; llama-server only while it runs
        Some(h) if h.up && (h.loaded || a.endpoint.kind == Kind::Strata) => Some(h.images),
        _ if a.gateway.is_some() => a.details.get(&a.endpoint.preset).and_then(|d| d.as_ref()).and_then(|d| d.vision),
        Some(h) => Some(h.images),
        None => None,
    }
}

/// Does the chat's model listen to sound? None: not known.
pub fn hears(a: &App) -> Option<bool> {
    if a.endpoint.kind == Kind::Strata {
        return Some(false);
    }
    match &a.health {
        Some(h) if h.up && h.loaded => Some(h.sound),
        _ if a.gateway.is_some() => {
            let d = a.details.get(&a.endpoint.preset).and_then(|d| d.as_ref())?;
            // (one without a projector file can't; an older tray doesn't say more than that)
            d.audio.or(if d.vision == Some(false) { Some(false) } else { None })
        }
        Some(h) => Some(h.sound),
        None => None,
    }
}

// ---- agents ---------------------------------------------------------------------------------------------------

fn agent_note(a: &App, ag: &Agent) -> String {
    let mut parts = Vec::new();
    if ag.sub {
        parts.push("subagent".to_string());
    }
    if ag.is_default() {
        parts.push(if ag.instructions.is_empty() { "no instructions".to_string() } else { "every chat without an agent".to_string() });
    } else if !ag.model.is_empty() {
        parts.push(a.models.iter().find(|m| m.id == ag.model).map(|m| m.name.clone()).unwrap_or_else(|| ag.model.trim_start_matches(server::LLAMA_PREFIX).to_string()));
    }
    if let Some(e) = ag.effort {
        parts.push(format!("thinking {}", e.label()));
    }
    let found = |id: &str| a.models.iter().find(|m| m.id == id).map(|m| m.name.clone()).unwrap_or_else(|| id.to_string());
    if !ag.image_model.is_empty() {
        parts.push(format!("pictures {}", found(&ag.image_model)));
    }
    if !ag.voice_model.is_empty() {
        parts.push(format!("voice {}", found(&ag.voice_model)));
    }
    let on: Vec<String> = ag.switches.iter().filter(|(_, on)| **on).map(|(k, _)| crate::profiles::humanize(k).to_lowercase()).collect();
    if !on.is_empty() {
        parts.push(on.join(", "));
    }
    if ag.vault {
        parts.push("in the vault".into());
    }
    if ag.folder != 0 {
        parts.push(format!("only in “{}”", a.vault.as_ref().and_then(|v| v.folder(ag.folder)).map(|f| f.name.as_str()).unwrap_or("a folder")));
    }
    parts.join(" · ")
}

pub fn sync_agents(a: &mut App) {
    let item = |ag: &Agent| PickItem { id: ag.id.as_str().into(), name: ag.name.as_str().into(), note: agent_note(a, ag).into() };
    // the chat's picker has what this chat can use; Settings lists them all
    let items: Vec<PickItem> = a.agents.usable(a.session.folder).filter(|g| !g.sub).map(item).collect();
    let all: Vec<PickItem> = a.agents.list.iter().map(item).collect();
    let current = a.agents.for_chat(&a.session.agent);
    let b = a.ui.global::<Bridge>();
    b.set_agent_items(ModelRc::new(VecModel::from(items)));
    b.set_all_agents(ModelRc::new(VecModel::from(all)));
    b.set_agent_id(current.id.as_str().into());
    b.set_agent_name(current.name.as_str().into());
    b.set_vault_open(vault_usable(a));
    b.set_encrypted(vault_encrypts(a));
    b.set_agents_note(
        if !a.agents.vault_read && crate::vault::vault_dir().join("vault.json").is_file() {
            match a.mode {
                Mode::Temporary => "Agents encrypted with your saved chats aren't listed here. Use them from Saved chats.",
                Mode::Saved => "Agents encrypted with your saved chats show up once you unlock them.",
            }
        } else {
            ""
        }
        .into(),
    );
    a.remote_dirty = true;
    crate::sync_guests(a);
}

/// Can this window read and write the vault's agents? Saved chats: once unlocked. A temporary chat: when the vault
/// opens without a passphrase (it's opened just to read or write the agents, then closed again).
fn vault_usable(a: &App) -> bool {
    match a.mode {
        Mode::Saved => a.vault.is_some(),
        Mode::Temporary => matches!(Vault::protection_in(&crate::vault::vault_dir()), Some(Protection::Windows | Protection::None)),
    }
}

/// Are saved chats encrypted (so an agent kept with them is too)?
fn vault_encrypts(a: &App) -> bool {
    match &a.vault {
        Some(v) => v.protection.encrypts(),
        None => Vault::protection_in(&crate::vault::vault_dir()).is_some_and(|p| p.encrypts()),
    }
}

/// Run `f` with the vault: the open one (saved chats), or (temporary chat) one opened for this alone.
pub fn with_vault<T>(a: &App, f: impl FnOnce(&Vault) -> T) -> Option<T> {
    if let Some(v) = &a.vault {
        return Some(f(v));
    }
    if a.mode == Mode::Temporary && vault_usable(a) {
        return Vault::visit(&crate::vault::vault_dir(), f).ok();
    }
    None
}

/// Read the vault's agents (after unlocking; a temporary chat at start).
pub fn load_vault_agents(a: &mut App) {
    match with_vault(a, |v| v.load_agents()) {
        Some(Ok(json)) => a.agents.add_vault(json.as_ref().map(|j| j.as_bytes())),
        Some(Err(e)) => crate::banner(a, "error", &format!("The agents kept in the vault couldn't be read ({e}).")),
        None => {}
    }
    crate::voices::load_sealed(a, 0);
    load_all_folders(a);
    sync_agents(a);
}

/// Read the agents of a folder (it was just unlocked, or it isn't locked at all).
pub fn load_folder_agents(a: &mut App, folder: u64) {
    let r = a.vault.as_ref().map(|v| v.load_folder_agents(folder));
    match r {
        Some(Ok(json)) => a.agents.add_folder(folder, json.as_ref().map(|j| j.as_bytes())),
        Some(Err(e)) => crate::banner(a, "error", &format!("That folder's agents couldn't be read ({e}).")),
        None => {}
    }
    crate::voices::load_sealed(a, folder);
}

/// Every folder's that is open.
fn load_all_folders(a: &mut App) {
    let ids: Vec<u64> = a.vault.as_ref().map(|v| v.folders().iter().map(|f| f.id).filter(|f| v.folder_open(*f)).collect()).unwrap_or_default();
    for f in ids {
        load_folder_agents(a, f);
    }
}

/// The vault was locked: its agents and the folders' are forgotten.
pub fn forget_locked(a: &mut App) {
    cancel_agent(a);
    a.agents.list.retain(|g| !g.vault && g.folder == 0);
    a.agents.vault_read = false;
    if a.agents.get(agents::DEFAULT_ID).is_none() {
        a.agents = agents::Agents::load_plain();
    }
    crate::voices::forget_sealed(a);
    sync_agents(a);
}

/// Folder › Agents: the ones it has, or a new one in it.
pub fn folder_agents(a: &mut App, id: &str) {
    let f = crate::parse_id(id).map(|c| c.0).unwrap_or(0);
    let Some(v) = &a.vault else { return };
    if !v.folder_open(f) {
        flash(a, "That folder is locked: click it to unlock it first");
        return;
    }
    let first = a.agents.list.iter().find(|g| g.folder == f).map(|g| g.id.clone());
    let b = a.ui.global::<Bridge>();
    b.set_settings_tab(s("agents"));
    b.set_settings_open(true);
    match first {
        // (they're marked in the list)
        Some(_) => close_editor(a),
        None => {
            edit_agent(a, "new");
            a.ui.global::<Bridge>().set_ed_place(id.into());
            a.ed_before = editor_text(a);
        }
    }
}

/// Keep a folder's agents where the folder keeps things.
pub fn store_folder(a: &App, folder: u64) -> Result<(), String> {
    match &a.vault {
        Some(v) if folder != 0 && v.folder(folder).is_some() => v.save_folder_agents(folder, a.agents.folder_json(folder)).map_err(|e| e.to_string()).inspect(|_| crate::seats::tell(crate::shared_changed)),
        _ => Ok(()),
    }
}

/// The places an agent can be kept in: the plain file, the vault when it's encrypted, and the open folders.
pub fn places(a: &App) -> Vec<PickItem> {
    let mut out = vec![PickItem { id: s(""), name: s("All chats"), note: s("a plain file on this PC") }];
    if vault_encrypts(a) && vault_usable(a) {
        out.push(PickItem { id: s("vault"), name: s("All chats, encrypted"), note: s("with your saved chats") });
    }
    if let Some(v) = &a.vault {
        for f in v.folders().iter().filter(|f| v.folder_open(f.id)) {
            out.push(PickItem { id: format!("{:016x}", f.id).into(), name: format!("Only in “{}”", f.name).into(), note: if f.locked() { s("encrypted with the folder's password") } else { s("") } });
        }
    }
    out
}

pub fn store_agents(a: &App) -> Result<(), String> {
    write_agents(a).inspect(|_| crate::seats::tell(crate::shared_changed))
}

fn write_agents(a: &App) -> Result<(), String> {
    if !a.agents.vault_read {
        return a.agents.save_plain();
    }
    // An agent that moves is written where it goes before it's taken from where it was: into the vault, that's the
    // vault first; out of it, the plain file.
    let stored = with_vault(a, |v| {
        let before = v.load_agents().map_err(|e| e.to_string())?;
        let out = a.agents.leaves_vault(before.as_ref().map(|j| j.as_bytes()));
        if out {
            a.agents.save_plain()?;
        }
        v.save_agents(a.agents.vault_json()).map_err(|e| e.to_string())?;
        if out { Ok(()) } else { a.agents.save_plain() }
    });
    stored.unwrap_or_else(|| Err("the saved chats can't be opened right now; try again in a moment".into()))
}

pub fn pick_agent(a: &mut App, id: &str) {
    if crate::busy(a) {
        flash(a, "Wait for the reply to finish (or stop it) first");
        return;
    }
    let Some(ag) = a.agents.get(id).cloned() else { return };
    // a model the user picked themself stays; one that came with the agent before goes with it
    let before = a.agents.for_chat(&a.session.agent).model.clone();
    let picked = !a.session.model.is_empty() && a.session.model != a.settings.default_model && a.session.model != before;
    a.session.agent = if ag.is_default() { String::new() } else { ag.id.clone() };
    if let Some(e) = ag.effort {
        a.session.thinking.effort = e;
    }
    // (whether it knows of the voice is as the new agent says)
    a.session.knows_voice = None;
    sync_agents(a);
    let want = if picked { a.session.model.clone() } else if ag.model.is_empty() { a.settings.default_model.clone() } else { ag.model.clone() };
    if a.gateway.is_some() && want != a.session.model {
        a.session.model = want;
        point_at_model(a);
    } else if picked && !ag.model.is_empty() && ag.model != a.session.model {
        flash(a, "This chat keeps the model you picked");
    }
    sync_thinking(a);
    // (its switches, and the models for its pictures and speech)
    sync_models(a);
    crate::extensions::sync(a);
    if a.mode == Mode::Saved {
        save_current(a);
    }
}

fn num(x: Option<f64>) -> SharedString {
    x.map(|v| format!("{v}")).unwrap_or_default().into()
}

fn int(x: Option<u32>) -> SharedString {
    x.map(|v| v.to_string()).unwrap_or_default().into()
}

/// Open the editor on an agent.
pub fn edit_agent(a: &mut App, id: &str) {
    let ag = if id == "new" { Agent::new("") } else { a.agents.get(id).cloned().unwrap_or_else(|| Agent::new("")) };
    let b = a.ui.global::<Bridge>();
    b.set_ed_back(false);
    b.set_ed_from(s(""));
    show_agent(a, id, ag);
    sync_agents(a);
    a.ed_before = editor_text(a);
}

/// The editor, from the chat's agent menu. Changes to another agent that aren't saved yet come first.
pub fn agent_page(a: &mut App, id: &str) {
    let b = a.ui.global::<Bridge>();
    b.set_settings_tab(s("agents"));
    b.set_settings_open(true);
    let open = b.get_ed_id();
    if open.is_empty() || editor_text(a).as_str() == a.ed_before.as_str() {
        edit_agent(a, id);
    } else if open != id {
        b.set_ed_leaving(true);
    }
}

/// A new agent that starts as a copy of `from`: everything but its name, and kept in the same place (a copy of an
/// encrypted one is encrypted too, unless that's changed here).
pub fn copy_agent(a: &mut App, from: &str) {
    let b = a.ui.global::<Bridge>();
    if b.get_ed_id() != "new" {
        return;
    }
    let Some(src) = a.agents.get(from).cloned() else { return };
    // (a name typed already stays; one that came with another copy doesn't)
    let typed = b.get_ed_name().trim().to_string();
    let given = !b.get_ed_from().is_empty() && a.agents.get(&b.get_ed_from()).is_some_and(|x| typed == a.agents.free_name(&x.name));
    let name = if typed.is_empty() || given { a.agents.free_name(&src.name) } else { typed };
    let copy = Agent { id: Agent::new("").id, name, ..src };
    b.set_ed_from(from.into());
    show_agent(a, "new", copy);
}

/// Fill the editor.
fn show_agent(a: &mut App, id: &str, ag: Agent) {
    let b = a.ui.global::<Bridge>();
    b.set_ed_id(if id == "new" { s("new") } else { ag.id.as_str().into() });
    b.set_ed_default(ag.is_default());
    b.set_ed_name(ag.name.as_str().into());
    b.set_ed_instructions(ag.instructions.as_str().into());
    b.set_ed_sub(ag.sub);
    b.set_ed_about(ag.about.as_str().into());
    b.set_ed_model(ag.model.as_str().into());
    b.set_ed_thinking(ag.effort.map(|e| e.label()).unwrap_or("").into());
    b.set_ed_places(ModelRc::new(VecModel::from(if ag.is_default() { places(a).into_iter().filter(|p| p.id.is_empty() || p.id == "vault").collect() } else { places(a) })));
    b.set_ed_place(if ag.folder != 0 { format!("{:016x}", ag.folder).into() } else if ag.vault { s("vault") } else { s("") });
    b.set_ed_leaving(false);
    b.set_ed_temp(num(ag.sampling.temperature));
    b.set_ed_top_p(num(ag.sampling.top_p));
    b.set_ed_top_k(int(ag.sampling.top_k));
    b.set_ed_min_p(num(ag.sampling.min_p));
    b.set_ed_repeat(num(ag.sampling.repeat_penalty));
    b.set_ed_presence(num(ag.sampling.presence_penalty));
    b.set_ed_max_tokens(int(ag.sampling.max_tokens));
    b.set_ed_image_model(ag.image_model.as_str().into());
    b.set_ed_voice_model(ag.voice_model.as_str().into());
    b.set_ed_voice_name(ag.voice_name.as_str().into());
    b.set_ed_voice_style(ag.voice_style.as_str().into());
    b.set_ed_knows_voice(ag.knows_voice);
    b.set_ed_error(s(""));
    a.ed_switches = ag.switches;
    fetch_details(a, &ag.model);
    sync_editor(a);
}

/// Everything in the editor, to tell whether something was changed.
fn editor_text(a: &App) -> SecureText {
    let b = a.ui.global::<Bridge>();
    let mut t = SecureText::new();
    for x in [b.get_ed_name(), b.get_ed_about(), b.get_ed_instructions(), b.get_ed_model(), b.get_ed_thinking(), b.get_ed_image_model(), b.get_ed_voice_model(), b.get_ed_voice_name(), b.get_ed_voice_style(), b.get_ed_place(), b.get_ed_temp(), b.get_ed_top_p(), b.get_ed_top_k(), b.get_ed_min_p(), b.get_ed_repeat(), b.get_ed_presence(), b.get_ed_max_tokens()] {
        t.push_str(&x);
        t.push_str("\u{1}");
    }
    t.push_str(&format!("{:?}{}{}", a.ed_switches, b.get_ed_sub(), b.get_ed_knows_voice()));
    t
}

/// Back: straight away, or after asking what to do with changes.
pub fn leave_agent(a: &mut App) {
    if editor_text(a).as_str() == a.ed_before.as_str() {
        close_editor(a);
    } else {
        a.ui.global::<Bridge>().set_ed_leaving(true);
    }
}

/// The model picked in the editor.
pub fn set_ed_model(a: &mut App, id: &str) {
    a.ui.global::<Bridge>().set_ed_model(id.into());
    fetch_details(a, id);
    sync_editor(a);
}

/// A switch in the editor: "On", "Off", or anything else for "as the model's options say".
pub fn set_ed_switch(a: &mut App, key: &str, value: &str) {
    match value {
        "On" => a.ed_switches.insert(key.to_string(), true),
        "Off" => a.ed_switches.insert(key.to_string(), false),
        _ => a.ed_switches.remove(key),
    };
    sync_editor(a);
}

/// What the editor shows for the models picked in it: the chat model's own switches and thinking levels, the image
/// and voice models there are, and what they take together.
pub fn sync_editor(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    if b.get_ed_id().is_empty() {
        return;
    }
    let model = b.get_ed_model().to_string();
    let switches: Vec<EdSwitch> = if model.is_empty() {
        Vec::new()
    } else {
        chat_switches(a, &model)
            .into_iter()
            .map(|sw| {
                let own = format!("As the model ({})", if sw.on { "on" } else { "off" });
                let value = match a.ed_switches.get(sw.key.as_str()) {
                    Some(true) => s("On"),
                    Some(false) => s("Off"),
                    None => own.as_str().into(),
                };
                EdSwitch { key: sw.key, label: sw.label, help: sw.help, value, options: ModelRc::new(VecModel::from(vec![own.into(), s("On"), s("Off")])) }
            })
            .collect()
    };
    b.set_ed_switches(ModelRc::new(VecModel::from(switches)));
    let kind = if model.is_empty() { a.endpoint.kind } else if model.starts_with(server::LLAMA_PREFIX) { Kind::LlamaCpp } else { Kind::Strata };
    let levels: Vec<PickItem> = std::iter::once(PickItem { id: s(""), name: s("Leave the chat's"), note: s("") })
        .chain(Effort::ALL.into_iter().filter(|e| e.supported(kind.dialect())).map(|e| PickItem { id: e.label().into(), name: e.label_for(kind.dialect()).into(), note: s("") }))
        .collect();
    b.set_ed_thinking_items(ModelRc::new(VecModel::from(levels)));
    let (image, voice) = (b.get_ed_image_model().to_string(), b.get_ed_voice_model().to_string());
    b.set_ed_image_items(ModelRc::new(VecModel::from(media_items(a, "image", &image, "Default (Settings › Pictures & voice)"))));
    b.set_ed_voice_items(ModelRc::new(VecModel::from(media_items(a, "voice", &voice, "Default (Settings › Pictures & voice)"))));
    let image = crate::extensions::image_model(a, Some(&image)).unwrap_or_default();
    let voice = crate::extensions::voice_model(a, Some(&voice)).unwrap_or_default();
    let (kind, lines) = if a.gateway.is_some() { crate::swap::fit(&a.models, &model, &[image.as_str(), voice.as_str()], a.gpu_gb, crate::swap::ram_room(&a.models, a.ram_free)) } else { ("", Vec::new()) };
    b.set_ed_fit_kind(kind.into());
    b.set_ed_fit(lines.join("\n").into());
}

/// The image or voice models to choose from, with what each takes.
pub fn media_items(a: &App, kind: &str, current: &str, none: &str) -> Vec<PickItem> {
    let mut out = vec![PickItem { id: s(""), name: none.into(), note: s("") }];
    for m in a.models.iter().filter(|m| m.kind == kind) {
        let mut note = Vec::new();
        if m.vram_gb > 0.0 {
            note.push(gb(m.vram_gb));
        }
        if m.large {
            note.push("needs the GPU to itself".into());
        }
        out.push(PickItem { id: m.id.as_str().into(), name: m.name.as_str().into(), note: note.join(" · ").into() });
    }
    if !current.is_empty() && !a.models.iter().any(|m| m.id == current) {
        out.push(PickItem { id: current.into(), name: current.into(), note: if a.gateway.is_some() { s("no longer in QwkTray") } else { s("") } });
    }
    out
}

/// Read a sampling box: empty is None; anything else must be a number in range.
fn parse_f(text: &str, lo: f64, hi: f64, what: &str) -> Result<Option<f64>, String> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    match t.replace(',', ".").parse::<f64>() {
        Ok(v) if (lo..=hi).contains(&v) => Ok(Some(v)),
        _ => Err(format!("{what} must be a number from {lo} to {hi}.")),
    }
}

fn parse_n(text: &str, hi: u32, what: &str) -> Result<Option<u32>, String> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    match t.parse::<u32>() {
        Ok(v) if v >= 1 && v <= hi => Ok(Some(v)),
        _ => Err(format!("{what} must be a whole number from 1 to {hi}.")),
    }
}

/// The agent editor's sampling boxes.
fn parse_sampling(b: &Bridge) -> Result<Sampling, String> {
    Ok(Sampling {
        temperature: parse_f(&b.get_ed_temp(), 0.0, 5.0, "Temperature")?,
        top_p: parse_f(&b.get_ed_top_p(), 0.0, 1.0, "Top-p")?,
        top_k: parse_n(&b.get_ed_top_k(), 1000, "Top-k")?,
        min_p: parse_f(&b.get_ed_min_p(), 0.0, 1.0, "Min-p")?,
        repeat_penalty: parse_f(&b.get_ed_repeat(), 0.5, 2.0, "Repeat penalty")?,
        presence_penalty: parse_f(&b.get_ed_presence(), -2.0, 2.0, "Presence penalty")?,
        max_tokens: parse_n(&b.get_ed_max_tokens(), 1_000_000, "Max tokens")?,
    })
}

pub fn save_agent(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    let id = b.get_ed_id().to_string();
    if id.is_empty() {
        return;
    }
    let mut ag = if id == "new" { Agent::new("") } else { a.agents.get(&id).cloned().unwrap_or_else(|| Agent::new("")) };
    let name = b.get_ed_name().trim().to_string();
    if !ag.is_default() && name.is_empty() {
        b.set_ed_error(s("Give it a name."));
        return;
    }
    if !ag.is_default() && a.agents.list.iter().any(|x| x.id != ag.id && x.name.eq_ignore_ascii_case(&name)) {
        b.set_ed_error(s("Another agent has that name."));
        return;
    }
    let sampling = match parse_sampling(&b) {
        Ok(x) => x,
        Err(e) => {
            b.set_ed_error(e.into());
            return;
        }
    };
    if !ag.is_default() {
        ag.name = name;
        ag.model = b.get_ed_model().to_string();
        ag.effort = Effort::from_label(&b.get_ed_thinking());
        ag.sampling = sampling;
        // (only what this model has: switches of a model picked before don't stay behind)
        let keys: Vec<String> = b.get_ed_switches().iter().map(|s| s.key.to_string()).collect();
        ag.switches = std::mem::take(&mut a.ed_switches);
        if a.gateway.is_some() || !keys.is_empty() {
            ag.switches.retain(|k, _| keys.contains(k));
        }
        ag.image_model = b.get_ed_image_model().to_string();
        ag.voice_model = b.get_ed_voice_model().to_string();
        ag.voice_name = b.get_ed_voice_name().trim().to_string();
        ag.voice_style = b.get_ed_voice_style().trim().to_string();
        ag.knows_voice = b.get_ed_knows_voice();
        ag.sub = b.get_ed_sub();
        ag.about = b.get_ed_about().trim().to_string();
    }
    ag.instructions = SecureText::from_str(&b.get_ed_instructions());
    let place = b.get_ed_place().to_string();
    let to_vault = place == "vault" && vault_usable(a);
    let was_in = ag.folder;
    ag.folder = if to_vault || ag.is_default() { 0 } else { crate::parse_id(&place).map(|c| c.0).filter(|f| a.vault.as_ref().is_some_and(|v| v.folder(*f).is_some() && v.folder_open(*f))).unwrap_or(0) };
    let now_in = ag.folder;
    if to_vault && !a.agents.vault_read {
        // the vault's other agents must be read first, or saving would drop them
        load_vault_agents(a);
    }
    ag.vault = to_vault;
    a.agents.put(ag);
    // (where it goes first, then where it was: it's never in neither)
    let stored = store_folder(a, now_in).and_then(|_| store_agents(a)).and_then(|_| if was_in != now_in { store_folder(a, was_in) } else { Ok(()) });
    if let Err(e) = stored {
        a.ui.global::<Bridge>().set_ed_error(format!("Couldn't save the agents ({e}).").into());
        return;
    }
    close_editor(a);
    sync_models(a);
    crate::extensions::sync(a);
    flash(a, "Agent saved");
}

fn close_editor(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    b.set_ed_id(s(""));
    // nothing of the instructions stays in the editor's boxes
    b.set_ed_instructions(s(""));
    b.set_ed_name(s(""));
    b.set_ed_about(s(""));
    b.set_ed_voice_style(s(""));
    b.set_ed_error(s(""));
    b.set_ed_leaving(false);
    // (opened from the chat: back to it)
    if b.get_ed_back() {
        b.set_ed_back(false);
        b.set_settings_open(false);
    }
    a.ed_before = SecureText::new();
    sync_agents(a);
    crate::theater::sync(a);
}

pub fn cancel_agent(a: &mut App) {
    close_editor(a);
}

pub fn delete_agent(a: &mut App) {
    let id = a.ui.global::<Bridge>().get_ed_id().to_string();
    if id.is_empty() || id == "new" || id == agents::DEFAULT_ID {
        return;
    }
    let folder = a.agents.get(&id).map(|g| g.folder).unwrap_or(0);
    a.agents.remove(&id);
    if a.session.agent == id {
        a.session.agent.clear();
    }
    if let Err(e) = store_agents(a).and_then(|_| store_folder(a, folder)) {
        a.ui.global::<Bridge>().set_ed_error(format!("Couldn't save the agents ({e}).").into());
        return;
    }
    close_editor(a);
    flash(a, "Agent deleted");
}

// ---- Settings › Models ----------------------------------------------------------------------------------------

/// Settings: the default model, the gateway switch, and the options of the model chosen there.
pub fn sync_options(a: &mut App) {
    if a.opt_model.is_empty() {
        a.opt_model = a.endpoint.preset.clone();
    }
    let id = a.opt_model.clone();
    let switches = chat_switches(a, &id);
    let o = a.settings.models.get(&id).cloned().unwrap_or_default();
    let profiles: Vec<ProfileItem> = a
        .profiles
        .iter()
        .map(|p| ProfileItem {
            id: p.id.as_str().into(),
            name: p.name.as_str().into(),
            note: format!(
                "{} · for models named {} · {}",
                if p.builtin { "built in" } else { "your file" },
                p.matches.join(", "),
                p.switches.iter().map(|s| s.label.as_str()).collect::<Vec<_>>().join(", ")
            )
            .into(),
            on: !a.settings.profiles_off.contains(&p.id),
            builtin: p.builtin,
            error: p.error.clone().unwrap_or_default().into(),
        })
        .collect();
    let b = a.ui.global::<Bridge>();
    b.set_use_gateway(a.settings.use_gateway);
    b.set_opt_model(id.as_str().into());
    b.set_opt_switches(ModelRc::new(VecModel::from(switches)));
    b.set_opt_context(match a.sizes.get(&id) {
        Some((ctx, Some(max))) if max > ctx => format!("{} tokens (made for up to {})", tokens(*ctx), tokens(*max)),
        Some((ctx, _)) => format!("{} tokens", tokens(*ctx)),
        None => String::new(),
    }.into());
    b.set_opt_temp(num(o.sampling.temperature));
    b.set_opt_top_p(num(o.sampling.top_p));
    b.set_opt_top_k(int(o.sampling.top_k));
    b.set_opt_min_p(num(o.sampling.min_p));
    b.set_opt_repeat(num(o.sampling.repeat_penalty));
    b.set_opt_presence(num(o.sampling.presence_penalty));
    b.set_opt_max_tokens(int(o.sampling.max_tokens));
    b.set_profile_items(ModelRc::new(VecModel::from(profiles)));
}

pub fn show_model_options(a: &mut App, id: &str) {
    // "" (the tray's current model) shows the one in use
    a.opt_model = if id.is_empty() { a.endpoint.preset.clone() } else { id.to_string() };
    fetch_details(a, &a.opt_model.clone());
    sync_options(a);
}

pub fn set_opt_switch(a: &mut App, key: &str, on: bool) {
    let id = a.opt_model.clone();
    set_switch(a, &id, key, on);
}

/// A sampling box changed: kept when it reads as a number in range (or is empty), ignored meanwhile otherwise.
pub fn set_opt_sampling(a: &mut App, key: &str, value: &str) {
    let id = a.opt_model.clone();
    set_sampling(a, &id, key, value);
}

/// One of a model's sampling settings ("" leaves it to the model). False when the value can't be.
pub fn set_sampling(a: &mut App, id: &str, key: &str, value: &str) -> bool {
    if id.is_empty() {
        return false;
    }
    let o = a.settings.models.entry(id.to_string()).or_default();
    let ok = match key {
        "temperature" => parse_f(value, 0.0, 5.0, "").map(|v| o.sampling.temperature = v).is_ok(),
        "top_p" => parse_f(value, 0.0, 1.0, "").map(|v| o.sampling.top_p = v).is_ok(),
        "top_k" => parse_n(value, 1000, "").map(|v| o.sampling.top_k = v).is_ok(),
        "min_p" => parse_f(value, 0.0, 1.0, "").map(|v| o.sampling.min_p = v).is_ok(),
        "repeat_penalty" => parse_f(value, 0.5, 2.0, "").map(|v| o.sampling.repeat_penalty = v).is_ok(),
        "presence_penalty" => parse_f(value, -2.0, 2.0, "").map(|v| o.sampling.presence_penalty = v).is_ok(),
        "max_tokens" => parse_n(value, 1_000_000, "").map(|v| o.sampling.max_tokens = v).is_ok(),
        _ => false,
    };
    if ok {
        let _ = a.settings.save();
    }
    ok
}

pub fn set_default_model(a: &mut App, id: &str) {
    a.settings.default_model = id.to_string();
    let _ = a.settings.save();
    sync_models(a);
}

pub fn set_use_gateway(a: &mut App, on: bool) {
    a.settings.use_gateway = on;
    let _ = a.settings.save();
    a.watch.use_gateway.store(on, std::sync::atomic::Ordering::Relaxed);
    a.watch.poke();
    sync_options(a);
}

pub fn set_profile_on(a: &mut App, id: &str, on: bool) {
    a.settings.profiles_off.retain(|p| p != id);
    if !on {
        a.settings.profiles_off.push(id.to_string());
    }
    let _ = a.settings.save();
    sync_models(a);
    sync_options(a);
}

pub fn remove_profile(a: &mut App, id: &str) {
    match crate::profiles::remove(id) {
        Ok(()) => flash(a, "Profile removed"),
        Err(e) => flash(a, &format!("Couldn't remove it ({e})")),
    }
    reload_profiles(a);
}

pub fn open_profiles(a: &mut App) {
    match crate::profiles::ensure_dir() {
        Ok(d) => crate::ui::open_url(&d.display().to_string()),
        Err(e) => flash(a, &format!("Couldn't make the profiles folder ({e})")),
    }
}

/// QwkTray checks for and installs releases of both apps, so this app never goes online for it.
pub fn check_updates(a: &mut App) {
    let exe = crate::server::tray_exe();
    if !exe.is_file() {
        flash(a, if cfg!(windows) { "QwkTray.exe isn't next to QwkChat" } else { "QwkTray isn't installed" });
    } else if let Err(e) = crate::server::start_program(&exe, &["--updates"]) {
        flash(a, &format!("Couldn't run QwkTray ({e})"));
    }
}

pub fn reload_profiles(a: &mut App) {
    a.profiles = crate::profiles::load();
    // ask the gateway again too (a newer tray may know more)
    a.details.clear();
    sync_models(a);
    sync_options(a);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_sizes_as_people_write_them() {
        let all = [(24576, "24K"), (65536, "64K"), (524288, "512K"), (1048576, "1M"), (128000, "128K"), (1000000, "1M"), (100, "100")];
        assert!(all.iter().all(|(n, t)| tokens(*n) == *t), "{:?}", all.map(|(n, _)| tokens(n)));
    }

    #[test]
    fn the_model_menu_has_pins_folders_and_the_rest() {
        let item = |id: &str| PickItem { id: id.into(), name: id.into(), note: "".into() };
        let all = ["", "a", "b", "c", "d"].map(item);
        let ids = |l: &[PickItem]| l.iter().map(|m| m.id.to_string()).collect::<Vec<_>>();
        let words = |l: &[&str]| l.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        // "b" is pinned and in a folder: it shows once; "gone" isn't there now
        let (top, folders, rest) = arrange(&all, &words(&["c", "gone", "b"]), &[("Big".into(), words(&["b", "a", "gone"])), ("Empty".into(), vec![])]);
        assert_eq!(ids(&top), ["c", "b"]);
        assert_eq!((folders[0].0.as_str(), ids(&folders[0].1)), ("Big", words(&["a"])));
        assert_eq!((folders[1].0.as_str(), folders[1].1.len()), ("Empty", 0));
        assert_eq!(ids(&rest), ["", "d"]);
    }

    #[test]
    fn sampling_boxes() {
        assert_eq!((parse_f("0,7", 0.0, 5.0, ""), parse_f(" ", 0.0, 1.0, ""), parse_n("40", 1000, "")), (Ok(Some(0.7)), Ok(None), Ok(Some(40))));
        assert_eq!((parse_f("-0.5", -2.0, 2.0, ""), parse_f("1.05", 0.5, 2.0, "")), (Ok(Some(-0.5)), Ok(Some(1.05))));
        assert!(parse_f("9", 0.0, 5.0, "Temperature").unwrap_err().contains("Temperature"));
        assert!(parse_f("0", 0.5, 2.0, "Repeat penalty").unwrap_err().contains("from 0.5 to 2"));
        assert!(parse_n("0", 1000, "Top-k").unwrap_err().contains("Top-k"));
        assert!(parse_f("x", 0.0, 1.0, "").is_err());
    }
}
