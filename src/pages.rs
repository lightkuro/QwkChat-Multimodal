//! The window's pages: Chat, Pictures and Speech. Each has a session of its own, so going between them loses
//! nothing. The last two make things straight away, without a chat model: what they made is kept in the same rows
//! a chat has (a prompt, and what came of it), shown as a gallery or a list of clips.

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::session::{Compose, Message, Mode, Session};
use crate::store::ChatStore;
use crate::tools::{ImageAsk, SpeechAsk};
use crate::{App, Bridge, ClipItem, GalleryItem, busy, extensions, flash, refresh_status, save_current, swap};

/// Go to a page: the one here is kept (saved, or in memory for a temporary chat) and that page's own comes back.
pub fn go(a: &mut App, c: Compose) {
    if a.session.compose == c || a.closing {
        return;
    }
    if busy(a) {
        flash(a, "Wait for this to finish (or stop it) first");
        return;
    }
    extensions::stop_reading(a);
    save_current(a);
    // (each page has its own pictures in the box)
    if (a.session.compose == Compose::Picture) != (c == Compose::Picture) {
        std::mem::swap(&mut a.attachments, &mut a.other_pictures);
    }
    let next = next(a, c);
    park(a, next);
    crate::show_session(a);
    // the chat's model went for a picture or speech: it's wanted again
    if c == Compose::Chat { swap::settle(a) } else { a.back.stop() }
}

/// The session a page had last, or a fresh one.
fn next(a: &mut App, c: Compose) -> Session {
    if let Some(i) = a.parked.iter().position(|s| s.compose == c) {
        return a.parked.remove(i);
    }
    if let (Some(v), Some(id)) = (&a.vault, a.last_open[c as usize]) {
        if let Ok(s) = v.load(id) {
            if s.compose == c {
                return s;
            }
        }
    }
    let mut s = Session::new(a.mode);
    s.compose = c;
    s.model = a.settings.default_model.clone();
    s.create = a.settings.ext.model_tools;
    s
}

/// Put `next` on screen and keep what was there: a saved one with something in it is on disk already.
fn park(a: &mut App, next: Session) {
    let mut old = std::mem::replace(&mut a.session, next);
    let k = old.compose;
    a.parked.retain(|s| s.compose != k);
    if a.mode == Mode::Saved && !old.is_empty() {
        a.last_open[k as usize] = Some(old.id);
        old.wipe();
    } else {
        a.last_open[k as usize] = None;
        a.parked.push(old);
    }
}

/// Forget every page but the one shown (Clear, Lock).
pub fn wipe_others(a: &mut App) {
    for s in a.parked.iter_mut() {
        s.wipe();
    }
    a.parked.clear();
    a.other_pictures.clear();
    a.last_open = [None; 3];
}

/// What's typed on the pages (Clear, Lock).
pub fn wipe_fields(a: &App) {
    let b = a.ui.global::<Bridge>();
    b.set_pg_prompt("".into());
    b.set_pg_avoid("".into());
    b.set_pg_seed("".into());
    b.set_pg_say("".into());
    b.set_pg_error("".into());
    b.set_big_index(-1);
    b.set_big_picture(Default::default());
    b.set_mic_text("".into());
    b.set_dictated("".into());
}

/// Something is kept on a page that isn't shown.
pub fn others_hold_something(a: &App) -> bool {
    a.parked.iter().any(|s| !s.is_empty())
}

/// The pages to offer: Pictures and Speech when they can work, or have something to show.
pub fn offered(a: &App) -> Vec<&'static str> {
    let has = |c: Compose| a.session.compose == c || a.parked.iter().any(|s| s.compose == c && !s.is_empty()) || a.made_sets[c as usize - 1];
    let mut out = vec!["Chat"];
    if extensions::can_image(a) || has(Compose::Picture) {
        out.push("Pictures");
    }
    if extensions::can_speak(a) || has(Compose::Speech) {
        out.push("Speech");
    }
    if out.len() > 1 { out } else { Vec::new() }
}

/// The pictures of a set as (row, which of the row's), newest first; `None` for a row that has none (it's being
/// made, or nothing came).
fn tiles(msgs: &[Message], making: Option<usize>) -> Vec<(usize, Option<usize>)> {
    let mut out = Vec::new();
    for (i, m) in msgs.iter().enumerate().rev().filter(|(_, m)| m.role == crate::api::Role::Assistant) {
        if making == Some(i) || m.images.is_empty() {
            out.push((i, None));
        }
        out.extend((0..m.images.len()).rev().map(|k| (i, Some(k))));
    }
    out
}

