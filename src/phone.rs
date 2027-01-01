//! What the page offers on the user's own devices only: the saved chats and folders, the agents, and the window's
//! settings. `remote.rs` asks for it only for a device that proved it's the user's (see `own_device` there).
//!
//! Nothing is done in its own way here: each setting reads what a window shows (`Bridge`) and calls what the window's
//! own control calls. The device's seat (see `seats.rs`) has a window of its own for that, never shown; only what
//! belongs to this PC (remote access, the look, the protection of the chats) goes to the real one. What needs the PC
//! itself stays there: choosing files and programs, and the clipboard.

use std::sync::mpsc::Sender;
use std::time::Duration;

use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc};

use crate::seats::{self, WINDOW, within};
use crate::session::Mode;
use crate::{Bridge, ChatWindow, PickItem, choices, look};

const BUSY: &str = "Something is being written there. Wait for it, or stop it first.";
const PLAIN: &str = "Passwords aren't taken over plain http. Use Tailscale, or the encrypted connection on your home network.";
/// These may end the connection they came over: the answer goes first.
const AFTER: [&str; 6] = ["remote", "lan", "lan_https", "remote_https", "code_mode", "guests"];

fn window(seat: u32) -> Option<ChatWindow> {
    let mut ui = None;
    within(seat, || crate::app(|a| ui = (!a.closing).then(|| a.ui.clone_strong())));
    ui
}

/// Do what's asked at that seat, then say how things are. On the window's thread, with nothing borrowed: the window's
/// functions borrow the app themselves.
pub fn answer(seat: u32, ask: Value, safe: bool, tx: Sender<Value>) {
    let text = |k: &str| ask[k].as_str().unwrap_or("").to_string();
    let mut seat = seat;
    // going somewhere else, which a busy seat doesn't hold up (it goes on by itself)
    match ask["do"].as_str().unwrap_or("") {
        "private" => {
            seats::set_private(seat, ask["on"] == true);
            let _ = tx.send(json!({}));
            return;
        }
        "open" if !chats(seat).iter().any(|c| c["id"] == text("id") && c["folder"] == true) => {
            if seats::go_to(seat, &text("id")) {
                let _ = tx.send(json!({}));
                return;
            }
            seat = seats::step_aside(seat);
        }
        "chat-in" => seat = seats::step_aside(seat),
        _ => {}
    }
    let Some(ui) = window(seat) else { return };
    within(seat, || {
        let b = ui.global::<Bridge>();
        if b.get_screen() != "chat" {
            if ask["do"] == "unlock" && safe {
                b.invoke_unlock(ask["password"].as_str().unwrap_or("").into());
            }
            let _ = tx.send(json!({"error": if safe { "" } else { PLAIN }}));
            return;
        }
        if ask["do"].is_null() && ask["lite"] == true {
            let _ = tx.send(glance(seat, &ui));
            return;
        }
        if ask["do"] == "set" && AFTER.contains(&ask["key"].as_str().unwrap_or("")) {
            let _ = tx.send(view(seat, &ui, Ok(())));
            slint::Timer::single_shot(Duration::from_millis(400), move || {
                let _ = within(seat, || act(seat, &ui, &ask, safe));
            });
            return;
        }
        let done = act(seat, &ui, &ask, safe);
        drop(ask);
        settle(seat, ui.clone_strong(), done, tx, 280);
    });
}

/// Some of it is done a moment later, or off the window's thread (a folder's password): then the answer waits.
fn settle(seat: u32, ui: ChatWindow, done: Result<Value, String>, tx: Sender<Value>, tries: u32) {
    slint::Timer::single_shot(Duration::from_millis(60), move || {
        within(seat, || {
            let b = ui.global::<Bridge>();
            let main = window(WINDOW);
            let opening = main.as_ref().is_some_and(|m| m.global::<Bridge>().get_friends_busy() || m.global::<Bridge>().get_working());
            if (b.get_working() || opening) && tries > 0 {
                return settle(seat, ui.clone_strong(), done, tx, tries - 1);
            }
            let (mut said, mut wrong) = (Value::Null, None);
            match done {
                Ok(v) => said = v,
                Err(e) => wrong = Some(e),
            }
            // (the folder sheet is the window's: what went wrong is said on the phone, and the sheet closes)
            if wrong.is_none() && !b.get_fs_error().is_empty() {
                wrong = Some(b.get_fs_error().to_string());
            }
            if let Some(m) = main.filter(|m| wrong.is_none() && !m.global::<Bridge>().get_setup_error().is_empty()) {
                wrong = Some(m.global::<Bridge>().get_setup_error().to_string());
                m.global::<Bridge>().set_setup_error("".into());
            }
            if !b.get_fs_mode().is_empty() {
                b.invoke_close_folder_sheet();
            }
            let mut v = view(seat, &ui, wrong.map_or(Ok(()), Err));
            for k in ["ask", "folder"] {
                if !said[k].is_null() {
                    v[k] = said[k].clone();
                }
            }
            let _ = tx.send(v);
            crate::app(|a| a.remote_dirty = true);
        });
    });
}

fn busy() -> bool {
    let mut on = false;
    crate::app(|a| on = crate::busy(a));
    on
}

