//! What agents tell the app's alert hooks: where each one keeps them and the variables they read.

use std::path::PathBuf;

/// Set on every embedded agent process so its hooks report the task and surface directly.
pub const TASK_ENV: &str = "WTM_TASK_ID";
pub const SURFACE_ENV: &str = "WTM_SURFACE";
/// Set on the owner's chat sessions, so `wtm task chat --subagent` names the chat launching it.
pub const CHAT_AGENT_ENV: &str = "WTM_CHAT_AGENT";
pub const CHAT_TAB_ENV: &str = "WTM_CHAT_TAB";

pub struct HookSpec {
    pub event: &'static str,
    pub matcher: Option<&'static str>,
    pub state: &'static str,
}

/// Where and how one agent's alert hooks are installed.
pub struct AlertHooks {
    pub agent: &'static str,
    pub config: PathBuf,
    pub specs: &'static [HookSpec],
    /// Run the handlers asynchronously so they never delay the agent.
    pub async_handlers: bool,
}
