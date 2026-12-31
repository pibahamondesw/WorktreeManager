use std::collections::VecDeque;
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::super::{shell, ChatOwner, ChatRegistry, ChatSession, SessionSetup};
use super::transcript::Transcript;
use super::*;
use crate::agents::permission::PendingResolution;

const CWD: &str = "/workspace/sample-project";

struct FixedId(&'static str);

impl AcpHooks for FixedId {
    fn last_user_message_id(&self, _: &str) -> Option<String> {
        Some(self.0.into())
    }
}

struct Replayed {
    snapshot: ChatSnapshot,
    asked: Vec<PendingRequest>,
    agent_ids: Vec<(String, String)>,
    completed_turns: usize,
    interrupted: bool,
}

fn record(replayed: &mut Replayed, pending: &mut VecDeque<Value>, out: ProviderOutput) {
    for event in &out.events {
        replayed.snapshot.apply(event);
        if let ChatEvent::Pending { request } = event {
            replayed.asked.push(request.clone());
        }
    }
    pending.extend(written(&out));
    replayed.agent_ids.extend(out.agent_ids);
    replayed.completed_turns += usize::from(out.completes_turn);
    replayed.interrupted |= out.interrupted;
}

fn written(out: &ProviderOutput) -> Vec<Value> {
    out.writes
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn setting(params: &Value) -> ChatSetting {
    let value = params["value"].as_str().unwrap().to_string();
    match params["configId"].as_str().unwrap() {
        "model" => ChatSetting::Model(value),
        "effort" => ChatSetting::Effort(value),
        _ => ChatSetting::Mode(value),
    }
}

fn prompt_input(params: &Value) -> (String, Vec<ChatImage>) {
    let blocks = params["prompt"].as_array().unwrap();
    let text = blocks
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect::<String>();
    let images = blocks
        .iter()
        .filter(|block| block["type"] == "image")
        .map(|block| ChatImage {
            media_type: block["mimeType"].as_str().unwrap().into(),
            data: block["data"].as_str().unwrap().into(),
        })
        .collect();
    (text, images)
}

/// Plays a recorded conversation: the client side is what the provider must write, given the
/// user's actions it implies, and the agent side is fed back to it.
fn replay(recording: &str, provider: &mut AcpProvider) -> Replayed {
    let mut replayed = Replayed {
        snapshot: ChatSnapshot::new(1),
        asked: Vec::new(),
        agent_ids: Vec::new(),
        completed_turns: 0,
        interrupted: false,
    };
    let mut pending = VecDeque::new();
    for line in recording.lines() {
        let entry: Value = serde_json::from_str(line).unwrap();
        let message = &entry["msg"];
        let mut out = ProviderOutput::default();
        if entry["dir"] == "in" {
            provider.handle_line(&message.to_string(), &replayed.snapshot, &mut out);
            record(&mut replayed, &mut pending, out);
            continue;
        }
        let params = &message["params"];
        match message["method"].as_str() {
            Some("session/list") => continue,
            Some("initialize") => provider.start(&mut out),
            Some("session/set_config_option") => {
                provider.configure(&setting(params), &mut out).unwrap()
            }
            Some("session/prompt") => {
                let (text, images) = prompt_input(params);
                provider.send(&text, &images, &mut out).unwrap();
            }
            Some("session/cancel") => provider.interrupt(&mut out),
            None if message["result"]["outcome"].is_object() => {
                let decision = match message["result"]["outcome"]["optionId"].as_str() {
                    Some("once") => "allow",
                    Some("always") => "allowAlways",
                    _ => "deny",
                };
                let request = format!("agent-{}", message["id"]);
                provider
                    .respond(&request, &decided(decision), &replayed.snapshot, &mut out)
                    .unwrap();
            }
            _ => {}
        }
        record(&mut replayed, &mut pending, out);
        let sent = pending
            .pop_front()
            .unwrap_or_else(|| panic!("nothing written for {message}"));
        assert_eq!(
            (&sent["method"], &sent["id"]),
            (&message["method"], &message["id"]),
            "{sent}"
        );
        if message["method"] == "session/prompt" {
            assert_eq!(sent["params"]["prompt"], params["prompt"]);
        } else if message["method"].is_string() {
            assert_eq!(&sent["params"], params);
        } else if message["result"].is_object() {
            assert_eq!(sent["result"], message["result"]);
        }
    }
    assert!(pending.is_empty(), "unexpected writes: {pending:?}");
    replayed
}

fn decided(decision: &str) -> ChatResponse {
    ChatResponse {
        decision: Some(decision.into()),
        ..Default::default()
    }
}

fn items_of(snapshot: &ChatSnapshot, kind: ItemKind) -> Vec<&ChatItem> {
    snapshot
        .items
        .iter()
        .filter(|item| item.kind == kind)
        .collect()
}

#[test]
fn a_recorded_turn_streams_its_reply_and_publishes_the_agent_configuration() {
    let mut provider = AcpProvider::new(CWD.into(), None);
    let replayed = replay(include_str!("fixtures/01-basic-turn.jsonl"), &mut provider);
    let snapshot = &replayed.snapshot;
    assert_eq!(snapshot.status, ChatStatus::Idle);
    assert_eq!(replayed.completed_turns, 1);
    let user = items_of(snapshot, ItemKind::User);
    assert_eq!(user[0].text, "Reply with exactly: pong");
    let reply = snapshot.item("msg_27dc797dc001yy27FLQ9x7E8UK").unwrap();
    assert_eq!(
        (reply.kind, reply.text.as_str()),
        (ItemKind::Assistant, "pong")
    );
    assert_eq!(items_of(snapshot, ItemKind::TurnSummary).len(), 1);
    let controls = &snapshot.controls;
    assert_eq!(
        controls.model.as_deref(),
        Some("opencode/deepseek-v4.1-flash-free")
    );
    assert_eq!(controls.models.len(), 11);
    assert_eq!(controls.efforts(), ["low", "high", "max", "default"]);
    assert_eq!(controls.effort.as_deref(), Some("low"));
    let modes: Vec<_> = controls.modes.iter().map(|mode| mode.id.as_str()).collect();
    assert_eq!(
        (modes, controls.mode.as_deref()),
        (vec!["build", "plan"], Some("build"))
    );
    assert_eq!(
        controls.context,
        Some(ContextUsage {
            used: 17389,
            max: 200000
        })
    );
    let skill = controls
        .commands
        .iter()
        .find(|c| c.name == "sample-skill")
        .unwrap();
    assert_eq!(
        skill.action,
        CommandAction::Insert {
            text: "/sample-skill ".into()
        }
    );
    let names: Vec<_> = controls.commands.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(&names[..3], ["clear", "model", "effort"]);
}

#[test]
fn a_loaded_session_replays_its_history_with_the_agent_message_ids() {
    let mut provider = AcpProvider::new(CWD.into(), Some("ses_d823807c3ffe57eRAeEALRTpuW".into()))
        .with_hooks(Box::new(FixedId("msg_user_3")));
    let replayed = replay(
        include_str!("fixtures/03-session-load-replay.jsonl"),
        &mut provider,
    );
    let snapshot = &replayed.snapshot;
    let ids: Vec<_> = snapshot
        .items
        .iter()
        .map(|item| (item.kind, item.id.as_str()))
        .collect();
    assert_eq!(
        &ids[..4],
        [
            (ItemKind::User, "msg_27dc7f84f001Q3flMpYyTt5k1u"),
            (ItemKind::Assistant, "msg_27dc7f85a001sDXcaEiRAFEohV"),
            (ItemKind::User, "msg_27dc80591001HMo01h7mURm80I"),
            (ItemKind::Assistant, "msg_27dc805940013OWNv0qMA7mUZ6"),
        ]
    );
    assert_eq!(snapshot.items[0].text, "Reply with exactly: one");
    let sent = &items_of(snapshot, ItemKind::User)[2];
    assert_eq!(sent.text, "Reply with exactly: three");
    assert_eq!(
        replayed.agent_ids,
        [(sent.id.clone(), "msg_user_3".to_string())]
    );
}

#[test]
fn recorded_tool_calls_become_commands_file_changes_reads_subagents_and_todos() {
    let mut provider = AcpProvider::new(CWD.into(), None);
    let replayed = replay(
        include_str!("fixtures/04-tool-calls-with-permissions.jsonl"),
        &mut provider,
    );
    let snapshot = &replayed.snapshot;
    let asked: Vec<_> = replayed
        .asked
        .iter()
        .map(|request| (request.title.as_str(), request.format))
        .collect();
    assert_eq!(
        asked,
        [
            ("Apply file changes", DetailFormat::Diff),
            ("Run command", DetailFormat::Text),
            ("Allow task?", DetailFormat::Text),
        ]
    );
    assert_eq!(
        replayed.asked[1].detail.as_deref(),
        Some("$ python3 -c \"import greeter; print(greeter.greet('World'))\"")
    );
    let PendingKind::Approval { decisions, .. } = &replayed.asked[0].kind else {
        panic!("not an approval");
    };
    let decisions: Vec<_> = decisions
        .iter()
        .map(|decision| (decision.id.as_str(), decision.label.as_str()))
        .collect();
    assert_eq!(
        decisions,
        [
            ("allow", "Allow once"),
            ("allowAlways", "Always allow"),
            ("deny", "Reject")
        ]
    );
    assert!(snapshot.pending.is_empty());
    let read = snapshot
        .item("call-b6a15991-8420-48fc-9f15-f6a723909676")
        .unwrap();
    assert_eq!(read.kind, ItemKind::Tool);
    assert_eq!(
        read.read_path.as_deref(),
        Some("/workspace/sample-project/greeter.py")
    );
    let edit = snapshot
        .item("call-7d4662ab-a0c6-4b5f-8866-c862e4aa9c45")
        .unwrap();
    assert_eq!(
        (
            edit.kind,
            edit.text.as_str(),
            edit.title.as_deref(),
            edit.status.as_deref()
        ),
        (
            ItemKind::FileChange,
            "/workspace/sample-project/greeter.py",
            Some("Edited 1 file"),
            Some("completed")
        )
    );
    assert!(edit
        .detail
        .as_deref()
        .unwrap()
        .contains("+    return f\"Hello, {name}\""));
    let command = snapshot
        .item("call-41aa684a-1f25-4b41-815e-be4ec9278adf")
        .unwrap();
    assert_eq!(command.kind, ItemKind::Command);
    assert_eq!(
        command.title.as_deref(),
        Some("python3 -c \"import greeter; print(greeter.greet('World'))\"")
    );
    assert_eq!(command.detail.as_deref(), Some("Hello, World\n"));
    let subagent = snapshot
        .item("call-b39410e4-ca06-47af-9add-421864368e08")
        .unwrap();
    assert_eq!(
        (
            subagent.kind,
            subagent.title.as_deref(),
            subagent.status.as_deref()
        ),
        (
            ItemKind::Agent,
            Some("List directory files"),
            Some("inProgress")
        )
    );
    let todos: Vec<_> = snapshot
        .controls
        .todos
        .iter()
        .map(|t| (t.text.as_str(), t.status.as_str()))
        .collect();
    assert_eq!(
        todos,
        [
            ("read", "completed"),
            ("edit", "completed"),
            ("run", "completed")
        ]
    );
    assert_eq!(snapshot.status, ChatStatus::Busy);
}

#[test]
fn requests_for_client_methods_get_an_error_instead_of_a_hang() {
    let (mut provider, snapshot) = ready();
    let mut out = ProviderOutput::default();
    let request =
        json!({ "jsonrpc": "2.0", "id": 7, "method": "fs/write_text_file", "params": {} });
    provider.handle_line(&request.to_string(), &snapshot, &mut out);
    assert_eq!(written(&out)[0]["id"], 7);
    assert_eq!(written(&out)[0]["error"]["code"], METHOD_NOT_FOUND);
}

#[test]
fn a_recorded_cancel_ends_the_turn_interrupted_and_images_reach_the_agent() {
    let mut provider = AcpProvider::new(CWD.into(), None);
    let replayed = replay(
        include_str!("fixtures/07-cancel-image-compact.jsonl"),
        &mut provider,
    );
    let snapshot = &replayed.snapshot;
    assert!(replayed.interrupted);
    assert_eq!(
        items_of(snapshot, ItemKind::Notice)[0].text,
        INTERRUPTED_NOTICE
    );
    let thought = snapshot.item("prt_27dd3cbf8001eYnByLGq2k2bTj").unwrap();
    assert_eq!(thought.kind, ItemKind::Reasoning);
    assert_eq!(thought.status.as_deref(), Some("completed"));
    assert!(thought
        .text
        .starts_with("The user wants me to run sleep 60."));
    let image_message = &items_of(snapshot, ItemKind::User)[1];
    assert_eq!(image_message.images.len(), 1);
    assert_eq!(replayed.completed_turns, 4);
    assert_eq!(snapshot.status, ChatStatus::Idle);
}

fn feed(provider: &mut AcpProvider, snapshot: &mut ChatSnapshot, message: Value) -> ProviderOutput {
    let mut out = ProviderOutput::default();
    provider.handle_line(&message.to_string(), snapshot, &mut out);
    for event in &out.events {
        snapshot.apply(event);
    }
    out
}

fn response(id: u64, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn update(update: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "ses", "update": update } })
}

