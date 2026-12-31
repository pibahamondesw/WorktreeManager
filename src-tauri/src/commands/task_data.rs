//! What deleting a task does with each entry of the app's data folder.

mod leftovers;

use std::path::Path;

use serde::Deserialize;
use tauri::{AppHandle, Manager, Runtime};
use wtm_base::app_data::AppData;

use super::agents::{Agents, LaunchContext};
use super::{chat, code_server};

pub use leftovers::remove_leftovers;

#[derive(Clone, Debug, Deserialize)]
pub struct DeletedTask {
    id: String,
    folders: Vec<String>,
}

type Forget = fn(&Path, &[DeletedTask]) -> Result<(), String>;

enum OnDeletion {
    Forget(Forget),
    /// `chat_close` forgets it when the task's sessions close, before its worktrees are removed.
    ForgottenOnClose,
    Kept,
}

fn on_deletion(entry: AppData) -> OnDeletion {
    use OnDeletion::{Forget, ForgottenOnClose, Kept};
    match entry {
        AppData::AgentSessions => Forget(forget_terminal_sessions),
        AppData::ChatCheckpoints => Forget(|path, tasks| {
            let folders: Vec<_> = tasks.iter().flat_map(|task| task.folders.clone()).collect();
            chat::forget_checkpoints(path, &folders)
        }),
        AppData::ChatQuestions => Forget(|path, tasks| {
            tasks
                .iter()
                .try_for_each(|task| chat::forget_questions(path, &task.id))
        }),
        AppData::Editor => Forget(|path, tasks| {
            let editor = AppData::Editor.path(path);
            tasks
                .iter()
                .try_for_each(|task| code_server::forget_task(&editor, &task.id))
        }),
        AppData::ChatConversations
        | AppData::ChatHandoffs
        | AppData::ChatInterrupted
        | AppData::ChatPastes
        | AppData::ChatResume
        | AppData::ChatSubagents
        | AppData::ChatTabs => ForgottenOnClose,
        // Run logs belong to their automation and keep it from repeating work.
        AppData::Automations => Kept,
        // Shared by content between tasks and purged after a month without use.
        AppData::ChatImages => Kept,
        // Deleted tasks still count toward the usage of their issue and runs.
        AppData::TokenUsage => Kept,
        AppData::ChatPreferences
        | AppData::LeftoversRemoved
        | AppData::Preferences
        | AppData::Shims => Kept,
    }
}

fn forget_terminal_sessions(app_data: &Path, tasks: &[DeletedTask]) -> Result<(), String> {
    let session_store = AppData::AgentSessions.path(app_data);
    for folder in tasks.iter().flat_map(|task| &task.folders) {
        let canonical_dir = chat::canonical_location(folder);
        let ctx = LaunchContext {
            canonical_dir: &canonical_dir,
            extra_dirs: &[],
            branch_name: None,
            session_store: &session_store,
        };
        for agent in Agents::default().adapters() {
            agent.forget_terminal_session(&ctx);
        }
    }
    Ok(())
}

/// Every entry is tried even when an earlier one fails.
fn forget(app_data: &Path, tasks: &[DeletedTask]) -> Result<(), String> {
    let failures: Vec<String> = AppData::ALL
        .iter()
        .filter_map(|entry| match on_deletion(*entry) {
            OnDeletion::Forget(forget) => forget(app_data, tasks)
                .err()
                .map(|error| format!("{}: {error}", entry.name())),
            _ => None,
        })
        .collect();
    if failures.is_empty() {
        return Ok(());
    }
    Err(failures.join("; "))
}

