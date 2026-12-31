use std::sync::atomic::AtomicUsize;

use super::campaign::{by_branch, wait_until, CAMPAIGN};
use super::*;
use crate::outages::{service_settings, Outage, Reader, Unread};
use crate::watchers::{registry, CliWatchForge};
use wtm_base::agent_session::BlockKind;
use wtm_base::service::{Service, ServiceError, ServiceFailure};
use wtm_base::test_support::write_executable;

const REFUSED: &str = "CircleCI answered 401";
const LISTENS: &str = "trigger:
  manual: true
  event:
    - { source: circleci, type: workflow.failed, where: { project: gh/acme/api } }
    - { source: linear, type: issue.created }
";
const WAITS_FOR_CI: &str = "steps:
  - id: ci
    wait: { event: { watcher: pr_checks, required: [tests] } }
";

/// CircleCI as its token check finds it.
#[derive(Default)]
struct Circleci {
    refuses: AtomicBool,
    checks: AtomicUsize,
}

impl Circleci {
    fn refusing() -> Arc<Self> {
        let circleci = Self::default();
        circleci.refuses.store(true, Ordering::SeqCst);
        Arc::new(circleci)
    }

    fn check(&self) -> Result<(), ServiceError> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        if self.refuses.load(Ordering::SeqCst) {
            return Err(refused(Service::Circleci, REFUSED));
        }
        Ok(())
    }
}

fn refused(service: Service, message: &str) -> ServiceError {
    ServiceError::new(service, ServiceFailure::Unauthenticated, message.into())
}

fn listening(circleci: &Arc<Circleci>) -> (Harness, Arc<Mutex<Vec<String>>>) {
    let mut harness = Harness::routine(LISTENS, FakeSessions::default());
    let told = Arc::new(Mutex::new(Vec::new()));
    let (asked, heard) = (circleci.clone(), told.clone());
    harness.executor = harness
        .executor
        .clone()
        .with_token_checks(TokenChecks {
            circleci: Arc::new(move || asked.check()),
            ..TokenChecks::default()
        })
        .on_runs_changed(Arc::new(move |name| {
            heard.lock().unwrap().push(name.to_string());
        }));
    harness.save(enabled_with_failures(0));
    (harness, told)
}

fn triggers_of(automation: &str) -> Reader {
    Reader {
        automation: automation.into(),
        item: None,
        waiting: None,
    }
}

fn unread(service: Service, automation: &str) -> Unread {
    Unread {
        service: service_settings(service, "w1"),
        readers: vec![triggers_of(automation)],
        run_id: String::new(),
    }
}

impl Harness {
    fn out(&self, service: Service) -> Option<Outage> {
        self.scratch
            .store()
            .outage(&service_settings(service, "w1"))
    }

    fn confirm(&self, unread: Unread) {
        self.executor.service_unread(unread);
        wait_until(|| self.executor.checking.lock().unwrap().is_empty());
    }
}

#[test]
fn a_service_its_triggers_cannot_read_is_out_until_it_answers() {
    let circleci = Circleci::refusing();
    let (harness, told) = listening(&circleci);

    harness.confirm(unread(Service::Circleci, "demo"));

    let outage = harness.out(Service::Circleci).unwrap();
    assert_eq!(
        (outage.kind, outage.message.as_str()),
        (BlockKind::SignedOut, REFUSED)
    );
    assert_eq!(outage.readers, [triggers_of("demo")]);
    assert!(outage.automations.is_empty());
    assert_eq!(*told.lock().unwrap(), ["demo"]);

    harness.check_agent(&harness.executor);
    assert_eq!(harness.out(Service::Circleci).unwrap().checks, 1);

    circleci.refuses.store(false, Ordering::SeqCst);
    harness.check_agent(&harness.executor);
    assert_eq!(harness.out(Service::Circleci), None);
    assert_eq!(*told.lock().unwrap(), ["demo"; 3]);
}

