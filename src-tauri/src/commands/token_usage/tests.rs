use std::fs;
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::{json, Value};
use tauri::test::{mock_builder, mock_context, noop_assets};

use super::*;
use crate::commands::agents::{
    claude::Claude, codex::Codex, grok::Grok, opencode::OpenCode, replay::Replay,
};
use crate::commands::automations::store::events::{RunEvent, RunSource, RunTrigger};
use crate::commands::automations::store::Claim;

const WORKTREE: &str = "/worktrees/feature";
const CLAUDE_LOGS: &str = ".claude/projects/-worktrees-feature";

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wtm-token-usage-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn agents(&self) -> Agents {
        Agents::with_adapters(vec![
            Arc::new(Claude::new("/missing-test-agent", Some(self.0.clone()))),
            Arc::new(Codex::new(
                "/missing-test-agent",
                None,
                Some(self.0.join(".codex")),
            )),
            Arc::new(OpenCode::new(
                "/missing-test-agent",
                Some(self.0.join("opencode")),
            )),
            Arc::new(Grok::new("/missing-test-agent", Some(self.0.join(".grok")))),
            Arc::new(Replay::from_env()),
        ])
    }

    fn history(&self) -> UsageHistory {
        UsageHistory {
            agents: self.agents(),
            app_data: self.0.join("app"),
        }
    }

    fn write(&self, path: &str, lines: &[Value]) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        fs::write(path, text).unwrap();
    }

    fn claude(&self, conversation: &str, lines: &[Value]) {
        self.write(&format!("{CLAUDE_LOGS}/{conversation}.jsonl"), lines);
    }
}

impl Home {
    fn opencode(&self, sessions: &[(&str, Option<&str>)], messages: &[(&str, Value)]) {
        fs::create_dir_all(self.0.join("opencode")).unwrap();
        let database = Connection::open(self.0.join("opencode/opencode.db")).unwrap();
        database
            .execute_batch(
                "CREATE TABLE session (id TEXT, parent_id TEXT, directory TEXT);
                 CREATE TABLE message (session_id TEXT, data TEXT);",
            )
            .unwrap();
        for (id, parent) in sessions {
            database
                .execute(
                    "INSERT INTO session VALUES (?1, ?2, ?3)",
                    (id, parent, WORKTREE),
                )
                .unwrap();
        }
        for (session, data) in messages {
            database
                .execute(
                    "INSERT INTO message VALUES (?1, ?2)",
                    (session, data.to_string()),
                )
                .unwrap();
        }
    }

    fn grok(&self, session: &str, turns: &[Value]) {
        let dir = format!(".grok/agent-host/sessions/{session}");
        self.write(
            &format!("{dir}/meta.json"),
            &[json!({ "workspacePaths": [WORKTREE] })],
        );
        self.write(&format!("{dir}/usage.json"), &[json!({ "turns": turns })]);
    }

