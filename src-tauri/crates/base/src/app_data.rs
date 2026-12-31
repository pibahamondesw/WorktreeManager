//! What the app keeps in its data folder. Every file or folder in it is an entry here, so deleting
//! a task has to say what happens to each one.

use std::path::{Path, PathBuf};

macro_rules! entries {
    ($($entry:ident => $name:literal,)+) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum AppData {
            $($entry,)+
        }

        impl AppData {
            pub const ALL: &'static [Self] = &[$(Self::$entry,)+];

            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$entry => $name,)+
                }
            }
        }
    };
}

entries! {
    AgentSessions => "agent-sessions",
    Automations => "automations",
    ChatCheckpoints => "chat-checkpoints",
    ChatConversations => "chat-conversations.json",
    ChatHandoffs => "chat-handoffs.json",
    ChatImages => "chat-images",
    ChatInterrupted => "chat-interrupted.json",
    ChatPastes => "chat-pastes",
    ChatPreferences => "chat-preferences.json",
    ChatQuestions => "chat-questions.json",
    ChatResume => "chat-resume.json",
    ChatSubagents => "chat-subagents.json",
    ChatTabs => "chat-tabs.json",
    Editor => "editor",
    LeftoversRemoved => "leftovers-removed",
    Preferences => "store.json",
    Shims => "shims",
    TokenUsage => "token-usage",
}

impl AppData {
    pub fn path(self, folder: &Path) -> PathBuf {
        folder.join(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_has_its_own_path() {
        let root = Path::new("/data");
        let mut paths: Vec<_> = AppData::ALL.iter().map(|entry| entry.path(root)).collect();
        assert!(paths.contains(&root.join("chat-tabs.json")));
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), AppData::ALL.len());
    }
}
