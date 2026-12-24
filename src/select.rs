//! Selecting text across the boxes it's drawn in. Slint selects inside one text at a time, and a reply is many (one
//! per paragraph, list item, table cell...). While the mouse drags from one text into others, this sets the
//! selection in each of them, scrolls when the mouse is past the edge, and gives a copy all of it.
//!
//! Slint's own handling stays as it is: this runs right after it, and only corrects what it did.

use std::cell::RefCell;
use std::time::Duration;

use i_slint_core::item_rendering::RenderText;
use i_slint_core::item_tree::{ItemRc, ItemWeak, ParentItemTraversalMode};
use i_slint_core::items::{ComplexText, Flickable, SimpleText, StyledTextItem, TextInput};
use i_slint_core::lengths::{LogicalLength, LogicalPoint, LogicalSize, ScaleFactor};
use i_slint_core::textlayout::sharedparley::byte_offset_under_cursor;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::winit_030::winit;

use crate::Bridge;

/// A text that can be selected, and the list marker in front of it.
struct Peer {
    item: ItemWeak,
    mark: Option<String>,
}

struct Drag {
    /// every text in the same scrolled area, in reading order
    peers: Vec<Peer>,
    start: usize,
    /// where in the first text the selection began (its two ends when a word or paragraph was double-clicked)
    anchor: (usize, usize),
    /// what's selected now, per text
    sel: Vec<Option<(usize, usize)>>,
}

impl Drag {
    fn many(&self) -> bool {
        self.sel.iter().flatten().count() > 1
    }
}

#[derive(Default)]
struct State {
    pos: (f32, f32),
    press: (f32, f32),
    down: bool,
    /// this press has been looked at (it may not be on a text)
    judged: bool,
    drag: Option<Drag>,
    scroll: slint::Timer,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// What the window hears, before Slint does.
pub fn event(e: &winit::event::WindowEvent, scale: f32) {
    use winit::event::{ElementState, MouseButton, WindowEvent as E};
    match e {
        E::CursorMoved { position, .. } => {
            let down = STATE.with_borrow_mut(|s| {
                s.pos = (position.x as f32 / scale, position.y as f32 / scale);
                s.down
            });
            if down {
                soon(|ui| step(ui));
            }
        }
        E::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
            pressed();
            soon(|ui| tidy(ui));
        }
        E::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } => soon(|ui| {
            step(ui);
            released(ui);
        }),
        E::Focused(false) => soon(|ui| released(ui)),
        E::KeyboardInput { .. } => soon(|ui| tidy(ui)),
        _ => {}
    }
}

/// After Slint handled the event.
fn soon(f: impl FnOnce(&crate::ChatWindow) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = window() {
            f(&ui);
        }
    });
}

fn window() -> Option<crate::ChatWindow> {
    let mut ui = None;
    crate::app(|a| ui = Some(a.ui.clone_strong()));
    ui
}

pub fn pressed() {
    STATE.with_borrow_mut(|s| {
        s.press = s.pos;
        s.down = true;
        s.judged = false;
    });
}

pub fn released(ui: &crate::ChatWindow) {
    STATE.with_borrow_mut(|s| {
        s.down = false;
        s.scroll.stop();
    });
    ui.global::<Bridge>().set_selecting(false);
}

/// For tests: where each text is, in the window's pixels, and what's selected.
#[cfg(feature = "trace")]
pub fn report(ui: &crate::ChatWindow) -> String {
    let mut peers = Vec::new();
    collect(&ItemRc::new_root(WindowInner::from_pub(ui.window()).component()), &mut None, &mut peers);
    let k = ui.window().scale_factor();
    let list: Vec<_> = peers
        .iter()
        .filter_map(|p| p.item.upgrade())
        .map(|i| {
            let (l, t, r, b) = place(&i);
            serde_json::json!({ "at": [l * k, t * k, r * k, b * k], "text": text_of(&i), "sel": selection(&i) })
        })
        .collect();
    serde_json::json!({ "texts": list, "all": all_in(ui), "scale": k }).to_string()
}

