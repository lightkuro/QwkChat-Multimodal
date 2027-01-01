//! "Find a setting" in Settings: which settings there are, and where. The window (`SettingsSheet`) opens the page and
//! lights the line up.

use crate::{App, Bridge, PickItem};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

/// One setting: its name as the window knows it (`label`, or `find` where labels repeat), the title of its card, its
/// page (a tab, or "editor" / "voices"), the Fine-tune part it's in ("" when it's in plain sight), and other words
/// people may look for.
pub struct Setting(pub &'static str, pub &'static str, pub &'static str, pub &'static str, pub &'static str);

pub const SETTINGS: &[Setting] = &[
    Setting("New chats use", "New chats", "models", "", "default model start"),
    Setting("Load while I type", "New chats", "models", "", "autostart preload faster"),
    Setting("Unload after", "New chats", "models", "load", "autostart memory time"),
    Setting("Per-chat models", "New chats", "models", "load", "qwktray gateway switch"),
    Setting("Pins and folders", "Model menu", "models", "menu", "pinned order list sort"),
    Setting("Defaults for", "Model defaults", "models", "", "model options conversational mode"),
    Setting("Context size", "Model defaults", "models", "", "tokens window memory"),
    Setting("Temperature", "Model defaults", "models", "sampling", "sampling creative random"),
    Setting("Repeat penalty", "Model defaults", "models", "sampling", "sampling loops repetition"),
    Setting("Top-p", "Model defaults", "models", "sampling", "sampling top p nucleus"),
    Setting("Presence penalty", "Model defaults", "models", "sampling", "sampling"),
    Setting("Top-k", "Model defaults", "models", "sampling", "sampling top k"),
    Setting("Max tokens", "Model defaults", "models", "sampling", "sampling length limit reply"),
    Setting("Min-p", "Model defaults", "models", "sampling", "sampling min p"),
    Setting("Switch files", "Model defaults", "models", "switches", "extra model switches profiles json nemotron conversational"),
    Setting("Your agents", "Your agents", "agents", "", "agent new persona character"),
    Setting("Global pre-prompt text", "Global pre-prompt", "agents", "", "before every system prompt instructions"),
    Setting("Instructions", "Basics", "editor", "", "system prompt persona"),
    Setting("Agent's model", "Basics", "editor", "", ""),
    Setting("Thinking", "Basics", "editor", "", "reasoning"),
    Setting("Agent's voice", "Voice and pictures", "editor", "", "speech"),
    Setting("Agent's voice pre-prompt", "Voice and pictures", "editor", "", "speech instructions"),
    Setting("Agent's picture model", "Voice and pictures", "editor", "agent-media", "images"),
    Setting("Agent's voice model", "Voice and pictures", "editor", "agent-media", "speech"),
    Setting("Use as a subagent", "Subagent", "editor", "", "tasks delegate"),
    Setting("Kept in", "Storage", "editor", "", "encrypt vault folder private"),
    Setting("Make pictures", "Pictures", "media", "", "images generate comfyui"),
    Setting("Picture model", "Pictures", "media", "", "images generate"),
    Setting("Picture size", "Pictures", "media", "", "images resolution"),
    Setting("Workflow", "Pictures", "media", "", "images comfyui preset steps"),
    Setting("Workflow for changes", "Pictures", "media", "", "images edit editing"),
    Setting("Read aloud", "Speech", "media", "", "speech tts speak talk"),
    Setting("Voice that reads", "Speech", "media", "", "speech tts library"),
    Setting("Delivery", "Speech", "media", "", "sounds like tone style voice"),
    Setting("Auto-read replies", "Speech", "media", "", "read new replies aloud speech automatic"),
    Setting("Speak while writing", "Speech", "media", "", "live speech stream"),
    Setting("Voice model", "Speech", "media", "speech", "tts speech"),
    Setting("Voice pre-prompt for", "Voice pre-prompt", "media", "", "speech instructions notes"),
    Setting("Voice pre-prompt text", "Voice pre-prompt", "media", "", "speech instructions notes"),
    Setting("Speech recognition", "Microphone", "media", "", "mic dictation listen hearing"),
    Setting("Interrupt by talking", "Microphone", "media", "", "mic barge in stop"),
    Setting("Speech server", "Microphone", "media", "mic", "audiocpp recognition"),
    Setting("Your voices", "Your voices", "voices", "", "voice library"),
    Setting("Keep new ones in", "Your voices", "voices", "", "voice encrypt folder"),
    Setting("Make a voice", "Make a voice", "voices", "", "describe design takes"),
    Setting("Add a recording", "Add a recording", "voices", "", "clone sample file wav voice"),
    Setting("Picture making", "Tool Use", "tools", "", "tools images model"),
    Setting("Clock and calculator", "Tool Use", "tools", "", "tools date time sums math"),
    Setting("Chat self-info", "Tool Use", "tools", "", "tools about this chat"),
    Setting("Permissions", "Tool Use", "tools", "", "ask before each run approve allow auto read only folders files code"),
    Setting("Search with", "Web search", "tools", "", "web internet searxng docker exa duckduckgo"),
    Setting("Search key", "Web search", "tools", "", "web api exa tavily brave"),
    Setting("SearXNG address", "Web search", "tools", "", "web server url"),
    Setting("Fall back to built-in", "Web search", "tools", "", "web fallback"),
    Setting("Route", "Web search", "tools", "", "web tor vpn proxy internet"),
    Setting("Proxy address", "Web search", "tools", "", "web socks route"),
    Setting("WireGuard file", "Web search", "tools", "", "web vpn route"),
    Setting("Run code", "Code", "tools", "", "python shell docker"),
    Setting("Where code runs", "Code", "tools", "", "container docker pc"),
    Setting("Internet access", "Code", "tools", "", "code network online"),
    Setting("Models may run code", "Code", "tools", "", "tool python"),
    Setting("Time limit", "Code", "tools", "code", "code seconds stop"),
    Setting("Docker image", "Code", "tools", "code", "container python"),
    Setting("Subagents", "Extra features", "extensions", "", "tasks delegate agents"),
    Setting("HTML preview", "Extra features", "extensions", "", "page browser web"),
    Setting("Previews go online", "Extra features", "extensions", "", "html internet libraries fonts"),
    Setting("Video input", "Extra features", "extensions", "", "watch movie"),
    Setting("Theater", "Extra features", "extensions", "", "two agents talk scene"),
    Setting("Plugins", "Plugins", "extensions", "", "programs commands add-ons"),
    Setting("Add a plugin", "Plugins", "extensions", "", "folder install programs"),
    Setting("Over Tailscale", "Access", "remote", "", "phone remote tailnet"),
    Setting("On my home network", "Access", "remote", "", "phone lan wifi"),
    Setting("Pairing code", "Pairing", "remote", "", "phone password pin"),
    Setting("Your code", "Pairing", "remote", "", "pairing own"),
    Setting("Who can pair", "Pairing", "remote", "", "tailnet devices"),
    Setting("Saved chats on phone", "Pairing", "remote", "", "remote history"),
    Setting("Address", "Pairing", "remote", "connection", "https http url certificate"),
    Setting("Home network", "Pairing", "remote", "connection", "lan https encrypted fingerprint certificate"),
    Setting("Firewall", "Pairing", "remote", "connection", "lan connect trouble"),
    Setting("Guest mode", "Guests", "remote", "", "visitors"),
    Setting("Guests at once", "Guests", "remote", "", "visitors limit"),
    Setting("Guest models", "Guests", "remote", "", "visitors"),
    Setting("Guest agents", "Guests", "remote", "", "visitors"),
    Setting("Invite friends online", "Guests", "remote", "", "link internet funnel guests"),
    Setting("Invite closes after", "Guests", "remote", "", "link friends hours"),
    Setting("Encryption", "Saved chats", "vault", "", "protection passphrase lock vault security"),
    Setting("Backup password", "Backup password", "vault", "", "lock second passphrase"),
    Setting("Size", "Look", "display", "", "zoom scale text bigger larger"),
    Setting("Light or dark", "Look", "display", "", "theme mode night"),
    Setting("Theme", "Look", "display", "", "color colour accent"),
    Setting("Font", "Fonts", "display", "", "text letters"),
    Setting("Code font", "Fonts", "display", "", "mono text"),
    Setting("App icon", "App", "display", "", "logo picture"),
    Setting("Updates", "App", "display", "", "version new release"),
];

/// The settings that fit what was typed, the best first: names that start with it, then names with it, then other
/// words. Every word typed has to be somewhere.
pub fn matches(typed: &str) -> Vec<usize> {
    let typed = typed.trim().to_lowercase();
    if typed.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(u8, usize)> = Vec::new();
    for (i, s) in SETTINGS.iter().enumerate() {
        let name = s.0.to_lowercase();
        let all = format!("{name} {} {}", s.1.to_lowercase(), s.4);
        if name.starts_with(&typed) {
            hits.push((0, i));
        } else if name.split(' ').any(|w| w.starts_with(&typed)) {
            hits.push((1, i));
        } else if name.contains(&typed) {
            hits.push((2, i));
        } else if typed.split_whitespace().all(|w| all.contains(w)) {
            hits.push((3, i));
        }
    }
    hits.sort();
    hits.into_iter().map(|h| h.1).take(8).collect()
}

/// What a page is called in the list.
fn page(s: &Setting) -> &'static str {
    match s.2 {
        "models" => "Models",
        "agents" => "Agents",
        "editor" => "Agent editor",
        "media" => "Pictures & voice",
        "voices" => "Voice library",
        "tools" => "Tools",
        "extensions" => "Extensions",
        "remote" => "Remote access",
        "vault" => "Security",
        _ => "Display",
    }
}

