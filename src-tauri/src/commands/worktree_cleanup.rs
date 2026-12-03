//! Best-effort cleanup of the config other tools keep for removed worktrees.

use tauri::{AppHandle, Manager, Runtime};

use super::{
    chat::forget_removed_worktrees, claude_config::cleanup_claude_json, doppler::doppler_cleanup,
};

type Cleanup = fn(Vec<String>) -> Result<Vec<String>, String>;

const CLEANUPS: [(&str, Cleanup); 2] = [
    ("cleanup_claude_json", cleanup_claude_json),
    ("doppler_cleanup", doppler_cleanup),
];

/// Prune removed worktrees from Claude Code and Doppler config, and from the chat checkpoint
/// caches. Every cleanup runs even when an earlier one fails; returns the names of the ones that
/// failed so removal itself never fails.
#[tauri::command]
pub async fn cleanup_removed_worktrees<R: Runtime>(
    app: AppHandle<R>,
    paths: Vec<String>,
) -> Result<Vec<String>, String> {
    let app_data = app.path().app_data_dir().ok();
    tauri::async_runtime::spawn_blocking(move || {
        app_data
            .iter()
            .for_each(|dir| forget_removed_worktrees(dir, &paths));
        failed_cleanups(&CLEANUPS, &paths)
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))
}

fn failed_cleanups(cleanups: &[(&str, Cleanup)], paths: &[String]) -> Vec<String> {
    cleanups
        .iter()
        .filter(|(_, cleanup)| cleanup(paths.to_vec()).is_err())
        .map(|(name, _)| name.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_is_a_no_op_without_removed_worktrees() {
        use tauri::test::{mock_builder, mock_context, noop_assets};
        let app = mock_builder().build(mock_context(noop_assets())).unwrap();
        let failures = tauri::async_runtime::block_on(cleanup_removed_worktrees(
            app.handle().clone(),
            Vec::new(),
        ))
        .unwrap();
        assert!(failures.is_empty());
    }

    #[test]
    fn runs_every_cleanup_and_reports_only_failures() {
        let cleanups: [(&str, Cleanup); 3] = [
            ("failing", |_| Err("denied".into())),
            ("passing", Ok),
            ("also_failing", |_| Err("denied".into())),
        ];
        assert_eq!(
            failed_cleanups(&cleanups, &["/wt/a".into()]),
            vec!["failing", "also_failing"]
        );
    }
}
