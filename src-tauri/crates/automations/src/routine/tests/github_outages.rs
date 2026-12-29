use super::outages::claude;
use super::waits::settles;
use super::*;
use crate::outages::{github, Outage};
use wtm_base::test_support::write_executable;

const SHIP: &str = "authorization: { allow: [push, pr_create, task_log] }
steps:
  - id: ship
    publish:
      - git.push
      - github.pr_create: { title: Lint }
      - wtm.task_log: { entry: Shipped }
";
const OPEN_PR: &str = "authorization: { allow: [pr_create] }
steps:
  - id: ship
    publish:
      - github.pr_create: { title: Lint }
";
const SIGNED_OUT: &str = "gh: Bad credentials (HTTP 401)";

/// A routine whose `gh` fails with what the file `gh-error` says, while there is one.
struct Shipping {
    harness: Harness,
    remote: Scratch,
    worktree: Scratch,
}

impl Shipping {
    fn failing(stderr: &str) -> Self {
        let (remote, worktree) = pushable();
        let mut harness = publishing(SHIP, &worktree);
        harness.executor = Self::executor(&harness);
        let shipping = Self {
            harness,
            remote,
            worktree,
        };
        shipping.fail(stderr);
        shipping
    }

    fn executor(harness: &Harness) -> RoutineExecutor {
        executor_with_gh(
            &harness.scratch,
            harness.tasks.clone(),
            harness.sessions.clone(),
            &Self::gh(harness).to_string_lossy(),
        )
    }

    /// The `gh` stops answering once it has opened the PR, when a file `gh-hang` says so.
    fn gh(harness: &Harness) -> PathBuf {
        let dir = harness.scratch.0.display();
        let gh = harness.scratch.0.join("gh");
        let script = format!(
            r#"#!/bin/sh
if [ -f '{dir}/gh-error' ]; then cat '{dir}/gh-error' >&2; exit 1; fi
case "$2" in
  create)
    echo created >> '{dir}/created'
    if [ -f '{dir}/gh-hang' ]; then mv '{dir}/gh-hang' '{dir}/gh-error'; sleep 60; fi ;;
  list) if [ -f '{dir}/created' ]; then echo '[{{"number":7,"url":"https://github.com/acme/api/pull/7","title":"Lint","body":"","isDraft":true}}]'; else echo '[]'; fi ;;
esac
"#
        );
        write_executable(&gh, &script);
        gh
    }

    fn fail(&self, stderr: &str) {
        fs::write(self.harness.scratch.0.join("gh-error"), stderr).unwrap();
    }

    fn recover(&self) {
        fs::remove_file(self.harness.scratch.0.join("gh-error")).unwrap();
    }

    fn outage(&self) -> Option<Outage> {
        self.harness.scratch.store().outage(&github())
    }

    /// `count` effects executed, and the others only found what those had published.
    fn executed_once(run: &RunState, count: usize) {
        let mut statuses = effects(run, "ship");
        statuses.retain(|status| *status != EffectStatus::Reconciled);
        assert_eq!(statuses, vec![EffectStatus::Executed; count]);
    }

    fn waits(run: &RunState, cause: &str) {
        assert_eq!(run.status, RunStatus::Running);
        let [attempt] = run.items[0].steps.as_slice() else {
            panic!("expected one attempt: {:?}", run.items[0].steps);
        };
        assert_eq!((attempt.attempt, attempt.status), (1, StepStatus::Waiting));
        let actual = attempt.cause.as_deref().unwrap();
        assert!(actual.starts_with(cause), "{actual}");
        Self::executed_once(run, 1);
    }

    /// The push is not repeated, and the PR is opened once.
    fn completes(&self, run_id: &str) {
        settles(&self.harness, run_id, RunStatus::Completed);
        let run = self.harness.state(run_id);
        let attempts: Vec<_> = run.items[0].steps.iter().map(|step| step.attempt).collect();
        assert_eq!(attempts, [1]);
        Self::executed_once(&run, 3);
        let created = fs::read_to_string(self.harness.scratch.0.join("created")).unwrap();
        assert_eq!(created, "created\n");
        assert_eq!(self.outage(), None);
    }
}

