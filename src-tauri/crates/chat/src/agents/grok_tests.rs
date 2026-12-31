use std::fs;
use std::path::{Path, PathBuf};
use wtm_base::agent_session::BlockKind;
use wtm_base::test_support::write_executable;

use super::*;
use crate::agents::permission::{Grant, UnattendedPolicy};
use crate::chat::test_support::{
    ChatEvent, ChatProvider, ChatSnapshot, ChatStatus, PendingKind, ProviderOutput,
};
use crate::chat::ItemKind;

const SOURCE: &str = "6f1c9a52-source";

struct Fake {
    dir: PathBuf,
}

impl Fake {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("wtm-agent-grok-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("work")).unwrap();
        let dir = fs::canonicalize(dir).unwrap();
        fs::write(
            dir.join("fake_grok.py"),
            include_str!("fixtures/fake_grok.py"),
        )
        .unwrap();
        let script = format!(
            "#!/bin/sh\nexec /usr/bin/python3 -u '{}' \"$@\"\n",
            dir.join("fake_grok.py").display()
        );
        let program = dir.join("grok");
        write_executable(&program, &script);
        Self { dir }
    }

    fn adapter(&self) -> Grok {
        Grok::new(self.program(), None)
    }

    fn program(&self) -> String {
        self.dir.join("grok").to_string_lossy().into_owned()
    }

    fn work(&self) -> String {
        self.dir.join("work").to_string_lossy().into_owned()
    }

    fn answer(&self, answers: Value) {
        fs::write(self.dir.join("answers.json"), answers.to_string()).unwrap();
    }

