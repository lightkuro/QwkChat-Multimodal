//! Folders in the saved-chats list: their rows, the sheet that makes, changes and unlocks them, and moving chats.
//! Keeping and encrypting them is [`crate::vault`]'s.

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::secure::SecureText;
use crate::session::{ChatId, Mode, now_secs};
use crate::store::{ChatStore, ChatSummary};
use crate::vault::{Folder, Vault};
use crate::{App, Bridge, ChatItem, PickItem, banner, busy, flash, parse_id, refresh_status, reset_chat, save_current, when};

/// The shortest password a locked folder takes.
pub const MIN_PASSWORD: usize = 4;

fn chats_word(n: usize) -> String {
    match n {
        0 => "empty".into(),
        1 => "1 item".into(),
        n => format!("{n} items"),
    }
}

/// The list as shown on a page: folders with what's in the open ones, then the rest.
/// `draft`: the chat on screen when it's still empty, so not saved yet, and the folder it will go in.
fn rows(folders: &[(Folder, bool, usize)], chats: &[ChatSummary], shown: &dyn Fn(u64) -> bool, current: ChatId, draft: Option<(u64, &str)>) -> Vec<ChatItem> {
    let hex = |f: u64| if f == 0 { Default::default() } else { slint::SharedString::from(format!("{f:016x}")) };
    let new = |f: u64| draft.filter(|d| d.0 == f).map(|(_, name)| ChatItem { title: name.into(), when: "nothing sent yet".into(), current: true, draft: true, inside: f != 0, folder_id: hex(f), ..Default::default() });
    let chat = |c: &ChatSummary, inside: bool| ChatItem {
        id: format!("{:016x}", c.id.0).into(),
        title: if c.title.is_empty() { "Chat".into() } else { c.title.as_str().into() },
        when: when(c.updated).into(),
        current: c.id == current,
        inside,
        folder_id: hex(c.folder),
        ..Default::default()
    };
    let mut out = Vec::new();
    for (f, open, sealed) in folders {
        let inside: Vec<&ChatSummary> = chats.iter().filter(|c| c.folder == f.id).collect();
        let expanded = *open && shown(f.id);
        out.push(ChatItem {
            id: format!("{:016x}", f.id).into(),
            title: f.name.as_str().into(),
            when: if *open { chats_word(inside.len()) } else { format!("locked · {}", chats_word(*sealed)) }.into(),
            folder: true,
            open: expanded,
            lock: match (f.locked(), open) { (false, _) => "", (true, true) => "open", (true, false) => "locked" }.into(),
            ..Default::default()
        });
        if expanded {
            out.extend(new(f.id));
            out.extend(inside.into_iter().map(|c| chat(c, true)));
            if let Some(l) = out.last_mut().filter(|l| l.inside) {
                l.last = true;
            }
        }
    }
    out.extend(new(0));
    out.extend(chats.iter().filter(|c| c.folder == 0).map(|c| chat(c, false)));
    out
}

/// Fill the list on the left (only what belongs to the page shown).
pub fn refresh(a: &mut App) {
    let items = match &a.vault {
        Some(v) => {
            let all = v.list();
            a.made_sets = [crate::Compose::Picture, crate::Compose::Speech].map(|k| all.iter().any(|c| c.kind == k));
            let chats: Vec<ChatSummary> = all.into_iter().filter(|c| c.kind == a.session.compose).collect();
            let folders: Vec<(Folder, bool, usize)> = v
                .folders()
                .iter()
                .map(|f| {
                    let open = v.folder_open(f.id);
                    (f.clone(), open, if open { 0 } else { v.locked_count(f.id) })
                })
                .collect();
            let name = match a.session.compose { crate::Compose::Chat => "New chat", crate::Compose::Picture => "New pictures", crate::Compose::Speech => "New clips" };
            let draft = a.session.is_empty().then_some((a.session.folder, name));
            rows(&folders, &chats, &|id| a.seat != 0 || a.folders_shown.contains(&id), a.session.id, draft)
        }
        None => Vec::new(),
    };
    let b = a.ui.global::<Bridge>();
    b.set_chats(ModelRc::new(VecModel::from(items)));
    // (the top bar shows the open one's title)
    let open = a.vault.is_some() && !a.session.is_empty();
    b.set_chat_id(if open { format!("{:016x}", a.session.id.0) } else { String::new() }.into());
    b.set_chat_title(if open { a.session.title() } else { String::new() }.into());
}