fn capabilities() -> Value {
    json!({ "agentCapabilities": { "loadSession": true, "sessionCapabilities": { "resume": {} } } })
}

fn options(model: &str) -> Value {
    json!({ "configOptions": [{
        "id": "model", "category": "model", "type": "select", "currentValue": model,
        "options": [{ "group": "fast", "name": "Fast", "options": [{ "value": "a", "name": "A" }] }, { "value": "b" }],
    }, {
        "id": "effort", "category": "thought_level", "type": "select", "currentValue": "low",
        "options": [{ "value": "low" }, { "value": "high" }],
    }] })
}

fn started(provider: &mut AcpProvider, init: Value) -> (ChatSnapshot, ProviderOutput) {
    let mut snapshot = ChatSnapshot::new(1);
    provider.start(&mut ProviderOutput::default());
    let out = feed(provider, &mut snapshot, response(1, init));
    (snapshot, out)
}

fn ready() -> (AcpProvider, ChatSnapshot) {
    ready_provider(AcpProvider::new("/wt".into(), None))
}

fn ready_provider(mut provider: AcpProvider) -> (AcpProvider, ChatSnapshot) {
    let (mut snapshot, _) = started(&mut provider, capabilities());
    let mut result = options("a");
    result["sessionId"] = json!("ses");
    feed(&mut provider, &mut snapshot, response(2, result));
    (provider, snapshot)
}

fn send(provider: &mut AcpProvider, snapshot: &mut ChatSnapshot, text: &str) -> ProviderOutput {
    let mut out = ProviderOutput::default();
    provider.send(text, &[], &mut out).unwrap();
    for event in &out.events {
        snapshot.apply(event);
    }
    out
}

#[test]
fn grouped_models_publish_efforts_only_for_the_selected_one() {
    let (_, snapshot) = ready();
    let controls = &snapshot.controls;
    let models: Vec<_> = controls
        .models
        .iter()
        .map(|m| (m.id.as_str(), m.label.as_str(), m.efforts.len()))
        .collect();
    assert_eq!(models, [("a", "A", 2), ("b", "b", 0)]);
    assert!(controls.modes.is_empty());
}

#[test]
fn settings_go_to_the_option_that_offers_them_and_unknown_values_are_refused() {
    let (mut provider, _) = ready();
    let mut out = ProviderOutput::default();
    provider
        .configure(&ChatSetting::Effort("high".into()), &mut out)
        .unwrap();
    assert_eq!(
        written(&out)[0]["params"],
        json!({ "sessionId": "ses", "configId": "effort", "value": "high" })
    );
    let refused = provider.configure(&ChatSetting::Model("missing".into()), &mut out);
    assert_eq!(refused, Err("The agent does not offer missing".into()));
    assert!(provider
        .configure(&ChatSetting::Mode("plan".into()), &mut out)
        .is_err());
    assert!(provider.configure(&ChatSetting::Hooks, &mut out).is_err());
}

#[test]
fn a_rejected_setting_is_shown_as_an_error() {
    let (mut provider, mut snapshot) = ready();
    provider
        .configure(
            &ChatSetting::Model("b".into()),
            &mut ProviderOutput::default(),
        )
        .unwrap();
    let error =
        json!({ "jsonrpc": "2.0", "id": 3, "error": { "code": 1, "message": "No such model" } });
    feed(&mut provider, &mut snapshot, error);
    assert_eq!(
        items_of(&snapshot, ItemKind::Error)[0].text,
        "No such model"
    );
}

#[test]
fn agents_with_session_modes_change_them_with_set_mode() {
    let (mut provider, mut snapshot) = ready();
    let modes = json!({ "modes": { "currentModeId": "ask", "availableModes": [
        { "id": "ask", "name": "Ask", "description": "Asks first" }, { "id": "code", "name": "Code" },
    ] } });
    provider.config.adopt(&modes);
    feed(
        &mut provider,
        &mut snapshot,
        update(json!({ "sessionUpdate": "current_mode_update", "currentModeId": "code" })),
    );
    assert_eq!(snapshot.controls.mode.as_deref(), Some("code"));
    assert_eq!(snapshot.controls.modes[0].description, "Asks first");
    let mut out = ProviderOutput::default();
    provider
        .configure(&ChatSetting::Mode("ask".into()), &mut out)
        .unwrap();
    assert_eq!(written(&out)[0]["method"], "session/set_mode");
    assert_eq!(written(&out)[0]["params"]["modeId"], "ask");
    feed(&mut provider, &mut snapshot, response(3, json!({})));
    assert_eq!(snapshot.controls.mode.as_deref(), Some("ask"));
}

#[test]
fn an_agent_id_names_only_the_first_message_the_hook_returns_it_for() {
    let hooked = AcpProvider::new("/wt".into(), None).with_hooks(Box::new(FixedId("msg_1")));
    let (mut provider, mut snapshot) = ready_provider(hooked);
    let end_turn = json!({ "stopReason": "end_turn" });
    send(&mut provider, &mut snapshot, "first");
    let first = feed(&mut provider, &mut snapshot, response(3, end_turn.clone()));
    assert_eq!(first.agent_ids.len(), 1);
    send(&mut provider, &mut snapshot, "/unknown");
    let second = feed(&mut provider, &mut snapshot, response(4, end_turn));
    assert!(second.agent_ids.is_empty());
}

#[test]
fn the_remembered_model_and_effort_apply_once_the_session_opens() {
    let mut provider = AcpProvider::new("/wt".into(), None);
    provider.restore_selection(ModelSelection {
        model: Some("b".into()),
        effort: Some("high".into()),
    });
    let (mut snapshot, _) = started(&mut provider, capabilities());
    let mut result = options("a");
    result["sessionId"] = json!("ses");
    let out = feed(&mut provider, &mut snapshot, response(2, result));
    assert_eq!(written(&out)[0]["params"]["value"], "b");
    let mut switched = options("b");
    switched["configOptions"][0]["options"] = json!([{ "value": "a" }, { "value": "b" }]);
    let out = feed(&mut provider, &mut snapshot, response(3, switched));
    assert_eq!(written(&out)[0]["params"]["configId"], "effort");
    assert_eq!(written(&out)[0]["params"]["value"], "high");
    let out = feed(&mut provider, &mut snapshot, response(4, options("b")));
    assert!(out.writes.is_empty());
}

fn picked(model: Option<&str>, effort: Option<&str>) -> ModelSelection {
    ModelSelection {
        model: model.map(String::from),
        effort: effort.map(String::from),
    }
}

fn opened(provider: &mut AcpProvider) -> (ChatSnapshot, ProviderOutput) {
    let (mut snapshot, _) = started(provider, capabilities());
    let mut result = options("a");
    result["sessionId"] = json!("ses");
    let out = feed(provider, &mut snapshot, response(2, result));
    (snapshot, out)
}

fn without_effort(model: &str) -> Value {
    let mut options = options(model);
    options["configOptions"].as_array_mut().unwrap().pop();
    options
}

fn failed(message: &str) -> ChatStatus {
    ChatStatus::Failed {
        message: message.into(),
    }
}

#[test]
fn a_session_takes_messages_once_its_required_model_and_then_its_effort_apply() {
    let mut provider = AcpProvider::new("/wt".into(), None);
    provider.restore_selection(picked(Some("a"), Some("low")));
    provider.require_selection(picked(Some("b"), Some("xhigh")));
    let (mut snapshot, out) = opened(&mut provider);
    assert_eq!(written(&out).len(), 1);
    assert_eq!(written(&out)[0]["params"]["value"], "b");
    assert_eq!(snapshot.status, ChatStatus::Starting);
    let mut switched = options("b");
    switched["configOptions"][1]["options"] = json!([{ "value": "xhigh" }]);
    let out = feed(&mut provider, &mut snapshot, response(3, switched));
    assert_eq!(written(&out)[0]["params"]["value"], "xhigh");
    assert_eq!(snapshot.status, ChatStatus::Starting);
    let out = feed(&mut provider, &mut snapshot, response(4, options("b")));
    assert_eq!(out.conversation.as_deref(), Some("ses"));
    assert_eq!(snapshot.status, ChatStatus::Idle);
}

