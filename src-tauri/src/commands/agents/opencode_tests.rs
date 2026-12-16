use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::*;
use crate::commands::agents::permission::PermissionPolicy;
use crate::commands::chat::ItemKind;

const LOADED_SESSION: &str = "ses_d823807c3ffe57eRAeEALRTpuW";

struct Fake {
    dir: PathBuf,
}

impl Fake {
    fn new(tag: &str, version: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("wtm-agent-opencode-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("work")).unwrap();
        let dir = fs::canonicalize(dir).unwrap();
        fs::write(
            dir.join("fake_opencode.py"),
            include_str!("fixtures/fake_opencode.py"),
        )
        .unwrap();
        fs::write(dir.join("version"), version).unwrap();
        let script = format!(
            "#!/bin/sh\nexec /usr/bin/python3 -u '{}' \"$@\"\n",
            dir.join("fake_opencode.py").display()
        );
        executable(&dir.join("opencode"), &script);
        Self { dir }
    }

    fn adapter(&self) -> OpenCode {
        OpenCode::new(self.dir.join("opencode").to_string_lossy())
    }

    fn work(&self) -> String {
        self.dir.join("work").to_string_lossy().into_owned()
    }

    fn write(&self, name: &str, content: &str) {
        fs::write(self.dir.join(name), content).unwrap();
    }

    fn records(&self, name: &str) -> Vec<Value> {
        fs::read_to_string(self.dir.join(name))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn chat_request(cwd: &str, extra_dirs: Vec<String>) -> ChatRequest {
    ChatRequest {
        cwd: cwd.to_string(),
        extra_dirs,
        resume: None,
        pinned: false,
        fork: None,
        handoff: None,
        permission: PermissionPolicy::Interactive,
        output_schema: None,
        name: None,
    }
}

fn args_of(command: &Command) -> Vec<String> {
    command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn env_of(command: &Command, key: &str) -> Option<Option<String>> {
    command
        .get_envs()
        .find(|(name, _)| *name == key)
        .map(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
}

/// The recorded agent side of a conversation fixture.
fn agent_lines(recording: &str) -> String {
    recording
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|entry| entry["dir"] == "in")
        .map(|entry| format!("{}\n", entry["msg"]))
        .collect()
}

#[test]
fn versions_parse_from_the_last_line_the_cli_prints() {
    assert_eq!(parse_version("1.18.31\n"), Some([1, 18, 31]));
    assert_eq!(
        parse_version("profile noise\nv1.19.6\n\n"),
        Some([1, 19, 6])
    );
    assert_eq!(parse_version("opencode 1.18.0-beta.2"), Some([1, 18, 0]));
    assert_eq!(parse_version("1.18"), None);
    assert_eq!(parse_version("not a version"), None);
    assert_eq!(parse_version(""), None);
}

#[test]
fn a_version_older_than_the_minimum_is_not_installed() {
    let fake = Fake::new("old", "1.17.9");
    let opencode = fake.adapter();
    assert!(!opencode.installed());
    let error = opencode
        .chat_launch(chat_request(&fake.work(), Vec::new()))
        .err()
        .unwrap();
    assert_eq!(
        error,
        "opencode CLI 1.18.0 or newer not found on PATH (see Doctor)"
    );
}

#[test]
fn a_missing_cli_is_not_installed() {
    assert!(!OpenCode::new("/missing-test-agent").installed());
}

#[test]
fn the_minimum_version_is_installed() {
    let fake = Fake::new("minimum", "1.18.0");
    assert!(fake.adapter().installed());
    assert!(fake.adapter().installed());
}

#[test]
fn chat_runs_acp_on_its_own_port_behind_a_generated_password() {
    let fake = Fake::new("launch", "1.18.31");
    let peer = "/workspace/peer-repo".to_string();
    let opencode = fake.adapter();
    let first = opencode
        .chat_launch(chat_request(&fake.work(), vec![peer.clone()]))
        .unwrap();
    let command = &first.command;
    let args = args_of(command);
    let tail = &args[args.len() - 5..];
    assert_eq!(tail[..4], ["acp", "--hostname", "127.0.0.1", "--port"]);
    assert!(tail[4].parse::<u16>().unwrap() > 0);
    assert_eq!(command.get_current_dir(), Some(Path::new(&fake.work())));
    let password = env_of(command, PASSWORD_ENV).flatten().unwrap();
    assert_eq!(password.len(), 48);
    assert!(args.iter().all(|arg| !arg.contains(&password)));
    assert_eq!(env_of(command, USERNAME_ENV), Some(None));
    assert_eq!(
        env_of(command, QUESTION_TOOL_ENV),
        Some(Some("1".to_string()))
    );
    let config: Value =
        serde_json::from_str(&env_of(command, CONFIG_ENV).flatten().unwrap()).unwrap();
    assert_eq!(
        config,
        json!({ "permission": { "external_directory": { "/workspace/peer-repo/**": "allow" } } })
    );
    assert!(first.history.is_empty());
    let second = opencode
        .chat_launch(chat_request(&fake.work(), Vec::new()))
        .unwrap();
    assert_ne!(
        env_of(&second.command, PASSWORD_ENV).flatten().unwrap(),
        password
    );
}

#[test]
fn sessions_list_the_folder_conversations_without_archived_or_subagent_ones() {
    let fake = Fake::new("sessions", "1.18.31");
    fake.write(
        "sessions.json",
        &json!([
            { "id": "ses_old", "title": "Older", "time": { "updated": 1_000_000 } },
            { "id": "ses_new", "title": "Newer\nsecond line", "time": { "updated": 2_000_000 } },
            { "id": "ses_archived", "title": "Archived", "time": { "updated": 3_000_000, "archived": 1 } },
            { "id": "ses_child", "title": "Subagent", "parentID": "ses_new", "time": { "updated": 4_000_000 } },
            { "title": "No id", "time": { "updated": 5_000_000 } },
        ])
        .to_string(),
    );
    let list = fake
        .adapter()
        .sessions(&fake.work(), Some("ses_old"))
        .unwrap();
    let summaries: Vec<_> = list
        .sessions
        .iter()
        .map(|session| {
            (
                session.id.as_str(),
                session.title.as_str(),
                session.updated_at,
                session.current,
            )
        })
        .collect();
    assert_eq!(
        summaries,
        [
            ("ses_new", "Newer", 2000, false),
            ("ses_old", "Older", 1000, true),
        ]
    );
    assert!(!list.can_rename && !list.can_archive);
    let port: u16 = fake.records("launches.jsonl")[0]["args"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(std::net::TcpStream::connect((HOSTNAME, port)).is_err());
    let requests = fake.records("requests.jsonl");
    assert_eq!(requests[0]["path"], "/session");
    assert_eq!(requests[0]["query"]["directory"], json!([fake.work()]));
    let launch = &fake.records("launches.jsonl")[0];
    assert_eq!(launch["args"][0], "serve");
    assert_eq!(launch["cwd"], fake.work());
    assert_eq!(launch["env"]["OPENCODE_SERVER_USERNAME"], Value::Null);
    assert_eq!(
        launch["env"]["OPENCODE_SERVER_PASSWORD"]
            .as_str()
            .unwrap()
            .len(),
        48
    );
}

#[test]
fn sessions_fail_when_the_server_cannot_answer() {
    let fake = Fake::new("sessions-broken", "1.18.31");
    let error = fake.adapter().sessions(&fake.work(), None).unwrap_err();
    assert!(
        error.starts_with("Cannot list OpenCode sessions: "),
        "{error}"
    );
}

#[test]
fn sessions_fail_when_the_server_does_not_start() {
    let fake = Fake::new("sessions-down", "1.18.31");
    executable(
        &fake.dir.join("opencode"),
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 1.18.31; else exit 1; fi\n",
    );
    assert_eq!(
        fake.adapter().sessions(&fake.work(), None).unwrap_err(),
        "OpenCode did not start"
    );
}

#[test]
fn history_replays_a_conversation_through_acp() {
    let fake = Fake::new("history", "1.18.31");
    fake.write(
        "agent.jsonl",
        &agent_lines(include_str!(
            "../chat/acp/fixtures/03-session-load-replay.jsonl"
        )),
    );
    let items = fake
        .adapter()
        .history(&fake.work(), LOADED_SESSION, None)
        .unwrap();
    let ids: Vec<_> = items
        .iter()
        .map(|item| (item.kind, item.id.as_str()))
        .collect();
    assert_eq!(
        ids,
        [
            (ItemKind::User, "msg_27dc7f84f001Q3flMpYyTt5k1u"),
            (ItemKind::Assistant, "msg_27dc7f85a001sDXcaEiRAFEohV"),
            (ItemKind::User, "msg_27dc80591001HMo01h7mURm80I"),
            (ItemKind::Assistant, "msg_27dc805940013OWNv0qMA7mUZ6"),
        ]
    );
    assert_eq!(items[0].text, "Reply with exactly: one");
    let launch = &fake.records("launches.jsonl")[0];
    assert_eq!(launch["args"][0], "acp");
    assert_eq!(launch["cwd"], fake.work());
}

#[test]
fn history_fails_for_a_conversation_the_agent_cannot_load() {
    let fake = Fake::new("history-missing", "1.18.31");
    fake.write(
        "agent.jsonl",
        &[
            json!({ "jsonrpc": "2.0", "id": 1, "result": { "protocolVersion": 1 } }),
            json!({ "jsonrpc": "2.0", "id": 2, "error": { "code": -32603, "message": "Session not found" } }),
        ]
        .map(|line| format!("{line}\n"))
        .concat(),
    );
    assert_eq!(
        fake.adapter()
            .history(&fake.work(), "ses_missing", None)
            .unwrap_err(),
        "Session not found"
    );
    fake.write(
        "agent.jsonl",
        &json!({ "jsonrpc": "2.0", "id": 2, "error": {} }).to_string(),
    );
    assert_eq!(
        fake.adapter()
            .history(&fake.work(), "ses_missing", None)
            .unwrap_err(),
        "OpenCode error"
    );
}

#[test]
fn the_user_message_id_is_the_newest_one_the_user_wrote() {
    let message = |id: &str, role: &str, part: &str| json!({ "info": { "id": id, "role": role }, "parts": [{ "type": part }] });
    let messages = json!([
        message("msg_1", "user", "text"),
        message("msg_2", "assistant", "text"),
        message("msg_3", "user", "file"),
        message("msg_4", "assistant", "tool"),
        message("msg_5", "user", "compaction"),
        message("msg_6", "assistant", "text"),
    ]);
    assert_eq!(last_user_message(&messages), Some("msg_3".into()));
    let summary = json!({ "info": { "id": "msg_summary", "role": "assistant", "summary": true }, "parts": [{ "type": "text" }] });
    let compacted_mid_turn = json!([
        message("msg_1", "user", "text"),
        message("msg_2", "assistant", "tool"),
        message("msg_3", "user", "compaction"),
        summary,
        message("msg_resumed", "user", "text"),
        message("msg_4", "assistant", "text"),
    ]);
    assert_eq!(last_user_message(&compacted_mid_turn), Some("msg_1".into()));
    assert_eq!(last_user_message(&json!([])), None);
    assert_eq!(last_user_message(&json!({ "error": "x" })), None);
}

#[test]
fn the_hook_reads_the_recent_messages_of_the_session() {
    let fake = Fake::new("hook", "1.18.31");
    fake.write(
        "messages.json",
        &json!([{ "info": { "id": "msg_user", "role": "user" }, "parts": [{ "type": "text" }] }])
            .to_string(),
    );
    let opencode = fake.adapter();
    let found = opencode.with_server(&fake.work(), |api| {
        let hook = UserMessageIds(Api {
            port: api.port,
            password: api.password.clone(),
        });
        Ok(hook.last_user_message_id(LOADED_SESSION))
    });
    assert_eq!(found, Ok(Some("msg_user".to_string())));
    let request = &fake.records("requests.jsonl")[0];
    assert_eq!(
        request["path"],
        format!("/session/{LOADED_SESSION}/message")
    );
    assert_eq!(request["query"]["limit"], json!([RECENT_MESSAGES]));
}

#[test]
fn the_hook_gives_no_id_without_an_answer() {
    let hook = UserMessageIds(Api::new().unwrap());
    assert_eq!(hook.last_user_message_id(LOADED_SESSION), None);
}

#[test]
fn the_terminal_runs_the_tui_in_the_worktree_with_its_peers_allowed() {
    let fake = Fake::new("terminal", "1.18.31");
    let work = fake.work();
    let extra_dirs = ["/workspace/peer-repo".to_string()];
    let ctx = LaunchContext {
        canonical_dir: &work,
        extra_dirs: &extra_dirs,
        branch_name: Some("feat/x"),
        session_store: Path::new("/tmp/unused"),
    };
    let spec = fake.adapter().terminal_launch(&ctx).unwrap();
    assert_eq!(spec.cwd, work);
    assert!(spec.args.ends_with(&[opencode_path(&fake), work.clone()]));
    assert_eq!(spec.env[0].0, CONFIG_ENV);
    assert!(spec.env[0].1.contains("/workspace/peer-repo/**"));
    assert!(OpenCode::new("/missing-test-agent")
        .terminal_launch(&ctx)
        .is_err());
}

fn opencode_path(fake: &Fake) -> String {
    fake.dir.join("opencode").to_string_lossy().into_owned()
}

#[test]
fn opencode_stays_out_of_the_composer_with_no_usage_or_alert_hooks() {
    let opencode = OpenCode::new("/missing-test-agent");
    assert_eq!((opencode.id(), opencode.label()), ("opencode", "OpenCode"));
    assert_eq!(
        opencode.capabilities(),
        AgentCapabilities {
            fork: None,
            review: false,
            rename: false,
            archive: false,
            models: true,
            effort: true,
            permission_modes: &[PermissionMode::Interactive],
            interrupt: true,
            steer: false,
            compact: false,
            images: true,
            headless: false,
            tool_rules: false,
            classifier_approval: false,
            read_only: false,
            structured_output: false,
        }
    );
    assert_eq!(opencode.fork_method(), ForkMethod::Relaunch);
    assert!(opencode.rename_session("/tmp", "ses_1", "x").is_err());
    assert!(opencode.archive_session("/tmp", "ses_1").is_err());
    assert!(!opencode.live_session_renames_itself());
    let hooks = opencode.alert_hooks();
    assert_eq!((hooks.agent, hooks.specs.len()), ("opencode", 0));
    assert!(!hooks.async_handlers);
    assert_eq!(opencode.usage_source().latest(), Ok(None));
}

#[test]
fn a_picked_conversation_that_cannot_load_fails_instead_of_starting_a_new_one() {
    use crate::commands::chat::test_support::{ChatSnapshot, ProviderOutput};
    let fake = Fake::new("pinned", "1.18.31");
    let request = ChatRequest {
        resume: Some("ses_gone".into()),
        pinned: true,
        ..chat_request(&fake.work(), Vec::new())
    };
    let mut provider = fake.adapter().chat_launch(request).unwrap().provider;
    let snapshot = ChatSnapshot::new(1);
    let mut out = ProviderOutput::default();
    provider.start(&mut out);
    for answer in [
        json!({ "jsonrpc": "2.0", "id": 1, "result": { "agentCapabilities": { "loadSession": true } } }),
        json!({ "jsonrpc": "2.0", "id": 2, "error": { "code": -32603, "message": "Session not found" } }),
    ] {
        provider.handle_line(&answer.to_string(), &snapshot, &mut out);
    }
    let methods: Vec<String> = out
        .writes
        .iter()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["method"].to_string())
        .collect();
    assert_eq!(methods, ["\"initialize\"", "\"session/load\""]);
}
