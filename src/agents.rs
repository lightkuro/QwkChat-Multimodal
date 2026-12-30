//! Agents: a name, instructions (the system prompt) and the settings a chat takes on when it uses one (model,
//! thinking, sampling). The built-in "Default" agent holds the instructions every chat without an agent gets.
//!
//! Where they're kept is the user's choice, per agent: `agents.json` beside the settings (the default: plain
//! text, readable by anything running as you), or the encrypted vault with the saved chats. A private chat reads
//! vault agents only once the vault is open, and never writes a chat anywhere.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::api::{Effort, Sampling};
use crate::secure::{SecureBuf, SecureText};

/// The built-in agent's id: its instructions go to every chat that has no other agent.
pub const DEFAULT_ID: &str = "default";

#[derive(Clone, Debug, PartialEq)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub instructions: SecureText,
    /// the model chats switch to when they pick this agent ("" leaves the chat's model)
    pub model: String,
    /// the thinking level chats switch to (None leaves the chat's)
    pub effort: Option<Effort>,
    pub sampling: Sampling,
    /// its model's own switches, where the agent sets them itself (the others are as the model's options say)
    pub switches: BTreeMap<String, bool>,
    /// what makes this agent's pictures and speech ("" for each: as Settings › Extensions says)
    pub image_model: String,
    pub voice_model: String,
    pub voice_name: String,
    pub voice_style: String,
    /// its chats' model knows of the voice (see `Session::knows_voice`)
    pub knows_voice: bool,
    /// a subagent: called by models for a task instead of being picked for a chat; `about` tells them what it's for
    pub sub: bool,
    pub about: String,
    /// kept in the encrypted vault instead of agents.json
    pub vault: bool,
    /// belongs to this folder: kept with it, and only for its chats (0: to none)
    pub folder: u64,
}

impl Agent {
    pub fn new(name: &str) -> Agent {
        Agent {
            id: new_id(),
            name: name.to_string(),
            instructions: SecureText::new(),
            model: String::new(),
            effort: None,
            sampling: Sampling::default(),
            switches: BTreeMap::new(),
            image_model: String::new(),
            voice_model: String::new(),
            voice_name: String::new(),
            voice_style: String::new(),
            knows_voice: false,
            sub: false,
            about: String::new(),
            vault: false,
            folder: 0,
        }
    }

    pub fn default_agent() -> Agent {
        Agent { id: DEFAULT_ID.into(), name: "Default".into(), ..Agent::new("") }
    }

    pub fn is_default(&self) -> bool {
        self.id == DEFAULT_ID
    }

    /// The switch as this agent sets it for `model` (None: it doesn't).
    pub fn switch(&self, model: &str, key: &str) -> Option<bool> {
        if self.model.is_empty() || self.model == model { self.switches.get(key).copied() } else { None }
    }

    /// Everything but the name and the instructions (those go through locked memory for the vault).
    fn options_json(&self) -> Value {
        json!({
            "id": self.id, "model": self.model, "thinking": self.effort.map(|e| e.label()), "sampling": self.sampling.to_json(),
            "switches": self.switches, "image_model": self.image_model, "voice_model": self.voice_model,
            "voice_name": self.voice_name, "voice_style": self.voice_style, "knows_voice": self.knows_voice, "subagent": self.sub,
        })
    }

    fn to_json(&self) -> Value {
        let mut v = self.options_json();
        v["name"] = json!(self.name);
        v["about"] = json!(self.about);
        v["instructions"] = json!(self.instructions.as_str());
        v
    }

    fn from_json(v: &Value, vault: bool) -> Option<Agent> {
        let id = v["id"].as_str().filter(|s| !s.is_empty())?.to_string();
        Some(Agent {
            name: v["name"].as_str().unwrap_or("").to_string(),
            instructions: SecureText::from_str(v["instructions"].as_str().unwrap_or("")),
            model: v["model"].as_str().unwrap_or("").to_string(),
            effort: v["thinking"].as_str().and_then(Effort::from_label),
            sampling: Sampling::from_json(&v["sampling"]),
            switches: v["switches"].as_object().into_iter().flatten().filter_map(|(k, b)| Some((k.clone(), b.as_bool()?))).collect(),
            image_model: v["image_model"].as_str().unwrap_or("").to_string(),
            voice_model: v["voice_model"].as_str().unwrap_or("").to_string(),
            voice_name: v["voice_name"].as_str().unwrap_or("").to_string(),
            voice_style: v["voice_style"].as_str().unwrap_or("").to_string(),
            knows_voice: v["knows_voice"].as_bool().unwrap_or(false),
            sub: v["subagent"].as_bool().unwrap_or(false),
            about: v["about"].as_str().unwrap_or("").to_string(),
            vault,
            folder: 0,
            id,
        })
    }
}