fn act(seat: u32, ui: &ChatWindow, ask: &Value, safe: bool) -> Result<Value, String> {
    let b = ui.global::<Bridge>();
    let text = |k: &str| ask[k].as_str().unwrap_or("");
    let id = text("id");
    let what = text("do");
    // (only what the list shows)
    let row = || chats(seat).into_iter().find(|c| c["id"] == id).ok_or("That isn't there any more.".to_string());
    // (…and isn't being written in)
    let still = || row().and_then(|c| if c["working"] == true { Err(BUSY.to_string()) } else { Ok(c) });
    let password = |p: &str| if !p.is_empty() && !safe { Err(PLAIN.to_string()) } else { Ok(()) };
    if (what.starts_with("chat-") || what.starts_with("folder-") || what == "open") && !listed() {
        return Err("The list of saved chats is off. Turn it on on the PC: Settings › Remote access.".into());
    }
    match what {
        "" => {}
        "open" => {
            if row()?["folder"] == true {
                b.invoke_toggle_folder(id.into());
            } else {
                b.invoke_open_chat(id.into());
            }
        }
        "chat-rename" => {
            still()?;
            b.invoke_ask_rename(id.into());
            b.invoke_rename_chat(text("name").into());
        }
        "chat-delete" => {
            still()?;
            b.invoke_delete_chat(id.into());
            b.invoke_confirm_delete();
        }
        "chat-move" => {
            still()?;
            b.invoke_ask_move(id.into());
            b.invoke_move_to(text("to").into());
        }
        "chat-in" => {
            // (no folder: outside any)
            if !id.is_empty() {
                row()?;
            }
            b.invoke_new_chat_in(id.into());
        }
        // what the folder's settings are now
        "folder-info" => {
            if !id.is_empty() {
                row()?;
            }
            b.invoke_edit_folder(id.into());
            return Ok(json!({"folder": {"id": id, "name": b.get_fs_name().as_str(), "agent": b.get_fs_agent().as_str(), "agents": picks(b.get_fs_agents()), "lock": b.get_fs_lock().as_str()}}));
        }
        "folder-save" => {
            password(text("password"))?;
            if !id.is_empty() && row()?["lock"] == "locked" {
                return Err("Unlock the folder first.".into());
            }
            b.invoke_edit_folder(id.into());
            let agent = if ask["agent"].is_string() { text("agent").into() } else { b.get_fs_agent() };
            b.invoke_save_folder(text("name").into(), agent, text("password").into(), text("again").into());
        }
        "folder-unlock" => {
            password("x")?;
            if row()?["lock"] == "locked" {
                b.invoke_toggle_folder(id.into());
                b.invoke_unlock_folder(text("password").into());
            }
        }
        "folder-lock" => {
            row()?;
            b.invoke_lock_folder(id.into());
        }
        "folder-open" => {
            // its password is taken off
            row()?;
            b.invoke_edit_folder(id.into());
            b.invoke_unprotect_folder();
        }
        "folder-ask" => {
            row()?;
            b.invoke_ask_delete_this_folder(id.into());
            let t = b.get_fs_text().to_string();
            b.invoke_close_folder_sheet();
            return Ok(json!({"ask": t}));
        }
        "folder-delete" => {
            row()?;
            b.invoke_ask_delete_this_folder(id.into());
            b.invoke_delete_folder();
        }
        "agent-edit" => {
            if id != "new" && !b.get_all_agents().iter().any(|g| g.id == id) {
                return Err("That agent isn't there any more.".into());
            }
            b.invoke_edit_agent(id.into());
            if !text("folder").is_empty() {
                b.set_ed_place(text("folder").into());
            }
        }
        "agent-save" => {
            b.invoke_save_agent();
            if !b.get_ed_id().is_empty() {
                return Err(b.get_ed_error().to_string());
            }
        }
        "agent-cancel" => b.invoke_cancel_agent(),
        "agent-delete" => b.invoke_delete_agent(),
        "run" => {
            if !b.get_run_on() {
                return Err("Running code is off: Settings › Tools › Run code.".into());
            }
            b.invoke_run_code(text("code").into(), text("lang").into());
        }
        "allow" => {
            if b.get_run_ask() >= 0 && ask["row"].as_i64() == Some(b.get_run_ask() as i64) {
                b.invoke_allow_run(ask["yes"] == true);
            }
        }
        "undo" => b.invoke_undo_change(ask["row"].as_i64().unwrap_or(-1) as i32),
        // the Pictures and Speech pages
        "make" => {
            b.set_pg_prompt(text("prompt").into());
            b.set_pg_avoid(text("avoid").into());
            b.set_pg_seed(text("seed").into());
            b.set_pg_steps(text("steps").into());
            b.set_pg_cfg(text("cfg").into());
            b.set_pg_error("".into());
            if !text("count").is_empty() {
                b.invoke_set_image_count(text("count").into());
            }
            b.invoke_make_pictures();
            if !b.get_pg_error().is_empty() {
                return Err(b.get_pg_error().to_string());
            }
        }
        "say" => {
            b.set_pg_say(text("text").into());
            b.set_pg_error("".into());
            b.invoke_say_it();
            if !b.get_pg_error().is_empty() {
                return Err(b.get_pg_error().to_string());
            }
        }
        "made-again" => b.invoke_again(ask["n"].as_i64().unwrap_or(-1) as i32),
        "made-delete" => b.invoke_delete_made(ask["n"].as_i64().unwrap_or(-1) as i32, ask["k"].as_i64().unwrap_or(0) as i32),
        // voices
        "voice-make" => {
            b.set_vo_model(text("model").into());
            if !text("sample").is_empty() {
                b.set_vo_sample(text("sample").into());
            }
            b.invoke_make_takes(text("about").into());
        }
        "voice-play" => b.invoke_play_voice(id.into()),
        "voice-keep" => {
            b.set_vo_place(text("place").into());
            b.invoke_keep_take(ask["n"].as_i64().unwrap_or(0) as i32, text("name").into());
        }
        // theater
        "stage" => {
            match text("key") {
                "on" => b.invoke_set_theater(ask["value"] == true),
                "actor" => b.invoke_set_actor(ask["who"].as_i64().unwrap_or(0) as i32, text("value").into()),
                "open" => b.invoke_open_cast(ask["who"].as_i64().unwrap_or(-1) as i32),
                "scene" => b.set_th_scene(text("value").into()),
                "go" => b.invoke_theater_go(),
                k => {
                    match k {
                        "name" => b.set_th_name(text("value").into()),
                        "part" => b.set_th_part(text("value").into()),
                        "style" => b.set_th_style(text("value").into()),
                        _ => {}
                    }
                    b.invoke_set_cast(k.into(), text("value").into());
                }
            }
        }
        // how the saved chats are protected: the PC's own window does it
        "protect" => {
            password("x")?;
            let m = window(WINDOW).ok_or("The PC's window is closing.")?;
            within(WINDOW, || {
                let b = m.global::<Bridge>();
                if b.get_screen() != "chat" || busy() {
                    return Err("Something is going on in the PC's window. Try again when it's done.".to_string());
                }
                b.set_setup_change(true);
                b.set_setup_error("".into());
                b.invoke_vault_setup(text("kind").into(), text("password").into(), text("again").into());
                Ok(())
            })?;
        }
        "spare" => {
            password("x")?;
            let m = window(WINDOW).ok_or("The PC's window is closing.")?;
            let e = within(WINDOW, || {
                let b = m.global::<Bridge>();
                b.invoke_set_spare(text("password").into(), text("again").into());
                b.get_spare_error()
            });
            if !e.is_empty() {
                return Err(e.to_string());
            }
        }
        "press" => press(seat, ui, text("key"))?,
        "set" => set(seat, ui, text("key"), &ask["value"], safe)?,
        _ => return Err("The PC doesn't know that.".into()),
    }
    Ok(Value::Null)
}

/// What changes often: the chats, and where this device is.
fn glance(seat: u32, ui: &ChatWindow) -> Value {
    let b = ui.global::<Bridge>();
    json!({"list": listed(), "chats": chats(seat), "private": !b.get_saved_mode(), "chat": json!({"name": "", "sections": [chat(ui)]}), "stage": if b.get_has_theater() && b.get_theater_on() { stage(ui) } else { Value::Null }})
}

