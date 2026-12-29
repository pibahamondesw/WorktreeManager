use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::App;

use super::*;
use crate::commands::agents::claude::Claude;
use crate::commands::agents::codex::Codex;
use crate::commands::agents::grok::Grok;
use crate::commands::agents::permission::Grant;
use crate::commands::automations::definition::AgentSettings;
use crate::commands::chat::test_support::{insert_live_session, set_turn};
use crate::commands::login_shell::remember_availability;
use crate::test_support::write_executable;

/// Answers every user message like Claude Code's stream-json mode, except messages asking it to
/// hang, and logs every line it receives.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
log="$(dirname "$0")/received.log"
printf 'slot=%s %s\n' "${TEST_ENV_NUMBER:-}" "$*" >> "$(dirname "$0")/argv.log"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  case "$line" in
    *control_request*)
      id="$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')"
      printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{}}}\n' "$id" ;;
    *hang*) ;;
    *verdict*)
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"structured_output":{"verdict":"pass"}}' ;;
    *'"type":"user"'*)
      printf '%s\n' '{"type":"assistant","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"All green"}]},"parent_tool_use_id":null}'
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"All green","permission_denials":[{"tool_name":"Bash","tool_use_id":"tu1","tool_input":{"command":"gh pr list"}}]}' ;;
  esac
done
"#;

/// Speaks ACP, which takes settings only once its session exists: `large` is the only model with
/// efforts, and replies name the model and effort that ran.
const FAKE_GROK: &str = r#"#!/usr/bin/python3 -u
import json, sys
state = {"model": "small", "effort": "low"}
def config():
    def option(id, category, values):
        return {"id": id, "category": category, "type": "select", "currentValue": state[id],
                "options": [{"value": value} for value in values]}
    options = [option("model", "model", ["small", "large"])]
    if state["model"] == "large":
        options.append(option("effort", "thought_level", ["low", "high"]))
    return {"configOptions": options}
for line in sys.stdin:
    message = json.loads(line)
    method, params = message.get("method"), message.get("params", {})
    result = {}
    if method == "session/new":
        result = {"sessionId": "s1", **config()}
    elif method == "session/set_config_option":
        state[params["configId"]] = params["value"]
        result = config()
    elif method == "session/prompt":
        text = state["model"] + " " + state["effort"]
        print(json.dumps({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s1", "update": {
            "sessionUpdate": "agent_message_chunk", "messageId": "m1", "content": {"type": "text", "text": text}}}}))
        result = {"stopReason": "end_turn"}
    print(json.dumps({"jsonrpc": "2.0", "id": message.get("id"), "result": result}))
