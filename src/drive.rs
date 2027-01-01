//! Test builds only (`--features trace`): press the window's buttons from a file, so the app can be tested while the
//! PC is in use. Each line of `%TEMP%\qwkchat-drive.txt` is `what argument`; the file is taken as soon as it's seen.

use std::time::Duration;

use slint::{ComponentHandle, Model};

use crate::{App, Bridge, app};

pub fn start(a: &mut App) {
    a.drive_timer.start(slint::TimerMode::Repeated, Duration::from_millis(150), || {
        let p = std::env::temp_dir().join("qwkchat-drive.txt");
        let Ok(text) = std::fs::read_to_string(&p) else { return };
        let _ = std::fs::remove_file(&p);
        let mut ui = None;
        app(|a| ui = Some(a.ui.clone_strong()));
        let Some(ui) = ui else { return };
        let b = ui.global::<Bridge>();
        for line in text.lines() {
            let (what, arg) = line.trim_end().split_once(' ').unwrap_or((line.trim_end(), ""));
            let on = arg == "on";
            let two = || arg.split_once('|').unwrap_or((arg, ""));
            let at = || {
                let (i, k) = two();
                (i.parse::<i32>().unwrap_or(0), k.parse::<i32>().unwrap_or(0))
            };
            match what {
                "talk" => b.invoke_set_talk(on),
                "theater" => {
                    b.invoke_set_theater_on(on);
                    b.invoke_set_theater(on);
                }
                "actor" => b.invoke_set_actor(at().0, two().1.into()),
                "texts" => {
                    let _ = std::fs::write(arg, crate::select::report(&ui));
                }
                "crop-say" => {
                    let _ = std::fs::write(arg, serde_json::json!({ "file": b.get_vo_file().as_str(), "from": b.get_crop_from(), "to": b.get_crop_to(), "all": b.get_crop_all(), "name": b.get_vo_name().as_str(), "words": b.get_vo_words().as_str(), "status": b.get_vo_status().as_str(), "error": b.get_vo_error().as_str(), "busy": b.get_vo_busy(), "link": b.get_vo_link().as_str(), "files": b.get_vo_files(), "about": b.get_vo_about().as_str() }).to_string());
                }
                "copy-agent" => b.invoke_copy_agent(arg.into()),
                "cast" => b.invoke_open_cast(arg.parse().unwrap_or(-1)),
                "cast-set" => b.invoke_set_cast(two().0.into(), two().1.into()),
                "cast-edit" => b.invoke_edit_actor(),
                "scene" => b.set_th_scene(arg.into()),
                "go" => b.invoke_theater_go(),
                "send" => {
                    b.invoke_send(arg.into());
                }
                "type" => b.invoke_composer_edited(arg.into()),
                "stop" => b.invoke_stop(),
                "preload" => b.invoke_set_preload(on),
                "preload-secs" => b.invoke_set_preload_secs(arg.into()),
                "spare" => b.invoke_set_spare(two().0.into(), two().1.into()),
                "lock-all" => b.invoke_lock(),
                "open-windows" => b.invoke_unlock_with_windows(),
                "open-pass" => b.invoke_unlock(arg.into()),
                "protect" => {
                    b.invoke_change_protection();
                    b.invoke_vault_setup(arg.into(), "".into(), "".into());
                }
                "guests" => b.invoke_set_guests(on),
                "friends" => b.invoke_set_friends(on),
                "friends-new" => b.invoke_new_friends_link(),
                "guest-max" => b.invoke_set_guest_max(arg.into()),
                "guest-model" => b.invoke_guest_may(false, two().0.into(), two().1 == "on"),
                "guest-agent" => b.invoke_guest_may(true, two().0.into(), two().1 == "on"),
                "code-mode" => b.invoke_set_code_mode(arg.into()),
                "run" => b.invoke_set_run(two().0.into(), two().1.into()),
                // (without the dialogs: a path, as if it was dropped on the window)
                "drop" => crate::app(|a| crate::attach_paths(a, vec![arg.into()])),
                "perm" => b.invoke_set_perm(arg.into()),
                "undo" => b.invoke_undo_change(arg.parse().unwrap_or(-1)),
                "remove-dir" => b.invoke_remove_dir(arg.parse().unwrap_or(-1)),
                "files" => {
                    let l = |m: slint::ModelRc<crate::PickItem>| m.iter().map(|p| p.name.to_string()).collect::<Vec<_>>();
                    let v = serde_json::json!({
                        "dirs": l(b.get_chat_dirs()), "texts": l(b.get_text_files()), "perm": b.get_perm().as_str(), "perm_new": b.get_perm_new().as_str(),
                        "ask": b.get_run_ask(), "ask_title": b.get_run_ask_title().as_str(), "ask_note": b.get_run_ask_note().as_str(), "banner": b.get_banner_text().as_str(),
                        "rows": b.get_messages().iter().map(|m| serde_json::json!({"kind": m.kind.as_str(), "search": m.search.as_str(), "text": m.text.as_str(), "undo": m.undo, "note": m.note.as_str(), "files": m.files.iter().map(|f| f.name.to_string()).collect::<Vec<_>>()})).collect::<Vec<_>>(),
                    });
                    let _ = std::fs::write(arg, v.to_string());
                }
                "run-code" => b.invoke_run_code(two().1.replace("\\n", "\n").into(), two().0.into()),
                "addon-who" => b.invoke_set_addon_who(two().0.into(), two().1.into()),
                "addon-agent" => b.invoke_make_addon_agent(arg.into()),
                "addon-start" => b.invoke_start_addon(two().0.into(), two().1.parse().unwrap_or(0)),
                "plugin-on" => {
                    b.invoke_ask_plugin_on(arg.into());
                    b.invoke_confirm_plugin_on();
                }
                "plugin-off" => b.invoke_set_plugin_off(arg.into()),
                "plugin-private" => b.invoke_set_plugin_private(two().0.into(), two().1 == "on"),
                "addons" => {
                    let l = |m: slint::ModelRc<crate::PickItem>| m.iter().map(|p| format!("{}={}", p.id, p.name)).collect::<Vec<_>>();
                    let v = serde_json::json!({
                        "plugins": b.get_plugin_items().iter().map(|p| serde_json::json!({"id": p.id.as_str(), "on": p.on, "tools": p.tools, "who": p.who.as_str(), "can_make": p.can_make, "status": p.status.as_str(), "error": p.error.as_str(), "runs": p.runs.as_str(), "links": l(p.links)})).collect::<Vec<_>>(),
                        "who": l(b.get_addon_who()), "pictures": l(b.get_picture_links()), "workflows": l(b.get_workflow_links()),
                        "starters": b.get_workflow_starters().iter().map(|s| format!("{}/{}: {}", s.plugin, s.n, s.title)).collect::<Vec<_>>(),
                        "ask": b.get_run_ask(), "ask_title": b.get_run_ask_title().as_str(), "ask_note": b.get_run_ask_note().as_str(), "fill": b.get_fill_composer().as_str(), "banner": b.get_banner_text().as_str(),
                    });
                    let _ = std::fs::write(arg, v.to_string());
                }
                "allow" => b.invoke_allow_run(on),
                "page" => b.invoke_show_page(arg.into()),
                "icon" => b.invoke_set_app_icon(arg.into()),
                "agent-sub" => b.set_ed_sub(on),
                "agent-about" => b.set_ed_about(arg.into()),
                "agent-model" => b.invoke_set_ed_model(arg.into()),
                "place" => b.invoke_place_voice(two().0.into(), two().1.into()),
                "vo-place" => b.set_vo_place(arg.into()),
                "vo-model" => b.set_vo_model(arg.into()),
                "vo-sample" => b.set_vo_sample(arg.into()),
                "workflow" => b.invoke_set_image_workflow(arg.into()),
                "model" => b.invoke_pick_model(arg.into()),
                "mic" => b.invoke_toggle_mic(),
                "open-sound" => crate::app(|a| crate::voices::open_file(a, arg.into())),
                "crop-typed" => b.invoke_crop_typed(two().0.into(), two().1.into()),
                "crop-voice" => b.invoke_crop_voice(arg.into()),
                "play-part" => b.invoke_play_voice("part:".into()),
                "vo-words" => b.set_vo_words(arg.into()),
                "keep-part" => b.invoke_keep_import(arg.into(), b.get_vo_words()),
                "drop-part" => b.invoke_drop_import(),
                "link" => b.invoke_fetch_link(arg.into()),
                "takes" => b.invoke_make_takes(arg.into()),
                "keep" => b.invoke_keep_take(at().0, two().1.into()),
                "voice" => b.invoke_set_chat_voice(arg.into()),
                "default-voice" => b.invoke_set_default_voice(arg.into()),
                "read" => b.invoke_read_aloud(at().0),
                "again" => b.invoke_answer_again(at().0),
                "made-again" => b.invoke_again(at().0),
                "edit" => b.invoke_edit_message(at().0),
                "view" => b.invoke_view_picture(at().0, at().1),
                "copy-picture" => b.invoke_copy_picture(at().0, at().1),
                "lan" => b.invoke_set_lan(on),
                "remote-chats" => b.invoke_set_remote_chats(on),
                "lan-https" => b.invoke_set_lan_https(on),
                "zoom" => b.invoke_set_zoom(arg.into()),
                "zoom-by" => b.invoke_zoom_by(at().0),
                "theme" => b.invoke_set_theme(arg.into()),
                "color" => b.invoke_pick_theme(arg.into()),
                "font" => b.invoke_set_font(arg.into()),
                "code-font" => b.invoke_set_mono_font(arg.into()),
                "scene-n" => b.set_scene_n(arg.parse().unwrap_or(0)),
                "side" => b.invoke_set_side(on),
                "scene-at" => b.set_scene_at(arg.parse().unwrap_or(-1.0)),
                "lively" => b.set_lively(on),
                "opt" => b.invoke_set_opt_sampling(two().0.into(), two().1.into()),
                "agent-repeat" => b.set_ed_repeat(arg.into()),
                "agent-presence" => b.set_ed_presence(arg.into()),
                "opt-model" => b.invoke_show_model_options(arg.into()),
                "note-pick" => b.invoke_pick_note(arg.into()),
                "note-set" => b.invoke_set_note(b.get_note_part(), arg.into()),
                "note-reset" => b.invoke_reset_note(b.get_note_part()),
                "note-say" => {
                    let _ = std::fs::write(arg, serde_json::json!({ "part": b.get_note_part().as_str(), "text": b.get_note_text().as_str(), "changed": b.get_note_changed(), "parts": b.get_note_parts().iter().map(|p| format!("{}:{}", p.id, p.note)).collect::<Vec<_>>() }).to_string());
                }
                "tab" => {
                    b.set_settings_tab(arg.into());
                    b.set_settings_open(!arg.is_empty());
                }
                // Settings' "Find a setting": type, then open the nth it found
                "find" => b.invoke_find_setting(arg.into()),
                "find-go" => b.invoke_go_found(arg.parse().unwrap_or(0)),
                "find-say" => {
                    let _ = std::fs::write(arg, serde_json::json!({ "found": b.get_found().iter().map(|p| p.name.to_string()).collect::<Vec<_>>(), "tab": b.get_settings_tab().as_str(), "voices": b.get_voices_open(), "agent": b.get_ed_id().as_str(), "name": b.get_found_name().as_str(), "go": b.get_found_go(), "lit": ui.global::<crate::Spine>().get_flash().as_str() }).to_string());
                }
                "voices-page" => b.set_voices_open(on),
                "video" => b.invoke_set_video_on(on),
                "hearing" => b.invoke_set_hearing(arg.into()),
                "clip-open" => b.invoke_open_clip(arg.parse().unwrap_or(0)),
                "clip-close" => b.invoke_close_clip(),
                "clip-remove" => b.invoke_remove_clip(arg.parse().unwrap_or(0)),
                "clip-play" => b.invoke_play_voice(arg.into()),
                "clips" => {
                    let l: Vec<_> = slint::Model::iter(&b.get_media()).map(|c| serde_json::json!({"id": c.id.as_str(), "name": c.name.as_str(), "label": c.label.as_str(), "video": c.video, "sound": c.sound, "working": c.working, "pics": slint::Model::row_count(&c.pics)})).collect();
                    let v = serde_json::json!({"clips": l, "open": b.get_clip_open(), "note": b.get_clip_note().as_str(), "crop": b.get_crop_label().as_str(), "banner": b.get_banner_text().as_str(), "tip": b.get_attach_tip().as_str(), "can": b.get_can_attach(), "playing": b.get_vo_playing().as_str(), "mic": b.get_can_mic(), "video_on": b.get_video_on()});
                    let _ = std::fs::write(arg, v.to_string());
                }
                "attach-file" => crate::app(|a| crate::attach_paths(a, vec![arg.into()])),
                "change" => b.invoke_change_picture(at().0, at().1),
                "paint" => { b.set_pg_prompt(arg.into()); b.invoke_make_pictures(); }
                "page-go" => b.invoke_set_compose(arg.into()),
                "attach" => b.invoke_attach(),
                "folder" => {
                    let (name, pw) = two();
                    b.invoke_edit_folder("".into());
                    b.invoke_save_folder(name.into(), "".into(), pw.into(), pw.into());
                }
                "folder-agents" => b.invoke_folder_agents(arg.into()),
                "edit-agent" => b.invoke_edit_agent(arg.into()),
                "agent-name" => b.set_ed_name(arg.into()),
                "agent-text" => b.set_ed_instructions(arg.into()),
                "agent-place" => b.set_ed_place(arg.into()),
                "agent-style" => b.set_ed_voice_style(arg.into()),
                "save-agent" => b.invoke_save_agent(),
                "leave-agent" => b.invoke_leave_agent(),
                "lock" => b.invoke_lock_folder(arg.into()),
                "unlock" => {
                    b.invoke_toggle_folder(two().0.into());
                    b.invoke_unlock_folder(two().1.into());
                }
                "new-in" => b.invoke_new_chat_in(arg.into()),
                "agent" => b.invoke_pick_agent(arg.into()),
                "live-voice" => b.invoke_set_live_voice(on),
                "chat" | "open" => b.invoke_open_chat(arg.into()),
                "new" => b.invoke_new_chat(),
                #[cfg(feature = "snapshot")]
                "snap" => {
                    if let Ok(px) = ui.window().take_snapshot() {
                        let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(arg).unwrap()), px.width(), px.height());
                        enc.set_color(png::ColorType::Rgba);
                        enc.set_depth(png::BitDepth::Eight);
                        let bytes: Vec<u8> = px.as_slice().iter().flat_map(|p| [p.r, p.g, p.b, p.a]).collect();
                        enc.write_header().unwrap().write_image_data(&bytes).unwrap();
                    }
                }
                "say" => {
                    // what the interface shows, for the test to read
                    let list = |m: slint::ModelRc<crate::CheckItem>| slint::Model::iter(&m).map(|c| format!("{}={}", c.id, c.on)).collect::<Vec<_>>();
                    let head = format!(
                        "voices={:?} screen={} streaming={} guests={}/{} allowed={:?} {:?} code_mode={:?} run_ask={} run_state={:?} preload={} can_lock={} spare={}/{} spare_error={:?} icon={} fill={:?} workflows={} vo_model={:?} ",
                        slint::Model::iter(&b.get_voices()).map(|v| format!("{}:{}@{}", v.id, v.name, v.place)).collect::<Vec<_>>(), b.get_screen(), b.get_streaming(), b.get_guests(), b.get_guest_count(), list(b.get_guest_models()), list(b.get_guest_agents()), b.get_code_mode(), b.get_run_ask(), b.get_run_state(), b.get_preload(), b.get_can_lock(), b.get_can_spare(), b.get_has_spare(), b.get_spare_error(), b.get_app_icon(), b.get_fill_composer(), slint::Model::row_count(&b.get_ext_image_workflows()), b.get_vo_model(),
                    );
                    let line = head + &format!(
                        "banner={:?} status={:?} mic={:?} mic_text={:?} talk={} voice={:?} takes={} vo_status={:?} vo_error={:?} reading={} theater={} running={} th={:?} zoom={} scale={} big={} preview={} settings={} tab={} agents={:?} all={:?} chats={:?} ed_id={:?} ed_place={:?} ed_error={:?} leaving={} lan={:?} lan_err={:?} print={:?} ring={:?}/{:?}/{:?}",
                        b.get_banner_text(), b.get_status_text(), b.get_mic(), b.get_mic_text(), b.get_talk(), b.get_chat_voice_name(), slint::Model::row_count(&b.get_vo_takes()), b.get_vo_status(), b.get_vo_error(), b.get_reading_index(), b.get_theater(), b.get_th_running(), b.get_th_status(), b.get_zoom_now(), ui.window().scale_factor(), b.get_big_index(), b.get_has_preview(), b.get_settings_open(), b.get_settings_tab(),
                        names(b.get_agent_items()), names(b.get_all_agents()), slint::Model::iter(&b.get_chats()).map(|c| format!("{}:{}{}", c.id, c.title, if c.folder { "/" } else { "" })).collect::<Vec<_>>(), b.get_ed_id(), b.get_ed_place(), b.get_ed_error(), b.get_ed_leaving(), b.get_lan_url(), b.get_lan_error(), b.get_lan_print(), b.get_context_used(), b.get_context_max(), b.get_context_text()
                    );
                    let mut rows = String::new();
                    app(|a| {
                        for (i, m) in a.session.messages.iter().enumerate() {
                            rows += &format!("\n  {i} {:?}{}{}{}{} {:?}", m.role, m.speaker.as_ref().map(|s| format!(" <{}>", s.1)).unwrap_or_default(), if m.images.is_empty() { String::new() } else { format!(" pics={}", m.images.len()) }, m.clip.as_ref().map(|c| format!(" clip={:.1}s", c.secs())).unwrap_or_default(), if m.heard.is_empty() { "" } else { " heard" }, m.content.as_str());
                        }
                        rows += &format!("\nbusy={} model={:?} agent={:?} zoom_set={}", crate::busy(a), a.session.model, a.session.agent, a.settings.zoom);
                    });
                    let t = std::env::temp_dir().join("qwkchat-say.tmp");
                    let _ = std::fs::write(&t, line.replace(" status=", "\nstatus=").replace(" agents=", "\nagents=") + &rows);
                    let _ = std::fs::rename(&t, std::env::temp_dir().join("qwkchat-say.txt"));
                }
                x => crate::trace_line(format!("drive: unknown {x}")),
            }
        }
    });
}

fn names(m: slint::ModelRc<crate::PickItem>) -> Vec<String> {
    slint::Model::iter(&m).map(|p| format!("{}:{}", p.id, p.name)).collect()
}
