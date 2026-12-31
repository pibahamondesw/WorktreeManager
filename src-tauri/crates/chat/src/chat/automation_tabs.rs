//! The chat tab an item's shared automation conversation is kept in, so the task shows it after
//! its session ends, the run finishes or the app restarts: the tab that already keeps the
//! conversation, else the main tab while it has no conversation with messages, else a tab an
//! ended item of the same automation left and the owner never wrote in, else a new tab. An
//! owner's chat waiting for input in the tab gives way, since the conversation goes on there or
//! the owner has nothing in it.
//! The tab's open lock is held while the session starts, so a pane or a hand-over opening the
//! same tab finds it taken.
use tauri::{AppHandle, Runtime};

use super::conversations::ConversationStore;
use super::headless::HeadlessRequest;
use super::tabs::{self, announce, tab_store, ChatTab, MAIN_TAB};
use super::{conversation_store, primary_folder, ChatRegistry, ChatSession, ChatStatus};
use crate::agents::permission::PermissionPolicy;
use crate::agents::Agents;
use wtm_base::agent_session::AutomationItem;

/// An open session with no turn in progress and nothing to answer: stopping it loses nothing.
fn waiting_for_input(session: &ChatSession) -> bool {
    let shared = session.shared.lock().unwrap();
    let snapshot = &shared.snapshot;
    (snapshot.status.is_idle() || snapshot.status == ChatStatus::Starting)
        && snapshot.pending.is_empty()
        && !snapshot.background_agents
}

/// An open session nobody has written to yet, whose conversation has nothing to keep.
fn unused(session: &ChatSession) -> bool {
    waiting_for_input(session) && session.shared.lock().unwrap().snapshot.items.is_empty()
}

/// The automation item whose shared conversation the session carries, and whether an item a tab
/// was left by has ended.
pub struct ItemTab<'a> {
    pub item: &'a AutomationItem,
    pub ended: &'a dyn Fn(&AutomationItem) -> bool,
}

impl ItemTab<'_> {
    /// An ended item of the same automation left the tab running the agent, and the owner never
    /// wrote in it.
    fn may_take(&self, tab: &ChatTab, agent: &str) -> bool {
        tab.id != MAIN_TAB
            && tab.agent == agent
            && tab
                .automation_item
                .as_ref()
                .is_some_and(|left| left.automation == self.item.automation && (self.ended)(left))
    }
}

