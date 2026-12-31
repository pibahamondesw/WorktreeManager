//! Removes, once per installation, what tasks deleted by earlier versions left in the data folder.
//! Deleting a task takes its data along since then.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use tauri::{AppHandle, Manager, Runtime};
use wtm_base::app_data::AppData;

use crate::commands::{chat, code_server};

#[derive(Deserialize)]
struct Preferences {
    tasks: Vec<Task>,
}

#[derive(Deserialize)]
struct Task {
    id: String,
    members: Vec<Member>,
}

#[derive(Deserialize)]
struct Member {
    path: String,
}

pub fn remove_leftovers<R: Runtime>(app: AppHandle<R>) {
    let removed = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())
        .and_then(|app_data| remove_once(&app_data));
    match removed {
        Ok(Some(bytes)) => {
            let megabytes = bytes / 1_000_000;
            log::info!("Removed about {megabytes} MB that deleted tasks had left");
        }
        Ok(None) => {}
        Err(error) => {
            log::warn!("What deleted tasks left is tried again on the next start: {error}");
        }
    }
}

/// The bytes it freed, none when an earlier start already finished.
fn remove_once(app_data: &Path) -> Result<Option<u64>, String> {
    let finished = AppData::LeftoversRemoved.path(app_data);
    if finished.exists() {
        return Ok(None);
    }
    let before = stored_bytes(app_data);
    remove(app_data)?;
    fs::write(&finished, "").map_err(|error| error.to_string())?;
    Ok(Some(before.saturating_sub(stored_bytes(app_data))))
}

/// Tasks are read after listing what is stored, so the folders and sessions of a new task are not
/// taken for leftovers. Checkpoints go first, as a new task may reuse the folder of a deleted one.
fn remove(app_data: &Path) -> Result<(), String> {
    let editor = AppData::Editor.path(app_data);
    let sessions = code_server::session_keys(&editor);
    let checkpoints = chat::checkpointed_folders(app_data)?;
    let tasks = current_tasks(app_data)?;

    let folders = folders_without_task(checkpoints, &folder_names(&tasks));
    let current: BTreeSet<_> = tasks
        .iter()
        .map(|task| code_server::task_key(&task.id))
        .collect();
    let sessions = sessions.difference(&current).cloned().collect();
    let failures: Vec<_> = [
        chat::forget_checkpoints(app_data, &folders),
        chat::forget_unused_contents(app_data),
        code_server::forget_sessions(&editor, &sessions),
    ]
    .into_iter()
    .filter_map(Result::err)
    .collect();
    if editor.join("runtime").exists() {
        code_server::remove_replaced(&editor);
    }
    if failures.is_empty() {
        return Ok(());
    }
    Err(failures.join("; "))
}

/// An empty list fails too, as it may come from preferences that were lost.
fn current_tasks(app_data: &Path) -> Result<Vec<Task>, String> {
    let file = AppData::Preferences.path(app_data);
    let tasks = fs::read(file)
        .map_err(|error| error.to_string())
        .and_then(|contents| {
            serde_json::from_slice::<Preferences>(&contents).map_err(|error| error.to_string())
        })
        .map_err(|error| format!("Cannot read the tasks: {error}"))?
        .tasks;
    if tasks.is_empty() {
        return Err("There are no tasks".into());
    }
    Ok(tasks)
}

/// Compared by name, as a location that cannot be resolved now, such as a disk that is not mounted,
/// would not match the resolved path its checkpoints have.
fn folder_names(tasks: &[Task]) -> BTreeSet<OsString> {
    tasks
        .iter()
        .flat_map(|task| &task.members)
        .flat_map(|Member { path }| [Some(PathBuf::from(path)), fs::canonicalize(path).ok()])
        .flatten()
        .filter_map(|path| path.file_name().map(OsString::from))
        .collect()
}

/// A folder that shares a checkpoint with a task's folder stays, since forgetting it would take
/// that checkpoint along.
fn folders_without_task(
    checkpoints: Vec<Vec<String>>,
    current: &BTreeSet<OsString>,
) -> Vec<String> {
    let is_current = |folder: &String| {
        let name = Path::new(folder).file_name();
        name.map_or(true, |name| current.contains(name))
    };
    let (kept, left): (Vec<_>, Vec<_>) = checkpoints
        .into_iter()
        .partition(|folders| folders.iter().any(is_current));
    let kept: BTreeSet<_> = kept.into_iter().flatten().collect();
    let left: BTreeSet<_> = left.into_iter().flatten().collect();
    left.difference(&kept).cloned().collect()
}

fn stored_bytes(app_data: &Path) -> u64 {
    [AppData::ChatCheckpoints, AppData::Editor]
        .iter()
        .map(|entry| size(&entry.path(app_data)))
        .sum()
}