/// The text a reply row in a gallery has, without its markdown stars.
fn plain(m: &Message) -> String {
    m.content.as_str().trim().trim_matches('*').to_string()
}

/// Enough of a long text to know it by.
fn short(t: &str, max: usize) -> String {
    if t.chars().count() <= max { t.to_string() } else { format!("{}…", t.chars().take(max - 1).collect::<String>().trim_end()) }
}

/// Rebuild the gallery or the clips (after a row changed).
pub fn sync(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    let making = a.job.as_ref().map(|j| j.row);
    match a.session.compose {
        Compose::Chat => {
            if b.get_big_index() >= 0 {
                b.set_big_index(-1);
            }
            a.tile_images.clear();
            b.set_gallery(ModelRc::default());
            b.set_clips(ModelRc::default());
        }
        Compose::Picture => {
            let list = tiles(&a.session.messages, making);
            // the one shown large stays the one shown large
            let big = usize::try_from(b.get_big_index()).ok().and_then(|i| a.tiles.get(i).copied()).and_then(|t| list.iter().position(|x| *x == t));
            let items: Vec<GalleryItem> = list
                .iter()
                .map(|&(i, k)| {
                    let m = &a.session.messages[i];
                    let ask = m.made.as_ref().and_then(|c| ImageAsk::parse(c.as_str().strip_prefix("/image ")?, None).ok());
                    let typed = i.checked_sub(1).and_then(|q| a.session.messages.get(q)).map(|q| q.content.as_str().to_string());
                    let picture = k.map(|k| a.tile_images.entry((i, k)).or_insert_with(|| m.images[k].slint_big()).clone()).unwrap_or_default();
                    GalleryItem {
                        row: i as i32,
                        k: k.unwrap_or(0) as i32,
                        picture,
                        state: if k.is_some() { "" } else if making == Some(i) { "making" } else { "failed" }.into(),
                        made: m.made.is_some(),
                        prompt: short(&ask.map(|q| q.prompt).or(typed).unwrap_or_default(), 400).into(),
                        info: match (&m.note, k) { (Some(n), None) => n.clone(), _ => plain(m) }.into(),
                    }
                })
                .collect();
            a.tiles = list;
            b.set_big_index(big.map(|i| i as i32).unwrap_or(-1));
            b.set_gallery(ModelRc::new(VecModel::from(items)));
        }
        Compose::Speech => {
            let items: Vec<ClipItem> = a
                .session
                .messages
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, m)| m.role == crate::api::Role::Assistant)
                .map(|(i, m)| {
                    let ask = m.made.as_ref().and_then(|c| SpeechAsk::parse(c.as_str().strip_prefix("/speak ")?).ok());
                    let typed = i.checked_sub(1).and_then(|q| a.session.messages.get(q)).map(|q| q.content.as_str().to_string());
                    let style = ask.as_ref().and_then(|q| q.style.clone()).map(|s| format!(" · {s}")).unwrap_or_default();
                    ClipItem {
                        row: i as i32,
                        text: short(&ask.map(|q| q.text).or(typed).unwrap_or_default(), 180).into(),
                        info: match &m.note { Some(n) => n.clone(), None => format!("{}{style}", plain(m)) }.into(),
                        length: m.clip.as_ref().map(|c| c.label()).unwrap_or_default().into(),
                        making: making == Some(i),
                    }
                })
                .collect();
            b.set_clips(ModelRc::new(VecModel::from(items)));
        }
    }
    a.remote_dirty = true;
}

/// Show tile `i` large.
pub fn show_big(a: &mut App, i: usize) {
    let picture = a.tiles.get(i).and_then(|&(row, k)| a.session.messages.get(row)?.images.get(k?)?.full());
    let b = a.ui.global::<Bridge>();
    if i >= a.tiles.len() {
        return;
    }
    b.set_big_picture(picture.map(|t| t.to_slint()).unwrap_or_default());
    b.set_big_index(i as i32);
}