#[test]
fn a_required_model_the_agent_does_not_offer_fails_the_session() {
    let mut provider = AcpProvider::new("/wt".into(), None);
    provider.require_selection(picked(Some("huge"), Some("high")));
    let (snapshot, out) = opened(&mut provider);
    assert!(out.writes.is_empty());
    assert_eq!(out.conversation, None);
    assert_eq!(
        snapshot.status,
        failed("The agent could not start with the model huge: The agent does not offer huge")
    );
}

#[test]
fn a_required_effort_the_model_lacks_fails_the_session() {
    let mut provider = AcpProvider::new("/wt".into(), None);
    provider.require_selection(picked(Some("b"), Some("high")));
    let (mut snapshot, _) = opened(&mut provider);
    feed(
        &mut provider,
        &mut snapshot,
        response(3, without_effort("b")),
    );
    assert_eq!(
        snapshot.status,
        failed("The agent could not start with the effort high: This agent offers no such setting")
    );
}

#[test]
fn a_required_model_the_agent_refuses_fails_the_session_with_why_it_is_blocked() {
    let mut provider = AcpProvider::new("/wt".into(), None);
    provider.require_selection(picked(Some("b"), None));
    let (mut snapshot, _) = opened(&mut provider);
    let refused = json!({ "jsonrpc": "2.0", "id": 3, "error": { "code": AUTH_REQUIRED, "message": "Sign in first" } });
    let out = feed(&mut provider, &mut snapshot, refused);
    assert_eq!(out.blocked, Some(BlockKind::SignedOut));
    assert_eq!(
        snapshot.status,
        failed("The agent could not start with the model b: Sign in first")
    );
}

#[test]
fn a_remembered_model_the_agent_refuses_leaves_the_required_effort() {
    let mut provider = AcpProvider::new("/wt".into(), None);
    provider.restore_selection(picked(Some("b"), Some("low")));
    provider.require_selection(picked(None, Some("high")));
    let (mut snapshot, _) = opened(&mut provider);
    let out = feed(&mut provider, &mut snapshot, session_error(3));
    assert_eq!(written(&out)[0]["params"]["value"], "high");
    assert_eq!(items_of(&snapshot, ItemKind::Error).len(), 1);
    feed(&mut provider, &mut snapshot, response(4, options("a")));
    assert_eq!(snapshot.status, ChatStatus::Idle);
}

#[test]
fn a_remembered_model_no_longer_offered_is_skipped() {
    let mut provider = AcpProvider::new("/wt".into(), None);
    provider.restore_selection(picked(Some("gone"), Some("low")));
    let (snapshot, out) = opened(&mut provider);
    assert!(out.writes.is_empty());
    assert_eq!(snapshot.status, ChatStatus::Idle);
}

#[test]
fn a_turn_started_while_the_selection_applies_keeps_the_session_busy() {
    let mut provider = AcpProvider::new("/wt".into(), None);
    provider.restore_selection(picked(Some("b"), None));
    let (mut snapshot, _) = opened(&mut provider);
    send(&mut provider, &mut snapshot, "go");
    feed(&mut provider, &mut snapshot, response(3, options("b")));
    assert_eq!(snapshot.status, ChatStatus::Busy);
}

#[test]
fn a_message_sent_during_a_turn_waits_and_runs_after_it_unless_removed() {
    let (mut provider, mut snapshot) = ready();
    send(&mut provider, &mut snapshot, "first");
    let second = send(&mut provider, &mut snapshot, "second");
    assert!(second.writes.is_empty());
    let queued = items_of(&snapshot, ItemKind::User)[1].clone();
    assert_eq!(queued.status.as_deref(), Some(QUEUED));
    send(&mut provider, &mut snapshot, "third");
    let third = items_of(&snapshot, ItemKind::User)[2].id.clone();
    provider
        .unqueue(&third, &mut ProviderOutput::default())
        .unwrap();
    assert!(provider
        .unqueue(&third, &mut ProviderOutput::default())
        .is_err());
    let out = feed(
        &mut provider,
        &mut snapshot,
        response(3, json!({ "stopReason": "end_turn" })),
    );
    assert!(out.completes_turn && out.starts_turn);
    assert_eq!(written(&out)[0]["params"]["prompt"][0]["text"], "second");
    let users = items_of(&snapshot, ItemKind::User);
    assert_eq!(
        (
            users.last().unwrap().id.as_str(),
            users.last().unwrap().status.as_ref()
        ),
        (queued.id.as_str(), None)
    );
    assert_eq!(snapshot.status, ChatStatus::Busy);
}

#[test]
fn stop_reasons_and_failed_prompts_end_the_turn_with_an_error() {
    for (message, text) in [
        (
            json!({ "result": { "stopReason": "max_tokens" } }),
            "The agent stopped: it reached its output token limit",
        ),
        (
            json!({ "result": { "stopReason": "max_turn_requests" } }),
            "The agent stopped: it reached its request limit for one turn",
        ),
        (
            json!({ "result": { "stopReason": "refusal" } }),
            "The agent refused to continue",
        ),
        (
            json!({ "error": { "code": -32603, "message": "Service failure" } }),
            "Service failure",
        ),
    ] {
        let hooked = AcpProvider::new("/wt".into(), None).with_hooks(Box::new(FixedId("msg")));
        let (mut provider, mut snapshot) = ready_provider(hooked);
        send(&mut provider, &mut snapshot, "go");
        let mut reply = message.clone();
        reply["id"] = json!(3);
        let out = feed(&mut provider, &mut snapshot, reply);
        assert_eq!(items_of(&snapshot, ItemKind::Error)[0].text, text);
        assert_eq!(out.agent_ids.is_empty(), message["error"].is_object());
        assert_eq!(snapshot.status, ChatStatus::Idle);
    }
}

#[test]
fn interrupting_cancels_only_a_running_turn() {
    let (mut provider, mut snapshot) = ready();
    let mut out = ProviderOutput::default();
    provider.interrupt(&mut out);
    assert!(out.writes.is_empty());
    send(&mut provider, &mut snapshot, "go");
    provider.interrupt(&mut out);
    assert_eq!(
        written(&out)[0],
        json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": "ses" } })
    );
}

#[test]
fn context_goes_ahead_of_the_message_and_replays_as_its_rows() {
    let (mut provider, mut snapshot) = ready();
    let mut row = ChatItem::new("row", ItemKind::Shell, "ls").with_detail(Some("a.txt".into()));
    row.exit_code = Some(0);
    let context = shell::context(&row);
    provider.add_context(context.clone());
    let out = send(&mut provider, &mut snapshot, "look");
    let prompt = &written(&out)[0]["params"]["prompt"];
    assert_eq!(prompt[0]["text"], context);
    assert_eq!(prompt[1]["text"], "look");

    let mut transcript = Transcript::default();
    let chunk =
        |text: &str| json!({ "messageId": "msg_u", "content": { "type": "text", "text": text } });
    transcript.user_chunk(&chunk(&context));
    transcript.user_chunk(&chunk("look"));
    transcript.user_chunk(&chunk("again"));
    transcript.user_chunk(&json!({ "messageId": "msg_u", "content": { "type": "image" } }));
    transcript.user_chunk(&json!({ "messageId": "msg_u", "content": { "type": "resource" } }));
    let items = transcript.take_items();
    assert_eq!(
        (items[0].kind, items[0].text.as_str(), items[0].exit_code),
        (ItemKind::Shell, "ls", Some(0))
    );
    assert_eq!(
        (items[1].id.as_str(), items[1].text.as_str()),
        ("msg_u", "look\nagain\n[1 image]")
    );
}

#[test]
fn agent_text_after_a_tool_call_starts_a_new_item_of_the_same_message() {
    let (mut provider, mut snapshot) = ready();
    send(&mut provider, &mut snapshot, "go");
    let chunk = |text: &str| {
        update(
            json!({ "sessionUpdate": "agent_message_chunk", "messageId": "m", "content": { "type": "text", "text": text } }),
        )
    };
    feed(&mut provider, &mut snapshot, chunk("Before"));
    feed(
        &mut provider,
        &mut snapshot,
        update(
            json!({ "sessionUpdate": "tool_call", "toolCallId": "t", "title": "search", "kind": "search", "status": "failed", "rawInput": { "query": "x" } }),
        ),
    );
    feed(&mut provider, &mut snapshot, chunk("After"));
    feed(
        &mut provider,
        &mut snapshot,
        update(json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "image" } })),
    );
    feed(
        &mut provider,
        &mut snapshot,
        update(
            json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Anonymous" } }),
        ),
    );
    feed(
        &mut provider,
        &mut snapshot,
        update(json!({ "sessionUpdate": "tool_call_update" })),
    );
    let texts: Vec<_> = snapshot.items[1..]
        .iter()
        .map(|item| (item.id.as_str(), item.text.as_str()))
        .collect();
    assert_eq!(
        texts,
        [
            ("m", "Before"),
            ("t", ""),
            ("m-2", "After"),
            ("message-1", "Anonymous")
        ]
    );
    let tool = snapshot.item("t").unwrap();
    assert_eq!(tool.status.as_deref(), Some("failed"));
    assert!(tool.detail.as_deref().unwrap().contains("\"query\": \"x\""));
}

#[test]
fn tool_calls_without_details_keep_their_titles() {
    let (mut provider, mut snapshot) = ready();
    send(&mut provider, &mut snapshot, "go");
    feed(
        &mut provider,
        &mut snapshot,
        update(
            json!({ "sessionUpdate": "tool_call", "toolCallId": "e", "kind": "delete", "title": "remove", "locations": [{ "path": "/wt/a" }] }),
        ),
    );
    feed(
        &mut provider,
        &mut snapshot,
        update(json!({ "sessionUpdate": "tool_call", "toolCallId": "n", "kind": "move" })),
    );
    feed(
        &mut provider,
        &mut snapshot,
        update(
            json!({ "sessionUpdate": "tool_call", "toolCallId": "d", "kind": "edit", "content": [
        { "type": "diff", "path": "/wt/a", "newText": "x" }, { "type": "diff", "path": "/wt/b", "oldText": "y" },
    ] }),
        ),
    );
    let edit = |id| snapshot.item(id).unwrap();
    assert_eq!(
        (edit("e").text.as_str(), edit("e").title.as_deref()),
        ("/wt/a", Some("Edited 1 file"))
    );
    assert_eq!(
        (edit("n").text.as_str(), edit("n").title.as_deref()),
        ("", Some("Tool"))
    );
    assert_eq!(edit("d").title.as_deref(), Some("Edited 2 files"));
    assert_eq!(
        edit("d").detail.as_deref(),
        Some("--- /wt/a\n+++ /wt/a\n+x\n--- /wt/b\n+++ /wt/b\n-y\n")
    );
}