"#;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = PathBuf::from(format!("/tmp/wtm-automation-chat-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("worktree")).unwrap();
        Self(fs::canonicalize(&dir).unwrap())
    }

    fn fake_claude(&self) -> String {
        let script = self.0.join("claude");
        write_executable(&script, FAKE_CLAUDE);
        let program = script.to_string_lossy().into_owned();
        remember_availability(&program, true);
        program
    }

    fn app(&self) -> App<MockRuntime> {
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = self.0.join("data").to_string_lossy().into_owned();
        let agents = Agents::with_adapters(vec![Arc::new(Claude::new(
            self.fake_claude(),
            Some(self.0.clone()),
        ))]);
        mock_builder()
            .manage(agents)
            .manage(ChatRegistry::default())
            .build(context)
            .unwrap()
    }

    fn grok_app(&self) -> App<MockRuntime> {
        let script = self.0.join("grok");
        write_executable(&script, FAKE_GROK);
        let program = script.to_string_lossy().into_owned();
        remember_availability(&program, true);
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = self.0.join("data").to_string_lossy().into_owned();
        mock_builder()
            .manage(Agents::with_adapters(vec![Arc::new(Grok::new(
                program, None,
            ))]))
            .manage(ChatRegistry::default())
            .build(context)
            .unwrap()
    }

    fn received(&self) -> String {
        fs::read_to_string(self.0.join("received.log")).unwrap_or_default()
    }

    fn argv(&self) -> String {
        fs::read_to_string(self.0.join("argv.log")).unwrap_or_default()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn worktree_task(scratch: &Scratch) -> ResolvedTask {
    ResolvedTask {
        id: "t1".into(),
        branch: "wtm/demo/1a2b3c4d".into(),
        folders: vec![scratch.0.join("worktree").to_string_lossy().into_owned()],
        repo_ids: vec!["r1".into()],
        linear_issue_id: None,
    }
}

#[test]
fn chat_sessions_run_turns_of_a_headless_agent_with_the_step_settings() {
    let scratch = Scratch::new();
    let app = scratch.app();
    let sessions = ChatSessions(app.handle().clone());
    assert!(sessions.available("claude"));
    assert!(!sessions.available("codex"));
    let settings = AgentSettings {
        id: "claude".into(),
        model: "opus".into(),
        effort: Some("high".into()),
        permission: UnattendedPolicy::default(),
    };
    let task = worktree_task(&scratch);
    let launch = SessionLaunch {
        agent: settings.clone(),
        grants: vec![Grant::Commit],
        read_only: false,
        output_schema: None,
        resume: None,
        env: vec![("TEST_ENV_NUMBER".into(), "13".into())],
        name: "Fix the parser · review".into(),
        task_tab: None,
    };

    let session_id = sessions.start(&task, &launch).unwrap();
    assert!(sessions.conversation(&session_id).is_some());
    let end = sessions.run_turn(&session_id, "Check my PRs", Duration::from_secs(20));
    assert_eq!(
        end,
        TurnEnd::Completed {
            reply: Some("All green".into()),
            error: None
        }
    );
    assert_eq!(
        sessions.settled_requests(&session_id),
        [SettledRequest {
            id: "tu1".into(),
            tool: "Bash".into(),
            input: Some(serde_json::json!({ "command": "gh pr list" })),
            allowed: false,
            question: false,
        }]
    );
    assert_eq!(
        sessions.run_turn(&session_id, "hang", Duration::from_millis(300)),
        TurnEnd::TimedOut
    );
    sessions.close(&session_id);

    let received = scratch.received();
    assert!(received.contains(r#""model":"opus""#) && received.contains("set_model"));
    assert!(received.contains(r#""effortLevel":"high""#));
    assert!(matches!(
        sessions.run_turn(&session_id, "again", Duration::from_secs(1)),
        TurnEnd::Ended { code: None, .. }
    ));
    assert!(scratch.argv().contains("Bash(git commit *)"));
    assert!(scratch.argv().contains("--name Fix the parser · review"));
    assert!(scratch.argv().starts_with("slot=13 "));
    let codex = SessionLaunch {
        agent: AgentSettings {
            id: "codex".into(),
            ..settings
        },
        ..launch
    };
    assert_eq!(
        sessions.start(&task, &codex),
        Err("Unknown agent: codex".into())
    );
}

fn grok_turn(model: &str, effort: Option<&str>) -> TurnEnd {
    let scratch = Scratch::new();
    let app = scratch.grok_app();
    let sessions = ChatSessions(app.handle().clone());
    let launch = SessionLaunch {
        agent: AgentSettings {
            id: "grok".into(),
            model: model.into(),
            effort: effort.map(String::from),
            permission: UnattendedPolicy::default(),
        },
        grants: Vec::new(),
        read_only: false,
        output_schema: None,
        resume: None,
        env: Vec::new(),
        name: "Fix the parser".into(),
        task_tab: None,
    };
    let session_id = sessions.start(&worktree_task(&scratch), &launch).unwrap();
    assert_eq!(
        sessions.conversation(&session_id).is_some(),
        model == "large"
    );
    let end = sessions.run_turn(&session_id, "Go", Duration::from_secs(20));
    sessions.close(&session_id);
    end
}

#[test]
fn chat_sessions_run_acp_agents_with_an_effort_only_the_step_model_offers() {
    assert_eq!(
        grok_turn("large", Some("high")),
        TurnEnd::Completed {
            reply: Some("large high".into()),
            error: None
        }
    );
}

#[test]
fn chat_sessions_end_the_turn_of_a_step_whose_model_the_agent_does_not_offer() {
    let message = "The agent could not start with the model huge: The agent does not offer huge";
    assert_eq!(
        grok_turn("huge", None),
        TurnEnd::Ended {
            code: None,
            message: Some(message.into())
        }
    );
}

#[test]
fn chat_sessions_hold_result_steps_to_their_schema_and_resume_conversations() {
    let scratch = Scratch::new();
    let app = scratch.app();
    let sessions = ChatSessions(app.handle().clone());
    let launch = SessionLaunch {
        agent: AgentSettings {
            id: "claude".into(),
            model: "default".into(),
            effort: None,
            permission: UnattendedPolicy::default(),
        },
        grants: Vec::new(),
        read_only: true,
        output_schema: Some(json!({ "type": "object" })),
        resume: Some("c1".into()),
        env: Vec::new(),
        name: "Fix the parser".into(),
        task_tab: None,
    };
    let task = worktree_task(&scratch);
    let transcripts = scratch.0.join(".claude/projects/elsewhere");
    fs::create_dir_all(&transcripts).unwrap();
    fs::write(transcripts.join("c1.jsonl"), "").unwrap();

    let session_id = sessions.start(&task, &launch).unwrap();
    let end = sessions.run_turn(&session_id, "Give a verdict", Duration::from_secs(20));
    sessions.close(&session_id);

    assert_eq!(
        end,
        TurnEnd::Completed {
            reply: Some(r#"{"verdict":"pass"}"#.into()),
            error: None
        }
    );
    let argv = scratch.argv();
    assert!(argv.contains(r#"--json-schema {"type":"object"}"#));
    assert!(!argv.contains("--name"));
    assert!(argv.contains("NotebookEdit"));
    assert!(argv.contains("--resume c1"));
}

fn tab_of(app: &App<MockRuntime>, session_id: &str) -> Option<Value> {
    crate::commands::chat::chat_list(app.state())
        .into_iter()
        .map(|info| serde_json::to_value(info).unwrap())
        .find(|info| info["sessionId"] == session_id)
        .map(|info| info["tab"].clone())
}

#[test]
fn chat_sessions_keep_the_shared_conversation_in_a_task_tab() {
    let scratch = Scratch::new();
    let app = scratch.app();
    let sessions = ChatSessions(app.handle().clone());
    let launch = SessionLaunch {
        agent: AgentSettings {
            id: "claude".into(),
            model: "default".into(),
            effort: None,
            permission: UnattendedPolicy::default(),
        },
        grants: Vec::new(),
        read_only: false,
        output_schema: None,
        resume: None,
        env: Vec::new(),
        name: "Fix the parser".into(),
        task_tab: Some(AutomationItem {
            automation: "nightly".into(),
            run_id: "r1".into(),
            item: "i1".into(),
        }),
    };
    let scratch_task = ResolvedTask {
        id: String::new(),
        ..worktree_task(&scratch)
    };

    let shared = sessions.start(&worktree_task(&scratch), &launch).unwrap();
    let outside = sessions.start(&scratch_task, &launch).unwrap();

    assert_eq!(tab_of(&app, &shared), Some(json!("main")));
    assert_eq!(tab_of(&app, &outside), Some(Value::Null));
    sessions.close(&shared);
    sessions.close(&outside);
}

#[test]
fn chat_sessions_steer_only_turns_in_progress_of_agents_that_steer() {
    let agents = Agents::with_adapters(vec![
        Arc::new(Claude::new("claude-missing", None)),
        Arc::new(Codex::new("codex-missing", None, None)),
    ]);
    let app = mock_builder()
        .manage(agents)
        .manage(ChatRegistry::default())
        .build(mock_context(noop_assets()))
        .unwrap();
    let registry = app.state::<ChatRegistry>();
    insert_live_session(&registry, "t1", "codex", None);
    insert_live_session(&registry, "t1", "claude", None);
    let sessions = ChatSessions(app.handle().clone());

    assert!(!sessions.steer("codex", "t1:codex", "Use rebase"));
    set_turn(&registry, "t1", "codex", true);
    set_turn(&registry, "t1", "claude", true);
    assert!(sessions.steer("codex", "t1:codex", "Use rebase"));
    assert!(sessions.steer("claude", "t1:claude", "Use rebase"));
    assert!(!sessions.steer("unknown", "t1:claude", "Use rebase"));
    assert!(!sessions.steer("codex", "missing", "Use rebase"));
    sessions.interrupt("missing");
    sessions.interrupt("t1:claude");
}

#[test]
fn an_item_has_ended_once_its_run_log_records_it_completed() {
    use crate::commands::automations::store::events::{
        ItemStatus, RunEvent, RunSource, RunTrigger,
    };
    use crate::commands::automations::store::Claim;
    let scratch = Scratch::new();
    let app = scratch.app();
    let writer = RunStore::of(app.handle())
        .unwrap()
        .writer("nightly")
        .unwrap();
    let trigger = RunTrigger {
        source: RunSource::Manual,
        trigger_key: "manual:1".into(),
        scheduled_for: None,
        definition_hash: None,
        test: false,
        task_id: None,
    };
    let Claim::Created(run_id) = writer.claim(trigger).unwrap() else {
        panic!("expected a new run");
    };
    let status = |status| RunEvent::ItemStatus {
        item: "i1".into(),
        status,
        phase: None,
        stage: None,
        cause: None,
        counter: None,
    };
    let created = RunEvent::ItemCreated {
        item: "i1".into(),
        version: "1".into(),
        title: None,
        data: Default::default(),
    };
    writer.append(&run_id, &created).unwrap();
    writer.append(&run_id, &status(ItemStatus::Active)).unwrap();
    let item = AutomationItem {
        automation: "nightly".into(),
        run_id: run_id.clone(),
        item: "i1".into(),
    };
    let missing = AutomationItem {
        run_id: "missing".into(),
        ..item.clone()
    };

    assert!(!item_ended(app.handle(), &item));
    writer
        .append(&run_id, &status(ItemStatus::Completed))
        .unwrap();
    assert!(item_ended(app.handle(), &item));
    assert!(!item_ended(app.handle(), &missing));
}

#[test]
fn chat_sessions_leave_the_tab_of_an_item_the_run_log_has_not_ended() {
    let scratch = Scratch::new();
    let app = scratch.app();
    let sessions = ChatSessions(app.handle().clone());
    let launch = |item: &str| SessionLaunch {
        agent: AgentSettings {
            id: "claude".into(),
            model: "default".into(),
            effort: None,
            permission: UnattendedPolicy::default(),
        },
        grants: Vec::new(),
        read_only: false,
        output_schema: None,
        resume: None,
        env: Vec::new(),
        name: "Nightly check".into(),
        task_tab: Some(AutomationItem {
            automation: "nightly".into(),
            run_id: "r1".into(),
            item: item.into(),
        }),
    };
    let task = worktree_task(&scratch);

    let in_main = sessions.start(&task, &launch("i1")).unwrap();
    let left = sessions.start(&task, &launch("i2")).unwrap();
    let left_tab = tab_of(&app, &left);
    sessions.close(&left);
    let next = sessions.start(&task, &launch("i3")).unwrap();

    assert_eq!(tab_of(&app, &in_main), Some(json!("main")));
    assert_ne!(tab_of(&app, &next), left_tab);
    sessions.close(&in_main);
    sessions.close(&next);
}
