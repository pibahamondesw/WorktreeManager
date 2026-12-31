use std::fs;
use std::os::unix::fs::PermissionsExt;
use wtm_base::test_support::write_executable;

use serde_json::{json, Value};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};

use super::super::agents::permission::UnattendedPolicy;
use super::super::agents::{
    claude::Claude, codex::Codex, grok::Grok, opencode::OpenCode, AgentAdapter, LaunchContext,
};
use super::headless::HeadlessRequest;
use super::history::{chat_history, chat_rewind_preview, chat_user_messages, HistoryAction};
use super::*;
use wtm_base::agent_session::TurnEnd;

const AGENT: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, sys, time
root = pathlib.Path(__file__).parent
def config():
    return json.loads((root / 'control.json').read_text())
def send(message):
    print(json.dumps(message), flush=True)
def log(name, entry):
    with open(root / name, 'a') as f:
        f.write(entry.rstrip('\n') + '\n')
log('argv.jsonl', json.dumps(sys.argv[1:]))
log('env.jsonl', json.dumps({k: v for k, v in os.environ.items() if k.startswith('WTM_')}))
if '--session-id' in sys.argv and 'wm-claude-probe-' in str(pathlib.Path.cwd()):
    probe = root / 'agent-state/.claude/projects/probe'
    probe.mkdir(parents=True, exist_ok=True)
    session = sys.argv[sys.argv.index('--session-id') + 1]
    (probe / (session + '.jsonl')).write_text(json.dumps({'cwd': str(pathlib.Path.cwd())}))
def thread(identifier, count=2):
    return {'id': identifier, 'status': {'type': 'idle'}, 'turns': [
        {'id': 't' + str(i), 'items': [{'type': 'userMessage', 'id': 'u' + str(i),
         'content': [{'type': 'text', 'text': 'message ' + str(i)}]}]}
        for i in range(1, count + 1)]}
if '--version' in sys.argv:
    if config().get('rename_cwd_to'):
        pathlib.Path.cwd().rename(config()['rename_cwd_to'])
    print(config().get('version', '2.1.295') + ' (test agent)', flush=True)
    sys.exit(config().get('version_exit', 0))
for line in sys.stdin:
    log('requests.jsonl', line)
    message = json.loads(line)
    settings = config()
    if message.get('type') == 'control_request':
        request = message['request']
        if settings.get('hold_initialize') and request.get('subtype') == 'initialize':
            (root / 'initialize-entered').write_text('ready')
            while not (root / 'release-initialize').exists():
                time.sleep(0.01)
        response = {'request_id': message['request_id'], 'subtype': 'success', 'response': {}}
        if settings.get('fail_initialize'):
            response.update(subtype='error', error='test initialization failed')
        send({'type': 'control_response', 'response': response})
    elif message.get('type') == 'user':
        if settings.get('reply'):
            send({'type': 'assistant', 'message': {'id': 'm1', 'content': [{'type': 'text', 'text': settings['reply']}]}})
        send({'type': 'result', 'is_error': False})
    elif 'method' in message and 'id' in message:
        method = message['method']
        if settings.get('fail_method') == method:
            send({'id': message['id'], 'error': {'message': 'test ' + method + ' failed'}})
            continue
        if method == 'thread/fork':
            (root / 'fork-entered').write_text('ready')
            while config().get('hold_fork') and not (root / 'release-fork').exists():
                time.sleep(0.01)
            if settings.get('fail_fork'):
                send({'id': message['id'], 'error': {'message': 'test fork failed'}})
                continue
            if settings.get('timeout_fork'):
                continue
            result = {'thread': thread('fork', 1)}
        elif method == 'thread/read':
            result = {'thread': thread(message['params']['threadId'], 1)}
        elif method in ['thread/start', 'thread/resume']:
            if method == 'thread/start' and settings.get('hold_thread_start'):
                (root / 'thread-start-entered').write_text('ready')
                while not (root / 'release-thread-start').exists():
                    time.sleep(0.01)
            result = {'thread': thread(message.get('params', {}).get('threadId', 'fresh'), 0 if method == 'thread/start' else 2)}
        elif method == 'thread/list':
            result = {'data': [{'id': 'parent', 'name': 'Parent thread', 'updatedAt': 5}]}
        elif method == 'account/read':
            result = {'account': {}}
        elif method == 'turn/start':
            thread_id = message['params'].get('threadId', 'parent')
            send({'id': message['id'], 'result': {'turn': {'id': 't3'}}})
            send({'method': 'turn/started', 'params': {'threadId': thread_id, 'turn': {'id': 't3'}}})
            send({'method': 'item/started', 'params': {'threadId': thread_id, 'turnId': 't3',
                  'item': {'type': 'userMessage', 'id': 'u3', 'content': [{'type': 'text', 'text': 'next'}]}}})
            send({'method': 'turn/completed', 'params': {'threadId': thread_id, 'turn': {'id': 't3'}}})
            continue
        else:
            result = {}
        send({'id': message['id'], 'result': result})
"#;

/// Generous because waits for success end as soon as the condition holds; only tests that
/// exercise a timeout use a short one.
const SETTLE_DEADLINE: Duration = Duration::from_secs(120);

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + SETTLE_DEADLINE;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(10));
    }
}

