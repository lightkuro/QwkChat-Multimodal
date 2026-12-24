//! What the page offers on the user's own devices only: the list of saved chats (when that's turned on), the common
//! settings, and the agents. Remote access, protection, code and plugins stay on the PC.
//!
//! `remote.rs` asks for this only for a device that proved it's the user's (see `own_device` there); the page gets it
//! as an answer, never with the chat that every paired device sees.

use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc};

use crate::agents::Agent;
use crate::api::Effort;
use crate::secure::SecureText;
use crate::session::Mode;
use crate::{App, Bridge, PickItem, choices, extensions, look, media, preload};

const WAIT: &str = "Wait for the reply to finish, or stop it first.";

/// Do what's asked, and say how things are now.
pub fn answer(a: &mut App, ask: &Value) -> Value {
    let done = if a.closing || a.ui.global::<Bridge>().get_screen().as_str() != "chat" { Err("Nothing is open on the PC.".to_string()) } else { act(a, ask) };
    let mut v = view(a);
    if let Err(e) = done {
        v["error"] = json!(e);
    }
    v
}

fn act(a: &mut App, ask: &Value) -> Result<(), String> {
    let text = |k: &str| ask[k].as_str().unwrap_or("");
    match text("do") {
        "" => Ok(()),
        "open" => {
            let id = text("id");
            // (only what the list shows: nothing in a locked folder, nothing at all when it's off)
            let row = chats(a).into_iter().find(|c| c["id"] == id).ok_or("That chat isn't there any more.")?;
            if row["folder"] == true {
                crate::folders::toggle(a, id);
            } else if crate::busy(a) {
                return Err(WAIT.into());
            } else {
                crate::open_chat(a, id);
            }
            Ok(())
        }
        "set" => set(a, text("key"), &ask["value"]),
        "agent" => agent(a, ask),
        "agent-gone" => {
            let id = text("id");
            let g = a.agents.get(id).filter(|g| editable(g) && !g.is_default()).ok_or("That agent can't be deleted here.")?.id.clone();
            a.agents.remove(&g);
            if a.session.agent == g {
                a.session.agent.clear();
            }
            choices::store_agents(a)?;
            choices::sync_agents(a);
            choices::sync_models(a);
            Ok(())
        }
        _ => Err("The PC doesn't know that.".into()),
    }
}

fn view(a: &App) -> Value {
    json!({"list": listed(a), "chats": chats(a), "groups": groups(a), "agents": agents(a), "models": items(a.ui.global::<Bridge>().get_model_items())})
}

// ---- the saved chats --------------------------------------------------------------------------------------------

fn listed(a: &App) -> bool {
    a.settings.remote_chats && a.mode == Mode::Saved && a.vault.is_some()
}

fn chats(a: &App) -> Vec<Value> {
    if !listed(a) {
        return Vec::new();
    }
    let rows = a.ui.global::<Bridge>().get_chats();
    rows.iter()
        .filter(|c| c.lock.as_str() != "locked" && !c.draft)
        .map(|c| json!({"id": c.id.as_str(), "title": c.title.as_str(), "when": c.when.as_str(), "current": c.current, "folder": c.folder, "open": c.open, "inside": c.inside}))
        .collect()
}

// ---- the settings -----------------------------------------------------------------------------------------------

fn items(m: ModelRc<PickItem>) -> Vec<Value> {
    m.iter().map(|p| json!({"id": p.id.as_str(), "name": p.name.as_str()})).collect()
}

fn switch(key: &str, name: &str, note: &str, on: bool) -> Value {
    json!({"key": key, "kind": "switch", "name": name, "note": note, "value": on})
}

fn choice(key: &str, name: &str, options: Vec<Value>, value: &str) -> Value {
    json!({"key": key, "kind": "choice", "name": name, "options": options, "value": value})
}

fn number(key: &str, name: &str, hint: &str, value: Option<f64>) -> Value {
    json!({"key": key, "kind": "number", "name": name, "hint": hint, "value": value.map(|v| v.to_string()).unwrap_or_default()})
}

