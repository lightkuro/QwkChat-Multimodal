//! The app's own settings: models, how web search reaches the internet, and remote access. Kept in
//! `%LOCALAPPDATA%\QwkChat\settings.json`. No chat text, no passphrase and no key is ever written here.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::api::Sampling;
use crate::files::Perm;

use crate::secure::SecureText;
use serde_json::{Value, json};

/// What searches the web.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Engine {
    /// SearXNG in Docker, which this app starts and stops
    #[default]
    Docker,
    /// a SearXNG the user runs somewhere, by its address
    Own,
    /// a search service, with the user's key
    Key,
    /// the app itself, with search pages that need no key
    BuiltIn,
}

impl Engine {
    pub const ALL: [Engine; 4] = [Engine::Docker, Engine::Own, Engine::Key, Engine::BuiltIn];

    pub fn key(self) -> &'static str {
        match self {
            Engine::Docker => "docker",
            Engine::Own => "searxng",
            Engine::Key => "key",
            Engine::BuiltIn => "built-in",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Engine::Docker => "Docker",
            Engine::Own => "My SearXNG",
            Engine::Key => "Search key",
            Engine::BuiltIn => "Built-in",
        }
    }

    pub fn from_key(s: &str) -> Engine {
        Engine::ALL.into_iter().find(|e| e.key() == s || e.label() == s).unwrap_or_default()
    }
}

/// How searches, and pages the model reads, reach the internet. Tor and My VPN are containers beside SearXNG's, so
/// only the Docker engine has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Route {
    /// straight out (or through a VPN you run on the whole PC)
    #[default]
    Direct,
    /// through Tor (a Tor container beside SearXNG)
    Tor,
    /// through your own WireGuard VPN (a gluetun container with your .conf; nothing leaks if the tunnel drops)
    Vpn,
    /// through a SOCKS5/HTTP proxy you give (e.g. your VPN provider's)
    Proxy,
}

impl Route {
    pub const ALL: [Route; 4] = [Route::Direct, Route::Tor, Route::Vpn, Route::Proxy];

    pub fn key(self) -> &'static str {
        match self {
            Route::Direct => "direct",
            Route::Tor => "tor",
            Route::Vpn => "vpn",
            Route::Proxy => "proxy",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Route::Direct => "Direct",
            Route::Tor => "Tor",
            Route::Vpn => "My VPN",
            Route::Proxy => "Proxy",
        }
    }

    pub fn from_key(s: &str) -> Route {
        Route::ALL.into_iter().find(|r| r.key() == s || r.label() == s).unwrap_or_default()
    }
}

/// A model's own options, for every chat that uses it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelOptions {
    /// its template switches, where they differ from the default
    pub switches: BTreeMap<String, bool>,
    /// sampling for it (an agent's own settings win)
    pub sampling: Sampling,
}

/// What a code plugin was allowed when it was turned on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Grant {
    pub on: bool,
    /// it may run in private (temporary) chats too
    pub private: bool,
    /// the fingerprint of its folder when it was turned on: a plugin that changed since is off until turned on again
    pub hash: String,
    /// who gets its tools: "" nobody, "*" every chat, or an agent's id
    pub who: String,
}

