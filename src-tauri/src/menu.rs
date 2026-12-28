use serde::Deserialize;
use std::sync::Mutex;
use tauri::{Emitter, Manager};

#[cfg(target_os = "macos")]
#[path = "menu/editor.rs"]
pub mod editor;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(
    windows,
    allow(dead_code, reason = "Windows has no native menu to apply")
)]
pub struct ShortcutBinding {
    id: String,
    action: String,
    key: String,
    modifiers: Vec<String>,
    contexts: Vec<String>,
    #[serde(default)]
    in_text: bool,
}

#[derive(Clone, Default)]
#[cfg_attr(
    windows,
    allow(dead_code, reason = "Windows has no native menu to apply")
)]
pub struct ShortcutMenuState {
    bindings: Vec<ShortcutBinding>,
    capturing: bool,
    context: String,
    editing: bool,
    web_handles_undo: bool,
}

const NATIVE_ACTIONS: [&str; 7] = [
    "back",
    "search",
    "history-back",
    "history-forward",
    "history-recent",
    "attention-next",
    "attention-previous",
];

fn accelerator(binding: &ShortcutBinding) -> Result<String, String> {
    if !NATIVE_ACTIONS.contains(&binding.action.as_str()) {
        return Err("Unknown shortcut command".into());
    }
    if binding.modifiers.is_empty() {
        return Err("Native shortcuts require a modifier".into());
    }
    let mut parts = Vec::new();
    for modifier in &binding.modifiers {
        parts.push(match modifier.as_str() {
            "meta" => "Super",
            "ctrl" => "Control",
            "alt" => "Alt",
            "shift" => "Shift",
            _ => return Err("Unknown shortcut modifier".into()),
        });
    }
    if binding.key == "+" && !binding.modifiers.iter().any(|m| m == "shift") {
        parts.push("Shift");
    }
    let key = match binding.key.as_str() {
        "+" => "Equal",
        " " => "Space",
        "ArrowLeft" => "Left",
        "ArrowRight" => "Right",
        "ArrowUp" => "Up",
        "ArrowDown" => "Down",
        other => other,
    };
    parts.push(key);
    Ok(parts.join("+"))
}

/// On Windows a native menu would become a menu bar inside the window, and the shortcuts it
/// carries are already handled by the web UI, so no menu is installed there.
#[cfg(windows)]
fn apply_menu(_app: &tauri::AppHandle, _state: &ShortcutMenuState) -> Result<(), String> {
    Ok(())
}

