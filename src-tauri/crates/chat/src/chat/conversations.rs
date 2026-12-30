//! Which provider conversation each task agent resumes. Stored in app data, never in a worktree,
//! keyed by task and agent; the worktree path guards against a reused task id pointing elsewhere.
//! Sessions other than a task agent's primary use an `agent#session` slot as their agent.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use wtm_base::app_data::AppData;
use wtm_base::state_file::StateFile;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    pub conversation_id: String,
    pub cwd: String,
    /// The fork it comes from, until someone writes in it and the agent keeps it on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<ConversationFork>,
    /// It holds messages, so failing to resume it loses something. Agents keep nothing of a
    /// conversation nobody wrote in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub written: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationFork {
    pub source: String,
    pub item_id: String,
}

pub struct ConversationStore {
    file: StateFile<HashMap<String, Conversation>>,
}

static STORE_LOCK: Mutex<()> = Mutex::new(());

fn key(task_id: &str, agent: &str) -> String {
    format!("{task_id}:{agent}")
}

impl ConversationStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            file: StateFile::new(AppData::ChatConversations.path(dir), &STORE_LOCK),
        }
    }

    pub fn get(&self, task_id: &str, agent: &str, cwd: &str) -> Option<String> {
        self.entry(task_id, agent, cwd)
            .map(|conversation| conversation.conversation_id)
    }

    pub fn entry(&self, task_id: &str, agent: &str, cwd: &str) -> Option<Conversation> {
        self.file
            .read()
            .remove(&key(task_id, agent))
            .filter(|conversation| conversation.cwd == cwd)
    }

    pub fn remember(
        &self,
        task_id: &str,
        agent: &str,
        mut conversation: Conversation,
    ) -> Result<(), String> {
        let key = key(task_id, agent);
        self.file.update(|map| {
            if let Some(previous) = map.get(&key) {
                if previous.conversation_id == conversation.conversation_id
                    && previous.cwd == conversation.cwd
                {
                    if !conversation.written && conversation.fork.is_none() {
                        conversation.fork = previous.fork.clone();
                    }
                    conversation.written |= previous.written;
                }
            }
            map.insert(key, conversation);
            Ok(())
        })
    }

    /// The fork saved for `conversation_id` in any of the task's slots, which the agent may not
    /// have persisted yet.
    pub fn fork_of(
        &self,
        task_id: &str,
        conversation_id: &str,
        cwd: &str,
    ) -> Option<ConversationFork> {
        let prefix = format!("{task_id}:");
        self.file
            .read()
            .into_iter()
            .find(|(key, entry)| {
                key.starts_with(&prefix)
                    && entry.conversation_id == conversation_id
                    && entry.cwd == cwd
            })
            .and_then(|(_, entry)| entry.fork)
    }

    pub fn forget_task(&self, task_id: &str) -> Result<(), String> {
        let prefix = format!("{task_id}:");
        self.file.update(|map| {
            map.retain(|key, _| !key.starts_with(&prefix));
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn store(tag: &str) -> ConversationStore {
        let dir = std::env::temp_dir().join(format!("wm-chat-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ConversationStore::new(&dir)
    }

    fn conversation(id: &str, cwd: &str) -> Conversation {
        Conversation {
            conversation_id: id.into(),
            cwd: cwd.into(),
            fork: None,
            written: false,
        }
    }

    #[test]
    fn keeps_one_conversation_per_task_agent_and_checks_the_worktree() {
        let store = store("keys");
        store
            .remember("t1", "codex", conversation("c1", "/wt"))
            .unwrap();
        store
            .remember("t1", "claude", conversation("c2", "/wt"))
            .unwrap();
        store
            .remember("t2", "codex", conversation("c3", "/other"))
            .unwrap();

        assert_eq!(store.get("t1", "codex", "/wt").as_deref(), Some("c1"));
        assert_eq!(store.get("t1", "claude", "/wt").as_deref(), Some("c2"));
        assert_eq!(store.get("t1", "codex", "/moved"), None);

        store.forget_task("t1").unwrap();
        assert_eq!(store.get("t1", "codex", "/wt"), None);
        assert_eq!(store.get("t2", "codex", "/other").as_deref(), Some("c3"));
    }

    #[test]
    fn a_written_conversation_stays_written_until_another_replaces_it() {
        let store = store("written");
        let written = || store.entry("t1", "codex", "/wt").unwrap().written;
        let unwritten = conversation("c1", "/wt");
        store.remember("t1", "codex", unwritten.clone()).unwrap();
        assert!(!written());
        let sent = Conversation {
            written: true,
            ..unwritten.clone()
        };
        store.remember("t1", "codex", sent).unwrap();
        store.remember("t1", "codex", unwritten).unwrap();
        assert!(written());
        store
            .remember("t1", "codex", conversation("c2", "/wt"))
            .unwrap();
        assert!(!written());
    }

    #[test]
    fn remembering_starts_over_when_the_file_is_malformed() {
        let store = store("malformed");
        fs::create_dir_all(store.file.path().parent().unwrap()).unwrap();
        fs::write(store.file.path(), "{not json").unwrap();
        assert_eq!(store.get("t1", "codex", "/wt"), None);
        store
            .remember("t1", "codex", conversation("c1", "/wt"))
            .unwrap();
        assert_eq!(store.get("t1", "codex", "/wt").as_deref(), Some("c1"));
    }

    #[test]
    fn pending_forks_survive_reload_and_resume_without_changing_other_task_agents() {
        let store = store("pending-fork");
        store
            .remember("t1", "codex", conversation("codex-thread", "/wt"))
            .unwrap();
        let mut fork = conversation("new-session", "/wt");
        fork.fork = Some(ConversationFork {
            source: "parent-session".into(),
            item_id: "selected-user".into(),
        });
        store.remember("t1", "claude", fork.clone()).unwrap();
        let reloaded = ConversationStore::new(store.file.path().parent().unwrap());
        assert_eq!(reloaded.entry("t1", "claude", "/wt"), Some(fork.clone()));
        reloaded
            .remember("t1", "claude", conversation("new-session", "/wt"))
            .unwrap();
        assert_eq!(reloaded.entry("t1", "claude", "/wt"), Some(fork.clone()));
        let sent = Conversation {
            written: true,
            ..conversation("new-session", "/wt")
        };
        reloaded.remember("t1", "claude", sent.clone()).unwrap();
        assert_eq!(reloaded.entry("t1", "claude", "/wt"), Some(sent));
        assert_eq!(
            reloaded.get("t1", "codex", "/wt").as_deref(),
            Some("codex-thread")
        );
        reloaded
            .remember("t1", "claude", conversation("another-session", "/wt"))
            .unwrap();
        assert_eq!(reloaded.entry("t1", "claude", "/wt").unwrap().fork, None);
    }

    #[test]
    fn legacy_mappings_without_fork_metadata_remain_readable() {
        let store = store("legacy-mapping");
        fs::create_dir_all(store.file.path().parent().unwrap()).unwrap();
        fs::write(
            store.file.path(),
            r#"{"t1:claude":{"conversationId":"legacy","cwd":"/wt"}}"#,
        )
        .unwrap();
        assert_eq!(
            store.entry("t1", "claude", "/wt"),
            Some(conversation("legacy", "/wt"))
        );
    }

    #[test]
    fn session_slots_coexist_with_the_legacy_primary_key() {
        let store = store("session-slots");
        fs::create_dir_all(store.file.path().parent().unwrap()).unwrap();
        fs::write(
            store.file.path(),
            r#"{"t1:codex":{"conversationId":"pane","cwd":"/wt"}}"#,
        )
        .unwrap();
        store
            .remember("t1", "codex#run", conversation("automation", "/wt"))
            .unwrap();
        assert_eq!(store.get("t1", "codex", "/wt").as_deref(), Some("pane"));
        assert_eq!(
            store.get("t1", "codex#run", "/wt").as_deref(),
            Some("automation")
        );
        let saved: HashMap<String, Conversation> =
            serde_json::from_str(&fs::read_to_string(store.file.path()).unwrap()).unwrap();
        assert_eq!(saved.len(), 2);

        store.forget_task("t1").unwrap();
        assert_eq!(store.get("t1", "codex", "/wt"), None);
        assert_eq!(store.get("t1", "codex#run", "/wt"), None);
    }

    #[test]
    fn concurrent_store_instances_preserve_both_agent_mappings() {
        let store = store("parallel-mappings");
        std::thread::scope(|scope| {
            for agent in ["claude", "codex"] {
                let dir = store.file.path().parent().unwrap();
                scope.spawn(move || {
                    let writer = ConversationStore::new(dir);
                    for i in 0..20 {
                        writer
                            .remember("task", agent, conversation(&format!("{agent}-{i}"), "/wt"))
                            .unwrap();
                    }
                });
            }
        });
        assert_eq!(
            store.get("task", "claude", "/wt").as_deref(),
            Some("claude-19")
        );
        assert_eq!(
            store.get("task", "codex", "/wt").as_deref(),
            Some("codex-19")
        );
    }
}
