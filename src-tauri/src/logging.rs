//! The app's log: rotating files in the system's log folder, without credentials.

use log::LevelFilter;
use tauri::{AppHandle, Runtime};
use tauri_plugin_log::{Builder, RotationStrategy, Target, TargetKind};

use crate::commands::redact::redact;

/// With the file being written, the archived ones take up to 10 MB.
const MAX_FILE_BYTES: u128 = 2_000_000;
const ARCHIVED_FILES: usize = 4;

/// Logs to `files`. An app that cannot write its log opens without one.
pub fn start<R: Runtime>(app: &AppHandle<R>, files: TargetKind) {
    if let Err(error) = app.plugin(builder(files).build()) {
        eprintln!("WorktreeManager: logging is off for this session: {error}");
    }
}

fn builder(files: TargetKind) -> Builder {
    let mut targets = vec![redacted(files)];
    if cfg!(debug_assertions) {
        targets.push(redacted(TargetKind::Stdout));
    }
    Builder::default()
        .level(LevelFilter::Info)
        .max_file_size(MAX_FILE_BYTES)
        .rotation_strategy(RotationStrategy::KeepSome(ARCHIVED_FILES))
        .targets(targets)
}

fn redacted(kind: TargetKind) -> Target {
    Target::new(kind).format(|out, message, _| {
        let line = redact(&message.to_string());
        out.finish(format_args!("{line}"));
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};
    use tauri::test::{mock_app, MockRuntime};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("wtm-logging-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn folder(path: &Path) -> TargetKind {
        TargetKind::Folder {
            path: path.to_path_buf(),
            file_name: Some("app".into()),
        }
    }

    fn logger(app: &tauri::App<MockRuntime>, dir: &Path) -> Box<dyn log::Log> {
        let mut builder = builder(folder(dir));
        builder = builder.targets([redacted(folder(dir))]);
        builder.split(app.handle()).unwrap().2
    }

    fn warn(logger: &dyn log::Log, message: &str) {
        logger.log(
            &log::Record::builder()
                .level(log::Level::Warn)
                .target("app_lib")
                .args(format_args!("{message}"))
                .build(),
        );
    }

    fn sizes(dir: &Path) -> Vec<u64> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().metadata().unwrap().len())
            .collect()
    }

    #[test]
    fn lines_are_written_without_credentials() {
        let dir = TempDir::new();
        let app = mock_app();
        warn(
            &*logger(&app, &dir.0),
            "Polling failed: token ghp_secret123",
        );

        let written = fs::read_to_string(dir.0.join("app.log")).unwrap();
        assert!(
            written.ends_with("[app_lib][WARN] Polling failed: token <redacted>\n"),
            "{written}"
        );
    }

    #[test]
    fn a_full_file_rotates_and_the_oldest_are_removed() {
        let dir = TempDir::new();
        let app = mock_app();
        for day in 1..=6 {
            let archived = dir.0.join(format!("app_2026-01-0{day}_00-00-00.log"));
            fs::write(archived, "old").unwrap();
        }
        fs::write(dir.0.join("app.log"), vec![b'x'; MAX_FILE_BYTES as usize]).unwrap();

        warn(&*logger(&app, &dir.0), "after rotating");

        let written = fs::read_to_string(dir.0.join("app.log")).unwrap();
        assert!(written.ends_with("after rotating\n"), "{}", written.len());
        assert_eq!(sizes(&dir.0).len(), ARCHIVED_FILES + 1);
        assert!(!dir.0.join("app_2026-01-03_00-00-00.log").exists());
        assert!(dir.0.join("app_2026-01-04_00-00-00.log").exists());
        assert!(sizes(&dir.0).contains(&(MAX_FILE_BYTES as u64)));
    }

    #[test]
    fn an_unwritable_log_folder_does_not_stop_the_app() {
        let dir = TempDir::new();
        let file = dir.0.join("not-a-folder");
        fs::write(&file, "").unwrap();
        start(mock_app().handle(), folder(&file.join("logs")));
        assert_eq!(fs::read_to_string(&file).unwrap(), "");
    }
}
