//! Very large composer pastes are saved as files the agent reads in parts instead of receiving
//! them inline. The folder is per task so resumed and new sessions of the task still find them;
//! closing the task removes it, and a purge by age catches what a failed removal left behind.
//! Launching a session refreshes the folder's age, so only tasks unused for a month lose theirs.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tauri::{AppHandle, Manager, Runtime};
use wtm_base::app_data::AppData;

const STALE_PASTE_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

fn pastes_root(app_data: &Path) -> PathBuf {
    AppData::ChatPastes.path(app_data)
}

fn is_safe_task_id(task_id: &str) -> bool {
    !task_id.is_empty()
        && task_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub(super) fn task_pastes_dir(app_data: &Path, task_id: &str) -> Result<PathBuf, String> {
    if !is_safe_task_id(task_id) {
        return Err(format!("Invalid task id: {task_id}"));
    }
    Ok(pastes_root(app_data).join(task_id))
}

fn ensure_task_pastes_dir(app_data: &Path, task_id: &str) -> Result<String, String> {
    let dir = task_pastes_dir(app_data, task_id)?;
    fs::create_dir_all(&dir)
        .and_then(|_| fs::File::open(&dir)?.set_modified(SystemTime::now()))
        .map_err(|e| format!("Could not create the pastes folder: {e}"))?;
    Ok(dir.to_string_lossy().into_owned())
}

/// Claude asks before reading outside its folders, so sessions launch with the task's paste
/// folder as an extra directory; it must exist for the flag to take effect. Without it the
/// session still starts, and reading a paste asks for permission.
pub(super) fn add_task_pastes_dir<R: Runtime>(
    app: &AppHandle<R>,
    task_id: &str,
    extra_dirs: &mut Vec<String>,
) {
    let ensured = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())
        .and_then(|app_data| ensure_task_pastes_dir(&app_data, task_id));
    match ensured {
        Ok(dir) => extra_dirs.push(dir),
        Err(error) => log::warn!("could not prepare the task's pastes folder: {error}"),
    }
}

fn save_paste(app_data: &Path, task_id: &str, text: &str) -> Result<PathBuf, String> {
    let dir = task_pastes_dir(app_data, task_id)?;
    fs::create_dir_all(&dir).map_err(|e| format!("Could not save the pasted text: {e}"))?;
    let path = dir.join(format!("{}.txt", uuid::Uuid::new_v4()));
    fs::write(&path, text).map_err(|e| format!("Could not save the pasted text: {e}"))?;
    Ok(path)
}

fn forget_task_pastes(app_data: &Path, task_id: &str) -> Result<(), String> {
    let dir = task_pastes_dir(app_data, task_id)?;
    match fs::remove_dir_all(&dir) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
        _ => Ok(()),
    }
}

pub(super) fn forget_task<R: Runtime>(app: &AppHandle<R>, task_id: &str) {
    let forgotten = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())
        .and_then(|app_data| forget_task_pastes(&app_data, task_id));
    if let Err(error) = forgotten {
        log::warn!("could not remove the task's pasted texts: {error}");
    }
}

fn purge_stale_pastes(app_data: &Path, max_age: Duration) {
    let Ok(entries) = fs::read_dir(pastes_root(app_data)) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > max_age);
        if stale {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

pub fn purge_stale_chat_pastes<R: Runtime>(app: AppHandle<R>) {
    if let Ok(app_data) = app.path().app_data_dir() {
        purge_stale_pastes(&app_data, STALE_PASTE_AGE);
    }
}

#[tauri::command(async)]
pub fn chat_save_paste<R: Runtime>(
    app: AppHandle<R>,
    task_id: String,
    text: String,
) -> Result<String, String> {
    let app_data = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let path = save_paste(&app_data, &task_id, &text)?;
    Ok(path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wtm-pastes-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn app_with_data(dir: &Path) -> tauri::App<MockRuntime> {
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = dir.to_string_lossy().into_owned();
        mock_builder().build(context).unwrap()
    }

    #[test]
    fn saves_pastes_in_the_task_folder_and_forgets_them_with_the_task() {
        let dir = temp_dir("app");
        let app = app_with_data(&dir);
        let app_data = app.path().app_data_dir().unwrap();

        let saved = chat_save_paste(app.handle().clone(), "t1".into(), "a log\n".into()).unwrap();
        let other = chat_save_paste(app.handle().clone(), "t2".into(), "kept".into()).unwrap();

        assert_eq!(fs::read_to_string(&saved).unwrap(), "a log\n");
        assert!(Path::new(&saved).starts_with(task_pastes_dir(&app_data, "t1").unwrap()));
        forget_task(app.handle(), "t1");
        forget_task(app.handle(), "t1");
        assert!(!Path::new(&saved).exists());
        assert!(Path::new(&other).exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_task_ids_that_would_escape_the_pastes_folder() {
        let dir = temp_dir("unsafe");
        for task_id in ["", "..", "a/b", "../t1"] {
            assert!(save_paste(&dir, task_id, "text").is_err());
            assert!(ensure_task_pastes_dir(&dir, task_id).is_err());
        }
        let app = app_with_data(&dir);
        forget_task(app.handle(), "../t1");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn launches_with_the_task_folder_as_an_extra_directory() {
        let dir = temp_dir("launch");
        let app = app_with_data(&dir);
        let mut extra_dirs = vec!["/wt/b".to_string()];
        add_task_pastes_dir(app.handle(), "t1", &mut extra_dirs);
        let expected = task_pastes_dir(&dir, "t1").unwrap();
        assert_eq!(
            extra_dirs,
            ["/wt/b".to_string(), expected.to_string_lossy().into_owned()]
        );
        assert!(expected.is_dir());
        purge_stale_pastes(&dir.join("missing"), STALE_PASTE_AGE);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn write_failures_are_reported_and_skip_the_launch_folder() {
        let dir = temp_dir("unwritable");
        fs::write(pastes_root(&dir), "not a folder").unwrap();
        assert!(save_paste(&dir, "t1", "text").is_err());
        assert!(forget_task_pastes(&dir, "t1").is_err());
        let app = app_with_data(&dir);
        let mut extra_dirs = Vec::new();
        add_task_pastes_dir(app.handle(), "t1", &mut extra_dirs);
        assert!(extra_dirs.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn purges_task_folders_unused_for_a_month() {
        let dir = temp_dir("purge");
        let age = |task_id: &str| {
            fs::File::open(task_pastes_dir(&dir, task_id).unwrap())
                .unwrap()
                .set_modified(SystemTime::now() - STALE_PASTE_AGE * 2)
                .unwrap()
        };
        for task_id in ["fresh", "stale", "relaunched"] {
            save_paste(&dir, task_id, "text").unwrap();
        }
        age("stale");
        age("relaunched");
        let app = app_with_data(&dir);
        add_task_pastes_dir(app.handle(), "relaunched", &mut Vec::new());
        purge_stale_chat_pastes(app.handle().clone());
        assert!(task_pastes_dir(&dir, "fresh").unwrap().exists());
        assert!(task_pastes_dir(&dir, "relaunched").unwrap().exists());
        assert!(!task_pastes_dir(&dir, "stale").unwrap().exists());
        let _ = fs::remove_dir_all(dir);
    }
}