/// The optional parts: pictures and speech (offered when QwkTray has a model for them), and code plugins (off
/// until turned on).
#[derive(Clone, Debug, PartialEq)]
pub struct Extensions {
    /// pictures with ComfyUI through QwkTray's gateway (shown only when the tray has an image model)
    pub images: bool,
    /// the image model's id ("" = the tray's)
    pub image_model: String,
    /// "1024x1024"
    pub image_size: String,
    /// a workflow name in the tray's workflow folder ("" = the tray's default)
    pub image_workflow: String,
    /// … and for changing pictures ("": the first that takes any)
    pub edit_workflow: String,
    /// speech with a voice model through QwkTray's gateway (shown only when the tray has one)
    pub voice: bool,
    /// the voice model's id ("" = the tray's default voice)
    pub voice_model: String,
    /// a voice of the library (see `voices`; "" = one made from the description), and how it should sound
    pub voice_name: String,
    pub voice_style: String,
    /// read each new reply aloud as it finishes
    pub auto_read: bool,
    /// new chats let the model make pictures and speech itself
    pub model_tools: bool,
    /// the model gets a clock and a calculator
    pub small_tools: bool,
    /// it can look up its own name, how full the context is, and what's on in the chat
    pub info_tool: bool,
    /// speak a reply while it's still being written, when the voice model fits beside the chat's
    pub live_voice: bool,
    /// speech recognition: the model's file ("" = the first found), the folder they're in, and the program
    pub hearing: String,
    pub hearing_folder: String,
    pub hearing_server: String,
    /// the microphone stays on while the app speaks (with headphones), so talking interrupts it
    pub barge_in: bool,
    /// models can hand work to the agents made as subagents
    pub subagents: bool,
    /// code blocks can be run (and pages shown): off until turned on
    pub run_code: bool,
    /// the model may run code itself
    pub run_tool: bool,
    /// what models may do in a new chat without asking, with code and attached folders
    pub perm: crate::files::Perm,
    /// on this PC, instead of in a container; the container's image ("": the usual one), whether it may use the
    /// internet, and the time limit in seconds
    pub run_on_pc: bool,
    pub run_image: String,
    pub run_net: bool,
    pub run_secs: u32,
    pub html: bool,
    pub html_net: bool,
    /// theater can be turned on in chats (an experiment)
    pub theater: bool,
    /// the video extension: videos can be attached
    pub video: bool,
    /// what models are told in spoken chats, where it was changed (see `voices::NOTES` for the parts)
    pub talk_notes: BTreeMap<String, String>,
    /// per plugin folder name
    pub plugins: BTreeMap<String, Grant>,
}

