//! Adding a ComfyUI workflow from a file: the places the app fills in (the prompt, the size, the seed…) are found and
//! marked, so an export from ComfyUI works as it is.

use serde_json::{Map, Value};
use slint::ComponentHandle;

use crate::{App, Bridge, flash};

/// The folder QwkTray takes workflows from.
fn folder() -> Option<std::path::PathBuf> {
    #[cfg(feature = "trace")]
    if let Ok(d) = std::env::var("QWKCHAT_WORKFLOWS") {
        return Some(d.into());
    }
    let t = std::fs::read_to_string(crate::server::launcher_dir().join("tray-settings.json")).ok()?;
    let v: Value = serde_json::from_str(t.trim_start_matches('\u{feff}')).ok()?;
    v["comfy_workflows"].as_str().filter(|d| !d.is_empty()).map(Into::into)
}

/// The node an input is linked to.
fn linked(wf: &Map<String, Value>, node: &str, input: &str) -> Option<String> {
    let to = wf.get(node)?["inputs"][input].as_array()?.first()?.as_str()?.to_string();
    wf.contains_key(&to).then_some(to)
}

/// Follow a prompt's link back to the node its words are typed in.
fn words(wf: &Map<String, Value>, from: &str, input: &str) -> Option<(String, String)> {
    let mut at = linked(wf, from, input)?;
    for _ in 0..12 {
        let inputs = wf.get(&at)?["inputs"].as_object()?;
        let typed = ["text", "prompt", "t5xxl", "clip_l", "string", "value"].into_iter().find(|k| inputs.get(*k).is_some_and(Value::is_string));
        if let Some(k) = typed {
            return Some((at, k.to_string()));
        }
        let next = ["text", "prompt", input, "conditioning", "conditioning_1", "positive", "string"].into_iter().find_map(|k| linked(wf, &at, k))?;
        at = next;
    }
    None
}

/// A workflow as ComfyUI exports it (API format), ready for the app: `{{prompt}}` and the rest in their places.
pub fn prepare(text: &str) -> Result<String, &'static str> {
    const NOT: &str = "That file isn't a ComfyUI workflow.";
    let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|_| NOT)?;
    if v["nodes"].is_array() {
        return Err("That's ComfyUI's editor file. In ComfyUI, use Workflow › Export (API) and choose that one.");
    }
    let Value::Object(mut wf) = v else { return Err(NOT) };
    if wf.is_empty() || !wf.values().all(|n| n["class_type"].is_string() && n["inputs"].is_object()) {
        return Err(NOT);
    }
    // (made for this already: left as it is)
    if text.contains("{{prompt}}") {
        return serde_json::to_string_pretty(&Value::Object(wf)).map_err(|_| NOT);
    }
    let ids: Vec<String> = wf.keys().cloned().collect();
    let (mut asks, mut avoids) = (Vec::new(), Vec::new());
    for id in &ids {
        asks.extend(["positive", "conditioning"].into_iter().filter_map(|k| words(&wf, id, k)).take(1));
        avoids.extend(words(&wf, id, "negative"));
    }
    // ("conditioning" also leads to the words to avoid; the sampler's own "positive" decides)
    let sure: Vec<_> = ids.iter().filter_map(|id| words(&wf, id, "positive")).collect();
    avoids.retain(|a| !sure.contains(a));
    asks.retain(|a| !avoids.contains(a));
    if asks.is_empty() {
        return Err("Couldn't find where the prompt goes. Type {{prompt}} there in ComfyUI, then export it again.");
    }
    for (places, mark) in [(asks, "{{prompt}}"), (avoids, "{{negative}}")] {
        for (id, k) in places {
            wf[&id]["inputs"][&k] = mark.into();
        }
    }
    for id in &ids {
        let class = wf[id]["class_type"].as_str().unwrap_or("").to_string();
        let blank = class.contains("Latent") && (class.starts_with("Empty") || class.contains("Empty"));
        let Some(inputs) = wf[id]["inputs"].as_object_mut() else { continue };
        for (k, v) in inputs.iter_mut().filter(|(_, v)| v.is_number()) {
            let mark = match k.as_str() {
                "seed" | "noise_seed" => "{{seed}}".to_string(),
                "width" if blank => "{{width}}".into(),
                "height" if blank => "{{height}}".into(),
                "batch_size" if blank => "{{batch}}".into(),
                "steps" => format!("{{{{steps:{v}}}}}"),
                "cfg" => format!("{{{{cfg:{v}}}}}"),
                _ => continue,
            };
            *v = mark.into();
        }
    }
    serde_json::to_string_pretty(&Value::Object(wf)).map_err(|_| NOT)
}

/// A file's name as a workflow's: letters, digits, spaces, - and _.
fn tidy(name: &str) -> String {
    let n: String = name.chars().map(|c| if c.is_alphanumeric() || " -_".contains(c) { c } else { ' ' }).collect();
    let n: String = n.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(50).collect();
    if n.is_empty() || ["con", "prn", "aux", "nul"].contains(&n.to_lowercase().as_str()) { "workflow".into() } else { n }
}