    fn logged_in(&self, conversation: &str) -> Vec<UsageRecord> {
        let scope = UsageScope::Conversations(vec![conversation.into()]);
        merge(self.history().logged(&scope).0)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn reply(id: &str, timestamp: &str, output: u64) -> Value {
    json!({
        "type": "assistant", "timestamp": timestamp, "cwd": WORKTREE,
        "message": { "id": id, "model": "claude-opus-5-6", "usage": {
            "input_tokens": 10, "output_tokens": output, "speed": "standard",
            "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 300,
            "cache_creation": { "ephemeral_1h_input_tokens": 200, "ephemeral_5m_input_tokens": 100 },
        } },
    })
}

fn codex_meta(id: &str, session: &str) -> Value {
    json!({ "type": "session_meta", "payload": { "id": id, "session_id": session, "cwd": WORKTREE } })
}

fn codex_model(model: &str) -> Value {
    json!({ "type": "turn_context", "payload": { "model": model } })
}

fn codex_tokens(total: u64) -> Value {
    json!({ "type": "event_msg", "timestamp": "2026-12-02T00:00:00Z", "payload": {
        "type": "token_count", "info": {
            "total_token_usage": { "total_tokens": total },
            "last_token_usage": {
                "input_tokens": 100, "cached_input_tokens": 60,
                "cache_write_input_tokens": 10, "output_tokens": 5,
            },
        },
    } })
}

fn task(id: &str) -> UsageTask {
    UsageTask {
        id: id.into(),
        issue: Some("WOR-1".into()),
        folders: vec![WORKTREE.into()],
        created_at: "2026-12-01T00:00:00.000Z".into(),
    }
}

#[test]
fn a_claude_request_counts_once_across_its_lines_and_forks() {
    let home = Home::new();
    home.claude(
        "c1",
        &[
            json!({ "type": "user", "message": { "content": "the \"usage\" word" } }),
            reply("m1", "2026-12-02T00:00:00Z", 1),
            reply("m1", "2026-12-02T00:00:00Z", 50),
        ],
    );
    home.claude("fork", &[reply("m1", "2026-12-02T00:00:00Z", 50)]);

    let usage = home.history().task(task("t1")).unwrap();

    assert_eq!(usage.totals.requests, 1);
    assert_eq!(usage.totals.input, 10);
    assert_eq!(usage.totals.cache_read, 1000);
    assert_eq!(usage.totals.cache_write, 300);
    assert_eq!(usage.totals.output, 50);
    let expected = (10.0 * 4.0 + 1000.0 * 0.2 + 100.0 * 5.0 + 200.0 * 8.0 + 50.0 * 20.0) / 1e6;
    assert!((usage.totals.cost - expected).abs() < 1e-12);
}

#[test]
fn claude_subagents_count_and_synthetic_replies_do_not() {
    let home = Home::new();
    let mut synthetic = reply("m2", "2026-12-02T00:00:00Z", 0);
    synthetic["message"]["model"] = json!("<synthetic>");
    home.claude("c1", &[reply("m1", "2026-12-02T00:00:00Z", 1), synthetic]);
    home.write(
        &format!("{CLAUDE_LOGS}/c1/subagents/nested/agent-a.jsonl"),
        &[reply("m3", "2026-12-02T00:00:00Z", 1)],
    );
    home.write(
        &format!("{CLAUDE_LOGS}/c1/subagents/agent-a.meta.json"),
        &[json!({})],
    );
    assert_eq!(home.history().task(task("t1")).unwrap().totals.requests, 2);
}

#[test]
fn codex_counts_each_request_once_with_the_model_of_its_turn() {
    let home = Home::new();
    home.write(
        ".codex/sessions/2026/12/02/a.jsonl",
        &[
            codex_meta("th1", "th1"),
            codex_model("gpt-6.2-sol"),
            codex_tokens(105),
            codex_tokens(105),
            codex_model("codex-auto-review"),
            codex_tokens(210),
            json!({ "type": "event_msg", "payload": { "type": "agent_message" } }),
            json!({ "type": "event_msg", "payload": { "type": "token_count", "info": null } }),
            json!({ "type": "event_msg", "payload": { "type": "agent_message", "phase": "token_count" } }),
        ],
    );
    home.write(".codex/sessions/notes.txt", &[json!({})]);
    home.write(".codex/archived_sessions/empty.jsonl", &[]);

    let usage = home.history().task(task("t1")).unwrap();

    assert_eq!(usage.totals.requests, 2);
    assert_eq!(usage.totals.input, 60);
    assert_eq!(usage.totals.cache_read, 120);
    assert_eq!(usage.totals.cache_write, 20);
    let models: Vec<_> = usage
        .models
        .iter()
        .map(|model| (model.model.as_str(), model.priced))
        .collect();
    assert_eq!(
        models,
        [("gpt-6.2-sol", true), ("codex-auto-review", false)]
    );
}

#[test]
fn usage_before_the_task_belongs_to_an_earlier_one() {
    let home = Home::new();
    home.claude(
        "c1",
        &[
            reply("old", "2026-11-30T23:59:59Z", 1),
            reply("new", "2026-12-01T00:00:01Z", 1),
        ],
    );
    let usage = home.history().task(task("t1")).unwrap();
    assert_eq!(usage.totals.requests, 1);
    assert_eq!(usage.first_at, usage.last_at);
}

#[test]
fn usage_outlives_the_logs_it_was_read_from() {
    let home = Home::new();
    home.claude("c1", &[reply("m1", "2026-12-02T00:00:00Z", 1)]);
    let recorded = home.history().task(task("t1")).unwrap();
    fs::remove_dir_all(home.0.join(".claude")).unwrap();
    assert_eq!(home.history().task(task("t1")).unwrap(), recorded);
}

#[test]
fn an_issue_adds_its_current_and_deleted_tasks() {
    let home = Home::new();
    let history = home.history();
    assert_eq!(history.issue("WOR-1", vec![]).unwrap().totals.requests, 0);

    home.claude("c1", &[reply("m1", "2026-12-02T00:00:00Z", 1)]);
    history.task(task("deleted")).unwrap();
    let other = UsageTask {
        issue: Some("WOR-2".into()),
        ..task("other")
    };
    history.task(other).unwrap();
    fs::remove_dir_all(home.0.join(".claude")).unwrap();
    home.claude("c2", &[reply("m2", "2026-12-03T00:00:00Z", 1)]);

    let usage = history.issue("WOR-1", vec![task("current")]).unwrap();
    assert_eq!(usage.totals.requests, 2);
}

#[test]
fn an_unreadable_record_is_reported_and_kept() {
    let home = Home::new();
    home.write("app/token-usage/t1.json", &[json!("damaged")]);
    let path = home.0.join("app/token-usage/t1.json");
    let before = fs::read(&path).unwrap();
    assert!(home.history().task(task("t1")).is_err());
    assert_eq!(fs::read(&path).unwrap(), before);

    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(home.history().task(task("t1")).is_err());
}

#[test]
fn a_record_directory_that_cannot_be_listed_is_reported() {
    let home = Home::new();
    home.write("app/token-usage", &[]);
    assert!(home.history().issue("WOR-1", vec![]).is_err());
}

#[test]
fn task_ids_never_leave_the_record_directory() {
    let home = Home::new();
    for id in ["", "../t1"] {
        assert!(home.history().task(task(id)).is_err(), "{id}");
    }
}

fn claimed_run(store: &RunStore) -> String {
    let writer = store.writer("babysitter").unwrap();
    let Claim::Created(run_id) = writer
        .claim(RunTrigger {
            source: RunSource::Manual,
            trigger_key: "manual".into(),
            scheduled_for: None,
            definition_hash: None,
            test: false,
            task_id: None,
        })
        .unwrap()
    else {
        panic!("expected a new run")
    };
    run_id
}

fn finished_run(home: &Home, store: &RunStore) -> String {
    let run_id = claimed_run(store);
    let writer = store.writer("babysitter").unwrap();
    writer
        .append(
            &run_id,
            &RunEvent::TaskResolved {
                task_id: "t1".into(),
                created: false,
                item: None,
            },
        )
        .unwrap();
    for (attempt, conversation) in [(1, "c1"), (2, "pruned")] {
        writer
            .append(
                &run_id,
                &RunEvent::SessionStarted {
                    item: "i1".into(),
                    step: "fix".into(),
                    attempt,
                    session_id: "s1".into(),
                    conversation_id: Some(conversation.into()),
                },
            )
            .unwrap();
    }
    let now = utc_timestamp(
        store
            .run("babysitter", &run_id)
            .unwrap()
            .claimed_at_ms
            .unwrap(),
    );
    home.claude("pruned", &[reply("m0", &now, 1)]);
    home.history().task(task("t1")).unwrap();
    fs::remove_dir_all(home.0.join(".claude")).unwrap();
    home.claude(
        "c1",
        &[
            reply("before", "2020-01-01T00:00:00Z", 1),
            reply("during", &now, 1),
        ],
    );
    home.claude("unrelated", &[reply("m9", &now, 1)]);
    run_id
}

/// The UTC timestamp of `millis`, as agents log it.
fn utc_timestamp(millis: u64) -> String {
    let seconds = (millis / 1000) as i64;
    let days = seconds.div_euclid(86_400);
    let date = (0..)
        .flat_map(|year| {
            (1..=12).flat_map(move |month| (1..=31).map(move |day| (year, month, day)))
        })
        .map(|(year, month, day)| format!("{:04}-{month:02}-{day:02}", 2026 + year))
        .find(|date| unix_seconds(&format!("{date}T00:00:00Z")) == Some(days * 86_400))
        .unwrap();
    let time = seconds.rem_euclid(86_400);
    format!(
        "{date}T{:02}:{:02}:{:02}Z",
        time / 3600,
        time / 60 % 60,
        time % 60
    )
}

#[test]
fn a_run_counts_its_conversations_only_while_it_ran() {
    let home = Home::new();
    let store = RunStore::new(&home.0.join("app"));
    let run_id = finished_run(&home, &store);
    let requests = || {
        let usage = home.history().run(&store, "babysitter", &run_id);
        usage.unwrap().totals.requests
    };
    assert_eq!(requests(), 2);

    let writer = store.writer("babysitter").unwrap();
    let now = utc_timestamp(CREATED_MS * 2);
    writer.append(&run_id, &RunEvent::Canceled).unwrap();
    home.claude("c1", &[reply("after", &now, 1)]);
    assert_eq!(requests(), 1);
}

#[test]
fn a_codex_subagent_counts_with_its_session() {
    let home = Home::new();
    home.write(
        ".codex/sessions/a.jsonl",
        &[
            codex_meta("child", "parent"),
            codex_model("gpt-6.2-sol"),
            codex_tokens(105),
        ],
    );
    let logged = |id: &str| home.logged_in(id).len();
    assert_eq!((logged("parent"), logged("child"), logged("x")), (1, 1, 0));
}

#[test]
fn commands_read_the_agents_and_data_of_the_app() {
    let home = Home::new();
    let app = mock_builder()
        .manage(home.agents())
        .build(mock_context(noop_assets()))
        .unwrap();
    let handle = app.handle().clone();
    let block_on = tauri::async_runtime::block_on::<
        std::pin::Pin<Box<dyn std::future::Future<Output = Result<TokenUsage, String>>>>,
    >;
    let none = UsageTask {
        id: "../invalid".into(),
        ..task("")
    };
    assert!(block_on(Box::pin(token_usage_task(handle.clone(), none))).is_err());
    let issue = format!("NONE-{}", uuid::Uuid::new_v4());
    let usage = block_on(Box::pin(token_usage_issue(handle.clone(), issue, vec![]))).unwrap();
    assert_eq!(usage.totals, UsageTotals::default());
    let missing = token_usage_run(handle, "babysitter".into(), "missing".into());
    assert!(block_on(Box::pin(missing)).is_err());
}

const CREATED_MS: u64 = 1_796_169_600_000;

fn opencode_reply(created_ms: u64, provider: &str, model: &str, cost: f64) -> Value {
    json!({
        "role": "assistant", "providerID": provider, "modelID": model, "cost": cost,
        "time": { "created": created_ms },
        "tokens": { "input": 100, "output": 5, "reasoning": 2, "cache": { "read": 60, "write": 10 } },
    })
}

#[test]
fn opencode_counts_each_reply_once_across_its_forks() {
    let home = Home::new();
    let reply = opencode_reply(CREATED_MS, "openai", "gpt-6.2-sol", 0.25);
    let mut streaming = opencode_reply(CREATED_MS + 1, "openai", "gpt-6.2-sol", 0.0);
    streaming["tokens"] = json!({ "input": 0, "output": 0 });
    home.opencode(
        &[("s1", None), ("fork", None)],
        &[
            ("s1", json!({ "role": "user" })),
            ("s1", reply.clone()),
            ("fork", reply),
            ("s1", streaming),
        ],
    );

    let totals = home.history().task(task("t1")).unwrap().totals;

    assert_eq!(totals.requests, 1);
    assert_eq!((totals.input, totals.output), (100, 7));
    assert_eq!((totals.cache_read, totals.cache_write), (60, 10));
    assert_eq!(totals.cost, 0.25);
}

#[test]
fn an_opencode_reply_logged_as_costing_nothing_is_estimated_unless_it_is_free() {
    let home = Home::new();
    home.opencode(
        &[("s1", None)],
        &[
            (
                "s1",
                opencode_reply(CREATED_MS, "openai", "gpt-6.2-sol", 0.0),
            ),
            (
                "s1",
                opencode_reply(CREATED_MS, "opencode", "example-free", 0.0),
            ),
            (
                "s1",
                opencode_reply(CREATED_MS, "opencode", "unlisted", 0.0),
            ),
        ],
    );
    let usage = home.history().task(task("t1")).unwrap();
    let model = |name: &str| {
        let found = usage.models.iter().find(|model| model.model == name);
        let model = found.unwrap();
        (model.priced, model.totals.cost > 0.0)
    };
    assert_eq!(model("gpt-6.2-sol"), (true, true));
    assert_eq!(model("example-free"), (true, false));
    assert_eq!(model("unlisted"), (false, false));
}

#[test]
fn an_opencode_subagent_counts_with_its_session() {
    let home = Home::new();
    home.opencode(
        &[("parent", None), ("child", Some("parent"))],
        &[("child", opencode_reply(CREATED_MS, "openai", "m", 0.0))],
    );
    assert_eq!(
        home.logged_in("parent")[0].conversations,
        ["parent".to_string()].into()
    );
    assert_eq!(home.logged_in("child").len(), 1);
    assert!(home.logged_in("x").is_empty());
}

#[test]
fn an_unreadable_opencode_database_is_reported() {
    let home = Home::new();
    home.write("opencode/opencode.db", &[json!("damaged")]);
    let error = home.history().task(task("t1")).unwrap_err();
    assert!(error.contains("opencode.db"), "{error}");
}

fn grok_turn(id: &str, model: &str, usage: Value) -> Value {
    json!({
        "turnId": id, "endedAt": "2026-12-02T00:00:00.5+00:00", "inputTokens": 100,
        "modelUsage": { model: usage },
    })
}

#[test]
fn grok_counts_each_turn_once_across_its_forks() {
    let home = Home::new();
    let tokens = json!({
        "inputTokens": 100, "cachedReadTokens": 60, "cacheCreationTokens": 10,
        "outputTokens": 5, "modelCalls": 3,
    });
    let turn = grok_turn("t1", "grok-4.7", tokens);
    let empty = json!({ "turnId": "t2", "endedAt": "2026-12-02T00:00:00Z", "inputTokens": 0 });
    home.grok(
        "s1",
        &[turn.clone(), empty, json!({ "turnId": "unfinished" })],
    );
    home.grok("fork", &[turn]);
    fs::create_dir_all(home.0.join(".grok/agent-host/sessions/new")).unwrap();

    let usage = home.history().task(task("t1")).unwrap();

    assert_eq!(usage.totals.requests, 3);
    assert_eq!((usage.totals.input, usage.totals.output), (30, 5));
    assert_eq!(
        (usage.totals.cache_read, usage.totals.cache_write),
        (60, 10)
    );
    assert!(usage.models[0].priced);
    assert_eq!(home.logged_in("s1").len(), 1);
    assert!(home.logged_in("new").is_empty());
}

#[test]
fn grok_costs_count_only_when_complete() {
    let home = Home::new();
    let usage = json!({ "inputTokens": 100, "costUsdTicks": 5_000_000_000_u64 });
    let mut partial = usage.clone();
    partial["costIsPartial"] = json!(true);
    home.grok(
        "s1",
        &[
            grok_turn("t1", "unlisted", usage),
            grok_turn("t2", "unlisted", partial),
        ],
    );
    let costs: Vec<_> = home.logged_in("s1").iter().map(pricing_total).collect();
    assert_eq!(costs, [Some(0.5), None]);
    assert!(!home.history().task(task("t1")).unwrap().models[0].priced);
}

fn pricing_total(record: &UsageRecord) -> Option<f64> {
    pricing::cost(record).map(|cost| cost.total)
}

#[test]
fn unreadable_grok_files_are_reported() {
    for file in ["meta.json", "usage.json"] {
        let home = Home::new();
        home.grok("s1", &[]);
        let path = home.0.join(".grok/agent-host/sessions/s1").join(file);
        fs::write(&path, "damaged").unwrap();
        assert!(home.history().task(task("t1")).is_err(), "{file}");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(home.history().task(task("t1")).is_err(), "{file}");
    }
}

#[test]
fn compressed_codex_logs_count_and_damaged_ones_are_reported() {
    let home = Home::new();
    let log: String = [
        codex_meta("th1", "th1"),
        codex_model("gpt-6.2-sol"),
        codex_tokens(105),
    ]
    .iter()
    .map(|line| format!("{line}\n"))
    .collect();
    home.write(".codex/sessions/a.jsonl.zst", &[]);
    let path = home.0.join(".codex/sessions/a.jsonl.zst");
    fs::write(&path, zstd::encode_all(log.as_bytes(), 0).unwrap()).unwrap();
    assert_eq!(home.history().task(task("t1")).unwrap().totals.requests, 1);

    fs::write(&path, "damaged").unwrap();
    let error = home.history().task(task("t1")).unwrap_err();
    assert!(error.contains("a.jsonl.zst"), "{error}");
}

#[test]
fn an_agent_that_cannot_be_read_does_not_lose_the_usage_of_the_others() {
    let home = Home::new();
    home.claude("c1", &[reply("m1", "2026-12-02T00:00:00Z", 1)]);
    home.write("opencode/opencode.db", &[json!("damaged")]);
    let damaged = home.history().issue("WOR-1", vec![task("t1"), task("t2")]);
    assert!(damaged.is_err());

    fs::remove_dir_all(home.0.join(".claude")).unwrap();
    fs::remove_file(home.0.join("opencode/opencode.db")).unwrap();
    for id in ["t1", "t2"] {
        let usage = home.history().task(task(id)).unwrap();
        assert_eq!(usage.totals.requests, 1, "{id}");
    }
}

#[test]
fn a_forked_request_belongs_to_both_conversations() {
    let home = Home::new();
    let request = reply("m1", "2026-12-02T00:00:00Z", 1);
    home.claude("source", std::slice::from_ref(&request));
    home.claude("fork", &[request]);
    home.history().task(task("t1")).unwrap();
    let recorded = home.history().ledgers().task("t1").unwrap().records;
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].conversations,
        ["fork".to_string(), "source".to_string()].into()
    );
}