fn id_of(s: &str) -> u64 {
    parse_id(s).map(|c| c.0).unwrap_or(0)
}

/// Open the folder sheet: "new", "edit", "unlock", "move" or "delete" ("" closes it).
fn sheet(a: &App, mode: &str, id: &str) {
    let b = a.ui.global::<Bridge>();
    b.set_fs_error("".into());
    b.set_fs_id(id.into());
    b.set_fs_mode(mode.into());
    #[cfg(any(debug_assertions, feature = "trace"))]
    crate::trace_line(format!("[folder] sheet: {mode}"));
}

pub fn close_sheet(a: &mut App) {
    sheet(a, "", "");
}

/// A click on a folder: show or hide what's in it, asking for its password first when it's locked.
pub fn toggle(a: &mut App, id: &str) {
    let f = id_of(id);
    let Some(v) = &a.vault else { return };
    let Some(folder) = v.folder(f) else { return };
    if !v.folder_open(f) {
        a.ui.global::<Bridge>().set_fs_name(folder.name.as_str().into());
        sheet(a, "unlock", id);
        return;
    }
    if !a.folders_shown.remove(&f) {
        a.folders_shown.insert(f);
    }
    refresh(a);
}

pub fn edit(a: &mut App, id: &str) {
    let b = a.ui.global::<Bridge>();
    let (name, agent, lock) = match a.vault.as_ref().and_then(|v| v.folder(id_of(id)).map(|f| (f, v.folder_open(f.id)))) {
        Some((f, open)) => (f.name.clone(), f.agent.clone(), match (f.locked(), open) { (false, _) => "", (true, true) => "open", _ => "locked" }),
        None => (String::new(), String::new(), ""),
    };
    // "" stands for Default, whose id the agents list has
    let of = id_of(id);
    let picks: Vec<PickItem> = a.agents.usable(of).map(|g| PickItem { id: g.id.as_str().into(), name: g.name.as_str().into(), note: if g.folder != 0 { "this folder's own".into() } else { "".into() } }).collect();
    b.set_fs_agents(ModelRc::new(VecModel::from(picks)));
    let known = a.agents.get(&agent).map(|g| g.id.clone()).unwrap_or_else(|| a.agents.for_chat("").id.clone());
    b.set_fs_name(name.into());
    b.set_fs_agent(known.into());
    b.set_fs_lock(lock.into());
    sheet(a, if id.is_empty() { "new" } else { "edit" }, id);
}

/// What's wrong with a password for a folder, if anything.
fn password_problem(p1: &str, p2: &str) -> Option<String> {
    if p1.chars().count() < MIN_PASSWORD {
        return Some(format!("Use at least {MIN_PASSWORD} characters."));
    }
    (p1 != p2).then(|| "The two passwords don't match.".to_string())
}

/// Save the sheet: name, default agent, and a new password when one was typed.
pub fn save(a: &mut App, name: &str, agent: &str, p1: &str, p2: &str) {
    let b = a.ui.global::<Bridge>();
    let id = b.get_fs_id().to_string();
    let name = name.trim();
    let problem = if name.is_empty() {
        Some("Give the folder a name.".to_string())
    } else if p1.is_empty() && p2.is_empty() {
        None
    } else {
        password_problem(p1, p2)
    };
    #[cfg(any(debug_assertions, feature = "trace"))]
    crate::trace_line(format!("[folder] save: {} {} {} letters: {}", name.chars().count(), p1.chars().count(), p2.chars().count(), problem.as_deref().unwrap_or("ok")));
    if let Some(p) = problem {
        b.set_fs_error(p.into());
        return;
    }
    let agent = if a.agents.get(agent).is_none_or(|g| g.is_default()) { "" } else { agent };
    // (a chat open in it is sealed with the rest)
    save_current(a);
    let Some(v) = a.vault.as_mut() else { return };
    let r = v.put_folder((!id.is_empty()).then(|| id_of(&id)), name, agent).and_then(|f| {
        if !p1.is_empty() {
            v.set_folder_password(f, Some(p1))?;
        }
        Ok(f)
    });
    match r {
        Ok(f) => {
            a.folders_shown.insert(f);
            close_sheet(a);
            flash(a, if p1.is_empty() { "Folder saved" } else { "Folder locked with a password. It stays open until you press its padlock or close QwkChat." });
        }
        Err(e) => a.ui.global::<Bridge>().set_fs_error(e.to_string().into()),
    }
    refresh(a);
}