struct Fixture {
    repositories: checkpoints::tests::Fixture,
    app: tauri::App<MockRuntime>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_history_timeout(SETTLE_DEADLINE)
    }

    fn with_history_timeout(history_timeout: Duration) -> Self {
        let mut repositories = checkpoints::tests::Fixture::new(2);
        repositories.folders = repositories
            .folders
            .iter()
            .map(|folder| canonical(folder))
            .collect();
        let agent = repositories.dir.join("agent with spaces.py");
        write_executable(&agent, AGENT);
        fs::write(repositories.dir.join("control.json"), "{}").unwrap();
        let home = repositories.dir.join("agent-state");
        let transcripts = home.join(".claude/projects/fixture");
        fs::create_dir_all(&transcripts).unwrap();
        fs::write(transcripts.join("parent.jsonl"), [
            json!({"type":"user", "uuid":"u1", "parentUuid":null, "cwd":repositories.folders[0], "message":{"content":"first"}}),
            json!({"type":"assistant", "uuid":"a1", "parentUuid":"u1", "message":{"id":"a1", "content":[{"type":"text", "text":"answer"}]}}),
            json!({"type":"user", "uuid":"u2", "parentUuid":"a1", "message":{"content":"second"}}),
        ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
        let before = repositories.store.capture(&repositories.folders).unwrap();
        repositories.store.bind("parent", "u1", &before).unwrap();
        fs::write(repositories.file(0, "file.txt"), "user baseline").unwrap();
        fs::write(repositories.file(0, "user.txt"), "untracked baseline").unwrap();
        let before = repositories.store.capture(&repositories.folders).unwrap();
        repositories.store.bind("parent", "u2", &before).unwrap();
        fs::write(repositories.file(0, "file.txt"), "agent changes").unwrap();
        fs::write(repositories.file(1, "file.txt"), "peer changes").unwrap();
        let agents = fixture_agents(&agent.to_string_lossy(), &home);
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = repositories
            .dir
            .join("app-data")
            .to_string_lossy()
            .into_owned();
        let app = mock_builder()
            .plugin(tauri_plugin_store::Builder::default().build())
            .invoke_handler(tauri::generate_handler![
                super::history::chat_history,
                super::history::chat_rewind_preview,
                super::chat_open,
                super::chat_send,
                super::chat_close
            ])
            .manage(ChatRegistry {
                history_timeout,
                ..Default::default()
            })
            .manage(agents)
            .build(context)
            .unwrap();
        assert_eq!(
            app.path().app_data_dir().unwrap(),
            repositories.dir.join("app-data")
        );
        for agent in ["claude", "codex", "opencode", "grok"] {
            conversation_store(app.handle())
                .unwrap()
                .remember(
                    "task",
                    agent,
                    Conversation {
                        conversation_id: "parent".into(),
                        cwd: repositories.folders[0].clone(),
                        fork: None,
                        written: false,
                    },
                )
                .unwrap();
        }
        Self { repositories, app }
    }

    fn agent(&self) -> String {
        self.repositories
            .dir
            .join("agent with spaces.py")
            .to_string_lossy()
            .into_owned()
    }

    fn logged(&self, name: &str) -> Vec<Value> {
        fs::read_to_string(self.repositories.dir.join(name))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn sessions(&self, agent: &str) -> Result<sessions::SessionList, String> {
        tauri::async_runtime::block_on(chat_sessions(
            self.app.handle().clone(),
            "task".into(),
            agent.into(),
            self.repositories.folders.clone(),
        ))
    }

    fn sign_in(&self, agent: &str) -> (Result<(), String>, Vec<String>) {
        let pages = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sent = pages.clone();
        let result = tauri::async_runtime::block_on(chat_sign_in(
            self.app.handle().clone(),
            agent.into(),
            self.repositories.folders.clone(),
            Channel::new(move |body| {
                sent.lock()
                    .unwrap()
                    .push(body.deserialize::<String>().unwrap());
                Ok(())
            }),
        ));
        let pages = pages.lock().unwrap().clone();
        (result, pages)
    }

    fn digest(&self, agent: &str, id: &str) -> Result<String, String> {
        tauri::async_runtime::block_on(chat_conversation_digest(
            self.app.handle().clone(),
            "task".into(),
            agent.into(),
            self.repositories.folders.clone(),
            id.into(),
        ))
    }

    fn rename(&self, agent: &str, id: &str, title: &str) -> Result<(), String> {
        tauri::async_runtime::block_on(chat_session_rename(
            self.app.handle().clone(),
            self.app.state(),
            "task".into(),
            agent.into(),
            self.repositories.folders.clone(),
            id.into(),
            title.into(),
            None,
        ))
    }

    fn archive(&self, agent: &str, id: &str) -> Result<(), String> {
        tauri::async_runtime::block_on(chat_session_archive(
            self.app.handle().clone(),
            self.app.state(),
            "task".into(),
            agent.into(),
            self.repositories.folders.clone(),
            id.into(),
        ))
    }

    fn settings(&self, settings: Value) {
        let temporary = self.repositories.dir.join("control.tmp");
        fs::write(&temporary, settings.to_string()).unwrap();
        fs::rename(temporary, self.repositories.dir.join("control.json")).unwrap();
    }

    fn wait_for_file(&self, name: &str) {
        wait_until(&format!("test agent did not reach {name}"), || {
            self.repositories.dir.join(name).exists()
        });
    }

    fn open(&self, agent: &str, mode: OpenMode) -> Result<ChatSnapshot, String> {
        tauri::async_runtime::block_on(chat_open(
            self.app.handle().clone(),
            self.app.state(),
            "task".into(),
            agent.into(),
            self.repositories.folders.clone(),
            mode,
            None,
            None,
            None,
            Channel::new(|_| Ok(())),
            None,
            None,
        ))?;
        let mut started = None;
        wait_until("test agent did not initialize", || {
            let snapshot = self.snapshot(agent);
            let done = snapshot.status != ChatStatus::Starting;
            started = Some(snapshot);
            done
        });
        Ok(started.unwrap())
    }

    fn snapshot(&self, agent: &str) -> ChatSnapshot {
        self.app
            .state::<ChatRegistry>()
            .with_session("task", agent, |session| {
                Ok(session.shared.lock().unwrap().snapshot.clone())
            })
            .unwrap()
    }

    fn preview(&self, agent: &str, item: &str) -> Result<checkpoints::RewindPreview, String> {
        chat_rewind_preview(
            self.app.state(),
            "task".into(),
            agent.into(),
            self.snapshot(agent).generation,
            item.into(),
            None,
        )
    }

    fn apply(
        &self,
        agent: &str,
        item: &str,
        action: HistoryAction,
        token: Option<String>,
    ) -> Result<(), String> {
        apply(self.app.handle(), agent, item, action, token)
    }
}

fn apply(
    app: &AppHandle<MockRuntime>,
    agent: &str,
    item: &str,
    action: HistoryAction,
    token: Option<String>,
) -> Result<(), String> {
    let generation = app
        .state::<ChatRegistry>()
        .with_session("task", agent, |session| {
            Ok(session.shared.lock().unwrap().snapshot.generation)
        })?;
    tauri::async_runtime::block_on(chat_history(
        app.clone(),
        app.state(),
        "task".into(),
        agent.into(),
        generation,
        item.into(),
        action,
        token,
        None,
    ))
}

/// Claude and Codex run `program`; OpenCode runs the `opencode` next to it, if a test adds one.
fn fixture_agents(program: &str, home: &std::path::Path) -> Agents {
    let opencode = home.with_file_name("opencode");
    let grok = home.with_file_name("grok");
    Agents::with_adapters(vec![
        std::sync::Arc::new(Claude::new(program, Some(home.to_path_buf()))),
        std::sync::Arc::new(Codex::new(
            program,
            Some(home.to_path_buf()),
            Some(home.join(".codex")),
        )),
        std::sync::Arc::new(OpenCode::new(opencode.to_string_lossy(), None)),
        std::sync::Arc::new(Grok::new(grok.to_string_lossy(), None)),
    ])
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.app.state::<ChatRegistry>().shutdown_all();
    }
}

#[test]
fn claude_history_code_restores_all_repositories_and_preserves_original_conversations() {
    restores_all_repositories_and_preserves_original_conversations("claude", HistoryAction::Code);
}

#[test]
fn claude_history_conversation_restores_all_repositories_and_preserves_original_conversations() {
    restores_all_repositories_and_preserves_original_conversations(
        "claude",
        HistoryAction::Conversation,
    );
}

#[test]
fn claude_history_both_restores_all_repositories_and_preserves_original_conversations() {
    restores_all_repositories_and_preserves_original_conversations("claude", HistoryAction::Both);
}

#[test]
fn codex_history_code_restores_all_repositories_and_preserves_original_conversations() {
    restores_all_repositories_and_preserves_original_conversations("codex", HistoryAction::Code);
}

#[test]
fn codex_history_conversation_restores_all_repositories_and_preserves_original_conversations() {
    restores_all_repositories_and_preserves_original_conversations(
        "codex",
        HistoryAction::Conversation,
    );
}

#[test]
fn codex_history_both_restores_all_repositories_and_preserves_original_conversations() {
    restores_all_repositories_and_preserves_original_conversations("codex", HistoryAction::Both);
}

fn restores_all_repositories_and_preserves_original_conversations(
    agent: &str,
    action: HistoryAction,
) {
    let fixture = Fixture::new();
    assert_eq!(
        fixture.open(agent, OpenMode::Restart).unwrap().status,
        ChatStatus::Idle
    );
    let source = conversation_store(fixture.app.handle())
        .unwrap()
        .get("task", agent, &fixture.repositories.folders[0])
        .unwrap();
    let original = fs::read(
        fixture
            .repositories
            .dir
            .join("agent-state/.claude/projects/fixture/parent.jsonl"),
    )
    .unwrap();
    let preview = fixture.preview(agent, "u2").unwrap();
    assert_eq!(preview.files.len(), 2);
    fixture
        .apply(agent, "u2", action, Some(preview.token))
        .unwrap();
    let current = fixture.snapshot(agent);
    if action == HistoryAction::Code {
        assert_eq!(
            current
                .items
                .iter()
                .filter(|item| item.kind == model::ItemKind::User)
                .count(),
            2
        );
    } else {
        assert_eq!(
            current
                .items
                .iter()
                .filter(|item| item.kind == model::ItemKind::User)
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["u1"]
        );
        let store = conversation_store(fixture.app.handle()).unwrap();
        assert_ne!(
            store.get("task", agent, &fixture.repositories.folders[0]),
            Some(source)
        );
        if agent == "claude" {
            let reopened = fixture.open(agent, OpenMode::Restart).unwrap();
            assert_eq!(reopened.status, ChatStatus::Idle);
            assert!(reopened.items.iter().any(|item| item.id == "u1"));
        }
    }
    let contents = fs::read(fixture.repositories.file(0, "file.txt")).unwrap();
    if action == HistoryAction::Conversation {
        assert_eq!(contents, b"agent changes");
    } else {
        assert_eq!(contents, b"user baseline");
        assert_eq!(
            fs::read(fixture.repositories.file(1, "file.txt")).unwrap(),
            b"original"
        );
    }
    assert_eq!(
        fs::read(fixture.repositories.file(0, "user.txt")).unwrap(),
        b"untracked baseline"
    );
    assert_eq!(
        fs::read(
            fixture
                .repositories
                .dir
                .join("agent-state/.claude/projects/fixture/parent.jsonl")
        )
        .unwrap(),
        original
    );
}

#[test]
fn history_errors_leave_files_and_conversation_unchanged_and_release_the_lock() {
    let fixture = Fixture::new();
    fixture.open("codex", OpenMode::Restart).unwrap();
    assert!(fixture.preview("codex", "unknown").is_err());
    assert!(fixture
        .apply("codex", "u2", HistoryAction::Code, None)
        .is_err());
    let preview = fixture.preview("codex", "u2").unwrap();
    fs::write(
        fixture.repositories.file(0, "late.txt"),
        "user edit after preview",
    )
    .unwrap();
    assert!(fixture
        .apply("codex", "u2", HistoryAction::Code, Some(preview.token))
        .unwrap_err()
        .contains("Files changed"));
    fixture.settings(json!({"fail_fork": true}));
    assert!(fixture
        .apply("codex", "u2", HistoryAction::Conversation, None)
        .unwrap_err()
        .contains("test fork failed"));
    assert_eq!(fixture.snapshot("codex").status, ChatStatus::Idle);
    assert_eq!(
        fs::read(fixture.repositories.file(0, "file.txt")).unwrap(),
        b"agent changes"
    );
    assert_eq!(
        fs::read(fixture.repositories.file(0, "late.txt")).unwrap(),
        b"user edit after preview"
    );
}

#[test]
fn a_fork_that_never_answers_times_out_and_leaves_files_unchanged() {
    let fixture = Fixture::with_history_timeout(Duration::from_millis(300));
    fixture.open("codex", OpenMode::Restart).unwrap();
    fixture.settings(json!({"timeout_fork": true}));
    assert!(fixture
        .apply("codex", "u2", HistoryAction::Conversation, None)
        .unwrap_err()
        .contains("Timed out"));
    assert!(!fixture.snapshot("codex").status.is_live());
    assert_eq!(
        fs::read(fixture.repositories.file(0, "file.txt")).unwrap(),
        b"agent changes"
    );
}

#[test]
fn restoring_shared_files_requires_every_overlapping_agent_to_be_idle() {
    let fixture = Fixture::new();
    fixture.open("codex", OpenMode::Restart).unwrap();
    fixture.open("claude", OpenMode::Restart).unwrap();
    let registry = fixture.app.state::<ChatRegistry>();
    let peer = registry
        .with_session("task", "claude", |session| Ok(session.shared.clone()))
        .unwrap();
    peer.lock().unwrap().snapshot.status = ChatStatus::Busy;
    let preview = fixture.preview("codex", "u2").unwrap();
    assert!(fixture
        .apply("codex", "u2", HistoryAction::Both, Some(preview.token))
        .unwrap_err()
        .contains("Stop claude"));
    peer.lock().unwrap().snapshot.status = ChatStatus::Idle;
    peer.lock().unwrap().history_busy = true;
    let preview = fixture.preview("codex", "u2").unwrap();
    assert!(fixture
        .apply("codex", "u2", HistoryAction::Code, Some(preview.token))
        .is_err());
    peer.lock().unwrap().history_busy = false;
    let preview = fixture.preview("codex", "u2").unwrap();
    fixture
        .apply("codex", "u2", HistoryAction::Code, Some(preview.token))
        .unwrap();
    assert!(!peer.lock().unwrap().history_busy);
    assert_eq!(peer.lock().unwrap().snapshot.status, ChatStatus::Idle);
    peer.lock().unwrap().turns = Default::default();
    let preview = fixture.preview("codex", "u2").unwrap();
    fixture
        .apply("codex", "u2", HistoryAction::Code, Some(preview.token))
        .unwrap();
}

#[test]
fn edits_during_a_fork_abort_restoration_and_keep_the_new_user_contents() {
    let fixture = Fixture::new();
    fixture.open("codex", OpenMode::Restart).unwrap();
    let preview = fixture.preview("codex", "u2").unwrap();
    fixture.settings(json!({"hold_fork":true}));
    thread::scope(|scope| {
        let app = fixture.app.handle().clone();
        let action = scope.spawn(move || {
            apply(
                &app,
                "codex",
                "u2",
                HistoryAction::Both,
                Some(preview.token),
            )
        });
        fixture.wait_for_file("fork-entered");
        assert!(tauri::async_runtime::block_on(chat_send(
            fixture.app.handle().clone(),
            "task".into(),
            "codex".into(),
            "blocked".into(),
            None,
            None
        ))
        .is_err());
        let blocked =
            fixture
                .app
                .state::<ChatRegistry>()
                .with_session("task", "codex", |session| {
                    session.with_provider(|provider, _, out| provider.send("blocked", &[], out))
                });
        assert!(blocked.unwrap_err().contains("in progress"));
        fs::write(fixture.repositories.file(0, "file.txt"), "late user edit").unwrap();
        fs::write(fixture.repositories.dir.join("release-fork"), "release").unwrap();
        assert!(action
            .join()
            .unwrap()
            .unwrap_err()
            .contains("Conversation forked, but code"));
    });
    assert_eq!(
        fs::read(fixture.repositories.file(0, "file.txt")).unwrap(),
        b"late user edit"
    );
    assert!(fixture
        .app
        .state::<ChatRegistry>()
        .with_session("task", "codex", |session| Ok(!session
            .shared
            .lock()
            .unwrap()
            .history_busy))
        .unwrap());
}

#[test]
fn closing_the_source_during_a_fork_does_not_reinsert_the_session() {
    let fixture = Fixture::new();
    fixture.open("codex", OpenMode::Restart).unwrap();
    fixture.settings(json!({"hold_fork":true}));
    thread::scope(|scope| {
        let app = fixture.app.handle().clone();
        let action =
            scope.spawn(move || apply(&app, "codex", "u2", HistoryAction::Conversation, None));
        fixture.wait_for_file("fork-entered");
        let removed = fixture
            .app
            .state::<ChatRegistry>()
            .remove("task", "codex")
            .unwrap();
        fs::write(fixture.repositories.dir.join("release-fork"), "release").unwrap();
        assert!(action
            .join()
            .unwrap()
            .unwrap_err()
            .contains("closed during"));
        removed.terminate();
    });
    assert!(fixture
        .app
        .state::<ChatRegistry>()
        .sessions
        .lock()
        .unwrap()
        .0
        .is_empty());
}

#[test]
fn claude_fork_launch_errors_preserve_the_source_and_release_the_history_lock() {
    let fixture = Fixture::new();
    fixture.open("claude", OpenMode::Restart).unwrap();
    for settings in [
        json!({"version":"2.1.294"}),
        json!({"version_exit":1}),
        json!({"fail_initialize":true}),
    ] {
        fixture.settings(settings);
        assert!(fixture
            .apply("claude", "u2", HistoryAction::Conversation, None)
            .is_err());
        assert_eq!(fixture.snapshot("claude").status, ChatStatus::Idle);
        assert!(fixture
            .snapshot("claude")
            .items
            .iter()
            .any(|item| item.id == "u2"));
        assert!(fixture
            .app
            .state::<ChatRegistry>()
            .with_session("task", "claude", |session| Ok(!session
                .shared
                .lock()
                .unwrap()
                .history_busy))
            .unwrap());
    }
    fixture.settings(json!({}));
    fs::remove_file(
        fixture
            .repositories
            .dir
            .join("agent-state/.claude/projects/fixture/parent.jsonl"),
    )
    .unwrap();
    assert!(fixture
        .apply("claude", "u2", HistoryAction::Conversation, None)
        .unwrap_err()
        .contains("transcript is unavailable"));
    assert!(claude::history(None, &fixture.repositories.folders[0], "missing").is_empty());
}

#[test]
fn closing_the_source_while_claude_initializes_cleans_up_the_replacement() {
    let fixture = Fixture::new();
    fixture.open("claude", OpenMode::Restart).unwrap();
    fixture.settings(json!({"hold_initialize":true}));
    thread::scope(|scope| {
        let app = fixture.app.handle().clone();
        let action =
            scope.spawn(move || apply(&app, "claude", "u2", HistoryAction::Conversation, None));
        fixture.wait_for_file("initialize-entered");
        let removed = fixture
            .app
            .state::<ChatRegistry>()
            .remove("task", "claude")
            .unwrap();
        fs::write(
            fixture.repositories.dir.join("release-initialize"),
            "release",
        )
        .unwrap();
        assert!(action
            .join()
            .unwrap()
            .unwrap_err()
            .contains("closed during"));
        removed.terminate();
    });
    assert!(fixture
        .app
        .state::<ChatRegistry>()
        .sessions
        .lock()
        .unwrap()
        .0
        .is_empty());
}

#[test]
fn failure_to_save_a_claude_fork_keeps_the_source_and_reports_recovery() {
    let fixture = Fixture::new();
    fixture.open("claude", OpenMode::Restart).unwrap();
    let preview = fixture.preview("claude", "u2").unwrap();
    let store = fixture
        .app
        .path()
        .app_data_dir()
        .unwrap()
        .join("chat-conversations.json");
    fs::remove_file(&store).unwrap();
    fs::create_dir(&store).unwrap();
    let error = fixture
        .apply("claude", "u2", HistoryAction::Both, Some(preview.token))
        .unwrap_err();
    assert!(error.contains("Could not save the fork"));
    assert!(error.contains("Recovery checkpoint"));
    assert!(fixture
        .snapshot("claude")
        .items
        .iter()
        .any(|item| item.id == "u2"));
    assert_eq!(
        fs::read(fixture.repositories.file(0, "file.txt")).unwrap(),
        b"user baseline"
    );
}

#[test]
fn commands_refuse_missing_sessions_missing_checkpoints_and_unknown_agents() {
    let fixture = Fixture::new();
    assert!(tauri::async_runtime::block_on(chat_history(
        fixture.app.handle().clone(),
        fixture.app.state(),
        "missing".into(),
        "codex".into(),
        1,
        "u1".into(),
        HistoryAction::Conversation,
        None,
        None
    ))
    .unwrap_err()
    .contains("No chat session"));
    fixture.open("codex", OpenMode::Restart).unwrap();
    tauri::async_runtime::block_on(chat_send(
        fixture.app.handle().clone(),
        "task".into(),
        "codex".into(),
        "next".into(),
        None,
        None,
    ))
    .unwrap();
    wait_until("codex did not settle", || {
        fixture.snapshot("codex").status == ChatStatus::Idle
    });
    let registry = fixture.app.state::<ChatRegistry>();
    let shared = registry
        .with_session("task", "codex", |session| Ok(session.shared.clone()))
        .unwrap();
    shared.lock().unwrap().snapshot.items[0].checkpoint = None;
    assert!(fixture
        .preview("codex", "u1")
        .unwrap_err()
        .contains("No code checkpoint"));
    shared.lock().unwrap().turns.disable_checkpoints();
    assert!(fixture
        .preview("codex", "u2")
        .unwrap_err()
        .contains("unavailable"));
    let session = registry.remove("task", "codex").unwrap();
    registry.sessions.lock().unwrap().insert(
        "other".into(),
        ChatOwner {
            task_id: "task".into(),
            agent: "other".into(),
            tab: None,
            origin: ChatOrigin::User,
        },
        session,
    );
    assert!(fixture
        .apply("other", "u2", HistoryAction::Conversation, None)
        .unwrap_err()
        .contains("Unknown agent"));
}

#[test]
fn a_fork_before_the_first_claude_message_starts_an_empty_conversation() {
    let fixture = Fixture::new();
    fixture.open("claude", OpenMode::Restart).unwrap();
    fixture
        .apply("claude", "u1", HistoryAction::Conversation, None)
        .unwrap();
    assert!(fixture.snapshot("claude").items.is_empty());
    assert_eq!(
        fs::read(fixture.repositories.file(0, "file.txt")).unwrap(),
        b"agent changes"
    );
}

#[test]
fn edits_during_claude_initialization_abort_restore_and_keep_the_source() {
    let fixture = Fixture::new();
    fixture.open("claude", OpenMode::Restart).unwrap();
    let preview = fixture.preview("claude", "u2").unwrap();
    fixture.settings(json!({"hold_initialize":true}));
    thread::scope(|scope| {
        let app = fixture.app.handle().clone();
        let action = scope.spawn(move || {
            apply(
                &app,
                "claude",
                "u2",
                HistoryAction::Both,
                Some(preview.token),
            )
        });
        fixture.wait_for_file("initialize-entered");
        fs::write(fixture.repositories.file(0, "file.txt"), "late user edit").unwrap();
        fs::write(
            fixture.repositories.dir.join("release-initialize"),
            "release",
        )
        .unwrap();
        assert!(action
            .join()
            .unwrap()
            .unwrap_err()
            .contains("Files changed"));
    });
    assert!(fixture
        .snapshot("claude")
        .items
        .iter()
        .any(|item| item.id == "u2"));
    assert_eq!(
        fs::read(fixture.repositories.file(0, "file.txt")).unwrap(),
        b"late user edit"
    );
}

#[test]
fn failed_checkpoint_copy_terminates_the_new_claude_session() {
    let fixture = Fixture::new();
    fixture.open("claude", OpenMode::Restart).unwrap();
    let directory = fixture.repositories.dir.join("app-data/chat-checkpoints");
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o555)).unwrap();
    let result = fixture.apply("claude", "u2", HistoryAction::Conversation, None);
    fs::set_permissions(directory, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(result.is_err());
    assert!(fixture
        .snapshot("claude")
        .items
        .iter()
        .any(|item| item.id == "u2"));
}

