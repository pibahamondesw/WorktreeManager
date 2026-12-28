pub mod agent_alerts;
pub mod agent_notifications;
pub mod agent_usage;
pub mod agents;
pub mod automation_chat;
pub mod automation_usage;
pub mod chat;
#[cfg(target_os = "macos")]
pub mod checkout_cache;
pub mod claude_config;
pub mod claude_usage;
pub mod code_server;
pub mod codex_usage;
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
pub mod terminal;
pub mod token_usage;
pub mod tool_updates;
pub mod vault;
pub mod vault_agents;
pub mod workspace;
pub mod worktree_cleanup;

pub mod validation;

pub use wtm_automations as automations;
pub use wtm_base::{agent_session, login_shell, process, profile_environment, redact, user_file};
