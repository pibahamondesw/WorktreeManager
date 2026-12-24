//! The agents a definition may name. The app owns their adapters and hands over how to read them.

use std::sync::Arc;

use crate::commands::agents::AgentDescriptor;

type ReadAgents = dyn Fn() -> Vec<AgentDescriptor> + Send + Sync;

#[derive(Clone)]
pub struct AgentCatalog(Arc<ReadAgents>);

impl AgentCatalog {
    pub fn new(read: impl Fn() -> Vec<AgentDescriptor> + Send + Sync + 'static) -> Self {
        Self(Arc::new(read))
    }

    /// Blocking: probes which agents are installed.
    pub fn read(&self) -> Vec<AgentDescriptor> {
        (self.0)()
    }
}

#[cfg(test)]
pub mod fixtures {
    use super::*;
    use crate::commands::agents::permission::PermissionMode;
    use crate::commands::agents::{AgentCapabilities, ForkMethod};

    const CLAUDE: AgentCapabilities = AgentCapabilities {
        fork: Some(ForkMethod::Relaunch),
        review: false,
        rename: true,
        archive: false,
        models: true,
        effort: true,
        permission_modes: &[PermissionMode::Interactive, PermissionMode::Unattended],
        interrupt: true,
        steer: true,
        compact: true,
        images: true,
        headless: true,
        tool_rules: true,
        classifier_approval: true,
        read_only: true,
        structured_output: true,
    };

    const CODEX: AgentCapabilities = AgentCapabilities {
        fork: Some(ForkMethod::InSession),
        review: true,
        archive: true,
        tool_rules: false,
        classifier_approval: false,
        ..CLAUDE
    };

    pub fn missing_agents() -> Vec<AgentDescriptor> {
        [("claude", "Claude Code", CLAUDE), ("codex", "Codex", CODEX)]
            .map(|(id, label, capabilities)| AgentDescriptor {
                id,
                label,
                installed: false,
                capabilities,
            })
            .into()
    }
}