#[test]
fn whatever_else_cannot_read_the_service_joins_its_outage_once() {
    let circleci = Circleci::refusing();
    let (harness, told) = listening(&circleci);

    for automation in ["demo", "nightly", "nightly"] {
        harness.confirm(unread(Service::Circleci, automation));
    }

    let outage = harness.out(Service::Circleci).unwrap();
    assert_eq!(
        outage.readers,
        [triggers_of("demo"), triggers_of("nightly")]
    );
    assert_eq!(circleci.checks.load(Ordering::SeqCst), 1);
    assert_eq!(told.lock().unwrap().len(), 2);
}

#[test]
fn a_service_that_answers_is_not_out_nor_asked_again_soon() {
    let circleci = Arc::new(Circleci::default());
    let (harness, told) = listening(&circleci);

    harness.confirm(unread(Service::Circleci, "demo"));
    harness.confirm(unread(Service::Circleci, "demo"));

    assert_eq!(harness.out(Service::Circleci), None);
    assert_eq!(circleci.checks.load(Ordering::SeqCst), 1);
    assert!(told.lock().unwrap().is_empty());
}

#[test]
fn an_outage_nobody_reads_through_anymore_ends() {
    let (harness, _) = listening(&Circleci::refusing());
    harness.confirm(unread(Service::Circleci, "demo"));

    harness.save(AutomationState::default());
    harness.check_agent(&harness.executor);

    assert_eq!(harness.out(Service::Circleci), None);
}

#[test]
fn whatever_stops_reading_the_service_leaves_its_outage() {
    let (harness, told) = listening(&Circleci::refusing());
    let ended_wait = Reader {
        waiting: Some(("r1".into(), "a".into())),
        ..triggers_of("babysitter")
    };
    let mut reading = unread(Service::Circleci, "demo");
    reading.readers.push(ended_wait);
    harness.confirm(reading);

    harness.check_agent(&harness.executor);
    let outage = harness.out(Service::Circleci).unwrap();
    assert_eq!(outage.readers, [triggers_of("demo")]);

    harness.scratch.define(TARGET);
    told.lock().unwrap().clear();
    harness.check_agent(&harness.executor);
    assert_eq!(harness.out(Service::Circleci), None);
    assert_eq!(*told.lock().unwrap(), ["demo"]);
}

#[test]
fn a_step_held_back_by_a_linear_without_a_key_goes_on_though_triggers_read_it() {
    let (harness, _) = listening(&Arc::default());
    harness.confirm(unread(Service::Linear, "demo"));
    let request = harness.claim(false, now());
    let parked = ("demo".into(), request.run_id.clone(), "a".into());
    harness
        .executor
        .parked
        .lock()
        .unwrap()
        .insert(parked, request);
    let outage = harness.out(Service::Linear).unwrap();
    let store = harness.scratch.store();
    store.hold_for_outage(&outage, "demo").unwrap();

    for _ in 0..3 {
        let outage = harness.out(Service::Linear).unwrap();
        harness.executor.check_outage(&outage).unwrap();
    }

    assert_eq!(harness.out(Service::Linear), None);
}

#[test]
fn an_outage_that_starts_again_forgets_who_could_not_read_before() {
    let circleci = Circleci::refusing();
    let (harness, _) = listening(&circleci);
    harness.confirm(unread(Service::Circleci, "demo"));
    circleci.refuses.store(false, Ordering::SeqCst);
    harness.check_agent(&harness.executor);

    circleci.refuses.store(true, Ordering::SeqCst);
    harness.confirm(unread(Service::Circleci, "nightly"));

    let outage = harness.out(Service::Circleci).unwrap();
    assert_eq!(outage.readers, [triggers_of("nightly")]);
}

#[test]
fn a_workspace_without_a_linear_key_keeps_its_triggers_from_reading() {
    let (harness, _) = listening(&Arc::default());

    harness.confirm(unread(Service::Linear, "demo"));
    harness.check_agent(&harness.executor);

    let outage = harness.out(Service::Linear).unwrap();
    assert_eq!((outage.kind, outage.checks), (BlockKind::SignedOut, 1));
    assert_eq!(outage.provider.as_deref(), Some("w1"));
}

