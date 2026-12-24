//! Markdown in replies, split into blocks the window draws: paragraphs, headings, list items, fenced code,
//! rules and tables, each with its block-quote depth.
//!
//! Inline formatting (bold, italic, strikethrough, `code`, links) is handed to Slint's `StyledText`, which
//! takes a subset of CommonMark and refuses anything else (HTML, headings, tables...). So each block's inline
//! content is re-emitted here as markdown Slint always accepts: every bit of text is backslash-escaped, and
//! only the styles above are written back. Half-finished markdown while a reply streams is fine: pulldown-cmark
//! is tolerant and an unclosed `**` simply shows as text until it closes.
//!
//! Every string made here goes through the wiping allocator like the rest of the app (see `secure`).

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Para,
    Heading(u8),
    /// "•", "3." ...
    Item(String),
    Code { lang: String, text: String },
    Rule,
    /// a formula on its own (LaTeX)
    Math(String),
    /// rows of cells (inline markdown); the first row is the header
    Table(Vec<Vec<Inline>>),
}

/// Inline content: markdown for `StyledText`, and the bare text as a fallback.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inline {
    pub md: String,
    pub plain: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub kind: Kind,
    pub text: Inline,
    /// list nesting (0 outside lists)
    pub depth: u32,
    /// block-quote nesting
    pub quote: u32,
    /// follows a list item of the same list run (drawn closer)
    pub tight: bool,
}

/// Slint's interpolation placeholder: never let it through.
const PLACEHOLDER: char = '\u{e541}';

/// One character of text for `StyledText`'s markdown.
pub fn escape(out: &mut String, c: char) {
    if c == PLACEHOLDER {
        return;
    }
    if c.is_ascii_punctuation() {
        out.push('\\');
    }
    out.push(c);
}

impl Inline {
    fn text(&mut self, t: &str) {
        for c in t.chars() {
            escape(&mut self.md, c);
            if c != PLACEHOLDER {
                self.plain.push(c);
            }
        }
    }

    /// A formula inside a line, its variables in italics.
    fn math(&mut self, tex: &str) {
        for c in crate::math::line(tex).0.chars() {
            if c == crate::math::VAR.0 || c == crate::math::VAR.1 {
                self.md.push('*');
            } else {
                self.text(c.encode_utf8(&mut [0; 4]));
            }
        }
    }

    fn code(&mut self, t: &str) {
        let t: String = t.chars().filter(|&c| c != PLACEHOLDER && c != '\n').collect();
        if t.is_empty() {
            return;
        }
        let mut longest = 0;
        let mut run = 0;
        for c in t.chars() {
            run = if c == '`' { run + 1 } else { 0 };
            longest = longest.max(run);
        }
        let fence = "`".repeat(longest + 1);
        let pad = t.starts_with('`') || t.ends_with('`') || (t.starts_with(' ') && t.ends_with(' '));
        self.md.push_str(&fence);
        if pad {
            self.md.push(' ');
        }
        self.md.push_str(&t);
        if pad {
            self.md.push(' ');
        }
        self.md.push_str(&fence);
        self.plain.push_str(&t);
    }

    fn mark(&mut self, m: &str) {
        self.md.push_str(m);
    }

    fn newline(&mut self) {
        self.md.push('\n');
        self.plain.push('\n');
    }

    pub fn is_blank(&self) -> bool {
        self.plain.trim().is_empty()
    }
}