#[test]
fn plans_usage_and_updates_for_other_sessions() {
    let (mut provider, mut snapshot) = ready();
    feed(
        &mut provider,
        &mut snapshot,
        update(
            json!({ "sessionUpdate": "plan", "entries": [{ "content": "step", "status": "in_progress" }, { "status": "pending" }, { "content": "next" }] }),
        ),
    );
    let todos: Vec<_> = snapshot
        .controls
        .todos
        .iter()
        .map(|t| (t.text.as_str(), t.status.as_str()))
        .collect();
    assert_eq!(todos, [("step", "in_progress"), ("next", "pending")]);
    feed(
        &mut provider,
        &mut snapshot,
        update(json!({ "sessionUpdate": "usage_update", "used": 5 })),
    );
    assert_eq!(snapshot.controls.context, None);
    let other = json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "other", "update": { "sessionUpdate": "plan", "entries": [] } } });
    feed(&mut provider, &mut snapshot, other);
    feed(
        &mut provider,
        &mut snapshot,
        update(json!({ "sessionUpdate": "session_info_update" })),
    );
    feed(
        &mut provider,
        &mut snapshot,
        json!({ "jsonrpc": "2.0", "method": "$/progress" }),
    );
    feed(
        &mut provider,
        &mut snapshot,
        json!({ "jsonrpc": "2.0", "id": 99, "result": {} }),
    );
    let out = feed(&mut provider, &mut snapshot, json!("not an object"));
    provider.handle_line("{garbage", &snapshot, &mut ProviderOutput::default());
    assert!(out.events.is_empty());
    assert_eq!(snapshot.controls.todos.len(), 2);
}

#[test]
fn sending_needs_an_open_session_and_images_need_an_agent_that_takes_them() {
    let mut provider = AcpProvider::new("/wt".into(), None);
    let mut out = ProviderOutput::default();
    assert_eq!(provider.send("hi", &[], &mut out), Err(NOT_READY.into()));
    assert_eq!(
        provider.configure(&ChatSetting::Model("a".into()), &mut out),
        Err(NOT_READY.into())
    );
    let (mut provider, _) = ready();
    let image = ChatImage {
        media_type: "image/png".into(),
        data: "aGk=".into(),
    };
    assert_eq!(
        provider.send("", &[image], &mut out),
        Err("This agent does not accept images".into())
    );
}

#[test]
fn a_failed_initialize_fails_the_session() {
    let mut provider = AcpProvider::new("/wt".into(), None);
    let mut snapshot = ChatSnapshot::new(1);
    provider.start(&mut ProviderOutput::default());
    let error = json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": 1, "message": "Unsupported protocol" } });
    feed(&mut provider, &mut snapshot, error);
    assert_eq!(
        snapshot.status,
        ChatStatus::Failed {
            message: "Unsupported protocol".into()
        }
    );
}

fn session_error(id: u64) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": 1, "message": "Session not found" } })
}

#[test]
fn a_failed_resume_starts_a_new_session_unless_the_conversation_was_picked() {
    let mut provider = AcpProvider::new("/wt".into(), Some("gone".into()));
    let (mut snapshot, out) = started(&mut provider, capabilities());
    assert_eq!(written(&out)[0]["method"], "session/load");
    let out = feed(&mut provider, &mut snapshot, session_error(2));
    assert_eq!(written(&out)[0]["method"], "session/new");

    let mut provider = AcpProvider::new("/wt".into(), Some("gone".into())).pinned();
    let (mut snapshot, _) = started(&mut provider, capabilities());
    feed(&mut provider, &mut snapshot, session_error(2));
    assert_eq!(
        snapshot.status,
        ChatStatus::Failed {
            message: "Could not resume that conversation (Session not found)".into()
        }
    );
}

#[test]
fn agents_that_cannot_load_resume_without_history_or_refuse_a_picked_conversation() {
    let resume_only = json!({ "agentCapabilities": { "sessionCapabilities": { "resume": {} } } });
    let mut provider = AcpProvider::new("/wt".into(), Some("ses".into()));
    let (mut snapshot, out) = started(&mut provider, resume_only);
    assert_eq!(written(&out)[0]["method"], "session/resume");
    let out = feed(&mut provider, &mut snapshot, response(2, json!({})));
    assert_eq!(out.conversation.as_deref(), Some("ses"));
    assert!(!out
        .events
        .iter()
        .any(|event| matches!(event, ChatEvent::Items { .. })));

    let mut provider = AcpProvider::new("/wt".into(), Some("ses".into())).pinned();
    let (snapshot, _) = started(&mut provider, json!({}));
    assert_eq!(
        snapshot.status,
        ChatStatus::Failed {
            message: "This agent cannot resume conversations".into()
        }
    );

    let mut provider = AcpProvider::new("/wt".into(), Some("ses".into()));
    let (_, out) = started(&mut provider, json!({}));
    assert_eq!(written(&out)[0]["method"], "session/new");
}

#[test]
fn what_acp_lacks_is_refused_or_reported_unsupported() {
    let (mut provider, snapshot) = ready();
    let mut out = ProviderOutput::default();
    assert!(provider.compact(None, &mut out).is_err());
    assert!(provider
        .respond("1", &ChatResponse::default(), &snapshot, &mut out)
        .is_err());
    provider.refresh_usage(&mut out).unwrap();
    assert_eq!(provider.controls.usage, Some(PlanUsage::default()));
}

fn fake_agent(resume: Option<&str>) -> ChatSession {
    let provider = AcpProvider::new("/tmp".into(), resume.map(String::from));
    fake_session(provider, None)
}

fn fake_session(
    provider: AcpProvider,
    pending_resolution: Option<PendingResolution>,
) -> ChatSession {
    let mut command = Command::new("/usr/bin/python3");
    command.args(["-u", "-c", include_str!("fixtures/fake_agent.py")]);
    ChatSession::spawn(
        command,
        Box::new(provider),
        SessionSetup {
            agent: "opencode".into(),
            generation: 1,
            turns: Default::default(),
            remember: Arc::new(drop),
            notify: Arc::new(|_| {}),
            pending_resolution,
            questions: None,
            idle: None,
        },
    )
    .unwrap()
}

fn wait(session: &ChatSession, condition: impl Fn(&ChatSnapshot) -> bool) -> ChatSnapshot {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let snapshot = session.shared.lock().unwrap().snapshot.clone();
        if condition(&snapshot) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "condition not reached: {snapshot:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn idle_with(session: &ChatSession, text: &str) -> ChatSnapshot {
    wait(session, |snapshot| {
        snapshot.status == ChatStatus::Idle && snapshot.items.iter().any(|item| item.text == text)
    })
}

fn configure(session: &ChatSession, setting: ChatSetting) {
    session
        .with_provider(|provider, _, out| provider.configure(&setting, out))
        .unwrap();
}

#[test]
fn a_fake_agent_holds_a_conversation_and_follows_model_and_mode_changes() {
    let session = fake_agent(None);
    wait(&session, |snapshot| snapshot.status == ChatStatus::Idle);
    session.send("hello", &[]).unwrap();
    let snapshot = idle_with(&session, "small build: hello");
    assert_eq!(
        snapshot.item("call_1").unwrap().detail.as_deref(),
        Some("README.md")
    );
    assert_eq!(
        snapshot.controls.context,
        Some(ContextUsage {
            used: 100,
            max: 1000
        })
    );
    assert_eq!(session.conversation().as_deref(), Some("ses_fake"));

    configure(&session, ChatSetting::Model("large".into()));
    let snapshot = wait(&session, |snapshot| {
        snapshot.controls.model.as_deref() == Some("large")
    });
    assert_eq!(snapshot.controls.efforts(), ["low", "high"]);
    configure(&session, ChatSetting::Mode("plan".into()));
    wait(&session, |snapshot| {
        snapshot.controls.mode.as_deref() == Some("plan")
    });
    session.send("again", &[]).unwrap();
    idle_with(&session, "large plan: again");
    session.terminate();
}

#[test]
fn a_live_session_changes_to_an_effort_only_the_new_model_offers() {
    let session = fake_agent(None);
    wait(&session, |snapshot| snapshot.status == ChatStatus::Idle);
    let registry = ChatRegistry::default();
    registry.sessions.lock().unwrap().insert(
        "live".into(),
        ChatOwner::user("task", "grok", None),
        session,
    );
    let configure = |model, deadline| {
        registry.configure_agent("live", Some(model), Some("high"), Instant::now() + deadline)
    };
    assert_eq!(configure("large", Duration::from_secs(30)), Ok(()));
    let adopted = |session: &ChatSession| {
        let controls = &session.shared.lock().unwrap().snapshot.controls;
        (controls.effort.as_deref() == Some("high")).then_some(())
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    assert_eq!(registry.wait_for("live", deadline, adopted), Ok(()));
    assert_eq!(
        configure("stuck", Duration::ZERO),
        Err("The agent did not switch to the model stuck".into())
    );
    registry.close("live");
}

#[test]
fn a_fake_agent_resumes_a_conversation_with_its_history() {
    let session = fake_agent(Some("ses_fake"));
    let snapshot = wait(&session, |snapshot| snapshot.status == ChatStatus::Idle);
    let ids: Vec<_> = snapshot.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, ["msg_user_1", "msg_agent_1"]);
    session.send("next", &[]).unwrap();
    idle_with(&session, "small build: next");
    session.terminate();
}

#[test]
fn a_replayed_conversation_folds_into_the_items_it_showed() {
    let updates = [
        json!({ "sessionUpdate": "user_message_chunk", "messageId": "msg_user", "content": { "type": "text", "text": "List the files" } }),
        json!({ "sessionUpdate": "agent_thought_chunk", "messageId": "prt_thought", "content": { "type": "text", "text": "Listing" } }),
        json!({ "sessionUpdate": "tool_call", "toolCallId": "call_ls", "title": "ls", "kind": "execute", "status": "pending", "rawInput": {} }),
        json!({ "sessionUpdate": "tool_call_update", "toolCallId": "call_ls", "status": "completed", "rawInput": { "command": "ls" }, "rawOutput": { "output": "notes.txt" } }),
        json!({ "sessionUpdate": "usage_update", "used": 10, "size": 100 }),
        json!({ "sessionUpdate": "agent_message_chunk", "messageId": "msg_agent", "content": { "type": "text", "text": "notes.txt" } }),
    ];
    let items: Vec<_> = replayed_items(&updates)
        .into_iter()
        .map(|item| (item.kind, item.id))
        .collect();
    assert_eq!(
        items,
        [
            (ItemKind::User, "msg_user".to_string()),
            (ItemKind::Reasoning, "prt_thought".to_string()),
            (ItemKind::Command, "call_ls".to_string()),
            (ItemKind::Assistant, "msg_agent".to_string()),
        ]
    );
}

fn permission_request(id: u64, options: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "session/request_permission", "params": {
        "sessionId": "ses",
        "toolCall": { "toolCallId": "call", "title": "deploy", "kind": "other", "rawInput": { "target": "prod" } },
        "options": options,
    } })
}

