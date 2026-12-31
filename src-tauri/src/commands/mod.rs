pub mod agent_alerts;
pub mod agent_notifications;
pub mod automation_chat;
pub mod automation_usage;
#[cfg(target_os = "macos")]
pub mod checkout_cache;
pub mod claude_config;
pub mod code_server;
pub mod detected_setup;
pub mod doctor;
pub mod doppler;
pub mod editor;
pub mod embedded;
pub mod export;
pub mod git;
#[cfg(target_os = "macos")]
mod git_index;
pub mod git_watch;
pub mod github;
pub mod keychain;
pub mod notes;
pub mod resources;
pub mod scripts;
pub mod shell_env;
pub mod task_data;
pub mod terminal;
pub mod tool_updates;
pub mod vault;
pub mod vault_agents;
pub mod workspace;
pub mod worktree_cleanup;

pub mod validation;

pub use wtm_automations as automations;
pub use wtm_base::{agent_session, login_shell, process, profile_environment, redact, user_file};
pub use wtm_chat::{agent_usage, agents, chat, token_usage};

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    /// They only touch memory, a terminal or a native API that needs the main thread.
    const MAIN_THREAD_COMMANDS: [&str; 22] = [
        "agent_attention",
        "agent_badge",
        "agent_dismiss_notifications",
        "agent_open_notification_settings",
        "cli_bridge_complete",
        "cli_bridge_progress",
        "cli_bridge_register",
        "cli_bridge_unregister",
        "git_status_watch",
        "script_cancel",
        "set_shortcut_capture",
        "set_shortcut_context",
        "set_shortcut_menu",
        "set_surface_turn_in_progress",
        "slack_events_off",
        "terminal_attach",
        "terminal_detach",
        "terminal_list",
        "terminal_resize",
        "terminal_write",
        "vscode_list",
        "vscode_set_theme",
    ];

    pub(super) fn sources(directory: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(directory)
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

    pub(super) fn without_inline_tests(source: &str) -> &str {
        source.split("#[cfg(test)]\nmod tests {").next().unwrap()
    }

    fn main_thread_commands(source: &str) -> Vec<String> {
        without_inline_tests(source)
            .split("#[tauri::command")
            .skip(1)
            .filter_map(|command| {
                let (attribute, item) = command.split_once(']')?;
                let (before, signature) = item.split_once("fn ")?;
                let off_main_thread = attribute.contains("async") || before.ends_with("async ");
                let name = signature.split(['(', '<']).next()?;
                (!off_main_thread).then(|| name.to_string())
            })
            .collect()
    }

    #[test]
    fn commands_leave_the_main_thread_unless_listed() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let found: BTreeSet<_> = [root.join("src"), root.join("crates")]
            .iter()
            .flat_map(|directory| sources(directory))
            .flat_map(|path| main_thread_commands(&std::fs::read_to_string(path).unwrap()))
            .collect();
        assert_eq!(
            found,
            MAIN_THREAD_COMMANDS.map(String::from).into(),
            "A command on the main thread freezes the window while it runs: use `async fn` or \
             `#[tauri::command(async)]`, and list here only those that never wait on disk, \
             network or processes"
        );
    }

    #[test]
    fn recognizes_commands_on_the_main_thread() {
        for source in [
            "#[tauri::command]\npub fn read(path: String) {}",
            "#[tauri::command(rename_all = \"snake_case\")]\npub fn read<R: Runtime>() {}",
            "#[tauri::command]\n#[allow(dead_code)]\nfn read() {}",
            "#[cfg(test)]\nmod tests;\n#[tauri::command]\nfn read() {}",
        ] {
            assert_eq!(main_thread_commands(source), ["read"], "{source}");
        }
        for source in [
            "#[tauri::command]\npub async fn read() {}",
            "#[tauri::command(async)]\npub fn read() {}",
            "fn read() {}",
            "#[cfg(test)]\nmod tests {\n#[tauri::command]\nfn read() {}\n}",
        ] {
            assert!(main_thread_commands(source).is_empty(), "{source}");
        }
    }
}
