use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::{App, Manager};

use super::*;
use crate::actions::{automation_run, AutomationEngine, StartedRun};
use crate::agent_catalog::{fixtures::missing_agents, AgentCatalog};
use crate::operator::pass_limits;
use crate::scheduler::{Executor, RunRequest};
use crate::store::events::{RunStatus, SkipReason};

const TARGET: &str = "target: { workspace: Acme, repos: [api] }\nagent: { id: claude }\n";
const PARALLEL: &str = r#"variables:
  parallel: { type: integer, default: 1, max: 4 }
  label: { type: string, default: bug, options: [bug, "true"] }
  draft: { type: boolean, default: true }
concurrency: { max_runs: "{vars.parallel}" }
pools: { active: "{vars.parallel}", open_prs: "{vars.parallel}", heavy: "{vars.parallel}", light: 3 }
"#;

struct Idle;

impl Executor for Idle {
    fn execute(&self, _: RunRequest, _: Option<Value>) {}
}

struct Harness {
    dir: PathBuf,
    app: App<MockRuntime>,
}

impl Harness {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wtm-variables-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("definitions/demo")).unwrap();
        let preferences = json!({
            "automationsDir": dir.join("definitions"),
            "workspaces": [{
                "id": "w1",
                "name": "Acme",
                "repos": [{ "id": "r1", "name": "api" }]
            }]
        });
        fs::write(dir.join("store.json"), preferences.to_string()).unwrap();
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = dir.to_string_lossy().into_owned();
        let app = mock_builder()
            .manage(AgentCatalog::new(missing_agents))
            .manage(AutomationEngine(Arc::new(Idle)))
            .build(context)
            .unwrap();
        let harness = Self { dir, app };
        harness.define(PARALLEL);
        harness
    }

    fn file(&self) -> PathBuf {
        self.dir.join("definitions/demo/AUTOMATION.md")
    }

    fn define(&self, frontmatter: &str) {
        let text = format!("---\nschema: 1\nname: demo\n{TARGET}{frontmatter}---\nDo the work.\n");
        fs::write(self.file(), text).unwrap();
    }

    fn definition(&self) -> AutomationDefinition {
        valid_definition(self.app.handle(), "demo").unwrap()
    }

    fn state(&self) -> AutomationState {
        RunStore::new(&self.dir).state("demo").unwrap()
    }

    fn list(&self) -> Result<Vec<VariableView>, String> {
        let app = self.app.handle().clone();
        tauri::async_runtime::block_on(automation_variables(app, "demo".into()))
    }

    fn set(&self, by: Actor, name: &str, value: Option<&str>) -> Result<Value, String> {
        let views = tauri::async_runtime::block_on(automation_set_variable(
            self.app.handle().clone(),
            "demo".into(),
            by,
            name.into(),
            value.map(String::from),
        ))?;
        let view = views.into_iter().find(|view| view.name == name);
        Ok(view.unwrap().value)
    }

    fn run(&self) -> StartedRun {
        tauri::async_runtime::block_on(automation_run(
            self.app.handle().clone(),
            self.app.state::<AutomationEngine>(),
            "demo".into(),
            false,
            None,
            None,
        ))
        .unwrap()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_set_value_keeps_who_set_it_and_leaves_the_file_alone() {
    let harness = Harness::new();
    let written = fs::read_to_string(harness.file()).unwrap();

    assert_eq!(harness.set(Actor::Cli, "parallel", Some("3")), Ok(json!(3)));

    let views = harness.list().unwrap();
    let parallel = views.iter().find(|view| view.name == "parallel").unwrap();
    let changed = parallel.changed.as_ref().unwrap();
    assert_eq!((&changed.value, changed.by), (&json!(3), Actor::Cli));
    assert!(!changed.at.is_empty());
    assert_eq!(parallel.variable.default, json!(1));
    assert_eq!(parallel.limits.len(), 4);
    assert_eq!(fs::read_to_string(harness.file()).unwrap(), written);

    assert_eq!(harness.set(Actor::User, "parallel", None), Ok(json!(1)));
    assert!(harness.state().variables.is_empty());
}

#[test]
fn values_are_read_in_the_type_of_the_variable() {
    let harness = Harness::new();
    assert_eq!(
        harness.set(Actor::User, "label", Some("true")),
        Ok(json!("true"))
    );
    assert_eq!(
        harness.set(Actor::User, "draft", Some("false")),
        Ok(json!(false))
    );
}

#[test]
fn a_value_the_variable_does_not_take_is_refused() {
    let harness = Harness::new();
    let long = "x".repeat(2_001);
    for (name, value, problem) in [
        ("parallel", "0", "parallel must be at least 1"),
        ("parallel", "5", "parallel must be at most 4"),
        (
            "parallel",
            "many",
            "parallel must be an integer of at least 0",
        ),
        ("label", "chore", "label must be one of bug, true"),
        ("label", &long, "label must be at most 2000 characters"),
        ("draft", "yes", "draft must be true or false"),
        ("absent", "1", "demo has no variable absent"),
    ] {
        assert_eq!(
            harness.set(Actor::User, name, Some(value)),
            Err(problem.into())
        );
    }
    assert!(harness.set(Actor::Auto, "parallel", Some("2")).is_err());
    assert!(harness.state().variables.is_empty());
}

#[test]
fn an_invalid_definition_lists_no_variables() {
    let harness = Harness::new();
    harness.define("variables: 3\n");
    assert_eq!(
        harness.list(),
        Err("demo has definition errors; fix them first".into())
    );
}

#[test]
fn every_limit_takes_the_value_in_force() {
    let harness = Harness::new();
    harness.set(Actor::User, "parallel", Some("4")).unwrap();
    let (definition, state) = (harness.definition(), harness.state());
    let changed = state.changed_variables();

    assert_eq!(definition.max_runs(&changed), 4);
    let limits = pass_limits(&definition, &state, false);
    assert_eq!((limits.max_active, limits.max_open_prs), (4, 4));
    let leases = definition.lease_limits(&changed);
    assert_eq!((leases["heavy"], leases["light"]), (4, 3));
}

#[test]
fn a_value_the_edited_definition_no_longer_takes_gives_way_to_the_default() {
    let harness = Harness::new();
    harness.set(Actor::User, "parallel", Some("4")).unwrap();
    harness.define("variables:\n  parallel: { type: integer, default: 2, max: 3 }\n");

    let view = harness.list().unwrap().remove(0);

    assert_eq!(view.value, json!(2));
    assert_eq!(view.changed.unwrap().value, json!(4));
}

#[test]
fn raising_the_limit_lets_new_runs_start_and_lowering_it_stops_none() {
    let harness = Harness::new();
    let first = harness.run();
    assert_eq!(harness.run().skip_reason, Some(SkipReason::AlreadyRunning));

    harness.set(Actor::User, "parallel", Some("2")).unwrap();
    let second = harness.run();
    assert_eq!(second.status, RunStatus::Starting);

    harness.set(Actor::User, "parallel", Some("1")).unwrap();
    assert_eq!(harness.run().skip_reason, Some(SkipReason::AlreadyRunning));
    let store = RunStore::new(&harness.dir);
    for run in [&first, &second] {
        let status = store.run("demo", &run.run_id).unwrap().status;
        assert_eq!(status, RunStatus::Starting);
    }
}

#[test]
fn a_run_keeps_the_values_set_when_it_was_claimed() {
    let harness = Harness::new();
    let before = harness.run();
    harness.set(Actor::User, "parallel", Some("2")).unwrap();
    let after = harness.run();
    harness.set(Actor::User, "parallel", Some("3")).unwrap();

    let store = RunStore::new(&harness.dir);
    let values = |run: &StartedRun| store.run("demo", &run.run_id).unwrap().variables;
    assert!(values(&before).is_empty());
    assert_eq!(values(&after)["parallel"], json!(2));
}