fn opencode_options() -> Value {
    json!([
        { "optionId": "once", "kind": "allow_once", "name": "Allow once" },
        { "optionId": "always", "kind": "allow_always", "name": "Always allow" },
        { "optionId": "reject", "kind": "reject_once", "name": "Reject" },
    ])
}

fn asking(options: Value) -> (AcpProvider, ChatSnapshot) {
    let (mut provider, mut snapshot) = ready();
    send(&mut provider, &mut snapshot, "go");
    feed(
        &mut provider,
        &mut snapshot,
        permission_request(70, options),
    );
    (provider, snapshot)
}

fn respond(
    provider: &mut AcpProvider,
    snapshot: &mut ChatSnapshot,
    id: &str,
    response: &ChatResponse,
) -> Result<ProviderOutput, String> {
    let mut out = ProviderOutput::default();
    provider.respond(id, response, snapshot, &mut out)?;
    for event in &out.events {
        snapshot.apply(event);
    }
    Ok(out)
}

fn outcome(out: &ProviderOutput) -> Value {
    written(out)[0]["result"]["outcome"].clone()
}

#[test]
fn a_permission_request_waits_for_the_option_the_user_picks() {
    let (mut provider, mut snapshot) = asking(opencode_options());
    let request = snapshot.pending[0].clone();
    assert_eq!(request.id, "agent-70");
    assert_eq!(request.title, "Allow deploy?");
    assert_eq!(
        request.detail.as_deref(),
        Some("{\n  \"target\": \"prod\"\n}")
    );
    let answer = respond(
        &mut provider,
        &mut snapshot,
        "agent-70",
        &decided("allowAlways"),
    )
    .unwrap();
    assert_eq!(
        written(&answer)[0],
        json!({ "jsonrpc": "2.0", "id": 70, "result": { "outcome": { "outcome": "selected", "optionId": "always" } } })
    );
    assert!(snapshot.pending.is_empty());
}

#[test]
fn a_rejection_picks_the_agents_reject_option_and_a_late_answer_is_refused() {
    let (mut provider, mut snapshot) = asking(opencode_options());
    let answer = respond(&mut provider, &mut snapshot, "agent-70", &decided("deny")).unwrap();
    assert_eq!(
        outcome(&answer),
        json!({ "outcome": "selected", "optionId": "reject" })
    );
    let late = respond(&mut provider, &mut snapshot, "agent-70", &decided("allow"));
    assert_eq!(
        late.err().as_deref(),
        Some("That request is no longer pending")
    );
}

fn unattended_outcome(default: PendingDefault, options: Value) -> Value {
    let (mut provider, mut snapshot) = asking(options);
    let response = provider.unattended_response(default);
    outcome(&respond(&mut provider, &mut snapshot, "agent-70", &response).unwrap())
}

#[test]
fn an_unattended_allow_picks_allow_once_never_allow_always() {
    assert_eq!(
        unattended_outcome(PendingDefault::Allow, opencode_options()),
        json!({ "outcome": "selected", "optionId": "once" })
    );
}

#[test]
fn an_unattended_allow_without_an_allow_once_option_rejects() {
    let options = json!([
        { "optionId": "forever", "kind": "allow_always", "name": "Always" },
        { "optionId": "no", "kind": "reject_once", "name": "No" },
    ]);
    assert_eq!(
        unattended_outcome(PendingDefault::Allow, options),
        json!({ "outcome": "selected", "optionId": "no" })
    );
}

#[test]
fn an_unattended_deny_without_reject_once_cancels_instead_of_rejecting_always() {
    let options = json!([
        { "optionId": "yes", "kind": "allow_once", "name": "Yes" },
        { "optionId": "never", "kind": "reject_always", "name": "Never" },
    ]);
    assert_eq!(
        unattended_outcome(PendingDefault::Deny, options),
        json!({ "outcome": "cancelled" })
    );
}

#[test]
fn a_session_without_lasting_approvals_offers_no_always_allow() {
    let (mut provider, mut snapshot) =
        ready_provider(AcpProvider::new("/wt".into(), None).without_lasting_approvals());
    send(&mut provider, &mut snapshot, "go");
    feed(
        &mut provider,
        &mut snapshot,
        permission_request(70, opencode_options()),
    );
    let PendingKind::Approval { decisions, .. } = &snapshot.pending[0].kind else {
        panic!("not an approval");
    };
    let ids: Vec<_> = decisions
        .iter()
        .map(|decision| decision.id.as_str())
        .collect();
    assert_eq!(ids, ["allow", "deny"]);
    let answer = respond(
        &mut provider,
        &mut snapshot,
        "agent-70",
        &decided("allowAlways"),
    )
    .unwrap();
    assert_eq!(
        outcome(&answer),
        json!({ "outcome": "selected", "optionId": "reject" })
    );
}

#[test]
fn options_of_a_repeated_or_unknown_kind_keep_the_agents_id() {
    let options = json!([
        { "optionId": "once", "kind": "allow_once", "name": "Allow once" },
        { "optionId": "session", "kind": "allow_once", "name": "Allow this session" },
        { "optionId": "ask", "kind": "custom" },
        { "optionId": "deny", "name": "No kind" },
        { "kind": "reject_once", "name": "Missing id" },
    ]);
    let (_, snapshot) = asking(options);
    let PendingKind::Approval { decisions, .. } = &snapshot.pending[0].kind else {
        panic!("not an approval");
    };
    let decisions: Vec<_> = decisions
        .iter()
        .map(|decision| (decision.id.as_str(), decision.label.as_str()))
        .collect();
    assert_eq!(
        decisions,
        [
            ("allow", "Allow once"),
            ("option:session", "Allow this session"),
            ("option:ask", "ask"),
            ("option:deny", "No kind")
        ]
    );
}

#[test]
fn interrupting_cancels_the_requests_still_pending() {
    let (mut provider, mut snapshot) = asking(opencode_options());
    let mut out = ProviderOutput::default();
    provider.interrupt(&mut out);
    for event in &out.events {
        snapshot.apply(event);
    }
    let writes = written(&out);
    assert_eq!(writes[0]["method"], "session/cancel");
    assert_eq!(writes[1]["id"], 70);
    assert_eq!(
        writes[1]["result"]["outcome"],
        json!({ "outcome": "cancelled" })
    );
    assert!(snapshot.pending.is_empty());
    let mut again = ProviderOutput::default();
    provider.interrupt(&mut again);
    assert!(again.writes.is_empty());

    let late = feed(
        &mut provider,
        &mut snapshot,
        permission_request(71, opencode_options()),
    );
    assert_eq!(
        written(&late)[0],
        json!({ "jsonrpc": "2.0", "id": 71, "result": { "outcome": { "outcome": "cancelled" } } })
    );
    assert!(snapshot.pending.is_empty());
}

#[test]
fn hook_requests_raised_while_the_turn_is_cancelled_are_cancelled_at_once() {
    let (mut provider, mut snapshot, hook) = hooked();
    provider.interrupt(&mut ProviderOutput::default());
    hook.raise(HookRequest::Question {
        id: "q1".into(),
        questions: color_question(),
    });
    poll(&mut provider, &mut snapshot);
    assert!(snapshot.pending.is_empty());
    assert_eq!(
        hook.answers(),
        [("q1".to_string(), HookAnswer::Question(None))]
    );
}

#[derive(Default)]
struct HookState {
    watched: Option<String>,
    wake: Option<Wake>,
    requests: Vec<HookRequest>,
    answers: Vec<(String, HookAnswer)>,
}

#[derive(Clone, Default)]
struct OutOfBand(Arc<std::sync::Mutex<HookState>>);

impl OutOfBand {
    fn raise(&self, request: HookRequest) {
        let mut state = self.0.lock().unwrap();
        state.requests.push(request);
        state.wake.as_ref().unwrap().wake();
    }

    fn answers(&self) -> Vec<(String, HookAnswer)> {
        self.0.lock().unwrap().answers.clone()
    }
}

impl AcpHooks for OutOfBand {
    fn last_user_message_id(&self, _: &str) -> Option<String> {
        None
    }

    fn watch(&mut self, session_id: &str, wake: Wake) {
        let mut state = self.0.lock().unwrap();
        state.watched = Some(session_id.into());
        state.wake = Some(wake);
    }

    fn requests(&mut self) -> Vec<HookRequest> {
        std::mem::take(&mut self.0.lock().unwrap().requests)
    }

    fn answer(&mut self, id: &str, answer: HookAnswer) {
        self.0.lock().unwrap().answers.push((id.into(), answer));
    }
}

fn color_question() -> Vec<Question> {
    vec![Question {
        id: "color".into(),
        header: "Color".into(),
        question: "Which color?".into(),
        options: vec![QuestionOption {
            label: "Red".into(),
            description: None,
        }],
        allow_other: false,
        multi_select: false,
        secret: false,
    }]
}

fn hooked() -> (AcpProvider, ChatSnapshot, OutOfBand) {
    let hook = OutOfBand::default();
    let provider = AcpProvider::new("/wt".into(), None).with_hooks(Box::new(hook.clone()));
    let (mut provider, mut snapshot) = ready_provider(provider);
    send(&mut provider, &mut snapshot, "go");
    (provider, snapshot, hook)
}

fn poll(provider: &mut AcpProvider, snapshot: &mut ChatSnapshot) {
    let mut out = ProviderOutput::default();
    provider.poll(&mut out);
    for event in &out.events {
        snapshot.apply(event);
    }
}

#[test]
fn hook_requests_are_shown_and_answered_through_the_hook() {
    let (mut provider, mut snapshot, hook) = hooked();
    assert_eq!(hook.0.lock().unwrap().watched.as_deref(), Some("ses"));
    let child = permission_request(0, opencode_options())["params"].clone();
    hook.raise(HookRequest::Permission {
        id: "per_1".into(),
        request: child,
    });
    hook.raise(HookRequest::Question {
        id: "que_1".into(),
        questions: color_question(),
    });
    poll(&mut provider, &mut snapshot);
    let ids: Vec<_> = snapshot
        .pending
        .iter()
        .map(|request| request.id.as_str())
        .collect();
    assert_eq!(ids, ["hook-per_1", "hook-que_1"]);
    assert!(matches!(
        snapshot.pending[1].kind,
        PendingKind::Question { .. }
    ));

    let answers = ChatResponse {
        answers: HashMap::from([("color".to_string(), vec!["Red".to_string()])]),
        ..Default::default()
    };
    let out = respond(&mut provider, &mut snapshot, "hook-que_1", &answers).unwrap();
    assert!(out.writes.is_empty());
    respond(
        &mut provider,
        &mut snapshot,
        "hook-per_1",
        &decided("allow"),
    )
    .unwrap();
    assert_eq!(
        hook.answers(),
        [
            (
                "que_1".to_string(),
                HookAnswer::Question(Some(answers.answers))
            ),
            (
                "per_1".to_string(),
                HookAnswer::Permission(Some("once".into()))
            ),
        ]
    );
}