impl ChatRegistry {
    /// Starts an automation session whose conversation the task keeps in one of its chat tabs.
    pub fn start_in_task_tab<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        task_id: &str,
        agent: &str,
        request: HeadlessRequest,
        policy: PermissionPolicy,
        item_tab: ItemTab,
    ) -> Result<String, String> {
        let store = tab_store(app)?;
        let open = store.list(task_id, Some(agent))?;
        let conversations = conversation_store(app)?;
        let cwd = primary_folder(&request.folders)?;
        let keeping = request.resume.as_deref().and_then(|conversation| {
            open.iter().find(|tab| {
                let slot = tabs::slot(agent, Some(&tab.id));
                tab.agent == agent
                    && conversations.get(task_id, &slot, &cwd).as_deref() == Some(conversation)
            })
        });
        if let Some(tab) = keeping {
            let slot = tabs::slot(agent, Some(&tab.id));
            let lock = self.open_lock(&(task_id.to_string(), slot.clone()));
            let _opening = lock.blocking_lock();
            let free = !self.sessions.lock().unwrap().driven(task_id, &slot)
                && self.stop_owner_chat(task_id, &slot, waiting_for_input);
            let kept = free.then(|| tab.id.clone());
            return self.start_automation(app, task_id, agent, kept, request, policy);
        }
        let main_lock = self.open_lock(&(task_id.to_string(), tabs::slot(agent, None)));
        let main_opening = main_lock.blocking_lock();
        if self.main_tab_free(app, &open, &conversations, task_id, agent, &cwd)
            && self.stop_owner_chat(task_id, agent, unused)
        {
            let main = Some(MAIN_TAB.to_string());
            return self.start_automation(app, task_id, agent, main, request, policy);
        }
        drop(main_opening);
        for tab in open.iter().filter(|tab| item_tab.may_take(tab, agent)) {
            let slot = tabs::slot(agent, Some(&tab.id));
            let lock = self.open_lock(&(task_id.to_string(), slot.clone()));
            let _opening = lock.blocking_lock();
            let still_left = store
                .list(task_id, None)?
                .iter()
                .any(|current| current == tab);
            if !still_left
                || self.sessions.lock().unwrap().driven(task_id, &slot)
                || !self.stop_owner_chat(task_id, &slot, waiting_for_input)
            {
                continue;
            }
            let taken = Some(tab.id.clone());
            let started = self.start_automation(app, task_id, agent, taken, request, policy);
            if let (Ok(_), Some(left)) = (&started, &tab.automation_item) {
                let _ = store.hand_to_next_item(task_id, &tab.id, left, item_tab.item);
            }
            return started;
        }
        let tab = store.open_for_automation(task_id, agent, item_tab.item)?;
        announce(app, task_id);
        let lock = self.open_lock(&(task_id.to_string(), tabs::slot(agent, Some(&tab.id))));
        let _opening = lock.blocking_lock();
        let started =
            self.start_automation(app, task_id, agent, Some(tab.id.clone()), request, policy);
        if started.is_err() {
            let _ = store.close(task_id, agent, &tab.id);
            announce(app, task_id);
        }
        started
    }

    /// A live chat, the owner's or an automation's, runs in the slot.
    pub(super) fn slot_in_use(&self, task_id: &str, slot: &str) -> bool {
        let sessions = self.sessions.lock().unwrap();
        let owned = sessions
            .primary(task_id, slot)
            .is_some_and(|(_, session)| session.status().is_open());
        owned || sessions.driven(task_id, slot)
    }

    /// The main tab runs the agent, no automation keeps its conversation there, and neither its
    /// live chat nor its remembered conversation has messages.
    fn main_tab_free<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        open: &[ChatTab],
        conversations: &ConversationStore,
        task_id: &str,
        agent: &str,
        cwd: &str,
    ) -> bool {
        let runs_agent = open
            .iter()
            .any(|tab| tab.id == MAIN_TAB && tab.agent == agent);
        if !runs_agent || self.sessions.lock().unwrap().driven(task_id, agent) {
            return false;
        }
        !self.has_messages(app, conversations, task_id, agent, agent, cwd)
    }

    /// The slot's live chat or its remembered conversation has messages. A history that cannot be
    /// read counts as having them.
    pub(super) fn has_messages<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        conversations: &ConversationStore,
        task_id: &str,
        agent: &str,
        slot: &str,
        cwd: &str,
    ) -> bool {
        let live_conversation = match self.primary_session(task_id, slot) {
            Some(session) if session.status().is_open() && !unused(&session) => return true,
            Some(session) if session.status().is_open() => session.conversation(),
            _ => None,
        };
        let Some(remembered) = conversations.entry(task_id, slot, cwd) else {
            return false;
        };
        if live_conversation.as_ref() == Some(&remembered.conversation_id) {
            return false;
        }
        if remembered.written {
            return true;
        }
        !Agents::of(app)
            .get(agent)
            .and_then(|adapter| {
                adapter.history(cwd, &remembered.conversation_id, remembered.fork.as_ref())
            })
            .is_ok_and(|items| items.is_empty())
    }

    /// Stops the owner's live chat in the slot when it is `stoppable`; `false` when it is not.
    fn stop_owner_chat(
        &self,
        task_id: &str,
        slot: &str,
        stoppable: fn(&ChatSession) -> bool,
    ) -> bool {
        let stopped = match self.primary_session(task_id, slot) {
            Some(session) if session.status().is_open() && !stoppable(&session) => return false,
            Some(session) if session.status().is_open() => {
                let mut sessions = self.sessions.lock().unwrap();
                let still_primary = sessions.primary(task_id, slot).is_some_and(|(_, primary)| {
                    std::sync::Arc::ptr_eq(&primary.shared, &session.shared)
                });
                still_primary
                    .then(|| sessions.remove_primary(task_id, slot))
                    .flatten()
            }
            _ => None,
        };
        if let Some(session) = stopped {
            session.stop();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use wtm_base::test_support::write_executable;

    use tauri::ipc::Channel;
    use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
    use tauri::Manager;

    use super::super::conversations::Conversation;
    use super::super::hand_over::{chat_hand_over, HandOver};
    use super::super::history::chat_user_messages;
    use super::super::resume::{resume_due, ResumeStore, ScheduledResume};
    use super::super::tabs::chat_tab_has_messages;
    use super::super::test_support::{insert_live_session, insert_live_tab_session, set_turn};
    use super::super::{
        chat_open, chat_session_archive, chat_session_rename, OpenMode, AUTOMATION_DRIVES_TAB,
    };
    use super::*;
    use crate::agents::claude::Claude;
    use wtm_base::login_shell::remember_availability;

    const SILENT_CLAUDE: &str = "#!/bin/sh\nwhile IFS= read -r line; do :; done\n";

    struct Fixture {
        dir: PathBuf,
        app: tauri::App<MockRuntime>,
    }

    impl Fixture {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("wm-automation-tabs-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(dir.join("worktree")).unwrap();
            let dir = fs::canonicalize(&dir).unwrap();
            let program = dir.join("claude");
            write_executable(&program, SILENT_CLAUDE);
            let program = program.to_string_lossy().into_owned();
            remember_availability(&program, true);
            let agents =
                Agents::with_adapters(vec![Arc::new(Claude::new(program, Some(dir.clone())))]);
            let mut context = mock_context(noop_assets());
            context.config_mut().identifier = dir.join("data").to_string_lossy().into_owned();
            let app = mock_builder()
                .manage(agents)
                .manage(ChatRegistry::default())
                .build(context)
                .unwrap();
            Self { dir, app }
        }

        fn cwd(&self) -> String {
            self.dir.join("worktree").to_string_lossy().into_owned()
        }

        fn registry(&self) -> &ChatRegistry {
            self.app.state::<ChatRegistry>().inner()
        }

        fn start(&self, agent: &str, resume: Option<&str>) -> Result<String, String> {
            self.start_item(agent, resume, &item("nightly", "i1"), false)
        }

        fn start_item(
            &self,
            agent: &str,
            resume: Option<&str>,
            item: &AutomationItem,
            ended: bool,
        ) -> Result<String, String> {
            let request = HeadlessRequest {
                folders: vec![self.cwd()],
                resume: resume.map(String::from),
                fork: None,
                output_schema: None,
                env: Vec::new(),
                name: None,
                selection: Default::default(),
            };
            self.registry().start_in_task_tab(
                self.app.handle(),
                "task",
                agent,
                request,
                PermissionPolicy::Interactive,
                ItemTab {
                    item,
                    ended: &|_| ended,
                },
            )
        }

        fn tab_of(&self, session_id: &str) -> Option<String> {
            let sessions = self.registry().sessions.lock().unwrap();
            sessions.0[session_id].owner.tab.clone()
        }

        fn tabs(&self) -> Vec<ChatTab> {
            tab_store(self.app.handle())
                .unwrap()
                .list("task", None)
                .unwrap()
        }

        fn remembered(&self, slot: &str) -> Option<String> {
            conversation_store(self.app.handle())
                .unwrap()
                .get("task", slot, &self.cwd())
        }

        fn remember(&self, slot: &str, conversation: &str) {
            self.remember_as(slot, conversation, false);
        }

        fn remember_as(&self, slot: &str, conversation: &str, written: bool) {
            let conversation = Conversation {
                conversation_id: conversation.into(),
                cwd: self.cwd(),
                fork: None,
                written,
            };
            conversation_store(self.app.handle())
                .unwrap()
                .remember("task", slot, conversation)
                .unwrap();
        }

        fn write_transcript(&self, conversation: &str, text: &str) {
            let encoded: String = self
                .cwd()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect();
            let dir = self.dir.join(".claude/projects").join(encoded);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(format!("{conversation}.jsonl")), text).unwrap();
        }
    }

    fn item(automation: &str, item: &str) -> AutomationItem {
        AutomationItem {
            automation: automation.into(),
            run_id: format!("run-{item}"),
            item: item.into(),
        }
    }

    /// The main tab keeps the owner's conversation, so an item's conversation goes to another tab.
    fn with_the_main_tab_owned() -> Fixture {
        let fixture = Fixture::new();
        fixture.remember("claude", "owned");
        fixture.write_transcript("owned", r#"{"type":"user","message":{"content":"Hello"}}"#);
        fixture
    }

    /// Runs a first item of the automation to its end and returns the tab it left.
    fn left_by_a_first_item(fixture: &Fixture) -> String {
        let first = fixture
            .start_item("claude", None, &item("nightly", "i1"), false)
            .unwrap();
        let tab = fixture.tab_of(&first).unwrap();
        fixture.registry().close(&first);
        tab
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let registry = self.registry();
            let ids: Vec<String> = registry
                .sessions
                .lock()
                .unwrap()
                .0
                .keys()
                .cloned()
                .collect();
            ids.iter().for_each(|id| registry.close(id));
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_new_conversation_is_kept_in_the_unused_main_tab() {
        let fixture = Fixture::new();
        let session_id = fixture.start("claude", None).unwrap();
        let conversation = fixture.registry().conversation(&session_id);

        assert_eq!(fixture.tab_of(&session_id).as_deref(), Some(MAIN_TAB));
        assert!(conversation.is_some());
        assert_eq!(fixture.remembered("claude"), conversation);
        assert_eq!(fixture.tabs().len(), 1);
        assert!(fixture.registry().slot_in_use("task", "claude"));
    }

    #[test]
    fn a_main_tab_whose_conversation_has_no_messages_counts_as_unused() {
        let fixture = Fixture::new();
        fixture.remember("claude", "empty");
        let session_id = fixture.start("claude", None).unwrap();

        assert_eq!(fixture.tab_of(&session_id).as_deref(), Some(MAIN_TAB));
    }

    #[test]
    fn a_main_tab_keeps_a_conversation_with_messages_whose_transcript_is_missing() {
        let fixture = Fixture::new();
        fixture.remember_as("claude", "missing", true);
        let session_id = fixture.start("claude", None).unwrap();

        assert_ne!(fixture.tab_of(&session_id).as_deref(), Some(MAIN_TAB));
        assert_eq!(fixture.remembered("claude").as_deref(), Some("missing"));
    }

    #[test]
    fn a_main_tab_with_messages_sends_the_conversation_to_a_new_tab() {
        let fixture = Fixture::new();
        fixture.remember("claude", "owned");
        fixture.write_transcript("owned", r#"{"type":"user","message":{"content":"Hello"}}"#);
        let session_id = fixture.start("claude", None).unwrap();

        let tabs = fixture.tabs();
        assert_eq!(tabs.len(), 2);
        assert_eq!(fixture.tab_of(&session_id), Some(tabs[1].id.clone()));
        assert_eq!(fixture.remembered("claude").as_deref(), Some("owned"));
        assert_eq!(
            fixture.remembered(&tabs::slot("claude", Some(&tabs[1].id))),
            fixture.registry().conversation(&session_id)
        );
    }

    #[test]
    fn an_unused_live_main_chat_gives_way_to_the_automation() {
        let fixture = Fixture::new();
        insert_live_session(fixture.registry(), "task", "claude", Some("empty"));
        fixture.remember("claude", "empty");
        let session_id = fixture.start("claude", None).unwrap();

        assert_eq!(fixture.tab_of(&session_id).as_deref(), Some(MAIN_TAB));
        let sessions = fixture.registry().sessions.lock().unwrap();
        assert!(sessions.primary("task", "claude").is_none());
    }

    #[test]
    fn a_main_chat_in_use_keeps_its_tab() {
        let fixture = Fixture::new();
        insert_live_session(fixture.registry(), "task", "claude", None);
        set_turn(fixture.registry(), "task", "claude", true);
        let session_id = fixture.start("claude", None).unwrap();

        assert_ne!(fixture.tab_of(&session_id).as_deref(), Some(MAIN_TAB));
        let sessions = fixture.registry().sessions.lock().unwrap();
        assert!(sessions.primary("task", "claude").is_some());
    }

    #[test]
    fn a_main_chat_written_to_after_the_check_is_not_stopped() {
        let fixture = Fixture::new();
        insert_live_session(fixture.registry(), "task", "claude", None);
        set_turn(fixture.registry(), "task", "claude", true);

        assert!(!fixture.registry().stop_owner_chat("task", "claude", unused));
        assert!(fixture.registry().stop_owner_chat("task", "codex", unused));
    }

    #[test]
    fn an_automation_in_the_main_tab_keeps_it_taken() {
        let fixture = Fixture::new();
        let first = fixture.start("claude", None).unwrap();
        let second = fixture.start("claude", None).unwrap();

        assert_eq!(fixture.tab_of(&first).as_deref(), Some(MAIN_TAB));
        assert_eq!(fixture.tab_of(&second), Some(fixture.tabs()[1].id.clone()));
    }

    #[test]
    fn a_resumed_conversation_continues_in_the_tab_keeping_it() {
        let fixture = Fixture::new();
        fixture.remember("claude", "owned");
        fixture.write_transcript("owned", r#"{"type":"user","message":{"content":"Hello"}}"#);
        let first = fixture.start("claude", None).unwrap();
        let tab = fixture.tab_of(&first).unwrap();
        let conversation = fixture.registry().conversation(&first).unwrap();
        fixture.write_transcript(&conversation, "");

        let busy = fixture.start("claude", Some(&conversation)).unwrap();
        assert_eq!(fixture.tab_of(&busy), None);
        fixture.registry().close(&busy);
        fixture.registry().close(&first);
        let resumed = fixture.start("claude", Some(&conversation)).unwrap();

        assert_eq!(fixture.tab_of(&resumed), Some(tab));
        assert_eq!(fixture.tabs().len(), 2);
    }

    fn resume_beside_an_owner_chat(fixture: &Fixture, in_turn: bool) -> Option<String> {
        let first = fixture.start("claude", None).unwrap();
        let conversation = fixture.registry().conversation(&first).unwrap();
        fixture.write_transcript(&conversation, "");
        fixture.registry().close(&first);
        insert_live_session(fixture.registry(), "task", "claude", Some(&conversation));
        set_turn(fixture.registry(), "task", "claude", in_turn);
        let resumed = fixture.start("claude", Some(&conversation)).unwrap();
        fixture.tab_of(&resumed)
    }

    #[test]
    fn an_owner_chat_waiting_for_input_gives_the_resumed_conversation_its_tab_back() {
        let fixture = Fixture::new();

        assert_eq!(
            resume_beside_an_owner_chat(&fixture, false).as_deref(),
            Some(MAIN_TAB)
        );
        let sessions = fixture.registry().sessions.lock().unwrap();
        assert!(sessions.primary("task", "claude").is_none());
    }

    #[test]
    fn an_owner_chat_in_a_turn_keeps_its_tab_and_the_resumed_conversation_runs_apart() {
        let fixture = Fixture::new();

        assert_eq!(resume_beside_an_owner_chat(&fixture, true), None);
        let sessions = fixture.registry().sessions.lock().unwrap();
        assert!(sessions.primary("task", "claude").is_some());
    }

    #[test]
    fn a_later_item_takes_over_the_tab_an_ended_item_of_its_automation_left() {
        let fixture = with_the_main_tab_owned();
        let tab = left_by_a_first_item(&fixture);
        let later = item("nightly", "i2");
        let session_id = fixture.start_item("claude", None, &later, true).unwrap();

        assert_eq!(fixture.tab_of(&session_id), Some(tab));
        let tabs = fixture.tabs();
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[1].automation_item, Some(later));
        assert_eq!(
            fixture.remembered(&tabs::slot("claude", Some(&tabs[1].id))),
            fixture.registry().conversation(&session_id)
        );
    }

    #[test]
    fn an_owner_chat_waiting_in_the_left_tab_gives_way() {
        let fixture = with_the_main_tab_owned();
        let tab = left_by_a_first_item(&fixture);
        let slot = tabs::slot("claude", Some(&tab));
        insert_live_tab_session(fixture.registry(), "task", "claude", Some(&tab), None);
        let session_id = fixture
            .start_item("claude", None, &item("nightly", "i2"), true)
            .unwrap();

        assert_eq!(fixture.tab_of(&session_id), Some(tab));
        let sessions = fixture.registry().sessions.lock().unwrap();
        assert!(sessions.primary("task", &slot).is_none());
    }

    #[test]
    fn a_tab_whose_item_has_not_ended_is_not_taken_over() {
        let fixture = with_the_main_tab_owned();
        let tab = left_by_a_first_item(&fixture);
        let session_id = fixture
            .start_item("claude", None, &item("nightly", "i2"), false)
            .unwrap();

        assert_ne!(fixture.tab_of(&session_id), Some(tab));
        assert_eq!(fixture.tabs().len(), 3);
    }

    #[test]
    fn a_tab_another_automation_left_is_not_taken_over() {
        let fixture = with_the_main_tab_owned();
        let tab = left_by_a_first_item(&fixture);
        let session_id = fixture
            .start_item("claude", None, &item("weekly", "i2"), true)
            .unwrap();

        assert_ne!(fixture.tab_of(&session_id), Some(tab));
    }

    #[test]
    fn a_tab_the_owner_wrote_in_is_not_taken_over() {
        let fixture = with_the_main_tab_owned();
        let tab = left_by_a_first_item(&fixture);
        tabs::owner_writes(tab_store(fixture.app.handle()), "task", Some(&tab));
        let session_id = fixture
            .start_item("claude", None, &item("nightly", "i2"), true)
            .unwrap();

        assert_ne!(fixture.tab_of(&session_id), Some(tab));
        assert_eq!(fixture.tabs()[1].automation_item, None);
    }

    #[test]
    fn a_left_tab_in_use_is_not_taken_over() {
        let fixture = with_the_main_tab_owned();
        let tab = left_by_a_first_item(&fixture);
        let slot = tabs::slot("claude", Some(&tab));
        insert_live_tab_session(fixture.registry(), "task", "claude", Some(&tab), None);
        set_turn(fixture.registry(), "task", &slot, true);
        let session_id = fixture
            .start_item("claude", None, &item("nightly", "i2"), true)
            .unwrap();

        assert_ne!(fixture.tab_of(&session_id), Some(tab));
        let sessions = fixture.registry().sessions.lock().unwrap();
        assert!(sessions.primary("task", &slot).is_some());
    }

    #[test]
    fn a_new_tab_whose_session_fails_to_start_is_closed() {
        let fixture = Fixture::new();
        fixture.remember("codex", "owned");
        tab_store(fixture.app.handle())
            .unwrap()
            .list("task", Some("codex"))
            .unwrap();

        assert_eq!(
            fixture.start("codex", None),
            Err("Unknown agent: codex".into())
        );
        assert_eq!(fixture.tabs().len(), 1);
    }

    #[test]
    fn the_owner_cannot_open_a_chat_in_a_tab_an_automation_works_in() {
        let fixture = Fixture::new();
        fixture.start("claude", None).unwrap();
        let opened = tauri::async_runtime::block_on(chat_open(
            fixture.app.handle().clone(),
            fixture.app.state(),
            "task".into(),
            "claude".into(),
            vec![fixture.cwd()],
            OpenMode::Attach,
            None,
            None,
            None,
            Channel::new(|_| Ok(())),
            None,
            None,
        ));

        assert_eq!(opened.err().as_deref(), Some(AUTOMATION_DRIVES_TAB));
    }

    #[test]
    fn a_hand_over_to_a_tab_an_automation_works_in_is_refused() {
        let fixture = Fixture::new();
        fixture.start("claude", None).unwrap();
        let request = HandOver {
            task_id: "task".into(),
            agent: "claude".into(),
            folders: vec![fixture.cwd()],
            model: None,
            effort: None,
            name: None,
            message: "Hello".into(),
            schema: None,
            tab: Some(MAIN_TAB.into()),
            main_agent: None,
            parent: None,
        };
        let handed = tauri::async_runtime::block_on(chat_hand_over(
            fixture.app.handle().clone(),
            fixture.app.state(),
            request,
        ));

        assert_eq!(handed.err().as_deref(), Some(AUTOMATION_DRIVES_TAB));
    }

    #[test]
    fn a_conversation_an_automation_works_in_is_neither_renamed_nor_archived() {
        let fixture = Fixture::new();
        let session_id = fixture.start("claude", None).unwrap();
        let owned = {
            let sessions = fixture.registry().sessions.lock().unwrap();
            let shared = sessions.get(&session_id).unwrap().shared.lock().unwrap();
            shared.turns.conversation().unwrap().to_string()
        };

        let renamed = tauri::async_runtime::block_on(chat_session_rename(
            fixture.app.handle().clone(),
            fixture.app.state(),
            "task".into(),
            "claude".into(),
            vec![fixture.cwd()],
            owned.clone(),
            "Title".into(),
            None,
        ));
        fixture.remember("claude", "current");
        let archived = tauri::async_runtime::block_on(chat_session_archive(
            fixture.app.handle().clone(),
            fixture.app.state(),
            "task".into(),
            "claude".into(),
            vec![fixture.cwd()],
            owned.clone(),
        ));

        assert_eq!(renamed.err().as_deref(), Some(AUTOMATION_DRIVES_TAB));
        assert!(archived.unwrap_err().contains("An agent is working"));
    }

    #[test]
    fn a_tab_an_automation_works_in_offers_no_messages_to_go_back_to() {
        let fixture = Fixture::new();
        fixture.start("claude", None).unwrap();

        let messages = chat_user_messages(
            fixture.app.state(),
            "task".into(),
            "claude".into(),
            Some(MAIN_TAB.into()),
        );

        assert_eq!(messages.err().as_deref(), Some(AUTOMATION_DRIVES_TAB));
    }

    #[test]
    fn a_scheduled_resume_due_in_a_tab_an_automation_works_in_is_dropped() {
        let fixture = Fixture::new();
        fixture.start("claude", None).unwrap();
        let store = ResumeStore::new(&fixture.app.path().app_data_dir().unwrap());
        store
            .schedule(ScheduledResume {
                task_id: "task".into(),
                agent: "claude".into(),
                tab: None,
                folders: vec![fixture.cwd()],
                conversation_id: "owned".into(),
                resume_at: 0,
            })
            .unwrap();

        resume_due(fixture.app.handle(), 1);

        assert_eq!(store.find("task", "claude", None), None);
        let sessions = fixture.registry().sessions.lock().unwrap();
        assert!(sessions.primary("task", "claude").is_none());
        assert!(sessions.driven("task", "claude"));
    }

    fn tab_has_messages(fixture: &Fixture) -> bool {
        tauri::async_runtime::block_on(chat_tab_has_messages(
            fixture.app.handle().clone(),
            "task".into(),
            "claude".into(),
            vec![fixture.cwd()],
            Some(MAIN_TAB.into()),
        ))
        .unwrap()
    }

    #[test]
    fn a_tab_without_a_conversation_has_no_messages() {
        let fixture = Fixture::new();
        assert!(!tab_has_messages(&fixture));
    }

    #[test]
    fn a_tab_whose_conversation_was_never_written_to_has_no_messages() {
        let fixture = Fixture::new();
        fixture.remember("claude", "owned");
        assert!(!tab_has_messages(&fixture));
    }

    #[test]
    fn a_tab_whose_conversation_has_a_message_has_messages() {
        let fixture = Fixture::new();
        fixture.remember("claude", "owned");
        fixture.write_transcript("owned", r#"{"type":"user","message":{"content":"Hello"}}"#);
        assert!(tab_has_messages(&fixture));
    }
}