#[test]
fn grok_turns_left_in_a_temporary_file_count() {
    let home = Home::new();
    let turn = grok_turn(
        "t1",
        "grok-4.7",
        json!({ "inputTokens": 1, "modelCalls": 1 }),
    );
    home.grok("s1", &[]);
    let dir = home.0.join(".grok/agent-host/sessions/s1");
    fs::write(
        dir.join("usage.json.1.2.tmp"),
        json!({ "turns": [turn] }).to_string(),
    )
    .unwrap();
    fs::write(dir.join("usage.json.1.3.tmp"), "").unwrap();
    assert_eq!(home.logged_in("s1").len(), 1);
}

#[test]
fn a_request_logged_while_it_streamed_keeps_its_final_count() {
    let home = Home::new();
    for output in [1, 50] {
        home.claude("c1", &[reply("m1", "2026-12-02T00:00:00Z", output)]);
        let totals = home.history().task(task("t1")).unwrap().totals;
        assert_eq!((totals.requests, totals.output), (1, output));
    }
}

#[test]
fn other_files_beside_the_records_are_ignored() {
    let home = Home::new();
    home.write("app/token-usage/notes.txt", &[json!("damaged")]);
    let usage = home.history().issue("WOR-1", vec![]).unwrap();
    assert_eq!(usage.totals.requests, 0);
}

#[test]
fn a_run_without_conversations_used_nothing() {
    let home = Home::new();
    home.claude("c1", &[reply("m1", "2026-12-02T00:00:00Z", 1)]);
    let store = RunStore::new(&home.0.join("app"));
    let run_id = claimed_run(&store);
    let usage = home.history().run(&store, "babysitter", &run_id).unwrap();
    assert_eq!(usage.totals.requests, 0);
}

#[test]
fn folders_are_also_searched_with_their_symlinks_resolved() {
    let home = Home::new();
    let folder = home.0.join("folder");
    fs::create_dir(&folder).unwrap();
    let resolved = fs::canonicalize(&folder).unwrap();
    let unresolved = home.0.join("folder/../folder");
    let folders = with_canonical(vec![unresolved.to_str().unwrap().into()]);
    assert_eq!(
        folders,
        [unresolved.to_str().unwrap(), resolved.to_str().unwrap()]
    );
}
