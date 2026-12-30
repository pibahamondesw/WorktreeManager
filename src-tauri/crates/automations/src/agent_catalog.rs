//! The agents a definition may name. The app owns their adapters and hands over how to read them.

use std::sync::Arc;

use wtm_base::agents::AgentDescriptor;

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
    use wtm_base::agents::permission::PermissionMode;
    use wtm_base::agents::{AgentCapabilities, ForkMethod};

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

    const OPENCODE: AgentCapabilities = AgentCapabilities {
        archive: true,
        classifier_approval: false,
        ..CLAUDE
    };

    const GROK: AgentCapabilities = AgentCapabilities {
        compact: false,
        ..CLAUDE
    };

    pub fn missing_agents() -> Vec<AgentDescriptor> {
        [
            ("claude", "Claude Code", CLAUDE),
            ("codex", "Codex", CODEX),
            ("opencode", "OpenCode", OPENCODE),
            ("grok", "Grok Build", GROK),
        ]
        .map(|(id, label, capabilities)| AgentDescriptor {
            id,
            label,
            installed: false,
            capabilities,
        })
        .into()
    }
}