fn view(seat: u32, ui: &ChatWindow, done: Result<(), String>) -> Value {
    let b = ui.global::<Bridge>();
    let ed = !b.get_ed_id().is_empty();
    let private = b.get_saved_mode();
    let mut v = json!({
        "list": listed(), "chats": chats(seat), "pages": all_pages(ui), "chat": json!({"name": "", "sections": [chat(ui)]}), "private": !private,
        "agents": b.get_all_agents().iter().map(|g| json!({"id": g.id.as_str(), "name": g.name.as_str(), "note": g.note.as_str()})).collect::<Vec<_>>(),
        "agents_note": b.get_agents_note().as_str(), "advanced": b.get_advanced(),
        "pinned": noted(b.get_model_pinned()), "rest": noted(b.get_model_rest()),
        "folders": b.get_model_folders().iter().map(|f| json!({"name": f.name.as_str(), "items": noted(f.items)})).collect::<Vec<_>>(),
        "editor": if ed { editor(ui) } else { Value::Null },
        "run": b.get_run_on(),
        "voices": json!({
            "models": picks(b.get_vo_model_items()), "model": b.get_vo_model().as_str(), "sample": b.get_vo_sample_usual().as_str(), "places": picks(b.get_vo_places()),
            "status": b.get_vo_status().as_str(), "error": b.get_vo_error().as_str(), "busy": b.get_vo_busy(), "playing": b.get_vo_playing().as_str(),
            "takes": b.get_vo_takes().iter().map(|t| json!({"id": t.id.as_str(), "label": t.label.as_str()})).collect::<Vec<_>>(),
            "list": b.get_voices().iter().map(|x| json!({"id": x.id.as_str(), "name": x.name.as_str(), "about": x.about.as_str(), "length": x.length.as_str(), "place": x.place.as_str()})).collect::<Vec<_>>(),
        }),
        "stage": if b.get_has_theater() && b.get_theater_on() { stage(ui) } else { Value::Null },
        "security": security(),
    });
    if let Err(e) = done {
        v["error"] = json!(e);
    }
    v
}

/// Two agents' scene.
fn stage(ui: &ChatWindow) -> Value {
    let b = ui.global::<Bridge>();
    let open = b.get_th_open();
    let mut v = json!({"on": b.get_theater(), "running": b.get_th_running(), "status": b.get_th_status().as_str(), "scene": b.get_th_scene().as_str(), "actors": [b.get_th_a().as_str(), b.get_th_b().as_str()], "agents": picks(b.get_agent_items()), "open": open});
    if open >= 0 {
        v["cast"] = json!({"name": b.get_th_name().as_str(), "hint": b.get_th_name_hint().as_str(), "part": b.get_th_part().as_str(), "style": b.get_th_style().as_str(),
            "models": picks(b.get_th_models()), "model": b.get_th_model().as_str(), "levels": picks(b.get_th_levels()), "level": b.get_th_level().as_str(),
            "voices": picks(b.get_th_voices()), "voice": b.get_th_voice().as_str(), "voice_models": picks(b.get_th_voice_models()), "voice_model": b.get_th_voice_model().as_str()});
    }
    v
}

fn security() -> Value {
    let Some(m) = window(WINDOW) else { return Value::Null };
    let b = m.global::<Bridge>();
    json!({"text": b.get_protection_text().as_str(), "encrypted": b.get_encrypted(), "spare": b.get_has_spare(), "can_spare": b.get_can_spare(), "saved": b.get_saved_mode()})
}

// ---- the saved chats --------------------------------------------------------------------------------------------

fn listed() -> bool {
    let mut on = false;
    crate::app(|a| on = a.settings.remote_chats && a.mode == Mode::Saved && a.vault.is_some());
    on
}

fn chats(seat: u32) -> Vec<Value> {
    let Some(ui) = window(seat) else { return Vec::new() };
    if !within(seat, listed) {
        return Vec::new();
    }
    let elsewhere = seats::working(seat);
    let busy = within(seat, busy);
    let rows = ui.global::<Bridge>().get_chats();
    rows.iter()
        .filter(|c| !c.draft)
        .map(|c| json!({"id": c.id.as_str(), "title": c.title.as_str(), "when": c.when.as_str(), "current": c.current, "folder": c.folder, "open": c.open, "inside": c.inside, "in": c.folder_id.as_str(), "lock": c.lock.as_str(), "working": (busy && c.current) || elsewhere.iter().any(|x| *x == c.id.as_str())}))
        .collect()
}

// ---- the settings: the window's pages, as data ------------------------------------------------------------------

fn picks(m: ModelRc<PickItem>) -> Vec<Value> {
    m.iter().map(|p| json!({"id": p.id.as_str(), "name": p.name.as_str()})).collect()
}

/// The same with the short line under the name: a model's context and memory.
fn noted(m: ModelRc<PickItem>) -> Vec<Value> {
    m.iter().map(|p| json!({"id": p.id.as_str(), "name": p.name.as_str(), "note": p.note.as_str()})).collect()
}

fn few(l: &[(&str, &str)]) -> Vec<Value> {
    l.iter().map(|(id, name)| json!({"id": id, "name": name})).collect()
}

/// (`words` is a few words, and after a `|` what the (?) says)
fn item(kind: &str, key: &str, name: &str, words: &str, value: Value) -> Value {
    let (note, help) = words.split_once('|').unwrap_or((words, ""));
    json!({"kind": kind, "key": key, "name": name, "note": note, "help": help, "value": value})
}

fn switch(key: &str, name: &str, words: &str, on: bool) -> Value {
    item("switch", key, name, words, json!(on))
}

fn choice(key: &str, name: &str, words: &str, options: Vec<Value>, value: &str) -> Value {
    let mut v = item("choice", key, name, words, json!(value));
    v["options"] = json!(options);
    v
}

/// `kind`: number, text, long or secret.
fn typed(kind: &str, key: &str, name: &str, words: &str, hint: &str, value: &str) -> Value {
    let mut v = item(kind, key, name, words, json!(value));
    v["hint"] = json!(hint);
    v
}

/// A button; `sure` is asked first.
fn button(key: &str, name: &str, sure: &str) -> Value {
    let mut v = item("button", key, name, "", Value::Null);
    v["sure"] = json!(sure);
    v
}

fn sure(mut v: Value, text: &str) -> Value {
    v["sure"] = json!(text);
    v
}

/// Only shown with Advanced on, unless it's `set` to something else than usual.
fn adv(mut v: Value, set: bool) -> Value {
    v["adv"] = json!(!set);
    v
}

fn says(text: &str) -> Value {
    item("says", "", text, "", Value::Null)
}

/// `fold`: shut until it's tapped.
fn section(name: &str, note: &str, fold: bool, items: Vec<Value>) -> Value {
    json!({"name": name, "note": note, "fold": fold, "items": items})
}

fn page(id: &str, name: &str, icon: &str, sections: Vec<Value>) -> Value {
    let sections: Vec<Value> = sections.into_iter().filter(|s| s["items"].as_array().is_some_and(|i| !i.is_empty())).collect();
    json!({"id": id, "name": name, "icon": icon, "sections": sections})
}

const SAMPLING: [(&str, &str, &str); 7] = [
    ("temperature", "Temperature", "e.g. 0.7"),
    ("top_p", "Top-p", "e.g. 0.95"),
    ("top_k", "Top-k", "e.g. 40"),
    ("min_p", "Min-p", "e.g. 0.05"),
    ("repeat_penalty", "Repeat penalty", "e.g. 1.05"),
    ("presence_penalty", "Presence penalty", "e.g. 0.3"),
    ("max_tokens", "Max tokens", "no limit"),
];