#[test]
fn a_declined_or_unattended_question_gets_no_answers() {
    let (mut provider, mut snapshot, hook) = hooked();
    for id in ["q1", "q2"] {
        hook.raise(HookRequest::Question {
            id: id.into(),
            questions: color_question(),
        });
    }
    poll(&mut provider, &mut snapshot);
    respond(&mut provider, &mut snapshot, "hook-q1", &decided("deny")).unwrap();
    let unattended = provider.unattended_response(PendingDefault::Allow);
    respond(&mut provider, &mut snapshot, "hook-q2", &unattended).unwrap();
    assert_eq!(
        hook.answers(),
        [
            ("q1".to_string(), HookAnswer::Question(None)),
            ("q2".to_string(), HookAnswer::Question(None)),
        ]
    );
}

#[test]
fn hook_requests_left_when_the_turn_ends_are_cancelled() {
    let (mut provider, mut snapshot, hook) = hooked();
    hook.raise(HookRequest::Question {
        id: "q1".into(),
        questions: color_question(),
    });
    poll(&mut provider, &mut snapshot);
    feed(
        &mut provider,
        &mut snapshot,
        response(3, json!({ "stopReason": "end_turn" })),
    );
    assert!(snapshot.pending.is_empty());
    assert_eq!(
        hook.answers(),
        [("q1".to_string(), HookAnswer::Question(None))]
    );
}

#[test]
fn a_hook_request_the_agent_settled_is_withdrawn_without_an_answer() {
    let (mut provider, mut snapshot, hook) = hooked();
    hook.raise(HookRequest::Question {
        id: "q1".into(),
        questions: color_question(),
    });
    poll(&mut provider, &mut snapshot);
    for id in ["q1", "q1", "unknown"] {
        hook.raise(HookRequest::Withdrawn { id: id.into() });
    }
    poll(&mut provider, &mut snapshot);
    assert!(snapshot.pending.is_empty());
    assert!(hook.answers().is_empty());
    assert!(respond(&mut provider, &mut snapshot, "hook-q1", &decided("deny")).is_err());
}

#[test]
fn hooks_raise_nothing_outside_acp_unless_they_say_so() {
    let mut hooks = FixedId("msg");
    assert!(hooks.requests().is_empty());
    hooks.answer("q1", HookAnswer::Question(None));
}

#[test]
fn a_held_message_released_without_steering_keeps_waiting_for_the_turn() {
    let (mut provider, mut snapshot) = ready();
    send(&mut provider, &mut snapshot, "go");
    send(&mut provider, &mut snapshot, "later");
    let held = items_of(&snapshot, ItemKind::User)[1].id.clone();
    provider
        .hold_queued(&held, &mut ProviderOutput::default())
        .unwrap();
    let mut out = ProviderOutput::default();
    provider
        .release_queued(&held, &QueuedEdit::default(), &mut out)
        .unwrap();
    assert!(out.writes.is_empty());
    let next = feed(
        &mut provider,
        &mut snapshot,
        response(3, json!({ "stopReason": "end_turn" })),
    );
    assert_eq!(prompt_texts(&next), ["later"]);
}

#[test]
fn providers_without_hooks_have_nothing_to_poll() {
    let (mut provider, mut snapshot) = ready();
    assert!(provider.side_channel().is_none());
    poll(&mut provider, &mut snapshot);
    assert!(snapshot.pending.is_empty());
}

fn steer(provider: &mut AcpProvider, snapshot: &mut ChatSnapshot, text: &str) -> ProviderOutput {
    let mut out = ProviderOutput::default();
    provider.steer(text, &mut out).unwrap();
    for event in &out.events {
        snapshot.apply(event);
    }
    out
}

fn cancelled(id: u64) -> Value {
    response(id, json!({ "stopReason": "cancelled" }))
}

fn prompt_texts(out: &ProviderOutput) -> Vec<String> {
    written(out)
        .iter()
        .filter(|write| write["method"] == "session/prompt")
        .flat_map(|write| write["params"]["prompt"].as_array().unwrap().clone())
        .map(|block| block["text"].as_str().unwrap().to_string())
        .collect()
}

fn user_status<'a>(snapshot: &'a ChatSnapshot, text: &str) -> Option<&'a str> {
    snapshot
        .items
        .iter()
        .rfind(|item| item.kind == ItemKind::User && item.text == text)
        .and_then(|item| item.status.as_deref())
}

#[test]
fn a_steer_cancels_the_turn_and_runs_next_told_to_resume() {
    let (mut provider, mut snapshot) = ready();
    let first = steer(&mut provider, &mut snapshot, "go");
    assert!(first.starts_turn);
    send(&mut provider, &mut snapshot, "later");
    let cut = steer(&mut provider, &mut snapshot, "use rebase");
    assert_eq!(written(&cut)[0]["method"], "session/cancel");
    assert_eq!(user_status(&snapshot, "use rebase"), Some(STEERED));
    let second = steer(&mut provider, &mut snapshot, "and squash");
    assert!(second.writes.is_empty());

    let resumed = feed(&mut provider, &mut snapshot, cancelled(3));
    assert!(resumed.interrupted && resumed.starts_turn);
    assert_eq!(prompt_texts(&resumed), [STEER_CONTEXT, "use rebase"]);
    assert_eq!(written(&resumed)[1]["method"], "session/cancel");
    assert_eq!(user_status(&snapshot, "use rebase"), Some(STEERED));

    let resumed = feed(&mut provider, &mut snapshot, cancelled(4));
    assert_eq!(prompt_texts(&resumed), [STEER_CONTEXT, "and squash"]);
    let last = feed(
        &mut provider,
        &mut snapshot,
        response(5, json!({ "stopReason": "end_turn" })),
    );
    assert_eq!(prompt_texts(&last), ["later"]);
    assert_eq!(user_status(&snapshot, "later"), None);
}

#[test]
fn a_queued_message_steers_once_and_a_steer_after_the_turn_runs_plainly() {
    let (mut provider, mut snapshot) = ready();
    send(&mut provider, &mut snapshot, "go");
    send(&mut provider, &mut snapshot, "/review");
    let queued = items_of(&snapshot, ItemKind::User)[1].id.clone();
    let mut out = ProviderOutput::default();
    provider.steer_queued(&queued, &mut out).unwrap();
    assert_eq!(written(&out)[0]["method"], "session/cancel");
    assert!(provider.steer_queued(&queued, &mut out).is_err());
    let next = feed(&mut provider, &mut snapshot, cancelled(3));
    assert_eq!(prompt_texts(&next), ["/review"]);

    send(&mut provider, &mut snapshot, "and then");
    let queued = items_of(&snapshot, ItemKind::User)[2].id.clone();
    provider.steer_queued(&queued, &mut out).unwrap();
    let after = feed(
        &mut provider,
        &mut snapshot,
        response(4, json!({ "stopReason": "end_turn" })),
    );
    assert_eq!(prompt_texts(&after), ["and then"]);
}

#[test]
fn a_held_message_waits_until_released_with_its_edit() {
    let (mut provider, mut snapshot) = ready();
    send(&mut provider, &mut snapshot, "go");
    send(&mut provider, &mut snapshot, "use merge");
    send(&mut provider, &mut snapshot, "then push");
    let held = items_of(&snapshot, ItemKind::User)[1].id.clone();
    assert_eq!(
        provider.hold_queued(&held, &mut ProviderOutput::default()),
        Ok("use merge".to_string())
    );
    let next = feed(
        &mut provider,
        &mut snapshot,
        response(3, json!({ "stopReason": "end_turn" })),
    );
    assert_eq!(prompt_texts(&next), ["then push"]);

    let edit = QueuedEdit {
        text: Some("use rebase".into()),
        steer: true,
    };
    let mut out = ProviderOutput::default();
    provider.release_queued(&held, &edit, &mut out).unwrap();
    for event in &out.events {
        snapshot.apply(event);
    }
    assert_eq!(written(&out)[0]["method"], "session/cancel");
    assert_eq!(user_status(&snapshot, "use rebase"), Some(STEERED));
    let resumed = feed(&mut provider, &mut snapshot, cancelled(4));
    assert_eq!(prompt_texts(&resumed), [STEER_CONTEXT, "use rebase"]);
}

#[test]
fn a_message_released_while_idle_runs_at_once_and_unqueuing_returns_its_context() {
    let (mut provider, mut snapshot) = ready();
    send(&mut provider, &mut snapshot, "go");
    provider.add_context("<context>ran ls</context>".into());
    send(&mut provider, &mut snapshot, "keep");
    send(&mut provider, &mut snapshot, "drop");
    let users = items_of(&snapshot, ItemKind::User);
    let (keep, drop) = (users[1].id.clone(), users[2].id.clone());
    provider
        .hold_queued(&keep, &mut ProviderOutput::default())
        .unwrap();
    provider
        .unqueue(&drop, &mut ProviderOutput::default())
        .unwrap();
    assert!(provider
        .hold_queued(&drop, &mut ProviderOutput::default())
        .is_err());
    assert!(provider
        .release_queued(
            &drop,
            &QueuedEdit::default(),
            &mut ProviderOutput::default()
        )
        .is_err());
    feed(
        &mut provider,
        &mut snapshot,
        response(3, json!({ "stopReason": "end_turn" })),
    );
    assert_eq!(snapshot.status, ChatStatus::Idle);
    let mut out = ProviderOutput::default();
    provider
        .release_queued(&keep, &QueuedEdit::default(), &mut out)
        .unwrap();
    assert_eq!(prompt_texts(&out), ["<context>ran ls</context>", "keep"]);
    assert!(out.starts_turn);
}

#[test]
fn steering_needs_an_open_session() {
    let mut provider = AcpProvider::new("/wt".into(), None);
    let mut out = ProviderOutput::default();
    assert_eq!(
        provider.steer("go", &mut out).err().as_deref(),
        Some(NOT_READY)
    );
}

#[test]
fn a_replayed_steer_hides_its_note_and_marks_the_message_after_its_context() {
    let (mut provider, mut snapshot) = ready();
    send(&mut provider, &mut snapshot, "go");
    let context = shell::context(&ChatItem::new("row", ItemKind::Shell, "ls"));
    provider.add_context(context.clone());
    steer(&mut provider, &mut snapshot, "use rebase");
    let resumed = feed(&mut provider, &mut snapshot, cancelled(3));
    assert_eq!(
        prompt_texts(&resumed),
        [context.as_str(), STEER_CONTEXT, "use rebase"]
    );

    let mut transcript = Transcript::default();
    for text in prompt_texts(&resumed) {
        transcript.user_chunk(&json!({
            "sessionUpdate": "user_message_chunk", "messageId": "msg_1",
            "content": { "type": "text", "text": text },
        }));
    }
    let items = transcript.take_items();
    let rows: Vec<_> = items
        .iter()
        .map(|item| (item.kind, item.id.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            (ItemKind::Shell, "msg_1-context"),
            (ItemKind::User, "msg_1")
        ]
    );
    assert_eq!(items[1].status.as_deref(), Some(STEERED));
    assert_eq!(items[1].text, "use rebase");
}

