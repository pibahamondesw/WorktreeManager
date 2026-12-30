use tauri::test::{mock_builder, mock_context, noop_assets};
use tauri::Manager;

use super::*;
use crate::agent_catalog::fixtures::missing_agents;

const NOW: u64 = 1_800_000_000_000;

fn agent(id: &str, model: &str) -> AgentSettings {
    AgentSettings {
        id: id.into(),
        model: model.into(),
        effort: Some("low".into()),
        permission: UnattendedPolicy::default(),
    }
}

fn claude() -> AgentSettings {
    agent("claude", "sonnet")
}

struct Fixture {
    dir: PathBuf,
    store: RunStore,
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wtm-outages-{}", uuid::Uuid::new_v4()));
        let store = RunStore::new(&dir);
        Self { dir, store }
    }

    fn report(&self, block: &AgentBlock, automation: &str, now_ms: u64) -> Outage {
        self.report_of(&claude(), block, automation, now_ms)
    }

    fn end(&self, now_ms: u64) -> Option<Outage> {
        let outage = self.store.outage(&claude()).unwrap();
        self.store.end_outage(&outage, now_ms).unwrap()
    }

    fn goes_on(&self, block: Option<&AgentBlock>) -> Outage {
        let outage = self.store.outage(&claude()).unwrap();
        let checked = self.store.outage_goes_on(&outage, block, NOW).unwrap();
        checked.unwrap()
    }

    fn report_of(
        &self,
        agent: &AgentSettings,
        block: &AgentBlock,
        automation: &str,
        now_ms: u64,
    ) -> Outage {
        let refusal = Refusal {
            agent,
            block,
            automation,
            run_id: "r1",
        };
        self.store.report_outage(&refusal, now_ms).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn limited(renews_at_ms: Option<u64>) -> AgentBlock {
    AgentBlock {
        kind: BlockKind::UsageLimit,
        message: "You've hit your limit".into(),
        renews_at: renews_at_ms.map(|at| (at / 1000) as i64),
    }
}

fn signed_out() -> AgentBlock {
    AgentBlock {
        kind: BlockKind::SignedOut,
        message: "Not logged in".into(),
        renews_at: None,
    }
}

#[test]
fn refusals_of_an_agent_join_one_outage() {
    let fixture = Fixture::new();
    assert_eq!(fixture.store.outages(), Ok(Vec::new()));
    let first = fixture.report(&signed_out(), "nightly", NOW);
    fixture.report(&signed_out(), "triage", NOW + 1000);
    fixture.report(&signed_out(), "triage", NOW + 2000);

    let outage = fixture.store.outage(&claude()).unwrap();

    assert_eq!(fixture.store.outages().unwrap().len(), 1);
    assert_eq!(fixture.store.outage(&agent("codex", "default")), None);
    assert_eq!(outage.automations, ["nightly", "triage"]);
    assert_eq!((outage.since_ms, outage.run_id.as_str()), (NOW, "r1"));
    assert_eq!(outage.next_check_ms, first.next_check_ms);
    assert_eq!(outage.cause(), "agent_signed_out: Not logged in");
    assert_eq!(outage.skip_reason(), SkipReason::AuthMissing);
    let settings = outage.settings();
    assert_eq!(
        (settings.model.as_str(), settings.effort.as_deref()),
        ("sonnet", Some("low"))
    );
}

#[test]
fn a_limit_is_checked_when_it_renews_and_every_hour_before() {
    let fixture = Fixture::new();
    let soon = NOW + 20 * MINUTE_MS;
    let outage = fixture.report(&limited(Some(soon)), "nightly", NOW);
    assert_eq!(
        (outage.renews_at_ms, outage.next_check_ms),
        (Some(soon), soon)
    );
    assert_eq!(outage.cause(), "agent_usage_limit: You've hit your limit");
    assert_eq!(outage.skip_reason(), SkipReason::UsageLimit);

    let far = Fixture::new();
    let outage = far.report(&limited(Some(NOW + 24 * 60 * MINUTE_MS)), "nightly", NOW);
    assert_eq!(outage.next_check_ms, NOW + MAX_CHECK_WAIT_MS);
}

#[test]
fn checks_that_find_a_limit_still_used_up_are_spaced_out() {
    let fixture = Fixture::new();
    let past = Some(NOW - MINUTE_MS);
    let outage = fixture.report(&limited(past), "nightly", NOW);
    assert_eq!(outage.renews_at_ms, None);
    let mut waits = vec![(outage.next_check_ms - NOW) / MINUTE_MS];
    for block in [Some(limited(past)), None, None, None, None] {
        let next = fixture.goes_on(block.as_ref()).next_check_ms;
        waits.push((next - NOW) / MINUTE_MS);
    }
    assert_eq!(waits, [5, 10, 20, 40, 60, 60]);
}

#[test]
fn a_missing_sign_in_is_always_checked_soon() {
    let fixture = Fixture::new();
    fixture.report(&signed_out(), "nightly", NOW);
    for _ in 0..5 {
        fixture.goes_on(None);
    }
    let outage = fixture.store.outage(&claude()).unwrap();
    assert_eq!(outage.checks, 5);
    assert_eq!(outage.next_check_ms, NOW + CHECK_EVERY_MS);
}

#[test]
fn an_agent_refused_again_right_after_it_recovered_is_the_same_outage() {
    let fixture = Fixture::new();
    let read = fixture.report(&limited(None), "nightly", NOW);
    let joined = fixture.store.hold_for_outage(&read, "review").unwrap();
    assert_eq!(joined.unwrap().automations, ["nightly", "review"]);
    let ended = fixture.end(NOW + MINUTE_MS).unwrap();
    assert_eq!(ended.automations, ["nightly", "review"]);
    assert_eq!(fixture.store.outage(&claude()), None);
    assert_eq!(fixture.store.hold_for_outage(&read, "triage"), Ok(None));

    let relapse = fixture.report(&limited(None), "nightly", NOW + 2 * MINUTE_MS);

    assert_eq!((relapse.since_ms, relapse.checks), (NOW, 1));
    assert_eq!(relapse.automations, ["nightly", "review"]);
    assert_eq!(relapse.next_check_ms, NOW + 12 * MINUTE_MS);

    fixture.end(NOW);
    let later = fixture.report(&limited(None), "triage", NOW + RELAPSE_MS);
    assert_eq!((later.since_ms, later.checks), (NOW + RELAPSE_MS, 0));
}

#[test]
fn a_relapse_is_checked_with_the_model_refused_last() {
    let fixture = Fixture::new();
    fixture.report(&limited(None), "nightly", NOW);
    fixture.end(NOW);
    fixture.report_of(&agent("claude", "opus"), &limited(None), "nightly", NOW);
    let outage = fixture.store.outage(&claude()).unwrap();
    assert_eq!(outage.settings().model, "opus");
}

#[test]
fn each_provider_of_an_agent_has_its_own_outage() {
    let fixture = Fixture::new();
    let refused = agent("opencode", "openai/gpt");
    fixture.report_of(&refused, &signed_out(), "nightly", NOW);

    let of = |model: &str| fixture.store.outage(&agent("opencode", model));
    assert_eq!(
        of("openai/other").unwrap().provider.as_deref(),
        Some("openai")
    );
    assert_eq!(of("anthropic/opus"), None);
    assert_eq!(of("default"), None);
}

fn refused_by_github(stderr: &str) -> AgentBlock {
    service_block(&ServiceError::from_gh_exit(Some(1), stderr)).unwrap()
}

#[test]
fn github_has_one_outage_which_says_why() {
    let fixture = Fixture::new();
    let report = |stderr: &str| {
        let block = refused_by_github(stderr);
        fixture.report_of(&github(), &block, "nightly", NOW)
    };
    let signed_out = report("HTTP 401");
    assert_eq!(signed_out.external(), Some(Service::Github));
    let cause = signed_out.cause();
    assert!(cause.starts_with("github_signed_out: "), "{cause}");
    let limited = report("API rate limit exceeded");
    let cause = limited.cause();
    assert!(cause.starts_with("github_usage_limit: "), "{cause}");
    let unreachable = report("HTTP 503");
    let cause = unreachable.cause();
    assert!(cause.starts_with("github_unreachable: "), "{cause}");

    assert_eq!(unreachable.skip_reason(), SkipReason::UsageLimit);
    assert_eq!(fixture.store.outages().unwrap(), [unreachable]);
    assert_eq!(fixture.store.outage(&claude()), None);
}

#[test]
fn linear_is_out_for_one_workspace_at_a_time() {
    let fixture = Fixture::new();
    let error = ServiceError::unreachable(Service::Linear, "Linear answered 503".into());
    let block = service_block(&error).unwrap();

    let outage = fixture.report_of(&linear("w1"), &block, "nightly", NOW);

    assert_eq!(outage.external(), Some(Service::Linear));
    assert_eq!(outage.service(), ("linear", Some("w1")));
    assert_eq!(outage.cause(), "linear_unreachable: Linear answered 503");
    assert_eq!(fixture.store.outage(&linear("w1")), Some(outage));
    assert_eq!(fixture.store.outage(&linear("w2")), None);
    assert!(fixture.store.is_out(("linear", Some("w1"))));
    assert!(!fixture.store.is_out(("linear", Some("w2"))));
    assert!(!fixture.store.is_out(("github", None)));
}

#[test]
fn an_effect_cut_short_just_before_a_check_puts_it_off() {
    let fixture = Fixture::new();
    let unreachable = refused_by_github("HTTP 503");
    let first = fixture.report_of(&github(), &unreachable, "nightly", NOW);
    let joined_early = fixture.report_of(&github(), &unreachable, "other", NOW + 1);
    assert_eq!(joined_early.next_check_ms, first.next_check_ms);

    let late = first.next_check_ms - 1;
    let joined_late = fixture.report_of(&github(), &unreachable, "other", late);
    assert_eq!(joined_late.next_check_ms, late + SETTLE_MS);
}

#[test]
fn a_service_that_says_how_long_its_limit_lasts_is_checked_when_it_ends() {
    let seconds = |wait| {
        let error = ServiceError::rate_limited(Service::Linear, "requests", wait);
        service_block(&error).unwrap().renews_at
    };
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let now = i64::try_from(now.unwrap().as_secs()).unwrap();

    let renews_at = seconds(Some(Duration::from_secs(600))).unwrap();

    assert!((now + 600..now + 660).contains(&renews_at), "{renews_at}");
    assert_eq!(seconds(None), None);
    assert_eq!(seconds(Some(Duration::MAX)), None);
}

#[test]
fn an_unreachable_github_is_always_checked_soon() {
    let fixture = Fixture::new();
    let unreachable = refused_by_github("HTTP 503");
    let outage = fixture.report_of(&github(), &unreachable, "nightly", NOW);
    let next = fixture
        .store
        .outage_goes_on(&outage, Some(&unreachable), NOW)
        .unwrap()
        .unwrap();
    assert_eq!((next.checks, next.next_check_ms), (1, NOW + CHECK_EVERY_MS));
}

#[test]
fn a_failure_that_is_not_githubs_blocks_nothing() {
    for stderr in ["HTTP 404", "No commits between main and x"] {
        assert_eq!(
            service_block(&ServiceError::from_gh_exit(Some(1), stderr)),
            None
        );
    }
    assert_eq!(
        service_block(&ServiceError::from_gh_exit(Some(127), "")),
        None
    );
}

#[test]
fn an_unreadable_record_holds_nothing_back() {
    let fixture = Fixture::new();
    let outage = fixture.report(&signed_out(), "nightly", NOW);
    fs::write(fixture.store.outages_path(), "{").unwrap();
    assert!(fixture.store.outages().is_err());
    assert_eq!(fixture.store.outage(&claude()), None);

    fs::remove_file(fixture.store.outages_path()).unwrap();
    fs::create_dir(fixture.store.outages_path()).unwrap();
    assert!(fixture.store.outages().is_err());
    assert!(fixture.store.end_outage(&outage, NOW).is_err());
}

#[test]
fn the_command_names_the_agents_out_of_service() {
    let fixture = Fixture::new();
    let mut context = mock_context(noop_assets());
    context.config_mut().identifier = fixture.dir.to_string_lossy().into_owned();
    let app = mock_builder()
        .manage(AgentCatalog::new(missing_agents))
        .build(context)
        .unwrap();
    let named = || {
        let outages = automation_outages(app.handle().clone(), app.state());
        tauri::async_runtime::block_on(outages).unwrap()
    };
    assert_eq!(named(), []);

    let outage = fixture.report(&signed_out(), "nightly", NOW);

    let agent_label = "Claude Code".to_string();
    assert_eq!(
        named(),
        [NamedOutage {
            agent_label,
            outage
        }]
    );

    fixture.end(NOW);
    fixture.report_of(
        &agent("claude", "acme/sonnet"),
        &signed_out(),
        "nightly",
        NOW,
    );
    assert_eq!(named()[0].agent_label, "Claude Code (acme)");

    let block = refused_by_github("HTTP 503");
    fixture.report_of(&github(), &block, "nightly", NOW);
    assert_eq!(named()[1].agent_label, "GitHub");

    fixture.report_of(&linear("w1"), &block, "nightly", NOW);
    assert_eq!(named()[2].agent_label, "Linear");
}