fn sampling(front: &str, values: [slint::SharedString; 7]) -> Vec<Value> {
    SAMPLING.iter().zip(values).map(|(s, v)| typed("number", &format!("{front}{}", s.0), s.1, "", s.2, &v)).collect()
}

/// This chat's own choices, beyond what every paired device may set.
fn chat(ui: &ChatWindow) -> Value {
    let b = ui.global::<Bridge>();
    let mut l = vec![choice("chat_agent", "Agent", "", picks(b.get_agent_items()), &b.get_agent_id())];
    if b.get_voice_on() {
        l.push(choice("chat_voice", "Voice", "", picks(b.get_chat_voice_items()), &b.get_chat_voice()));
        l.push(choice("chat_voice_model", "Voice model", "", picks(b.get_chat_model_items()), &b.get_chat_voice_model()));
    }
    if b.get_thinking_cap_enabled() {
        l.push(typed("number", "thinking_cap", "Thinking limit", "In tokens", "no limit", &b.get_thinking_cap()));
    }
    if b.get_run_on() || b.get_chat_dirs().row_count() > 0 {
        l.push(choice("perm", "Permissions", "", few(&[("read", "Read only"), ("ask", "Ask"), ("auto", "Auto"), ("all", "Allow all")]), &b.get_perm()));
    }
    for (i, d) in b.get_chat_dirs().iter().enumerate() {
        l.push(button(&format!("dir_drop:{i}"), &format!("Remove “{}”", d.name), "Take this folder out of the chat? Nothing in it is deleted."));
    }
    section("", "", false, l)
}

/// The seat's own pages, and the ones about this PC (which its window has).
fn all_pages(ui: &ChatWindow) -> Vec<Value> {
    let mut l = pages(ui);
    if let Some(m) = window(WINDOW) {
        l.extend(within(WINDOW, || pc_pages(&m)));
    }
    l
}

