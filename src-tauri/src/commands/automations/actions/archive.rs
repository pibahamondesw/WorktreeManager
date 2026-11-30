//! Archiving an automation leaves its folder where it is, so the scripts other automations link
//! to keep working: it only hides the automation from the list and closes it to runs, keeping its
//! history readable until it is unarchived.

use std::fs;
use std::path::{Path, PathBuf};

use super::*;
use crate::commands::automations::store::events::ItemStatus;
use crate::commands::automations::store::Archived;

const MAX_SCANNED_BYTES: u64 = 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 4;

/// Another automation whose files mention the archived one by name.
#[derive(Debug, PartialEq, Serialize)]
pub struct Reference {
    pub automation: String,
    /// Relative to that automation's folder.
    pub files: Vec<String>,
}

pub(super) fn ensure_unarchived(store: &RunStore, name: &str) -> Result<(), String> {
    match store.state(name)?.archived {
        Some(_) => Err(format!("{name} is archived; unarchive it first")),
        None => Ok(()),
    }
}

/// Pauses the automation and archives it, unless the engine still drives any of its runs or
/// items, or other automations mention it and `force` is unset.
pub fn archive(
    store: &RunStore,
    name: &str,
    by: Actor,
    references: &[Reference],
    force: bool,
) -> Result<AutomationState, String> {
    let writer = store.writer(name)?;
    let mut state = store.state(name)?;
    if state.archived.is_some() {
        return Ok(state);
    }
    if let Some(work) = open_work(store, name)? {
        return Err(format!(
            "{name} has {work}; let them end or cancel them before archiving"
        ));
    }
    if !force && !references.is_empty() {
        return Err(format!(
            "{name} is mentioned by {}; pass --force to archive it anyway",
            describe(references)
        ));
    }
    if state.enabled {
        state.enabled = false;
        state.pause_reason = Some(PauseReason::Manual);
        state.last_toggle = Some(Toggle::now(false, by, Some("Archived".into())));
    }
    state.next_run_at = None;
    state.archived = Some(Archived::now(by));
    writer.save_state(&state)?;
    Ok(state)
}

/// Restores the automation paused: its triggers wait until the owner resumes it.
pub fn unarchive(store: &RunStore, name: &str) -> Result<AutomationState, String> {
    let writer = store.writer(name)?;
    let mut state = store.state(name)?;
    if state.archived.take().is_some() {
        writer.save_state(&state)?;
    }
    Ok(state)
}

/// Active runs, and items queued, active, waiting or taken over, in words.
fn open_work(store: &RunStore, name: &str) -> Result<Option<String>, String> {
    let runs = active_runs(store, name)?.len();
    let items = store
        .latest_items(name)?
        .iter()
        .filter(|item| {
            matches!(
                item.item.status,
                ItemStatus::Queued | ItemStatus::Active | ItemStatus::Waiting | ItemStatus::Paused
            )
        })
        .count();
    let parts: Vec<String> = [
        counted(runs, "active run", "active runs"),
        counted(
            items,
            "item in progress or waiting",
            "items in progress or waiting",
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    Ok((!parts.is_empty()).then(|| parts.join(" and ")))
}

fn counted(count: usize, one: &str, many: &str) -> Option<String> {
    match count {
        0 => None,
        1 => Some(format!("1 {one}")),
        _ => Some(format!("{count} {many}")),
    }
}

fn describe(references: &[Reference]) -> String {
    references
        .iter()
        .map(|reference| format!("{} ({})", reference.automation, reference.files.join(", ")))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The unarchived automations among `folders` whose files name `name`, skipping symlinks, which
/// keep working while it is archived.
pub fn references(store: &RunStore, name: &str, folders: &[(String, PathBuf)]) -> Vec<Reference> {
    folders
        .iter()
        .filter(|(other, _)| other != name)
        .filter(|(other, _)| {
            !store
                .state(other)
                .is_ok_and(|state| state.archived.is_some())
        })
        .filter_map(|(other, folder)| {
            let mut files = Vec::new();
            collect_mentions(folder, folder, name, 0, &mut files);
            files.sort();
            (!files.is_empty()).then(|| Reference {
                automation: other.clone(),
                files,
            })
        })
        .collect()
}

fn collect_mentions(root: &Path, dir: &Path, name: &str, depth: usize, found: &mut Vec<String>) {
    let paths = fs::read_dir(dir).into_iter().flatten().flatten();
    for path in paths.map(|entry| entry.path()) {
        let metadata = fs::symlink_metadata(&path).ok();
        let hidden = path
            .file_name()
            .is_some_and(|file| file.to_string_lossy().starts_with('.'));
        if metadata.as_ref().is_some_and(fs::Metadata::is_dir) && !hidden && depth < MAX_SCAN_DEPTH
        {
            collect_mentions(root, &path, name, depth + 1, found);
        } else if metadata.is_some_and(|file| file.is_file() && file.len() <= MAX_SCANNED_BYTES)
            && fs::read_to_string(&path).is_ok_and(|text| mentions(&text, name))
        {
            let relative = path.strip_prefix(root).unwrap_or(&path);
            found.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// Whether `text` has `name` as a whole word: `deploy` is not in `deploy-staging`.
fn mentions(text: &str, name: &str) -> bool {
    let part_of_name = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    text.match_indices(name).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + name.len()..].chars().next();
        !before.is_some_and(part_of_name) && !after.is_some_and(part_of_name)
    })
}

fn folders<R: Runtime>(app: &AppHandle<R>) -> Result<Vec<(String, PathBuf)>, String> {
    Ok(definition::load_current(app)?
        .into_iter()
        .filter_map(|entry| {
            let folder = Path::new(&entry.path).parent()?.to_path_buf();
            Some((entry.name, folder))
        })
        .collect())
}

fn listed(folders: &[(String, PathBuf)], name: &str) -> Result<(), String> {
    if folders.iter().any(|(listed, _)| listed == name) {
        Ok(())
    } else {
        Err(format!("No automation named {name}"))
    }
}

#[tauri::command]
pub async fn automation_references<R: Runtime>(
    app: AppHandle<R>,
    name: String,
) -> Result<Vec<Reference>, String> {
    blocking(move || {
        let folders = folders(&app)?;
        listed(&folders, &name)?;
        Ok(references(&RunStore::of(&app)?, &name, &folders))
    })
    .await
}

#[tauri::command]
pub async fn automation_archive<R: Runtime>(
    app: AppHandle<R>,
    name: String,
    by: Actor,
    force: bool,
) -> Result<AutomationState, String> {
    let by = operator(by)?;
    blocking(move || {
        let folders = folders(&app)?;
        listed(&folders, &name)?;
        let store = RunStore::of(&app)?;
        let references = references(&store, &name, &folders);
        archive(&store, &name, by, &references, force)
    })
    .await
}

#[tauri::command]
pub async fn automation_unarchive<R: Runtime>(
    app: AppHandle<R>,
    name: String,
    by: Actor,
) -> Result<AutomationState, String> {
    operator(by)?;
    blocking(move || {
        listed(&folders(&app)?, &name)?;
        unarchive(&RunStore::of(&app)?, &name)
    })
    .await
}
