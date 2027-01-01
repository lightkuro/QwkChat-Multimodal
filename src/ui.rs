//! Turning a session's messages into the window's rows, and small Win32 bits the window needs.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use slint::{Model, ModelRc, SharedString, StyledText, VecModel};

use crate::api::Role;
use crate::markdown::{self, Inline, Kind};
use crate::session::Message;
use crate::{code, files, math, subagents, tools};
use crate::{Block, LinkItem, MessageView, Row};

/// Light or dark, and how large a pixel is (×100): for what's drawn or coloured here.
pub static DARK: AtomicBool = AtomicBool::new(false);
pub static SCALE: AtomicU32 = AtomicU32::new(100);

fn styled(i: &Inline) -> StyledText {
    StyledText::from_markdown(&i.md).unwrap_or_else(|_| StyledText::from_plain_text(&i.plain))
}

fn block(index: usize, b: markdown::Block) -> Block {
    let mut out = Block {
        kind: SharedString::new(),
        text: styled(&b.text),
        level: 0,
        depth: b.depth as i32,
        quote: b.quote as i32,
        marker: SharedString::new(),
        gap: if index == 0 { 0.0 } else if b.tight { 3.0 } else { 10.0 },
        code: SharedString::new(),
        lang: SharedString::new(),
        rows: ModelRc::default(),
        cols: 0,
        run: SharedString::new(),
        colored: StyledText::default(),
        has_color: false,
        lines: 0,
        formula: Default::default(),
        formula_w: 0.0,
        formula_h: 0.0,
    };
    match b.kind {
        Kind::Para => out.kind = "p".into(),
        Kind::Heading(level) => {
            out.kind = "h".into();
            out.level = level as i32;
            if index > 0 {
                out.gap = 16.0;
            }
        }
        Kind::Item(marker) => {
            out.kind = "item".into();
            out.marker = marker.into();
        }
        Kind::Code { lang, text } => {
            out.kind = "code".into();
            out.run = code::runs_as(&lang).into();
            out.lines = text.lines().count() as i32;
            if let Some(c) = code::colored(&text, &lang, DARK.load(Ordering::Relaxed)) {
                out.colored = c;
                out.has_color = true;
            }
            out.code = text.into();
            out.lang = lang.into();
        }
        Kind::Math(tex) => match math::draw(&tex, SCALE.load(Ordering::Relaxed) as f32 / 100.0) {
            Some(d) => {
                out.kind = "math".into();
                out.formula = d.image;
                out.formula_w = d.width;
                out.formula_h = d.height;
                out.code = tex.into();
            }
            // (one that can't be laid out is shown as it was written)
            None => {
                out.kind = "code".into();
                out.lines = tex.lines().count() as i32;
                out.code = tex.into();
                out.lang = "formula".into();
            }
        },
        Kind::Rule => out.kind = "rule".into(),
        Kind::Table(rows) => {
            let cols = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
            out.kind = "table".into();
            out.cols = cols as i32;
            let rows: Vec<Row> = rows
                .iter()
                .enumerate()
                .map(|(ri, r)| {
                    let mut cells: Vec<StyledText> = r.iter().map(styled).collect();
                    cells.resize(cols, StyledText::default());
                    Row { cells: ModelRc::new(VecModel::from(cells)), header: ri == 0 }
                })
                .collect();
            out.rows = ModelRc::new(VecModel::from(rows));
        }
    }
    out
}

fn same(a: &Block, b: &Block) -> bool {
    // (a table's rows are a model each time)
    let rows = |x: &Block| x.rows.iter().map(|r| r.cells.iter().collect::<Vec<_>>()).collect::<Vec<_>>();
    if a.kind == "table" && b.kind == "table" { a.gap == b.gap && a.depth == b.depth && a.quote == b.quote && rows(a) == rows(b) } else { a == b }
}

/// `new`'s blocks in the model `old` that's on screen, changing only what differs.
pub fn keep_blocks(old: &ModelRc<Block>, new: ModelRc<Block>) -> ModelRc<Block> {
    let Some(have) = old.as_any().downcast_ref::<VecModel<Block>>().filter(|m| m.row_count() > 0 && new.row_count() > 0) else { return new };
    for (i, b) in new.iter().enumerate() {
        match have.row_data(i) {
            Some(h) if same(&h, &b) => {}
            Some(_) => have.set_row_data(i, b),
            None => have.push(b),
        }
    }
    while have.row_count() > new.row_count() {
        have.remove(have.row_count() - 1);
    }
    old.clone()
}

/// "Thinking… 12s" while it thinks, "Thought for 14s" after.
pub fn thinking_label(m: &Message, streaming: bool) -> String {
    match (m.think_start, m.think_secs) {
        (_, Some(s)) => format!("Thought for {}s", s.max(1)),
        (Some(t), None) if streaming => format!("Thinking… {}s", t.elapsed().as_secs()),
        _ => "Thoughts".to_string(),
    }
}

/// What's shown of a tool's answer that has no links.
pub fn tool_text(m: &Message) -> String {
    let first = if m.links.is_empty() { m.content.as_str().lines().next().unwrap_or("") } else { "" };
    // (the model's details: the reply that follows says what was asked for)
    if files::is_tool(&m.tool_name) && !first.starts_with("That didn't work") {
        return String::new(); // (the row of the call says what was looked at)
    }
    if m.tool_name == tools::INFO && first.starts_with("Model:") { String::new() } else { first.to_string() }
}