fn pages(ui: &ChatWindow) -> Vec<Value> {
    let b = ui.global::<Bridge>();
    let mut out = Vec::new();

    // ---- models ----
    let mut l = Vec::new();
    if b.get_can_switch_models() {
        l.push(choice("default_model", "New chats use", "", picks(b.get_model_items()), &b.get_default_model()));
    }
    l.push(switch("autostart", "Load while I type", "|Replies start sooner. If you send nothing, the model unloads again.", b.get_preload()));
    if b.get_preload() {
        l.push(adv(choice("autostart_secs", "Unload after", "", few(&[("30", "30 seconds"), ("60", "1 minute"), ("120", "2 minutes")]), &b.get_preload_secs()), false));
    }
    let mut opt = vec![choice("opt_model", "Defaults for", "", picks(b.get_model_items()), &b.get_opt_model())];
    opt.extend(b.get_opt_switches().iter().map(|s| switch(&format!("opt_switch:{}", s.key), &s.label, &format!("|{}", s.help), s.on)));
    opt.extend(sampling("opt:", [b.get_opt_temp(), b.get_opt_top_p(), b.get_opt_top_k(), b.get_opt_min_p(), b.get_opt_repeat(), b.get_opt_presence(), b.get_opt_max_tokens()]));
    let mut menu = Vec::new();
    if b.get_can_switch_models() {
        for f in b.get_model_folders().iter() {
            menu.push(typed("text", &format!("mf_name:{}", f.name), "Folder", "", "Name", &f.name));
            menu.push(button(&format!("mf_drop:{}", f.name), &format!("Remove “{}”", f.name), "Remove this folder? Its models stay in the list."));
        }
        menu.push(typed("text", "mf_add", "New folder", "", "Name", ""));
        for m in b.get_model_places().iter() {
            menu.push(switch(&format!("pin:{}", m.id), &m.name, "Pinned", m.pinned));
            if b.get_model_folder_items().row_count() > 1 {
                menu.push(choice(&format!("place:{}", m.id), "Folder", "", picks(b.get_model_folder_items()), &m.folder));
            }
        }
    }
    let mut extra = Vec::new();
    for p in b.get_profile_items().iter() {
        extra.push(switch(&format!("profile:{}", p.id), &p.name, if p.error.is_empty() { &p.note } else { &p.error }, p.on));
        if !p.builtin {
            extra.push(button(&format!("profile_gone:{}", p.id), &format!("Remove {}", p.name), "Delete this file from the PC?"));
        }
    }
    extra.push(button("profiles_reload", "Reload", ""));
    let extra: Vec<Value> = extra.into_iter().map(|x| adv(x, false)).collect();
    l.push(adv(switch("gateway", "Per-chat models", "|Uses QwkTray's gateway.\nOn: QwkTray loads the model a chat asks for.\nOff: every chat uses the model QwkTray has started.", b.get_use_gateway()), !b.get_use_gateway()));
    out.push(page("models", "Models", "laptop", vec![
        section("", "", false, l),
        section("Model defaults", "Temperature and other settings, per model", true, opt),
        section("Model menu", "Pins and folders", true, menu),
        section("Extra model switches", "Where Conversational mode comes from", true, extra),
    ]));

    // (its line is on the Agents page)
    out.push(page("before", "Global pre-prompt", "agent", vec![section("", "", false, vec![
        switch("before_on", "Use it", "Goes before every system prompt, not in guests' chats", b.get_before_on()),
        typed("long", "before", "Text", "", "e.g. Answer in plain English. I use metric units.", &b.get_before()),
    ])]));

    // ---- pictures and voice ----
    let mut l = Vec::new();
    let mut first = Vec::new();
    if b.get_ext_images_note().is_empty() {
        first.push(switch("pictures", "Make pictures", "On your PC", b.get_ext_images()));
        if b.get_ext_images() {
            if b.get_ext_image_items().row_count() > 1 {
                l.push(choice("image_model", "Model", "", picks(b.get_ext_image_items()), &b.get_ext_image_model()));
            }
            l.push(choice("picture_size", "Size", "", picks(b.get_ext_image_sizes()), &b.get_ext_image_size()));
            l.push(choice("workflow", "Workflow", "For new pictures", picks(b.get_ext_image_workflows()), &b.get_ext_image_workflow()));
            l.push(choice("edit_workflow", "For changes", "When a picture is edited", picks(b.get_ext_edit_workflows()), &b.get_ext_edit_workflow()));
        }
    } else {
        first.push(says(&b.get_ext_images_note()));
    }
    let (mut v, mut n, mut own) = (Vec::new(), Vec::new(), Vec::new());
    if b.get_ext_voice_note().is_empty() {
        first.push(switch("speech", "Read aloud", "Replies and your texts", b.get_ext_voice()));
        if b.get_ext_voice() {
            v.push(choice("voice_model", "Voice model", "", picks(b.get_ext_voice_items()), &b.get_ext_voice_model()));
            first.push(choice("voice", "Voice", "", picks(b.get_voice_picks()), &b.get_default_voice()));
            v.push(typed("text", "voice_style", if b.get_default_voice().is_empty() { "Sounds like" } else { "Delivery" }, "", "e.g. calm, a little slower", &b.get_ext_voice_style()));
            v.push(switch("read_aloud", "Auto-read replies", "On the PC's speakers|For this phone: the button with the thinking level, then Speak replies here.", b.get_ext_auto_read()));
            v.push(adv(switch("live_voice", "Speak while writing", "On the PC's speakers", b.get_live_voice()), !b.get_live_voice()));
            n.push(choice("note_part", "For", "A voice model, or every spoken chat", picks(b.get_note_parts()), &b.get_note_part()));
            n.push(typed("long", "note_text", "Instructions", "", "Empty: nothing is added", &b.get_note_text()));
            if b.get_note_changed() {
                n.push(button("note_reset", "Reset to default", "Put the usual text back?"));
            }
            for x in b.get_voices().iter() {
                own.push(typed("text", &format!("voice_name:{}", x.id), "Name", &x.about, "Name", &x.name));
                own.push(button(&format!("voice_gone:{}", x.id), &format!("Delete “{}”", x.name), "Delete this voice for good?"));
            }
        }
    } else {
        first.push(says(&b.get_ext_voice_note()));
    }
    let mic = vec![choice("hearing", "Speech recognition", &format!("|{}", b.get_hearing_help()), picks(b.get_hearing_items()), &b.get_hearing()), switch("barge_in", "Interrupt by talking", "At the PC's microphone", b.get_barge_in())];
    out.push(page("media", "Pictures & voice", "pic", vec![section("", "", false, first), section("Picture settings", "Size, workflow and model", false, l), section("Speech settings", "Voice model, and when it reads aloud", false, v), section("Voice pre-prompt", "Tells models what each voice model can do", true, n), section("Your voices", "New ones are made on the PC", true, own), section("Microphone", "For dictation and talking", false, mic)]));

    // ---- tools ----
    let mut l = Vec::new();
    if b.get_ext_images() {
        l.push(switch("make", "Picture making", "Just ask for one in chat", b.get_ext_model_tools()));
    }
    l.push(switch("clock", "Clock and calculator", "Date, time and exact sums", b.get_ext_small_tools()));
    l.push(adv(switch("about_chat", "Chat self-info", "Lets the model see its own setup", b.get_ext_info_tool()), !b.get_ext_info_tool()));
    l.push(choice("perm_new", "Permissions", "For code and attached folders, in new chats|Read only: looks, but changes and runs nothing. Ask: shows you each change and all code first. Auto: runs code in an offline container and changes files (you can undo it), and asks before it deletes, goes online or runs code on the PC.", few(&[("read", "Read only"), ("ask", "Ask"), ("auto", "Auto")]), &b.get_perm_new()));
    let routes = b.get_route_options().iter().map(|o| json!({"id": o.as_str(), "name": o.as_str()})).collect();
    let engines = b.get_engine_options().iter().map(|o| json!({"id": o.as_str(), "name": o.as_str()})).collect();
    let mut w = vec![choice("engine", "Search with", &format!("|{}", b.get_engine_note()), engines, &b.get_engine())];
    if b.get_engine() == "My SearXNG" {
        w.push(typed("text", "searxng", "Address", "", "http://192.168.1.5:8080", &b.get_searxng()));
    }
    if b.get_engine() == "Search key" {
        w.push(says(&if b.get_search_key_for().is_empty() { "Add the key on the PC.".to_string() } else { format!("A {} key is saved.", b.get_search_key_for()) }));
    }
    if b.get_engine() != "Built-in" && b.get_search_can_fall_back() {
        w.push(switch("search_fallback", "Fall back to built-in", "When the one above doesn't work", b.get_search_fallback()));
    }
    w.push(choice("route", "Route", "", routes, &b.get_route()));
    if b.get_route() == "Proxy" {
        w.push(typed("text", "proxy", "Proxy", "", "socks5h://host:port", &b.get_proxy()));
    }
    if b.get_engine() != "Docker" && matches!(b.get_route().as_str(), "Tor" | "My VPN") {
        w.push(says(&format!("{} only works with Docker. Pick Direct or Proxy.", b.get_route())));
    } else if b.get_route() == "My VPN" {
        w.push(says(&if b.get_wireguard().is_empty() { "Choose the WireGuard file on the PC.".to_string() } else { format!("Uses {}", b.get_wireguard()) }));
    }
    let mut run = vec![sure(switch("run", "Run code", "Adds a Run button to code|A model's code can be wrong, or a web page can have tricked the model. Read it first.", b.get_run_on()), if b.get_run_on() { "" } else { "Code from a model can be dangerous. Read it before you run it. Turn this on?" })];
    if b.get_run_on() {
        let mut place = choice("run_where", "Where", "", few(&[("off", "In a container"), ("on", "On this PC")]), if b.get_run_pc() { "on" } else { "off" });
        if !b.get_run_pc() {
            place = sure(place, "On the PC, code runs as you: it can read, change and delete your files and use the internet. Go on?");
        }
        run.push(place);
        run.push(says(&b.get_run_state()));
        if !b.get_run_pc() {
            if b.get_run_no_image() && !b.get_run_busy() {
                run.push(button("run_get", "Get the image (about 45 MB)", "Download Python's official image to the PC?"));
            }
            run.push(switch("run_net", "Internet access", "For code that runs", b.get_run_net()));
            run.push(adv(typed("text", "run_image", "Image", "", "docker.io/library/python:3-slim", &b.get_run_image()), false));
        }
        run.push(switch("run_tool", "Models may run code", "To test what they wrote|Never for guests.", b.get_run_tool()));
        run.push(adv(choice("run_secs", "Time limit", "", few(&[("10", "10 seconds"), ("30", "30 seconds"), ("60", "1 minute"), ("300", "5 minutes")]), &b.get_run_secs()), false));
    }
    out.push(page("tools", "Tools", "globe", vec![section("Tool Use", "", false, l), section("Web search", "Sends only search words, never the chat", false, w), section("Code", "", false, run)]));

    // ---- extensions ----
    let mut more = vec![switch("subagents", "Subagents", "Models can give agents tasks", b.get_sub_on()), switch("html", "HTML preview", "Adds a Preview button on the PC", b.get_html_on())];
    if b.get_html_on() {
        more.push(adv(switch("html_net", "Previews go online", "Libraries, pictures, fonts", b.get_html_net()), b.get_html_net()));
    }
    if b.get_has_video() {
        more.push(switch("video", "Video input", "Models can watch videos you attach", b.get_video_on()));
    }
    if b.get_has_theater() {
        more.push(switch("theater", "Theater", "Two agents talk, you direct|Experimental.", b.get_theater_on()));
    }
    let mut plug = Vec::new();
    for p in b.get_plugin_items().iter() {
        if !p.error.is_empty() {
            plug.push(says(&format!("{}: {}", p.name, p.error)));
            continue;
        }
        plug.push(switch(&format!("plugin:{}", p.id), &p.name, &format!("{}|{}", p.note, p.runs), p.on));
        if b.get_plugin_pending() == p.id {
            plug.push(says(&b.get_plugin_pending_text()));
            plug.push(button("plugin_yes", "Turn on", ""));
            plug.push(button("plugin_no", "Cancel", ""));
        }
        if p.on {
            if p.tools {
                if !p.status.is_empty() {
                    plug.push(says(&p.status));
                }
                plug.push(choice(&format!("addon_who:{}", p.id), "Who may use it", "", picks(b.get_addon_who()), &p.who));
                if p.can_make {
                    plug.push(button(&format!("addon_make:{}", p.id), "Make an agent for it", ""));
                }
            }
            plug.push(switch(&format!("plugin_private:{}", p.id), "In private chats", "Also run in temporary chats", p.private));
        }
    }
    plug.push(button("plugins_reload", "Reload", ""));
    out.push(page("extensions", "Extensions", "plug", vec![section("", "", false, more), section("Plugins", "Programs that add commands, or tools for models", false, plug)]));

    out
}

