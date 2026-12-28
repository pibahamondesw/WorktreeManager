use super::waits::settles;
use super::*;
use crate::store::{Actor, Override};

const LABEL: &str = "variables:\n  label: { type: string, default: bug }\n";

fn set_label(harness: &Harness, value: &str) {
    let mut state = harness.automation();
    let set = Override::now(json!(value), Actor::User);
    state.variables.insert("label".into(), set);
    harness.save(state);
}

#[test]
fn prompts_and_commands_get_the_values_of_the_run() {
    let worktree = Scratch::new();
    let steps = r#"steps:
  - id: check
    command: [/bin/sh, -c, 'printf "%s" "$1" > out.txt', sh, "{vars.label}"]
  - id: work
    agent: { prompt: "Fix {vars.label} issues; leave {item.id}." }
"#;
    let tasks = FakeTasks {
        worktree: Some(worktree.0.clone()),
        ..FakeTasks::default()
    };
    let harness = Harness::new(
        &format!("{TARGET}{LABEL}{steps}"),
        tasks,
        FakeSessions::default(),
    );
    set_label(&harness, "{steps.check.result} chore");

    harness.run();

    let written = fs::read_to_string(worktree.0.join("out.txt")).unwrap();
    assert_eq!(written, "{steps.check.result} chore");
    let prompt = &harness.prompts()[0];
    let expected = "Fix {steps.check.result} chore issues; leave {item.id}.";
    assert!(prompt.contains(expected), "{prompt}");
}

#[test]
fn a_run_that_waited_goes_on_with_its_values_after_a_change() {
    let steps = "steps:\n  - id: go\n    wait: { signal: deploy }\n  - id: work\n    agent: { prompt: \"Fix {vars.label} issues.\" }\n";
    let harness = Harness::routine(&format!("{LABEL}{steps}"), FakeSessions::default());
    set_label(&harness, "chore");
    let run = harness.run();
    set_label(&harness, "docs");

    harness.signal(&run.id, "go", None, json!({})).unwrap();
    harness.executor.wake_waiting();

    settles(&harness, &run.id, RunStatus::Completed);
    let prompt = &harness.prompts()[0];
    assert!(prompt.contains("Fix chore issues."), "{prompt}");
}

#[test]
fn the_branch_of_a_new_task_takes_variables() {
    let target = "target: { workspace: Acme, repos: [rails], branch: \"wtm/{vars.label}\" }\nagent: { id: claude }\n";
    let harness = Harness::new(
        &format!("{target}{LABEL}"),
        FakeTasks::default(),
        FakeSessions::default(),
    );

    harness.run();

    let created = harness.tasks.created.lock().unwrap();
    assert_eq!(created[0].branch, "wtm/bug");
}