#[test]
fn turn_checkpoints_are_copied_to_the_new_claude_conversation() {
    let fixture = Fixture::new();
    let before = fixture.repositories.store.find("parent", "u1").unwrap();
    let turn = checkpoints::TurnCheckpoints {
        before: before.clone(),
        after: before,
    };
    fixture
        .repositories
        .store
        .bind_turn("parent", "u1", &turn)
        .unwrap();
    fixture.open("claude", OpenMode::Restart).unwrap();
    fixture
        .apply("claude", "u2", HistoryAction::Conversation, None)
        .unwrap();
    let pastes = fixture
        .app
        .path()
        .app_data_dir()
        .unwrap()
        .join("chat-pastes/task");
    let fork_argv = fixture.logged("argv.jsonl").pop().unwrap();
    assert!(fork_argv
        .as_array()
        .unwrap()
        .windows(2)
        .any(|pair| pair == [json!("--add-dir"), json!(pastes)]));
    let fork = conversation_store(fixture.app.handle())
        .unwrap()
        .get("task", "claude", &fixture.repositories.folders[0])
        .unwrap();
    assert_eq!(
        fixture.repositories.store.find_turn(&fork, "u1"),
        Some(turn)
    );
    fs::write(
        fixture
            .repositories
            .dir
            .join("agent-state/.claude/projects/fixture")
            .join(format!("{fork}.jsonl")),
        json!({"type":"user", "uuid":"u1", "message":{"content":"first"}}).to_string(),
    )
    .unwrap();
    let reopened = fixture.open("claude", OpenMode::Restart).unwrap();
    assert_eq!(
        reopened
            .items
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        ["u1"]
    );
}

#[test]
fn codex_store_errors_are_reported_after_a_successful_protocol_fork() {
    let fixture = Fixture::new();
    fixture.open("codex", OpenMode::Restart).unwrap();
    let store = fixture
        .app
        .path()
        .app_data_dir()
        .unwrap()
        .join("chat-conversations.json");
    fs::remove_file(&store).unwrap();
    fs::create_dir(&store).unwrap();
    assert!(fixture
        .apply("codex", "u2", HistoryAction::Conversation, None)
        .is_err());
    assert_eq!(fixture.snapshot("codex").status, ChatStatus::Idle);
    assert!(fixture
        .snapshot("codex")
        .items
        .iter()
        .all(|item| item.id != "u2"));
    assert_eq!(
        fs::read(fixture.repositories.file(0, "file.txt")).unwrap(),
        b"agent changes"
    );
}

#[test]
fn missing_executables_fail_and_pinned_codex_launches_keep_the_requested_thread() {
    let fixture = Fixture::new();
    let request = |resume: Option<&str>| ChatRequest {
        cwd: fixture.repositories.folders[0].clone(),
        extra_dirs: Vec::new(),
        resume: resume.map(String::from),
        pinned: resume.is_some(),
        fork: None,
        handoff: None,
        permission: Default::default(),
        output_schema: None,
        name: None,
    };
    let missing = Codex::new("/missing-test-agent", None, None);
    assert!(missing.chat_launch(request(None)).is_err());
    let launched = fixture
        .app
        .state::<Agents>()
        .get("codex")
        .unwrap()
        .chat_launch(request(Some("parent")))
        .unwrap();
    let setup = SessionSetup {
        agent: "codex".into(),
        generation: 1,
        turns: Default::default(),
        remember: Arc::new(drop),
        notify: Arc::new(|_| {}),
        pending_resolution: None,
        questions: None,
        idle: None,
    };
    let session = ChatSession::spawn(launched.command, launched.provider, setup).unwrap();
    wait_until("pinned codex did not start", || {
        session.status() != ChatStatus::Starting
    });
    assert_eq!(session.status(), ChatStatus::Idle);
    assert_eq!(
        session.shared.lock().unwrap().turns.conversation(),
        Some("parent")
    );
    session.terminate();
}

#[test]
fn history_commands_run_through_tauri_ipc_and_task_close_removes_the_saved_mapping() {
    let fixture = Fixture::new();
    fixture.open("codex", OpenMode::Restart).unwrap();
    let sessions = chat_list(fixture.app.state());
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].owner.agent, "codex");
    assert_eq!(sessions[0].owner.origin, ChatOrigin::User);
    let view = tauri::WebviewWindowBuilder::new(&fixture.app, "main", Default::default())
        .build()
        .unwrap();
    fixture.settings(json!({"hold_fork":true}));
    let generation = fixture.snapshot("codex").generation;
    let response = thread::scope(|scope| {
        let worker_view = view.clone();
        let request = scope.spawn(move || tauri::test::get_ipc_response(
        &worker_view,
        tauri::webview::InvokeRequest {
            cmd: "chat_history".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(
                json!({"taskId":"task", "agent":"codex", "generation":generation, "itemId":"u2", "action":"conversation"}),
            ),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.into(),
        },
    ));
        fixture.wait_for_file("fork-entered");
        fs::write(fixture.repositories.dir.join("release-fork"), "release").unwrap();
        request.join().unwrap()
    });
    assert!(response.is_ok());
    assert_eq!(
        fixture
            .snapshot("codex")
            .items
            .iter()
            .filter(|item| item.kind == model::ItemKind::User)
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        ["u1"]
    );
    for body in [
        json!({"taskId":"task", "agent":"codex", "generation":"invalid", "itemId":"u2", "action":"conversation"}),
        json!({"taskId":"missing", "agent":"codex", "generation":1, "itemId":"u2", "action":"conversation"}),
    ] {
        assert!(tauri::test::get_ipc_response(
            &view,
            tauri::webview::InvokeRequest {
                cmd: "chat_history".into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: "http://tauri.localhost".parse().unwrap(),
                body: tauri::ipc::InvokeBody::Json(body),
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.into(),
            }
        )
        .is_err());
    }
    tauri::async_runtime::block_on(chat_close(
        fixture.app.handle().clone(),
        fixture.app.state(),
        "task".into(),
    ))
    .unwrap();
    assert!(chat_list(fixture.app.state()).is_empty());
    assert!(conversation_store(fixture.app.handle())
        .unwrap()
        .get("task", "codex", &fixture.repositories.folders[0])
        .is_none());
}

#[test]
fn disappearing_worktrees_abort_the_new_claude_process_without_replacing_the_source() {
    let fixture = Fixture::new();
    fixture.open("claude", OpenMode::Restart).unwrap();
    let moved = fixture.repositories.dir.join("moved-repository");
    fixture.settings(json!({"rename_cwd_to":moved}));
    let result = fixture.apply("claude", "u2", HistoryAction::Conversation, None);
    fs::rename(moved, &fixture.repositories.folders[0]).unwrap();
    assert!(result.is_err());
    assert_eq!(fixture.snapshot("claude").status, ChatStatus::Idle);
    assert!(fixture
        .snapshot("claude")
        .items
        .iter()
        .any(|item| item.id == "u2"));
}

#[test]
fn task_close_retains_a_mapping_if_the_auxiliary_cleanup_cannot_be_written() {
    let fixture = Fixture::new();
    fixture.open("codex", OpenMode::Restart).unwrap();
    let directory = fixture.app.path().app_data_dir().unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o555)).unwrap();
    tauri::async_runtime::block_on(chat_close(
        fixture.app.handle().clone(),
        fixture.app.state(),
        "task".into(),
    ))
    .unwrap();
    fs::set_permissions(directory, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(chat_list(fixture.app.state()).is_empty());
    assert!(conversation_store(fixture.app.handle())
        .unwrap()
        .get("task", "codex", &fixture.repositories.folders[0])
        .is_some());
}

#[test]
fn codex_model_selection_survives_fresh_sessions_and_is_persisted_on_disk() {
    let fixture = Fixture::new();
    assert!(preferences::load(fixture.app.handle(), "codex")
        .unwrap()
        .is_none());
    fixture.open("codex", OpenMode::Fresh).unwrap();
    for setting in [
        ChatSetting::Model("economical".into()),
        ChatSetting::Effort("low".into()),
    ] {
        tauri::async_runtime::block_on(chat_configure(
            fixture.app.handle().clone(),
            "task".into(),
            "codex".into(),
            setting,
            None,
        ))
        .unwrap();
    }
    let path = fixture
        .app
        .path()
        .app_data_dir()
        .unwrap()
        .join("chat-preferences.json");
    let saved: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(
        saved["codex"],
        json!({ "model": "economical", "effort": "low" })
    );
    let snapshot = fixture.open("codex", OpenMode::Fresh).unwrap();
    assert_eq!(snapshot.controls.model.as_deref(), Some("economical"));
    assert_eq!(snapshot.controls.effort.as_deref(), Some("low"));
    assert_eq!(snapshot.controls.mode.as_deref(), Some("auto"));
}