impl Default for Extensions {
    fn default() -> Self {
        Self { images: true, image_model: String::new(), image_size: "1024x1024".into(), image_workflow: String::new(), edit_workflow: String::new(), voice: true, voice_model: String::new(), voice_name: String::new(), voice_style: String::new(), auto_read: false, model_tools: false, small_tools: true, info_tool: true, live_voice: true, hearing: String::new(), hearing_folder: String::new(), hearing_server: String::new(), barge_in: false, subagents: true, run_code: false, run_tool: false, perm: Perm::Ask, run_on_pc: false, run_image: String::new(), run_net: false, run_secs: 30, html: false, html_net: false, theater: false, video: false, talk_notes: BTreeMap::new(), plugins: BTreeMap::new() }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub ext: Extensions,
    /// how large everything is drawn, in percent (0: by the window's size)
    pub zoom: u32,
    /// "light" or "dark"; "": as Windows is
    pub theme: String,
    /// the list of saved chats is shown
    pub side: bool,
    /// the colours (see `look::THEMES`), and the fonts ("": the usual ones)
    pub color: String,
    pub font: String,
    pub mono: String,
    /// which of the app's icons (see `look::ICONS`)
    pub icon: String,
    /// load the chat's model as soon as typing starts, and unload it again after this many seconds of nothing
    pub preload: bool,
    pub preload_secs: u32,
    /// new chats use this model ("" follows QwkTray's current one)
    pub default_model: String,
    /// switch models through QwkTray's gateway when it runs (otherwise only the tray's current model is used)
    pub use_gateway: bool,
    /// per model id
    pub models: BTreeMap<String, ModelOptions>,
    /// the model menu's order: ids at its top, and folders (name, ids)
    pub pinned: Vec<String>,
    pub model_folders: Vec<(String, Vec<String>)>,
    /// shows the settings few people need
    pub advanced: bool,
    /// put in front of every system prompt (chats, agents, subagents; not guests), when it's on
    pub before_on: bool,
    pub before: String,
    /// built-in or user profiles turned off (by id)
    pub profiles_off: Vec<String>,
    pub engine: Engine,
    /// built-in search takes over when the engine can't (never on the Tor and My VPN routes)
    pub search_fallback: bool,
    /// the user's own SearXNG (My SearXNG)
    pub searxng: String,
    pub route: Route,
    /// socks5h://host:port or http://host:port (Proxy route)
    pub proxy: String,
    /// a WireGuard .conf file (My VPN route)
    pub wireguard: String,
    /// SearXNG's port on 127.0.0.1
    pub search_port: u16,
    /// serve the open chat on this PC's Tailscale address
    pub remote: bool,
    pub remote_port: u16,
    /// only devices signed in as the same Tailscale user as this PC
    pub remote_own_devices: bool,
    /// the page lists the saved chats, on the user's own devices
    pub remote_chats: bool,
    /// pair with the user's own code (when one is set) instead of a new random one each start
    pub remote_use_own_code: bool,
    /// the user's own code as `salt:hash` (Argon2id, hex); never the code itself
    pub remote_own_code: String,
    /// that code is easy to guess (accepted, but Settings says so)
    pub remote_own_code_weak: bool,
    /// no code at all: whoever can reach the page is let in
    pub remote_no_code: bool,
    /// guest mode: everyone who connects gets a chat of their own, limited to these models and agents
    pub guests: bool,
    pub guest_max: u32,
    /// guests over the internet: closes after this many hours, and the public port that may still be open (0: none)
    pub friends_hours: u32,
    pub friends_left: u16,
    pub guest_models: Vec<String>,
    pub guest_agents: Vec<String>,
    /// also (or only) on the home network's address, always with the pairing code; encrypted with a certificate of
    /// its own when `lan_https`
    pub lan: bool,
    pub lan_https: bool,
    /// through Tailscale Serve at https://<this PC>.ts.net/qchat/ (otherwise plain http on the tailnet address)
    pub remote_https: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { ext: Extensions::default(), zoom: 0, theme: String::new(), side: true, color: "blue".into(), font: String::new(), mono: String::new(), icon: "purple".into(), preload: false, preload_secs: 60, default_model: String::new(), use_gateway: true, models: BTreeMap::new(), pinned: Vec::new(), model_folders: Vec::new(), advanced: false, before_on: false, before: String::new(), profiles_off: Vec::new(), engine: Engine::Docker, search_fallback: true, searxng: String::new(), route: Route::Direct, proxy: String::new(), wireguard: String::new(), search_port: 8888, remote: false, remote_port: 8765, remote_own_devices: true, remote_chats: true, remote_use_own_code: false, remote_own_code: String::new(), remote_own_code_weak: false, remote_no_code: false, guests: false, guest_max: 3, friends_hours: 8, friends_left: 0, guest_models: Vec::new(), guest_agents: Vec::new(), lan: false, lan_https: false, remote_https: true }
    }
}

/// `%LOCALAPPDATA%\QwkChat`, or the folder in `QWKCHAT_DATA` (for tests, or a second set of chats; the old name of
/// the variable still counts, so nothing meant for a test folder ever lands in the real one).
pub fn app_dir() -> PathBuf {
    if let Some(d) = ["QWKCHAT_DATA", "QWENCHAT_DATA"].iter().filter_map(std::env::var_os).find(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    #[cfg(unix)]
    return crate::linux::data_home().join("qwkchat");
    #[cfg(windows)]
    data_in(&PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()))
}

/// The app was called Qwen Chat before: a folder with that name holds the chats made then, and stays in use where it
/// is (nothing is moved, so an old copy of the app and this one never see two different sets).
#[cfg_attr(unix, allow(dead_code))]
fn data_in(local: &std::path::Path) -> PathBuf {
    let old = local.join("Qwen Chat");
    if old.is_dir() { old } else { local.join("QwkChat") }
}

fn path() -> PathBuf {
    app_dir().join("settings.json")
}