fn pc_pages(ui: &ChatWindow) -> Vec<Value> {
    let b = ui.global::<Bridge>();
    let mut out = Vec::new();
    // ---- remote access ----
    let cut = "This page may lose its connection. Go on?";
    let mut l = vec![sure(switch("remote", "Over Tailscale", "QwkChat on your other devices", b.get_remote_on()), if b.get_remote_on() { cut } else { "" }), sure(switch("lan", "On my home network", "Without Tailscale", b.get_lan_on()), if b.get_lan_on() { cut } else { "" })];
    if b.get_lan_on() {
        l.push(sure(choice("lan_https", "Connection", "", few(&[("off", "Plain http"), ("on", "Encrypted (https)")]), if b.get_lan_https() { "on" } else { "off" }), cut));
    }
    let (mut fr, mut may) = (Vec::new(), Vec::new());
    let mut g = vec![switch("guests", "Guest mode", "Visitors get their own chat", b.get_guests())];
    if b.get_guests() {
        g.push(choice("guest_max", "Guests at once", "", few(&[("1", "1"), ("2", "2"), ("3", "3"), ("4", "4"), ("5", "5"), ("8", "8"), ("10", "10")]), &b.get_guest_max()));
        fr.push(sure(switch("friends", "Invite friends online", &format!("{}|Anyone with the link gets a guest chat, as set here. They can't sign in as you or see anything of yours. It also closes when QwkChat closes. Uses Tailscale Funnel.", if b.get_friends_busy() { "Opening…".into() } else if b.get_friends_note().is_empty() { "With an invite link, no Tailscale needed".into() } else { b.get_friends_note() }), b.get_friends_on()), if b.get_friends_on() { "" } else { "Open guest chats to the internet, for anyone who has the link?" }));
        if !b.get_friends_error().is_empty() {
            fr.push(says(&b.get_friends_error()));
        }
        if !b.get_friends_link().is_empty() {
            fr.push(item("copy", "friends_link", "Copy the invite link", "", json!(b.get_friends_link().as_str())));
            fr.push(choice("friends_hours", "Closes after", "", few(&[("1", "1 hour"), ("8", "8 hours"), ("24", "24 hours")]), &b.get_friends_hours()));
            fr.push(button("friends_new", "New link", "The old link stops working and everyone who used it leaves. Go on?"));
        }
        may.extend(b.get_guest_models().iter().map(|m| switch(&format!("guest_model:{}", m.id), &m.name, &m.note, m.on)));
        may.extend(b.get_guest_agents().iter().map(|m| switch(&format!("guest_agent:{}", m.id), &m.name, &m.note, m.on)));
    }
    let mut p = Vec::new();
    if b.get_remote_on() {
        p.push(sure(choice("remote_own", "Who can pair", "", few(&[("on", "Only my devices"), ("off", "Anyone on my tailnet")]), if b.get_remote_own() { "on" } else { "off" }), ""));
        p.push(adv(sure(choice("remote_https", "Address", "", few(&[("on", "HTTPS at /qchat"), ("off", "Plain http")]), if b.get_remote_https() { "on" } else { "off" }), cut), !b.get_remote_https()));
    }
    p.push(sure(choice("code_mode", "Pairing code", "", few(&[("New each start", "New each start"), ("My own code", "My own code"), ("Off", "Off")]), &b.get_code_mode()), "Devices have to sign in again. Go on?"));
    if b.get_code_mode() == "My own code" {
        p.push(typed("secret", "own_code", "New code", if b.get_own_code_weak() { "The one set is easy to guess" } else { "" }, "digits", ""));
    }
    out.push(page("remote", "Remote access", "phone", vec![section("", "", false, l), section("Guest mode", "", false, g), section("What guests may use", "Models and agents", false, may), section("Friends", "", false, fr), section("Pairing", "Code, and who may", false, p)]));

    // ---- display ----
    let zoom = std::iter::once(("auto", "Automatic")).chain([("90", "90%"), ("100", "100%"), ("110", "110%"), ("125", "125%"), ("140", "140%"), ("160", "160%")]).collect::<Vec<_>>();
    out.push(page("display", "Display", "sun", vec![
        section("Everywhere", "Light or dark follows this device", false, vec![choice("color", "Color", "", look::THEMES.iter().map(|t| json!({"id": t.0, "name": t.1})).collect(), &b.get_theme()), choice("app_icon", "App icon", "", b.get_app_icons().iter().map(|i| json!({"id": i.id.as_str(), "name": i.name.as_str()})).collect(), &b.get_app_icon())]),
        section("The PC's window", "", false, vec![
            choice("theme", "Light or dark", "", few(&[("", if cfg!(windows) { "Like Windows" } else { "Like the desktop" }), ("light", "Light"), ("dark", "Dark")]), &b.get_theme_mode()),
            choice("zoom", "Size", "", few(&zoom), &b.get_zoom()),
            choice("font", "Font", "", picks(b.get_fonts()), &b.get_font()),
            adv(choice("code_font", "Code font", "", picks(b.get_mono_fonts()), &b.get_mono_font()), !b.get_mono_font().is_empty()),
            button("updates", "Check for updates", ""),
            says(&format!("Version {}", b.get_version())),
        ]),
    ]));
    out
}