/// For tests without a window on screen: drag from one point to others, as the mouse would.
#[cfg(feature = "trace")]
pub fn pretend(ui: &crate::ChatWindow, from: (f32, f32), to: &[(f32, f32)]) {
    use slint::platform::{PointerEventButton as B, WindowEvent as W};
    let at = |p: (f32, f32)| slint::LogicalPosition::new(p.0, p.1);
    let go = |e: W| {
        let _ = ui.window().dispatch_event_with_result(e);
    };
    STATE.with_borrow_mut(|s| s.pos = from);
    go(W::PointerMoved { position: at(from) });
    pressed();
    go(W::PointerPressed { position: at(from), button: B::Left });
    tidy(ui);
    for p in to {
        STATE.with_borrow_mut(|s| s.pos = *p);
        go(W::PointerMoved { position: at(*p) });
        step(ui);
    }
    go(W::PointerReleased { position: at(*to.last().unwrap_or(&from)), button: B::Left });
    step(ui);
    released(ui);
}

/// Can its text be selected (and is it only for reading)?
fn selectable(i: &ItemRc) -> bool {
    match (i.downcast::<StyledTextItem>(), i.downcast::<TextInput>()) {
        (Some(t), _) => t.as_pin_ref().selectable(),
        (_, Some(t)) => t.as_pin_ref().read_only(),
        _ => false,
    }
}

fn text_of(i: &ItemRc) -> String {
    match (i.downcast::<StyledTextItem>(), i.downcast::<TextInput>()) {
        (Some(t), _) => i_slint_core::styled_text::get_raw_text(&t.as_pin_ref().text()).to_string(),
        (_, Some(t)) => t.as_pin_ref().text().to_string(),
        _ => String::new(),
    }
}

fn len_of(i: &ItemRc) -> usize {
    match (i.downcast::<StyledTextItem>(), i.downcast::<TextInput>()) {
        (Some(t), _) => i_slint_core::styled_text::raw_text_len(&t.as_pin_ref().text()),
        (_, Some(t)) => t.as_pin_ref().text().len(),
        _ => 0,
    }
}

/// Its selection, in order.
fn selection(i: &ItemRc) -> Option<(usize, usize)> {
    match (i.downcast::<StyledTextItem>(), i.downcast::<TextInput>()) {
        (Some(t), _) => t.as_pin_ref().selection().map(|s| (s.range.start, s.range.end)),
        (_, Some(t)) => Some(t.as_pin_ref().selection_anchor_and_cursor()).filter(|(a, b)| a != b),
        _ => None,
    }
}

fn select(i: &ItemRc, anchor: usize, focus: usize) {
    if let Some(t) = i.downcast::<StyledTextItem>() {
        t.as_pin_ref().set_selection_offsets(anchor as i32, focus as i32);
    } else if let Some(t) = i.downcast::<TextInput>() {
        let t = t.as_pin_ref();
        t.anchor_position_byte_offset.set(anchor as i32);
        t.cursor_position_byte_offset.set(focus as i32);
    }
}

/// Where it is in the window: left, top, right, bottom.
fn place(i: &ItemRc) -> (f32, f32, f32, f32) {
    let g = i.geometry();
    let o = i.map_to_window(g.origin);
    (o.x, o.y, o.x + g.size.width, o.y + g.size.height)
}

fn offset_at(ui: &crate::ChatWindow, i: &ItemRc, x: f32, y: f32) -> Option<usize> {
    let (l, t, r, b) = place(i);
    let p = LogicalPoint::new(x - l, y - t);
    let w = ui.window();
    let wa = WindowInner::from_pub(w).window_adapter();
    if let Some(s) = i.downcast::<StyledTextItem>() {
        let k = ScaleFactor::new(w.scale_factor());
        return byte_offset_under_cursor(k, s.as_pin_ref(), i, LogicalSize::new(r - l, b - t), p * k, w, wa.renderer().text_layout_cache());
    }
    let t = i.downcast::<TextInput>()?;
    Some(t.as_pin_ref().byte_offset_for_position(p, &wa, i).0)
}