fn groups(a: &App) -> Vec<Value> {
    let b = a.ui.global::<Bridge>();
    let e = &a.settings.ext;
    let pair = |id: &str, name: &str| json!({"id": id, "name": name});
    let mut out = Vec::new();
    if a.gateway.is_some() {
        let mut l = vec![choice("default_model", "New chats use", items(b.get_model_items()), &a.settings.default_model), switch("autostart", "Autostart", "Loads the model when you type", a.settings.preload)];
        if a.settings.preload {
            l.push(choice("autostart_secs", "Unload after", vec![pair("30", "30 seconds"), pair("60", "1 minute"), pair("120", "2 minutes")], &a.settings.preload_secs.to_string()));
        }
        out.push(json!({"name": "Models", "icon": "laptop", "items": l}));
    }
    if !a.endpoint.preset.is_empty() {
        let s = a.settings.models.get(&a.endpoint.preset).map(|o| o.sampling).unwrap_or_default();
        let n = |x: Option<u32>| x.map(f64::from);
        out.push(json!({"name": format!("Options for {}", choices::model_label(a)), "icon": "sliders", "note": "Used in every chat with this model. Empty settings use the model's default.", "items": [
            number("temperature", "Temperature", "e.g. 0.7", s.temperature),
            number("top_p", "Top-p", "e.g. 0.95", s.top_p),
            number("top_k", "Top-k", "e.g. 40", n(s.top_k)),
            number("min_p", "Min-p", "e.g. 0.05", s.min_p),
            number("repeat_penalty", "Repeat penalty", "e.g. 1.05", s.repeat_penalty),
            number("presence_penalty", "Presence penalty", "e.g. 0.3", s.presence_penalty),
            number("max_tokens", "Max tokens", "no limit", n(s.max_tokens)),
        ]}));
    }
    if b.get_ext_images_note().is_empty() {
        let mut l = vec![switch("pictures", "Pictures", "Made on your PC", e.images)];
        if e.images {
            l.push(choice("picture_size", "Size", items(b.get_ext_image_sizes()), &e.image_size));
            l.push(choice("workflow", "Workflow", items(b.get_ext_image_workflows()), &e.image_workflow));
        }
        out.push(json!({"name": "Pictures", "icon": "pic", "items": l}));
    }
    if b.get_ext_voice_note().is_empty() {
        let mut l = vec![switch("speech", "Speech", "Reads replies and your texts aloud", e.voice)];
        if e.voice {
            l.push(choice("voice_model", "Voice model", items(b.get_ext_voice_items()), &e.voice_model));
            l.push(switch("read_aloud", "Read new replies aloud", "On the PC's speakers", e.auto_read));
        }
        out.push(json!({"name": "Speech", "icon": "speak", "items": l}));
    }
    let mut l = vec![switch("clock", "Clock and calculator", "Date, time and exact sums", e.small_tools), switch("about_chat", "About this chat", "Lets the model see its own setup", e.info_tool)];
    if e.images || e.voice {
        l.insert(0, switch("make", "Let models make pictures and speech", "Just ask for one in chat", e.model_tools));
    }
    if b.get_has_video() {
        l.push(switch("video", "Video", "Models can watch videos you attach", e.video));
    }
    out.push(json!({"name": "Tools for models", "icon": "globe", "items": l}));
    out.push(json!({"name": "Look", "icon": "sun", "note": "Light or dark follows this device.", "items": [
        choice("color", "Color", look::THEMES.iter().map(|t| pair(t.0, t.1)).collect(), &a.settings.color),
    ]}));
    out
}

fn set(a: &mut App, key: &str, value: &Value) -> Result<(), String> {
    // (only what the page was offered, and only a value it could pick)
    let item = groups(a).into_iter().flat_map(|g| g["items"].as_array().cloned().unwrap_or_default()).find(|i| i["key"] == key).ok_or("That can't be changed here.")?;
    match item["kind"].as_str().unwrap_or("") {
        "switch" => {
            let on = value.as_bool().ok_or("That isn't on or off.")?;
            match key {
                "autostart" => preload::set_on(a, on),
                "pictures" => extensions::set_images(a, on),
                "speech" => extensions::set_voice(a, on),
                "read_aloud" => extensions::set_auto_read(a, on),
                "clock" => extensions::set_small_tools(a, on),
                "about_chat" => extensions::set_info_tool(a, on),
                "make" => extensions::set_model_tools(a, on),
                "video" => media::set_video(a, on),
                _ => {}
            }
        }
        "choice" => {
            let id = value.as_str().filter(|v| item["options"].as_array().is_some_and(|o| o.iter().any(|x| x["id"] == *v))).ok_or("That isn't one of the choices.")?;
            match key {
                "default_model" => choices::set_default_model(a, id),
                "autostart_secs" => preload::set_secs(a, id),
                "picture_size" => extensions::set_image_size(a, id),
                "workflow" => extensions::set_image_workflow(a, id),
                "voice_model" => extensions::set_voice_model(a, id),
                "color" => look::set_color(a, id),
                _ => {}
            }
        }
        _ => {
            let t = value.as_str().unwrap_or("").trim().replace(',', ".");
            let id = a.endpoint.preset.clone();
            if !choices::set_sampling(a, &id, key, &t) {
                return Err(format!("{} can't be “{}”.", item["name"].as_str().unwrap_or("That"), t.chars().take(20).collect::<String>()));
            }
            choices::sync_options(a);
        }
    }
    Ok(())
}

// ---- the agents -------------------------------------------------------------------------------------------------

/// Encrypted agents, and a folder's own, stay on the PC.
fn editable(g: &Agent) -> bool {
    !g.vault && g.folder == 0
}

fn agents(a: &App) -> Vec<Value> {
    a.agents
        .list
        .iter()
        .filter(|g| editable(g))
        .map(|g| json!({"id": g.id, "name": g.name, "instructions": g.instructions.as_str(), "model": g.model, "thinking": g.effort.map(|e| e.label()).unwrap_or(""), "default": g.is_default(), "sub": g.sub}))
        .collect()
}

fn agent(a: &mut App, ask: &Value) -> Result<(), String> {
    let text = |k: &str| ask[k].as_str().unwrap_or("").trim();
    let mut g = match text("id") {
        "" => Agent::new(""),
        id => a.agents.get(id).filter(|g| editable(g)).cloned().ok_or("That agent can't be changed here.")?,
    };
    let name: String = text("name").chars().take(60).collect();
    if !g.is_default() {
        if name.is_empty() {
            return Err("Give it a name.".into());
        }
        if a.agents.list.iter().any(|x| x.id != g.id && x.name.eq_ignore_ascii_case(&name)) {
            return Err("Another agent has that name.".into());
        }
        g.name = name;
        if text("model") != g.model {
            g.model = text("model").chars().take(200).collect();
            g.switches.clear();
        }
        g.effort = Effort::from_label(text("thinking"));
    }
    g.instructions = SecureText::from_str(text("instructions"));
    a.agents.put(g);
    choices::store_agents(a)?;
    choices::sync_agents(a);
    choices::sync_models(a);
    Ok(())
}
