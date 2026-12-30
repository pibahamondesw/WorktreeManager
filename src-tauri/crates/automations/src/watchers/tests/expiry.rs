//! A wait expires only on an answer asked for after its deadline: until then the machine may
//! have slept, the app been closed or GitHub been down.

use super::*;

const EXPIRES_AT: u64 = COMMITTED_MS + HOUR_MS;
const WOKEN_AT: u64 = COMMITTED_MS + 8 * HOUR_MS;

fn pending_pr() -> Value {
    open_pr(HEAD, vec![check_run("tests", "IN_PROGRESS", None)])
}

fn tick(waiting: &Waiting, watchers: &Watchers, now_ms: u64) -> WatchVerdict {
    let verdict = waiting.check_only(watchers, PR_CHECKS, json!({}), now_ms);
    watchers.flush();
    verdict
}

#[test]
fn checks_that_passed_while_the_machine_slept_past_the_deadline_are_green() {
    let forge = FakeForge::answering(pending_pr());
    let watchers = inline_registry(&forge);
    let waiting = Waiting::published();
    waiting.checks(&watchers, json!({}), NOW);
    forge.set(open_pr(HEAD, vec![passed("tests")]));

    assert_eq!(tick(&waiting, &watchers, WOKEN_AT), WatchVerdict::Pending);
    assert_eq!(tick(&waiting, &watchers, WOKEN_AT), green());
}

#[test]
fn checks_that_passed_before_a_restart_past_the_deadline_are_green() {
    let forge = FakeForge::answering(open_pr(HEAD, vec![passed("tests")]));
    let restarted = inline_registry(&forge);
    let waiting = Waiting::published();

    assert_eq!(tick(&waiting, &restarted, WOKEN_AT), WatchVerdict::Pending);
    assert_eq!(tick(&waiting, &restarted, WOKEN_AT), green());
}

#[test]
fn a_wait_github_does_not_answer_outlives_its_deadline_until_it_does() {
    let forge = FakeForge::answering(pending_pr());
    *forge.failure.lock().unwrap() = Some("dial tcp: no such host".into());
    let watchers = inline_registry(&forge);
    let waiting = Waiting::published();

    for now_ms in [NOW, EXPIRES_AT, WOKEN_AT] {
        assert_eq!(
            waiting.checks(&watchers, json!({}), now_ms),
            WatchVerdict::Pending
        );
    }
    assert_eq!(forge.queries(), 3);

    *forge.failure.lock().unwrap() = None;
    assert_eq!(
        waiting.checks(&watchers, json!({}), WOKEN_AT + HOUR_MS),
        expired(json!(["tests"]))
    );
}

#[test]
fn a_branch_without_a_pr_expires_since_github_answered() {
    let forge = Arc::new(FakeForge::default());
    let watchers = inline_registry(&forge);
    let waiting = Waiting {
        history: Vec::new(),
        ..Waiting::published()
    };

    assert_eq!(
        waiting.checks(&watchers, json!({}), NOW),
        WatchVerdict::Pending
    );
    assert_eq!(
        waiting.checks(&watchers, json!({}), EXPIRES_AT),
        WatchVerdict::Failed(
            "timeout".into(),
            Some(json!({ "verdict": "expired", "waiting_on": ["pr"] }))
        )
    );
}

#[test]
fn only_a_denied_or_missing_resource_is_an_answer_among_failures() {
    let fetch_error = |stderr: &str| FetchError::from(ServiceError::from_gh_exit(Some(1), stderr));
    let absent = |stderr: &str| matches!(fetch_error(stderr), FetchError::Absent(_));

    assert!(absent("gh: Not Found (HTTP 404)"));
    for unanswered in [
        "dial tcp: no such host",
        "gh: Bad credentials (HTTP 401)",
        "gh: API rate limit exceeded",
        "unknown",
    ] {
        assert!(!absent(unanswered), "{unanswered}");
    }
}

#[test]
fn a_step_timeout_before_the_budget_ends_also_needs_a_later_answer() {
    let forge = FakeForge::answering(pending_pr());
    let watchers = inline_registry(&forge);
    let timeout_at_ms = NOW + 10 * 60_000;
    let waiting = Waiting {
        timeout_at_ms: Some(timeout_at_ms),
        ..Waiting::published()
    };
    waiting.checks(&watchers, json!({}), NOW);

    assert_eq!(
        tick(&waiting, &watchers, timeout_at_ms),
        WatchVerdict::Pending
    );
    assert_eq!(
        tick(&waiting, &watchers, timeout_at_ms),
        expired(json!(["tests"]))
    );
}

#[test]
fn pr_integrated_times_out_only_after_a_later_answer() {
    let forge = FakeForge::answering(open_pr(HEAD, Vec::new()));
    let watchers = inline_registry(&forge);
    let waiting = Waiting {
        timeout_at_ms: Some(EXPIRES_AT),
        ..Waiting::published()
    };
    let check = |now_ms: u64| waiting.check_only(&watchers, PR_INTEGRATED, json!({}), now_ms);
    waiting.at(&watchers, PR_INTEGRATED, json!({}), NOW);

    assert_eq!(check(WOKEN_AT), WatchVerdict::Pending);
    watchers.flush();
    assert_eq!(
        check(WOKEN_AT),
        WatchVerdict::Failed("timeout".into(), Some(json!({ "verdict": "expired" })))
    );
}

#[test]
fn a_branch_that_can_never_be_looked_up_lets_the_wait_expire() {
    let worktree = TempDir::new("lookup");
    let gone = Path::new("/gone/app");
    let lookup = |stderr: &str, worktree: &Path| {
        unlisted(ServiceError::from_gh_exit(Some(1), stderr), worktree)
    };
    let absent = |error: FetchError| matches!(error, FetchError::Absent(_));

    assert!(absent(lookup(
        "none of the git remotes configured for this repository point to a known GitHub host",
        &worktree.0
    )));
    assert!(absent(lookup("", gone)));
    assert!(absent(unlisted(
        ServiceError::from_gh_run(&std::io::ErrorKind::NotFound.into()),
        gone
    )));
    assert!(!absent(lookup("dial tcp: no such host", &worktree.0)));
}