    fn records(&self, name: &str) -> Vec<Value> {
        fs::read_to_string(self.dir.join(name))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The params of each request the agent received for `method`.
    fn requests(&self, method: &str) -> Vec<Value> {
        self.records("requests.jsonl")
            .into_iter()
            .filter(|request| request["method"] == method)
            .map(|request| request["params"].clone())
            .collect()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn chat_request(cwd: &str) -> ChatRequest {
    ChatRequest {
        cwd: cwd.to_string(),
        extra_dirs: Vec::new(),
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

fn user_chunk(id: &str, index: u64, content: Value) -> Value {
    json!({
        "sessionUpdate": "user_message_chunk", "content": content,
        "_meta": { "messageId": id, "promptIndex": index },
    })
}

fn said(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn reply(text: &str) -> Value {
    json!({ "sessionUpdate": "agent_message_chunk", "content": said(text) })
}

/// A conversation of three turns, the second of which also sent an image.
fn three_turns() -> Value {
    json!([
        user_chunk("m-alpha", 0, said("Reply with alpha")),
        reply("alpha"),
        user_chunk("m-beta", 1, said("What color is this?")),
        user_chunk(
            "m-beta",
            1,
            json!({ "type": "image", "mimeType": "image/png", "data": "iVBORw0K" })
        ),
        reply("blue"),
        user_chunk("m-gamma", 2, said("Reply with gamma")),
        reply("gamma"),
    ])
}

fn fork_request<'a>(cwd: &'a str, item_id: &'a str, handoff: Option<&'a str>) -> ForkRequest<'a> {
    ForkRequest {
        cwd,
        extra_dirs: &[],
        fork_id: "unused",
        source: SOURCE,
        pending_source: None,
        item_id,
        handoff,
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

fn feed(provider: &mut dyn ChatProvider, message: Value) -> ProviderOutput {
    let mut out = ProviderOutput::default();
    provider.handle_line(&message.to_string(), &ChatSnapshot::new(1), &mut out);
    out
}

fn answered(id: u64, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

#[test]
fn grok_chats_steers_rewinds_renames_and_runs_unattended_but_does_not_archive() {
    let grok = Grok::new("/missing-test-agent", None);
    assert_eq!((grok.id(), grok.label()), ("grok", "Grok Build"));
    assert_eq!(
        grok.capabilities(),
        AgentCapabilities {
            fork: Some(ForkMethod::Relaunch),
            review: false,
            rename: true,
            archive: false,
            models: true,
            effort: true,
            permission_modes: &[PermissionMode::Interactive, PermissionMode::Unattended],
            interrupt: true,
            steer: true,
            compact: false,
            images: true,
            headless: true,
            tool_rules: true,
            classifier_approval: true,
            read_only: true,
            structured_output: true,
        }
    );
    assert_eq!(grok.fork_method(), ForkMethod::Relaunch);
    assert!(grok.archive_session("/tmp", SOURCE).is_err());
    assert!(!grok.live_session_renames_itself());
    let hooks = grok.alert_hooks();
    assert_eq!((hooks.agent, hooks.specs.len()), ("grok", 0));
    assert!(!hooks.async_handlers);
    assert_eq!(grok.usage_source().latest(), Ok(None));
}

#[test]
fn a_missing_cli_is_not_installed_and_fails_every_launch() {
    let grok = Grok::new("/missing-test-agent", None);
    assert!(!grok.installed());
    let missing = Some(MISSING_CLI.to_string());
    assert_eq!(grok.chat_launch(chat_request("/tmp")).err(), missing);
    assert_eq!(grok.sessions("/tmp", None).err(), missing);
    assert_eq!(grok.history("/tmp", SOURCE, None).err(), missing);
    assert_eq!(grok.rename_session("/tmp", SOURCE, "x").err(), missing);
    assert_eq!(signing_in(&grok, "/tmp").0.err(), missing);
    assert_eq!(
        grok.fork_launch(fork_request("/tmp", "m-alpha", None))
            .err(),
        missing
    );
    let ctx = LaunchContext {
        canonical_dir: "/tmp",
        extra_dirs: &[],
        branch_name: None,
        session_store: Path::new("/tmp/unused"),
    };
    assert_eq!(grok.terminal_launch(&ctx).err(), missing);
}

#[test]
fn chat_runs_the_acp_agent_in_the_worktree_without_updating_itself() {
    let fake = Fake::new("launch");
    let launch = fake
        .adapter()
        .chat_launch(chat_request(&fake.work()))
        .unwrap();
    let args = args_of(&launch.command);
    assert_eq!(
        args[args.len() - 4..],
        [
            fake.program(),
            NO_AUTO_UPDATE.into(),
            "agent".into(),
            "stdio".into()
        ]
    );
    assert!(launch
        .command
        .get_envs()
        .any(|(key, value)| key == FOLDER_TRUST_ENV && value == Some("0".as_ref())));
    assert_eq!(
        launch.command.get_current_dir(),
        Some(Path::new(&fake.work()))
    );
    assert!(launch.history.is_empty());
}

fn unattended(fake: &Fake, policy: UnattendedPolicy) -> ChatRequest {
    ChatRequest {
        permission: PermissionPolicy::Unattended(policy),
        ..chat_request(&fake.work())
    }
}

fn env_of(command: &Command, key: &str) -> Option<String> {
    command
        .get_envs()
        .find(|(name, _)| *name == key)
        .and_then(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
}

/// The provider of `request`'s launch, through its `initialize`, and what it sent to open the
/// session.
fn opened(fake: &Fake, request: ChatRequest) -> (Box<dyn ChatProvider>, Value) {
    let mut provider = fake.adapter().chat_launch(request).unwrap().provider;
    provider.start(&mut ProviderOutput::default());
    let out = feed(
        provider.as_mut(),
        answered(1, json!({ "agentCapabilities": { "loadSession": true } })),
    );
    let sent = serde_json::from_str(&out.writes[0]).unwrap();
    (provider, sent)
}

#[test]
fn unattended_chats_run_the_policy_rules_in_their_own_agent() {
    let fake = Fake::new("unattended-rules");
    let policy = UnattendedPolicy {
        allow: vec!["Bash(cargo test *)".into()],
        deny: vec!["WebFetch".into()],
        grants: vec![Grant::Push],
        ..UnattendedPolicy::default()
    };
    let launch = fake
        .adapter()
        .chat_launch(unattended(&fake, policy))
        .unwrap();
    let args = args_of(&launch.command);
    let flags = &args[args.iter().position(|arg| *arg == fake.program()).unwrap() + 1..];
    let pairs = |flag: &str| -> Vec<String> {
        flags
            .windows(2)
            .filter(|pair| pair[0] == flag)
            .map(|pair| pair[1].clone())
            .collect()
    };
    assert_eq!(flags[0], NO_AUTO_UPDATE);
    assert_eq!(flags[flags.len() - 3..], ["agent", "--no-leader", "stdio"]);
    assert_eq!(pairs("--allow"), ["Bash(cargo test *)", "Bash(git push *)"]);
    let deny = pairs("--deny");
    assert_eq!(deny[0], "WebFetch");
    assert!(deny.contains(&"Bash(gh pr create *)".to_string()));
    assert!(deny.contains(&"Bash(git push *--force*)".to_string()));
    assert!(deny.contains(&"Bash(* git push *--force*)".to_string()));
    assert!(!deny.contains(&"Bash(git push *)".to_string()));
    assert_eq!(
        env_of(&launch.command, FOLDER_TRUST_ENV).as_deref(),
        Some("0")
    );
    assert_eq!(env_of(&launch.command, AUTO_MODE_ENV), None);
}

#[test]
fn rules_grok_would_split_refuse_the_launch() {
    let fake = Fake::new("unattended-split");
    for rule in ["Bash(gh pr view --json title,body)", "Bash(echo a) Edit(x)"] {
        let policy = UnattendedPolicy {
            deny: vec![rule.into()],
            ..UnattendedPolicy::default()
        };
        let error = fake
            .adapter()
            .chat_launch(unattended(&fake, policy))
            .err()
            .unwrap();
        assert!(error.ends_with(rule), "{error}");
    }
}

#[test]
fn read_only_chats_deny_edits_and_every_operation() {
    let fake = Fake::new("unattended-read-only");
    let policy = UnattendedPolicy {
        grants: vec![Grant::Commit],
        read_only: true,
        ..UnattendedPolicy::default()
    };
    let launch = fake
        .adapter()
        .chat_launch(unattended(&fake, policy))
        .unwrap();
    let args = args_of(&launch.command);
    assert!(!args.contains(&"--allow".to_string()));
    let denied: Vec<&String> = args
        .windows(2)
        .filter(|pair| pair[0] == "--deny")
        .map(|pair| &pair[1])
        .collect();
    assert!(denied.contains(&&"Edit".to_string()));
    assert!(denied.contains(&&"Bash(git commit *)".to_string()));
}

#[test]
fn auto_chats_ask_for_the_classifier_and_never_always_approve() {
    let fake = Fake::new("unattended-auto");
    let (_, sent) = opened(&fake, unattended(&fake, UnattendedPolicy::default()));
    assert_eq!(sent["method"], "session/new");
    assert_eq!(
        sent["params"]["_meta"],
        json!({ "autoMode": true, "yoloMode": false })
    );
}

#[test]
fn strict_chats_turn_auto_mode_off_so_their_calls_ask() {
    let fake = Fake::new("unattended-strict");
    let policy = UnattendedPolicy {
        mode: UnattendedMode::Strict,
        ..UnattendedPolicy::default()
    };
    let launch = fake
        .adapter()
        .chat_launch(unattended(&fake, policy.clone()))
        .unwrap();
    assert_eq!(env_of(&launch.command, AUTO_MODE_ENV).as_deref(), Some("0"));
    let resumed = ChatRequest {
        resume: Some(SOURCE.into()),
        ..unattended(&fake, policy)
    };
    let (_, sent) = opened(&fake, resumed);
    assert_eq!(sent["method"], "session/load");
    assert_eq!(sent["params"]["sessionId"], SOURCE);
    assert_eq!(
        sent["params"]["_meta"],
        json!({ "autoMode": false, "yoloMode": false })
    );
}

#[test]
fn attended_chats_open_their_session_without_settings() {
    let fake = Fake::new("attended-meta");
    let (_, sent) = opened(&fake, chat_request(&fake.work()));
    assert!(sent["params"].get("_meta").is_none());
}

#[test]
fn unattended_requests_offer_no_always_allow() {
    let fake = Fake::new("unattended-once");
    let (mut provider, _) = opened(&fake, unattended(&fake, UnattendedPolicy::default()));
    feed(
        provider.as_mut(),
        answered(2, json!({ "sessionId": "ses" })),
    );
    let asked = feed(
        provider.as_mut(),
        json!({ "jsonrpc": "2.0", "id": 9, "method": "session/request_permission", "params": {
            "sessionId": "ses",
            "toolCall": { "toolCallId": "call_1", "title": "rm", "kind": "execute", "rawInput": { "command": "rm x" } },
            "options": [
                { "optionId": "always", "kind": "allow_always", "name": "Yes, and don't ask again" },
                { "optionId": "once", "kind": "allow_once", "name": "Yes" },
                { "optionId": "reject", "kind": "reject_once", "name": "No" },
            ],
        } }),
    );
    let mut snapshot = ChatSnapshot::new(1);
    for event in &asked.events {
        snapshot.apply(event);
    }
    let PendingKind::Approval { decisions, .. } = &snapshot.pending[0].kind else {
        panic!("not an approval");
    };
    let ids: Vec<&str> = decisions
        .iter()
        .map(|decision| decision.id.as_str())
        .collect();
    assert_eq!(ids, ["allow", "deny"]);
}

#[test]
fn schema_bound_chats_hold_their_replies_to_the_schema() {
    let fake = Fake::new("schema");
    let bound = ChatRequest {
        output_schema: Some(json!({ "type": "object" })),
        ..unattended(&fake, UnattendedPolicy::default())
    };
    let (mut provider, _) = opened(&fake, bound);
    feed(
        provider.as_mut(),
        answered(2, json!({ "sessionId": "ses" })),
    );
    let mut out = ProviderOutput::default();
    provider.send("Review it", &[], &mut out).unwrap();
    let prompt = out.writes.last().unwrap();
    assert!(prompt.contains("result-schema"), "{prompt}");
}

#[test]
fn a_turn_binds_the_prompt_id_grok_returns() {
    let fake = Fake::new("prompt-id");
    let mut provider = fake
        .adapter()
        .chat_launch(chat_request(&fake.work()))
        .unwrap()
        .provider;
    provider.start(&mut ProviderOutput::default());
    feed(
        provider.as_mut(),
        answered(1, json!({ "agentCapabilities": { "loadSession": true } })),
    );
    feed(
        provider.as_mut(),
        answered(2, json!({ "sessionId": "ses" })),
    );
    let mut out = ProviderOutput::default();
    provider.send("Reply with one", &[], &mut out).unwrap();
    let ended = feed(
        provider.as_mut(),
        answered(
            3,
            json!({ "stopReason": "end_turn", "_meta": { "promptId": "prompt-1" } }),
        ),
    );
    assert_eq!(ended.agent_ids.len(), 1);
    assert_eq!(ended.agent_ids[0].1, "prompt-1");
}

#[test]
fn a_session_refused_for_lack_of_sign_in_says_how_to_sign_in() {
    let fake = Fake::new("signed-out");
    let mut provider = fake
        .adapter()
        .chat_launch(chat_request(&fake.work()))
        .unwrap()
        .provider;
    provider.start(&mut ProviderOutput::default());
    feed(
        provider.as_mut(),
        answered(1, json!({ "agentCapabilities": {} })),
    );
    let refused = feed(
        provider.as_mut(),
        json!({ "jsonrpc": "2.0", "id": 2, "error": { "code": -32000, "message": "Authentication required" } }),
    );
    assert_eq!(
        statuses(&refused),
        [ChatStatus::Failed {
            message: format!("Authentication required. {SIGN_IN}")
        }]
    );
    assert_eq!(refused.blocked, Some(BlockKind::SignedOut));
    assert!(refused.events.iter().any(|event| matches!(
        event,
        ChatEvent::Controls { controls } if controls.sign_in
    )));
}

#[test]
fn a_turn_refused_for_lack_of_sign_in_says_how_to_sign_in() {
    let fake = Fake::new("signed-out-turn");
    let mut provider = fake
        .adapter()
        .chat_launch(chat_request(&fake.work()))
        .unwrap()
        .provider;
    provider.start(&mut ProviderOutput::default());
    feed(
        provider.as_mut(),
        answered(1, json!({ "agentCapabilities": {} })),
    );
    feed(
        provider.as_mut(),
        answered(2, json!({ "sessionId": "ses" })),
    );
    provider
        .send("Reply with one", &[], &mut ProviderOutput::default())
        .unwrap();
    let refused = feed(
        provider.as_mut(),
        json!({ "jsonrpc": "2.0", "id": 3, "error": { "code": -32000, "message": "Authentication required" } }),
    );
    let texts: Vec<&str> = refused
        .events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Upsert { item } => Some(item.text.as_str()),
            _ => None,
        })
        .collect();
    assert!(texts.contains(&format!("Authentication required. {SIGN_IN}").as_str()));
}

#[test]
fn sessions_list_the_folder_conversations_newest_first() {
    let fake = Fake::new("sessions");
    fake.answer(json!({ "session/list": { "result": { "sessions": [
        { "sessionId": "old", "title": "Fix the login\nmore", "updatedAt": "2026-12-21T19:07:15.429+00:00" },
        { "sessionId": "new", "updatedAt": "2026-12-21T20:00:00Z" },
        { "sessionId": "undated", "title": "No date" },
        { "title": "No id" },
    ] } } }));
    let list = fake.adapter().sessions(&fake.work(), Some("old")).unwrap();
    let summaries: Vec<_> = list
        .sessions
        .iter()
        .map(|s| (s.id.as_str(), s.title.as_str(), s.updated_at, s.current))
        .collect();
    assert_eq!(
        summaries,
        [
            ("new", "", 1_797_883_200, false),
            ("old", "Fix the login", 1_797_880_035, true),
            ("undated", "No date", 0, false),
        ]
    );
    assert!(list.can_rename && !list.can_archive);
    assert_eq!(
        fake.requests("session/list"),
        [json!({ "cwd": fake.work() })]
    );
    let launch = &fake.records("launches.jsonl")[0];
    assert_eq!(launch["args"], json!([NO_AUTO_UPDATE, "agent", "stdio"]));
    assert_eq!(launch["cwd"], fake.work());
    assert_eq!(launch["folderTrust"], Value::Null);
}

#[test]
fn sessions_fail_with_the_reason_grok_gives() {
    let fake = Fake::new("sessions-error");
    fake.answer(json!({ "session/list": { "error": {
        "code": -32602, "message": "Invalid params", "data": "the cwd must be absolute",
    } } }));
    assert_eq!(
        fake.adapter().sessions(&fake.work(), None).err().as_deref(),
        Some("Cannot list Grok Build conversations: Invalid params: the cwd must be absolute")
    );
}

#[test]
fn history_replays_each_message_under_the_id_grok_gave_it() {
    let fake = Fake::new("history");
    fake.answer(json!({ "session/load": { "updates": three_turns() } }));
    let items = fake.adapter().history(&fake.work(), SOURCE, None).unwrap();
    let ids: Vec<_> = items
        .iter()
        .map(|item| (item.kind, item.id.as_str()))
        .collect();
    assert_eq!(
        ids,
        [
            (ItemKind::User, "m-alpha"),
            (ItemKind::Assistant, "message-1"),
            (ItemKind::User, "m-beta"),
            (ItemKind::Assistant, "message-2"),
            (ItemKind::User, "m-gamma"),
            (ItemKind::Assistant, "message-3"),
        ]
    );
    assert_eq!(items[2].text, "What color is this?\n[1 image]");
    assert_eq!(
        fake.requests("session/load"),
        [json!({ "sessionId": SOURCE, "cwd": fake.work(), "mcpServers": [] })]
    );
}

#[test]
fn history_of_a_signed_out_grok_says_how_to_sign_in() {
    let fake = Fake::new("history-signed-out");
    fake.answer(json!({ "session/load": { "error": {
        "code": -32000, "message": "Authentication required", "data": "no auth method id provided",
    } } }));
    assert_eq!(
        fake.adapter().history(&fake.work(), SOURCE, None).err(),
        Some(format!("Authentication required. {SIGN_IN}"))
    );
}

fn signing_in(grok: &Grok, cwd: &str) -> (Result<(), String>, Vec<String>) {
    let pages = RefCell::new(Vec::new());
    let result = grok.sign_in(cwd, &|page| pages.borrow_mut().push(page.to_string()));
    (result, pages.into_inner())
}

#[test]
fn signing_in_opens_the_page_grok_login_prints() {
    let fake = Fake::new("sign-in");
    fake.answer(json!({ "login": { "lines": [
        "Open this URL in a browser to sign in:", "", "  https://example.test/login", "Signed in",
    ] } }));
    let (result, pages) = signing_in(&fake.adapter(), &fake.work());
    assert_eq!(result, Ok(()));
    assert_eq!(pages, ["https://example.test/login"]);
    let launch = &fake.records("launches.jsonl")[0];
    assert_eq!(launch["args"], json!([NO_AUTO_UPDATE, "login"]));
    assert_eq!(launch["cwd"], fake.work());
}

#[test]
fn a_failed_sign_in_says_what_grok_login_said_last() {
    let fake = Fake::new("sign-in-failed");
    fake.answer(json!({ "login": { "lines": ["Sign-in was cancelled"], "exit": 1 } }));
    let (result, _) = signing_in(&fake.adapter(), &fake.work());
    assert_eq!(
        result,
        Err("Cannot sign in to Grok Build: Sign-in was cancelled".into())
    );
}

#[test]
fn a_sign_in_nobody_finishes_gives_up() {
    let fake = Fake::new("sign-in-abandoned");
    fake.answer(json!({ "login": { "lines": ["  https://example.test/login"], "hang": true } }));
    let grok = fake
        .adapter()
        .with_sign_in_patience(Duration::from_millis(300));
    let (result, _) = signing_in(&grok, &fake.work());
    assert_eq!(
        result,
        Err("Cannot sign in to Grok Build: it was not finished in time".into())
    );
}

#[test]
fn a_conversation_is_renamed_through_grok() {
    let fake = Fake::new("rename");
    fake.adapter()
        .rename_session(&fake.work(), SOURCE, "Login fix")
        .unwrap();
    assert_eq!(
        fake.requests("_x.ai/session/rename"),
        [json!({ "sessionId": SOURCE, "title": "Login fix" })]
    );
    fake.answer(json!({ "_x.ai/session/rename": { "error": { "code": -32600, "message": "Invalid request" } } }));
    assert_eq!(
        fake.adapter()
            .rename_session(&fake.work(), SOURCE, " ")
            .err()
            .as_deref(),
        Some("Cannot rename the Grok Build conversation: Invalid request")
    );
}

#[test]
fn rewinding_forks_the_turns_before_the_message_and_resumes_the_fork() {
    let fake = Fake::new("fork");
    fake.answer(json!({
        "session/load": { "updates": three_turns() },
        "_x.ai/session/fork": { "result": { "newSessionId": "fork-1", "parentSessionId": SOURCE } },
    }));
    let forked = fake
        .adapter()
        .fork_launch(fork_request(&fake.work(), "m-gamma", Some("digest")))
        .unwrap();
    assert_eq!(
        fake.requests("_x.ai/session/fork"),
        [json!({
            "sourceSessionId": SOURCE, "sourceCwd": fake.work(), "newCwd": fake.work(),
            "targetPromptIndex": 1,
        })]
    );
    assert_eq!(
        (forked.source.as_str(), forked.conversation.as_str()),
        (SOURCE, "fork-1")
    );
    let pairs = |ids: &[&str]| {
        ids.iter()
            .map(|id| (id.to_string(), id.to_string()))
            .collect::<Vec<_>>()
    };
    assert_eq!(forked.copied, pairs(&["m-alpha", "m-beta"]));
    let mut provider = forked.launch.provider;
    let mut out = ProviderOutput::default();
    provider.start(&mut out);
    let opened = feed(
        provider.as_mut(),
        answered(1, json!({ "agentCapabilities": { "loadSession": true } })),
    );
    let load = serde_json::from_str::<Value>(&opened.writes[0]).unwrap();
    assert_eq!(
        (load["method"].as_str(), &load["params"]["sessionId"]),
        (Some("session/load"), &json!("fork-1"))
    );
}

#[test]
fn rewinding_to_the_first_message_starts_an_empty_conversation_seeded_with_the_handoff() {
    let fake = Fake::new("fork-first");
    fake.answer(json!({
        "session/load": { "updates": three_turns() },
        "session/new": { "result": { "sessionId": "empty-1" } },
    }));
    let forked = fake
        .adapter()
        .fork_launch(fork_request(&fake.work(), "m-alpha", Some("digest")))
        .unwrap();
    assert!(fake.requests("_x.ai/session/fork").is_empty());
    assert_eq!(
        fake.requests("session/new"),
        [json!({ "cwd": fake.work(), "mcpServers": [] })]
    );
    assert_eq!(forked.conversation, "empty-1");
    assert!(forked.copied.is_empty());
    let mut provider = forked.launch.provider;
    provider.start(&mut ProviderOutput::default());
    feed(
        provider.as_mut(),
        answered(1, json!({ "agentCapabilities": { "loadSession": true } })),
    );
    feed(provider.as_mut(), answered(2, json!({})));
    let mut out = ProviderOutput::default();
    provider.send("Try again", &[], &mut out).unwrap();
    let prompt = serde_json::from_str::<Value>(&out.writes[0]).unwrap();
    assert_eq!(prompt["params"]["prompt"][0]["text"], "digest");
}

#[test]
fn a_message_grok_never_named_is_not_forked() {
    let fake = Fake::new("fork-unknown");
    fake.answer(json!({ "session/load": { "updates": three_turns() } }));
    assert_eq!(
        fake.adapter()
            .fork_launch(fork_request(&fake.work(), "live-item", None))
            .err()
            .as_deref(),
        Some(
            "Cannot rewind the Grok Build conversation: Grok Build has no id for this message yet"
        )
    );
    assert!(fake.requests("_x.ai/session/fork").is_empty());
}

#[test]
fn a_fork_grok_does_not_name_fails() {
    let fake = Fake::new("fork-unnamed");
    fake.answer(json!({ "session/load": { "updates": three_turns() } }));
    assert_eq!(
        fake.adapter()
            .fork_launch(fork_request(&fake.work(), "m-beta", None))
            .err()
            .as_deref(),
        Some("Cannot rewind the Grok Build conversation: Grok Build did not name the fork")
    );
}

#[test]
fn a_conversation_grok_cannot_load_is_not_forked() {
    let fake = Fake::new("fork-unloadable");
    fake.answer(
        json!({ "session/load": { "error": { "code": -32603, "message": "Path not found." } } }),
    );
    assert_eq!(
        fake.adapter()
            .fork_launch(fork_request(&fake.work(), "m-beta", None))
            .err()
            .as_deref(),
        Some("Cannot rewind the Grok Build conversation: Path not found.")
    );
}

#[test]
fn the_terminal_runs_the_tui_in_the_worktree() {
    let fake = Fake::new("terminal");
    let work = fake.work();
    let ctx = LaunchContext {
        canonical_dir: &work,
        extra_dirs: &[],
        branch_name: Some("feat/x"),
        session_store: Path::new("/tmp/unused"),
    };
    let spec = fake.adapter().terminal_launch(&ctx).unwrap();
    assert_eq!(spec.cwd, work);
    assert!(spec.args.ends_with(&[fake.program()]));
}

#[test]
fn messages_before_skip_chunks_without_ids() {
    let updates = [
        json!({ "sessionUpdate": "user_message_chunk", "content": said("/compact"), "_meta": { "hostTurn": true } }),
        user_chunk("m-1", 0, said("one")),
        reply("one"),
        user_chunk("m-2", 1, said("two")),
    ];
    assert_eq!(
        messages_before(&updates, "m-2"),
        Some(vec![("m-1".to_string(), 0)])
    );
    assert_eq!(messages_before(&updates, "m-3"), None);
}

#[test]
fn a_turn_without_a_prompt_id_binds_nothing_and_other_errors_get_no_sign_in_hint() {
    let fake = Fake::new("no-prompt-id");
    let mut provider = fake
        .adapter()
        .chat_launch(chat_request(&fake.work()))
        .unwrap()
        .provider;
    provider.start(&mut ProviderOutput::default());
    feed(
        provider.as_mut(),
        answered(1, json!({ "agentCapabilities": {} })),
    );
    feed(
        provider.as_mut(),
        answered(2, json!({ "sessionId": "ses" })),
    );
    let mut out = ProviderOutput::default();
    provider.send("Reply with one", &[], &mut out).unwrap();
    let ended = feed(
        provider.as_mut(),
        answered(3, json!({ "stopReason": "end_turn" })),
    );
    assert!(ended.agent_ids.is_empty());

    let mut provider = fake
        .adapter()
        .chat_launch(chat_request(&fake.work()))
        .unwrap()
        .provider;
    provider.start(&mut ProviderOutput::default());
    feed(
        provider.as_mut(),
        answered(1, json!({ "agentCapabilities": {} })),
    );
    let refused = feed(
        provider.as_mut(),
        json!({ "jsonrpc": "2.0", "id": 2, "error": { "code": -32603, "message": "Path not found." } }),
    );
    assert_eq!(
        statuses(&refused),
        [ChatStatus::Failed {
            message: "Path not found.".into()
        }]
    );
    assert!(!refused
        .events
        .iter()
        .any(|event| matches!(event, ChatEvent::Controls { .. })));
}

#[test]
fn background_commands_and_subagents_go_on_between_turns_until_they_end() {
    let running = |updates: &[Value]| {
        let mut grok = GrokExtensions::default();
        for update in updates {
            grok.notified(&json!({ "sessionId": "ses", "update": update }));
        }
        grok.works_between_turns()
    };
    let command = json!({ "sessionUpdate": "task_backgrounded", "task_id": "t1" });
    let ended = json!({ "sessionUpdate": "task_completed", "task_snapshot": { "task_id": "t1" } });
    let subagent = json!({ "sessionUpdate": "subagent_spawned", "subagent_id": "s1" });
    let reported = json!({ "sessionUpdate": "subagent_finished", "subagent_id": "s1" });
    let other = json!({ "sessionUpdate": "turn_completed" });

    assert!(!running(&[other]));
    assert!(running(std::slice::from_ref(&command)));
    assert!(running(&[command.clone(), subagent.clone(), ended.clone()]));
    assert!(!running(&[command, subagent, ended, reported]));
}