impl Settings {
    pub fn load() -> Settings {
        let v: Value = std::fs::read_to_string(path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
        Self::from_json(&v)
    }

    fn from_json(v: &Value) -> Settings {
        let words = |v: &Value| v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>();
        let d = Settings::default();
        let s = &v["search"];
        let r = &v["remote"];
        let port = |x: &Value, def: u16| x.as_u64().and_then(|p| u16::try_from(p).ok()).filter(|&p| p >= 1024).unwrap_or(def);
        let m = &v["models"];
        let mut models = BTreeMap::new();
        for (id, o) in m["options"].as_object().into_iter().flatten() {
            let switches = o["switches"].as_object().map(|sw| sw.iter().filter_map(|(k, b)| Some((k.clone(), b.as_bool()?))).collect()).unwrap_or_default();
            let opt = ModelOptions { switches, sampling: Sampling::from_json(&o["sampling"]) };
            if opt != ModelOptions::default() {
                models.insert(id.clone(), opt);
            }
        }
        let e = &v["extensions"];
        let de = Extensions::default();
        let plugins = e["plugins"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, g)| (k.clone(), Grant { on: g["on"].as_bool().unwrap_or(false), private: g["private"].as_bool().unwrap_or(false), hash: g["hash"].as_str().unwrap_or("").to_string(), who: g["who"].as_str().unwrap_or("").to_string() }))
            .collect();
        let ext = Extensions {
            // (new keys: the old "images" and "voice" were off unless turned on)
            images: e["pictures"].as_bool().unwrap_or(true),
            image_size: e["image_size"].as_str().filter(|x| x.split_once('x').is_some_and(|(a, b)| a.parse::<u32>().is_ok() && b.parse::<u32>().is_ok())).unwrap_or(&de.image_size).to_string(),
            image_model: e["image_model"].as_str().unwrap_or("").to_string(),
            image_workflow: e["image_workflow"].as_str().unwrap_or("").to_string(),
            edit_workflow: e["edit_workflow"].as_str().unwrap_or("").to_string(),
            voice: e["speech"].as_bool().unwrap_or(true),
            voice_model: e["voice_model"].as_str().unwrap_or("").to_string(),
            voice_name: e["voice_name"].as_str().unwrap_or("").to_string(),
            voice_style: e["voice_style"].as_str().unwrap_or("").to_string(),
            auto_read: e["auto_read"].as_bool().unwrap_or(false),
            model_tools: e["model_tools"].as_bool().unwrap_or(false),
            small_tools: e["small_tools"].as_bool().unwrap_or(true),
            info_tool: e["info_tool"].as_bool().unwrap_or(true),
            live_voice: e["live_voice"].as_bool().unwrap_or(true),
            hearing: e["hearing"].as_str().unwrap_or("").to_string(),
            hearing_folder: e["hearing_folder"].as_str().unwrap_or("").to_string(),
            hearing_server: e["hearing_server"].as_str().unwrap_or("").to_string(),
            barge_in: e["barge_in"].as_bool().unwrap_or(false),
            theater: e["theater"].as_bool().unwrap_or(false),
            video: e["video"].as_bool().unwrap_or(false),
            talk_notes: e["talk_notes"].as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect(),
            subagents: e["subagents"].as_bool().unwrap_or(true),
            run_code: e["run"]["on"].as_bool().unwrap_or(false),
            run_tool: e["run"]["model"].as_bool().unwrap_or(false),
            // (before there were permissions, code could be let run without asking)
            perm: e["run"]["permissions"].as_str().and_then(Perm::from_key).map(Perm::kept).unwrap_or(if e["run"]["ask"].as_bool() == Some(false) { Perm::Auto } else { Perm::Ask }),
            run_on_pc: e["run"]["where"].as_str() == Some("pc"),
            run_image: e["run"]["image"].as_str().unwrap_or("").to_string(),
            run_net: e["run"]["internet"].as_bool().unwrap_or(false),
            run_secs: e["run"]["seconds"].as_u64().map(|n| n.clamp(5, 600) as u32).unwrap_or(30),
            html: e["html"]["on"].as_bool().unwrap_or(false),
            html_net: e["html"]["internet"].as_bool().unwrap_or(false),
            plugins,
        };
        Settings {
            ext,
            zoom: v["display"]["zoom"].as_u64().map(|z| z as u32).filter(|z| (70..=250).contains(z)).unwrap_or(0),
            theme: v["display"]["theme"].as_str().filter(|t| ["light", "dark"].contains(t)).unwrap_or("").to_string(),
            side: v["display"]["chat_list"].as_bool().unwrap_or(true),
            // (purple was called lilac at first)
            color: v["display"]["color"].as_str().map(|c| if c == "lilac" { "purple" } else { c }).unwrap_or(&d.color).to_string(),
            font: v["display"]["font"].as_str().unwrap_or("").to_string(),
            mono: v["display"]["code_font"].as_str().unwrap_or("").to_string(),
            // ("lilac" was the usual one before it got QwkTray's colours; the old one is "light")
            icon: v["display"]["icon"].as_str().filter(|i| *i != "lilac").unwrap_or(&d.icon).to_string(),
            preload: m["preload"].as_bool().unwrap_or(false),
            preload_secs: m["preload_seconds"].as_u64().filter(|n| [30, 60, 120].contains(n)).unwrap_or(60) as u32,
            default_model: m["default"].as_str().unwrap_or("").to_string(),
            use_gateway: m["use_gateway"].as_bool().unwrap_or(true),
            pinned: words(&m["pinned"]),
            model_folders: m["folders"].as_array().into_iter().flatten().filter_map(|f| Some((f["name"].as_str()?.to_string(), words(&f["models"])))).collect(),
            models,
            advanced: v["display"]["advanced"].as_bool().unwrap_or(false),
            before_on: m["before_each"]["on"].as_bool().unwrap_or(false),
            before: m["before_each"]["text"].as_str().unwrap_or("").to_string(),
            profiles_off: m["profiles_off"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect(),
            engine: Engine::from_key(s["engine"].as_str().unwrap_or("")),
            search_fallback: s["fallback"].as_bool().unwrap_or(true),
            searxng: s["address"].as_str().unwrap_or("").to_string(),
            route: Route::from_key(s["route"].as_str().unwrap_or("")),
            proxy: s["proxy"].as_str().unwrap_or("").to_string(),
            wireguard: s["wireguard"].as_str().unwrap_or("").to_string(),
            search_port: port(&s["port"], d.search_port),
            remote: r["enabled"].as_bool().unwrap_or(false),
            remote_port: port(&r["port"], d.remote_port),
            remote_own_devices: r["own_devices_only"].as_bool().unwrap_or(true),
            remote_chats: r["list_chats"].as_bool().unwrap_or(true),
            remote_use_own_code: r["code"].as_str() == Some("own"),
            remote_own_code: r["own_code_hash"].as_str().unwrap_or("").to_string(),
            remote_own_code_weak: r["own_code_weak"].as_bool().unwrap_or(false),
            remote_no_code: r["code"].as_str() == Some("none"),
            guests: r["guests"]["on"].as_bool().unwrap_or(false),
            guest_max: r["guests"]["max"].as_u64().unwrap_or(3).clamp(1, 10) as u32,
            friends_hours: r["guests"]["internet_hours"].as_u64().filter(|h| [1, 8, 24].contains(h)).unwrap_or(8) as u32,
            friends_left: r["guests"]["internet_port"].as_u64().unwrap_or(0) as u16,
            guest_models: words(&r["guests"]["models"]),
            guest_agents: words(&r["guests"]["agents"]),
            remote_https: r["https"].as_bool().unwrap_or(true),
            lan: r["lan"].as_bool().unwrap_or(false),
            lan_https: r["lan_https"].as_bool().unwrap_or(false),
        }
    }

    fn to_json(&self) -> Value {
        let options: serde_json::Map<String, Value> = self
            .models
            .iter()
            .filter(|(_, o)| **o != ModelOptions::default())
            .map(|(id, o)| (id.clone(), json!({"switches": o.switches, "sampling": o.sampling.to_json()})))
            .collect();
        let plugins: serde_json::Map<String, Value> = self.ext.plugins.iter().map(|(k, g)| (k.clone(), json!({"on": g.on, "private": g.private, "hash": g.hash, "who": g.who}))).collect();
        let e = &self.ext;
        json!({
            "display": {"zoom": self.zoom, "theme": if self.theme.is_empty() { "windows" } else { &self.theme }, "chat_list": self.side, "advanced": self.advanced, "color": self.color, "font": self.font, "code_font": self.mono, "icon": self.icon},
            "extensions": {"pictures": e.images, "image_model": e.image_model, "image_size": e.image_size, "image_workflow": e.image_workflow, "edit_workflow": e.edit_workflow, "speech": e.voice,
                "voice_model": e.voice_model, "voice_name": e.voice_name, "voice_style": e.voice_style, "model_tools": e.model_tools, "small_tools": e.small_tools, "info_tool": e.info_tool, "live_voice": e.live_voice,
                "hearing": e.hearing, "hearing_folder": e.hearing_folder, "hearing_server": e.hearing_server, "barge_in": e.barge_in, "theater": e.theater, "video": e.video, "talk_notes": e.talk_notes, "subagents": e.subagents, "run": {"on": e.run_code, "model": e.run_tool, "permissions": e.perm.key(), "where": if e.run_on_pc { "pc" } else { "container" }, "image": e.run_image, "internet": e.run_net, "seconds": e.run_secs}, "html": {"on": e.html, "internet": e.html_net}, "auto_read": e.auto_read, "plugins": plugins},
            "models": {"pinned": self.pinned, "folders": self.model_folders.iter().map(|(n, ids)| json!({"name": n, "models": ids})).collect::<Vec<_>>(), "default": self.default_model, "use_gateway": self.use_gateway, "options": options, "before_each": {"on": self.before_on, "text": self.before}, "profiles_off": self.profiles_off, "preload": self.preload, "preload_seconds": self.preload_secs},
            "search": {"engine": self.engine.key(), "fallback": self.search_fallback, "address": self.searxng, "route": self.route.key(), "proxy": self.proxy, "wireguard": self.wireguard, "port": self.search_port},
            "remote": {"enabled": self.remote, "port": self.remote_port, "own_devices_only": self.remote_own_devices, "list_chats": self.remote_chats,
                "code": if self.remote_no_code { "none" } else if self.remote_use_own_code { "own" } else { "random" }, "own_code_hash": self.remote_own_code,
                "own_code_weak": self.remote_own_code_weak, "https": self.remote_https, "lan": self.lan, "lan_https": self.lan_https,
                "guests": {"on": self.guests, "max": self.guest_max, "internet_hours": self.friends_hours, "internet_port": self.friends_left, "models": self.guest_models, "agents": self.guest_agents}},
        })
    }

    /// A system prompt with the user's own text for every one in front of it.
    pub fn lead(&self, prompt: &SecureText) -> SecureText {
        let own = self.before.trim();
        if !self.before_on || own.is_empty() {
            return prompt.clone();
        }
        let mut t = SecureText::from_str(own);
        if !prompt.is_empty() {
            t.push_str("\n\n");
            t.push_str(prompt.as_str());
        }
        t
    }

    pub fn save(&self) -> Result<(), String> {
        std::fs::create_dir_all(app_dir()).map_err(|e| e.to_string())?;
        let text = serde_json::to_string_pretty(&self.to_json()).unwrap();
        let tmp = path().with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path()).map_err(|e| e.to_string())?;
        crate::seats::settings_saved(self);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chats_from_before_the_rename_are_found() {
        let d = std::env::temp_dir().join(format!("qwkchat-rename-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(data_in(&d), d.join("QwkChat"));
        // the old folder wins even when a new one exists too: it holds the chats
        std::fs::create_dir_all(d.join("QwkChat")).unwrap();
        std::fs::create_dir_all(d.join("Qwen Chat")).unwrap();
        assert_eq!(data_in(&d), d.join("Qwen Chat"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn round_trip_and_defaults() {
        assert_eq!(Settings::from_json(&Value::Null), Settings::default());
        let mut models = BTreeMap::new();
        models.insert("llama:gemma4-12b".to_string(), ModelOptions { switches: [("conversational_mode".to_string(), true)].into(), sampling: Sampling { temperature: Some(0.8), ..Sampling::default() } });
        let s = Settings { zoom: 125, theme: "dark".into(), side: false, color: "mint".into(), font: "Georgia".into(), mono: "Paper Mono".into(), icon: "orchid".into(), preload: true, preload_secs: 120, guests: true, guest_max: 5, friends_hours: 24, friends_left: 8443, guest_models: vec!["a".into()], guest_agents: vec!["b".into()], lan: true, lan_https: true, default_model: "llama:gemma4-12b".into(), use_gateway: false, models, advanced: true, before_on: true, before: "Answer in Dutch.".into(), profiles_off: vec!["nemotron".into()], engine: Engine::Own, search_fallback: false, searxng: "http://nas:8080".into(), route: Route::Tor, proxy: "socks5h://10.64.0.1:1080".into(), remote: true, remote_port: 9000, remote_use_own_code: true, remote_own_code: "aa:bb".into(), remote_own_code_weak: true, remote_https: false, ..Settings::default() };
        assert_eq!(s.lead(&SecureText::from_str("Be kind.")).as_str(), "Answer in Dutch.\n\nBe kind.");
        assert_eq!((s.lead(&SecureText::new()).as_str(), Settings::default().lead(&SecureText::from_str("Be kind.")).as_str()), ("Answer in Dutch.", "Be kind."));
        assert_eq!(Settings::from_json(&s.to_json()), s);
        let mut s = s;
        s.ext = Extensions { images: false, image_model: "comfyui:quick".into(), image_size: "768x1024".into(), image_workflow: "flux".into(), edit_workflow: "edit".into(), voice: true, voice_model: "drama-3".into(), voice_name: "narrator".into(), voice_style: "calm".into(), auto_read: true, model_tools: true, small_tools: false, info_tool: false, live_voice: false, hearing: "p.gguf".into(), hearing_folder: "d".into(), hearing_server: "s.exe".into(), barge_in: true, subagents: false, run_code: true, run_tool: true, perm: Perm::Auto, run_on_pc: true, run_image: "x".into(), run_net: true, run_secs: 90, html: true, html_net: true, theater: true, video: true, talk_notes: [("talk".to_string(), "Be brief.".to_string())].into(), plugins: [("wc".to_string(), Grant { on: true, private: false, hash: "ab".into(), who: "*".into() })].into() };
        assert_eq!(Settings::from_json(&s.to_json()), s);
        assert_eq!(Settings::from_json(&json!({"extensions": {"image_size": "big"}})).ext.image_size, "1024x1024");
        // from before there were permissions; and "Allow all" can't be what new chats start with
        let perm = |run: Value| Settings::from_json(&json!({"extensions": {"run": run}})).ext.perm;
        assert_eq!([perm(json!({})), perm(json!({"ask": false})), perm(json!({"permissions": "read", "ask": false})), perm(json!({"permissions": "all"}))], [Perm::Ask, Perm::Auto, Perm::ReadOnly, Perm::Ask]);
        // a bad port falls back
        assert_eq!(Settings::from_json(&json!({"search": {"port": 80}})).search_port, 8888);
        assert_eq!((Route::from_key("My VPN"), Engine::from_key("Built-in"), Engine::from_key("?")), (Route::Vpn, Engine::BuiltIn, Engine::Docker));
    }
}