#[test]
fn a_publish_step_waits_for_github_and_keeps_what_it_published() {
    let shipping = Shipping::failing(SIGNED_OUT);
    let harness = &shipping.harness;

    let run = harness.run();

    Shipping::waits(&run, "github_signed_out: ");
    let pushed = git(&shipping.remote.0, &["rev-parse", "wtm/demo/branch"]);
    assert_eq!(harness.scratch.store().outage(&claude()), None);

    harness.check_agent(&harness.executor);
    Shipping::waits(&harness.state(&run.id), "github_signed_out: ");
    assert_eq!(shipping.outage().unwrap().checks, 1);

    let worktree = &shipping.worktree.0;
    git(worktree, &["commit", "-q", "--allow-empty", "-m", "Later"]);
    shipping.recover();
    harness.check_agent(&harness.executor);
    shipping.completes(&run.id);
    assert_eq!(
        git(&shipping.remote.0, &["rev-parse", "wtm/demo/branch"]),
        pushed
    );
}

#[test]
fn a_waiting_publish_step_is_not_tried_again_until_github_is_back() {
    let shipping = Shipping::failing("gh: HTTP 503");
    let harness = &shipping.harness;
    let run = harness.run();
    shipping.recover();

    harness.executor.wake_waiting();

    assert_eq!(harness.executor.parked.lock().unwrap().len(), 1);
    Shipping::waits(&harness.state(&run.id), "github_unreachable: ");
    assert_eq!(shipping.outage().unwrap().automations, ["demo"]);
}

#[test]
fn a_publish_step_waiting_for_github_goes_on_after_a_restart() {
    let shipping = Shipping::failing("gh: API rate limit exceeded (HTTP 403)");
    let harness = &shipping.harness;
    let run = harness.run();

    let restarted = harness.rearm(Shipping::executor(harness), &run.id);
    Shipping::waits(&harness.state(&run.id), "github_usage_limit: ");

    shipping.recover();
    harness.check_agent(&restarted);
    shipping.completes(&run.id);
}

#[test]
fn a_publish_step_goes_on_to_show_what_is_wrong_when_checks_give_no_answer() {
    let shipping = Shipping::failing("gh: HTTP 503");
    let harness = &shipping.harness;
    let run = harness.run();
    shipping.fail("gh: something else");

    harness.check_agent(&harness.executor);
    harness.check_agent(&harness.executor);
    Shipping::waits(&harness.state(&run.id), "github_unreachable: ");
    harness.check_agent(&harness.executor);

    settles(harness, &run.id, RunStatus::Failed);
    assert_eq!(shipping.outage(), None);
}

#[test]
fn a_github_outage_that_cannot_be_recorded_fails_the_step_with_its_cause() {
    let shipping = Shipping::failing(SIGNED_OUT);
    let harness = &shipping.harness;
    let record = harness
        .scratch
        .0
        .join("data/automations/agent-outages.json");
    fs::create_dir_all(record).unwrap();

    let run = harness.run();

    assert_eq!(run.status, RunStatus::Failed);
    let cause = run.items[0].steps[0].cause.as_deref().unwrap();
    assert!(cause.contains("GitHub CLI is not signed in"), "{cause}");
}

#[test]
fn a_pull_request_opened_by_a_call_that_never_answered_is_not_opened_again() {
    let (_remote, worktree) = pushable();
    let mut harness = publishing(OPEN_PR, &worktree);
    let gh = Shipping::gh(&harness);
    // Its first launch may take longer than the limit on a busy machine.
    std::process::Command::new(&gh).output().unwrap();
    harness.executor = executor_with_forge(
        &harness.scratch,
        harness.tasks.clone(),
        harness.sessions.clone(),
        CliForge::with(&gh.to_string_lossy(), isolated_git())
            .answering_within(Duration::from_secs(2)),
    );
    let dir = &harness.scratch.0;
    fs::write(dir.join("gh-hang"), "gh: HTTP 503").unwrap();

    let run = harness.run();

    let attempt = &run.items[0].steps[0];
    assert_eq!((attempt.attempt, attempt.status), (1, StepStatus::Waiting));
    let cause = attempt.cause.as_deref().unwrap();
    assert!(cause.starts_with("github_unreachable: "), "{cause}");
    assert_eq!(effects(&run, "ship"), []);

    fs::remove_file(dir.join("gh-error")).unwrap();
    harness.check_agent(&harness.executor);
    settles(&harness, &run.id, RunStatus::Completed);
    assert_eq!(
        effects(&harness.state(&run.id), "ship"),
        [EffectStatus::Reconciled]
    );
    let created = fs::read_to_string(dir.join("created")).unwrap();
    assert_eq!(created, "created\n");
}