/// The agent that's open in the editor (the same editor as the window's).
fn editor(ui: &ChatWindow) -> Value {
    let b = ui.global::<Bridge>();
    let (new, default) = (b.get_ed_id() == "new", b.get_ed_default());
    let mut l = Vec::new();
    if new {
        let mut from = few(&[("", "Nothing")]);
        from.extend(picks(b.get_all_agents()));
        l.push(choice("ed_from", "Start from", "", from, &b.get_ed_from()));
    }
    if !default {
        l.push(typed("text", "ed_name", "Name", "", "Name", &b.get_ed_name()));
        l.push(adv(switch("ed_sub", "Use as a subagent", "Models can give it tasks", b.get_ed_sub()), b.get_sub_on() || b.get_ed_sub()));
        if b.get_ed_sub() {
            l.push(typed("text", "ed_about", "When to use it", "The calling model reads this", "e.g. checks facts", &b.get_ed_about()));
        }
    }
    l.push(typed("long", "ed_instructions", "Instructions", "", "Its role, its tone, what to do and avoid…", &b.get_ed_instructions()));
    let (mut m, mut av) = (Vec::new(), Vec::new());
    if !default {
        let mut models = few(&[("", "The chat's model")]);
        models.extend(picks(b.get_model_items()).into_iter().filter(|x| x["id"] != ""));
        m.push(choice("ed_model", "Model", "", models, &b.get_ed_model()));
        for s in b.get_ed_switches().iter() {
            m.push(choice(&format!("ed_switch:{}", s.key), &s.label, &format!("|{}", s.help), s.options.iter().map(|o| json!({"id": o.as_str(), "name": o.as_str()})).collect(), &s.value));
        }
        m.push(choice("ed_thinking", "Thinking", "", picks(b.get_ed_thinking_items()), &b.get_ed_thinking()));
        av.push(choice("ed_image_model", "Pictures", "", picks(b.get_ed_image_items()), &b.get_ed_image_model()));
        av.push(choice("ed_voice_model", "Voice model", "", picks(b.get_ed_voice_items()), &b.get_ed_voice_model()));
        av.push(choice("ed_voice_name", "Voice", "", picks(b.get_ed_voice_picks()), &b.get_ed_voice_name()));
        av.push(typed("text", "ed_voice_style", if b.get_ed_voice_name().is_empty() { "Sounds like" } else { "Delivery" }, "", "e.g. warm, slower", &b.get_ed_voice_style()));
        av.push(switch("ed_knows_voice", "Voice pre-prompt", "|Its chats' system prompt gets the voice's instructions, and it can make clips when you ask.", b.get_ed_knows_voice()));
    }
    l.push(choice("ed_place", "Kept in", "", picks(b.get_ed_places()), &b.get_ed_place()));
    let s = if default { Vec::new() } else { sampling("ed:", [b.get_ed_temp(), b.get_ed_top_p(), b.get_ed_top_k(), b.get_ed_min_p(), b.get_ed_repeat(), b.get_ed_presence(), b.get_ed_max_tokens()]) };
    let set = s.iter().any(|x| x["value"].as_str().is_some_and(|v| !v.is_empty()));
    let s = s.into_iter().map(|x| adv(x, set)).collect();
    let mut v = page("editor", if new { "New agent" } else { "" }, "agent", vec![section("", "", false, l), section("Model", "Which one, and how much it thinks", false, m), section("Pictures and voice", "What it makes and speaks with", false, av), section("Sampling", "How it picks its words", true, s)]);
    if !new {
        v["name"] = json!(b.get_ed_name().as_str());
    }
    v["gone"] = json!(!new && !default);
    v
}

/// The item the page was offered under this key, and whether it's about this PC.
fn offered(ui: &ChatWindow, key: &str) -> Option<(Value, bool)> {
    let find = |l: Vec<Value>| l.iter().flat_map(|p| p["sections"].as_array().into_iter().flatten()).flat_map(|s| s["items"].as_array().into_iter().flatten()).find(|i| i["key"] == key && !key.is_empty()).cloned();
    let mut all = pages(ui);
    all.push(json!({"sections": [chat(ui)]}));
    if !ui.global::<Bridge>().get_ed_id().is_empty() {
        all.push(editor(ui));
    }
    find(all).map(|i| (i, false)).or_else(|| {
        let m = window(WINDOW)?;
        find(within(WINDOW, || pc_pages(&m))).map(|i| (i, true))
    })
}

fn press(seat: u32, ui: &ChatWindow, key: &str) -> Result<(), String> {
    let (_, pc) = offered(ui, key).filter(|i| i.0["kind"] == "button").ok_or("That isn't there any more.")?;
    if pc {
        let m = window(WINDOW).ok_or("The PC's window is closing.")?;
        within(WINDOW, || press_it(&m, key));
    } else {
        within(seat, || press_it(ui, key));
    }
    Ok(())
}

fn press_it(ui: &ChatWindow, key: &str) {
    let b = ui.global::<Bridge>();
    let (what, id) = key.split_once(':').unwrap_or((key, ""));
    match what {
        "mf_drop" => b.invoke_drop_model_folder(id.into()),
        "dir_drop" => b.invoke_remove_dir(id.parse().unwrap_or(-1)),
        "profile_gone" => b.invoke_remove_profile(id.into()),
        "profiles_reload" => b.invoke_reload_profiles(),
        "note_reset" => b.invoke_reset_note(b.get_note_part()),
        "voice_gone" => b.invoke_delete_voice(id.into()),
        "run_get" => b.invoke_get_run_image(),
        "addon_make" => b.invoke_make_addon_agent(id.into()),
        "plugin_yes" => b.invoke_confirm_plugin_on(),
        "plugin_no" => b.invoke_cancel_plugin_on(),
        "plugins_reload" => b.invoke_reload_plugins(),
        "updates" => b.invoke_check_updates(),
        "friends_new" => b.invoke_new_friends_link(),
        _ => {}
    }
}

fn set(seat: u32, ui: &ChatWindow, key: &str, value: &Value, safe: bool) -> Result<(), String> {
    if let ("advanced", Some(on)) = (key, value.as_bool()) {
        within(seat, || ui.global::<Bridge>().invoke_set_advanced(on));
        return Ok(());
    }
    // (only what the page was offered, and only a value it could pick)
    let (item, pc) = offered(ui, key).ok_or("That can't be changed right now.")?;
    if pc {
        let m = window(WINDOW).ok_or("The PC's window is closing.")?;
        return within(WINDOW, || set_it(&m, key, &item, value, safe));
    }
    within(seat, || set_it(ui, key, &item, value, safe))
}