pub fn remove_password(a: &mut App) {
    let f = id_of(&a.ui.global::<Bridge>().get_fs_id());
    save_current(a);
    let Some(v) = a.vault.as_mut() else { return };
    match v.set_folder_password(f, None) {
        Ok(()) => {
            close_sheet(a);
            flash(a, "The folder isn't locked anymore");
        }
        Err(e) => a.ui.global::<Bridge>().set_fs_error(e.to_string().into()),
    }
    refresh(a);
}

pub fn unlock(a: &mut App, pass: &str) {
    let b = a.ui.global::<Bridge>();
    let id = id_of(&b.get_fs_id());
    let Some(f) = a.vault.as_ref().and_then(|v| v.folder(id)).cloned() else { return };
    if pass.is_empty() || b.get_working() {
        return;
    }
    b.set_fs_error("".into());
    b.set_working(true);
    let pass = SecureText::from_str(pass);
    // (slow on purpose, so passwords can't be tried fast: off the window's thread)
    crate::seats::spawn(move || {
        let key = Vault::folder_key(&f, pass.as_str());
        drop(pass);
        crate::later(move |a| {
            a.ui.global::<Bridge>().set_working(false);
            // (locked meanwhile: the key is dropped)
            let Some(v) = a.vault.as_mut() else { return };
            match key.and_then(|k| v.take_key(id, k)) {
                Ok(()) => {
                    a.folders_shown.insert(id);
                    crate::choices::load_folder_agents(a, id);
                    crate::choices::sync_agents(a);
                    close_sheet(a);
                }
                Err(crate::vault::VaultError::WrongPassphrase) => a.ui.global::<Bridge>().set_fs_error("That password is wrong.".into()),
                Err(e) => a.ui.global::<Bridge>().set_fs_error(e.to_string().into()),
            }
            refresh(a);
        });
    });
}

/// Lock an open folder again: its key and any chat of it on screen are forgotten.
pub fn lock(a: &mut App, id: &str) {
    let f = id_of(id);
    if a.session.folder == f {
        if busy(a) {
            flash(a, "Wait for this to finish (or stop it) first");
            return;
        }
        save_current(a);
        reset_chat(a);
        banner(a, "", "");
        crate::secure::forget_clipboard();
    }
    for s in a.parked.iter_mut().filter(|s| s.folder == f) {
        s.folder = 0;
    }
    if let Some(v) = a.vault.as_mut() {
        v.close_folder(f);
    }
    // (one of its agents may be open in the editor)
    crate::choices::cancel_agent(a);
    a.agents.drop_folder(f);
    crate::voices::stop(a);
    crate::voices::drop_sealed(a, f);
    a.voices.designed.lock().unwrap().clear();
    crate::choices::sync_agents(a);
    a.folders_shown.remove(&f);
    flash(a, "Folder locked");
    refresh(a);
    refresh_status(a);
}

pub fn ask_delete(a: &mut App) {
    let id = a.ui.global::<Bridge>().get_fs_id().to_string();
    let f = id_of(&id);
    let Some(v) = &a.vault else { return };
    let Some(folder) = v.folder(f) else { return };
    let text = if v.folder_open(f) {
        format!("Delete the folder “{}”? What's in it stays, outside any folder{}, its agents and voices too.", folder.name, if folder.locked() { " and no longer locked" } else { "" })
    } else {
        format!("Delete the folder “{}” and everything in it ({}) for good? Without its password nobody can read them.", folder.name, chats_word(v.locked_count(f)))
    };
    a.ui.global::<Bridge>().set_fs_text(text.into());
    sheet(a, "delete", &id);
}

