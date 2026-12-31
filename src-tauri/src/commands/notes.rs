use std::fs;
use std::path::PathBuf;

use tokio::sync::Mutex;

use super::user_file::UserFile;

/// Notes are read, changed and replaced as a whole, so their writes take turns in arrival order.
/// Those waiting hold no thread, since a vault in a synced folder can take long to answer.
static NOTE_TURN: Mutex<()> = Mutex::const_new(());

async fn in_turn<T: Send + 'static>(
    write: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let _turn = NOTE_TURN.lock().await;
    tauri::async_runtime::spawn_blocking(write)
        .await
        .map_err(|e| format!("Task failed: {e}"))?
}

#[tauri::command]
pub async fn ensure_task_note(
    notes_path: String,
    file_name: String,
    contents: String,
    note_folder: Option<String>,
) -> Result<String, String> {
    in_turn(move || ensure_note(notes_path, file_name, contents, note_folder)).await
}

#[tauri::command]
pub async fn archive_task_note(
    notes_path: String,
    file_name: String,
    today: String,
    note_folder: Option<String>,
) -> Result<Option<String>, String> {
    in_turn(move || archive_note(notes_path, file_name, today, note_folder)).await
}

#[tauri::command]
pub async fn append_task_note(
    notes_path: String,
    file_name: String,
    note_folder: Option<String>,
    entry: String,
    key: String,
) -> Result<bool, String> {
    in_turn(move || append_to_note(notes_path, file_name, note_folder, entry, key)).await
}

/// Reject a note name that could escape the notes folder. Notes live flat in
/// `<notes_path>/`, so any separator or `..` is invalid rather than merely unusual.
fn validate_file_name(file_name: &str) -> Result<(), String> {
    let name = file_name.trim();
    if name.is_empty() {
        return Err("Empty note name".to_string());
    }
    if name.contains('/') || name.contains('\\') || name.split('.').any(|p| p == "..") {
        return Err(format!("Refusing to use a note name with a path: {name}"));
    }
    if !name.ends_with(".md") {
        return Err(format!("Note name must end in .md: {name}"));
    }
    Ok(())
}

fn note_dirs(notes_path: &str, note_folder: Option<&str>) -> Result<(PathBuf, PathBuf), String> {
    let active = PathBuf::from(notes_path);
    let archived = active.join("_archive");
    match note_folder {
        None => Ok((active, archived)),
        Some(folder)
            if !folder.is_empty()
                && folder != "_archive"
                && folder
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') =>
        {
            Ok((active.join(folder), archived.join(folder)))
        }
        Some(_) => Err("Invalid task note folder".into()),
    }
}

/// Create the task note if it does not exist yet, and return its absolute path.
///
/// Idempotent by design: an existing note — active or already archived — is returned
/// untouched. The app owns the frontmatter only at creation time; everything the user
/// or an agent writes afterwards is theirs.
fn ensure_note(
    notes_path: String,
    file_name: String,
    contents: String,
    note_folder: Option<String>,
) -> Result<String, String> {
    validate_file_name(&file_name)?;
    let file_name = file_name.trim();

    let (dir, archived_dir) = note_dirs(&notes_path, note_folder.as_deref())?;

    let active = dir.join(file_name);
    if active.exists() {
        return Ok(active.to_string_lossy().to_string());
    }
    let archived = archived_dir.join(file_name);
    if archived.exists() {
        return Ok(archived.to_string_lossy().to_string());
    }

    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create notes folder: {e}"))?;
    UserFile::new(&active)
        .unchanged_from("")
        .replace(&contents)?;
    Ok(active.to_string_lossy().to_string())
}