pub fn show(a: &App, typed: &str) {
    let b = a.ui.global::<Bridge>();
    let here = |s: &Setting| match s.0 {
        "Video input" => b.get_has_video(),
        "Theater" => b.get_has_theater(),
        "Backup password" => b.get_can_spare(),
        _ => s.2 != "vault" || b.get_saved_mode(),
    };
    let l: Vec<PickItem> = matches(typed).into_iter().filter(|i| here(&SETTINGS[*i])).map(|i| PickItem { id: i.to_string().into(), name: SETTINGS[i].0.into(), note: page(&SETTINGS[i]).into() }).collect();
    b.set_found(ModelRc::new(VecModel::from(l)));
}

/// Open the page of the one at `at` in the list, and say what to point at.
pub fn go(a: &mut App, at: usize) {
    let ui = a.ui.clone_strong();
    let b = ui.global::<Bridge>();
    let Some(s) = b.get_found().row_data(at).and_then(|p| p.id.parse::<usize>().ok()).and_then(|i| SETTINGS.get(i)) else { return };
    let tab = match s.2 {
        "editor" => "agents",
        "voices" => "media",
        t => t,
    };
    b.set_settings_tab(tab.into());
    if tab == "media" {
        b.set_voices_open(s.2 == "voices");
    }
    // an agent's settings: the one that's open, else the first there is
    if s.2 == "editor" && (b.get_ed_id().is_empty() || b.get_ed_default()) {
        match b.get_all_agents().iter().find(|p| p.id != "default") {
            Some(p) => crate::choices::edit_agent(a, &p.id),
            None => crate::choices::edit_agent(a, "new"),
        }
    }
    if s.2 == "agents" && !b.get_ed_id().is_empty() {
        crate::choices::leave_agent(a);
    }
    // (in the editor the sampling numbers are the agent's, on the models' page the model's)
    b.set_found_part(s.3.into());
    b.set_found_name(s.0.into());
    b.set_found_card(s.1.into());
    b.set_found_go(b.get_found_go() + 1);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(typed: &str) -> Vec<&'static str> {
        matches(typed).into_iter().map(|i| SETTINGS[i].0).collect()
    }

    #[test]
    fn finds_settings_by_name_and_by_other_words() {
        assert_eq!(names("temp")[0], "Temperature");
        assert_eq!(names("Tailscale")[0], "Over Tailscale");
        assert_eq!(names("autostart")[0], "Load while I type");
        assert!(names("vpn").contains(&"Route"));
        assert!(names("  phone code ").contains(&"Pairing code"));
        assert!(names("").is_empty() && names("qqqq").is_empty());
        assert!(names("a").len() <= 8);
    }

    #[test]
    fn every_setting_is_in_the_window() {
        let ui = include_str!("../ui/app.slint");
        let ui = &ui[ui.find("// ---- settings: the pieces").unwrap()..];
        for s in SETTINGS {
            let there = |n: &str| ["label", "find", "title"].iter().any(|k| ui.contains(&format!("{k}: \"{n}\""))) || ui.contains(&format!(": \"{n}\";"));
            assert!(there(s.0), "{} isn't in app.slint", s.0);
            assert!(ui.contains(&format!("title: \"{}\"", s.1)), "no card {}", s.1);
            assert!(s.3.is_empty() || ui.contains(&format!("part == \"{}\"", s.3)), "no part {}", s.3);
        }
    }
}