#[cfg(not(windows))]
fn apply_menu(app: &tauri::AppHandle, state: &ShortcutMenuState) -> Result<(), String> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
    let ShortcutMenuState {
        bindings,
        context,
        capturing,
        editing,
        web_handles_undo,
    } = state;
    let (capturing, editing) = (*capturing, *editing);
    let menu = if capturing {
        Menu::new(app)
    } else {
        Menu::default(app)
    }
    .map_err(|e| e.to_string())?;
    let mut removed = vec![PredefinedMenuItem::close_window(app, None)];
    if *web_handles_undo {
        // Without Undo, AppKit gives its shortcut to Redo.
        removed.extend([
            PredefinedMenuItem::undo(app, None),
            PredefinedMenuItem::redo(app, None),
        ]);
    }
    let removed_texts = removed
        .into_iter()
        .map(|item| item.and_then(|item| item.text()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    for item in menu.items().map_err(|e| e.to_string())? {
        if let Some(submenu) = item.as_submenu() {
            for item in submenu.items().map_err(|e| e.to_string())? {
                if let Some(predefined) = item.as_predefined_menuitem() {
                    if removed_texts.contains(&predefined.text().map_err(|e| e.to_string())?) {
                        submenu.remove(predefined).map_err(|e| e.to_string())?;
                    }
                }
            }
        }
    }
    let tasks = Submenu::new(app, "Tasks", true).map_err(|e| e.to_string())?;
    for (action, label) in [
        ("back", "Back to tasks"),
        ("search", "Search tasks"),
        ("history-back", "Previous location"),
        ("history-forward", "Next location"),
        ("history-recent", "Recently viewed"),
        ("attention-next", "Next task needing attention"),
        ("attention-previous", "Previous task needing attention"),
    ] {
        let values: Vec<_> = bindings
            .iter()
            .filter(|b| {
                b.action == action
                    && b.contexts.iter().any(|c| c == context)
                    && (!editing || b.in_text)
            })
            .collect();
        if values.is_empty() {
            let item = MenuItem::with_id(
                app,
                format!("shortcut:{action}:unassigned"),
                label,
                !capturing,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?;
            tasks.append(&item).map_err(|e| e.to_string())?;
        }
        for binding in values {
            let accel = accelerator(binding)?;
            let item = MenuItem::with_id(
                app,
                format!("shortcut:{action}:{}", binding.id),
                label,
                !capturing,
                if capturing {
                    None
                } else {
                    Some(accel.as_str())
                },
            )
            .map_err(|e| format!("Cannot assign native shortcut: {e}"))?;
            tasks.append(&item).map_err(|e| e.to_string())?;
        }
    }
    menu.append(&tasks).map_err(|e| e.to_string())?;
    app.set_menu(menu).map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    editor::update_priority(bindings, capturing, context, editing);
    Ok(())
}

#[tauri::command]
pub fn set_shortcut_menu(
    app: tauri::AppHandle,
    bindings: Vec<ShortcutBinding>,
    state: tauri::State<'_, Mutex<ShortcutMenuState>>,
) -> Result<(), String> {
    for binding in &bindings {
        accelerator(binding)?;
    }
    let mut state = state.lock().map_err(|e| e.to_string())?;
    if state.capturing {
        for binding in &bindings {
            tauri::menu::MenuItem::with_id(
                &app,
                format!("validate:{}", binding.id),
                "",
                false,
                Some(accelerator(binding)?),
            )
            .map_err(|e| format!("Cannot assign native shortcut: {e}"))?;
        }
    }
    let next = ShortcutMenuState {
        bindings,
        ..state.clone()
    };
    apply_menu(&app, &next)?;
    *state = next;
    Ok(())
}

#[tauri::command]
pub fn set_shortcut_capture(
    app: tauri::AppHandle,
    active: bool,
    state: tauri::State<'_, Mutex<ShortcutMenuState>>,
) -> Result<(), String> {
    let mut state = state.lock().map_err(|e| e.to_string())?;
    let next = ShortcutMenuState {
        capturing: active,
        ..state.clone()
    };
    apply_menu(&app, &next)?;
    *state = next;
    Ok(())
}

#[tauri::command]
pub fn set_shortcut_context(
    app: tauri::AppHandle,
    context: String,
    editing: bool,
    web_handles_undo: bool,
    state: tauri::State<'_, Mutex<ShortcutMenuState>>,
) -> Result<(), String> {
    if !matches!(
        context.as_str(),
        "list" | "task" | "chat" | "palette" | "modal"
    ) {
        return Err("Unknown shortcut context".into());
    }
    let mut state = state.lock().map_err(|e| e.to_string())?;
    let next = ShortcutMenuState {
        context,
        editing,
        web_handles_undo,
        ..state.clone()
    };
    apply_menu(&app, &next)?;
    *state = next;
    Ok(())
}

pub fn setup(app: &tauri::App) -> tauri::Result<()> {
    let state = ShortcutMenuState {
        context: "list".into(),
        ..Default::default()
    };
    apply_menu(app.handle(), &state).map_err(std::io::Error::other)?;
    app.manage(Mutex::new(state));
    app.on_menu_event(|app, event| forward_menu_action(app, event.id().as_ref()));
    Ok(())
}

fn menu_action(id: &str) -> Option<&'static str> {
    let item = id.strip_prefix("shortcut:")?;
    NATIVE_ACTIONS.into_iter().find(|action| {
        item.strip_prefix(action)
            .is_some_and(|rest| rest.starts_with(':'))
    })
}

pub fn forward_menu_action(app: &tauri::AppHandle, id: &str) {
    let Some(action) = menu_action(id) else {
        return;
    };
    if let Some(main) = app.get_webview("main") {
        let _ = main.set_focus();
    }
    let _ = app.emit_to("main", "editor-navigate", action);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn translates_explicit_modifiers_and_symbols() {
        let binding = ShortcutBinding {
            id: "native.back.0".into(),
            action: "back".into(),
            key: "[".into(),
            modifiers: vec!["meta".into()],
            contexts: vec!["task".into()],
            in_text: false,
        };
        assert_eq!(accelerator(&binding).unwrap(), "Super+[");
        assert_eq!(
            accelerator(&ShortcutBinding {
                key: "+".into(),
                ..binding
            })
            .unwrap(),
            "Super+Shift+Equal"
        );
    }
    #[test]
    fn maps_menu_items_to_their_action() {
        for (id, action) in [
            ("shortcut:back:native.back.0", Some("back")),
            ("shortcut:history-back:unassigned", Some("history-back")),
            (
                "shortcut:history-recent:app.history.recent.0",
                Some("history-recent"),
            ),
            ("shortcut:history-sideways:x", None),
            ("history-back:x", None),
        ] {
            assert_eq!(menu_action(id), action, "{id}");
        }
    }

    #[test]
    fn translates_history_accelerators() {
        for (action, key, expected) in [
            ("history-back", "ArrowLeft", "Super+Left"),
            ("history-forward", "ArrowRight", "Super+Right"),
            ("history-recent", "y", "Super+y"),
            ("attention-next", ".", "Super+."),
            ("attention-previous", ",", "Super+,"),
        ] {
            let binding = ShortcutBinding {
                id: action.into(),
                action: action.into(),
                key: key.into(),
                modifiers: vec!["meta".into()],
                contexts: vec!["list".into()],
                in_text: false,
            };
            assert_eq!(accelerator(&binding).unwrap(), expected);
        }
    }

    #[test]
    fn rejects_unknown_commands_and_modifiers() {
        let mut binding = ShortcutBinding {
            id: "x".into(),
            action: "other".into(),
            key: "p".into(),
            modifiers: vec!["meta".into()],
            contexts: vec!["task".into()],
            in_text: false,
        };
        assert!(accelerator(&binding).is_err());
        binding.action = "search".into();
        binding.modifiers = vec!["unknown".into()];
        assert!(accelerator(&binding).is_err());
    }
}
