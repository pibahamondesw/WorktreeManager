use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::mpsc::Receiver;
use std::time::Instant;
use wtm_base::test_support::write_executable;

use super::*;
use crate::agents::permission::{PermissionPolicy, UnattendedPolicy};
use crate::chat::test_support::{
    ChatEvent, ChatProvider, ChatResponse, ChatSnapshot, ChatStatus, PendingKind, ProviderOutput,
};
use crate::chat::ItemKind;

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
        write_executable(&dir.join("opencode"), &script);
        Self { dir }
    }

    fn adapter(&self) -> OpenCode {
        OpenCode::new(self.dir.join("opencode").to_string_lossy(), None)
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
fn peers_are_allowed_without_prompting_and_the_primary_is_not_listed() {
    let config = task_config(&["/w/beta/task".into(), "/w/it's here".into()]);
    assert_eq!(
        config,
        json!({ "permission": { "external_directory": {
            "/w/beta/task/**": "allow",
            "/w/it's here/**": "allow",
        }}})
    );
    assert_eq!(
        task_config(&[]),
        json!({ "permission": { "external_directory": {} } })
    );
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
    assert!(!OpenCode::new("/missing-test-agent", None).installed());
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
    assert!(list.can_rename && list.can_archive);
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
    write_executable(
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
        Ok(session_api(api).last_user_message_id(LOADED_SESSION))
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
    let hook = SessionApi::new(Api::new().unwrap(), Opening::Reopen);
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
    assert!(OpenCode::new("/missing-test-agent", None)
        .terminal_launch(&ctx)
        .is_err());
}

fn opencode_path(fake: &Fake) -> String {
    fake.dir.join("opencode").to_string_lossy().into_owned()
}

#[test]
fn opencode_chats_and_runs_unattended_and_renames_archives_rewinds_steers_and_compacts() {
    let opencode = OpenCode::new("/missing-test-agent", None);
    assert_eq!((opencode.id(), opencode.label()), ("opencode", "OpenCode"));
    assert_eq!(
        opencode.capabilities(),
        AgentCapabilities {
            fork: Some(ForkMethod::Relaunch),
            review: false,
            rename: true,
            archive: true,
            models: true,
            effort: true,
            permission_modes: &[PermissionMode::Interactive, PermissionMode::Unattended],
            interrupt: true,
            steer: true,
            compact: true,
            images: true,
            headless: true,
            tool_rules: true,
            classifier_approval: false,
            read_only: true,
            structured_output: true,
        }
    );
    assert_eq!(opencode.fork_method(), ForkMethod::Relaunch);
    assert!(opencode.rename_session("/tmp", "ses_1", "x").is_err());
    assert!(opencode.archive_session("/tmp", "ses_1").is_err());
    assert!(opencode.live_session_renames_itself());
    let hooks = opencode.alert_hooks();
    assert_eq!((hooks.agent, hooks.specs.len()), ("opencode", 0));
    assert!(!hooks.async_handlers);
    assert_eq!(opencode.usage_source().latest(), Ok(None));
}

#[test]
fn a_picked_conversation_that_cannot_load_fails_instead_of_starting_a_new_one() {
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

fn requests_of(fake: &Fake, method: &str) -> Vec<Value> {
    fake.records("requests.jsonl")
        .into_iter()
        .filter(|request| request["method"] == method)
        .collect()
}

fn conversation_reads(fake: &Fake) -> Vec<Value> {
    let conversation = format!("/session/{MAIN_SESSION}");
    requests_of(fake, "GET")
        .into_iter()
        .filter(|request| request["path"].as_str().unwrap().starts_with(&conversation))
        .collect()
}

fn launched_password(fake: &Fake) -> String {
    fake.records("launches.jsonl")[0]["env"]["OPENCODE_SERVER_PASSWORD"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn a_closed_conversation_is_renamed_in_opencode() {
    let fake = Fake::new("rename", "1.18.31");
    fake.adapter()
        .rename_session(&fake.work(), "ses_1", "New name")
        .unwrap();
    let patch = &requests_of(&fake, "PATCH")[0];
    assert_eq!(patch["path"], "/session/ses_1");
    assert_eq!(patch["body"], json!({ "title": "New name" }));
    assert_eq!(fake.records("launches.jsonl")[0]["args"][0], "serve");
}

#[test]
fn a_conversation_is_archived_in_opencode_with_the_time_it_was() {
    let fake = Fake::new("archive", "1.18.31");
    let before = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    fake.adapter()
        .archive_session(&fake.work(), "ses_1")
        .unwrap();
    let patch = &requests_of(&fake, "PATCH")[0];
    assert_eq!(patch["path"], "/session/ses_1");
    assert!(patch["body"]["time"]["archived"].as_u64().unwrap() >= before);
}

#[test]
fn http_errors_name_the_status_without_the_password() {
    let fake = Fake::new("refused", "1.18.31");
    fake.write("status", "500");
    let opencode = fake.adapter();
    let renamed = opencode
        .rename_session(&fake.work(), "ses_1", "x")
        .unwrap_err();
    let password = launched_password(&fake);
    assert_eq!(
        renamed,
        "Cannot rename the OpenCode conversation: HTTP status server error (500 Internal Server Error)"
    );
    let archived = opencode.archive_session(&fake.work(), "ses_1").unwrap_err();
    assert!(
        archived.starts_with("Cannot archive the OpenCode conversation: HTTP status server error")
    );
    for error in [renamed, archived] {
        assert!(!error.contains(&password) && !error.contains("127.0.0.1"));
    }
}

fn session_api(api: &Api) -> SessionApi {
    SessionApi::new(
        Api {
            port: api.port,
            password: api.password.clone(),
        },
        Opening::Reopen,
    )
}

#[test]
fn the_open_conversation_is_renamed_through_its_own_process_and_compacts_with_a_command() {
    let fake = Fake::new("live-rename", "1.18.31");
    let renamed = fake.adapter().with_server(&fake.work(), |api| {
        session_api(api).rename("ses_live", "Live")
    });
    assert_eq!(renamed, Ok(()));
    let patch = &requests_of(&fake, "PATCH")[0];
    assert_eq!(patch["path"], "/session/ses_live");
    assert_eq!(patch["body"], json!({ "title": "Live" }));
    assert_eq!(
        SessionApi::new(Api::new().unwrap(), Opening::Reopen).compact_command(),
        Some("/compact")
    );
}

#[test]
fn summaries_a_compaction_left_replay_as_compactions() {
    let fake = Fake::new("summaries", "1.18.31");
    fake.write(
        "agent.jsonl",
        &agent_lines(include_str!(
            "../chat/acp/fixtures/03-session-load-replay.jsonl"
        )),
    );
    let summary = "msg_27dc805940013OWNv0qMA7mUZ6";
    fake.write(
        "messages.json",
        &json!([
            { "info": { "id": "msg_27dc80591001HMo01h7mURm80I", "role": "user", "summary": { "diffs": [] } } },
            { "info": { "id": summary, "role": "assistant", "summary": true }, "parts": [{ "id": "prt_reasoning", "type": "reasoning" }, { "id": "prt_text", "type": "text" }] },
        ])
        .to_string(),
    );
    let items = fake
        .adapter()
        .history(&fake.work(), LOADED_SESSION, None)
        .unwrap();
    let last = items.last().unwrap();
    assert_eq!(
        (last.id.as_str(), last.kind, last.text.as_str()),
        (
            format!("compaction-{summary}").as_str(),
            ItemKind::Notice,
            "Context compacted"
        )
    );
    assert_eq!(items[2].kind, ItemKind::User);
    let found = fake
        .adapter()
        .with_server(&fake.work(), |api| Ok(session_api(api).summaries("ses_1")));
    assert_eq!(
        found,
        Ok(HashSet::from([
            summary.to_string(),
            "prt_reasoning".to_string()
        ]))
    );
    assert!(SessionApi::new(Api::new().unwrap(), Opening::Reopen)
        .summaries("ses_1")
        .is_empty());
}

fn message(id: &str, role: &str) -> Value {
    json!({ "info": { "id": id, "role": role } })
}

fn fork_request<'a>(cwd: &'a str, item_id: &'a str, handoff: Option<&'a str>) -> ForkRequest<'a> {
    ForkRequest {
        cwd,
        extra_dirs: &[],
        fork_id: "unused-fork-id",
        source: "ses_src",
        pending_source: None,
        item_id,
        handoff,
    }
}

fn forking(tag: &str, copies: Value) -> Fake {
    let fake = Fake::new(tag, "1.18.31");
    fake.write(
        "messages-ses_src.json",
        &json!([
            message("msg_u1", "user"),
            message("msg_a1", "assistant"),
            message("msg_u2", "user"),
            message("msg_a2", "assistant"),
        ])
        .to_string(),
    );
    fake.write("fork.json", &json!({ "id": "ses_fork" }).to_string());
    fake.write("messages-ses_fork.json", &copies.to_string());
    fake
}

/// The prompt of the first message the forked chat sends, once its conversation is loaded.
fn first_prompt(launch: Launch) -> (Vec<Value>, Value) {
    let mut provider = launch.provider;
    let snapshot = ChatSnapshot::new(1);
    let mut out = ProviderOutput::default();
    provider.start(&mut out);
    for answer in [
        json!({ "jsonrpc": "2.0", "id": 1, "result": { "agentCapabilities": { "loadSession": true } } }),
        json!({ "jsonrpc": "2.0", "id": 2, "result": { "sessionId": "ses_fork" } }),
    ] {
        provider.handle_line(&answer.to_string(), &snapshot, &mut out);
    }
    provider.send("next", &[], &mut out).unwrap();
    let writes: Vec<Value> = out
        .writes
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let prompt = writes.last().unwrap()["params"]["prompt"].clone();
    (writes, prompt)
}

#[test]
fn rewinding_forks_before_the_message_and_resumes_the_fork_with_each_copy_paired() {
    let fake = forking(
        "fork",
        json!([message("msg_c1", "user"), message("msg_c2", "assistant")]),
    );
    let work = fake.work();
    let forked = fake
        .adapter()
        .fork_launch(fork_request(&work, "msg_u2", Some("digest")))
        .unwrap();
    assert_eq!(
        (forked.source.as_str(), forked.conversation.as_str()),
        ("ses_src", "ses_fork")
    );
    assert_eq!(
        forked.copied,
        [
            ("msg_u1".to_string(), "msg_c1".to_string()),
            ("msg_a1".to_string(), "msg_c2".to_string()),
        ]
    );
    let post = &requests_of(&fake, "POST")[0];
    assert_eq!(post["path"], "/session/ses_src/fork");
    assert_eq!(post["body"], json!({ "messageID": "msg_u2" }));
    let (writes, prompt) = first_prompt(forked.launch);
    assert_eq!(writes[1]["method"], "session/load");
    assert_eq!(writes[1]["params"]["sessionId"], "ses_fork");
    assert_eq!(prompt, json!([{ "type": "text", "text": "next" }]));
}

#[test]
fn rewinding_to_the_first_message_seeds_the_empty_fork_with_the_handoff() {
    let fake = forking("fork-empty", json!([]));
    let work = fake.work();
    let forked = fake
        .adapter()
        .fork_launch(fork_request(&work, "msg_u1", Some("digest")))
        .unwrap();
    assert!(forked.copied.is_empty());
    let (_, prompt) = first_prompt(forked.launch);
    assert_eq!(prompt[0]["text"], "digest");
}

#[test]
fn a_message_opencode_has_no_id_for_is_not_forked() {
    let fake = forking("fork-unknown", json!([]));
    let work = fake.work();
    let error = fake
        .adapter()
        .fork_launch(fork_request(&work, "4b3f-chat-item", None))
        .err()
        .unwrap();
    assert_eq!(
        error,
        "Cannot rewind the OpenCode conversation: OpenCode has no id for this message yet"
    );
    assert!(requests_of(&fake, "POST").is_empty());
    assert!(OpenCode::new("/missing-test-agent", None)
        .fork_launch(fork_request(&work, "msg_u1", None))
        .is_err());
}

#[test]
fn a_fork_opencode_does_not_name_fails() {
    let fake = forking("fork-unnamed", json!([]));
    fake.write("fork.json", "{}");
    let work = fake.work();
    let error = fake
        .adapter()
        .fork_launch(fork_request(&work, "msg_u1", None))
        .err()
        .unwrap();
    assert_eq!(
        error,
        "Cannot rewind the OpenCode conversation: OpenCode did not name the fork"
    );
}

#[test]
fn a_fork_that_cannot_be_read_is_archived() {
    let fake = forking("fork-unreadable", json!([]));
    fs::remove_file(fake.dir.join("messages-ses_fork.json")).unwrap();
    let work = fake.work();
    let error = fake
        .adapter()
        .fork_launch(fork_request(&work, "msg_u2", None))
        .err()
        .unwrap();
    assert!(
        error.starts_with("Cannot rewind the OpenCode conversation: "),
        "{error}"
    );
    let archived = &requests_of(&fake, "PATCH")[0];
    assert_eq!(archived["path"], "/session/ses_fork");
    assert!(archived["body"]["time"]["archived"].as_u64().is_some());
}

#[test]
fn a_fork_opencode_refuses_fails_with_its_status() {
    let fake = forking("fork-refused", json!([]));
    fake.write("status", "409");
    let work = fake.work();
    let error = fake
        .adapter()
        .fork_launch(fork_request(&work, "msg_u1", None))
        .err()
        .unwrap();
    assert_eq!(
        error,
        "Cannot rewind the OpenCode conversation: HTTP status client error (409 Conflict)"
    );
}

#[test]
fn launches_get_different_ports_the_system_does_not_assign_on_its_own() {
    let ports = [free_port().unwrap(), free_port().unwrap()];
    assert_ne!(ports[0], ports[1]);
    assert!(ports.iter().all(|port| PORTS.contains(&u32::from(*port))));
}

#[test]
fn a_taken_port_is_skipped() {
    let listener = TcpListener::bind((HOSTNAME, 0)).unwrap();
    let taken = listener.local_addr().unwrap().port();
    let free = free_port().unwrap();
    assert_eq!(first_free([taken, free].into_iter()), Ok(free));
    assert_eq!(
        first_free([taken].into_iter()),
        Err("No free port for OpenCode".into())
    );
}

const MAIN_SESSION: &str = "ses_main";
const DEADLINE: Duration = Duration::from_secs(20);

/// Waits until the launched fake answers HTTP, as `opencode acp` does before it reads ACP.
fn wait_for_api(fake: &Fake) {
    let started = Instant::now();
    loop {
        let launch = fake.records("launches.jsonl").into_iter().next();
        let api = launch.map(|launch| {
            let args = launch["args"].as_array().unwrap().clone();
            let port = args
                .iter()
                .skip_while(|arg| *arg != "--port")
                .nth(1)
                .and_then(|port| port.as_str()?.parse().ok())
                .unwrap();
            Api {
                port,
                password: launch["env"]["OPENCODE_SERVER_PASSWORD"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            }
        });
        if api.is_some_and(|api| api.healthy()) {
            return;
        }
        assert!(started.elapsed() < DEADLINE, "the fake never answered HTTP");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Starts the fake `opencode acp` for `request` and opens `MAIN_SESSION` in it.
fn open_main_session(
    fake: &Fake,
    request: ChatRequest,
) -> (Child, Box<dyn ChatProvider>, ProviderOutput) {
    let mut launch = fake.adapter().chat_launch(request).unwrap();
    let child = launch
        .command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut provider = launch.provider;
    let snapshot = ChatSnapshot::new(1);
    let mut out = ProviderOutput::default();
    provider.start(&mut out);
    provider.handle_line(
        &json!({ "jsonrpc": "2.0", "id": 1, "result": { "agentCapabilities": {} } }).to_string(),
        &snapshot,
        &mut out,
    );
    wait_for_api(fake);
    provider.handle_line(
        &json!({ "jsonrpc": "2.0", "id": 2, "result": { "sessionId": MAIN_SESSION } }).to_string(),
        &snapshot,
        &mut out,
    );
    (child, provider, out)
}

/// A running fake `opencode acp` whose provider follows `MAIN_SESSION`.
struct Following {
    child: Child,
    provider: Box<dyn ChatProvider>,
    signals: Receiver<()>,
    snapshot: ChatSnapshot,
    resolved: Vec<String>,
}

impl Following {
    fn start(fake: &Fake) -> Self {
        fake.write("agent.jsonl", "");
        fake.write(
            "session-info.json",
            &json!({
                "ses_child": { "id": "ses_child", "parentID": MAIN_SESSION },
                "ses_grandchild": { "id": "ses_grandchild", "parentID": "ses_child" },
                "ses_other": { "id": "ses_other" },
                "ses_other_child": { "id": "ses_other_child", "parentID": "ses_other" },
            })
            .to_string(),
        );
        let (child, mut provider, _) =
            open_main_session(fake, chat_request(&fake.work(), Vec::new()));
        let signals = provider.side_channel().unwrap();
        Self {
            child,
            provider,
            signals,
            snapshot: ChatSnapshot::new(1),
            resolved: Vec::new(),
        }
    }

    /// The requests raised until `count` have been, in order.
    fn pending(&mut self, count: usize) -> Vec<(String, PendingKind, String)> {
        let mut pending = Vec::new();
        self.poll_until(|event| {
            if let ChatEvent::Pending { request } = event {
                pending.push((request.id, request.kind, request.title));
            }
            pending.len() >= count
        });
        pending
    }

    fn resolved(&mut self, id: &str) {
        if !self.resolved.iter().any(|resolved| resolved == id) {
            self.poll_until(
                |event| matches!(event, ChatEvent::Resolved { id: resolved } if resolved == id),
            );
        }
    }

    fn poll_until(&mut self, mut done: impl FnMut(ChatEvent) -> bool) {
        let started = Instant::now();
        loop {
            assert!(started.elapsed() < DEADLINE, "timed out polling the hooks");
            if self
                .signals
                .recv_timeout(Duration::from_millis(100))
                .is_err()
            {
                continue;
            }
            let mut out = ProviderOutput::default();
            self.provider.poll(&mut out);
            for event in &out.events {
                if let ChatEvent::Resolved { id } = event {
                    self.resolved.push(id.clone());
                }
            }
            if out.events.into_iter().any(&mut done) {
                return;
            }
        }
    }

    fn respond(&mut self, id: &str, response: ChatResponse) {
        let mut out = ProviderOutput::default();
        self.provider
            .respond(id, &response, &self.snapshot, &mut out)
            .unwrap();
    }
}

impl Drop for Following {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn http_request(id: &str, session: &str, extra: Value) -> Value {
    let mut request = json!({ "id": id, "sessionID": session });
    request
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    request
}

fn bash_permission(id: &str, session: &str) -> Value {
    http_request(
        id,
        session,
        json!({
            "permission": "bash",
            "patterns": ["ls -1"],
            "metadata": { "command": "ls -1" },
            "tool": { "messageID": "msg_1", "callID": "call_1" },
        }),
    )
}

fn color_question(id: &str, session: &str) -> Value {
    http_request(
        id,
        session,
        json!({ "questions": [
            {
                "question": "Which color do you prefer?",
                "header": "Color",
                "options": [{ "label": "Red", "description": "Warm" }, { "label": "Blue" }],
            },
            { "question": "Which sizes?", "header": "Size", "options": [], "multiple": true, "custom": false },
        ] }),
    )
}

fn posts_until(fake: &Fake, count: usize) -> Vec<(String, Value)> {
    let started = Instant::now();
    loop {
        let posts: Vec<(String, Value)> = fake
            .records("requests.jsonl")
            .into_iter()
            .filter(|request| request["method"] == "POST")
            .map(|request| {
                (
                    request["path"].as_str().unwrap().to_string(),
                    request["body"].clone(),
                )
            })
            .collect();
        if posts.len() >= count {
            return posts;
        }
        assert!(started.elapsed() < DEADLINE, "only {posts:?} were posted");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn subagent_permissions_and_questions_are_raised_and_answered_over_http() {
    let fake = Fake::new("requests", "1.18.31");
    fake.write(
        "permissions.json",
        &json!([
            bash_permission("per_own", MAIN_SESSION),
            bash_permission("per_other", "ses_other_child"),
            bash_permission("per_unknown", "ses_unknown"),
            bash_permission("per_child", "ses_child"),
        ])
        .to_string(),
    );
    fake.write(
        "questions.json",
        &json!([
            color_question("que_other", "ses_other"),
            color_question("que_main", MAIN_SESSION),
        ])
        .to_string(),
    );
    let mut following = Following::start(&fake);
    let pending = following.pending(2);
    assert_eq!(pending[0].0, "hook-per_child");
    assert_eq!(pending[0].2, "Run command");
    assert_eq!(pending[1].0, "hook-que_main");
    let PendingKind::Question { questions } = &pending[1].1 else {
        panic!("{:?} is not a question", pending[1].1);
    };
    let shapes: Vec<_> = questions
        .iter()
        .map(|question| {
            (
                question.id.as_str(),
                question.header.as_str(),
                question.options.len(),
                question.allow_other,
                question.multi_select,
            )
        })
        .collect();
    assert_eq!(
        shapes,
        [
            ("0", "Color", 2, true, false),
            ("1", "Size", 0, false, true)
        ]
    );
    assert_eq!(questions[0].options[0].description.as_deref(), Some("Warm"));

    following.respond(
        "hook-que_main",
        ChatResponse {
            answers: HashMap::from([("0".to_string(), vec!["Red".to_string()])]),
            ..Default::default()
        },
    );
    following.respond(
        "hook-per_child",
        ChatResponse {
            decision: Some("allowAlways".into()),
            ..Default::default()
        },
    );
    let mut posts = posts_until(&fake, 2);
    posts.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        posts,
        [
            (
                "/permission/per_child/reply".to_string(),
                json!({ "reply": "always" })
            ),
            (
                "/question/que_main/reply".to_string(),
                json!({ "answers": [["Red"], []] })
            ),
        ]
    );
}

#[test]
fn requests_raised_while_the_stream_was_down_are_collected_on_reconnect() {
    let fake = Fake::new("reconnect", "1.18.31");
    let asked = |kind: &str, request: Value| json!({ "type": kind, "properties": request });
    fake.write(
        "events.jsonl",
        &[
            asked("question.asked", color_question("que_other", "ses_other")),
            asked("question.asked", json!({ "id": "que_no_session" })),
            asked("permission.asked", bash_permission("per_own", MAIN_SESSION)),
            json!({ "type": "session.idle", "properties": { "sessionID": MAIN_SESSION } }),
            asked(
                "permission.asked",
                http_request(
                    "per_edit",
                    "ses_grandchild",
                    json!({ "permission": "edit", "patterns": ["src/app.rs"], "metadata": { "filepath": "src/app.rs" } }),
                ),
            ),
        ]
        .map(|event| format!("{event}\n"))
        .concat(),
    );
    let mut following = Following::start(&fake);
    let first = following.pending(1);
    assert_eq!(first[0].0, "hook-per_edit");
    assert_eq!(first[0].2, "Allow edit src/app.rs?");

    fake.write(
        "permissions.json",
        &json!([bash_permission("per_later", "ses_child")]).to_string(),
    );
    let later = following.pending(1);
    assert_eq!(later[0].0, "hook-per_later");
    following.respond("hook-per_later", ChatResponse::default());
    assert_eq!(
        posts_until(&fake, 1),
        [(
            "/permission/per_later/reply".to_string(),
            json!({ "reply": "reject" })
        )]
    );
}

#[test]
fn a_cancelled_question_is_rejected_and_a_cancelled_permission_refused() {
    use requests::{reply, Kind};
    assert_eq!(
        reply(
            "que_1",
            Kind::Question { count: 1 },
            HookAnswer::Question(None)
        ),
        ("/question/que_1/reject".to_string(), json!({}))
    );
    assert_eq!(
        reply("per_1", Kind::Permission, HookAnswer::Permission(None)),
        (
            "/permission/per_1/reply".to_string(),
            json!({ "reply": "reject" })
        )
    );
}

#[test]
fn a_permission_without_patterns_is_titled_by_its_kind() {
    let request = requests::acp_permission(&json!({ "id": "per_1", "permission": "webfetch" }));
    assert_eq!(request["toolCall"]["title"], "webfetch");
    assert_eq!(request["toolCall"]["toolCallId"], "per_1");
    assert_eq!(request["toolCall"]["kind"], "other");
}

#[test]
fn a_request_opencode_settles_on_its_own_is_withdrawn() {
    let fake = Fake::new("settled", "1.18.31");
    let event = |kind: &str, properties: Value| json!({ "type": kind, "properties": properties });
    fake.write(
        "events.jsonl",
        &[
            event(
                "permission.asked",
                bash_permission("per_sibling", "ses_child"),
            ),
            event("question.rejected", json!({ "sessionID": "ses_child" })),
            event(
                "permission.replied",
                json!({ "sessionID": "ses_other", "requestID": "per_unknown", "reply": "reject" }),
            ),
            event(
                "permission.replied",
                json!({ "sessionID": "ses_child", "requestID": "per_sibling", "reply": "reject" }),
            ),
        ]
        .map(|event| format!("{event}\n"))
        .concat(),
    );
    let mut following = Following::start(&fake);
    assert_eq!(following.pending(1)[0].0, "hook-per_sibling");
    following.resolved("hook-per_sibling");
    let mut out = ProviderOutput::default();
    let snapshot = ChatSnapshot::new(1);
    assert!(following
        .provider
        .respond(
            "hook-per_sibling",
            &ChatResponse::default(),
            &snapshot,
            &mut out
        )
        .is_err());
}

/// Stops the fake `opencode acp` a test started.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn unattended(fake: &Fake, policy: &UnattendedPolicy) -> ChatRequest {
    ChatRequest {
        permission: PermissionPolicy::Unattended(policy.clone()),
        ..chat_request(&fake.work(), Vec::new())
    }
}

fn statuses(out: &ProviderOutput) -> Vec<ChatStatus> {
    out.events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Status { status } => Some(status.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn an_unattended_session_adds_its_steps_rules_before_its_first_message() {
    let fake = Fake::new("unattended", "1.18.31");
    fake.write("agent.jsonl", "");
    let policy = UnattendedPolicy {
        read_only: true,
        ..UnattendedPolicy::default()
    };
    let (child, _, out) = open_main_session(&fake, unattended(&fake, &policy));
    let _running = Running(child);
    let patches = requests_of(&fake, "PATCH");
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0]["path"], format!("/session/{MAIN_SESSION}"));
    assert_eq!(
        patches[0]["body"],
        json!({ "permission": session_rules::unattended_rules(&policy).unwrap() })
    );
    assert!(conversation_reads(&fake).is_empty());
    assert_eq!(out.conversation.as_deref(), Some(MAIN_SESSION));
    assert_eq!(statuses(&out).last(), Some(&ChatStatus::Idle));
}

#[test]
fn an_unattended_session_whose_rules_cannot_be_applied_fails_without_a_conversation() {
    let fake = Fake::new("unattended-refused", "1.18.31");
    fake.write("agent.jsonl", "");
    fake.write("status", "500");
    let (child, _, out) = open_main_session(&fake, unattended(&fake, &UnattendedPolicy::default()));
    let _running = Running(child);
    assert_eq!(out.conversation, None);
    assert_eq!(
        statuses(&out),
        [ChatStatus::Failed {
            message: "Cannot apply the step's permissions to the OpenCode conversation: HTTP status server error (500 Internal Server Error)".into()
        }]
    );
}

#[test]
fn an_unattended_session_fails_when_opencode_does_not_keep_its_rules() {
    let fake = Fake::new("unattended-dropped", "1.18.31");
    fake.write("agent.jsonl", "");
    fake.write("patched.json", &json!({ "id": MAIN_SESSION }).to_string());
    let (child, _, out) = open_main_session(&fake, unattended(&fake, &UnattendedPolicy::default()));
    let _running = Running(child);
    assert_eq!(out.conversation, None);
    assert_eq!(
        statuses(&out),
        [ChatStatus::Failed {
            message: "Cannot apply the step's permissions to the OpenCode conversation: OpenCode did not keep them".into()
        }]
    );
}

#[test]
fn an_unattended_session_offers_no_always_allow() {
    let fake = Fake::new("unattended-once", "1.18.31");
    fake.write("agent.jsonl", "");
    let (child, mut provider, _) =
        open_main_session(&fake, unattended(&fake, &UnattendedPolicy::default()));
    let _running = Running(child);
    let mut snapshot = ChatSnapshot::new(1);
    let mut out = ProviderOutput::default();
    provider.handle_line(
        &json!({ "jsonrpc": "2.0", "id": 9, "method": "session/request_permission", "params": {
            "sessionId": MAIN_SESSION,
            "toolCall": { "toolCallId": "call_1", "title": "ls", "kind": "execute", "rawInput": { "command": "ls" } },
            "options": [
                { "optionId": "once", "kind": "allow_once", "name": "Allow once" },
                { "optionId": "always", "kind": "allow_always", "name": "Always allow" },
                { "optionId": "reject", "kind": "reject_once", "name": "Reject" },
            ],
        } })
        .to_string(),
        &snapshot,
        &mut out,
    );
    for event in &out.events {
        snapshot.apply(event);
    }
    let PendingKind::Approval { decisions, .. } = &snapshot.pending[0].kind else {
        panic!("not an approval");
    };
    assert!(decisions
        .iter()
        .all(|decision| decision.id != "allowAlways"));
}

#[test]
fn an_unattended_rule_outside_the_opencode_form_refuses_the_launch() {
    let fake = Fake::new("unattended-rule", "1.18.31");
    let policy = UnattendedPolicy {
        deny: vec!["Bash(git push *)".into()],
        ..UnattendedPolicy::default()
    };
    let error = fake
        .adapter()
        .chat_launch(unattended(&fake, &policy))
        .err()
        .unwrap();
    assert!(error.ends_with(": Bash(git push *)"), "{error}");
    assert!(fake.records("launches.jsonl").is_empty());
}

fn reopened_with(tag: &str, stored: Value) -> (Fake, Running, ProviderOutput) {
    let fake = Fake::new(tag, "1.18.31");
    fake.write("agent.jsonl", "");
    fake.write(
        "session-info.json",
        &json!({ MAIN_SESSION: { "id": MAIN_SESSION, "permission": stored } }).to_string(),
    );
    let (child, _, out) = open_main_session(&fake, chat_request(&fake.work(), Vec::new()));
    (fake, Running(child), out)
}

#[test]
fn the_owners_chat_asks_again_for_what_a_step_decided() {
    let (fake, _running, out) = reopened_with(
        "reopen",
        json!([
            { "permission": "bash", "pattern": "git push *", "action": "deny" },
            { "permission": "bash", "pattern": "git diff*", "action": "allow" },
            { "permission": "edit", "pattern": "*", "action": "ask" },
        ]),
    );
    let patches = requests_of(&fake, "PATCH");
    assert_eq!(patches.len(), 1);
    assert_eq!(
        patches[0]["body"],
        json!({ "permission": [
            { "permission": "bash", "pattern": "git push *", "action": "ask" },
            { "permission": "bash", "pattern": "git diff*", "action": "ask" },
        ] })
    );
    assert_eq!(statuses(&out).last(), Some(&ChatStatus::Idle));
}

#[test]
fn the_owners_chat_changes_nothing_in_a_conversation_without_decided_rules() {
    let (fake, _running, out) = reopened_with(
        "reopen-asked",
        json!([{ "permission": "bash", "pattern": "*", "action": "ask" }]),
    );
    assert_eq!(conversation_reads(&fake).len(), 1);
    assert!(requests_of(&fake, "PATCH").is_empty());
    assert_eq!(out.conversation.as_deref(), Some(MAIN_SESSION));
}

#[test]
fn the_owners_chat_opens_when_its_conversation_cannot_be_read() {
    let fake = Fake::new("reopen-unreadable", "1.18.31");
    fake.write("agent.jsonl", "");
    let (child, _, out) = open_main_session(&fake, chat_request(&fake.work(), Vec::new()));
    let _running = Running(child);
    assert!(requests_of(&fake, "PATCH").is_empty());
    assert_eq!(statuses(&out).last(), Some(&ChatStatus::Idle));
}