fn generation_of(session: &ChatSession) -> u64 {
    session.shared.lock().unwrap().snapshot.generation
}

fn asked(session: &ChatSession) -> PendingRequest {
    wait(session, |snapshot| !snapshot.pending.is_empty()).pending[0].clone()
}

#[test]
fn a_fake_agent_runs_what_the_user_approves() {
    let session = fake_agent(None);
    wait(&session, |snapshot| snapshot.status == ChatStatus::Idle);
    session.send("ask", &[]).unwrap();
    let request = asked(&session);
    assert_eq!(request.detail.as_deref(), Some("$ rm -rf build"));
    session
        .respond(&request.id, &decided("allow"), generation_of(&session))
        .unwrap();
    idle_with(&session, "permission: once");
    session.terminate();
}

#[test]
fn a_fake_agent_is_told_of_a_rejection_and_late_answers_are_refused() {
    let session = fake_agent(None);
    wait(&session, |snapshot| snapshot.status == ChatStatus::Idle);
    session.send("ask", &[]).unwrap();
    let request = asked(&session);
    let generation = generation_of(&session);
    let earlier = session.respond(&request.id, &decided("allow"), generation - 1);
    assert_eq!(
        earlier.err().as_deref(),
        Some("That request belongs to an earlier chat session")
    );
    session
        .respond(&request.id, &decided("deny"), generation)
        .unwrap();
    idle_with(&session, "permission: reject");
    let late = session.respond(&request.id, &decided("allow"), generation);
    assert_eq!(
        late.err().as_deref(),
        Some("That request is no longer pending")
    );
    session.terminate();
}

#[test]
fn a_fake_agent_gets_the_default_when_no_one_answers_in_time() {
    let resolution = PendingResolution {
        timeout: Duration::from_millis(20),
        default: PendingDefault::Allow,
    };
    let session = fake_session(AcpProvider::new("/tmp".into(), None), Some(resolution));
    wait(&session, |snapshot| snapshot.status == ChatStatus::Idle);
    session.send("ask", &[]).unwrap();
    let snapshot = idle_with(&session, "permission: once");
    assert_eq!(snapshot.unanswered.len(), 1);
    assert_eq!(snapshot.unanswered[0].resolution, PendingDefault::Allow);
    session.terminate();
}

#[test]
fn a_fake_agent_is_cancelled_and_resumed_by_a_steer() {
    let session = fake_agent(None);
    wait(&session, |snapshot| snapshot.status == ChatStatus::Idle);
    session.send("wait", &[]).unwrap();
    wait(&session, |snapshot| {
        snapshot.items.iter().any(|item| item.text == "waiting")
    });
    assert!(session.steer("use rebase").unwrap());
    let snapshot = idle_with(
        &session,
        &format!("small build: {STEER_CONTEXT} use rebase"),
    );
    assert_eq!(user_status(&snapshot, "use rebase"), Some(STEERED));
    session.terminate();
}

#[test]
fn a_fake_agent_session_shows_what_the_hook_raises_outside_acp() {
    let hook = OutOfBand::default();
    let provider = AcpProvider::new("/tmp".into(), None).with_hooks(Box::new(hook.clone()));
    let session = fake_session(provider, None);
    wait(&session, |snapshot| snapshot.status == ChatStatus::Idle);
    hook.raise(HookRequest::Question {
        id: "que_1".into(),
        questions: color_question(),
    });
    let request = asked(&session);
    assert_eq!(request.id, "hook-que_1");
    session
        .respond(&request.id, &decided("deny"), generation_of(&session))
        .unwrap();
    assert_eq!(
        hook.answers(),
        [("que_1".to_string(), HookAnswer::Question(None))]
    );
    session.terminate();
}

/// An agent that compacts with `/compact`, marks `msg_summary` as a summary and records renames.
#[derive(Clone, Default)]
struct Compacting {
    renamed: Arc<std::sync::Mutex<Vec<(String, String)>>>,
}

impl AcpHooks for Compacting {
    fn last_user_message_id(&self, _: &str) -> Option<String> {
        Some("msg_user".into())
    }

    fn compact_command(&self) -> Option<&'static str> {
        Some("/compact")
    }

    fn summaries(&self, _: &str) -> HashSet<String> {
        HashSet::from(["msg_summary".to_string(), "prt_summary".to_string()])
    }

    fn rename(&self, session_id: &str, title: &str) -> Result<(), String> {
        self.renamed
            .lock()
            .unwrap()
            .push((session_id.into(), title.into()));
        Ok(())
    }
}

fn compacting() -> (AcpProvider, ChatSnapshot, Compacting) {
    let hook = Compacting::default();
    let provider = AcpProvider::new("/wt".into(), None).with_hooks(Box::new(hook.clone()));
    let (provider, snapshot) = ready_provider(provider);
    (provider, snapshot, hook)
}

fn compact(provider: &mut AcpProvider, snapshot: &mut ChatSnapshot) -> ProviderOutput {
    let mut out = ProviderOutput::default();
    provider.compact(None, &mut out).unwrap();
    for event in &out.events {
        snapshot.apply(event);
    }
    out
}

fn summary_chunk() -> Value {
    update(json!({
        "sessionUpdate": "agent_message_chunk", "messageId": "msg_summary",
        "content": { "type": "text", "text": "Summary of the conversation" },
    }))
}

#[test]
fn compacting_runs_the_agents_command_and_shows_only_a_compaction_notice() {
    let (mut provider, mut snapshot, _) = compacting();
    let started = compact(&mut provider, &mut snapshot);
    assert_eq!(prompt_texts(&started), ["/compact"]);
    assert!(started.starts_turn);
    assert!(snapshot.compacting);
    assert!(items_of(&snapshot, ItemKind::User).is_empty());
    feed(&mut provider, &mut snapshot, summary_chunk());
    let ended = feed(
        &mut provider,
        &mut snapshot,
        response(3, json!({ "stopReason": "end_turn" })),
    );
    assert!(!snapshot.compacting);
    assert!(ended.agent_ids.is_empty());
    let kinds: Vec<_> = snapshot
        .items
        .iter()
        .filter(|item| item.kind != ItemKind::TurnSummary)
        .map(|item| (item.kind, item.text.as_str()))
        .collect();
    assert_eq!(kinds, [(ItemKind::Notice, COMPACTED)]);
}

#[test]
fn typing_the_compact_command_compacts_and_custom_instructions_are_refused() {
    let (mut provider, mut snapshot, _) = compacting();
    let mut out = ProviderOutput::default();
    assert_eq!(
        provider.compact(Some("keep the plan"), &mut out),
        Err("This agent compacts without custom instructions".into())
    );
    let typed = send(&mut provider, &mut snapshot, " /compact ");
    assert_eq!(prompt_texts(&typed), ["/compact"]);
    assert!(snapshot.compacting);
    let commands: Vec<_> = provider
        .controls
        .commands
        .iter()
        .map(|command| command.name.as_str())
        .collect();
    assert!(commands.contains(&"compact"));
}

#[test]
fn a_compaction_asked_during_a_turn_waits_and_leaves_the_context_for_the_next_message() {
    let (mut provider, mut snapshot, _) = compacting();
    send(&mut provider, &mut snapshot, "first");
    provider.add_context("shell output".into());
    compact(&mut provider, &mut snapshot);
    assert_eq!(user_status(&snapshot, "/compact"), Some(QUEUED));
    let next = feed(
        &mut provider,
        &mut snapshot,
        response(3, json!({ "stopReason": "end_turn" })),
    );
    assert_eq!(prompt_texts(&next), ["/compact"]);
    assert_eq!(user_status(&snapshot, "/compact"), None);
    assert!(snapshot.compacting);
    feed(
        &mut provider,
        &mut snapshot,
        response(4, json!({ "stopReason": "end_turn" })),
    );
    let after = send(&mut provider, &mut snapshot, "second");
    let prompt = &written(&after)[0]["params"]["prompt"];
    assert_eq!(prompt[0]["text"], "shell output");
}

#[test]
fn a_failed_or_cancelled_compaction_shows_no_notice() {
    let (mut provider, mut snapshot, _) = compacting();
    compact(&mut provider, &mut snapshot);
    feed(&mut provider, &mut snapshot, session_error(3));
    assert!(!snapshot.compacting);
    compact(&mut provider, &mut snapshot);
    feed(&mut provider, &mut snapshot, cancelled(4));
    assert!(items_of(&snapshot, ItemKind::Notice)
        .iter()
        .all(|item| item.text != COMPACTED));
}

#[test]
fn a_replayed_summary_shows_as_a_compaction() {
    let hooked = AcpProvider::new("/wt".into(), Some("ses".into()))
        .with_hooks(Box::new(Compacting::default()));
    let mut provider = hooked;
    let (mut snapshot, _) = started(&mut provider, capabilities());
    let thought = update(json!({
        "sessionUpdate": "agent_thought_chunk", "messageId": "prt_summary",
        "content": { "type": "text", "text": "Summarizing" },
    }));
    feed(&mut provider, &mut snapshot, thought);
    feed(&mut provider, &mut snapshot, summary_chunk());
    feed(
        &mut provider,
        &mut snapshot,
        response(2, json!({ "sessionId": "ses" })),
    );
    assert_eq!(snapshot.items.len(), 1);
    let item = &snapshot.items[0];
    assert_eq!(
        (item.id.as_str(), item.kind, item.text.as_str()),
        ("compaction-msg_summary", ItemKind::Notice, COMPACTED)
    );
}

#[test]
fn the_open_conversation_is_renamed_through_the_hook() {
    let (mut provider, _, hook) = compacting();
    let mut out = ProviderOutput::default();
    provider.rename("New name", &mut out).unwrap();
    assert_eq!(
        *hook.renamed.lock().unwrap(),
        [("ses".to_string(), "New name".to_string())]
    );
    let (mut plain, _) = ready();
    assert!(plain.rename("x", &mut out).is_err());
    let mut opening =
        AcpProvider::new("/wt".into(), None).with_hooks(Box::new(Compacting::default()));
    assert_eq!(opening.rename("x", &mut out), Err(NOT_READY.into()));
}

