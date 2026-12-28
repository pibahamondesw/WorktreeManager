use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};
use tauri::async_runtime::block_on;
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};

use super::*;
use crate::commands::agents::{claude::Claude, Agents};
use crate::commands::automations::store::events::{RunSource, RunTrigger};
use crate::commands::automations::store::Claim;
use crate::commands::token_usage::{token_usage_task, UsageTask};

const WORKTREE: &str = "/worktrees/feature";

struct Fixture {
    home: PathBuf,
    app: tauri::App<MockRuntime>,
    store: RunStore,
}

impl Fixture {
    fn new() -> Self {
        let home =
            std::env::temp_dir().join(format!("wtm-automation-usage-{}", uuid::Uuid::new_v4()));
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = home.join("app").to_string_lossy().into_owned();
        let claude = Claude::new("/missing-test-agent", Some(home.clone()));
        let app = mock_builder()
            .manage(Agents::with_adapters(vec![Arc::new(claude)]))
            .build(context)
            .unwrap();
        let store = RunStore::of(app.handle()).unwrap();
        Self { home, app, store }
    }

    fn logs(&self) -> PathBuf {
        self.home.join(".claude/projects/-worktrees-feature")
    }

    fn log(&self, conversation: &str, lines: &[Value]) {
        fs::create_dir_all(self.logs()).unwrap();
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        fs::write(self.logs().join(format!("{conversation}.jsonl")), text).unwrap();
    }

    fn requests(&self, run_id: &str) -> Result<u64, String> {
        let app = self.app.handle().clone();
        block_on(token_usage_run(app, "babysitter".into(), run_id.into()))
            .map(|usage| usage.totals.requests)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

fn reply(id: &str, timestamp: &str) -> Value {
    json!({
        "type": "assistant", "timestamp": timestamp, "cwd": WORKTREE,
        "message": { "id": id, "model": "claude-opus-5-6", "usage": {
            "input_tokens": 10, "output_tokens": 1,
        } },
    })
}

/// The UTC timestamp of `millis`, as agents log it.
fn utc_timestamp(millis: u64) -> String {
    jiff::Timestamp::from_second((millis / 1000) as i64)
        .unwrap()
        .to_string()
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

fn finished_run(fixture: &Fixture) -> String {
    let run_id = claimed_run(&fixture.store);
    let writer = fixture.store.writer("babysitter").unwrap();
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
    let run = fixture.store.run("babysitter", &run_id).unwrap();
    let now = utc_timestamp(run.claimed_at_ms.unwrap());
    fixture.log("pruned", &[reply("m0", &now)]);
    let task = UsageTask {
        id: "t1".into(),
        issue: None,
        folders: vec![WORKTREE.into()],
        created_at: "2020-01-01T00:00:00.000Z".into(),
    };
    block_on(token_usage_task(fixture.app.handle().clone(), task)).unwrap();
    fs::remove_dir_all(fixture.logs()).unwrap();
    fixture.log(
        "c1",
        &[
            reply("before", "2020-01-01T00:00:00Z"),
            reply("during", &now),
        ],
    );
    fixture.log("unrelated", &[reply("m9", &now)]);
    run_id
}

#[test]
fn a_run_counts_its_conversations_only_while_it_ran() {
    let fixture = Fixture::new();
    let run_id = finished_run(&fixture);
    assert_eq!(fixture.requests(&run_id), Ok(2));

    let writer = fixture.store.writer("babysitter").unwrap();
    writer.append(&run_id, &RunEvent::Canceled).unwrap();
    fixture.log("c1", &[reply("after", "2100-01-01T00:00:00Z")]);
    assert_eq!(fixture.requests(&run_id), Ok(1));
}

#[test]
fn a_run_without_conversations_used_nothing() {
    let fixture = Fixture::new();
    fixture.log("c1", &[reply("m1", "2026-12-02T00:00:00Z")]);
    let run_id = claimed_run(&fixture.store);
    assert_eq!(fixture.requests(&run_id), Ok(0));
}

#[test]
fn the_usage_of_a_missing_run_is_an_error() {
    assert!(Fixture::new().requests("missing").is_err());
}