/// Show a picture of the chat large; the arrows go through the chat's other pictures.
pub fn view(a: &mut App, row: usize, k: usize) {
    if a.session.compose != Compose::Chat {
        return;
    }
    let mut list = Vec::new();
    let mut items = Vec::new();
    for (i, m) in a.session.messages.iter().enumerate() {
        let ask = m.made.as_ref().and_then(|c| ImageAsk::parse(c.as_str().strip_prefix("/image ")?, None).ok());
        for n in 0..m.images.len() {
            list.push((i, Some(n)));
            items.push(GalleryItem {
                row: i as i32,
                k: n as i32,
                made: ask.is_some(),
                prompt: ask.as_ref().map(|q| short(&q.prompt, 400)).unwrap_or_default().into(),
                info: if ask.is_some() && m.role == crate::api::Role::Assistant { plain(m).into() } else { "".into() },
                ..Default::default()
            });
        }
    }
    let Some(at) = list.iter().position(|x| *x == (row, Some(k))) else { return };
    a.tiles = list;
    a.ui.global::<Bridge>().set_gallery(ModelRc::new(VecModel::from(items)));
    show_big(a, at);
}

/// The card on what the page's model needs, and whether it fits.
pub fn sync_note(a: &App) {
    let id = match a.session.compose {
        Compose::Chat => None,
        Compose::Picture => extensions::image_model(a, None),
        Compose::Speech => extensions::voice_model(a, None),
    };
    let fresh = swap::room(a).map(|r| r.fresh).unwrap_or_default();
    let n = id.and_then(|id| swap::page_need(&a.models, &id, &fresh, a.gpu_gb, swap::ram_room(&a.models, a.ram_free))).unwrap_or_default();
    a.ui.global::<Bridge>().set_pg_need(crate::Need { model: n.model.into(), vram: n.vram.into(), ram: n.ram.into(), kind: n.kind.into(), fit: n.fit.into() });
}

/// The number typed in one of the page's boxes (None: left empty).
fn number<T: std::str::FromStr + PartialOrd>(text: &str, min: T, max: T, what: &str) -> Result<Option<T>, String> {
    let t = text.trim().replace(',', ".");
    if t.is_empty() {
        return Ok(None);
    }
    t.parse::<T>().ok().filter(|n| *n >= min && *n <= max).map(Some).ok_or_else(|| what.to_string())
}

/// What the Pictures page's boxes ask for. Options typed in the prompt itself (`--wide`) come first.
fn ask(prompt: &str, avoid: &str, seed: &str, steps: &str, cfg: &str) -> Result<ImageAsk, String> {
    if prompt.trim().is_empty() {
        return Err("Say what to draw.".into());
    }
    let mut q = ImageAsk::parse(prompt.trim(), None)?;
    q.seed = q.seed.or(number(seed, 0, u64::MAX, "The seed is a whole number.")?);
    q.steps = q.steps.or(number(steps, 1, 100, "Steps go from 1 to 100.")?);
    q.cfg = q.cfg.or(number(cfg, 0.0, 30.0, "Guidance goes from 0 to 30.")?);
    let avoid = avoid.trim();
    q.avoid = q.avoid.or((!avoid.is_empty()).then(|| avoid.to_string()));
    Ok(q)
}

/// The Pictures page's button.
pub fn make_pictures(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    if busy(a) || a.closing {
        return;
    }
    match ask(&b.get_pg_prompt(), &b.get_pg_avoid(), &b.get_pg_seed(), &b.get_pg_steps(), &b.get_pg_cfg()) {
        Ok(q) => {
            b.set_pg_error("".into());
            let typed = q.prompt.clone();
            a.from_phone = false;
            extensions::make_pictures(a, q, &typed);
        }
        Err(e) => b.set_pg_error(e.into()),
    }
}

/// The Speech page's button.
pub fn say_it(a: &mut App) {
    let b = a.ui.global::<Bridge>();
    let text = b.get_pg_say().to_string();
    if busy(a) || a.closing {
        return;
    }
    if text.trim().is_empty() {
        b.set_pg_error("Write what it should say.".into());
        return;
    }
    b.set_pg_error("".into());
    a.from_phone = false;
    extensions::speech_asked(a, text.trim(), text.trim());
}