fn new_id() -> String {
    let mut b = [0u8; 6];
    let _ = getrandom::fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Every agent, from both stores. The default one is always there (first).
#[derive(Clone, Debug, Default)]
pub struct Agents {
    pub list: Vec<Agent>,
    /// the vault's agents are in the list (the vault was open when they were read)
    pub vault_read: bool,
}

fn plain_path() -> PathBuf {
    crate::settings::app_dir().join("agents.json")
}

impl Agents {
    /// The plain ones (agents.json).
    pub fn load_plain() -> Agents {
        crate::vault::settle(&plain_path());
        let v: Value = std::fs::read_to_string(plain_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
        let mut a = Agents { list: parse(&v, false), vault_read: false };
        a.ensure_default();
        a
    }

    /// "Name 2", or the next number that isn't taken.
    pub fn free_name(&self, name: &str) -> String {
        let base = name.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end();
        let base = if base.is_empty() { name } else { base };
        (2..).map(|n| format!("{base} {n}")).find(|t| !self.list.iter().any(|x| x.name.eq_ignore_ascii_case(t))).unwrap_or_default()
    }

    fn ensure_default(&mut self) {
        match self.list.iter().position(Agent::is_default) {
            Some(0) => {}
            Some(i) => {
                let d = self.list.remove(i);
                self.list.insert(0, d);
            }
            None => self.list.insert(0, Agent::default_agent()),
        }
    }

    /// Add the vault's agents (the JSON [`Self::vault_json`] wrote). A default kept in the vault replaces the
    /// plain one.
    pub fn add_vault(&mut self, json: Option<&[u8]>) {
        self.list.retain(|a| !a.vault || a.folder != 0);
        if let Some(bytes) = json {
            let v: Value = serde_json::from_slice(bytes).unwrap_or(Value::Null);
            for a in parse(&v, true) {
                self.list.retain(|x| x.id != a.id);
                self.list.push(a);
            }
        }
        self.vault_read = true;
        self.ensure_default();
    }

    /// Add the agents of a folder that was opened. The default agent isn't any folder's.
    pub fn add_folder(&mut self, folder: u64, json: Option<&[u8]>) {
        self.drop_folder(folder);
        let v: Value = json.and_then(|b| serde_json::from_slice(b).ok()).unwrap_or(Value::Null);
        for mut a in parse(&v, false).into_iter().filter(|a| !a.is_default()) {
            a.folder = folder;
            self.list.retain(|x| x.id != a.id);
            self.list.push(a);
        }
    }

    /// Forget a folder's agents (it was locked).
    pub fn drop_folder(&mut self, folder: u64) {
        self.list.retain(|a| a.folder != folder || folder == 0);
    }

    /// Can a chat in `folder` use this agent?
    pub fn usable<'a>(&'a self, folder: u64) -> impl Iterator<Item = &'a Agent> {
        self.list.iter().filter(move |a| a.folder == 0 || a.folder == folder)
    }

    pub fn get(&self, id: &str) -> Option<&Agent> {
        self.list.iter().find(|a| a.id == id)
    }

    /// The agent a chat uses: its own, else the default.
    pub fn for_chat(&self, id: &str) -> &Agent {
        self.get(id).or_else(|| self.get(DEFAULT_ID)).unwrap_or(&self.list[0])
    }

    pub fn put(&mut self, a: Agent) {
        match self.list.iter_mut().find(|x| x.id == a.id) {
            Some(x) => *x = a,
            None => self.list.push(a),
        }
        self.ensure_default();
    }

    pub fn remove(&mut self, id: &str) {
        if id != DEFAULT_ID {
            self.list.retain(|a| a.id != id);
        }
    }

    /// Write agents.json (the plain ones only). A vault agent that hasn't been read stays where it is.
    pub fn save_plain(&self) -> Result<(), String> {
        let list: Vec<Value> = self.list.iter().filter(|a| !a.vault && a.folder == 0).map(Agent::to_json).collect();
        std::fs::create_dir_all(crate::settings::app_dir()).map_err(|e| e.to_string())?;
        let text = serde_json::to_string_pretty(&json!({ "agents": list })).unwrap();
        // (the one before may hold an agent that's encrypted from now on: it's overwritten, not just let go)
        crate::vault::write_plain(&plain_path(), text.as_bytes()).map_err(|e| e.to_string())
    }

    /// Does the vault's stored list (`json`) hold an agent that's a plain one now?
    pub fn leaves_vault(&self, json: Option<&[u8]>) -> bool {
        let v: Value = json.and_then(|b| serde_json::from_slice(b).ok()).unwrap_or(Value::Null);
        parse(&v, true).iter().any(|old| self.list.iter().any(|a| a.id == old.id && !a.vault && a.folder == 0))
    }

    /// The vault's agents as JSON, written straight into locked memory.
    pub fn vault_json(&self) -> SecureBuf {
        self.json_of(|a| a.vault && a.folder == 0)
    }

    /// A folder's agents, the same way (None: it has none).
    pub fn folder_json(&self, folder: u64) -> Option<SecureBuf> {
        self.list.iter().any(|a| a.folder == folder).then(|| self.json_of(|a| a.folder == folder))
    }

    fn json_of(&self, which: impl Fn(&Agent) -> bool) -> SecureBuf {
        let mut b = SecureBuf::with_capacity(256 + self.list.iter().map(|a| a.instructions.len() * 2 + 256).sum::<usize>());
        b.extend(b"{\"agents\":[");
        for (i, a) in self.list.iter().filter(|a| which(a)).enumerate() {
            if i > 0 {
                b.push(b',');
            }
            // the options as they are, then what's private, in place of the closing bracket
            let options = a.options_json().to_string();
            b.extend(options.strip_suffix('}').unwrap_or(&options).as_bytes());
            b.extend(b",\"name\":");
            crate::api::json_str(&mut b, &a.name);
            b.extend(b",\"about\":");
            crate::api::json_str(&mut b, &a.about);
            b.extend(b",\"instructions\":");
            crate::api::json_str(&mut b, a.instructions.as_str());
            b.push(b'}');
        }
        b.extend(b"]}");
        b
    }

    pub fn wipe(&mut self) {
        for a in self.list.iter_mut() {
            a.instructions = SecureText::new();
        }
        self.list.clear();
    }
}