fn set_it(ui: &ChatWindow, key: &str, item: &Value, value: &Value, safe: bool) -> Result<(), String> {
    let kind = item["kind"].as_str().unwrap_or("");
    let on = value.as_bool();
    let text = value.as_str().unwrap_or("");
    match kind {
        "switch" if on.is_none() => return Err("That isn't on or off.".into()),
        "choice" if !item["options"].as_array().is_some_and(|o| o.iter().any(|x| x["id"] == text)) => return Err("That isn't one of the choices.".into()),
        "button" | "says" | "copy" => return Err("That can't be set.".into()),
        "secret" if !safe => return Err(PLAIN.into()),
        _ => {}
    }
    let on = on.unwrap_or(false);
    let yes = text == "on";
    let word = if on { "on" } else { "off" };
    let b = ui.global::<Bridge>();
    let (what, id) = key.split_once(':').unwrap_or((key, ""));
    let v = || slint::SharedString::from(text);
    match what {
        "chat_agent" => b.invoke_pick_agent(v()),
        "chat_voice" => b.invoke_set_chat_voice(v()),
        "chat_voice_model" => b.invoke_set_chat_voice_model(v()),
        "thinking_cap" => b.invoke_set_thinking_cap(v()),
        // models
        "default_model" => b.invoke_set_default_model(v()),
        "autostart" => b.invoke_set_preload(on),
        "autostart_secs" => b.invoke_set_preload_secs(v()),
        "opt_model" => b.invoke_show_model_options(v()),
        "opt_switch" => b.invoke_set_opt_switch(id.into(), on),
        "opt" => {
            let t = text.trim().replace(',', ".");
            let mut ok = false;
            crate::app(|a| {
                let m = a.opt_model.clone();
                ok = choices::set_sampling(a, &m, id, &t);
                choices::sync_options(a);
            });
            if !ok {
                return Err(format!("{} can't be “{}”.", item["name"].as_str().unwrap_or("That"), t.chars().take(20).collect::<String>()));
            }
        }
        "pin" => {
            if item["value"] != on {
                b.invoke_pin_model(id.into());
            }
        }
        "place" => b.invoke_place_model(id.into(), v()),
        "mf_add" => b.invoke_add_model_folder(v()),
        "mf_name" => b.invoke_rename_model_folder(id.into(), v()),
        "profile" => b.invoke_set_profile_on(id.into(), on),
        "gateway" => b.invoke_set_use_gateway(on),
        // pictures and voice
        "pictures" => b.invoke_set_ext_images(on),
        "image_model" => b.invoke_set_image_model(v()),
        "picture_size" => b.invoke_set_image_size(v()),
        "workflow" => b.invoke_set_image_workflow(v()),
        "edit_workflow" => b.invoke_set_edit_workflow(v()),
        "before_on" => b.invoke_set_before(on, b.get_before()),
        "before" => {
            b.set_before(v());
            b.invoke_set_before(b.get_before_on(), v());
        }
        "speech" => b.invoke_set_ext_voice(on),
        "voice_model" => b.invoke_set_voice_model(v()),
        "voice" => b.invoke_set_default_voice(v()),
        "voice_style" => {
            b.set_ext_voice_style(v());
            b.invoke_set_voice_style(v());
        }
        "read_aloud" => b.invoke_set_auto_read(on),
        "live_voice" => b.invoke_set_live_voice(on),
        "note_part" => b.invoke_pick_note(v()),
        "note_text" => {
            b.set_note_text(v());
            b.invoke_set_note(b.get_note_part(), v());
        }
        "voice_name" => b.invoke_rename_voice(id.into(), v()),
        "hearing" => b.invoke_set_hearing(v()),
        "barge_in" => b.invoke_set_barge_in(on),
        // tools
        "make" => b.invoke_set_model_tools(on),
        "clock" => b.invoke_set_small_tools(on),
        "about_chat" => b.invoke_set_info_tool(on),
        "engine" => b.invoke_set_engine(v()),
        "search_fallback" => b.invoke_set_search_fallback(on),
        "searxng" => {
            b.set_searxng(v());
            b.invoke_set_searxng(v());
            b.invoke_use_searxng();
        }
        "route" => b.invoke_set_route(v()),
        "proxy" => {
            b.set_proxy(v());
            b.invoke_set_proxy(v());
        }
        // extensions
        "subagents" | "run" | "html" => b.invoke_set_run(what.into(), word.into()),
        "run_net" | "run_tool" => b.invoke_set_run(what[4..].into(), word.into()),
        "perm_new" => b.invoke_set_run("perm".into(), v()),
        "perm" => b.invoke_set_perm(v()),
        "run_where" => b.invoke_set_run("pc".into(), v()),
        "run_secs" | "run_image" => b.invoke_set_run(what[4..].into(), v()),
        "html_net" => b.invoke_set_run("html-net".into(), word.into()),
        "video" => b.invoke_set_video_on(on),
        "theater" => b.invoke_set_theater_on(on),
        "addon_who" => b.invoke_set_addon_who(id.into(), v()),
        "plugin" => {
            if on {
                b.invoke_ask_plugin_on(id.into());
            } else {
                b.invoke_set_plugin_off(id.into());
            }
        }
        "plugin_private" => b.invoke_set_plugin_private(id.into(), on),
        // remote access
        "remote" => b.invoke_set_remote(on),
        "lan" => b.invoke_set_lan(on),
        "lan_https" => b.invoke_set_lan_https(yes),
        "guests" => b.invoke_set_guests(on),
        "friends" => b.invoke_set_friends(on),
        "friends_hours" => b.invoke_set_friends_hours(v()),
        "guest_max" => b.invoke_set_guest_max(v()),
        "guest_model" => b.invoke_guest_may(false, id.into(), on),
        "guest_agent" => b.invoke_guest_may(true, id.into(), on),
        "remote_own" => b.invoke_set_remote_own(yes),
        "remote_https" => b.invoke_set_remote_https(yes),
        "code_mode" => b.invoke_set_code_mode(v()),
        "own_code" => {
            if !b.invoke_set_own_code(v()) {
                return Err(b.get_own_code_error().to_string());
            }
        }
        // display
        "color" => b.invoke_pick_theme(v()),
        "app_icon" => b.invoke_set_app_icon(v()),
        "theme" => b.invoke_set_theme(v()),
        "zoom" => b.invoke_set_zoom(v()),
        "font" => b.invoke_set_font(v()),
        "code_font" => b.invoke_set_mono_font(v()),
        // the agent editor
        "ed_from" => b.invoke_copy_agent(v()),
        "ed_name" => b.set_ed_name(v()),
        "ed_sub" => b.set_ed_sub(on),
        "ed_about" => b.set_ed_about(v()),
        "ed_instructions" => b.set_ed_instructions(v()),
        "ed_model" => b.invoke_set_ed_model(v()),
        "ed_switch" => b.invoke_set_ed_switch(id.into(), v()),
        "ed_thinking" => b.set_ed_thinking(v()),
        "ed_image_model" => {
            b.set_ed_image_model(v());
            b.invoke_ed_media_picked();
        }
        "ed_voice_model" => {
            b.set_ed_voice_model(v());
            b.invoke_ed_media_picked();
        }
        "ed_voice_name" => b.set_ed_voice_name(v()),
        "ed_voice_style" => b.set_ed_voice_style(v()),
        "ed_knows_voice" => b.set_ed_knows_voice(on),
        "ed_place" => b.set_ed_place(v()),
        "ed" => {
            let t = slint::SharedString::from(text.trim().replace(',', "."));
            match id {
                "temperature" => b.set_ed_temp(t),
                "top_p" => b.set_ed_top_p(t),
                "top_k" => b.set_ed_top_k(t),
                "min_p" => b.set_ed_min_p(t),
                "repeat_penalty" => b.set_ed_repeat(t),
                "presence_penalty" => b.set_ed_presence(t),
                _ => b.set_ed_max_tokens(t),
            }
        }
        _ => {}
    }
    Ok(())
}