pub fn delete(a: &mut App) {
    let f = id_of(&a.ui.global::<Bridge>().get_fs_id());
    save_current(a);
    // an open folder's agents aren't lost with it: they go to the other agents, encrypted if the vault is
    let out: Vec<_> = a.agents.list.iter().filter(|g| f != 0 && g.folder == f).cloned().collect();
    let moved = !out.is_empty();
    for mut g in out {
        (g.folder, g.vault) = (0, true);
        a.agents.put(g);
    }
    if moved {
        if let Err(e) = crate::choices::store_agents(a) {
            a.ui.global::<Bridge>().set_fs_error(format!("Its agents couldn't be moved out ({e}), so the folder stays.").into());
            return;
        }
        crate::choices::sync_agents(a);
    }
    if a.vault.as_ref().is_some_and(|v| v.folder_open(f)) {
        if let Err(e) = crate::voices::leave_folder(a, f) {
            a.ui.global::<Bridge>().set_fs_error(format!("Its voices couldn't be moved out ({e}), so the folder stays.").into());
            return;
        }
    }
    let Some(v) = a.vault.as_mut() else { return };
    match v.delete_folder(f) {
        Ok(()) => {
            if a.session.folder == f {
                a.session.folder = 0;
            }
            for s in a.parked.iter_mut().filter(|s| s.folder == f) {
                s.folder = 0;
            }
            a.folders_shown.remove(&f);
            close_sheet(a);
            crate::voices::drop_sealed(a, f);
            crate::voices::load_sealed(a, 0);
            flash(a, "Folder deleted");
        }
        Err(e) => a.ui.global::<Bridge>().set_fs_error(e.to_string().into()),
    }
    refresh(a);
}

/// Pick a folder for a chat.
pub fn ask_move(a: &mut App, chat: &str) {
    let Some(id) = parse_id(chat) else { return };
    let Some(v) = &a.vault else { return };
    let Some(c) = v.list().into_iter().find(|c| c.id == id) else { return };
    let mut items = vec![PickItem { id: "".into(), name: "No folder".into(), note: "".into() }];
    for f in v.folders() {
        items.push(PickItem {
            id: format!("{:016x}", f.id).into(),
            name: f.name.as_str().into(),
            note: if v.folder_open(f.id) { "" } else { "locked: unlock it first" }.into(),
        });
    }
    let b = a.ui.global::<Bridge>();
    b.set_fs_folders(ModelRc::new(VecModel::from(items)));
    b.set_fs_text(c.title.into());
    b.set_fs_current(if c.folder == 0 { "".into() } else { format!("{:016x}", c.folder).into() });
    sheet(a, "move", chat);
}

pub fn move_to(a: &mut App, folder: &str) {
    let Some(chat) = parse_id(&a.ui.global::<Bridge>().get_fs_id()) else { return };
    let f = id_of(folder);
    if chat == a.session.id {
        save_current(a);
    }
    let Some(v) = a.vault.as_mut() else { return };
    if !v.folder_open(f) {
        a.ui.global::<Bridge>().set_fs_error("That folder is locked: click it in the list to unlock it first.".into());
        return;
    }
    match v.move_chat(chat, f) {
        Ok(()) => {
            if chat == a.session.id {
                a.session.folder = f;
                if a.agents.get(&a.session.agent).is_some_and(|g| g.folder != 0 && g.folder != f) {
                    a.session.agent.clear();
                }
                crate::choices::sync_agents(a);
            }
            if f != 0 {
                a.folders_shown.insert(f);
            }
            close_sheet(a);
        }
        Err(e) => a.ui.global::<Bridge>().set_fs_error(e.to_string().into()),
    }
    refresh(a);
}

/// A chat was dragged onto a folder (or taken out of one: "").
pub fn drop_chat(a: &mut App, chat: &str, folder: &str) {
    a.ui.global::<Bridge>().set_fs_id(chat.into());
    let f = id_of(folder);
    let (open, name) = match &a.vault {
        Some(v) => (v.folder_open(f), v.folder(f).map(|x| x.name.clone())),
        None => return,
    };
    if !open {
        flash(a, &format!("“{}” is locked: unlock it first, then move the chat there", name.unwrap_or_default()));
        return;
    }
    move_to(a, folder);
    let e = a.ui.global::<Bridge>().get_fs_error();
    if e.is_empty() {
        flash(a, &match name { Some(n) => format!("Moved to “{n}”"), None => "Taken out of its folder".to_string() });
    } else {
        banner(a, "error", &e);
    }
}

/// The sheet that asks for a chat's title.
pub fn ask_rename(a: &mut App, chat: &str) {
    let Some(id) = parse_id(chat) else { return };
    let Some(c) = a.vault.as_ref().and_then(|v| v.list().into_iter().find(|c| c.id == id)) else { return };
    a.ui.global::<Bridge>().set_fs_name(c.title.into());
    sheet(a, "rename", chat);
}

