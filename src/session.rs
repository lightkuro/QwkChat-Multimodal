//! One chat: its messages, its mode and its system prompt. All text is in [`SecureText`] (locked, wiped).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use zeroize::Zeroize;

use crate::api::{ChatMessage, ChatRequest, Dialect, Role, Thinking, ToolCall};
use crate::attach::Picture;
use crate::files::{Perm, TextFile, Undo};
use crate::media::Media;
use crate::clip::Clip;
use crate::secure::SecureText;
use crate::tools::{self, Offer};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Lives only in this window's memory; wiped on Clear and on close, and the model is unloaded after.
    Temporary,
    /// Kept encrypted on disk (see `vault`).
    Saved,
}

/// Which page a session belongs to: a chat with a model, or pictures or speech made straight away (no chat model
/// involved, so none is loaded).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Compose {
    #[default]
    Chat,
    Picture,
    Speech,
}

impl Compose {
    pub fn key(self) -> &'static str {
        match self {
            Compose::Chat => "chat",
            Compose::Picture => "picture",
            Compose::Speech => "speech",
        }
    }

    pub fn from_key(k: &str) -> Compose {
        // (or the page's name)
        [Compose::Picture, Compose::Speech].into_iter().find(|c| c.key() == k.trim_end_matches('s')).unwrap_or_default()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct ChatId(pub u64);

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl ChatId {
    /// Saved chats get a random id (it is their file name), temporary ones a counter.
    pub fn new(mode: Mode) -> Self {
        match mode {
            Mode::Saved => {
                let mut b = [0u8; 8];
                getrandom::fill(&mut b).expect("random");
                ChatId(u64::from_le_bytes(b) | 1)
            }
            Mode::Temporary => ChatId(NEXT_ID.fetch_add(1, Ordering::Relaxed)),
        }
    }
}

/// A search result as the chat shows it (title and link).
#[derive(Clone, Debug, Default)]
pub struct Link {
    pub title: String,
    pub url: String,
}

#[derive(Clone)]
pub struct Message {
    pub role: Role,
    pub content: SecureText,
    /// the model's thinking; shown folded, never sent back to the model
    pub reasoning: SecureText,
    /// set when a reply ended in an error or was stopped (shown under it)
    pub note: Option<String>,
    /// "70.5 tok/s · 412 tokens" for finished replies
    pub stats: Option<String>,
    /// when the model started thinking, and how long it thought once it stopped
    pub think_start: Option<Instant>,
    pub think_secs: Option<u64>,
    /// pictures sent with a user message, or made for the chat (those are never sent to the model)
    pub images: Vec<Picture>,
    /// recordings and videos sent with a user message
    pub media: Vec<Media>,
    /// text files sent with a user message: the model gets them after its words
    pub files: Vec<TextFile>,
    /// how to undo the change to a file this row made
    pub undo: Option<Undo>,
    /// the tool whose result this is ("" for searches in older chats)
    pub tool_name: String,
    /// speech made for the chat
    pub clip: Option<Clip>,
    /// the command that makes this picture or speech again (it holds the prompt or text)
    pub made: Option<SecureText>,
    /// the tools an assistant message asked for (web searches, pictures, speech)
    pub tool_calls: Vec<ToolCall>,
    /// for a tool message: the call it answers, and the results it found
    pub tool_call_id: Option<String>,
    pub links: Vec<Link>,
    /// set on what an extension or plugin added (and the command that asked for it): its name. These rows are
    /// shown, and kept with a saved chat, but never sent to the model.
    pub aside: Option<String>,
    /// a reply that was read aloud keeps its sound in `clip`; this says with which voice (another voice reads anew)
    pub heard: String,
    /// in a scene: which agent says this (its id and name)
    pub speaker: Option<(String, String)>,
}

impl Message {
    pub fn new(role: Role, content: &str) -> Self {
        Self {
            role,
            content: SecureText::from_str(content),
            reasoning: SecureText::new(),
            note: None,
            stats: None,
            think_start: None,
            think_secs: None,
            images: Vec::new(),
            media: Vec::new(),
            files: Vec::new(),
            undo: None,
            tool_name: String::new(),
            clip: None,
            made: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            links: Vec::new(),
            aside: None,
            heard: String::new(),
            speaker: None,
        }
    }

    /// Is `clip` this reply read aloud (and not something made for the chat)?
    pub fn is_reading(&self) -> bool {
        self.clip.is_some() && !self.heard.is_empty()
    }

    /// What the first tool call asked for (its query, prompt or text), for showing.
    pub fn call_subject(&self) -> Option<String> {
        let c = self.tool_calls.first()?;
        let v: serde_json::Value = serde_json::from_str(c.args.as_str()).ok()?;
        Some(tools::subject(&c.name, &v)).filter(|t| !t.is_empty())
    }

    /// "Searched the web for “…”", "Making a picture: “…”"
    pub fn call_label(&self, running: bool) -> String {
        let name = self.tool_calls.first().map(|c| c.name.as_str()).unwrap_or("");
        let l = tools::label(name, &self.call_subject().unwrap_or_default(), running);
        match self.tool_calls.len() {
            0 | 1 => l,
            n => format!("{l} and {} more", n - 1),
        }
    }
}

impl Zeroize for Message {
    fn zeroize(&mut self) {
        self.content.zeroize();
        self.reasoning.zeroize();
        if let Some(n) = self.note.as_mut() {
            n.zeroize();
        }
        self.note = None;
        if let Some(s) = self.stats.as_mut() {
            s.zeroize();
        }
        self.stats = None;
        for p in self.images.iter_mut() {
            p.data.zeroize();
            p.thumb.rgba.zeroize();
            if let Some(b) = p.big.as_mut() {
                b.rgba.zeroize();
            }
        }
        self.images.clear();
        self.media.clear();
        for f in self.files.iter_mut() {
            f.name.zeroize();
            f.text.zeroize();
        }
        self.files.clear();
        self.undo = None;
        self.clip = None;
        self.made = None;
        for c in self.tool_calls.iter_mut() {
            c.args.zeroize();
            c.id.zeroize();
            c.name.zeroize();
        }
        self.tool_calls.clear();
        if let Some(id) = self.tool_call_id.as_mut() {
            id.zeroize();
        }
        self.tool_call_id = None;
        for l in self.links.iter_mut() {
            l.title.zeroize();
            l.url.zeroize();
        }
        self.links.clear();
        self.aside = None;
        self.heard.zeroize();
        self.speaker = None;
    }
}

/// A `/compact`: the messages before `at` stay in the chat to read, but from then on only `summary` stands for
/// them in what the model gets.
#[derive(Clone)]
pub struct Compaction {
    pub at: usize,
    pub summary: SecureText,
}

/// Someone in a scene two agents play: which agent, and what's different about them here ("" or None: as the agent).
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Actor {
    pub agent: String,
    pub name: String,
    /// who they are in this scene, on top of the agent's instructions
    pub part: String,
    pub model: String,
    pub effort: Option<crate::api::Effort>,
    pub voice: String,
    pub voice_model: String,
    /// how they say it (or, without a voice, what they sound like)
    pub style: String,
}

#[derive(Clone)]
pub struct Session {
    pub id: ChatId,
    pub mode: Mode,
    pub system_prompt: SecureText,
    pub messages: Vec<Message>,
    /// thinking level and cap for this chat only (a new chat starts at Default, no cap)
    pub thinking: Thinking,
    /// web search offered to the model in this chat (off for every new chat)
    pub search: bool,
    /// the model may make pictures in this chat
    pub create: bool,
    /// the model knows of the voice in this chat: how to write for it, and that it can make clips (None: as its agent
    /// says)
    pub knows_voice: Option<bool>,
    /// conversation mode: short replies, spoken aloud
    pub talk: bool,
    /// the folders the model can look into, and what it may do without asking (None: as Settings says)
    pub dirs: Vec<std::path::PathBuf>,
    pub perm: Option<Perm>,
    /// this chat's own voice (a library id) and voice model ("" for each: the agent's, or Settings')
    pub voice: String,
    pub voice_model: String,
    /// who plays in this chat's scene (none, or two)
    pub cast: Vec<Actor>,
    /// its page
    pub compose: Compose,
    /// every compaction, oldest first; the last one decides what the model gets
    pub compactions: Vec<Compaction>,
    /// the model this chat talks to (an id the tray knows: a Strata preset or `llama:<name>`); "" follows the
    /// default
    pub model: String,
    /// the agent whose instructions the chat uses ("" for none, or the default instructions)
    pub agent: String,
    /// the user's own title ("": from the first message)
    pub name: String,
    /// the folder it's in (saved chats; 0: none)
    pub folder: u64,
    /// unix seconds (saved chats)
    pub created: u64,
    pub updated: u64,
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl Session {
    pub fn new(mode: Mode) -> Self {
        let now = now_secs();
        Self {
            id: ChatId::new(mode),
            mode,
            system_prompt: SecureText::new(),
            messages: Vec::new(),
            thinking: Thinking::default(),
            search: false,
            create: false,
            knows_voice: None,
            talk: false,
            dirs: Vec::new(),
            perm: None,
            voice: String::new(),
            voice_model: String::new(),
            cast: Vec::new(),
            compose: Compose::Chat,
            compactions: Vec::new(),
            model: String::new(),
            agent: String::new(),
            name: String::new(),
            folder: 0,
            created: now,
            updated: now,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty() && self.compactions.is_empty()
    }

    /// The summary the model gets in place of the compacted messages ("" if none).
    pub fn summary(&self) -> &str {
        self.compactions.last().map(|c| c.summary.as_str()).unwrap_or("")
    }

    /// The first message the model still gets.
    pub fn context_start(&self) -> usize {
        self.compactions.last().map(|c| c.at.min(self.messages.len())).unwrap_or(0)
    }

    /// The messages the model still gets.
    pub fn in_context(&self) -> &[Message] {
        &self.messages[self.context_start()..]
    }

    /// Is there anything new to compact (a user message since the last compaction)?
    pub fn can_compact(&self) -> bool {
        self.in_context().iter().any(|m| m.role == Role::User && m.aside.is_none())
    }

    /// Put `summary` in place of every message so far (they stay in the chat to read).
    pub fn compact(&mut self, summary: &str) {
        self.compactions.push(Compaction { at: self.messages.len(), summary: SecureText::from_str(summary) });
    }

    /// The compaction right after message `i`, if any (shown there in the chat).
    pub fn compaction_after(&self, i: usize) -> Option<&Compaction> {
        self.compactions.iter().rev().find(|c| c.at == i + 1)
    }

    pub fn push_user(&mut self, text: &str) {
        self.messages.push(Message::new(Role::User, text));
    }

    /// A copy for a request: without the sounds, made pictures and what files held before, which no request holds
    /// (they'd be copied for nothing), and with the text files in the words they came with.
    pub fn for_request(&mut self) -> Session {
        let kept: Vec<(Option<Clip>, Option<Undo>, Vec<Picture>)> = self
            .messages
            .iter_mut()
            .map(|m| (m.clip.take(), m.undo.take(), if m.role != Role::User || m.aside.is_some() { std::mem::take(&mut m.images) } else { Vec::new() }))
            .collect();
        let mut copy = self.clone();
        for m in copy.messages.iter_mut().filter(|m| !m.files.is_empty()) {
            let files = std::mem::take(&mut m.files);
            crate::files::into_text(&mut m.content, &files);
        }
        for (m, (clip, undo, images)) in self.messages.iter_mut().zip(kept) {
            m.clip = clip;
            m.undo = undo;
            if m.images.is_empty() {
                m.images = images;
            }
        }
        copy
    }

    /// Start an empty assistant reply to stream into.
    pub fn begin_reply(&mut self) -> usize {
        self.messages.push(Message::new(Role::Assistant, ""));
        self.messages.len() - 1
    }

    /// The request for the next reply: system prompt, then every finished message since the last compaction (the
    /// empty reply being streamed into, and replies that failed with nothing in them, are left out; thinking is
    /// never sent).
    pub fn request<'a>(&'a self, model: &'a str, dialect: Dialect, system: &'a SecureText, offer: Offer) -> ChatRequest<'a> {
        let mut messages = Vec::with_capacity(self.messages.len() + 1);
        if !system.is_empty() {
            messages.push(ChatMessage::text(Role::System, system.as_str()));
        }
        for m in self.in_context() {
            if m.aside.is_some() || (m.role == Role::Assistant && m.content.is_empty() && m.tool_calls.is_empty()) {
                continue;
            }
            messages.push(ChatMessage {
                role: m.role,
                content: m.content.as_str(),
                // (made pictures aren't sent: the model is only told they were made)
                images: if m.role == Role::User { &m.images } else { &[] },
                media: if m.role == Role::User { &m.media } else { &[] },
                tool_calls: &m.tool_calls,
                tool_call_id: m.tool_call_id.as_deref(),
            });
        }
        ChatRequest { model, messages, max_tokens: None, thinking: self.thinking, dialect, tools: offer.json(), sampling: Default::default(), switches: Vec::new() }
    }

    /// The system message: the chat's own prompt, notes on the tools offered, and the summary of compacted messages.
    pub fn system_text(&self, offer: Offer) -> SecureText {
        let mut t = SecureText::new();
        t.push_str(self.system_prompt.as_str());
        if offer.any() {
            if !t.is_empty() {
                t.push_str("\n\n");
            }
            t.push_str(&offer.note());
        }
        if !self.summary().is_empty() {
            if !t.is_empty() {
                t.push_str("\n\n");
            }
            t.push_str("Earlier messages of this conversation were compacted. Summary of them:\n\n");
            t.push_str(self.summary());
        }
        t
    }

    /// The user's own title, or a short one from the first message (for the chat list).
    pub fn title(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        let first = self.messages.iter().find(|m| m.role == Role::User).map(|m| m.content.as_str()).unwrap_or("");
        let line = first.lines().next().unwrap_or("").trim();
        if let (true, Some(x)) = (line.is_empty(), self.messages.iter().find(|m| m.role == Role::User).and_then(|m| m.media.first())) {
            return x.title().to_string();
        }
        if let (true, Some(f)) = (line.is_empty(), self.messages.iter().find(|m| m.role == Role::User).and_then(|m| m.files.first())) {
            return f.name.clone();
        }
        if line.is_empty() {
            return if self.compactions.is_empty() { "New chat".into() } else { "Compacted chat".into() };
        }
        if line.chars().count() > 48 { format!("{}…", line.chars().take(47).collect::<String>()) } else { line.to_string() }
    }

    /// Wipe every message (and the system prompt).
    pub fn wipe(&mut self) {
        for m in self.messages.iter_mut() {
            m.zeroize();
        }
        self.messages.clear();
        self.messages.shrink_to_fit();
        self.system_prompt.zeroize();
        self.name.zeroize();
        self.dirs.clear();
        self.perm = None;
        for c in self.compactions.iter_mut() {
            c.summary.zeroize();
        }
        self.compactions.clear();
    }
}

impl Zeroize for Session {
    fn zeroize(&mut self) {
        self.wipe();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.wipe();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_skips_empty_replies_and_thinking() {
        let mut s = Session::new(Mode::Temporary);
        s.system_prompt.push_str("Be brief.");
        s.push_user("hi");
        let i = s.begin_reply();
        s.messages[i].reasoning.push_str("thinking…");
        s.messages[i].content.push_str("Hello!");
        // an extension's rows are shown but never sent
        s.push_user("/image a cat");
        s.messages.last_mut().unwrap().aside = Some("Pictures".into());
        let j = s.begin_reply();
        s.messages[j].aside = Some("Pictures".into());
        s.messages[j].content.push_str("made a picture");
        s.push_user("again");
        s.begin_reply();
        let none = Offer::default();
        let web = Offer { web: true, ..none };
        let sys = s.system_text(none);
        let r = s.request("m", Dialect::Strata, &sys, none);
        let roles: Vec<_> = r.messages.iter().map(|m| (m.role, m.content)).collect();
        assert_eq!(roles, vec![(Role::System, "Be brief."), (Role::User, "hi"), (Role::Assistant, "Hello!"), (Role::User, "again")]);
        assert!(r.tools.is_empty());
        drop(r);
        // compacting keeps the messages to read, but the model gets the summary in their place
        let i = s.messages.len() - 1;
        s.messages[i].content.push_str("Again!");
        assert!(s.can_compact());
        s.compact("They said hi.");
        assert!(!s.can_compact());
        assert_eq!(s.messages.len(), 6);
        assert!(s.compaction_after(5).is_some() && s.compaction_after(4).is_none());
        let sys = s.system_text(web);
        assert!(sys.as_str().starts_with("Be brief.") && sys.as_str().contains("web_search") && sys.as_str().ends_with("They said hi."));
        let r = s.request("m", Dialect::Strata, &sys, web);
        assert_eq!(r.messages.len(), 1, "only the system message: the rest was compacted");
        assert!(r.tools.contains("web_search"));
        drop(r);
        s.push_user("next");
        let sys = s.system_text(none);
        let r = s.request("m", Dialect::Strata, &sys, none);
        assert_eq!(r.messages.iter().map(|m| m.content).collect::<Vec<_>>()[1..], ["next"]);
        drop(r);
        // a second compaction covers the first summary too (the model wrote it from the summary plus "next")
        s.compact("They said hi, then next.");
        assert_eq!(s.summary(), "They said hi, then next.");
        assert_eq!(s.context_start(), 7);
        s.wipe();
        assert!(s.is_empty() && s.system_prompt.is_empty());
    }

    #[test]
    fn text_files_go_with_the_words() {
        let mut s = Session::new(Mode::Temporary);
        s.push_user("");
        s.messages[0].files.push(TextFile { name: "plan.md".into(), text: SecureText::from_str("buy milk") });
        s.messages[0].undo = Some(Undo { path: "x".into(), before: None, mark: 1 });
        assert_eq!(s.title(), "plan.md");
        let c = s.for_request();
        assert_eq!(c.messages[0].content.as_str(), "The file “plan.md”:\n\n```text\nbuy milk\n```");
        assert!(c.messages[0].files.is_empty() && c.messages[0].undo.is_none());
        assert!(s.messages[0].content.is_empty() && s.messages[0].files.len() == 1 && s.messages[0].undo.is_some(), "the chat keeps its own");
    }

    #[test]
    fn made_pictures_stay_here() {
        let mut s = Session::new(Mode::Temporary);
        s.push_user("draw a cat");
        s.messages[0].images.push(crate::attach::tests::tiny_picture());
        let i = s.begin_reply();
        s.messages[i].tool_calls.push(ToolCall { id: "c1".into(), name: tools::IMAGE.into(), args: SecureText::from_str("{\"prompt\":\"a cat\"}") });
        assert_eq!(s.messages[i].call_label(true), "Making a picture: “a cat”");
        let mut t = Message::new(Role::Tool, "Done.");
        t.tool_call_id = Some("c1".into());
        t.images.push(crate::attach::tests::tiny_picture());
        s.messages.push(t);
        let sys = SecureText::new();
        let r = s.request("m", Dialect::Strata, &sys, Offer { image: true, ..Offer::default() });
        assert_eq!(r.messages.iter().map(|m| m.images.len()).collect::<Vec<_>>(), [1, 0, 0]);
        assert_eq!(Compose::from_key("picture"), Compose::Picture);
        assert_eq!(Compose::from_key(""), Compose::Chat);
    }
}