fn is_mark(t: &str) -> bool {
    let t = t.trim();
    matches!(t, "•" | "◦" | "▪" | "–") || t.strip_suffix(['.', ')']).is_some_and(|n| !n.is_empty() && n.len() <= 4 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The texts under `at`, in reading order.
fn collect(at: &ItemRc, mark: &mut Option<String>, out: &mut Vec<Peer>) {
    let mut next = at.first_child();
    while let Some(i) = next {
        if selectable(&i) {
            out.push(Peer { item: i.downgrade(), mark: mark.take() });
        } else {
            let plain = i.downcast::<SimpleText>().map(|t| t.as_pin_ref().text()).or_else(|| i.downcast::<ComplexText>().map(|t| t.as_pin_ref().text()));
            if let Some(t) = plain {
                *mark = is_mark(&t).then(|| t.trim().to_string());
            }
        }
        collect(&i, mark, out);
        next = i.next_sibling();
    }
}

fn scroller(i: &ItemRc) -> Option<ItemRc> {
    let mut up = i.parent_item(ParentItemTraversalMode::StopAtPopups);
    while let Some(p) = up {
        if p.downcast::<Flickable>().is_some() {
            return Some(p);
        }
        up = p.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    None
}

/// The press turned into a drag: does it select in a text that has company?
fn begin(ui: &crate::ChatWindow, (x, y): (f32, f32)) -> Option<Drag> {
    let start = WindowInner::from_pub(ui.window()).focus_item.borrow().upgrade().filter(selectable)?;
    let (l, t, r, b) = place(&start);
    if x < l - 1.0 || x > r + 1.0 || y < t - 1.0 || y > b + 1.0 {
        return None;
    }
    let mut peers = Vec::new();
    collect(&scroller(&start)?, &mut None, &mut peers);
    let at = peers.iter().position(|p| p.item.upgrade().is_some_and(|i| i == start))?;
    let here = offset_at(ui, &start, x, y)?;
    // (Slint has selected a word or a paragraph already when it was a double or triple click: it says so by an end
    // that isn't where the mouse went down)
    let anchor = match selection(&start) {
        Some((a, b)) if a != here && b != here && a < here && here < b => (a, b),
        _ => (here, here),
    };
    let sel = peers.iter().map(|_| None).collect();
    Some(Drag { peers, start: at, anchor, sel })
}

/// The text nearest to a point, and whether the point is above (-1), in (0) or below (1) it.
fn nearest(places: &[Option<(f32, f32, f32, f32)>], x: f32, y: f32) -> Option<(usize, i32)> {
    let off = |v: f32, a: f32, b: f32| if v < a { a - v } else if v > b { v - b } else { 0.0 };
    let mut best: Option<(usize, f32, f32)> = None;
    for (i, p) in places.iter().enumerate() {
        let Some(p) = p else { continue };
        let (dy, dx) = (off(y, p.1, p.3), off(x, p.0, p.2));
        if best.is_none_or(|b| (dy, dx) < (b.1, b.2)) {
            best = Some((i, dy, dx));
        }
    }
    let (i, dy, _) = best?;
    let p = places[i]?;
    Some((i, if dy == 0.0 { 0 } else if y < p.1 { -1 } else { 1 }))
}

/// What's selected in each of `n` texts (of these lengths) when it goes from `anchor` in text `start` to `to` in
/// text `at`.
fn spread(lens: &[usize], start: usize, anchor: (usize, usize), at: usize, to: usize) -> Vec<Option<(usize, usize)>> {
    let mut out = vec![None; lens.len()];
    match at.cmp(&start) {
        std::cmp::Ordering::Equal => out[start] = Some(if to < anchor.0 { (anchor.1, to) } else { (anchor.0, to.max(anchor.1)) }),
        std::cmp::Ordering::Greater => {
            out[start] = Some((anchor.0, lens[start]));
            out[start + 1..at].iter_mut().zip(&lens[start + 1..at]).for_each(|(o, l)| *o = Some((0, *l)));
            out[at] = Some((0, to));
        }
        std::cmp::Ordering::Less => {
            out[at] = Some((lens[at], to));
            out[at + 1..start].iter_mut().zip(&lens[at + 1..start]).for_each(|(o, l)| *o = Some((*l, 0)));
            out[start] = Some((anchor.1, 0));
        }
    }
    out
}

/// The mouse moved with the button down (or the text moved under it).
pub fn step(ui: &crate::ChatWindow) {
    let (pos, press, down, judged) = STATE.with_borrow(|s| (s.pos, s.press, s.down, s.judged));
    if !down {
        return;
    }
    if !judged {
        if (pos.0 - press.0).abs() + (pos.1 - press.1).abs() < 3.0 {
            return;
        }
        clear();
        let d = begin(ui, press);
        ui.global::<Bridge>().set_selecting(d.is_some());
        STATE.with_borrow_mut(|s| {
            s.judged = true;
            s.drag = d;
        });
    }
    // (taken out while it's worked on: setting a selection may run other code)
    let Some(mut d) = STATE.with_borrow_mut(|s| s.drag.take()) else { return };
    let more = drag_to(ui, &mut d, pos);
    STATE.with_borrow_mut(|s| {
        s.drag = Some(d);
        if more {
            s.scroll.start(slint::TimerMode::SingleShot, Duration::from_millis(30), || {
                if let Some(ui) = window() {
                    step(&ui);
                }
            });
        } else {
            s.scroll.stop();
        }
    });
}

/// Select up to the mouse. True while the list has to go on scrolling.
fn drag_to(ui: &crate::ChatWindow, d: &mut Drag, (x, y): (f32, f32)) -> bool {
    let items: Vec<Option<ItemRc>> = d.peers.iter().map(|p| p.item.upgrade()).collect();
    let Some(start) = &items[d.start] else { return false };
    let mut more = false;
    let mut y = y;
    if let Some(f) = scroller(start) {
        let (_, top, _, bottom) = place(&f);
        let past = if y < top { y - top } else if y > bottom { y - bottom } else { 0.0 };
        if past != 0.0 {
            more = scroll(&f, -(past * 0.35).clamp(-40.0, 40.0), bottom - top);
            y = y.clamp(top + 1.0, bottom - 1.0);
        }
    }
    let places: Vec<_> = items.iter().map(|i| i.as_ref().filter(|i| i.is_visible() || *i == start).map(place)).collect();
    let Some((at, side)) = nearest(&places, x, y) else { return more };
    let item = items[at].as_ref().unwrap();
    let to = match side {
        -1 => 0,
        1 => len_of(item),
        _ => offset_at(ui, item, x, y).unwrap_or(0),
    };
    let lens: Vec<usize> = items.iter().map(|i| i.as_ref().map_or(0, len_of)).collect();
    let sel = spread(&lens, d.start, d.anchor, at, to);
    for (k, i) in items.iter().enumerate() {
        let Some(i) = i else { continue };
        match (sel[k], d.sel[k]) {
            (Some((a, b)), _) => select(i, a, b),
            (None, Some(_)) => select(i, 0, 0),
            _ => {}
        }
    }
    d.sel = sel;
    more
}

/// Move a scrolled area's content by `by`; true while there's more that way.
fn scroll(f: &ItemRc, by: f32, height: f32) -> bool {
    let Some(f) = f.downcast::<Flickable>() else { return false };
    let f = f.as_pin_ref();
    let now = f.content_y().get();
    let least = (height - f.content_height().get()).min(0.0);
    let to = (now + by).clamp(least, 0.0);
    if to == now {
        return false;
    }
    f.content_y.set(LogicalLength::new(to));
    // (as when the user scrolls: the list stops following a reply that's being written)
    Flickable::FIELD_OFFSETS.flicked().apply_pin(f).call(&());
    true
}

/// Take the selection out of the texts that aren't the focused one (Slint sees to that one).
fn clear() {
    let Some(d) = STATE.with_borrow_mut(|s| s.drag.take()) else { return };
    for (k, p) in d.peers.iter().enumerate() {
        if k != d.start && d.sel[k].is_some() {
            if let Some(i) = p.item.upgrade() {
                select(&i, 0, 0);
            }
        }
    }
}

/// Is the selection across texts still the one that was made? (The first text has it as long as it keeps the
/// keyboard and nothing else was selected in it.)
fn stands(ui: &crate::ChatWindow, d: &Drag) -> bool {
    let Some(start) = d.peers[d.start].item.upgrade() else { return false };
    let mine = d.sel[d.start].map(|(a, b)| (a.min(b), a.max(b))).filter(|(a, b)| a != b);
    WindowInner::from_pub(ui.window()).focus_item.borrow().upgrade().is_some_and(|i| i == start) && selection(&start) == mine
}

/// After a click or a key: drop what's left of a selection that's over.
pub fn tidy(ui: &crate::ChatWindow) {
    if STATE.with_borrow(|s| s.drag.as_ref().is_some_and(|d| d.many() && !stands(ui, d))) {
        clear();
    }
}

/// Everything that's selected, when that's more than one text (Slint copies only the first one's part).
pub fn all() -> Option<String> {
    all_in(&window()?)
}

fn all_in(ui: &crate::ChatWindow) -> Option<String> {
    STATE.with_borrow(|s| {
        let d = s.drag.as_ref().filter(|d| d.many() && stands(ui, d))?;
        let mut out = String::new();
        let mut last: Option<(f32, f32)> = None;
        let mut cells = false;
        for (p, sel) in d.peers.iter().zip(&d.sel) {
            let (Some((a, b)), Some(i)) = (*sel, p.item.upgrade()) else { continue };
            let (a, b) = (a.min(b), a.max(b));
            let text = text_of(&i);
            let Some(part) = text.get(a..b.min(text.len())) else { continue };
            let (_, top, _, bottom) = place(&i);
            if let Some((t, b)) = last {
                // cells of one table row, lines of a list, paragraphs
                let beside = (top - t).abs() < 1.0;
                out.push_str(if beside { "\t" } else if top - b < 7.0 || (cells && top - b < 16.0) { "\n" } else { "\n\n" });
                cells = beside;
            }
            last = Some((top, bottom));
            if let (0, Some(m)) = (a, &p.mark) {
                out.push_str(m);
                out.push(' ');
            }
            out.push_str(part);
        }
        Some(out).filter(|t| !t.is_empty())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drag_spreads() {
        let l = [10, 5, 8, 0];
        assert_eq!(spread(&l, 0, (4, 4), 2, 3), [Some((4, 10)), Some((0, 5)), Some((0, 3)), None]);
        assert_eq!(spread(&l, 2, (6, 6), 0, 7), [Some((10, 7)), Some((5, 0)), Some((6, 0)), None]);
        assert_eq!(spread(&l, 1, (2, 2), 1, 4), [None, Some((2, 4)), None, None]);
        // from a double-clicked word, all of it stays in
        assert_eq!(spread(&l, 0, (4, 7), 1, 2)[0], Some((4, 10)));
        assert_eq!(spread(&l, 0, (4, 7), 0, 5)[0], Some((4, 7)));
        assert_eq!(spread(&l, 0, (4, 7), 0, 1)[0], Some((7, 1)));
    }

    #[test]
    fn the_nearest_text() {
        // two paragraphs, then a table row of two cells
        let p = [Some((0.0, 0.0, 100.0, 20.0)), Some((0.0, 30.0, 100.0, 50.0)), Some((0.0, 60.0, 45.0, 80.0)), Some((55.0, 60.0, 100.0, 80.0)), None];
        assert_eq!(nearest(&p, 50.0, 10.0), Some((0, 0)));
        assert_eq!(nearest(&p, 300.0, 40.0), Some((1, 0)));
        assert_eq!(nearest(&p, 50.0, 28.0), Some((1, -1)));
        assert_eq!(nearest(&p, 90.0, 70.0), Some((3, 0)));
        assert_eq!(nearest(&p, 10.0, 200.0), Some((2, 1)));
        assert_eq!(nearest(&[None], 1.0, 1.0), None);
        assert!(is_mark("•") && is_mark("12.") && !is_mark("Hello.") && !is_mark("."));
    }
}