pub fn view(m: &Message, thinking_open: bool, streaming: bool) -> MessageView {
    let user = m.role == Role::User;
    let tool = m.role == Role::Tool;
    let sub = subagents::is_one(m);
    // (a search only while it waits to be allowed: then it's shown the way a change is)
    let app = tool && (crate::addons::is_tool(&m.tool_name) || files::is_tool(&m.tool_name) || (m.made.is_some() && files::may_wait(&m.tool_name)));
    let run = !sub && m.made.is_some() && (m.tool_name == tools::RUN || app || m.aside.as_deref() == Some("Output"));
    if sub || run {
        let what = m.made.as_ref().map(|t| t.as_str()).unwrap_or("");
        let who = m.speaker.as_ref().map(|s| s.1.as_str()).unwrap_or("");
        let (lang, code) = if run { what.split_once('\n').unwrap_or(("", what)) } else { ("", what) };
        let label = match (sub, streaming, m.note.is_some()) {
            (true, true, _) => format!("{who} is working on it…"),
            (true, false, false) => format!("{who} answered"),
            (true, false, true) => format!("{who} didn't finish"),
            (false, true, _) if app => "Waiting for you to allow it".into(),
            (false, false, _) if app => m.content.as_str().lines().next().unwrap_or("").trim_end_matches('.').to_string(),
            (false, true, _) => format!("Code · {lang}"),
            (false, false, _) => format!("{} · {lang}", if tool { "The model ran code" } else { "You ran code" }),
        };
        return MessageView {
            role: "assistant".into(),
            kind: if sub { "sub" } else { "run" }.into(),
            search: label.into(),
            text: code.into(),
            call: lang.into(),
            // (of a change to a file the line above says it all)
            blocks: ModelRc::new(VecModel::from(if files::is_tool(&m.tool_name) { Vec::new() } else { markdown::parse(m.content.as_str()).into_iter().enumerate().map(|(i, b)| block(i, b)).collect::<Vec<_>>() })),
            thinking: m.reasoning.as_str().trim().into(),
            thinking_label: thinking_label(m, streaming).into(),
            thinking_open,
            streaming,
            note: m.note.clone().unwrap_or_default().into(),
            undo: m.undo.is_some() && !streaming,
            aside: if run && !tool && !streaming { "not sent to the model".into() } else { SharedString::new() },
            ..Default::default()
        };
    }
    let made = tool && (m.made.is_some() || m.tool_name == tools::IMAGE || m.tool_name == tools::SPEECH);
    let blocks: Vec<Block> = if user || tool {
        Vec::new()
    } else {
        markdown::parse(m.content.as_str()).into_iter().enumerate().map(|(i, b)| block(i, b)).collect()
    };
    let images: Vec<slint::Image> = m.images.iter().map(|p| if user { p.slint_thumb() } else { p.slint_big() }).collect();
    let (kind, search) = if made {
        // what a tool call made; the words are for the model, unless nothing came of it
        let failed = m.images.is_empty() && m.clip.is_none() && !streaming;
        ("made", if failed { m.content.as_str().to_string() } else { String::new() })
    } else if tool {
        (if app || matches!(m.tool_name.as_str(), tools::CLOCK | tools::CALC | tools::INFO) { "answer" } else { "results" }, tool_text(m))
    } else if !user && !m.tool_calls.is_empty() {
        ("search", m.call_label(streaming))
    } else {
        ("", String::new())
    };
    let links: Vec<LinkItem> = m.links.iter().map(|l| LinkItem { title: l.title.as_str().into(), url: l.url.as_str().into() }).collect();
    let reading = m.is_reading();
    MessageView {
        role: if user { "user".into() } else { "assistant".into() },
        kind: kind.into(),
        search: search.into(),
        links: ModelRc::new(VecModel::from(links)),
        images: ModelRc::new(VecModel::from(images)),
        media: ModelRc::default(),
        files: ModelRc::new(VecModel::from(m.files.iter().map(|f| crate::PickItem { id: "".into(), name: f.name.as_str().into(), note: f.label().into() }).collect::<Vec<_>>())),
        undo: false,
        text: if user { m.content.as_str().into() } else { SharedString::new() },
        blocks: ModelRc::new(VecModel::from(blocks)),
        thinking: m.reasoning.as_str().trim().into(),
        thinking_label: thinking_label(m, streaming).into(),
        thinking_open,
        streaming,
        note: m.note.clone().unwrap_or_default().into(),
        stats: m.stats.clone().unwrap_or_default().into(),
        faded: false,
        call: m.tool_calls.first().map(|c| c.name.as_str()).unwrap_or("").into(),
        made: match m.made.as_ref().map(|c| c.as_str()) {
            Some(c) if c.starts_with("/image") => "image",
            Some(_) => "speech",
            None => "",
        }.into(),
        clip: m.clip.as_ref().filter(|_| !reading).map(|c| c.label()).unwrap_or_default().into(),
        heard: reading,
        speaker: m.speaker.as_ref().map(|s| s.1.as_str()).unwrap_or("").into(),
        compacted: SharedString::new(),
        aside: m.aside.as_deref().map(|x| format!("{x} · not sent to the model")).unwrap_or_default().into(),
    }
}

#[cfg(unix)]
pub use crate::linux::desktop::{dark as system_dark, open_url};

#[cfg(windows)]
/// The taskbar's theme (Settings › Personalization › Colors), as QwkTray reads it.
pub fn system_dark() -> bool {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::*;
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let mut val: u32 = 1;
    let mut len = 4u32;
    let rc = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize").as_ptr(),
                     wide("AppsUseLightTheme").as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(),
                     &mut val as *mut u32 as *mut _, &mut len)
    };
    rc == ERROR_SUCCESS && val == 0
}

#[cfg(windows)]
/// Open a link the user confirmed, in the default browser / mail app.
pub fn open_url(url: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    unsafe {
        ShellExecuteW(std::ptr::null_mut(), wide("open").as_ptr(), wide(url).as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
    }
}
