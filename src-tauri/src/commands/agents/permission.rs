//! What a session may do without asking. Interactive sessions ask the user, as the chat always
//! has; unattended ones run with explicit tool rules and resolve any request still pending after
//! a timeout with a default, so no one has to watch them. Each adapter translates the policy into
//! its agent's launch flags; the chat session only applies the timeout.

use std::time::Duration;

use serde::{Deserialize, Serialize, Serializer};

const DEFAULT_PENDING_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionMode {
    Interactive,
    Unattended,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PendingDefault {
    Allow,
    #[default]
    Deny,
}

/// How long a pending request waits for an answer before resolving with `default`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingResolution {
    pub timeout: Duration,
    pub default: PendingDefault,
}

/// Git and GitHub operations an unattended session may run, translated by each adapter into its
/// agent's own rules. Operations not granted are refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grant {
    Commit,
    Push,
    PrCreate,
    PrUpdate,
    PrComment,
    PrReply,
    PrReady,
}

impl Grant {
    pub const ALL: [Grant; 7] = [
        Grant::Commit,
        Grant::Push,
        Grant::PrCreate,
        Grant::PrUpdate,
        Grant::PrComment,
        Grant::PrReply,
        Grant::PrReady,
    ];

    /// The shell commands the grant allows, as patterns where `*` matches anything.
    pub fn commands(self) -> &'static [&'static str] {
        match self {
            Grant::Commit => &["git add *", "git commit *"],
            Grant::Push => &["git push *"],
            Grant::PrCreate => &["gh pr create *"],
            Grant::PrUpdate => &["gh pr edit *"],
            Grant::PrComment => &["gh pr comment *"],
            Grant::PrReply => &["gh api repos/*/pulls/*/comments/*/replies *"],
            Grant::PrReady => &["gh pr ready *"],
        }
    }
}

/// Commands no grant ever allows: merging, skipping hooks and force pushing (`--force`,
/// `--force-with-lease`, `--force-if-includes`, `-f` and `+refspec`), which only the engine's
/// `git.push` effect may do.
pub const ALWAYS_DENIED_COMMANDS: [&str; 7] = [
    "gh pr merge *",
    "git * --no-verify*",
    "git push *--force*",
    "git push -f*",
    "git push * -f*",
    "git push +*",
    "git push * +*",
];

/// What an unattended session does with a tool call no rule allows or denies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UnattendedMode {
    /// The agent's classifier approves what it judges safe; the rest is refused or pending.
    #[default]
    Auto,
    /// Refused.
    Strict,
}

/// What an agent without per-session tool rules does with the rules it cannot apply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UnenforcedRules {
    /// The session is refused rather than run without them.
    #[default]
    Refuse,
    /// The session runs without them; the owner accepted that the instructions alone limit it.
    Ignore,
}

/// Agent-native tool rules: `allow` runs without asking, `deny` never runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnattendedPolicy {
    pub mode: UnattendedMode,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    #[serde(rename = "pendingTimeoutSecs", serialize_with = "whole_seconds")]
    pub pending_timeout: Duration,
    pub pending_default: PendingDefault,
    pub unenforced_rules: UnenforcedRules,
    /// Set per session by the engine, never by a definition's `permission`.
    #[serde(skip)]
    pub grants: Vec<Grant>,
    /// The session cannot edit files or run mutating tools; it is granted nothing.
    #[serde(skip)]
    pub read_only: bool,
}

fn whole_seconds<S: Serializer>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_u64(duration.as_secs())
}

impl Default for UnattendedPolicy {
    fn default() -> Self {
        Self {
            mode: UnattendedMode::default(),
            allow: Vec::new(),
            deny: Vec::new(),
            pending_timeout: DEFAULT_PENDING_TIMEOUT,
            pending_default: PendingDefault::default(),
            unenforced_rules: UnenforcedRules::default(),
            grants: Vec::new(),
            read_only: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PermissionPolicy {
    #[default]
    Interactive,
    Unattended(UnattendedPolicy),
}

impl PermissionPolicy {
    pub fn mode(&self) -> PermissionMode {
        match self {
            Self::Interactive => PermissionMode::Interactive,
            Self::Unattended(_) => PermissionMode::Unattended,
        }
    }

    /// Interactive requests wait for the user however long it takes.
    pub fn pending_resolution(&self) -> Option<PendingResolution> {
        match self {
            Self::Interactive => None,
            Self::Unattended(policy) => Some(PendingResolution {
                timeout: policy.pending_timeout,
                default: policy.pending_default,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unattended_requests_default_to_deny_after_ten_minutes() {
        let policy = PermissionPolicy::Unattended(UnattendedPolicy::default());
        assert_eq!(policy.mode(), PermissionMode::Unattended);
        assert_eq!(
            policy.pending_resolution(),
            Some(PendingResolution {
                timeout: Duration::from_secs(600),
                default: PendingDefault::Deny,
            })
        );
    }

    #[test]
    fn interactive_requests_never_time_out() {
        let policy = PermissionPolicy::default();
        assert_eq!(policy.mode(), PermissionMode::Interactive);
        assert_eq!(policy.pending_resolution(), None);
    }

    #[test]
    fn pending_defaults_read_as_in_definitions() {
        let parsed: Vec<PendingDefault> = serde_json::from_str(r#"["allow", "deny"]"#).unwrap();
        assert_eq!(parsed, [PendingDefault::Allow, PendingDefault::Deny]);
        assert_eq!(
            serde_json::to_value(PermissionMode::Unattended).unwrap(),
            "unattended"
        );
        assert_eq!(
            serde_json::to_value([UnattendedMode::Auto, UnattendedMode::Strict]).unwrap(),
            serde_json::json!(["auto", "strict"])
        );
    }

    #[test]
    fn unattended_policies_serialize_their_timeout_in_seconds() {
        assert_eq!(
            serde_json::to_value(UnattendedPolicy::default()).unwrap(),
            serde_json::json!({
                "mode": "auto",
                "allow": [],
                "deny": [],
                "pendingTimeoutSecs": 600,
                "pendingDefault": "deny",
                "unenforcedRules": "refuse"
            })
        );
    }
}
