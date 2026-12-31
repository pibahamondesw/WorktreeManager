//! What the chat promises whichever agent runs it, checked for every agent against a fake CLI
//! that speaks its protocol (`fixtures/fake_agents.py`). A scenario or an agent is added once, in
//! `conformance!`, and a registered agent without a fake fails `every_registered_agent_is_covered`.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;

use serde_json::{json, Value};
use tauri::async_runtime::block_on;
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri_plugin_store::StoreExt;

use super::super::agents::permission::{Grant, PendingDefault, UnattendedMode, UnattendedPolicy};
use super::super::agents::{
    agent_label, claude::Claude, codex::Codex, grok::Grok, opencode::OpenCode, user_agents,
    AgentCapabilities,
};
use super::headless::HeadlessRequest;
use super::history::{chat_history, HistoryAction};
use super::model::{QUEUED, STEERED};
use super::*;
use wtm_base::agent_session::TurnEnd;
use wtm_base::test_support::write_executable;

const PATIENCE: Duration = Duration::from_secs(120);
const TASK: &str = "task";
const IMAGE: &str = "iVBORw0KGgo=";

macro_rules! conformance {
    (
        agents: [$($agent:ident),* $(,)?],
        behaviors: $behaviors:tt,
        capabilities: $capabilities:tt $(,)?
    ) => {
        const COVERED_AGENTS: &[&str] = &[$(stringify!($agent)),*];
        conformance!(@exhaustive $capabilities);
        $(conformance!(@agent $agent $behaviors $capabilities);)*
    };
    (@exhaustive { $($capability:ident => $scenario:ident),* $(,)? }) => {
        /// A new capability does not compile until a scenario covers it.
        fn assert_covered(capabilities: AgentCapabilities) {
            let AgentCapabilities { $($capability: _),* } = capabilities;
        }
    };
    (
        @agent $agent:ident
        [$($behavior:ident),* $(,)?]
        { $($capability:ident => $scenario:ident),* $(,)? }
    ) => {
        mod $agent {
            use super::Chat;

            $(#[test] fn $behavior() { super::$behavior(Chat::with(stringify!($agent))); })*
            $(#[test] fn $scenario() { super::$scenario(Chat::with(stringify!($agent))); })*
        }
    };
}

conformance! {
    agents: [claude, codex, opencode, grok],
    behaviors: [
        starts_with_the_required_model_and_effort,
        fails_naming_a_required_model_the_agent_does_not_offer,
        a_message_sent_during_a_turn_waits_for_it_to_end,
        a_queued_message_can_steer_the_turn,
        a_refused_turn_tells_why_and_the_next_one_runs,
        resumes_a_conversation_with_its_history,
        a_picked_conversation_that_cannot_resume_fails,
        a_conversation_with_messages_that_cannot_resume_says_so_and_can_be_retried,
        a_conversation_nobody_wrote_in_starts_over_when_it_cannot_resume,
        a_conversation_rewound_to_its_start_reopens_though_the_agent_kept_nothing,
        a_refused_model_shows_and_the_chat_keeps_the_one_it_had,
        lines_that_are_not_messages_are_skipped,
        a_crash_tells_why_and_the_conversation_reopens,
        an_unreadable_message_fails_the_chat_and_the_conversation_reopens,
        a_chat_suspended_while_idle_goes_on_as_it_was_when_written_to,
        a_suspended_chat_goes_back_to_a_message,
    ],
    capabilities: {
        fork => forks_before_a_message,
        review => reviews,
        rename => renames_a_past_conversation,
        archive => archives_a_past_conversation,
        models => changes_the_model,
        effort => changes_the_effort,
        permission_modes => runs_in_its_permission_modes,
        interrupt => interrupts_the_turn,
        steer => steers_the_turn,
        compact => compacts,
        images => receives_images,
        headless => runs_without_a_pane,
        tool_rules => holds_tool_rules,
        classifier_approval => approves_what_no_rule_covers_with_its_classifier,
        read_only => keeps_read_only_sessions_from_editing,
        structured_output => replies_with_the_required_schema,
    },
}

#[test]
fn every_registered_agent_is_covered() {
    let ids = |adapters: &[Arc<dyn AgentAdapter>]| -> Vec<&str> {
        adapters.iter().map(|adapter| adapter.id()).collect()
    };
    assert_eq!(ids(&user_agents()), COVERED_AGENTS);
    assert_eq!(ids(&fake_agents(Path::new("/unused"))), COVERED_AGENTS);
    user_agents()
        .iter()
        .for_each(|adapter| assert_covered(adapter.capabilities()));
}

fn fake_agents(dir: &Path) -> Vec<Arc<dyn AgentAdapter>> {
    let program = |agent: &str| dir.join(agent).to_string_lossy().into_owned();
    let home = Some(dir.to_path_buf());
    vec![
        Arc::new(Claude::new(program("claude"), home.clone())),
        Arc::new(Codex::new(program("codex"), home.clone(), home.clone())),
        Arc::new(OpenCode::new(program("opencode"), home.clone())),
        Arc::new(Grok::new(program("grok"), home)),
    ]
}

/// A task's chat with one agent, whose CLI is the fake one.
struct Chat {
    agent: &'static str,
    dir: PathBuf,
    app: tauri::App<MockRuntime>,
}

impl Drop for Chat {
    fn drop(&mut self) {
        self.registry().shutdown_all();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Chat {
    fn with(agent: &'static str) -> Self {
        let dir = std::env::temp_dir().join(format!("wtm-conformance-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("work")).unwrap();
        let dir = fs::canonicalize(dir).unwrap();
        for (name, script) in [
            ("fake_agents.py", include_str!("fixtures/fake_agents.py")),
            (
                "fake_opencode.py",
                include_str!("../agents/fixtures/fake_opencode.py"),
            ),
        ] {
            fs::write(dir.join(name), script).unwrap();
        }
        let script = dir.join("fake_agents.py");
        write_executable(
            &dir.join(agent),
            &format!(
                "#!/bin/sh\nexec /usr/bin/python3 -u '{}' {agent} \"$@\"\n",
                script.display()
            ),
        );
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = dir.join("app-data").to_string_lossy().into_owned();
        let app = mock_builder()
            .plugin(tauri_plugin_store::Builder::default().build())
            .manage(ChatRegistry::default())
            .manage(Agents::with_adapters(fake_agents(&dir)))
            .build(context)
            .unwrap();
        Self { agent, dir, app }
    }

    fn registry(&self) -> State<'_, ChatRegistry> {
        self.app.state()
    }

    fn handle(&self) -> AppHandle<MockRuntime> {
        self.app.handle().clone()
    }

    fn agent(&self) -> String {
        self.agent.into()
    }

    fn folders(&self) -> Vec<String> {
        vec![self.dir.join("work").to_string_lossy().into_owned()]
    }

    fn capabilities(&self) -> AgentCapabilities {
        let adapter = Agents::of(self.app.handle()).get(self.agent).unwrap();
        adapter.capabilities()
    }

    /// Whether the agent took what it was asked, which it must when it declares it. Otherwise it
    /// must have said that it is the agent who cannot.
    fn took<T>(&self, declared: bool, asked: Result<T, String>) -> Option<T> {
        if declared {
            return Some(asked.unwrap());
        }
        let refusal = asked.err().expect("took what it does not declare");
        let label = agent_label(self.agent);
        let clear = refusal.contains("This agent") || refusal.contains(label);
        assert!(clear, "{refusal}");
        None
    }

    fn try_open(&self, mode: OpenMode, conversation: Option<&str>) -> Result<ChatStatus, String> {
        block_on(chat_open(
            self.handle(),
            self.registry(),
            TASK.into(),
            self.agent(),
            self.folders(),
            mode,
            conversation.map(String::from),
            None,
            None,
            Channel::new(|_| Ok(())),
            None,
            None,
        ))?;
        self.wait_until("the agent started", |chat| {
            chat.status != ChatStatus::Starting
        });
        Ok(self.snapshot().status)
    }

    fn open(&self) {
        assert_eq!(self.try_open(OpenMode::Attach, None), Ok(ChatStatus::Idle));
    }

    fn snapshot(&self) -> ChatSnapshot {
        self.registry()
            .with_session(TASK, self.agent, |session| {
                Ok(session.shared.lock().unwrap().snapshot.clone())
            })
            .unwrap()
    }

    fn conversation(&self) -> String {
        self.registry()
            .with_session(TASK, self.agent, |session| Ok(session.conversation()))
            .unwrap()
            .expect("the agent named its conversation")
    }

    fn wait_until(&self, what: &str, done: impl Fn(&ChatSnapshot) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let snapshot = self.snapshot();
            if done(&snapshot) {
                return;
            }
            let in_time = Instant::now() < deadline;
            assert!(in_time, "never saw that {what}: {snapshot:#?}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn send(&self, text: &str) {
        self.send_with(text, Vec::new()).unwrap();
    }

    fn send_with(&self, text: &str, images: Vec<ChatImage>) -> Result<(), String> {
        block_on(chat_send(
            self.handle(),
            TASK.into(),
            self.agent(),
            text.into(),
            Some(images),
            None,
        ))
    }

    fn wait_for_reply(&self, reply: &str) {
        self.wait_until(reply, |chat| {
            chat.status == ChatStatus::Idle && text_of(chat, ItemKind::Assistant) == Some(reply)
        });
    }

    fn turn(&self, text: &str) {
        self.send(text);
        self.wait_for_reply(&format!("did {text}"));
    }

    /// Starts a turn that lasts until the fake is told otherwise.
    fn start_long_turn(&self, text: &str) {
        self.send(text);
        self.wait_until("the turn is running", |chat| {
            chat.status == ChatStatus::Busy && text_of(chat, ItemKind::Assistant) == Some("holding")
        });
    }

    fn queue(&self, text: &str) -> String {
        self.send(text);
        let snapshot = self.snapshot();
        let queued = snapshot.items.last().unwrap();
        assert_eq!(
            (queued.text.as_str(), queued.status.as_deref()),
            (text, Some(QUEUED))
        );
        queued.id.clone()
    }

    fn configure(&self, setting: ChatSetting) -> Result<(), String> {
        block_on(chat_configure(
            self.handle(),
            TASK.into(),
            self.agent(),
            setting,
            None,
        ))
    }

    fn session(&self) -> ChatSession {
        self.registry().primary_session(TASK, self.agent).unwrap()
    }

    /// Lets the chat idle until its agent is suspended.
    fn suspend(&self) {
        let session = self.session();
        thread::spawn(move || {
            let at_once = idle::IdlePolicy {
                compacts: Arc::new(|| false),
                suspends_after: Arc::new(|| Some(Duration::ZERO)),
            };
            idle::watch(&session, &at_once, Duration::from_millis(5))
        });
        self.wait_until("the agent was suspended", |chat| {
            chat.status == ChatStatus::Suspended
        });
    }

    fn session_id(&self) -> String {
        let registry = self.registry();
        let sessions = registry.sessions.lock().unwrap();
        sessions.primary(TASK, self.agent).unwrap().0.clone()
    }

    fn model(&self) -> Option<String> {
        self.snapshot().controls.model
    }

    /// The model the next chat of this agent starts with.
    fn preferred_model(&self) -> Option<String> {
        let preferred = preferences::load(self.app.handle(), self.agent).unwrap();
        preferred.and_then(|selection| selection.model)
    }

    fn fork_before(&self, message: &str) -> Result<(), String> {
        let snapshot = self.snapshot();
        let item = snapshot.items.iter().find(|item| item.text == message);
        block_on(chat_history(
            self.handle(),
            self.registry(),
            TASK.into(),
            self.agent(),
            snapshot.generation,
            item.unwrap().id.clone(),
            HistoryAction::Conversation,
            None,
            None,
        ))
        .map(drop)
    }

    /// Deletes what the agent keeps of `conversation`.
    fn lose(&self, conversation: &str) {
        for kept in [
            format!("conversations/{conversation}.json"),
            format!(".claude/projects/fake/{conversation}.jsonl"),
        ] {
            let _ = fs::remove_file(self.dir.join(kept));
        }
    }

    /// Hides what the agent keeps of its conversations until `find_conversations`.
    fn lose_conversations(&self) {
        self.move_conversations("", ".lost");
    }

    fn find_conversations(&self) {
        self.move_conversations(".lost", "");
    }

    fn move_conversations(&self, from: &str, to: &str) {
        for kept in ["conversations", ".claude/projects"] {
            let kept = self.dir.join(kept).to_string_lossy().into_owned();
            let _ = fs::rename(format!("{kept}{from}"), format!("{kept}{to}"));
        }
    }

    fn user_messages(&self) -> Vec<String> {
        let items = self.snapshot().items;
        let messages = items.into_iter().filter(|item| item.kind == ItemKind::User);
        messages.map(|item| item.text).collect()
    }

    /// The messages the fake received, with the model and effort it ran them with.
    fn received(&self) -> Vec<Value> {
        fs::read_to_string(self.dir.join("messages.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn received_texts(&self) -> Vec<String> {
        let received = self.received();
        let texts = received.iter().map(|message| message["text"].as_str());
        texts.map(|text| text.unwrap().to_string()).collect()
    }

    /// What the fake keeps of a conversation.
    fn kept(&self, conversation: &str) -> Value {
        let path = self.dir.join(format!("conversations/{conversation}.json"));
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn start_unattended(
        &self,
        policy: UnattendedPolicy,
        request: HeadlessRequest,
    ) -> Result<String, String> {
        let policy = PermissionPolicy::Unattended(UnattendedPolicy {
            pending_timeout: Duration::from_millis(10),
            ..policy
        });
        self.registry()
            .start_headless(self.app.handle(), TASK, self.agent, request, policy)
    }

    fn unattended_request(&self) -> HeadlessRequest {
        HeadlessRequest {
            folders: self.folders(),
            resume: None,
            fork: None,
            output_schema: None,
            env: Vec::new(),
            name: None,
            selection: ModelSelection::default(),
        }
    }

    /// The reply that ends the turn, or how it ended without one.
    fn run(&self, session: &str, text: &str) -> Result<String, String> {
        let deadline = Instant::now() + PATIENCE;
        match self.registry().run_turn(session, text, deadline) {
            TurnEnd::Completed {
                reply: Some(reply),
                error: None,
            } => Ok(reply),
            end => Err(format!("{end:?}")),
        }
    }

    fn reply(&self, session: &str, text: &str) -> String {
        self.run(session, text).unwrap()
    }

    /// The reply to `text` of a session of its own that runs under `policy`.
    fn reply_under(&self, policy: UnattendedPolicy, text: &str) -> String {
        let session = self
            .start_unattended(policy, self.unattended_request())
            .unwrap();
        self.reply(&session, text)
    }
}

fn text_of(chat: &ChatSnapshot, kind: ItemKind) -> Option<&str> {
    let last = chat.items.iter().rev().find(|item| item.kind == kind);
    last.map(|item| item.text.as_str())
}

fn selection(model: &str) -> ModelSelection {
    ModelSelection {
        model: Some(model.into()),
        effort: Some("high".into()),
    }
}

fn starts_with_the_required_model_and_effort(chat: Chat) {
    let request = HeadlessRequest {
        selection: selection("smart"),
        ..chat.unattended_request()
    };
    let session = chat
        .start_unattended(UnattendedPolicy::default(), request)
        .unwrap();
    assert_eq!(chat.reply(&session, "hello"), "did hello");
    let first = &chat.received()[0];
    assert_eq!(
        (&first["model"], &first["effort"]),
        (&json!("smart"), &json!("high"))
    );
}

fn fails_naming_a_required_model_the_agent_does_not_offer(chat: Chat) {
    let request = HeadlessRequest {
        selection: selection("retired"),
        ..chat.unattended_request()
    };
    let session = chat
        .start_unattended(UnattendedPolicy::default(), request)
        .unwrap();
    let end = chat.run(&session, "hello").unwrap_err();
    assert!(end.contains("retired"), "{end}");
    assert_eq!(chat.received_texts(), [""; 0]);
}

fn a_message_sent_during_a_turn_waits_for_it_to_end(chat: Chat) {
    chat.open();
    chat.start_long_turn("pause");
    chat.queue("second");
    chat.queue("third");
    assert_eq!(chat.received_texts(), ["pause"]);
    fs::write(chat.dir.join("release"), "").unwrap();
    chat.wait_for_reply("did third");
    assert_eq!(chat.received_texts(), ["pause", "second", "third"]);
    let received = chat.received();
    assert!(received.iter().all(|sent| sent["during_turn"] == false));
    assert_eq!(chat.user_messages(), ["pause", "second", "third"]);
}

fn a_queued_message_can_steer_the_turn(chat: Chat) {
    chat.open();
    chat.start_long_turn("wait");
    let queued = chat.queue("go left");
    chat_steer_queued(chat.registry(), TASK.into(), chat.agent(), queued, None).unwrap();
    chat.wait_for_reply("did go left");
    assert_steered(&chat);
}

fn assert_steered(chat: &Chat) {
    assert_eq!(chat.user_messages(), ["wait", "go left"]);
    let items = chat.snapshot().items;
    let steer = items.iter().find(|item| item.text == "go left").unwrap();
    assert_eq!(steer.status.as_deref(), Some(STEERED));
}

fn a_refused_turn_tells_why_and_the_next_one_runs(chat: Chat) {
    chat.open();
    chat.send("refuse");
    chat.wait_until("the refusal shows", |chat| {
        chat.status == ChatStatus::Idle
            && text_of(chat, ItemKind::Error) == Some("the provider refused this turn")
    });
    chat.turn("hello");
}

fn resumes_a_conversation_with_its_history(chat: Chat) {
    chat.open();
    chat.turn("first");
    let conversation = chat.conversation();
    assert_eq!(chat.try_open(OpenMode::Restart, None), Ok(ChatStatus::Idle));
    chat.turn("second");
    assert_eq!(chat.conversation(), conversation);
    assert_eq!(chat.user_messages(), ["first", "second"]);
    assert_eq!(
        chat.kept(&conversation)["turns"].as_array().unwrap().len(),
        2
    );
}

fn a_chat_suspended_while_idle_goes_on_as_it_was_when_written_to(chat: Chat) {
    chat.open();
    for setting in [
        ChatSetting::Model("smart".into()),
        ChatSetting::Effort("high".into()),
        ChatSetting::Mode("plan".into()),
    ] {
        chat.configure(setting).unwrap();
        chat.wait_until("the agent took the setting", |_| {
            !chat.session().shared.lock().unwrap().provider.configuring()
        });
    }
    chat.turn("first");
    let (running, conversation, id) = (chat.snapshot(), chat.conversation(), chat.session_id());

    chat.suspend();
    chat.session().wait_stopped();
    assert!(chat.session().process.lock().unwrap().is_none());
    assert_eq!(
        chat.try_open(OpenMode::Attach, None),
        Ok(ChatStatus::Suspended),
        "showing the conversation does not wake its agent"
    );
    assert!(chat.snapshot().items == running.items);
    let other_chats = model::ChatControls {
        model: Some("basic".into()),
        effort: Some("low".into()),
        ..Default::default()
    };
    preferences::save(chat.app.handle(), chat.agent, &other_chats).unwrap();

    chat.turn("second");
    assert_eq!(chat.user_messages(), ["first", "second"]);
    assert_eq!(chat.conversation(), conversation);
    assert_eq!(chat.session_id(), id);
    assert_eq!(chat.snapshot().generation, running.generation);
    let session = chat.session();
    assert!(session.shared.lock().unwrap().sink.is_attached());
    let received = chat.received();
    let settings = |message: &Value| ["model", "effort", "mode"].map(|key| message[key].clone());
    assert_eq!(settings(&received[1]), ["smart", "high", "plan"]);
    assert_eq!(settings(&received[0]), settings(&received[1]));
}

fn a_suspended_chat_goes_back_to_a_message(chat: Chat) {
    chat.open();
    chat.turn("first");
    chat.turn("second");
    chat.suspend();
    chat.fork_before("second").unwrap();
    chat.wait_until("the fork is ready", |chat| chat.status == ChatStatus::Idle);
    assert_eq!(chat.user_messages(), ["first"]);
    chat.turn("third");
    assert_eq!(kept_texts(&chat, &chat.conversation()), ["first", "third"]);
}

fn a_picked_conversation_that_cannot_resume_fails(chat: Chat) {
    let opened = chat.try_open(OpenMode::Restart, Some("gone"));
    let live = opened.as_ref().is_ok_and(ChatStatus::is_live);
    let why = format!("{opened:?}");
    assert!(!live && why.contains("conversation"), "{why}");
}

fn a_conversation_with_messages_that_cannot_resume_says_so_and_can_be_retried(chat: Chat) {
    chat.open();
    chat.turn("first");
    let conversation = chat.conversation();
    chat.lose_conversations();
    for _ in 0..2 {
        let why = format!("{:?}", chat.try_open(OpenMode::Restart, None));
        assert!(why.contains("Could not resume that conversation"), "{why}");
    }
    chat.find_conversations();
    assert_eq!(chat.try_open(OpenMode::Restart, None), Ok(ChatStatus::Idle));
    chat.turn("second");
    assert_eq!(chat.conversation(), conversation);
    assert_eq!(chat.user_messages(), ["first", "second"]);

    chat.lose_conversations();
    assert_eq!(chat.try_open(OpenMode::Fresh, None), Ok(ChatStatus::Idle));
    chat.turn("third");
    assert_ne!(chat.conversation(), conversation);
}

fn a_conversation_nobody_wrote_in_starts_over_when_it_cannot_resume(chat: Chat) {
    let gone = Conversation {
        conversation_id: "gone".into(),
        cwd: chat.folders().remove(0),
        fork: None,
        written: false,
    };
    conversation_store(chat.app.handle())
        .unwrap()
        .remember(TASK, chat.agent, gone)
        .unwrap();
    chat.open();
    chat.turn("hello");
    assert_ne!(chat.conversation(), "gone");
}

fn a_conversation_rewound_to_its_start_reopens_though_the_agent_kept_nothing(chat: Chat) {
    chat.open();
    chat.turn("first");
    chat.fork_before("first").unwrap();
    chat.wait_until("the rewind is ready", |chat| {
        chat.status == ChatStatus::Idle
    });
    assert!(chat.user_messages().is_empty());
    chat.lose(&chat.conversation());
    assert_eq!(chat.try_open(OpenMode::Restart, None), Ok(ChatStatus::Idle));
    chat.turn("again");
    assert_eq!(chat.user_messages(), ["again"]);
}

fn a_refused_model_shows_and_the_chat_keeps_the_one_it_had(chat: Chat) {
    chat.open();
    chat.turn("before");
    chat.configure(ChatSetting::Model("smart".into())).unwrap();
    chat.configure(ChatSetting::Model("locked".into())).unwrap();
    if chat.agent == "codex" {
        // Codex takes the model with each turn, so its refusal comes with the next one.
        chat.send("refused");
    }
    chat.wait_until("the refusal shows", |chat| {
        chat.status == ChatStatus::Idle
            && text_of(chat, ItemKind::Error) == Some("the model is locked")
    });
    if chat.agent == "codex" {
        chat.configure(ChatSetting::Model("smart".into())).unwrap();
    } else {
        let deadline = Instant::now() + PATIENCE;
        let handed_over =
            chat.registry()
                .configure_agent(&chat.session_id(), Some("locked"), None, deadline);
        let refused = Err("The agent did not switch to the model locked".into());
        assert_eq!(handed_over, refused);
    }
    assert_eq!(chat.model(), Some("smart".into()));
    assert_eq!(chat.preferred_model(), Some("smart".into()));
    assert_eq!(model_and_effort_of_a_turn(&chat).0, "smart");
}

fn lines_that_are_not_messages_are_skipped(chat: Chat) {
    chat.open();
    chat.turn("garble");
    chat.turn("hello");
}

fn a_crash_tells_why_and_the_conversation_reopens(chat: Chat) {
    chat.open();
    chat.turn("first");
    let conversation = chat.conversation();
    chat.send("crash");
    chat.wait_until("the session failed", |chat| !chat.status.is_live());
    assert_eq!(
        chat.snapshot().status,
        ChatStatus::Failed {
            message: "the fake agent crashed".into()
        }
    );
    chat.open();
    chat.turn("second");
    assert_eq!(chat.conversation(), conversation);
    assert_eq!(chat.user_messages(), ["first", "second"]);
}

fn an_unreadable_message_fails_the_chat_and_the_conversation_reopens(chat: Chat) {
    chat.open();
    chat.turn("first");
    let conversation = chat.conversation();
    chat.start_long_turn("pause");
    let session = chat.session();
    session.shared.lock().unwrap().provider = Box::new(tests::Echo { broken: true });
    fs::write(chat.dir.join("release"), "").unwrap();
    chat.wait_until("the session failed", |chat| !chat.status.is_live());
    let snapshot = chat.snapshot();
    assert!(
        matches!(snapshot.status, ChatStatus::Failed { message } if message.contains("could not read"))
    );
    chat.open();
    chat.turn("second");
    assert_eq!(chat.conversation(), conversation);
}

fn forks_before_a_message(chat: Chat) {
    chat.open();
    chat.turn("first");
    chat.turn("second");
    let source = chat.conversation();
    let forked = chat.fork_before("second");
    if chat
        .took(chat.capabilities().fork.is_some(), forked)
        .is_some()
    {
        chat.wait_until("the fork is ready", |chat| chat.status == ChatStatus::Idle);
        assert_eq!(chat.user_messages(), ["first"]);
        chat.turn("third");
        assert_ne!(chat.conversation(), source);
        assert_eq!(kept_texts(&chat, &chat.conversation()), ["first", "third"]);
        assert_eq!(kept_texts(&chat, &source), ["first", "second"]);
        chat.lose(&chat.conversation());
        let why = format!("{:?}", chat.try_open(OpenMode::Restart, None));
        assert!(why.contains("Could not resume that conversation"), "{why}");
    }
}

fn kept_texts(chat: &Chat, conversation: &str) -> Vec<String> {
    let kept = chat.kept(conversation);
    let turns = kept["turns"].as_array().unwrap().iter();
    turns
        .map(|turn| turn["text"].as_str().unwrap().to_string())
        .collect()
}

fn reviews(chat: Chat) {
    chat.open();
    let asked = block_on(chat_review(
        chat.handle(),
        TASK.into(),
        chat.agent(),
        ReviewTarget::UncommittedChanges,
        None,
    ));
    if chat.took(chat.capabilities().review, asked).is_some() {
        chat.wait_until("the review shows", |chat| {
            chat.status == ChatStatus::Idle && text_of(chat, ItemKind::Review) == Some("did review")
        });
    }
    chat.turn("hello");
}

/// Leaves the chat in another conversation and returns the one it had.
fn past_conversation(chat: &Chat) -> String {
    chat.open();
    chat.turn("hello");
    let past = chat.conversation();
    assert_eq!(chat.try_open(OpenMode::Fresh, None), Ok(ChatStatus::Idle));
    chat.turn("hello again");
    past
}

fn renames_a_past_conversation(chat: Chat) {
    let past = past_conversation(&chat);
    let renamed = block_on(chat_session_rename(
        chat.handle(),
        chat.registry(),
        TASK.into(),
        chat.agent(),
        chat.folders(),
        past.clone(),
        "New name".into(),
        None,
    ));
    let renamed = chat.took(chat.capabilities().rename, renamed).is_some();
    assert_eq!(chat.kept(&past)["title"] == "New name", renamed);
}

fn archives_a_past_conversation(chat: Chat) {
    let past = past_conversation(&chat);
    let archived = block_on(chat_session_archive(
        chat.handle(),
        chat.registry(),
        TASK.into(),
        chat.agent(),
        chat.folders(),
        past.clone(),
    ));
    let archived = chat.took(chat.capabilities().archive, archived).is_some();
    assert_eq!(chat.kept(&past)["archived"], archived);
}

fn changes_the_model(chat: Chat) {
    let changed = change_setting(&chat, ChatSetting::Model("smart".into()));
    let changed = chat.took(chat.capabilities().models, changed).is_some();
    assert_eq!(chat.model() == Some("smart".into()), changed);
    assert_eq!(chat.preferred_model() == Some("smart".into()), changed);
    assert_eq!(model_and_effort_of_a_turn(&chat).0 == "smart", changed);
}

fn changes_the_effort(chat: Chat) {
    let changed = change_setting(&chat, ChatSetting::Effort("high".into()));
    let changed = chat.took(chat.capabilities().effort, changed).is_some();
    assert_eq!(model_and_effort_of_a_turn(&chat).1 == "high", changed);
}

fn change_setting(chat: &Chat, setting: ChatSetting) -> Result<(), String> {
    chat.open();
    chat.turn("before");
    chat.configure(setting)
}

fn model_and_effort_of_a_turn(chat: &Chat) -> (Value, Value) {
    chat.turn("after");
    let last = chat.received().pop().unwrap();
    (last["model"].clone(), last["effort"].clone())
}

fn runs_in_its_permission_modes(chat: Chat) {
    for policy in [
        PermissionPolicy::Interactive,
        PermissionPolicy::Unattended(UnattendedPolicy::default()),
    ] {
        let declared = chat
            .capabilities()
            .permission_modes
            .contains(&policy.mode());
        let request = chat.unattended_request();
        let started =
            chat.registry()
                .start_headless(chat.app.handle(), TASK, chat.agent, request, policy);
        if let Some(session) = chat.took(declared, started) {
            assert_eq!(chat.reply(&session, "hello"), "did hello");
        }
    }
}

fn interrupts_the_turn(chat: Chat) {
    chat.open();
    chat.start_long_turn("wait");
    let interrupted = chat_interrupt(chat.registry(), TASK.into(), chat.agent(), None);
    if chat
        .took(chat.capabilities().interrupt, interrupted)
        .is_some()
    {
        chat.wait_until("the turn stopped", |chat| {
            chat.status == ChatStatus::Idle && chat.interrupted
        });
        assert_eq!(text_of(&chat.snapshot(), ItemKind::Error), None);
        chat.turn("hello");
    }
}

fn steers_the_turn(chat: Chat) {
    chat.open();
    chat.start_long_turn("wait");
    let steered = chat
        .registry()
        .with_session(TASK, chat.agent, |session| session.steer("go left"));
    if let Some(running) = chat.took(chat.capabilities().steer, steered) {
        assert!(running);
        chat.wait_for_reply("did go left");
        assert_steered(&chat);
    }
}

fn compacts(chat: Chat) {
    chat.open();
    chat.turn("hello");
    let compacted = block_on(chat_compact(
        chat.handle(),
        TASK.into(),
        chat.agent(),
        None,
        None,
    ));
    if chat.took(chat.capabilities().compact, compacted).is_some() {
        chat.wait_until("the compaction shows", |chat| {
            chat.status == ChatStatus::Idle
                && text_of(chat, ItemKind::Notice) == Some("Context compacted")
        });
        assert_eq!(chat.received_texts(), ["hello", "/compact"]);
    }
    chat.turn("hello again");
}

fn receives_images(chat: Chat) {
    chat.open();
    let image = ChatImage {
        media_type: "image/png".into(),
        data: IMAGE.into(),
    };
    let sent = chat.send_with("look", vec![image]);
    if chat.took(chat.capabilities().images, sent).is_some() {
        chat.wait_for_reply("did look");
        assert_eq!(chat.received()[0]["images"], 1);
    }
}

fn runs_without_a_pane(chat: Chat) {
    let started = chat.start_unattended(UnattendedPolicy::default(), chat.unattended_request());
    if let Some(session) = chat.took(chat.capabilities().headless, started) {
        assert_eq!(chat.reply(&session, "hello"), "did hello");
        let conversation = chat.registry().conversation(&session).unwrap();
        assert_eq!(kept_texts(&chat, &conversation), ["hello"]);
    }
}

fn holds_tool_rules(chat: Chat) {
    let strict = UnattendedPolicy {
        mode: UnattendedMode::Strict,
        grants: vec![Grant::Commit],
        ..Default::default()
    };
    let lenient = UnattendedPolicy {
        mode: UnattendedMode::Auto,
        pending_default: PendingDefault::Allow,
        ..strict.clone()
    };
    for (policy, unruled) in [(strict, "refused"), (lenient, "did")] {
        let started = chat.start_unattended(policy, chat.unattended_request());
        if let Some(session) = chat.took(chat.capabilities().tool_rules, started) {
            for (command, outcome) in [
                ("git commit -m done", "did"),
                ("git commit --no-verify -m done", "refused"),
                ("git push origin", "refused"),
                ("make build", unruled),
            ] {
                let reply = chat.reply(&session, &format!("run {command}"));
                assert_eq!(reply, format!("{outcome} run {command}"));
            }
        }
    }
}

/// An agent without a classifier takes the policy and treats `auto` as `strict`.
fn approves_what_no_rule_covers_with_its_classifier(chat: Chat) {
    let [auto, strict] = [UnattendedMode::Auto, UnattendedMode::Strict].map(|mode| {
        let policy = UnattendedPolicy {
            mode,
            ..Default::default()
        };
        chat.reply_under(policy, "run make build")
    });
    assert_eq!(auto != strict, chat.capabilities().classifier_approval);
}

fn keeps_read_only_sessions_from_editing(chat: Chat) {
    let policy = |read_only| UnattendedPolicy {
        read_only,
        ..Default::default()
    };
    assert_eq!(
        chat.reply_under(policy(false), "edit notes"),
        "did edit notes"
    );
    let started = chat.start_unattended(policy(true), chat.unattended_request());
    if let Some(session) = chat.took(chat.capabilities().read_only, started) {
        assert_eq!(chat.reply(&session, "edit notes"), "refused edit notes");
    }
}

fn replies_with_the_required_schema(chat: Chat) {
    let request = HeadlessRequest {
        output_schema: Some(json!({
            "type": "object",
            "properties": { "verdict": { "type": "string" } },
            "required": ["verdict"],
            "additionalProperties": false,
        })),
        ..chat.unattended_request()
    };
    let started = chat.start_unattended(UnattendedPolicy::default(), request);
    if let Some(session) = chat.took(chat.capabilities().structured_output, started) {
        let reply: Value = serde_json::from_str(&chat.reply(&session, "judge")).unwrap();
        assert_eq!(reply, json!({ "verdict": "fine" }));
    }
}

#[test]
fn a_suspended_chat_that_cannot_resume_says_so_and_can_be_retried() {
    let chat = Chat::with("codex");
    chat.open();
    chat.turn("first");
    chat.suspend();
    chat.lose_conversations();
    let why = chat.send_with("second", Vec::new()).unwrap_err();
    assert!(why.contains("Could not resume that conversation"), "{why}");
    chat.find_conversations();
    assert_eq!(chat.try_open(OpenMode::Restart, None), Ok(ChatStatus::Idle));
    chat.turn("second");
    assert_eq!(chat.received_texts(), ["first", "second"]);
}

/// Changes the permission mode the suspended chat goes back to.
fn suspend_in_mode(chat: &Chat, mode: &str) {
    chat.open();
    chat.turn("first");
    chat.suspend();
    let session = chat.session();
    session.shared.lock().unwrap().snapshot.controls.mode = Some(mode.into());
}

#[test]
fn a_message_waits_while_the_agent_does_not_take_back_its_permission_mode() {
    for refused in ["bypassPermissions", "a mode the agent no longer has"] {
        let chat = Chat::with("claude");
        suspend_in_mode(&chat, refused);
        let why = chat.send_with("second", Vec::new()).unwrap_err();
        assert!(why.contains("other permissions"), "{why}");
        assert!(chat.send_with("again", Vec::new()).is_err());
        assert_eq!(chat.received_texts(), ["first"]);
        assert_eq!(chat.snapshot().controls.mode.as_deref(), Some("default"));
        chat.configure(ChatSetting::Mode("default".into())).unwrap();
        chat.turn("second");
    }
}

#[test]
fn a_suspended_chat_wakes_in_the_mode_the_user_chooses() {
    let chat = Chat::with("claude");
    suspend_in_mode(&chat, "a mode the agent no longer has");
    chat.configure(ChatSetting::Mode("plan".into())).unwrap();
    assert_eq!(chat.snapshot().controls.mode.as_deref(), Some("plan"));
    chat.turn("second");
}

#[test]
fn a_chat_is_suspended_after_the_time_the_user_set() {
    let chat = Chat::with("claude");
    let store = chat.app.handle().store("store.json").unwrap();
    store.set("suspendIdleChatsAfterMinutes", 5);
    let policy = idle::IdlePolicy::of(chat.app.handle());
    assert_eq!((policy.suspends_after)(), Some(Duration::from_secs(5 * 60)));
}

#[test]
fn a_chat_keeps_its_agent_while_its_folders_are_restored() {
    let chat = Chat::with("claude");
    chat.open();
    chat.turn("first");
    let session = chat.session();
    session.shared.lock().unwrap().history_busy = true;
    let checks = Arc::new(AtomicUsize::new(0));
    let policy = idle::IdlePolicy {
        compacts: Arc::new(|| false),
        suspends_after: Arc::new({
            let checks = checks.clone();
            move || {
                checks.fetch_add(1, Ordering::SeqCst);
                Some(Duration::ZERO)
            }
        }),
    };
    let watched = session.clone();
    thread::spawn(move || idle::watch(&watched, &policy, Duration::from_millis(5)));
    chat.wait_until("the watcher checked twice", |_| {
        checks.load(Ordering::SeqCst) > 1
    });
    assert_eq!(chat.snapshot().status, ChatStatus::Idle);
    session.shared.lock().unwrap().history_busy = false;
    chat.wait_until("the agent was suspended", |chat| {
        chat.status == ChatStatus::Suspended
    });
}

#[test]
fn a_suspended_chat_stays_so_while_its_folders_are_restored() {
    let chat = Chat::with("claude");
    chat.open();
    chat.turn("first");
    chat.suspend();
    let busy = |busy| chat.session().shared.lock().unwrap().history_busy = busy;
    busy(true);
    assert!(chat.send_with("second", Vec::new()).is_err());
    assert_eq!(chat.snapshot().status, ChatStatus::Suspended);
    busy(false);
    chat.turn("second");
}

#[test]
fn a_chat_still_starting_again_settles_before_it_takes_a_message() {
    let chat = Chat::with("claude");
    chat.open();
    chat.session().shared.lock().unwrap().resuming = Some(idle::Resuming {
        mode: Some("plan".into()),
    });
    chat.turn("first");
    assert_eq!(chat.received()[0]["mode"], "plan");
    assert!(!chat.session().shared.lock().unwrap().resuming());
}

#[test]
fn a_scheduled_resume_and_a_handed_over_message_wake_a_suspended_chat() {
    let chat = Chat::with("claude");
    chat.open();
    chat.turn("first");
    chat.suspend();
    let resume = resume::ScheduledResume {
        task_id: TASK.into(),
        agent: chat.agent(),
        tab: None,
        folders: chat.folders(),
        conversation_id: chat.conversation(),
        resume_at: 1,
    };
    let app_data = chat.app.path().app_data_dir().unwrap();
    resume::ResumeStore::new(&app_data)
        .schedule(resume)
        .unwrap();
    resume::resume_due(chat.app.handle(), 1);
    chat.wait_for_reply(&format!("did {}", resume::RESUME_MESSAGE));

    chat.suspend();
    let handed = hand_over::HandOver {
        task_id: TASK.into(),
        agent: chat.agent(),
        folders: chat.folders(),
        model: None,
        effort: None,
        name: None,
        message: "third".into(),
        schema: None,
        tab: Some(tabs::MAIN_TAB.into()),
        main_agent: Some(chat.agent()),
        parent: None,
    };
    block_on(hand_over::chat_hand_over(
        chat.handle(),
        chat.registry(),
        handed,
    ))
    .unwrap();
    chat.wait_for_reply("did third");
    assert_eq!(chat.user_messages().len(), 3);
}
