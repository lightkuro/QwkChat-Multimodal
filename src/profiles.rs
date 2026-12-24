//! Model profiles: small JSON files that describe a model's own switches (its chat template's options, such as
//! Nemotron's conversational mode) with names and help for the window. Data only: a profile can't run anything or
//! see a chat, and deleting its file removes it.
//!
//! Profiles come from this app (built in, can be turned off) and from `%LOCALAPPDATA%\QwkChat\profiles\*.json`.
//! Switches QwkTray's gateway finds in a model's template are offered too, under their own names, when no
//! profile describes them.
//!
//! ```json
//! { "name": "Nemotron Bolt", "match": ["nemotron"],
//!   "switches": [{ "key": "conversational_mode", "label": "Conversational mode", "help": "…", "default": false }] }
//! ```

use std::path::PathBuf;

use serde_json::Value;

const BUILT_IN: [(&str, &str); 1] = [(
    "nemotron",
    r#"{
  "name": "Nemotron 3.5 Bolt",
  "match": ["nemotron"],
  "switches": [
    { "key": "conversational_mode", "label": "Conversational mode",
      "help": "Short, direct answers, as if talking.\nGood with voice.",
      "default": false }
  ]
}"#,
)];

#[derive(Clone, Debug, PartialEq)]
pub struct Switch {
    /// the chat-template variable
    pub key: String,
    pub label: String,
    pub help: String,
    pub default: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    /// the file's name without .json (built in: its own name)
    pub id: String,
    pub name: String,
    /// lower-case pieces of a model's id or name
    pub matches: Vec<String>,
    pub switches: Vec<Switch>,
    pub builtin: bool,
    /// a file that couldn't be read: why (it's listed, and does nothing)
    pub error: Option<String>,
}

impl Profile {
    fn parse(id: &str, text: &str, builtin: bool) -> Profile {
        let mut p = Profile { id: id.to_string(), name: id.to_string(), matches: Vec::new(), switches: Vec::new(), builtin, error: None };
        let v: Value = match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
            Ok(v) => v,
            Err(e) => {
                p.error = Some(format!("not valid JSON: {e}"));
                return p;
            }
        };
        if let Some(n) = v["name"].as_str().filter(|n| !n.is_empty()) {
            p.name = n.to_string();
        }
        p.matches = v["match"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_lowercase).filter(|m| !m.is_empty()).collect();
        for s in v["switches"].as_array().into_iter().flatten() {
            let Some(key) = s["key"].as_str().filter(|k| valid_key(k)) else { continue };
            p.switches.push(Switch {
                key: key.to_string(),
                label: s["label"].as_str().filter(|l| !l.is_empty()).map(str::to_string).unwrap_or_else(|| humanize(key)),
                help: s["help"].as_str().unwrap_or("").to_string(),
                default: s["default"].as_bool().unwrap_or(false),
            });
        }
        if p.matches.is_empty() {
            p.error = Some("it has no \"match\", so it applies to no model".into());
        }
        p
    }

    pub fn applies_to(&self, id: &str, name: &str) -> bool {
        let (id, name) = (id.to_lowercase(), name.to_lowercase());
        self.error.is_none() && self.matches.iter().any(|m| id.contains(m.as_str()) || name.contains(m.as_str()))
    }
}

/// A template variable name: letters, digits and underscores.
fn valid_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= 64 && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `conversational_mode` → "Conversational mode"
pub fn humanize(key: &str) -> String {
    let words = key.replace('_', " ");
    let mut c = words.trim().chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

pub fn dir() -> PathBuf {
    crate::settings::app_dir().join("profiles")
}

/// Built-in profiles, then the user's files (sorted by name).
pub fn load() -> Vec<Profile> {
    let mut out: Vec<Profile> = BUILT_IN.iter().map(|(id, text)| Profile::parse(id, text, true)).collect();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json")))
        .collect();
    files.sort();
    for f in files.into_iter().take(200) {
        let id = f.file_stem().and_then(|s| s.to_str()).unwrap_or("profile").to_string();
        let text = match std::fs::metadata(&f) {
            Ok(m) if m.len() > 256 * 1024 => {
                out.push(Profile { error: Some("it's too big for a profile".into()), ..Profile::parse(&id, "{}", false) });
                continue;
            }
            _ => std::fs::read_to_string(&f).unwrap_or_default(),
        };
        out.push(Profile::parse(&id, &text, false));
    }
    out
}

/// The switches a model has: from the profiles that apply (and aren't turned off), then any its template has
/// that no profile names (`found`, from the gateway).
pub fn switches_for(profiles: &[Profile], off: &[String], id: &str, name: &str, found: &[(String, bool)]) -> Vec<Switch> {
    let mut out: Vec<Switch> = Vec::new();
    for p in profiles.iter().filter(|p| !off.contains(&p.id) && p.applies_to(id, name)) {
        for s in &p.switches {
            if !out.iter().any(|o| o.key == s.key) {
                out.push(s.clone());
            }
        }
    }
    for (key, default) in found {
        if valid_key(key) && !out.iter().any(|o| &o.key == key) {
            out.push(Switch { key: key.clone(), label: humanize(key), help: "A switch in this model's chat template.".into(), default: *default });
        }
    }
    out
}

/// Where a user profile file goes, for a new one (the folder is made if needed).
pub fn ensure_dir() -> Result<PathBuf, String> {
    let d = dir();
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    Ok(d)
}

/// Delete a user profile's file (built-in ones can only be turned off).
pub fn remove(id: &str) -> Result<(), String> {
    if !valid_key(&id.replace(['-', '.', ' '], "_")) {
        return Err("not a profile name".into());
    }
    std::fs::remove_file(dir().join(format!("{id}.json"))).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_and_matching() {
        let all: Vec<Profile> = BUILT_IN.iter().map(|(id, t)| Profile::parse(id, t, true)).collect();
        let n = &all[0];
        assert!(n.error.is_none() && n.builtin);
        assert!(n.applies_to("llama:nemotron-bolt", "nemotron-bolt"));
        assert!(!n.applies_to("qwen4-35b", "qwen4-35b"));
        let s = switches_for(&all, &[], "llama:nemotron-bolt", "nemotron-bolt", &[("conversational_mode".into(), false), ("brief_mode".into(), true)]);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].label, "Conversational mode");
        assert_eq!((s[1].label.as_str(), s[1].default), ("Brief mode", true));
        // turned off: only what the template has, under plain names
        let s = switches_for(&all, &["nemotron".into()], "llama:nemotron-bolt", "nemotron-bolt", &[("conversational_mode".into(), false)]);
        assert_eq!(s[0].label, "Conversational mode");
        assert_eq!(s[0].help, "A switch in this model's chat template.");
        assert!(switches_for(&all, &[], "qwen4", "qwen4", &[]).is_empty());
    }

    #[test]
    fn bad_files_are_listed_and_do_nothing() {
        let bad = Profile::parse("x", "{nope", false);
        assert!(bad.error.is_some() && !bad.applies_to("x", "x"));
        let nomatch = Profile::parse("y", r#"{"switches":[{"key":"a"}]}"#, false);
        assert!(nomatch.error.is_some());
        let odd = Profile::parse("z", r#"{"match":["m"],"switches":[{"key":"bad key!"},{"key":"ok_one"}]}"#, false);
        assert_eq!(odd.switches.len(), 1);
        assert_eq!(odd.switches[0].label, "Ok one");
        assert_eq!(humanize("conversational_mode"), "Conversational mode");
    }
}