/// Removes what the app stored for deleted tasks, once their sessions are closed.
#[tauri::command]
pub async fn forget_task_data<R: Runtime>(
    app: AppHandle<R>,
    tasks: Vec<DeletedTask>,
) -> Result<(), String> {
    let app_data = app.path().app_data_dir().map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || forget(&app_data, &tasks))
        .await
        .map_err(|e| format!("Task failed: {e}"))?
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    fn deleted(id: &str, folder: &Path) -> DeletedTask {
        DeletedTask {
            id: id.into(),
            folders: vec![folder.to_string_lossy().into_owned()],
        }
    }

    fn write(path: PathBuf, content: &str) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn deleting_a_task_forgets_every_entry_it_owns_and_keeps_the_rest() {
        use tauri::test::{mock_builder, mock_context, noop_assets};
        let mut context = mock_context(noop_assets());
        let root = std::env::temp_dir().join(format!("wtm-task-data-{}", uuid::Uuid::new_v4()));
        context.config_mut().identifier = root.to_string_lossy().into_owned();
        let app = mock_builder().build(context).unwrap();
        let data = app.path().app_data_dir().unwrap();
        fs::create_dir_all(&root).unwrap();
        let worktree = fs::canonicalize(&root).unwrap().join("worktree");
        let folder = worktree.to_string_lossy();

        let checkpoint = format!("chat-checkpoints/{}.json", uuid::Uuid::new_v4());
        let repository = serde_json::json!({
            "folder": folder, "head": "abc\n", "branch": "main\n", "files": {}, "delta": true
        });
        let checkpoints = serde_json::json!({ "repositories": [repository] });
        let session = format!("agent-sessions/claude/{:x}.json", md5::compute(&*folder));
        let editor = format!("editor/sessions/{}/state", code_server::task_key("t1"));
        let owned = [
            write(data.join(checkpoint), &checkpoints.to_string()),
            write(data.join(session), "{}"),
            write(data.join(editor), ""),
        ];
        let question = |task: &str| serde_json::json!([{ "id": "q", "after": [], "questions": [], "task": task }]);
        let questions = write(
            data.join("chat-questions.json"),
            &serde_json::json!({ "c1": question("t1"), "c2": question("t2") }).to_string(),
        );
        let usage = write(data.join("token-usage/t1.json"), "{}");

        let forgotten = forget_task_data(app.handle().clone(), vec![deleted("t1", &worktree)]);
        tauri::async_runtime::block_on(forgotten).unwrap();
        for path in owned {
            assert!(!path.exists(), "{} remains", path.display());
        }
        let questions = fs::read_to_string(questions).unwrap();
        assert!(!questions.contains("t1") && questions.contains("t2"));
        assert!(usage.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failure_is_reported_and_does_not_stop_the_other_entries() {
        let data = std::env::temp_dir().join(format!("wtm-task-data-{}", uuid::Uuid::new_v4()));
        write(data.join("chat-checkpoints"), "");
        let editor = format!("editor/sessions/{}/state", code_server::task_key("t1"));
        let editor = write(data.join(editor), "");
        let error = forget(&data, &[deleted("t1", &data.join("worktree"))]).unwrap_err();
        assert!(error.starts_with("chat-checkpoints: "), "{error}");
        assert!(!editor.exists());
        fs::remove_dir_all(data).unwrap();
    }

    fn sources(directory: &Path) -> Vec<PathBuf> {
        fs::read_dir(directory)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| !path.ends_with("target"))
            .flat_map(|path| match path.is_dir() {
                true => sources(&path),
                false => vec![path],
            })
            .filter(|path| {
                let name = path.file_name().unwrap().to_string_lossy();
                name.ends_with(".rs") && !name.ends_with("tests.rs") && !name.starts_with("test_")
            })
            .collect()
    }

    /// The places that name something in the app's data folder without an `AppData` entry.
    fn unlisted_data(source: &str) -> Vec<String> {
        let code: String = source
            .split("#[cfg(test)]\nmod tests")
            .next()
            .unwrap()
            .split_whitespace()
            .collect();
        let excerpts = |start: &str| {
            code.match_indices(start)
                .map(|(index, _)| {
                    let rest = &code[index..];
                    rest[..rest.find([';', '}']).unwrap_or(rest.len())].to_string()
                })
                .collect::<Vec<_>>()
        };
        let state_files = excerpts("StateFile::new(")
            .into_iter()
            .filter(|excerpt| !excerpt.starts_with("StateFile::new(AppData::"));
        let joined = ["app_data.join(", "data_dir.join(", "store_builder(\""]
            .into_iter()
            .flat_map(excerpts);
        let through_variables = code
            .match_indices("app_data_dir()")
            .filter_map(|(index, _)| {
                let statement = code[..index].rsplit([';', '{', '}']).next()?;
                let name = statement.strip_prefix("let")?.split('=').next()?;
                Some(excerpts(&format!("{name}.join(")))
            })
            .flatten();
        let resolved = excerpts("app_data_dir()")
            .into_iter()
            .filter(|excerpt| excerpt.contains(".join("));
        state_files
            .chain(joined)
            .chain(through_variables)
            .chain(resolved)
            .collect()
    }

    #[test]
    fn everything_in_the_data_folder_is_listed() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let unlisted: Vec<_> = [root.join("src"), root.join("crates")]
            .iter()
            .flat_map(|directory| sources(directory))
            .map(|path| (unlisted_data(&fs::read_to_string(&path).unwrap()), path))
            .filter(|(places, _)| !places.is_empty())
            .collect();
        assert!(
            unlisted.is_empty(),
            "Add an entry to AppData and decide in on_deletion what deleting a task does with it: {unlisted:#?}"
        );
    }

    #[test]
    fn recognizes_data_without_an_entry() {
        for source in [
            "StateFile::new(dir.join(\"new.json\"), &LOCK);",
            "let dir = app_data.join(\"new\");",
            "let dir = data_dir\n    .join(\"new\");",
            "let dir = app_data.join(NEW_FILE);",
            "let root = app.path().app_data_dir()?;\nlet dir = root.join(\"new\");",
            "app.store_builder(\"new.json\").build();",
            "app.path()\n    .app_data_dir()\n    .map(|dir| dir.join(\"new\"));",
        ] {
            assert_eq!(unlisted_data(source).len(), 1, "{source}");
        }
        for source in [
            "StateFile::new(AppData::ChatTabs.path(dir), &LOCK);",
            "#[cfg(test)]\nmod tests { let dir = app_data.join(\"new\"); }",
        ] {
            assert!(unlisted_data(source).is_empty(), "{source}");
        }
    }
}