/// Edit on a page: what made it goes back in the page's boxes.
pub fn edit(a: &mut App, cmd: &str) {
    let b = a.ui.global::<Bridge>();
    b.set_big_index(-1);
    let some = |x: Option<String>| slint::SharedString::from(x.unwrap_or_default());
    if let Some(Ok(q)) = cmd.strip_prefix("/image ").map(|c| ImageAsk::parse(c, None)) {
        b.set_pg_prompt(q.prompt.as_str().into());
        b.set_pg_more(q.seed.is_some() || q.steps.is_some() || q.cfg.is_some() || q.avoid.is_some());
        b.set_pg_seed(some(q.seed.map(|n| n.to_string())));
        b.set_pg_steps(some(q.steps.map(|n| n.to_string())));
        b.set_pg_cfg(some(q.cfg.map(|n| n.to_string())));
        b.set_pg_avoid(some(q.avoid));
        if let Some(size) = q.size {
            extensions::set_image_size(a, &size);
        }
        flash(a, "Its prompt and seed are in the boxes: change a detail and make it again. Empty the seed for something new.");
    } else if let Some(Ok(q)) = cmd.strip_prefix("/speak ").map(SpeechAsk::parse) {
        b.set_pg_say(q.text.as_str().into());
        flash(a, "Its words are in the box");
    }
}

/// Take a picture or clip out for good.
pub fn delete(a: &mut App, row: usize, k: usize) {
    if busy(a) {
        flash(a, "Wait for this to finish (or stop it) first");
        return;
    }
    extensions::stop_reading(a);
    if !remove(&mut a.session.messages, row, k) {
        return;
    }
    a.ui.global::<Bridge>().set_big_index(-1);
    match a.mode {
        Mode::Temporary => {
            let _ = a.memory.save(&a.session);
        }
        // (nothing left: the set goes too)
        Mode::Saved if a.session.is_empty() => {
            let id = a.session.id;
            if let Some(v) = a.vault.as_mut() {
                let _ = v.delete(id);
            }
        }
        Mode::Saved => save_current(a),
    }
    crate::rebuild_rows(a);
    crate::folders::refresh(a);
    refresh_status(a);
}

/// Remove picture `k` of a row; the row and its prompt go with the last one (or with a clip).
fn remove(msgs: &mut Vec<Message>, row: usize, k: usize) -> bool {
    use zeroize::Zeroize;
    let Some(m) = msgs.get_mut(row) else { return false };
    if m.images.len() > 1 {
        if k >= m.images.len() {
            return false;
        }
        let mut p = m.images.remove(k);
        p.data.zeroize();
        return true;
    }
    msgs.remove(row).zeroize();
    if row > 0 && msgs[row - 1].role == crate::api::Role::User {
        msgs.remove(row - 1).zeroize();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Role;

    fn pic() -> crate::attach::Picture {
        crate::attach::from_image(image::DynamicImage::new_rgb8(8, 8)).unwrap()
    }

    #[test]
    fn the_gallery_and_deleting_from_it() {
        let mut msgs = Vec::new();
        for n in [2, 0, 1] {
            msgs.push(Message::new(Role::User, "p"));
            let mut m = Message::new(Role::Assistant, "*Made*");
            m.images = (0..n).map(|_| pic()).collect();
            msgs.push(m);
        }
        assert_eq!(tiles(&msgs, None), [(5, Some(0)), (3, None), (1, Some(1)), (1, Some(0))]);
        assert_eq!(tiles(&msgs, Some(5))[..2], [(5, None), (5, Some(0))], "one still coming goes first");
        assert!(remove(&mut msgs, 1, 0) && msgs.len() == 6 && msgs[1].images.len() == 1);
        assert!(remove(&mut msgs, 1, 0) && msgs.len() == 4, "the last picture takes its prompt along");
        assert!(remove(&mut msgs, 1, 0) && msgs.len() == 2, "a failed one too");
        assert!(!remove(&mut msgs, 9, 0));
        assert_eq!(plain(&msgs[1]), "Made");
        assert_eq!((short("äöü", 3), short("äöüß", 3)), ("äöü".to_string(), "äö…".to_string()));
    }

    #[test]
    fn the_boxes() {
        let q = ask(" a cat --wide ", "text, hands", " 42 ", "", "3,5").unwrap();
        assert_eq!((q.prompt.as_str(), q.seed, q.steps, q.cfg, q.avoid.as_deref()), ("a cat", Some(42), None, Some(3.5), Some("text, hands")));
        assert!(q.size.is_some());
        assert_eq!(ask("a cat --seed 7", "", "42", "", "").unwrap().seed, Some(7));
        for bad in [ask("  ", "", "", "", ""), ask("a", "", "x", "", ""), ask("a", "", "", "0", ""), ask("a", "", "", "101", ""), ask("a", "", "", "", "99")] {
            assert!(bad.is_err());
        }
    }
}