/// Only web and mail links are clickable; anything else shows as plain text.
fn safe_url(url: &str) -> Option<String> {
    let lower = url.trim().to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")) {
        return None;
    }
    let mut out = String::with_capacity(url.len());
    for c in url.trim().chars() {
        match c {
            ' ' | '<' | '>' | '(' | ')' | '\\' | '"' | '`' => out.push_str(&format!("%{:02X}", c as u32)),
            PLACEHOLDER => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    Some(out)
}

#[derive(Default)]
struct State {
    blocks: Vec<Block>,
    inline: Option<Inline>,
    /// next number per open list (None: bullets)
    lists: Vec<Option<u64>>,
    /// marker waiting for the current item's first block
    marker: Option<String>,
    quote: u32,
    heading: Option<u8>,
    code: Option<(String, String)>,
    /// open links: Some(url) when clickable
    links: Vec<Option<String>>,
    table: Option<Vec<Vec<Inline>>>,
    row: Vec<Inline>,
    in_cell: bool,
    head: bool,
    /// the formulas of the paragraph so far, when it holds nothing else
    alone: Option<Vec<String>>,
}

impl State {
    fn inl(&mut self) -> &mut Inline {
        self.inline.get_or_insert_with(Inline::default)
    }

    fn push(&mut self, kind: Kind, text: Inline) {
        let depth = self.lists.len() as u32;
        let tight = depth > 0 && self.blocks.last().is_some_and(|b| b.depth > 0);
        self.blocks.push(Block { kind, text, depth, quote: self.quote, tight });
    }

    /// End the inline run in progress as a block of its own.
    fn flush(&mut self) {
        let Some(mut text) = self.inline.take() else { return };
        if self.in_cell {
            self.inline = Some(text);
            return;
        }
        // a paragraph that's only formulas: each on its own
        if let Some(f) = self.alone.take().filter(|f| !f.is_empty() && self.heading.is_none() && self.marker.is_none()) {
            for t in f {
                self.push(Kind::Math(t), text.clone());
            }
            return;
        }
        if text.is_blank() {
            return;
        }
        let kind = if let Some(level) = self.heading {
            text.md = format!("**{}**", text.md.trim());
            Kind::Heading(level)
        } else if !self.lists.is_empty() {
            Kind::Item(self.marker.take().unwrap_or_default())
        } else {
            Kind::Para
        };
        self.push(kind, text);
    }
}

/// HTML for the remote page. Raw HTML in the reply is shown as text, never run; only http(s)/mailto links and
/// no images (the page's own policy blocks anything else too).
pub fn to_html(src: &str) -> String {
    use pulldown_cmark::{CowStr, LinkType};
    let src = &*crate::math::dollars(src);
    let parser = Parser::new_ext(src, OPTIONS).map(|ev| match ev {
        Event::InlineMath(t) => Event::Html(crate::math::mathml(&t, false).into()),
        Event::DisplayMath(t) => Event::Html(crate::math::mathml(&t, true).into()),
        Event::Html(h) | Event::InlineHtml(h) => Event::Text(h),
        Event::Start(Tag::Link { link_type, dest_url, title, id }) => {
            let safe = ["http://", "https://", "mailto:"].iter().any(|s| dest_url.to_ascii_lowercase().starts_with(s));
            let dest_url = if safe { dest_url } else { CowStr::Borrowed("#") };
            Event::Start(Tag::Link { link_type: if safe { link_type } else { LinkType::Inline }, dest_url, title, id })
        }
        Event::Start(Tag::Image { .. }) => Event::Text(CowStr::Borrowed("[image: ")),
        Event::End(TagEnd::Image) => Event::Text(CowStr::Borrowed("]")),
        // (as in the window: a line the model ended is a line)
        Event::SoftBreak => Event::HardBreak,
        other => other,
    });
    let mut out = String::with_capacity(src.len() * 3 / 2 + 16);
    pulldown_cmark::html::push_html(&mut out, parser);
    out
}

const OPTIONS: Options = Options::ENABLE_TABLES.union(Options::ENABLE_STRIKETHROUGH).union(Options::ENABLE_MATH);

pub fn parse(src: &str) -> Vec<Block> {
    let mut s = State::default();
    let src = crate::math::dollars(src);
    let parser = Parser::new_ext(&src, OPTIONS);
    for ev in parser {
        // does the paragraph hold anything but formulas?
        match &ev {
            Event::Start(Tag::Paragraph) => s.alone = Some(Vec::new()),
            Event::DisplayMath(t) if !s.in_cell => {
                if s.alone.is_none() {
                    // inside a sentence: the text before it ends here, and goes on after
                    s.flush();
                    s.push(Kind::Math(t.to_string()), Inline::default());
                    s.marker = s.marker.take().map(|_| String::new());
                    continue;
                }
                s.alone.as_mut().unwrap().push(t.to_string());
            }
            Event::InlineMath(t) if s.alone.is_some() && crate::math::tall(t) => s.alone.as_mut().unwrap().push(t.to_string()),
            Event::SoftBreak | Event::HardBreak | Event::End(_) => {}
            // (a full stop after it is part of it)
            Event::Text(t) if s.alone.as_ref().is_some_and(|a| !a.is_empty()) && matches!(t.trim(), "." | "," | "") => {}
            _ => {
                // formulas seen before the first word go back into the line
                s.alone = None;
            }
        }
        match ev {
            Event::Start(tag) => match tag {
                Tag::Paragraph | Tag::HtmlBlock => {
                    let alone = s.alone.take();
                    s.flush();
                    s.alone = alone;
                }
                Tag::Heading { level, .. } => {
                    s.flush();
                    s.heading = Some(match level {
                        HeadingLevel::H1 => 1,
                        HeadingLevel::H2 => 2,
                        HeadingLevel::H3 => 3,
                        HeadingLevel::H4 => 4,
                        HeadingLevel::H5 => 5,
                        HeadingLevel::H6 => 6,
                    });
                }
                Tag::BlockQuote(_) => {
                    s.flush();
                    s.quote += 1;
                }
                Tag::CodeBlock(kind) => {
                    s.flush();
                    let lang = match kind {
                        CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or("").to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    s.code = Some((lang, String::new()));
                }
                Tag::List(start) => {
                    s.flush();
                    s.lists.push(start);
                }
                Tag::Item => {
                    s.flush();
                    let marker = match s.lists.last_mut() {
                        Some(Some(n)) => {
                            let m = format!("{n}.");
                            *n += 1;
                            m
                        }
                        _ => "•".to_string(),
                    };
                    s.marker = Some(marker);
                }
                Tag::Table(_) => {
                    s.flush();
                    s.table = Some(Vec::new());
                }
                Tag::TableHead => {
                    s.head = true;
                    s.row.clear();
                }
                Tag::TableRow => s.row.clear(),
                Tag::TableCell => {
                    s.in_cell = true;
                    s.inline = Some(Inline::default());
                }
                Tag::Emphasis => s.inl().mark("*"),
                Tag::Strong => s.inl().mark("**"),
                Tag::Strikethrough => s.inl().mark("~~"),
                Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                    let url = safe_url(&dest_url);
                    if url.is_some() {
                        s.inl().mark("[");
                    }
                    s.links.push(url);
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph | TagEnd::HtmlBlock => s.flush(),
                TagEnd::Heading(_) => {
                    s.flush();
                    s.heading = None;
                }
                TagEnd::BlockQuote(_) => {
                    s.flush();
                    s.quote = s.quote.saturating_sub(1);
                }
                TagEnd::CodeBlock => {
                    if let Some((lang, mut text)) = s.code.take() {
                        while text.ends_with('\n') {
                            text.pop();
                        }
                        s.marker = None;
                        s.push(Kind::Code { lang, text }, Inline::default());
                    }
                }
                TagEnd::List(_) => {
                    s.flush();
                    s.lists.pop();
                }
                TagEnd::Item => {
                    s.flush();
                    s.marker = None;
                }
                TagEnd::TableCell => {
                    s.in_cell = false;
                    let mut cell = s.inline.take().unwrap_or_default();
                    if s.head && !cell.is_blank() {
                        cell.md = format!("**{}**", cell.md.trim());
                    }
                    s.row.push(cell);
                }
                TagEnd::TableHead | TagEnd::TableRow => {
                    s.head = false;
                    let row = std::mem::take(&mut s.row);
                    if let Some(t) = s.table.as_mut() {
                        t.push(row);
                    }
                }
                TagEnd::Table => {
                    if let Some(rows) = s.table.take() {
                        if !rows.is_empty() {
                            s.push(Kind::Table(rows), Inline::default());
                        }
                    }
                }
                TagEnd::Emphasis => s.inl().mark("*"),
                TagEnd::Strong => s.inl().mark("**"),
                TagEnd::Strikethrough => s.inl().mark("~~"),
                TagEnd::Link | TagEnd::Image => {
                    if let Some(Some(url)) = s.links.pop() {
                        let i = s.inl();
                        i.md.push_str("](");
                        i.md.push_str(&url);
                        i.md.push(')');
                    }
                }
                _ => {}
            },
            Event::Text(t) => match s.code.as_mut() {
                Some((_, code)) => code.extend(t.chars().filter(|&c| c != PLACEHOLDER)),
                None => s.inl().text(&t),
            },
            Event::Code(t) => s.inl().code(&t),
            Event::Html(t) | Event::InlineHtml(t) => {
                let i = s.inl();
                for (n, line) in t.trim_end_matches('\n').split('\n').enumerate() {
                    if n > 0 {
                        i.newline();
                    }
                    i.text(line);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if s.inline.is_some() {
                    s.inl().newline();
                }
            }
            Event::Rule => {
                s.flush();
                s.push(Kind::Rule, Inline::default());
            }
            Event::InlineMath(t) | Event::DisplayMath(t) => s.inl().math(&t),
            Event::FootnoteReference(t) => s.inl().text(&format!("[{t}]")),
            Event::TaskListMarker(done) => s.inl().text(if done { "☑ " } else { "☐ " }),
        }
    }
    // a reply cut off mid-stream: show what's there
    if let Some((lang, text)) = s.code.take() {
        s.push(Kind::Code { lang, text }, Inline::default());
    }
    s.in_cell = false;
    s.flush();
    s.blocks
}

/// Plain text of the whole reply as the user sees it (for tests and fallbacks).
#[allow(dead_code)]
pub fn plain(blocks: &[Block]) -> String {
    blocks
        .iter()
        .map(|b| match &b.kind {
            Kind::Code { text, .. } => text.clone(),
            Kind::Math(t) => crate::math::line(t).0.replace([crate::math::VAR.0, crate::math::VAR.1], ""),
            Kind::Table(rows) => rows.iter().map(|r| r.iter().map(|c| c.plain.as_str()).collect::<Vec<_>>().join(" | ")).collect::<Vec<_>>().join("\n"),
            Kind::Item(m) => format!("{m} {}", b.text.plain),
            _ => b.text.plain.clone(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(b: &[Block]) -> Vec<String> {
        b.iter()
            .map(|b| match &b.kind {
                Kind::Para => format!("p{}:{}", b.quote, b.text.plain),
                Kind::Heading(l) => format!("h{l}:{}", b.text.plain),
                Kind::Item(m) => format!("li{}{m}:{}", b.depth, b.text.plain),
                Kind::Code { lang, text } => format!("code[{lang}]:{text}"),
                Kind::Math(t) => format!("math:{t}"),
                Kind::Rule => "hr".into(),
                Kind::Table(r) => format!("table{}x{}", r.len(), r[0].len()),
            })
            .collect()
    }

    #[test]
    fn blocks() {
        let b = parse("# Title\n\nSome **bold** and `code`.\n\n- one\n- two\n  1. nested\n\n> quoted\n\n---\n\n```rust\nfn x() {}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n");
        assert_eq!(kinds(&b), vec![
            "h1:Title", "p0:Some bold and code.", "li1•:one", "li1•:two", "li21.:nested", "p1:quoted", "hr", "code[rust]:fn x() {}", "table2x2",
        ]);
        assert_eq!(b[0].text.md, "**Title**");
        assert_eq!(b[1].text.md, "Some **bold** and `code`\\.");
        assert!(b[3].tight && !b[2].tight);
    }

    #[test]
    fn inline_output_is_always_accepted_by_slint() {
        for src in [
            "a <b>html</b> & {braces} \u{e541} [x](javascript:alert(1)) [ok](https://e.com/a b) <https://x.y>",
            "**unclosed bold and *italic",
            "``code with ` tick`` and `` ` ``",
            "1. a\n2. b\n\n10) c",
            "| half | table\n|---",
            "```py\nprint('streaming, no closing fence'",
            "text\\ with \\* escapes # not a heading\n- and lines",
        ] {
            for b in parse(src) {
                let inl: Vec<&Inline> = match &b.kind {
                    Kind::Table(rows) => rows.iter().flatten().collect(),
                    _ => vec![&b.text],
                };
                for i in inl {
                    assert!(slint::StyledText::from_markdown(&i.md).is_ok(), "{src:?} -> {:?}", i.md);
                    assert!(!i.md.contains('\u{e541}'));
                }
            }
        }
    }

    #[test]
    fn formulas() {
        let b = parse("The nearest prime to $1000239839392$ is $N-1$.\n\n1. **Check $x_1$:** ok\n\n$$\\frac{a}{b}$$\n\nIt costs $5 and $10 today.\n\n\\[ x = 1 \\]\n\nHere $y$ stays.");
        assert_eq!(kinds(&b), vec!["p0:The nearest prime to 1000239839392 is N−1.", "li11.:Check x₁: ok", "math:\\frac{a}{b}", "p0:It costs $5 and $10 today.", "math:x = 1", "p0:Here y stays."]);
        assert!(b[0].text.md.contains("*N*"));
        assert_eq!(kinds(&parse("$\\frac{1}{2}$")), vec!["math:\\frac{1}{2}"]);
        assert_eq!(kinds(&parse("So $$x=1$$ holds."))[1], "math:x=1");
        assert!(to_html("$a<b$").contains("<math"));
        for x in &b {
            assert!(slint::StyledText::from_markdown(&x.text.md).is_ok());
        }
    }

    #[test]
    fn links_and_streaming_code() {
        let b = parse("See [the docs](https://example.com/x?a=1) or [this](file:///c:/x).");
        assert_eq!(b[0].text.md, "See [the docs](https://example.com/x?a=1) or this\\.");
        let b = parse("Here:\n```py\nprint(1)");
        assert_eq!(kinds(&b), vec!["p0:Here:", "code[py]:print(1)"]);
    }

    #[test]
    fn html_is_safe() {
        let h = to_html("**hi** <script>alert(1)</script> [x](javascript:alert(1)) [y](https://e.example) ![i](https://e.example/a.png)");
        assert!(h.contains("<strong>hi</strong>"));
        assert!(!h.contains("<script"), "{h}");
        assert!(h.contains("&lt;script&gt;"));
        assert!(!h.contains("javascript:"), "{h}");
        assert!(h.contains("href=\"https://e.example\""));
        assert!(!h.contains("<img"));
    }
}