pub fn rename(a: &mut App, name: &str) {
    let Some(id) = parse_id(&a.ui.global::<Bridge>().get_fs_id()) else { return };
    let name: String = name.trim().chars().take(120).collect();
    if id == a.session.id {
        a.session.name = name.clone();
        save_current(a);
    }
    let Some(v) = a.vault.as_mut() else { return };
    match v.rename_chat(id, &name) {
        Ok(()) => close_sheet(a),
        Err(e) => a.ui.global::<Bridge>().set_fs_error(e.to_string().into()),
    }
    refresh(a);
    a.remote_dirty = true;
}

pub fn ask_delete_this(a: &mut App, folder: &str) {
    a.ui.global::<Bridge>().set_fs_id(folder.into());
    ask_delete(a);
}

/// A new chat in a folder, with the folder's agent.
pub fn new_chat_in(a: &mut App, folder: &str) {
    if a.mode != Mode::Saved || busy(a) {
        flash(a, "Wait for the reply to finish (or stop it) first");
        return;
    }
    let f = id_of(folder);
    let Some(v) = &a.vault else { return };
    if !v.folder_open(f) {
        toggle(a, folder);
        return;
    }
    crate::new_chat_at(a, f);
}

/// The chat that was just begun belongs in this folder, with the folder's agent.
pub fn stay_in(a: &mut App, f: u64) {
    let Some(agent) = a.vault.as_ref().filter(|v| v.folder_open(f)).and_then(|v| v.folder(f)).map(|x| x.agent.clone()) else { return };
    a.session.folder = f;
    a.session.created = now_secs();
    a.folders_shown.insert(f);
    if !agent.is_empty() {
        crate::choices::pick_agent(a, &agent);
    }
    // (the folder's own agents are for its chats)
    crate::choices::sync_agents(a);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Compose;

    #[test]
    fn passwords_of_any_length_from_four() {
        assert!(password_problem("abc", "abc").is_some());
        assert!(password_problem("abcd", "abce").is_some());
        assert_eq!(password_problem("1234", "1234"), None);
        assert_eq!(password_problem("äöüß", "äöüß"), None, "characters, not bytes");
        let long = "x".repeat(5000);
        assert_eq!(password_problem(&long, &long), None);
    }

    #[test]
    fn the_list() {
        let dir = std::env::temp_dir().join(format!("qwenchat-folders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut v = Vault::create(&dir, crate::vault::Protection::None, None).unwrap();
        let (b, w) = (v.put_folder(None, "Books", "").unwrap(), v.put_folder(None, "Work", "").unwrap());
        v.set_folder_password(w, Some("1234")).unwrap();
        let c = |id: u64, title: &str, folder: u64| ChatSummary { id: ChatId(id), title: title.into(), mode: Mode::Saved, messages: 1, updated: 0, folder, kind: Compose::Chat };
        let chats = [c(1, "one", 0), c(2, "two", b), c(3, "", b), c(4, "secret", w)];
        let folder = |id: u64| v.folder(id).unwrap().clone();
        let show = |work_open: bool, shown: &[u64]| {
            let chats: Vec<ChatSummary> = chats.iter().filter(|c| work_open || c.folder != w).cloned().collect();
            rows(&[(folder(b), true, 0), (folder(w), work_open, 1)], &chats, &|id| shown.contains(&id), ChatId(2), None)
                .iter()
                .map(|r| format!("{}{}|{}|{}{}", if r.inside { "  " } else { "" }, r.title, if r.folder { r.when.as_str() } else { "" }, r.lock, if r.current { "*" } else { "" }))
                .collect::<Vec<_>>()
        };
        assert_eq!(show(false, &[b, w]), ["Books|2 items|", "  two||*", "  Chat||", "Work|locked · 1 item|locked", "one||"], "a locked folder shows no titles");
        // a chat being started shows in its folder, or above the rest
        let new = |at: u64| rows(&[(folder(b), true, 0)], &chats[..3], &|_| true, ChatId(9), Some((at, "New chat"))).iter().map(|r| format!("{}{}{}", r.title, if r.draft { "+" } else { "" }, if r.last { "|" } else { "" })).collect::<Vec<_>>();
        assert_eq!(new(b), ["Books", "New chat+", "two", "Chat|", "one"]);
        assert_eq!(new(0), ["Books", "two", "Chat|", "New chat+", "one"]);
        assert_eq!(show(true, &[w]), ["Books|2 items|", "Work|1 item|open", "  secret||", "one||"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
