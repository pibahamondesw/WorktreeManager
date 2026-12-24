//! What the app tells about an agent without knowing its adapter: what it supports and what its
//! sessions may do.

pub mod permission;

use serde::Serialize;

use permission::PermissionMode;

/// How a conversation is rewound to an earlier message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ForkMethod {
    /// The running session forks over its own protocol; nothing is relaunched.
    InSession,
    /// A new process launched through `fork_launch` replaces the session.
    Relaunch,
}

/// What an agent supports, declared by its adapter so callers need not know which agent it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    /// `None` when conversations cannot be rewound.
    pub fork: Option<ForkMethod>,
    pub review: bool,
    pub rename: bool,
    pub archive: bool,
    pub models: bool,
    pub effort: bool,
    /// The permission policies a session of this agent can run under.
    pub permission_modes: &'static [PermissionMode],
    pub interrupt: bool,
    /// A message sent during a turn steers it instead of waiting in a queue.
    pub steer: bool,
    pub compact: bool,
    pub images: bool,
    /// Chat runs without a terminal, over the agent's stdio protocol.
    pub headless: bool,
    /// Unattended sessions enforce per-session allow and deny tool rules.
    pub tool_rules: bool,
    /// Unattended sessions can let the agent's classifier approve calls no tool rule covers.
    pub classifier_approval: bool,
    /// Unattended sessions can run unable to edit files or run mutating tools.
    pub read_only: bool,
    /// A session can be held to a JSON schema; its final reply is then the JSON it produced.
    pub structured_output: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDescriptor {
    pub id: &'static str,
    pub label: &'static str,
    pub installed: bool,
    pub capabilities: AgentCapabilities,
}