#[test]
fn claude_remembers_its_own_model_and_effort_between_chats() {
    let fixture = Fixture::new();
    preferences::save(
        fixture.app.handle(),
        "codex",
        &model::ChatControls {
            model: Some("economical".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let snapshot = fixture.open("claude", OpenMode::Fresh).unwrap();
    assert_eq!(snapshot.controls.model, None);

    for setting in [
        ChatSetting::Model("sonnet".into()),
        ChatSetting::Effort("low".into()),
    ] {
        tauri::async_runtime::block_on(chat_configure(
            fixture.app.handle().clone(),
            "task".into(),
            "claude".into(),
            setting,
            None,
        ))
        .unwrap();
    }

    let snapshot = fixture.open("claude", OpenMode::Fresh).unwrap();
    assert_eq!(snapshot.controls.model.as_deref(), Some("sonnet"));
    assert_eq!(snapshot.controls.effort.as_deref(), Some("low"));
    let codex = fixture.open("codex", OpenMode::Fresh).unwrap();
    assert_eq!(codex.controls.model.as_deref(), Some("economical"));
    assert_eq!(codex.controls.effort, None);
}

#[test]
fn codex_model_selection_ignores_malformed_values_and_reports_save_failures() {
    use tauri_plugin_store::StoreExt;

    let fixture = Fixture::new();
    let store = fixture
        .app
        .store_builder("chat-preferences.json")
        .disable_auto_save()
        .build()
        .unwrap();
    for malformed in [
        Value::Null,
        json!({}),
        json!({ "model": " " }),
        json!({ "model": 42 }),
    ] {
        store.set("codex", malformed);
        assert!(preferences::load(fixture.app.handle(), "codex")
            .unwrap()
            .is_none());
    }
    fixture.open("codex", OpenMode::Fresh).unwrap();
    let path = fixture
        .app
        .path()
        .app_data_dir()
        .unwrap()
        .join("chat-preferences.json");
    fs::create_dir_all(path).unwrap();
    let error = tauri::async_runtime::block_on(chat_configure(
        fixture.app.handle().clone(),
        "task".into(),
        "codex".into(),
        ChatSetting::Model("economical".into()),
        None,
    ))
    .unwrap_err();
    assert!(error.contains("Could not remember the model selection"));
    assert_eq!(
        fixture.snapshot("codex").controls.model.as_deref(),
        Some("economical")
    );
    assert_eq!(store.get("codex"), Some(json!({ "model": 42 })));
    store.delete("codex");
    assert!(tauri::async_runtime::block_on(chat_configure(
        fixture.app.handle().clone(),
        "task".into(),
        "codex".into(),
        ChatSetting::Effort("low".into()),
        None,
    ))
    .is_err());
    assert!(store.get("codex").is_none());
}

#[test]
fn codex_model_selection_load_failure_does_not_prevent_opening_a_chat() {
    use tauri_plugin_store::{Store, StoreExt};

    let fixture = Fixture::new();
    let store = fixture.app.store("chat-preferences.json").unwrap();
    let mut resources = fixture.app.resources_table();
    let id = resources
        .names()
        .find_map(|(id, _)| resources.get::<Store<MockRuntime>>(id).ok().map(|_| id))
        .unwrap();
    resources.take::<Store<MockRuntime>>(id).unwrap();
    drop(resources);
    assert!(preferences::load(fixture.app.handle(), "codex").is_err());
    assert_eq!(
        fixture.open("codex", OpenMode::Fresh).unwrap().status,
        ChatStatus::Idle
    );
    drop(store);
}

#[test]
fn fresh_codex_sessions_start_without_reusing_the_saved_conversation() {
    let fixture = Fixture::new();
    let snapshot = fixture.open("codex", OpenMode::Fresh).unwrap();
    assert_eq!(snapshot.status, ChatStatus::Idle);
    assert!(snapshot.items.is_empty());
    assert_eq!(
        conversation_store(fixture.app.handle())
            .unwrap()
            .get("task", "codex", &fixture.repositories.folders[0])
            .as_deref(),
        Some("fresh")
    );
}

#[test]
fn pending_claude_forks_remain_saved_when_the_resume_launch_fails() {
    let fixture = Fixture::new();
    fixture.open("claude", OpenMode::Restart).unwrap();
    fixture
        .apply("claude", "u2", HistoryAction::Conversation, None)
        .unwrap();
    let original = conversation_store(fixture.app.handle())
        .unwrap()
        .entry("task", "claude", &fixture.repositories.folders[0])
        .unwrap();
    fixture.settings(json!({"version":"2.1.294"}));
    assert!(fixture
        .open("claude", OpenMode::Restart)
        .unwrap_err()
        .contains("verified Claude Code"));
    assert_eq!(
        conversation_store(fixture.app.handle()).unwrap().entry(
            "task",
            "claude",
            &fixture.repositories.folders[0]
        ),
        Some(original)
    );
}

#[test]
fn change_commands_read_turn_checkpoints_of_the_open_conversation() {
    let fixture = Fixture::new();
    let store = &fixture.repositories.store;
    let turn = checkpoints::TurnCheckpoints {
        before: store.find("parent", "u1").unwrap(),
        after: store.find("parent", "u2").unwrap(),
    };
    store.bind_turn("parent", "u1", &turn).unwrap();
    let changes = |task: &str| {
        tauri::async_runtime::block_on(super::changes::chat_changes(
            fixture.app.state(),
            task.into(),
            "codex".into(),
            None,
        ))
    };
    let file_diff = || {
        tauri::async_runtime::block_on(super::changes::chat_file_diff(
            fixture.app.state(),
            "task".into(),
            "codex".into(),
            turn.before.clone(),
            turn.after.clone(),
            fixture.repositories.folders[0].clone(),
            "file.txt".into(),
            None,
            None,
        ))
    };
    let reviewed = || {
        tauri::async_runtime::block_on(super::changes::chat_reviewed_files(
            fixture.app.state(),
            "task".into(),
            "codex".into(),
            None,
        ))
    };
    let mark_reviewed = |key: &str| {
        tauri::async_runtime::block_on(super::changes::chat_set_file_reviewed(
            fixture.app.state(),
            "task".into(),
            "codex".into(),
            None,
            key.into(),
            true,
        ))
    };
    assert!(changes("missing").unwrap_err().contains("No chat session"));
    assert!(reviewed().unwrap_err().contains("No chat session"));
    fixture.open("codex", OpenMode::Restart).unwrap();
    assert_eq!(
        mark_reviewed("file")
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        ["file"]
    );
    assert!(reviewed().unwrap().contains("file"));

    let result = changes("task").unwrap();

    assert_eq!(result.turns.len(), 1);
    assert_eq!(result.turns[0].items, ["u1"]);
    assert_eq!(
        result
            .conversation
            .unwrap()
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        ["file.txt", "user.txt"]
    );
    let diff = file_diff().unwrap();
    assert_eq!(
        (diff.before, diff.after),
        (
            Some(super::changes::FileContent::Text {
                text: "original".into()
            }),
            Some(super::changes::FileContent::Text {
                text: "user baseline".into()
            })
        )
    );
    fixture
        .app
        .state::<ChatRegistry>()
        .with_session("task", "codex", |session| {
            session.shared.lock().unwrap().turns.disable_checkpoints();
            Ok(())
        })
        .unwrap();
    assert_eq!(
        changes("task").unwrap(),
        super::changes::ChatChanges::default()
    );
    assert!(file_diff().unwrap_err().contains("unavailable"));
    assert!(mark_reviewed("file")
        .unwrap_err()
        .contains("no checkpoints"));
}

#[test]
fn user_messages_name_what_an_open_chat_can_go_back_to() {
    let fixture = Fixture::new();
    let messages = || {
        chat_user_messages(
            fixture.app.state(),
            "task".into(),
            "claude".into(),
            Some(tabs::MAIN_TAB.into()),
        )
        .map(|messages| serde_json::to_value(messages).unwrap())
    };
    assert_eq!(messages().unwrap_err(), "No chat session for this task");
    let snapshot = fixture.open("claude", OpenMode::Attach).unwrap();
    assert_eq!(
        messages().unwrap(),
        json!({
            "generation": snapshot.generation,
            "messages": [
                {"id": "u1", "text": "first", "restoresCode": true},
                {"id": "u2", "text": "second", "restoresCode": true},
            ],
        })
    );
}

#[test]
fn codex_catalogue_lists_renames_and_archives_over_the_app_server() {
    let fixture = Fixture::new();
    let list = fixture.sessions("codex").unwrap();
    assert_eq!(
        (list.sessions[0].title.as_str(), list.sessions[0].current),
        ("Parent thread", true)
    );
    assert!(list.can_rename && list.can_archive);
    fixture.rename("codex", "parent", "  Renamed  ").unwrap();
    fixture.archive("codex", "older").unwrap();
    assert!(fixture
        .archive("codex", "parent")
        .unwrap_err()
        .contains("cannot be archived"));
    let requests = fixture.logged("requests.jsonl");
    let call = |method: &str| {
        requests
            .iter()
            .find(|request| request["method"] == method)
            .unwrap()["params"]
            .clone()
    };
    assert_eq!(call("initialize")["clientInfo"]["name"], "worktreemanager");
    assert_eq!(call("thread/list")["limit"], 50);
    assert_eq!(
        call("thread/name/set"),
        json!({"threadId":"parent", "name":"Renamed"})
    );
    assert_eq!(call("thread/archive"), json!({"threadId":"older"}));
    fixture.settings(json!({"fail_method":"thread/list"}));
    assert_eq!(
        fixture.sessions("codex").unwrap_err(),
        "test thread/list failed"
    );
}

#[test]
fn agents_that_sign_in_from_their_own_cli_refuse_to_sign_in() {
    let fixture = Fixture::new();
    assert_eq!(
        fixture.sign_in("codex"),
        (
            Err("This agent signs in from its own CLI".into()),
            Vec::new()
        )
    );
}

#[test]
fn signing_in_sends_the_page_where_the_user_finishes() {
    let fixture = Fixture::new();
    let grok = fixture.repositories.dir.join("grok");
    write_executable(
        &grok,
        "#!/bin/sh\necho '  https://example.test/login' >&2\n",
    );
    assert_eq!(
        fixture.sign_in("grok"),
        (Ok(()), vec!["https://example.test/login".to_string()])
    );
}

#[test]
fn claude_catalogue_reads_transcripts_and_renames_through_the_live_session_when_current() {
    let fixture = Fixture::new();
    let list = fixture.sessions("claude").unwrap();
    assert_eq!(
        list.sessions
            .iter()
            .map(|session| (session.id.as_str(), session.title.as_str(), session.current))
            .collect::<Vec<_>>(),
        [("parent", "first", true)]
    );
    assert!(list.can_rename && !list.can_archive);
    assert!(fixture.sessions("claude").unwrap().can_rename);
    assert!(!fixture
        .repositories
        .dir
        .join("agent-state/.claude/projects/probe")
        .exists());
    assert!(fixture
        .archive("claude", "older")
        .unwrap_err()
        .contains("cannot archive"));
    assert!(fixture.rename("claude", "parent", "   ").is_err());
    assert!(fixture.sessions("gemini").is_err());

    fixture.rename("claude", "parent", "Headless").unwrap();
    assert!(fixture.logged("argv.jsonl").iter().any(|argv| argv
        .as_array()
        .unwrap()
        .windows(2)
        .any(|pair| pair[0] == "--resume" && pair[1] == "parent")));

    fixture.open("claude", OpenMode::Restart).unwrap();
    let launches = fixture.logged("argv.jsonl").len();
    fixture.rename("claude", "parent", "Live").unwrap();
    assert_eq!(fixture.logged("argv.jsonl").len(), launches);
    let renamed = || -> Vec<_> {
        fixture
            .logged("requests.jsonl")
            .into_iter()
            .filter(|request| request["request"]["subtype"] == "rename_session")
            .map(|request| request["request"]["title"].clone())
            .collect()
    };
    wait_until("the live session was not renamed", || {
        renamed().last() == Some(&json!("Live"))
    });
    assert!(renamed().contains(&json!("Headless")));
}

#[test]
fn a_referenced_conversation_is_read_as_a_digest_without_resuming_it() {
    let fixture = Fixture::new();
    let digest = fixture.digest("claude", "parent").unwrap();
    assert!(digest.starts_with("<referenced_conversation from=\"Claude Code\">"));
    assert!(digest.contains("[User]\nfirst"));
    assert!(fixture.logged("argv.jsonl").is_empty());
    assert_eq!(
        fixture.digest("claude", "missing").unwrap_err(),
        "Conversation missing has no messages"
    );
    assert!(fixture.digest("gemini", "parent").is_err());
}

#[test]
fn a_referenced_fork_is_read_before_the_agent_saves_it() {
    let fixture = Fixture::new();
    let cwd = fixture.repositories.folders[0].clone();
    fixture.open("claude", OpenMode::Restart).unwrap();
    fixture
        .apply("claude", "u2", HistoryAction::Conversation, None)
        .unwrap();
    let fork = conversation_store(fixture.app.handle())
        .unwrap()
        .get("task", "claude", &cwd)
        .unwrap();
    let digest = fixture.digest("claude", &fork).unwrap();
    assert!(digest.contains("[User]\nfirst"));
    assert!(digest.contains("[Claude Code]\nanswer"));
}

#[test]
fn terminal_launches_run_the_configured_agent_with_its_arguments() {
    let fixture = Fixture::new();
    let store = fixture.repositories.dir.join("terminal-sessions");
    let folders = &fixture.repositories.folders;
    let ctx = LaunchContext {
        canonical_dir: &folders[0],
        extra_dirs: &folders[1..],
        branch_name: Some("feat/x"),
        session_store: &store,
    };
    let run = |adapter: &dyn AgentAdapter| {
        let spec = adapter.terminal_launch(&ctx).unwrap();
        let status = std::process::Command::new(&spec.program)
            .args(&spec.args)
            .envs(spec.env.iter().cloned())
            .current_dir(&spec.cwd)
            .stdin(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        fixture.logged("argv.jsonl").pop().unwrap()
    };
    let claude = Claude::new(fixture.agent(), None);
    assert_eq!(
        run(&claude),
        json!(["-n", "wm-feat-x", "/color", "--add-dir", folders[1]])
    );
    assert_eq!(run(&claude), json!(["-c", "--add-dir", folders[1]]));
    claude.forget_terminal_session(&ctx);
    assert_eq!(run(&claude)[0], "-n");
    let codex = Codex::new(fixture.agent(), None, None);
    assert_eq!(
        run(&codex),
        json!([
            "resume",
            "--last",
            "--cd",
            folders[0],
            "--add-dir",
            folders[1]
        ])
    );
}

#[test]
fn continuing_in_another_agent_seeds_it_and_keeps_the_earlier_items_read_only() {
    let fixture = Fixture::new();
    let open = |mode: OpenMode, handoff_from: Option<&str>| {
        tauri::async_runtime::block_on(chat_open(
            fixture.app.handle().clone(),
            fixture.app.state(),
            "task".into(),
            "codex".into(),
            fixture.repositories.folders.clone(),
            mode,
            None,
            handoff_from.map(String::from),
            None,
            Channel::new(|_| Ok(())),
            None,
            None,
        ))
    };
    assert!(open(OpenMode::Fresh, Some("codex"))
        .unwrap_err()
        .contains("its own agent"));
    assert_eq!(
        open(OpenMode::Fresh, Some("missing")).unwrap_err(),
        "There is no conversation to continue"
    );
    open(OpenMode::Fresh, Some("claude")).unwrap();
    wait_until("codex did not take the handoff", || {
        fixture.snapshot("codex").status == ChatStatus::Idle
    });
    let carried = |snapshot: &ChatSnapshot| {
        snapshot
            .items
            .iter()
            .map(|item| (item.text.clone(), item.origin.clone()))
            .collect::<Vec<_>>()
    };
    let expected = vec![
        ("first".to_string(), Some("claude".to_string())),
        ("answer".into(), Some("claude".into())),
        ("second".into(), Some("claude".into())),
        ("Continued in Codex".into(), None),
    ];
    assert_eq!(carried(&fixture.snapshot("codex")), expected);
    let inject = fixture
        .logged("requests.jsonl")
        .into_iter()
        .find(|request| request["method"] == "thread/inject_items")
        .unwrap();
    let digest = inject["params"]["items"][0]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(digest.contains("[User]\nfirst") && digest.contains("[Claude Code]\nanswer"));

    let generation = fixture.snapshot("codex").generation;
    assert!(chat_rewind_preview(
        fixture.app.state(),
        "task".into(),
        "codex".into(),
        generation,
        "carried:parent:u1".into(),
        None,
    )
    .is_err());

    open(OpenMode::Restart, None).unwrap();
    wait_until("codex did not resume", || {
        fixture.snapshot("codex").items.len() > expected.len()
    });
    let mut resumed = expected.clone();
    resumed.extend([
        ("message 1".to_string(), None),
        ("message 2".to_string(), None),
    ]);
    assert_eq!(carried(&fixture.snapshot("codex")), resumed);

    tauri::async_runtime::block_on(chat_close(
        fixture.app.handle().clone(),
        fixture.app.state(),
        "task".into(),
    ))
    .unwrap();
    let store = handoff_store(fixture.app.handle()).unwrap();
    assert_eq!(store.source("task", "codex", "fresh"), None);
}

#[test]
fn rewinding_a_continuation_keeps_its_source_and_a_pending_fork_can_be_continued() {
    let fixture = Fixture::new();
    let cwd = fixture.repositories.folders[0].clone();
    let codex_source = handoff::HandoffLink {
        agent: "codex".into(),
        conversation_id: "th0".into(),
    };
    let handoffs = handoff_store(fixture.app.handle()).unwrap();
    handoffs.link("task", "claude", "parent", &codex_source);
    let snapshot = fixture.open("claude", OpenMode::Restart).unwrap();
    let texts = |snapshot: &ChatSnapshot| {
        snapshot
            .items
            .iter()
            .map(|item| item.text.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        texts(&snapshot)[..2],
        ["message 1".to_string(), "Continued in Claude Code".into()]
    );

    fixture
        .apply("claude", "u2", HistoryAction::Conversation, None)
        .unwrap();
    let fork = conversation_store(fixture.app.handle())
        .unwrap()
        .get("task", "claude", &cwd)
        .unwrap();
    assert_ne!(fork, "parent");
    assert_eq!(handoffs.source("task", "claude", &fork), Some(codex_source));
    assert_eq!(
        texts(&fixture.snapshot("claude")),
        ["message 1", "Continued in Claude Code", "first", "answer"]
    );

    tauri::async_runtime::block_on(chat_stop(
        fixture.app.state(),
        "task".into(),
        "claude".into(),
        None,
    ))
    .unwrap();
    tauri::async_runtime::block_on(chat_open(
        fixture.app.handle().clone(),
        fixture.app.state(),
        "task".into(),
        "codex".into(),
        fixture.repositories.folders.clone(),
        OpenMode::Fresh,
        None,
        Some("claude".into()),
        None,
        Channel::new(|_| Ok(())),
        None,
        None,
    ))
    .unwrap();
    fixture.settings(json!({ "fail_method": "thread/read" }));
    let codex = fixture.app.state::<Agents>().get("codex").unwrap();
    assert_eq!(
        codex.history(&cwd, "th0", None),
        Err("test thread/read failed".to_string())
    );
    let carried = texts(&fixture.snapshot("codex"));
    assert_eq!(
        carried,
        [
            "message 1",
            "Continued in Claude Code",
            "first",
            "answer",
            "Continued in Codex"
        ]
    );
}

#[test]
fn attaching_reuses_the_live_primary_that_detach_then_releases() {
    let fixture = Fixture::new();
    fixture.open("codex", OpenMode::Restart).unwrap();
    let registry = fixture.app.state::<ChatRegistry>();
    let primary = registry
        .sessions
        .lock()
        .unwrap()
        .primary("task", "codex")
        .map(|(id, _)| id.clone())
        .unwrap();
    let attached = tauri::async_runtime::block_on(chat_open(
        fixture.app.handle().clone(),
        fixture.app.state(),
        "task".into(),
        "codex".into(),
        fixture.repositories.folders.clone(),
        OpenMode::Attach,
        None,
        None,
        None,
        Channel::new(|_| Ok(())),
        None,
        None,
    ))
    .unwrap();
    assert_eq!(attached.session_id, primary);
    let attached_sink = || {
        registry
            .with_session("task", "codex", |session| {
                Ok(session.shared.lock().unwrap().sink.is_attached())
            })
            .unwrap()
    };
    assert!(attached_sink());
    for session_id in [attached.session_id.clone(), "gone".into()] {
        chat_load_earlier(
            fixture.app.state(),
            session_id.clone(),
            attached.snapshot.generation,
        );
        chat_expand_detail(
            fixture.app.state(),
            session_id,
            attached.snapshot.generation,
            "row".into(),
            Some(DetailView::Tail),
        );
    }
    let expanded = registry
        .with_session("task", "codex", |session| {
            Ok(session.shared.lock().unwrap().sink.is_expanded("row"))
        })
        .unwrap();
    assert!(expanded);
    chat_detach(
        fixture.app.state(),
        "task".into(),
        "codex".into(),
        attached.snapshot.generation,
        None,
        None,
    );
    assert!(!attached_sink());
}

fn start_headless(
    fixture: &Fixture,
    agent: &str,
    folders: Vec<String>,
    policy: PermissionPolicy,
) -> Result<String, String> {
    fixture.app.state::<ChatRegistry>().start_headless(
        fixture.app.handle(),
        "task",
        agent,
        HeadlessRequest {
            folders,
            resume: None,
            fork: None,
            output_schema: None,
            env: vec![("TEST_ENV_NUMBER".into(), "13".into())],
            name: None,
            selection: Default::default(),
        },
        policy,
    )
}

fn headless_snapshot(fixture: &Fixture, session_id: &str) -> ChatSnapshot {
    let registry = fixture.app.state::<ChatRegistry>();
    let sessions = registry.sessions.lock().unwrap();
    let snapshot = sessions
        .get(session_id)
        .unwrap()
        .shared
        .lock()
        .unwrap()
        .snapshot
        .clone();
    snapshot
}

fn wait_for_headless(
    fixture: &Fixture,
    session_id: &str,
    done: impl Fn(&ChatSnapshot) -> bool,
) -> ChatSnapshot {
    let mut settled = None;
    wait_until("headless session did not settle", || {
        let snapshot = headless_snapshot(fixture, session_id);
        let done = done(&snapshot);
        settled = Some(snapshot);
        done
    });
    settled.unwrap()
}

fn attach_to(fixture: &Fixture, agent: &str, session_id: &str) -> Result<OpenedChat, String> {
    tauri::async_runtime::block_on(chat_open(
        fixture.app.handle().clone(),
        fixture.app.state(),
        "task".into(),
        agent.into(),
        fixture.repositories.folders.clone(),
        OpenMode::Attach,
        None,
        None,
        Some(session_id.into()),
        Channel::new(|_| Ok(())),
        None,
        None,
    ))
}

#[test]
fn headless_sessions_run_unattended_until_a_pane_attaches_and_close_with_their_task() {
    use tauri::Listener;
    let fixture = Fixture::new();
    let broadcasts = Arc::new(Mutex::new(Vec::<Value>::new()));
    {
        let broadcasts = broadcasts.clone();
        fixture.app.listen(STATUS_EVENT, move |event| {
            broadcasts
                .lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap())
        });
    }
    let policy = PermissionPolicy::Unattended(UnattendedPolicy {
        allow: vec!["Bash(git status)".into()],
        ..Default::default()
    });
    let session_id = start_headless(
        &fixture,
        "claude",
        fixture.repositories.folders.clone(),
        policy,
    )
    .unwrap();
    let registry = fixture.app.state::<ChatRegistry>();
    assert!(registry
        .sessions
        .lock()
        .unwrap()
        .primary("task", "claude")
        .is_none());
    {
        let sessions = registry.sessions.lock().unwrap();
        let shared = sessions.get(&session_id).unwrap().shared.lock().unwrap();
        assert!(!shared.sink.is_attached());
        assert!(shared.pending_resolution.is_some());
    }

    wait_for_headless(&fixture, &session_id, |s| s.status == ChatStatus::Idle);
    registry.send(&session_id, "hello", &[]).unwrap();
    let snapshot = wait_for_headless(&fixture, &session_id, |s| {
        s.status == ChatStatus::Idle && s.items.iter().any(|item| item.text == "hello")
    });
    assert!(fixture.logged("argv.jsonl").iter().any(|argv| {
        let argv = argv.to_string();
        argv.contains(r#""--permission-mode","auto""#) && argv.contains("Bash(git status)")
    }));
    assert!(registry.conversation(&session_id).is_some());
    assert_eq!(registry.conversation("missing"), None);
    registry.interrupt(&session_id).unwrap();
    assert!(registry.send("missing", "hello", &[]).is_err());
    assert!(registry.interrupt("missing").is_err());

    let statuses: Vec<String> = broadcasts
        .lock()
        .unwrap()
        .iter()
        .filter(|info| info["sessionId"] == session_id.as_str())
        .inspect(|info| assert_eq!(info["origin"], "automation"))
        .map(|info| info["status"]["kind"].as_str().unwrap().to_string())
        .collect();
    assert!(statuses.ends_with(&["busy".to_string(), "idle".to_string()]));

    let store = conversation_store(fixture.app.handle()).unwrap();
    let cwd = &fixture.repositories.folders[0];
    let slot = format!("claude#{session_id}");
    assert!(store.get("task", &slot, cwd).is_some());
    assert_eq!(store.get("task", "claude", cwd).as_deref(), Some("parent"));

    assert!(attach_to(&fixture, "codex", &session_id).is_err());
    let attached = attach_to(&fixture, "claude", &session_id).unwrap();
    assert_eq!(attached.session_id, session_id);
    assert_eq!(attached.snapshot.items, snapshot.items);
    assert!(registry
        .sessions
        .lock()
        .unwrap()
        .get(&session_id)
        .unwrap()
        .shared
        .lock()
        .unwrap()
        .sink
        .is_attached());

    tauri::async_runtime::block_on(chat_close(
        fixture.app.handle().clone(),
        fixture.app.state(),
        "task".into(),
    ))
    .unwrap();
    assert!(chat_list(fixture.app.state()).is_empty());
    assert!(store.get("task", &slot, cwd).is_none());
    assert!(attach_to(&fixture, "claude", &session_id).is_err());
}

fn start_codex_headless(
    fixture: &Fixture,
    output_schema: Option<Value>,
    read_only: bool,
) -> String {
    fixture
        .app
        .state::<ChatRegistry>()
        .start_headless(
            fixture.app.handle(),
            "task",
            "codex",
            HeadlessRequest {
                folders: fixture.repositories.folders.clone(),
                resume: None,
                fork: None,
                output_schema,
                env: Vec::new(),
                name: None,
                selection: Default::default(),
            },
            PermissionPolicy::Unattended(UnattendedPolicy {
                read_only,
                ..Default::default()
            }),
        )
        .unwrap()
}

fn remember_codex_selection(fixture: &Fixture) {
    preferences::save(
        fixture.app.handle(),
        "codex",
        &model::ChatControls {
            model: Some("economical".into()),
            effort: Some("low".into()),
            ..Default::default()
        },
    )
    .unwrap();
}

fn remember_codex_handoff(fixture: &Fixture) {
    remember_codex_selection(fixture);
    handoff_store(fixture.app.handle()).unwrap().link(
        "task",
        "codex",
        "parent",
        &HandoffLink {
            agent: "claude".into(),
            conversation_id: "parent".into(),
        },
    );
}

#[test]
fn a_due_codex_resume_restores_the_users_selection_and_handoff_history() {
    let fixture = Fixture::new();
    remember_codex_handoff(&fixture);
    resume::ResumeStore::new(&fixture.app.path().app_data_dir().unwrap())
        .schedule(resume::ScheduledResume {
            task_id: "task".into(),
            agent: "codex".into(),
            tab: None,
            folders: fixture.repositories.folders.clone(),
            conversation_id: "parent".into(),
            resume_at: 10,
        })
        .unwrap();
    resume::resume_due(fixture.app.handle(), 10);
    wait_until("the resumed turn did not finish", || {
        fixture.snapshot("codex").status == ChatStatus::Idle
    });
    let turn = fixture
        .logged("requests.jsonl")
        .into_iter()
        .find(|request| request["method"] == "turn/start")
        .unwrap();
    assert_eq!(turn["params"]["threadId"], "parent");
    assert_eq!(turn["params"]["model"], "economical");
    assert_eq!(turn["params"]["effort"], "low");
    let snapshot = fixture.open("codex", OpenMode::Attach).unwrap();
    assert_eq!(snapshot.controls.model.as_deref(), Some("economical"));
    assert_eq!(snapshot.controls.effort.as_deref(), Some("low"));
    assert_eq!(snapshot.items[0].origin.as_deref(), Some("claude"));
    assert_eq!(snapshot.items[0].text, "first");
    assert_eq!(snapshot.items[3].text, "Continued in Codex");
    assert!(!fixture
        .logged("requests.jsonl")
        .iter()
        .any(|request| request["method"] == "thread/inject_items"));
}

#[test]
fn an_automation_resume_uses_its_own_codex_selection_and_history() {
    let fixture = Fixture::new();
    remember_codex_handoff(&fixture);
    let session_id = fixture
        .app
        .state::<ChatRegistry>()
        .start_headless(
            fixture.app.handle(),
            "task",
            "codex",
            HeadlessRequest {
                folders: fixture.repositories.folders.clone(),
                resume: Some("parent".into()),
                fork: None,
                output_schema: None,
                env: Vec::new(),
                name: None,
                selection: Default::default(),
            },
            PermissionPolicy::Unattended(UnattendedPolicy::default()),
        )
        .unwrap();
    let snapshot = wait_for_headless(&fixture, &session_id, |snapshot| {
        snapshot.status == ChatStatus::Idle
    });
    assert_eq!(snapshot.controls.model, None);
    assert_eq!(snapshot.controls.effort, None);
    assert_eq!(snapshot.items[0].text, "message 1");
    assert!(snapshot.items.iter().all(|item| item.origin.is_none()));
}

/// Runs a turn as an automation step does, right after the start, while Codex holds back its new
/// thread; returns the `turn/start` Codex received.
fn codex_headless_runs_its_first_turn(output_schema: Option<Value>, read_only: bool) -> Value {
    let fixture = Fixture::new();
    fixture.settings(json!({ "hold_thread_start": true }));
    let session_id = start_codex_headless(&fixture, output_schema, read_only);
    let app = fixture.app.handle().clone();
    let turn = thread::spawn(move || {
        app.state::<ChatRegistry>().run_turn(
            &session_id,
            "review the branch",
            Instant::now() + SETTLE_DEADLINE,
        )
    });
    fixture.wait_for_file("thread-start-entered");
    assert!(!turn.is_finished());
    fs::write(fixture.repositories.dir.join("release-thread-start"), "").unwrap();
    let end = turn.join().unwrap();
    assert!(
        matches!(end, TurnEnd::Completed { error: None, .. }),
        "{end:?}"
    );
    fixture
        .logged("requests.jsonl")
        .into_iter()
        .find(|request| request["method"] == "turn/start")
        .unwrap()["params"]
        .clone()
}

#[test]
fn a_codex_start_that_outlasts_the_turn_deadline_times_the_turn_out() {
    let fixture = Fixture::new();
    fixture.settings(json!({ "hold_thread_start": true }));
    let session_id = start_codex_headless(&fixture, None, false);
    fixture.wait_for_file("thread-start-entered");
    let registry = fixture.app.state::<ChatRegistry>();
    let soon = Instant::now() + Duration::from_millis(300);
    assert_eq!(
        registry.run_turn(&session_id, "review the branch", soon),
        TurnEnd::TimedOut
    );
    assert!(!fixture
        .logged("requests.jsonl")
        .iter()
        .any(|request| request["method"] == "turn/start"));
    fs::write(fixture.repositories.dir.join("release-thread-start"), "").unwrap();
}

#[test]
fn codex_headless_sessions_take_their_first_turn_once_the_thread_exists() {
    let turn = codex_headless_runs_its_first_turn(None, false);
    assert_eq!(turn["threadId"], "fresh");
    assert!(turn.get("outputSchema").is_none());
}

#[test]
fn codex_headless_sessions_with_a_result_schema_take_their_first_turn() {
    let schema = json!({ "type": "object" });
    let turn = codex_headless_runs_its_first_turn(Some(schema.clone()), false);
    assert_eq!(turn["outputSchema"], schema);
}

#[test]
fn read_only_codex_headless_sessions_take_their_first_turn() {
    let turn = codex_headless_runs_its_first_turn(None, true);
    assert_eq!(turn["sandboxPolicy"], json!({ "type": "readOnly" }));
}

#[test]
fn headless_starts_refuse_rules_the_agent_cannot_apply_and_tasks_without_folders() {
    let fixture = Fixture::new();
    let with_rules = PermissionPolicy::Unattended(UnattendedPolicy {
        deny: vec!["Bash(git push)".into()],
        ..Default::default()
    });
    assert_eq!(
        start_headless(
            &fixture,
            "codex",
            fixture.repositories.folders.clone(),
            with_rules
        ),
        Err("Codex cannot apply allow or deny tool rules to an unattended session".into())
    );
    let unattended = PermissionPolicy::Unattended(UnattendedPolicy::default());
    assert_eq!(
        start_headless(&fixture, "codex", Vec::new(), unattended),
        Err("No folders for this task".into())
    );
    assert!(chat_list(fixture.app.state()).is_empty());
}

#[test]
fn interrupting_the_primary_reaches_its_running_session() {
    let fixture = Fixture::new();
    fixture.open("codex", OpenMode::Restart).unwrap();
    chat_interrupt(fixture.app.state(), "task".into(), "codex".into(), None).unwrap();
    assert!(chat_interrupt(fixture.app.state(), "task".into(), "claude".into(), None).is_err());
}

#[test]
fn queued_message_actions_reach_the_primary_session() {
    let fixture = Fixture::new();
    fixture.open("codex", OpenMode::Restart).unwrap();
    let missing = || {
        (
            "task".to_string(),
            "codex".to_string(),
            "missing".to_string(),
        )
    };
    let (task, agent, item) = missing();
    let steered = chat_steer_queued(fixture.app.state(), task, agent, item, None);
    let (task, agent, item) = missing();
    let removed = chat_unqueue(fixture.app.state(), task, agent, item, None);
    let (task, agent, item) = missing();
    let released = chat_release_queued(
        fixture.app.state(),
        task,
        agent,
        item,
        QueuedEdit::default(),
        None,
    );
    for result in [steered, removed, released] {
        assert_eq!(result, Err("That message is no longer queued".into()));
    }
    let (task, agent, item) = missing();
    assert_eq!(
        chat_hold_queued(fixture.app.state(), task, agent, item, None),
        Err("That message is no longer queued".into())
    );
}

fn hand_over(fixture: &Fixture, request: Value) -> Result<hand_over::HandedOver, String> {
    let mut fields = json!({
        "taskId": "task",
        "folders": fixture.repositories.folders,
        "message": "Review the PR",
    });
    fields
        .as_object_mut()
        .unwrap()
        .extend(request.as_object().unwrap().clone());
    tauri::async_runtime::block_on(hand_over::chat_hand_over(
        fixture.app.handle().clone(),
        fixture.app.state(),
        serde_json::from_value(fields).unwrap(),
    ))
}

fn await_reply(fixture: &Fixture, session_id: &str, structured: bool) -> Result<Value, String> {
    tauri::async_runtime::block_on(hand_over::chat_await_reply(
        fixture.app.handle().clone(),
        session_id.into(),
        structured,
    ))
}

fn launched_with(fixture: &Fixture, flag: &str) -> Vec<bool> {
    fixture
        .logged("argv.jsonl")
        .iter()
        .filter(|argv| !argv.to_string().contains("--version"))
        .map(|argv| argv.as_array().unwrap().contains(&json!(flag)))
        .collect()
}

#[test]
fn a_due_resume_after_a_restart_continues_the_conversation_in_its_tab() {
    let fixture = Fixture::new();
    preferences::save(
        fixture.app.handle(),
        "claude",
        &model::ChatControls {
            model: Some("sonnet".into()),
            effort: Some("high".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let store = resume::ResumeStore::new(&fixture.app.path().app_data_dir().unwrap());
    store
        .schedule(resume::ScheduledResume {
            task_id: "task".into(),
            agent: "claude".into(),
            tab: None,
            folders: fixture.repositories.folders.clone(),
            conversation_id: "parent".into(),
            resume_at: 10,
        })
        .unwrap();

    resume::resume_due(fixture.app.handle(), 10);

    let sent = |message: &Value| {
        message["type"] == "user"
            && message["message"]
                .to_string()
                .contains(resume::RESUME_MESSAGE)
    };
    wait_until("the conversation was not continued", || {
        fixture.logged("requests.jsonl").iter().any(sent)
    });
    let argv = fixture.logged("argv.jsonl").pop().unwrap();
    assert!(argv.to_string().contains(r#""--resume","parent""#));
    let snapshot = fixture.snapshot("claude");
    assert_eq!(snapshot.controls.model.as_deref(), Some("sonnet"));
    assert_eq!(snapshot.controls.effort.as_deref(), Some("high"));
    assert_eq!(store.find("task", "claude", None), None);
}

#[test]
fn a_hand_over_starts_the_named_chat_in_a_new_tab_that_opening_it_attaches_to() {
    let fixture = Fixture::new();
    fixture.settings(json!({ "reply": "On it." }));
    let opened = hand_over(&fixture, json!({ "agent": "claude", "name": "Review #12" })).unwrap();
    assert!(!opened.continued);
    let slot = tabs::slot("claude", Some(&opened.tab));
    assert_ne!(slot, "claude");
    let registry = fixture.app.state::<ChatRegistry>();
    let primary = |slot: &str| {
        registry
            .sessions
            .lock()
            .unwrap()
            .primary("task", slot)
            .map(|(id, _)| id.clone())
    };
    assert_eq!(primary(&slot).as_deref(), Some(opened.session_id.as_str()));
    assert_eq!(primary("claude"), None);
    let store = conversation_store(fixture.app.handle()).unwrap();
    let cwd = &fixture.repositories.folders[0];
    assert_eq!(
        store.get("task", &slot, cwd),
        Some(opened.conversation_id.clone())
    );
    let open_tabs = tabs::tab_store(fixture.app.handle())
        .unwrap()
        .list("task", None)
        .unwrap();
    assert_eq!(
        open_tabs
            .iter()
            .map(|tab| (tab.id.as_str(), tab.agent.as_str()))
            .collect::<Vec<_>>(),
        [(tabs::MAIN_TAB, "claude"), (opened.tab.as_str(), "claude")]
    );
    assert_eq!(
        await_reply(&fixture, &opened.session_id, false),
        Ok(json!("On it."))
    );
    let argv = fixture.logged("argv.jsonl").pop().unwrap();
    assert!(argv.to_string().contains(r#""--name","Review #12""#));
    assert!(!argv.to_string().contains("--json-schema"));

    let attached = tauri::async_runtime::block_on(chat_open(
        fixture.app.handle().clone(),
        fixture.app.state(),
        "task".into(),
        "claude".into(),
        fixture.repositories.folders.clone(),
        OpenMode::Attach,
        None,
        None,
        None,
        Channel::new(|_| Ok(())),
        Some(opened.tab.clone()),
        None,
    ))
    .unwrap();
    assert_eq!(attached.session_id, opened.session_id);
    let messages: Vec<_> = attached
        .snapshot
        .items
        .iter()
        .filter(|item| item.kind == ItemKind::User)
        .map(|item| item.text.as_str())
        .collect();
    assert_eq!(messages, ["Review the PR"]);

    let continued = hand_over(
        &fixture,
        json!({ "agent": "claude", "name": "Ignored", "message": "Also the docs", "tab": opened.tab }),
    )
    .unwrap();
    assert!(continued.continued);
    assert_eq!(continued.tab, opened.tab);
    assert_eq!(continued.session_id, opened.session_id);
    assert_eq!(continued.conversation_id, opened.conversation_id);
    assert_eq!(launched_with(&fixture, "--name"), [true]);
    assert_eq!(
        hand_over(&fixture, json!({ "agent": "codex", "tab": opened.tab })).map(|_| ()),
        Err(format!("Chat tab {} runs claude, not codex", opened.tab))
    );
    assert_eq!(
        hand_over(&fixture, json!({ "agent": "claude", "tab": "gone" })).map(|_| ()),
        Err("No chat tab gone in this task".into())
    );
}

#[test]
fn a_hand_over_held_to_a_schema_replies_with_its_json_and_closes_for_a_clean_resume() {
    let fixture = Fixture::new();
    fixture.settings(json!({ "reply": "{\"approved\": true}" }));
    let schema = json!({ "type": "object" });
    let opened = hand_over(&fixture, json!({ "agent": "claude", "schema": schema })).unwrap();
    assert_eq!(
        await_reply(&fixture, &opened.session_id, true),
        Ok(json!({ "approved": true }))
    );
    let slot = tabs::slot("claude", Some(&opened.tab));
    let registry = fixture.app.state::<ChatRegistry>();
    assert!(registry
        .sessions
        .lock()
        .unwrap()
        .primary("task", &slot)
        .is_none());
    let store = conversation_store(fixture.app.handle()).unwrap();
    assert_eq!(
        store.get("task", &slot, &fixture.repositories.folders[0]),
        Some(opened.conversation_id.clone())
    );
    let transcripts = fixture
        .repositories
        .dir
        .join("agent-state/.claude/projects/fixture");
    fs::write(
        transcripts.join(format!("{}.jsonl", opened.conversation_id)),
        json!({ "cwd": fixture.repositories.folders[0] }).to_string(),
    )
    .unwrap();
    tauri::async_runtime::block_on(chat_open(
        fixture.app.handle().clone(),
        fixture.app.state(),
        "task".into(),
        "claude".into(),
        fixture.repositories.folders.clone(),
        OpenMode::Attach,
        None,
        None,
        None,
        Channel::new(|_| Ok(())),
        Some(opened.tab),
        None,
    ))
    .unwrap();
    wait_until("the conversation did not reopen", || {
        launched_with(&fixture, "--json-schema").len() == 2
    });
    assert_eq!(launched_with(&fixture, "--json-schema"), [true, false]);
}

#[test]
fn a_hand_over_to_a_closed_tab_reopens_it_and_resumes_its_conversation() {
    let fixture = Fixture::new();
    remember_codex_selection(&fixture);
    let opened = hand_over(&fixture, json!({ "agent": "codex" })).unwrap();
    let slot = tabs::slot("codex", Some(&opened.tab));
    wait_until("the handed-over turn did not finish", || {
        fixture.snapshot(&slot).status == ChatStatus::Idle
    });
    let registry = fixture.app.state::<ChatRegistry>();
    let close = tabs::close_tab(
        fixture.app.handle(),
        &registry,
        "task",
        "codex",
        &opened.tab,
    );
    tauri::async_runtime::block_on(close).unwrap();

    let reopened = hand_over(&fixture, json!({ "agent": "codex", "tab": opened.tab })).unwrap();
    assert!(reopened.continued);
    assert_eq!(reopened.tab, opened.tab);
    assert_eq!(reopened.conversation_id, opened.conversation_id);
    let open_tabs = tabs::tab_store(fixture.app.handle())
        .unwrap()
        .list("task", None)
        .unwrap();
    assert!(open_tabs.iter().any(|tab| tab.id == opened.tab));
    let resumed = fixture
        .logged("requests.jsonl")
        .into_iter()
        .any(|request| request["method"] == "thread/resume");
    assert!(resumed);
}

#[test]
fn codex_hand_overs_stay_unnamed_and_a_busy_chat_or_a_running_one_with_a_schema_is_refused() {
    let fixture = Fixture::new();
    remember_codex_selection(&fixture);
    let opened = hand_over(
        &fixture,
        json!({ "agent": "codex", "name": "Review #12", "model": "gpt-5", "effort": "high" }),
    )
    .unwrap();
    assert!(!opened.continued);
    assert_eq!(launched_with(&fixture, "--name"), [false]);
    let slot = tabs::slot("codex", Some(&opened.tab));
    wait_until("the handed-over turn did not finish", || {
        fixture.snapshot(&slot).status == ChatStatus::Idle
    });
    let registry = fixture.app.state::<ChatRegistry>();
    let controls = fixture.snapshot(&slot).controls;
    assert_eq!(controls.model.as_deref(), Some("gpt-5"));
    assert_eq!(controls.effort.as_deref(), Some("high"));
    let turn = fixture
        .logged("requests.jsonl")
        .into_iter()
        .find(|request| request["method"] == "turn/start")
        .unwrap();
    assert_eq!(turn["params"]["model"], "gpt-5");
    assert_eq!(turn["params"]["effort"], "high");

    let tab = opened.tab.clone();
    let schema = json!({ "agent": "codex", "tab": tab, "schema": { "type": "object" } });
    super::test_support::set_turn(&registry, "task", &slot, false);
    assert_eq!(
        hand_over(&fixture, schema),
        Err("A schema needs a new conversation; leave out the tab".into())
    );
    super::test_support::set_turn(&registry, "task", &slot, true);
    assert_eq!(
        hand_over(&fixture, json!({ "agent": "codex", "tab": tab })),
        Err("The chat tab has a turn in progress; send to it there".into())
    );
    registry
        .with_session("task", &slot, |session| {
            super::test_support::set_status(session, ChatStatus::Exited { code: None });
            Ok(())
        })
        .unwrap();
    let replacement = hand_over(&fixture, json!({ "agent": "codex", "tab": tab })).unwrap();
    assert!(replacement.continued);
    assert_eq!(replacement.conversation_id, opened.conversation_id);
    assert_eq!(replacement.tab, opened.tab);
    assert_ne!(replacement.session_id, opened.session_id);
    let controls = fixture.snapshot(&slot).controls;
    assert_eq!(controls.model.as_deref(), Some("economical"));
    assert_eq!(controls.effort.as_deref(), Some("low"));
    assert_eq!(chat_list(fixture.app.state()).len(), 1);
    let tabs_before = tabs::tab_store(fixture.app.handle())
        .unwrap()
        .list("task", None);
    assert_eq!(
        hand_over(&fixture, json!({ "agent": "missing" })),
        Err("Unknown agent: missing".into())
    );
    assert_eq!(
        hand_over(&fixture, json!({ "agent": "claude", "folders": [] })),
        Err("No folders for this task".into())
    );
    assert_eq!(
        tabs::tab_store(fixture.app.handle())
            .unwrap()
            .list("task", None),
        tabs_before,
        "a failed hand-over leaves no tab behind"
    );
}

#[test]
fn chat_tab_commands_list_open_and_close_tabs_and_reach_a_tab_session() {
    let fixture = Fixture::new();
    let handle = || fixture.app.handle().clone();
    let folders = || fixture.repositories.folders.clone();
    let listed = |main: Option<&str>| {
        tauri::async_runtime::block_on(tabs::chat_tabs(
            handle(),
            "task".into(),
            main.map(String::from),
            folders(),
        ))
        .unwrap()
    };
    let main = serde_json::to_value(listed(Some("claude"))).unwrap();
    assert_eq!(
        main,
        json!([{ "id": "main", "agent": "claude", "conversationId": "parent" }])
    );

    let opened = tauri::async_runtime::block_on(tabs::chat_tab_open(
        handle(),
        "task".into(),
        "claude".into(),
        "claude".into(),
    ))
    .unwrap();
    let set_agent = |tab: &str| {
        tauri::async_runtime::block_on(tabs::chat_tab_set_agent(
            handle(),
            "task".into(),
            "claude".into(),
            tab.into(),
            "codex".into(),
        ))
    };
    set_agent(&opened.id).unwrap();
    assert_eq!(
        set_agent("missing"),
        Err("No such chat tab in this task".into())
    );
    let tab = Some(opened.id.clone());
    tauri::async_runtime::block_on(chat_open(
        handle(),
        fixture.app.state(),
        "task".into(),
        "codex".into(),
        folders(),
        OpenMode::Restart,
        None,
        None,
        None,
        Channel::new(|_| Ok(())),
        tab.clone(),
        None,
    ))
    .unwrap();
    let slot = tabs::slot("codex", tab.as_deref());
    wait_until("the tab's agent did not start", || {
        fixture.snapshot(&slot).status == ChatStatus::Idle
    });
    let (task, agent) = ("task".to_string(), "codex".to_string());
    tauri::async_runtime::block_on(chat_compact(
        handle(),
        task.clone(),
        agent.clone(),
        tab.clone(),
        None,
    ))
    .unwrap();
    let target = ReviewTarget::UncommittedChanges;
    assert_eq!(
        tauri::async_runtime::block_on(chat_review(
            handle(),
            task.clone(),
            agent.clone(),
            target,
            tab.clone()
        )),
        Err("Wait for the current turn to finish before starting a review".into()),
        "the compaction runs as a turn of the tab's session"
    );
    tauri::async_runtime::block_on(chat_refresh_usage(handle(), task, agent, tab.clone())).unwrap();
    assert_eq!(listed(None).len(), 2);

    let close = |tab: &str| {
        tauri::async_runtime::block_on(tabs::chat_tab_close(
            handle(),
            fixture.app.state(),
            "task".into(),
            "claude".into(),
            tab.into(),
        ))
    };
    close(&opened.id).unwrap();
    close(&opened.id).unwrap();
    assert!(chat_list(fixture.app.state()).is_empty());
    let left = serde_json::to_value(listed(None)).unwrap();
    assert_eq!(left[0]["id"], "main");
    assert_eq!(left.as_array().unwrap().len(), 1);
}

fn open_side(
    fixture: &Fixture,
    mode: OpenMode,
    tab: &str,
    aside_of: &str,
) -> Result<OpenedChat, String> {
    tauri::async_runtime::block_on(chat_open(
        fixture.app.handle().clone(),
        fixture.app.state(),
        "task".into(),
        "codex".into(),
        fixture.repositories.folders.clone(),
        mode,
        None,
        None,
        None,
        Channel::new(|_| Ok(())),
        Some(tab.into()),
        Some(aside_of.into()),
    ))
}

#[test]
fn a_side_chat_opens_fresh_beside_an_open_conversation() {
    let fixture = Fixture::new();
    assert_eq!(
        open_side(&fixture, OpenMode::Fresh, "side-1", tabs::MAIN_TAB).map(|_| ()),
        Err("Open the conversation before asking aside".into())
    );
    fixture.open("codex", OpenMode::Restart).unwrap();
    assert_eq!(
        open_side(&fixture, OpenMode::Attach, "side-1", tabs::MAIN_TAB).map(|_| ()),
        Err("A side chat opens fresh in a side tab".into())
    );
    assert_eq!(
        open_side(&fixture, OpenMode::Fresh, "a1b2", tabs::MAIN_TAB).map(|_| ()),
        Err("A side chat opens fresh in a side tab".into())
    );
}

#[test]
fn a_side_chat_is_seeded_with_the_conversation_and_keeps_nothing() {
    let fixture = Fixture::new();
    let main = fixture.open("codex", OpenMode::Restart).unwrap();
    let first = main
        .items
        .iter()
        .find(|item| item.kind == ItemKind::User)
        .unwrap()
        .text
        .clone();
    let opened = open_side(&fixture, OpenMode::Fresh, "side-1", tabs::MAIN_TAB).unwrap();
    let slot = tabs::slot("codex", Some("side-1"));
    let registry = fixture.app.state::<ChatRegistry>();
    let side_status = || {
        registry
            .with_session("task", &slot, |session| Ok(session.status()))
            .unwrap()
    };
    wait_until("the side chat did not start", || {
        side_status() == ChatStatus::Idle
    });
    assert_ne!(opened.session_id, "");
    let inject = fixture
        .logged("requests.jsonl")
        .into_iter()
        .find(|request| request["method"] == "thread/inject_items")
        .unwrap();
    let digest = inject["params"]["items"][0]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(digest.starts_with("<main_conversation from=\"Codex\">"));
    assert!(digest.contains(&format!("[User]\n{first}")));
    assert!(fixture.snapshot("codex").items == main.items);
    let store = conversation_store(fixture.app.handle()).unwrap();
    assert_eq!(
        store.get("task", &slot, &fixture.repositories.folders[0]),
        None
    );
    assert!(registry
        .live_conversations()
        .iter()
        .all(|session| session.tab.is_none()));

    let side = || {
        tauri::async_runtime::block_on(chat_open(
            fixture.app.handle().clone(),
            fixture.app.state(),
            "task".into(),
            "codex".into(),
            fixture.repositories.folders.clone(),
            OpenMode::Attach,
            None,
            None,
            None,
            Channel::new(|_| Ok(())),
            Some("side-1".into()),
            None,
        ))
    };
    assert_eq!(side().unwrap().session_id, opened.session_id);
    let stale = registry.remove("task", &slot).unwrap();
    stale.stop();
    registry.sessions.lock().unwrap().insert(
        opened.session_id.clone(),
        ChatOwner::user("task", "codex", Some("side-1")),
        stale,
    );
    assert_eq!(side().map(|_| ()), Err(SIDE_CHAT_ENDED.into()));
    assert!(registry.with_session("task", &slot, |_| Ok(())).is_err());
    assert_eq!(side().map(|_| ()), Err(SIDE_CHAT_ENDED.into()));
    assert_eq!(
        open_side(&fixture, OpenMode::Restart, "side-1", tabs::MAIN_TAB).map(|_| ()),
        Err("A side chat opens fresh in a side tab".into())
    );
}

#[test]
fn a_side_chat_is_never_restarted_or_started_over() {
    let fixture = Fixture::new();
    for mode in [OpenMode::Restart, OpenMode::Fresh] {
        let reopened = tauri::async_runtime::block_on(chat_open(
            fixture.app.handle().clone(),
            fixture.app.state(),
            "task".into(),
            "codex".into(),
            fixture.repositories.folders.clone(),
            mode,
            None,
            None,
            None,
            Channel::new(|_| Ok(())),
            Some("side-1".into()),
            None,
        ));
        assert_eq!(reopened.map(|_| ()), Err(SIDE_CHAT_ENDED.into()));
    }
}

fn launched_by(fixture: &Fixture) -> Vec<(String, Value)> {
    tab_field(fixture, "launchedBy")
}

fn tab_field(fixture: &Fixture, field: &str) -> Vec<(String, Value)> {
    let listed = tauri::async_runtime::block_on(tabs::chat_tabs(
        fixture.app.handle().clone(),
        "task".into(),
        Some("claude".into()),
        fixture.repositories.folders.clone(),
    ))
    .unwrap();
    serde_json::to_value(listed)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|tab| (tab["id"].as_str().unwrap().to_string(), tab[field].clone()))
        .collect()
}

fn main_tab_parent() -> Value {
    json!({ "taskId": "task", "agent": "claude", "tab": "main" })
}

fn open_parent(fixture: &Fixture) {
    fixture.open("claude", OpenMode::Attach).unwrap();
}

#[test]
fn a_subagent_hand_over_links_only_the_conversation_it_starts_to_the_launching_chat() {
    let fixture = Fixture::new();
    fixture.settings(json!({ "reply": "On it." }));
    open_parent(&fixture);
    let child = hand_over(
        &fixture,
        json!({ "agent": "claude", "parent": main_tab_parent() }),
    )
    .unwrap();
    let owner = hand_over(&fixture, json!({ "agent": "claude" })).unwrap();
    wait_until("the owner's turn did not finish", || {
        fixture
            .snapshot(&tabs::slot("claude", Some(&owner.tab)))
            .status
            == ChatStatus::Idle
    });
    let continued = hand_over(
        &fixture,
        json!({ "agent": "claude", "message": "Go on", "tab": owner.tab, "parent": main_tab_parent() }),
    )
    .unwrap();
    assert!(continued.continued);
    let gone = json!({ "taskId": "task", "agent": "claude", "tab": "gone" });
    let orphan = hand_over(&fixture, json!({ "agent": "claude", "parent": gone })).unwrap();
    assert_eq!(
        launched_by(&fixture),
        [
            (tabs::MAIN_TAB.to_string(), Value::Null),
            (
                child.tab.clone(),
                json!({ "taskId": "task", "agent": "claude", "tab": "main", "conversationId": "parent" })
            ),
            (owner.tab.clone(), Value::Null),
            (orphan.tab.clone(), Value::Null),
        ]
    );
    let launched = json!([{ "taskId": "task", "agent": "claude", "tab": child.tab, "conversationId": child.conversation_id }]);
    assert_eq!(
        tab_field(&fixture, "subagents"),
        [
            (tabs::MAIN_TAB.to_string(), launched),
            (child.tab, Value::Null),
            (owner.tab, Value::Null),
            (orphan.tab, Value::Null),
        ]
    );
}

#[test]
fn a_codex_subagent_links_its_thread_to_the_launching_chat() {
    let fixture = Fixture::new();
    remember_codex_selection(&fixture);
    open_parent(&fixture);
    let child = hand_over(
        &fixture,
        json!({ "agent": "codex", "parent": main_tab_parent() }),
    )
    .unwrap();
    let store = subagents::subagent_store(fixture.app.handle()).unwrap();
    let parent = store
        .parent_of("task", "codex", &child.conversation_id)
        .unwrap();
    assert_eq!(
        (parent.agent.as_str(), parent.conversation_id.as_str()),
        ("claude", "parent")
    );
}

#[test]
fn owner_chats_tell_the_agent_their_tab_so_it_can_launch_subagents() {
    let fixture = Fixture::new();
    fixture.settings(json!({ "reply": "On it." }));
    open_parent(&fixture);
    let child = hand_over(&fixture, json!({ "agent": "claude" })).unwrap();
    let exported = || -> Vec<Value> {
        let logged = fixture.logged("env.jsonl").into_iter();
        logged
            .filter(|env| env.get("WTM_CHAT_TAB").is_some())
            .collect()
    };
    wait_until("the chats did not start", || exported().len() == 2);
    let chat_env = |tab: &str| json!({ "WTM_TASK_ID": "task", "WTM_SURFACE": "chat", "WTM_CHAT_AGENT": "claude", "WTM_CHAT_TAB": tab });
    let exported = exported();
    assert!(exported.contains(&chat_env("main")), "{exported:?}");
    assert!(exported.contains(&chat_env(&child.tab)), "{exported:?}");
}

fn jsonl(lines: &[Value]) -> String {
    lines.iter().map(|line| format!("{line}\n")).collect()
}

fn acp_chunk(kind: &str, session: &str, message: &str, text: &str) -> Value {
    json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": session, "update": {
        "sessionUpdate": kind, "messageId": message, "content": { "type": "text", "text": text },
    } } })
}

fn opencode_message(id: &str, role: &str) -> Value {
    json!({ "info": { "id": id, "role": role }, "parts": [{ "type": "text" }] })
}

struct OpenCodeRewind {
    fixture: Fixture,
    sent: String,
    first_checkpoint: String,
}

fn opencode_after_a_live_message() -> OpenCodeRewind {
    let fixture = Fixture::new();
    let dir = &fixture.repositories.dir;
    fs::write(
        dir.join("fake_opencode.py"),
        include_str!("../agents/fixtures/fake_opencode.py"),
    )
    .unwrap();
    fs::write(dir.join("version"), "1.18.31").unwrap();
    let script = format!(
        "#!/bin/sh\nexec /usr/bin/python3 -u '{}' \"$@\"\n",
        dir.join("fake_opencode.py").display()
    );
    write_executable(&dir.join("opencode"), &script);
    fs::write(
        dir.join("agent.jsonl"),
        jsonl(&[
            opencode_initialized(),
            acp_chunk("user_message_chunk", "parent", "msg_u1", "first"),
            acp_chunk("agent_message_chunk", "parent", "msg_a1", "answer"),
            opencode_loaded(),
            json!({ "jsonrpc": "2.0", "id": 3, "result": { "stopReason": "end_turn" } }),
        ]),
    )
    .unwrap();
    fs::write(
        dir.join("messages-parent.json"),
        json!([
            opencode_message("msg_u1", "user"),
            opencode_message("msg_a1", "assistant"),
            opencode_message("msg_u2", "user"),
            opencode_message("msg_a2", "assistant"),
        ])
        .to_string(),
    )
    .unwrap();
    let store = &fixture.repositories.store;
    let first_checkpoint = store.find("parent", "u1").unwrap();
    store.bind("parent", "msg_u1", &first_checkpoint).unwrap();

    fixture.open("opencode", OpenMode::Restart).unwrap();
    tauri::async_runtime::block_on(chat_send(
        fixture.app.handle().clone(),
        "task".into(),
        "opencode".into(),
        "second".into(),
        None,
        None,
    ))
    .unwrap();
    let mut sent = None;
    wait_until("opencode did not settle", || {
        let snapshot = fixture.snapshot("opencode");
        sent = snapshot
            .items
            .iter()
            .find(|item| item.kind == ItemKind::User && item.text == "second")
            .map(|item| item.id.clone());
        snapshot.status == ChatStatus::Idle && sent.is_some()
    });

    fs::write(
        dir.join("fork.json"),
        json!({ "id": "ses_fork" }).to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("messages-ses_fork.json"),
        json!([
            opencode_message("msg_c1", "user"),
            opencode_message("msg_c2", "assistant")
        ])
        .to_string(),
    )
    .unwrap();
    OpenCodeRewind {
        fixture,
        sent: sent.unwrap(),
        first_checkpoint,
    }
}

fn opencode_initialized() -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "result": { "protocolVersion": 1, "agentCapabilities": { "loadSession": true } } })
}

fn opencode_loaded() -> Value {
    json!({ "jsonrpc": "2.0", "id": 2, "result": {} })
}

fn opencode_fork_loads_with(fixture: &Fixture, load: Value) {
    fs::write(
        fixture.repositories.dir.join("agent.jsonl"),
        jsonl(&[
            opencode_initialized(),
            acp_chunk("user_message_chunk", "ses_fork", "msg_c1", "first"),
            acp_chunk("agent_message_chunk", "ses_fork", "msg_c2", "answer"),
            load,
        ]),
    )
    .unwrap();
}

fn opencode_archived(fixture: &Fixture) -> Vec<String> {
    fixture
        .logged("requests.jsonl")
        .into_iter()
        .filter(|request| {
            request["method"] == "PATCH" && request["body"]["time"]["archived"].is_u64()
        })
        .map(|request| request["path"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn opencode_rewinds_a_message_sent_live_into_the_fork_it_names_with_the_checkpoints_carried() {
    let OpenCodeRewind {
        fixture,
        sent,
        first_checkpoint,
    } = opencode_after_a_live_message();
    opencode_fork_loads_with(&fixture, opencode_loaded());
    fixture
        .apply("opencode", &sent, HistoryAction::Conversation, None)
        .unwrap();

    let fork = fixture
        .logged("requests.jsonl")
        .into_iter()
        .find(|request| request["method"] == "POST")
        .unwrap();
    assert_eq!(fork["path"], "/session/parent/fork");
    assert_eq!(fork["body"], json!({ "messageID": "msg_u2" }));
    assert!(opencode_archived(&fixture).is_empty());
    let conversation = conversation_store(fixture.app.handle())
        .unwrap()
        .entry("task", "opencode", &fixture.repositories.folders[0])
        .unwrap();
    assert_eq!(conversation.conversation_id, "ses_fork");
    assert_eq!(conversation.fork.unwrap().item_id, "msg_u2");
    let snapshot = fixture.snapshot("opencode");
    let items: Vec<_> = snapshot
        .items
        .iter()
        .map(|item| (item.id.as_str(), item.checkpoint.as_deref()))
        .collect();
    assert_eq!(
        items,
        [
            ("msg_c1", Some(first_checkpoint.as_str())),
            ("msg_c2", None)
        ]
    );
}

#[test]
fn an_opencode_fork_that_cannot_start_is_archived_and_the_source_kept() {
    let OpenCodeRewind { fixture, sent, .. } = opencode_after_a_live_message();
    opencode_fork_loads_with(
        &fixture,
        json!({ "jsonrpc": "2.0", "id": 2, "error": { "code": -32002, "message": "missing" } }),
    );
    let error = fixture
        .apply("opencode", &sent, HistoryAction::Conversation, None)
        .unwrap_err();

    assert!(error.contains("could not start"), "{error}");
    assert_eq!(opencode_archived(&fixture), ["/session/ses_fork"]);
    assert!(fixture
        .snapshot("opencode")
        .items
        .iter()
        .any(|item| item.id == sent));
}

#[test]
fn an_opencode_fork_that_cannot_be_saved_is_archived_and_the_error_kept() {
    let OpenCodeRewind { fixture, sent, .. } = opencode_after_a_live_message();
    opencode_fork_loads_with(&fixture, opencode_loaded());
    let store = fixture
        .app
        .path()
        .app_data_dir()
        .unwrap()
        .join("chat-conversations.json");
    fs::remove_file(&store).unwrap();
    fs::create_dir(&store).unwrap();
    let error = fixture
        .apply("opencode", &sent, HistoryAction::Conversation, None)
        .unwrap_err();

    assert!(error.contains("Could not save the fork"), "{error}");
    assert_eq!(opencode_archived(&fixture), ["/session/ses_fork"]);
}