#[test]
fn slack_is_asked_with_its_own_token() {
    let (mut harness, _) = listening(&Arc::default());
    harness.executor = harness.executor.clone().with_token_checks(TokenChecks {
        slack: Arc::new(|| Err(refused(Service::Slack, "invalid_auth"))),
        ..TokenChecks::default()
    });

    harness.confirm(unread(Service::Slack, "demo"));

    assert!(harness.out(Service::Slack).is_some());
    assert_eq!(harness.out(Service::Circleci), None);
}

#[test]
fn an_outage_that_cannot_be_saved_leaves_the_record_as_it_was() {
    let (harness, _) = listening(&Circleci::refusing());
    let lock = harness
        .scratch
        .0
        .join("data/automations/.agent-outages.lock");
    fs::create_dir_all(&lock).unwrap();

    harness.confirm(unread(Service::Circleci, "demo"));
    assert_eq!(harness.out(Service::Circleci), None);

    fs::remove_dir(&lock).unwrap();
    harness.executor.answered_at_ms.lock().unwrap().clear();
    harness.confirm(unread(Service::Circleci, "demo"));
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    harness.confirm(unread(Service::Circleci, "nightly"));
    let outage = harness.out(Service::Circleci).unwrap();
    assert_eq!(outage.readers, [triggers_of("demo")]);
}

/// The harness with a `gh` that has no session, both for its waits and for its checks.
fn signed_out_of_github(mut harness: Harness) -> Harness {
    let gh = harness.scratch.0.join("gh");
    write_executable(
        &gh,
        "#!/bin/sh\necho 'gh: Bad credentials (HTTP 401)' >&2\nexit 1\n",
    );
    harness.executor = executor_with_gh(
        &harness.scratch,
        harness.tasks.clone(),
        harness.sessions.clone(),
        &gh.to_string_lossy(),
    )
    .with_watchers(registry(Arc::new(CliWatchForge::with(
        &gh.to_string_lossy(),
    ))));
    harness
}

fn out_while_waiting(harness: &Harness) -> Outage {
    wait_until(|| {
        harness.executor.wake_waiting();
        harness.out(Service::Github).is_some()
    });
    harness.out(Service::Github).unwrap()
}

#[test]
fn a_wait_that_cannot_read_github_says_so_and_goes_on_waiting() {
    let worktree = Scratch::new();
    let harness = signed_out_of_github(Harness::new(
        &format!("{TARGET}{WAITS_FOR_CI}"),
        by_branch(Some(worktree.0.clone())),
        FakeSessions::default(),
    ));
    let run = harness.run();

    let outage = out_while_waiting(&harness);

    assert_eq!(outage.kind, BlockKind::SignedOut);
    let waiting = Reader {
        waiting: Some((run.id.clone(), ROUTINE_ITEM.into())),
        ..triggers_of("demo")
    };
    assert_eq!(outage.readers, [waiting]);
    assert_eq!(outage.run_id, run.id);
    let attempt = &harness.state(&run.id).items[0].steps[0];
    assert_eq!((attempt.attempt, attempt.status), (1, StepStatus::Waiting));

    let gh = harness.scratch.0.join("gh");
    write_executable(&gh, "#!/bin/sh\necho '{}'\n");
    harness.check_agent(&harness.executor);
    assert_eq!(harness.out(Service::Github), None);
}

#[test]
fn a_campaign_names_the_items_that_wait() {
    let worktree = Scratch::new();
    let frontmatter = format!(
        "{CAMPAIGN}{}",
        WAITS_FOR_CI.replace("pr_checks, required: [tests]", "pr_integrated")
    );
    let harness = signed_out_of_github(Harness::new(
        &frontmatter,
        by_branch(Some(worktree.0.clone())),
        FakeSessions::default(),
    ));
    harness.selector_printing(r#"{"items":[{"id":"a","version":"1","title":"Lint api"}]}"#);
    let run = harness.run();

    let outage = out_while_waiting(&harness);

    let waiting = Reader {
        automation: "demo".into(),
        item: Some("Lint api".into()),
        waiting: Some((run.id, "a".into())),
    };
    assert_eq!(outage.readers, [waiting]);
}