fn size(path: &Path) -> u64 {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| size(&entry.path()))
            .sum(),
        Ok(metadata) => metadata.len(),
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tauri::test::{mock_builder, mock_context, noop_assets};

    use super::*;

    struct Data(PathBuf);

    impl Data {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("wtm-leftovers-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn write(&self, path: &str, content: &str) -> PathBuf {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }

        fn folder(&self, name: &str) -> String {
            let root = fs::canonicalize(&self.0).unwrap();
            root.join(name).to_string_lossy().into_owned()
        }

        fn checkpoint(&self, folders: &[&str]) -> PathBuf {
            let repositories: Vec<_> = folders
                .iter()
                .map(|name| {
                    json!({ "folder": self.folder(name), "head": "abc\n", "branch": "main\n", "files": {} })
                })
                .collect();
            self.write(
                &format!("chat-checkpoints/{}.json", uuid::Uuid::new_v4()),
                &json!({ "repositories": repositories }).to_string(),
            )
        }

        fn session(&self, task: &str) -> PathBuf {
            let key = code_server::task_key(task);
            self.write(&format!("editor/sessions/{key}/task.code-workspace"), "{}")
        }

        fn tasks(&self, tasks: &[&str]) {
            let tasks: Vec<_> = tasks
                .iter()
                .map(|task| json!({ "id": task, "members": [{ "path": self.folder(task) }] }))
                .collect();
            self.write("store.json", &json!({ "tasks": tasks }).to_string());
        }
    }

    impl Drop for Data {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn removes_what_deleted_tasks_left_and_keeps_what_current_ones_use() {
        let data = Data::new();
        data.tasks(&["current"]);
        let kept = [
            data.checkpoint(&["current"]),
            data.checkpoint(&["current", "removed-member"]),
            data.checkpoint(&["removed-member"]),
            data.session("current"),
            data.write("editor/sessions/unknown", ""),
        ];
        let left = [data.checkpoint(&["deleted"]), data.session("deleted")];
        assert!(remove_once(&data.0).unwrap().unwrap() > 0);
        for path in kept {
            assert!(path.exists(), "{} is gone", path.display());
        }
        for path in left {
            assert!(!path.exists(), "{} remains", path.display());
        }
    }

    #[test]
    fn keeps_the_checkpoints_of_a_task_whose_location_cannot_be_resolved() {
        let data = Data::new();
        let kept = data.checkpoint(&["unmounted/current"]);
        let left = data.checkpoint(&["unmounted/deleted"]);
        let task = json!({ "id": "t", "members": [{ "path": "/missing-link/current" }] });
        data.write("store.json", &json!({ "tasks": [task] }).to_string());
        remove_once(&data.0).unwrap();
        assert!(kept.exists() && !left.exists());
    }

    #[test]
    fn runs_once() {
        let data = Data::new();
        data.tasks(&["current"]);
        assert_eq!(remove_once(&data.0).unwrap(), Some(0));
        let later = data.session("deleted");
        assert_eq!(remove_once(&data.0).unwrap(), None);
        assert!(later.exists());
    }

    #[test]
    fn removes_nothing_without_a_readable_list_of_tasks() {
        let data = Data::new();
        let left = [data.checkpoint(&["deleted"]), data.session("deleted")];
        let member_without_path = json!({ "tasks": [{ "id": "t", "members": [{}] }] }).to_string();
        for preferences in [
            None,
            Some("{ \"tasks\": [{ \"id\""),
            Some("{}"),
            Some("{ \"tasks\": [] }"),
            Some(member_without_path.as_str()),
        ] {
            if let Some(preferences) = preferences {
                data.write("store.json", preferences);
            }
            assert!(remove_once(&data.0).is_err(), "{preferences:?}");
            assert!(left.iter().all(|path| path.exists()), "{preferences:?}");
        }
        data.tasks(&["current"]);
        remove_once(&data.0).unwrap();
        assert!(left.iter().all(|path| !path.exists()));
    }

    #[test]
    fn a_failure_does_not_stop_the_rest_and_is_tried_again() {
        let data = Data::new();
        data.tasks(&["current"]);
        let blocked = data.write(
            &format!("editor/sessions/{}", code_server::task_key("deleted")),
            "",
        );
        let checkpoint = data.checkpoint(&["deleted"]);
        assert!(remove_once(&data.0).unwrap_err().contains("Cannot remove"));
        assert!(!checkpoint.exists());
        fs::remove_file(blocked).unwrap();
        assert!(remove_once(&data.0).unwrap().is_some());
    }

    #[test]
    fn the_app_removes_them_when_it_starts() {
        let data = Data::new();
        data.tasks(&["current"]);
        data.write("editor/runtime/file", "");
        let left = data.session("deleted");
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = data.0.to_string_lossy().into_owned();
        let app = mock_builder().build(context).unwrap();
        for _ in 0..2 {
            remove_leftovers(app.handle().clone());
            assert!(!left.exists());
        }
        fs::remove_file(AppData::LeftoversRemoved.path(&data.0)).unwrap();
        fs::remove_file(AppData::Preferences.path(&data.0)).unwrap();
        let kept = data.session("deleted");
        remove_leftovers(app.handle().clone());
        assert!(kept.exists());
    }
}