/// Put it in the folder under a name that's free, and use it.
fn add(a: &mut App, file: &std::path::Path) -> Result<String, String> {
    let dir = folder().ok_or("QwkTray has no folder for workflows set (its Settings › Pictures).")?;
    if std::fs::metadata(file).map(|m| m.len()).unwrap_or(0) > 2_000_000 {
        return Err("That file is too large for a workflow.".into());
    }
    let text = std::fs::read_to_string(file).map_err(|_| "That file couldn't be read.")?;
    let ready = prepare(&text)?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("The workflow folder couldn't be made ({e})."))?;
    let stem = tidy(&file.file_stem().unwrap_or_default().to_string_lossy());
    for n in 1..100 {
        let name = if n == 1 { stem.clone() } else { format!("{stem} {n}") };
        // (never over one that's there)
        match std::fs::OpenOptions::new().write(true).create_new(true).open(dir.join(format!("{name}.json"))) {
            Ok(mut f) => {
                std::io::Write::write_all(&mut f, ready.as_bytes()).map_err(|e| format!("The workflow couldn't be saved ({e})."))?;
                crate::extensions::set_image_workflow(a, &name);
                return Ok(name);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("The workflow couldn't be saved ({e}).")),
        }
    }
    Err("There are too many workflows with that name.".into())
}

pub fn from_file(a: &mut App) {
    let Some(p) = crate::attach::open_dialog(crate::window_handle(a), "A workflow exported from ComfyUI (API)", "ComfyUI workflow\0*.json\0\0", false).into_iter().next() else { return };
    let done = add(a, &p);
    let b = a.ui.global::<Bridge>();
    match done {
        Ok(name) => {
            b.set_workflow_error("".into());
            b.set_workflow_add(false);
            flash(a, &format!("Added “{name}”"));
        }
        Err(e) => b.set_workflow_error(e.into()),
    }
}

/// A chat with the image apps' helper, its first message begun.
pub fn with_model(a: &mut App) {
    if crate::busy(a) {
        flash(a, "Wait for the reply to finish (or stop it) first");
        return;
    }
    a.ui.global::<Bridge>().set_workflow_add(false);
    a.ui.global::<Bridge>().set_settings_open(false);
    if crate::image_apps::helper_chat(a) {
        crate::extensions::fill(a, "Make a ComfyUI workflow for ");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plain() -> Value {
        json!({
            "3": {"class_type": "KSampler", "inputs": {"seed": 5, "steps": 25, "cfg": 7.5, "denoise": 1, "model": ["4", 0], "positive": ["8", 0], "negative": ["7", 0], "latent_image": ["5", 0]}},
            "4": {"class_type": "CheckpointLoaderSimple", "inputs": {"ckpt_name": "x.safetensors"}},
            "5": {"class_type": "EmptyLatentImage", "inputs": {"width": 1024, "height": 768, "batch_size": 1}},
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "a cat", "clip": ["4", 1]}},
            "8": {"class_type": "FluxGuidance", "inputs": {"guidance": 3.5, "conditioning": ["6", 0]}},
            "7": {"class_type": "CLIPTextEncode", "inputs": {"text": "blurry", "clip": ["4", 1]}},
            "9": {"class_type": "ImageScale", "inputs": {"width": 512, "height": 512, "image": ["3", 0]}}
        })
    }

    #[test]
    fn an_export_gets_its_places_marked() {
        let v: Value = serde_json::from_str(&prepare(&plain().to_string()).unwrap()).unwrap();
        assert_eq!(v["6"]["inputs"]["text"], "{{prompt}}");
        assert_eq!(v["7"]["inputs"]["text"], "{{negative}}");
        assert_eq!(v["3"]["inputs"]["seed"], "{{seed}}");
        assert_eq!(v["3"]["inputs"]["steps"], "{{steps:25}}");
        assert_eq!(v["3"]["inputs"]["cfg"], "{{cfg:7.5}}");
        assert_eq!((&v["5"]["inputs"]["width"], &v["5"]["inputs"]["height"], &v["5"]["inputs"]["batch_size"]), (&json!("{{width}}"), &json!("{{height}}"), &json!("{{batch}}")));
        assert_eq!(v["9"]["inputs"]["width"], 512, "a scaled size isn't the picture's");
        assert_eq!(v["3"]["inputs"]["denoise"], 1);
        // the same words behind "negative" (zeroed out) are still the prompt's
        let marked = json!({"1": {"class_type": "X", "inputs": {"text": "{{prompt}}", "seed": 5}}}).to_string();
        assert!(prepare(&marked).unwrap().contains("\"seed\": 5"));
    }

    #[test]
    fn a_zeroed_negative_keeps_the_prompt() {
        let mut v = plain();
        v["7"] = json!({"class_type": "ConditioningZeroOut", "inputs": {"conditioning": ["6", 0]}});
        let v: Value = serde_json::from_str(&prepare(&v.to_string()).unwrap()).unwrap();
        assert_eq!(v["6"]["inputs"]["text"], "{{prompt}}");
    }

    #[test]
    fn other_files_are_refused_in_words() {
        assert!(prepare("nope").unwrap_err().contains("isn't"));
        assert!(prepare("{\"a\": 1}").unwrap_err().contains("isn't"));
        assert!(prepare("{\"nodes\": [], \"links\": []}").unwrap_err().contains("Export (API)"));
        assert!(prepare("{\"1\": {\"class_type\": \"SaveImage\", \"inputs\": {}}}").unwrap_err().contains("{{prompt}}"));
        assert_eq!(tidy("My flow: v2 (final).x"), "My flow v2 final x");
        assert_eq!(tidy("con"), "workflow");
    }
}