/// Set `status: archived` and `updated: <today>` in the **first** frontmatter block only,
/// leaving the body — including any `status:` mention in it — alone.
fn archive_frontmatter(contents: &str, today: &str) -> String {
    let mut out = String::with_capacity(contents.len() + 16);
    let mut in_frontmatter = false;
    let mut seen_first_line = false;

    for line in contents.lines() {
        if !seen_first_line {
            seen_first_line = true;
            if line.trim_end() == "---" {
                in_frontmatter = true;
                out.push_str(line);
                out.push('\n');
                continue;
            }
        }
        if in_frontmatter {
            if line.trim_end() == "---" {
                in_frontmatter = false;
            } else if line.starts_with("status:") {
                out.push_str("status: archived\n");
                continue;
            } else if line.starts_with("updated:") {
                out.push_str(&format!("updated: {today}\n"));
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn archive_note(
    notes_path: String,
    file_name: String,
    today: String,
    note_folder: Option<String>,
) -> Result<Option<String>, String> {
    validate_file_name(&file_name)?;
    let (active_dir, archived_dir) = note_dirs(&notes_path, note_folder.as_deref())?;
    let src = active_dir.join(file_name.trim());
    let dest = archived_dir.join(file_name.trim());
    let (source, target) = if note_folder.is_some() {
        (active_dir, archived_dir)
    } else {
        (src.clone(), dest.clone())
    };
    if !source.exists() {
        return Ok(None);
    }
    if target.exists() {
        return Err(format!(
            "Archive destination already exists: {}",
            target.display()
        ));
    }
    fs::create_dir_all(target.parent().unwrap())
        .map_err(|e| format!("Failed to create archive folder: {e}"))?;
    if src.exists() {
        let contents = fs::read_to_string(&src).map_err(|e| format!("Failed to read note: {e}"))?;
        UserFile::new(&src)
            .unchanged_from(&contents)
            .replace(archive_frontmatter(&contents, &today))?;
    }
    fs::rename(&source, &target).map_err(|e| format!("Failed to archive note: {e}"))?;
    Ok(Some(dest.to_string_lossy().to_string()))
}

/// Append `- <entry> <!-- <key> -->` to the active note unless an entry with `key` is already
/// there. Returns whether it appended. Nothing else in the note changes.
fn append_to_note(
    notes_path: String,
    file_name: String,
    note_folder: Option<String>,
    entry: String,
    key: String,
) -> Result<bool, String> {
    validate_file_name(&file_name)?;
    let (dir, _) = note_dirs(&notes_path, note_folder.as_deref())?;
    let path = dir.join(file_name.trim());
    let contents = fs::read_to_string(&path).map_err(|e| format!("Failed to read note: {e}"))?;
    let marker = format!("<!-- {key} -->");
    if contents.contains(&marker) {
        return Ok(false);
    }
    let separator = if contents.is_empty() || contents.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let line = entry.lines().collect::<Vec<_>>().join(" ");
    UserFile::new(&path)
        .unchanged_from(&contents)
        .replace(format!("{contents}{separator}- {line} {marker}\n"))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::future::Future;

    use tauri::async_runtime::{block_on, spawn};

    use super::*;

    fn note(status: &str) -> String {
        format!(
            "---\ntitle: \"WOR-39\"\ntype: task-log\nstatus: {status}\nupdated: 2026-01-01\n---\n\n## Log\n\n- status: active is what the app wrote\n"
        )
    }

    #[test]
    fn rejects_names_that_escape_the_notes_folder() {
        assert!(validate_file_name("../escape.md").is_err());
        assert!(validate_file_name("sub/dir.md").is_err());
        assert!(validate_file_name("a\\b.md").is_err());
        assert!(validate_file_name("").is_err());
        assert!(validate_file_name("no-extension").is_err());
        assert!(validate_file_name("WOR-39-slug.md").is_ok());
        // A leading dot or a dotted stem is fine — only a `..` segment is not.
        assert!(validate_file_name("v1.2-notes.md").is_ok());
    }

    #[test]
    fn archive_rewrites_only_the_first_frontmatter_block() {
        let out = archive_frontmatter(&note("active"), "2026-08-04");
        assert!(out.contains("status: archived\n"));
        assert!(out.contains("updated: 2026-08-04\n"));
        // The body mention survives untouched.
        assert!(out.contains("- status: active is what the app wrote"));
        assert_eq!(out.matches("status: archived").count(), 1);
    }

    #[test]
    fn archive_leaves_a_body_only_note_alone() {
        let body = "# No frontmatter\n\nstatus: active\n";
        assert_eq!(archive_frontmatter(body, "2026-08-04"), body);
    }

    /// Byte-for-byte what `buildTaskNote` in src/services/notes.ts writes.
    const APP_SCAFFOLD: &str = "---\ntitle: \"WOR-39 — Evaluar\"\ntype: task-log\nstatus: active\ncreated: 2026-08-04\nupdated: 2026-08-04\ntags: []\ntickets: [WOR-39]\nbranch: \"pedro/wor-39\"\nworkspace: \"WM\"\nrepos: [wm]\nworktrees:\n  - repo: wm\n    path: \"/wt/wm\"\nprs: []\nrelated: []\n---\n\n## Context\n\n## Decisions\n\n## Learnings\n\n## Log\n";

    #[test]
    fn archive_preserves_scaffold_and_user_content() {
        let dir = std::env::temp_dir().join("wm-notes-test-preserve");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.to_string_lossy().to_string();
        for (i, contents) in [
            APP_SCAFFOLD,
            "",
            "# Decision\n",
            "<!-- investigation -->\n",
            "---\nprs: [important]\n---\n",
        ]
        .iter()
        .enumerate()
        {
            let name = format!("note-{i}.md");
            ensure_note(path.clone(), name.clone(), (*contents).into(), None).unwrap();
            let archived = archive_note(path.clone(), name.clone(), "2026-09-04".into(), None)
                .unwrap()
                .unwrap();
            assert_eq!(
                fs::read_to_string(archived).unwrap(),
                archive_frontmatter(contents, "2026-09-04")
            );
            assert!(!dir.join(name).exists());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ensure_does_not_overwrite_an_existing_note() {
        let dir = std::env::temp_dir().join("wm-notes-test-ensure");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.to_string_lossy().to_string();

        let first =
            ensure_note(path.clone(), "WOR-1-x.md".into(), "original".into(), None).unwrap();
        let second = ensure_note(
            path.clone(),
            "WOR-1-x.md".into(),
            "replacement".into(),
            None,
        )
        .unwrap();

        assert_eq!(first, second);
        assert_eq!(fs::read_to_string(&first).unwrap(), "original");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_is_idempotent_and_tolerates_a_missing_note() {
        let dir = std::env::temp_dir().join("wm-notes-test-archive");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.to_string_lossy().to_string();

        assert_eq!(
            archive_note(path.clone(), "gone.md".into(), "2026-08-04".into(), None).unwrap(),
            None
        );

        ensure_note(path.clone(), "WOR-2-y.md".into(), note("active"), None).unwrap();
        let archived = archive_note(path.clone(), "WOR-2-y.md".into(), "2026-08-04".into(), None)
            .unwrap()
            .expect("archived");
        assert!(archived.contains("_archive"));
        assert!(fs::read_to_string(&archived)
            .unwrap()
            .contains("status: archived"));

        // Second call is a no-op, not an error.
        assert_eq!(
            archive_note(path.clone(), "WOR-2-y.md".into(), "2026-08-04".into(), None).unwrap(),
            None
        );
        // And an already-archived note is not recreated as active.
        let resolved =
            ensure_note(path.clone(), "WOR-2-y.md".into(), "fresh".into(), None).unwrap();
        assert!(resolved.contains("_archive"));

        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn task_folders_isolate_repeated_names_and_archive_attachments() {
        let dir = std::env::temp_dir().join("wm-notes-test-task-folders");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.to_string_lossy().to_string();
        let name = "same-branch.md".to_string();
        fs::create_dir_all(dir.join("_archive")).unwrap();
        fs::write(dir.join("_archive").join(&name), "legacy history").unwrap();
        let first = ensure_note(
            path.clone(),
            name.clone(),
            note("active"),
            Some("task-1".into()),
        )
        .unwrap();
        let second = ensure_note(
            path.clone(),
            name.clone(),
            "second task".into(),
            Some("task-2".into()),
        )
        .unwrap();
        fs::write(dir.join("task-1/attachment.txt"), "attachment").unwrap();
        let archived = archive_note(
            path.clone(),
            name.clone(),
            "2026-09-04".into(),
            Some("task-1".into()),
        )
        .unwrap()
        .unwrap();
        assert!(!std::path::Path::new(&first).exists());
        assert_eq!(fs::read_to_string(&second).unwrap(), "second task");
        assert_eq!(
            fs::read_to_string(dir.join("_archive/task-1/attachment.txt")).unwrap(),
            "attachment"
        );
        assert_eq!(
            fs::read_to_string(dir.join("_archive").join(&name)).unwrap(),
            "legacy history"
        );
        assert_eq!(
            ensure_note(
                path.clone(),
                name.clone(),
                "replacement".into(),
                Some("task-1".into())
            )
            .unwrap(),
            archived
        );
        assert!(archive_note(
            path.clone(),
            name.clone(),
            "2026-09-04".into(),
            Some("task-1".into())
        )
        .unwrap()
        .is_none());
        let recreated =
            ensure_note(path.clone(), name, "new task".into(), Some("task-3".into())).unwrap();
        assert_ne!(recreated, archived);
        assert_eq!(fs::read_to_string(recreated).unwrap(), "new task");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_invalid_task_folders() {
        for folder in [
            "",
            "..",
            "../escape",
            "/absolute",
            "a/b",
            "a\\b",
            "_archive",
        ] {
            assert!(note_dirs("/notes", Some(folder)).is_err(), "{folder}");
        }
    }

    #[test]
    fn archive_collision_preserves_both_notes() {
        let dir = std::env::temp_dir().join("wm-notes-test-collision");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.to_string_lossy().to_string();
        ensure_note(
            path.clone(),
            "note.md".into(),
            note("active"),
            Some("task-1".into()),
        )
        .unwrap();
        fs::create_dir_all(dir.join("_archive/task-1")).unwrap();
        fs::write(dir.join("_archive/task-1/note.md"), "previous archive").unwrap();
        assert!(archive_note(
            path,
            "note.md".into(),
            "2026-09-04".into(),
            Some("task-1".into())
        )
        .is_err());
        assert_eq!(
            fs::read_to_string(dir.join("task-1/note.md")).unwrap(),
            note("active")
        );
        assert_eq!(
            fs::read_to_string(dir.join("_archive/task-1/note.md")).unwrap(),
            "previous archive"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn append_adds_each_keyed_entry_once_and_keeps_the_note() {
        let dir = std::env::temp_dir().join(format!("wm-append-{}", uuid::Uuid::new_v4()));
        let notes = dir.to_string_lossy().to_string();
        fs::create_dir_all(dir.join("t1")).unwrap();
        fs::write(dir.join("t1/WOR-1.md"), "## Log\n\n- mine").unwrap();
        let append = |entry: &str, key: &str| {
            append_to_note(
                notes.clone(),
                "WOR-1.md".into(),
                Some("t1".into()),
                entry.into(),
                key.into(),
            )
        };

        assert_eq!(append("Integrated\nPR 7", "wtm:a:1"), Ok(true));
        assert_eq!(append("Integrated again", "wtm:a:1"), Ok(false));
        assert_eq!(append("Next", "wtm:a:2"), Ok(true));

        assert_eq!(
            fs::read_to_string(dir.join("t1/WOR-1.md")).unwrap(),
            "## Log\n\n- mine\n- Integrated PR 7 <!-- wtm:a:1 -->\n- Next <!-- wtm:a:2 -->\n"
        );
        fs::write(dir.join("t1/empty.md"), "").unwrap();
        let empty = append_to_note(
            notes.clone(),
            "empty.md".into(),
            Some("t1".into()),
            "x".into(),
            "k".into(),
        );
        assert_eq!(empty, Ok(true));
        assert_eq!(
            fs::read_to_string(dir.join("t1/empty.md")).unwrap(),
            "- x <!-- k -->\n"
        );
        assert!(append_to_note(
            notes.clone(),
            "gone.md".into(),
            None,
            "x".into(),
            "k".into()
        )
        .is_err());
        assert!(append_to_note(
            notes.clone(),
            "../x.md".into(),
            None,
            "x".into(),
            "k".into()
        )
        .is_err());
        assert!(append_to_note(
            notes,
            "x.md".into(),
            Some("..".into()),
            "x".into(),
            "k".into()
        )
        .is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn simultaneous_writes_to_a_note_take_turns() {
        let dir = std::env::temp_dir().join(format!("wm-note-turns-{}", uuid::Uuid::new_v4()));
        let notes = dir.to_string_lossy().to_string();
        let name = "WOR-1.md".to_string();
        let create = ensure_task_note(notes.clone(), name.clone(), "## Log\n".into(), None);
        let active = block_on(create).unwrap();
        let appends: Vec<_> = (0..20)
            .map(|i| {
                spawn(append_task_note(
                    notes.clone(),
                    name.clone(),
                    None,
                    format!("Entry {i}"),
                    format!("k{i}"),
                ))
            })
            .collect();
        for append in appends {
            assert_eq!(block_on(append).unwrap(), Ok(true));
        }
        assert_eq!(fs::read_to_string(&active).unwrap().lines().count(), 21);
        let archive = archive_task_note(notes, name, "2026-09-04".into(), None);
        assert!(block_on(archive).unwrap().is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn waiting_writes_run_in_arrival_order() {
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let order = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let write = |i: usize| {
            let order = order.clone();
            in_turn(move || {
                order.lock().unwrap().push(i);
                Ok(())
            })
        };
        block_on(async {
            let mut first = Box::pin(in_turn(move || {
                blocked.recv().map_err(|error| error.to_string())
            }));
            let mut waiting: Vec<_> = (0..5).map(|i| Box::pin(write(i))).collect();
            std::future::poll_fn(|context| {
                assert!(first.as_mut().poll(context).is_pending());
                for write in &mut waiting {
                    assert!(write.as_mut().poll(context).is_pending());
                }
                std::task::Poll::Ready(())
            })
            .await;
            assert!(order.lock().unwrap().is_empty());
            release.send(()).unwrap();
            first.await.unwrap();
            let running: Vec<_> = waiting.into_iter().rev().map(spawn).collect();
            for write in running {
                write.await.unwrap().unwrap();
            }
        });
        assert_eq!(*order.lock().unwrap(), [0, 1, 2, 3, 4]);
    }
}