fn parse(v: &Value, vault: bool) -> Vec<Agent> {
    v["agents"].as_array().into_iter().flatten().filter_map(|a| Agent::from_json(a, vault)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_on_its_way_out_of_the_vault_is_noticed() {
        let mut a = Agents::default();
        a.put(Agent { vault: true, ..Agent::new("Secret") });
        let stored = a.vault_json();
        assert!(!a.leaves_vault(Some(stored.as_bytes())) && !a.leaves_vault(None));
        a.list.iter_mut().for_each(|x| x.vault = false);
        assert!(a.leaves_vault(Some(stored.as_bytes())));
    }

    #[test]
    fn stores_and_default() {
        let mut a = Agents { list: Vec::new(), vault_read: false };
        a.ensure_default();
        assert!(a.list[0].is_default());
        let mut coder = Agent::new("Coder");
        coder.instructions = SecureText::from_str("Answer with code.");
        coder.model = "llama:gemma4-12b".into();
        coder.effort = Some(Effort::Off);
        coder.sampling.temperature = Some(0.3);
        coder.switches.insert("conversational_mode".into(), true);
        coder.image_model = "comfyui".into();
        coder.voice_style = "calm, \"warm\"}}".into();
        coder.knows_voice = true;
        assert_eq!((coder.switch("llama:gemma4-12b", "conversational_mode"), coder.switch("llama:other", "conversational_mode")), (Some(true), None));
        let mut secret = Agent::new("Diary");
        secret.instructions = SecureText::from_str("private-canary");
        secret.vault = true;
        secret.voice_model = "breeze".into();
        secret.switches.insert("conversational_mode".into(), false);
        a.put(coder.clone());
        a.put(secret.clone());

        // plain JSON holds only the plain agents
        let plain = json!({ "agents": a.list.iter().filter(|x| !x.vault).map(Agent::to_json).collect::<Vec<_>>() });
        assert!(!plain.to_string().contains("private-canary"));
        let back = parse(&plain, false);
        assert_eq!(back.len(), 2);
        assert_eq!(back[1], coder);

        // the vault JSON round-trips, and a vault default replaces the plain one
        let vj = a.vault_json();
        let mut b = Agents { list: back, vault_read: false };
        b.add_vault(Some(vj.as_bytes()));
        assert!(b.vault_read);
        assert_eq!(b.get(&secret.id), Some(&secret));
        let mut vdef = Agent::default_agent();
        vdef.instructions = SecureText::from_str("be brief");
        vdef.vault = true;
        b.put(vdef);
        let vj = b.vault_json();
        let mut c = Agents::default();
        c.list.push(Agent::default_agent());
        c.add_vault(Some(vj.as_bytes()));
        assert_eq!(c.list.iter().filter(|x| x.is_default()).count(), 1);
        assert_eq!(c.list[0].instructions.as_str(), "be brief");
        assert!(c.list[0].vault);

        // a folder's agent: in neither store, and gone when the folder is locked
        let mut own = Agent::new("Therapist");
        own.folder = 7;
        own.instructions = SecureText::from_str("folder-canary");
        c.put(own.clone());
        assert!(!String::from_utf8_lossy(c.vault_json().as_bytes()).contains("folder-canary"));
        let fj = c.folder_json(7).unwrap();
        assert!(c.folder_json(8).is_none());
        c.drop_folder(7);
        assert!(c.get(&own.id).is_none());
        c.add_folder(7, Some(fj.as_bytes()));
        assert_eq!(c.get(&own.id), Some(&own));
        assert!(c.usable(7).any(|x| x.id == own.id) && !c.usable(0).any(|x| x.id == own.id) && !c.usable(9).any(|x| x.id == own.id));
        c.add_vault(Some(vj.as_bytes()));
        assert!(c.get(&own.id).is_some());

        // the default can't be removed; a chat with an unknown agent gets the default
        c.remove(DEFAULT_ID);
        assert!(c.list[0].is_default());
        assert!(c.for_chat("gone").is_default());
    }
}