#[test]
fn a_sent_message_is_known_by_the_id_the_agent_gave_it() {
    let (mut provider, mut snapshot, _) = compacting();
    let sent = send(&mut provider, &mut snapshot, "hello");
    let item = written(&sent)[0]["id"].clone();
    assert_eq!(item, 3);
    let user = items_of(&snapshot, ItemKind::User)[0].id.clone();
    assert_eq!(provider.agent_message_id(&user), None);
    feed(
        &mut provider,
        &mut snapshot,
        response(3, json!({ "stopReason": "end_turn" })),
    );
    assert_eq!(provider.agent_message_id(&user), Some("msg_user".into()));
}

#[test]
fn hooks_without_extensions_neither_compact_rename_nor_mark_summaries() {
    let hooks = FixedId("msg");
    assert_eq!(hooks.compact_command(), None);
    assert!(hooks.summaries("ses").is_empty());
    assert!(hooks.rename("ses", "x").is_err());
}

fn release(provider: &mut AcpProvider, snapshot: &mut ChatSnapshot, item: &str, text: &str) {
    let mut out = ProviderOutput::default();
    provider.hold_queued(item, &mut out).unwrap();
    let edit = QueuedEdit {
        text: Some(text.into()),
        steer: false,
    };
    provider.release_queued(item, &edit, &mut out).unwrap();
    for event in &out.events {
        snapshot.apply(event);
    }
}

fn queued_id(snapshot: &ChatSnapshot) -> String {
    snapshot
        .items
        .iter()
        .rfind(|item| item.status.as_deref() == Some(QUEUED))
        .unwrap()
        .id
        .clone()
}

#[test]
fn a_queued_compaction_edited_into_a_message_runs_as_that_message_and_back() {
    let (mut provider, mut snapshot, _) = compacting();
    send(&mut provider, &mut snapshot, "first");
    compact(&mut provider, &mut snapshot);
    let compaction = queued_id(&snapshot);
    release(&mut provider, &mut snapshot, &compaction, "check the tests");
    send(&mut provider, &mut snapshot, "third");
    let message = queued_id(&snapshot);
    release(&mut provider, &mut snapshot, &message, "/compact");
    feed(
        &mut provider,
        &mut snapshot,
        response(3, json!({ "stopReason": "end_turn" })),
    );
    assert!(!snapshot.compacting);
    assert_eq!(user_status(&snapshot, "check the tests"), None);
    feed(
        &mut provider,
        &mut snapshot,
        response(4, json!({ "stopReason": "end_turn" })),
    );
    assert!(snapshot.compacting);
}

#[test]
fn steering_with_the_compact_command_compacts() {
    let (mut provider, mut snapshot, _) = compacting();
    let out = steer(&mut provider, &mut snapshot, "/compact");
    assert_eq!(prompt_texts(&out), ["/compact"]);
    assert!(snapshot.compacting);
}

fn held_to_verdict() -> (AcpProvider, ChatSnapshot) {
    let schema = json!({
        "type": "object",
        "required": ["verdict"],
        "properties": { "verdict": { "enum": ["pass", "reject"] } }
    });
    ready_provider(
        AcpProvider::new("/wt".into(), None)
            .held_to(Some(&schema))
            .unwrap(),
    )
}

fn reply(
    provider: &mut AcpProvider,
    snapshot: &mut ChatSnapshot,
    id: u64,
    text: &str,
) -> ProviderOutput {
    let chunk = json!({
        "sessionUpdate": "agent_message_chunk",
        "messageId": format!("reply-{id}"),
        "content": { "type": "text", "text": text },
    });
    feed(provider, snapshot, update(chunk));
    feed(
        provider,
        snapshot,
        response(id, json!({ "stopReason": "end_turn" })),
    )
}

fn last_assistant(snapshot: &ChatSnapshot) -> &str {
    &items_of(snapshot, ItemKind::Assistant).last().unwrap().text
}

#[test]
fn a_held_session_asks_for_the_schema_and_ends_on_its_json() {
    let (mut provider, mut snapshot) = held_to_verdict();
    let sent = send(&mut provider, &mut snapshot, "review");
    let texts = prompt_texts(&sent);
    assert_eq!(texts[0], "review");
    assert!(texts[1].contains("\"verdict\""), "{}", texts[1]);
    reply(
        &mut provider,
        &mut snapshot,
        3,
        "Done.\n```json\n{\"verdict\": \"pass\"}\n```",
    );
    assert_eq!(last_assistant(&snapshot), r#"{"verdict":"pass"}"#);
    assert_eq!(snapshot.status, ChatStatus::Idle);
    assert!(!snapshot.has_error());
}

#[test]
fn a_reply_that_is_already_the_json_is_kept_as_it_is() {
    let (mut provider, mut snapshot) = held_to_verdict();
    send(&mut provider, &mut snapshot, "review");
    reply(&mut provider, &mut snapshot, 3, "{\"verdict\": \"pass\"}");
    reply_count_is(&snapshot, 1);
}

fn reply_count_is(snapshot: &ChatSnapshot, count: usize) {
    assert_eq!(items_of(snapshot, ItemKind::Assistant).len(), count);
}

#[test]
fn a_reply_off_the_schema_is_sent_back_until_it_matches() {
    let (mut provider, mut snapshot) = held_to_verdict();
    send(&mut provider, &mut snapshot, "review");
    let correction = reply(&mut provider, &mut snapshot, 3, "{\"verdict\": \"maybe\"}");
    let texts = prompt_texts(&correction);
    assert!(
        texts[0].contains("does not match the required JSON schema"),
        "{}",
        texts[0]
    );
    assert!(texts[0].contains("/verdict"), "{}", texts[0]);
    assert_eq!(snapshot.status, ChatStatus::Busy);
    reply(&mut provider, &mut snapshot, 4, "{\"verdict\": \"reject\"}");
    assert_eq!(last_assistant(&snapshot), "{\"verdict\": \"reject\"}");
    assert_eq!(snapshot.status, ChatStatus::Idle);
    assert!(!snapshot.has_error());
}

#[test]
fn a_reply_still_off_the_schema_after_the_corrections_fails_the_turn() {
    let (mut provider, mut snapshot) = held_to_verdict();
    send(&mut provider, &mut snapshot, "review");
    reply(&mut provider, &mut snapshot, 3, "No JSON.");
    reply(&mut provider, &mut snapshot, 4, "Still none.");
    let last = reply(&mut provider, &mut snapshot, 5, "Nope.");
    assert!(prompt_texts(&last).is_empty());
    let errors = items_of(&snapshot, ItemKind::Error);
    assert_eq!(
        errors.last().unwrap().text,
        "The reply does not match the result schema: the reply holds no JSON object"
    );
    assert_eq!(snapshot.status, ChatStatus::Idle);
}

#[test]
fn a_cancelled_held_turn_is_not_sent_back() {
    let (mut provider, mut snapshot) = held_to_verdict();
    send(&mut provider, &mut snapshot, "review");
    let out = feed(
        &mut provider,
        &mut snapshot,
        response(3, json!({ "stopReason": "cancelled" })),
    );
    assert!(prompt_texts(&out).is_empty());
    assert!(items_of(&snapshot, ItemKind::Error).is_empty());
}

#[test]
fn a_session_held_to_an_invalid_schema_does_not_start() {
    let error = AcpProvider::new("/wt".into(), None)
        .held_to(Some(&json!({ "type": 3 })))
        .err()
        .unwrap();
    assert!(error.starts_with("Invalid result schema"), "{error}");
}

#[test]
fn a_replayed_prompt_leaves_out_its_schema_instructions() {
    let (provider, _) = held_to_verdict();
    let instructions = provider.output.as_ref().unwrap().instructions().to_string();
    let chunk = |text: &str| {
        json!({
            "sessionUpdate": "user_message_chunk",
            "messageId": "msg_user",
            "content": { "type": "text", "text": text },
        })
    };
    let items = replayed_items(&[chunk("review"), chunk(&instructions)]);
    let texts: Vec<_> = items.iter().map(|item| item.text.as_str()).collect();
    assert_eq!(texts, ["review"]);
}

#[test]
fn a_turn_tells_whether_the_provider_refused_it() {
    let blocked = |error: Value| {
        let (mut provider, mut snapshot) = ready();
        send(&mut provider, &mut snapshot, "review");
        let refused = json!({ "jsonrpc": "2.0", "id": 3, "error": error });
        feed(&mut provider, &mut snapshot, refused).blocked
    };
    let internal = |message: &str| {
        json!({
            "code": -32603,
            "message": format!("Internal error: {message}"),
            "data": { "service": "session", "errorName": "APIError" },
        })
    };
    let (signed_out, limited) = (Some(BlockKind::SignedOut), Some(BlockKind::UsageLimit));
    let unauthenticated = json!({ "code": AUTH_REQUIRED, "message": "Sign in first" });
    assert_eq!(blocked(unauthenticated), signed_out);
    assert_eq!(blocked(internal("Invalid API key")), signed_out);
    assert_eq!(blocked(internal("Insufficient credits")), limited);
    assert_eq!(
        blocked(json!({
            "code": -32603,
            "message": "Internal error",
            "data": "You've reached your free usage limit for now",
        })),
        limited
    );
    assert_eq!(blocked(internal("Model not found")), None);
}

/// Works between turns once told so by a notification of its own.
#[derive(Default)]
struct Backgrounding(bool);

impl AcpHooks for Backgrounding {
    fn last_user_message_id(&self, _: &str) -> Option<String> {
        None
    }

    fn notified(&mut self, params: &Value) {
        self.0 = params["working"] == true;
    }

    fn works_between_turns(&self) -> bool {
        self.0
    }
}

#[test]
fn the_agents_own_notifications_tell_whether_it_works_between_turns() {
    let working = |session: &str| json!({ "jsonrpc": "2.0", "method": "_agent/work", "params": { "sessionId": session, "working": true } });
    let now = std::time::SystemTime::now();
    let provider = AcpProvider::new("/wt".into(), None).with_hooks(Box::<Backgrounding>::default());
    let (mut provider, mut snapshot) = ready_provider(provider);
    feed(&mut provider, &mut snapshot, working("another"));
    assert!(!provider.works_between_turns(now));
    feed(&mut provider, &mut snapshot, working("ses"));
    assert!(provider.works_between_turns(now));

    provider.replaying = true;
    provider.hooks = Some(Box::<Backgrounding>::default());
    feed(&mut provider, &mut snapshot, working("ses"));
    assert!(!provider.works_between_turns(now));

    let (mut plain, mut snapshot) = ready();
    feed(&mut plain, &mut snapshot, working("ses"));
    assert!(!plain.works_between_turns(now));

    let unaware = AcpProvider::new("/wt".into(), None).with_hooks(Box::new(FixedId("msg_1")));
    let (mut unaware, mut snapshot) = ready_provider(unaware);
    feed(&mut unaware, &mut snapshot, working("ses"));
    assert!(!unaware.works_between_turns(now));
}
