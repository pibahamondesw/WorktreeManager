use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Barrier, Mutex};

use serde_json::json;
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::App;

use super::*;
use crate::agent_catalog::{fixtures::missing_agents, AgentCatalog};
use crate::store::events::{RunOutcome, AWAITING_SLOT};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wtm-scheduler-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn store(&self) -> RunStore {
        RunStore::new(&self.0)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone)]
struct FakeClock(Arc<Mutex<Timestamp>>);

impl FakeClock {
    fn at(now: Timestamp) -> Self {
        Self(Arc::new(Mutex::new(now)))
    }

    fn set(&self, now: Timestamp) {
        *self.0.lock().unwrap() = now;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

#[derive(Default)]
struct FakeExecutor(Mutex<Vec<RunRequest>>, Mutex<Vec<String>>);

impl FakeExecutor {
    fn taken(&self) -> Vec<RunRequest> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

impl Executor for FakeExecutor {
    fn execute(&self, request: RunRequest, _: Option<Value>) {
        self.0.lock().unwrap().push(request);
    }

    fn start_queued(&self, automation: &str) {
        self.1.lock().unwrap().push(automation.into());
    }
}

fn utc(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn automation(name: &str, cron: &str, tz: &str, catch_up: CatchUp) -> Automation {
    Automation {
        name: name.into(),
        definition_hash: "hash".into(),
        schedule: Slots::of(&Schedule {
            cron: cron.into(),
            tz: tz.into(),
            catch_up,
        }),
        concurrency: ConcurrencyKeys::default(),
        max_runs: 1,
        active_pool: 1,
        run_deadline: SignedDuration::from_hours(2),
        completion: Completion::default(),
    }
}

fn hourly(name: &str) -> Automation {
    automation(name, "0 * * * *", "UTC", CatchUp::Latest)
}

fn scheduler(scratch: &Scratch, clock: &FakeClock) -> (Scheduler<FakeClock>, Arc<FakeExecutor>) {
    let executor = Arc::new(FakeExecutor::default());
    let scheduler = Scheduler::new(scratch.store(), clock.clone(), executor.clone());
    (scheduler, executor)
}

fn runs(store: &RunStore, name: &str) -> Vec<RunState> {
    let mut runs = store.list_runs(name, None, 200).unwrap().runs;
    runs.reverse();
    runs
}

fn skips(store: &RunStore, name: &str) -> Vec<(SkipReason, Option<MissedSlots>)> {
    runs(store, name)
        .into_iter()
        .filter_map(|run| Some((run.skip_reason?, run.missed_slots)))
        .collect()
}

fn missed(count: u64, first: &str, last: &str) -> Option<MissedSlots> {
    Some(MissedSlots {
        count,
        first: first.into(),
        last: last.into(),
    })
}

fn resume(store: &RunStore, automation: &Automation, now: Timestamp) -> Result<(), String> {
    let writer = store.writer(&automation.name)?;
    let mut state = store.state(&automation.name)?;
    reschedule(&mut state, automation, now);
    writer.save_state(&state)
}

fn next_run_at(store: &RunStore, name: &str) -> Option<String> {
    store.state(name).unwrap().next_run_at
}

fn manual(store: &RunStore, name: &str, key: &str, test: bool) -> String {
    let trigger = RunTrigger {
        source: RunSource::Manual,
        trigger_key: key.into(),
        scheduled_for: None,
        definition_hash: None,
        test,
        task_id: None,
    };
    match store.writer(name).unwrap().claim(trigger).unwrap() {
        Claim::Created(id) | Claim::Existing(id) => id,
    }
}

#[test]
fn fires_daily_slots_in_their_timezone_across_a_dst_change() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let daily = automation("daily", "0 9 * * *", "America/Santiago", CatchUp::Latest);
    let lag = stagger("daily");
    resume(&store, &daily, utc("2026-04-04T11:00:00Z")).unwrap();
    assert_eq!(
        next_run_at(&store, "daily").as_deref(),
        Some("2026-04-04T12:00:00Z")
    );

    let clock = FakeClock::at(utc("2026-04-04T12:00:00Z") + lag - SignedDuration::from_secs(1));
    let (mut scheduler, executor) = scheduler(&scratch, &clock);
    scheduler.tick(std::slice::from_ref(&daily));
    assert_eq!(executor.taken(), []);

    let fired_at = utc("2026-04-04T12:00:00Z") + lag;
    clock.set(fired_at);
    scheduler.tick(std::slice::from_ref(&daily));
    let requests = executor.taken();
    assert_eq!(
        requests,
        [RunRequest {
            automation: "daily".into(),
            run_id: requests[0].run_id.clone(),
            definition_hash: "hash".into(),
            scheduled_for: utc("2026-04-04T12:00:00Z"),
            fired_at,
            test: false,
        }]
    );
    let trigger = runs(&store, "daily")[0].trigger.clone().unwrap();
    assert_eq!(trigger.trigger_key, "schedule:2026-04-04T12:00:00Z");
    assert_eq!(trigger.source, RunSource::Schedule);
    assert_eq!(
        next_run_at(&store, "daily").as_deref(),
        Some("2026-04-05T13:00:00Z")
    );
}

fn slots(cron: &str, tz: &str, start: &str, count: usize) -> Vec<String> {
    let schedule = Schedule {
        cron: cron.into(),
        tz: tz.into(),
        catch_up: CatchUp::Latest,
    };
    let slots = Slots::of(&schedule).unwrap();
    slots
        .starting_at(utc(start))
        .take(count)
        .map(rfc3339)
        .collect()
}

#[test]
fn a_slot_in_the_skipped_dst_hour_fires_once_right_after_the_jump() {
    assert_eq!(
        slots("30 2 * * *", "America/New_York", "2026-03-07T00:00:00Z", 3),
        [
            "2026-03-07T07:30:00Z",
            "2026-03-08T07:00:00Z",
            "2026-03-09T06:30:00Z"
        ]
    );
}

#[test]
fn a_slot_in_the_repeated_dst_hour_fires_once() {
    assert_eq!(
        slots("30 1 * * *", "America/New_York", "2026-10-31T00:00:00Z", 3),
        [
            "2026-10-31T05:30:00Z",
            "2026-11-01T05:30:00Z",
            "2026-11-02T06:30:00Z"
        ]
    );
}

#[test]
fn an_hourly_schedule_fires_in_both_halves_of_the_repeated_dst_hour() {
    assert_eq!(
        slots("0 * * * *", "America/New_York", "2026-11-01T04:00:00Z", 4),
        [
            "2026-11-01T04:00:00Z",
            "2026-11-01T05:00:00Z",
            "2026-11-01T06:00:00Z",
            "2026-11-01T07:00:00Z"
        ]
    );
}

#[test]
fn an_inclusive_start_ignores_its_fraction_of_a_second() {
    assert_eq!(
        slots("0 * * * *", "UTC", "2026-11-01T04:00:00.500Z", 1),
        ["2026-11-01T04:00:00Z"]
    );
}

#[test]
fn collapses_missed_slots_into_one_run_for_the_latest() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let job = hourly("collapse");
    resume(&store, &job, utc("2025-01-01T00:30:00Z")).unwrap();
    let clock = FakeClock::at(utc("2025-01-01T05:10:00Z"));
    let (mut scheduler, executor) = scheduler(&scratch, &clock);

    scheduler.tick(std::slice::from_ref(&job));

    let requests = executor.taken();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].scheduled_for, utc("2025-01-01T05:00:00Z"));
    assert_eq!(requests[0].fired_at, utc("2025-01-01T05:10:00Z"));
    assert_eq!(
        skips(&store, "collapse"),
        [(
            SkipReason::Asleep,
            missed(4, "2025-01-01T01:00:00Z", "2025-01-01T04:00:00Z")
        )]
    );
    assert_eq!(runs(&store, "collapse").len(), 2);
    assert_eq!(
        next_run_at(&store, "collapse").as_deref(),
        Some("2025-01-01T06:00:00Z")
    );
}

#[test]
fn a_slot_claimed_before_a_crash_is_not_fired_again() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let job = hourly("crashed");
    resume(&store, &job, utc("2025-01-01T00:30:00Z")).unwrap();
    let clock = FakeClock::at(utc("2025-01-01T01:00:00Z") + stagger("crashed"));
    let (mut scheduler, executor) = scheduler(&scratch, &clock);
    scheduler.tick(std::slice::from_ref(&job));
    assert_eq!(executor.taken().len(), 1);

    let mut state = store.state("crashed").unwrap();
    state.next_run_at = Some("2025-01-01T01:00:00Z".into());
    store.writer("crashed").unwrap().save_state(&state).unwrap();
    scheduler.tick(std::slice::from_ref(&job));

    assert_eq!(executor.taken(), []);
    assert_eq!(runs(&store, "crashed").len(), 1);
    assert_eq!(
        next_run_at(&store, "crashed").as_deref(),
        Some("2025-01-01T02:00:00Z")
    );
}

#[test]
fn records_slots_beyond_the_catch_up_window_as_asleep() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let monthly = automation("monthly", "0 9 1 * *", "UTC", CatchUp::Latest);
    resume(&store, &monthly, utc("2025-01-01T00:30:00Z")).unwrap();
    let clock = FakeClock::at(utc("2025-01-20T00:00:00Z"));
    let (mut scheduler, executor) = scheduler(&scratch, &clock);

    scheduler.tick(std::slice::from_ref(&monthly));

    assert_eq!(executor.taken(), []);
    assert_eq!(
        skips(&store, "monthly"),
        [(
            SkipReason::Asleep,
            missed(1, "2025-01-01T09:00:00Z", "2025-01-01T09:00:00Z")
        )]
    );
    assert_eq!(
        next_run_at(&store, "monthly").as_deref(),
        Some("2025-02-01T09:00:00Z")
    );
}

#[test]
fn catch_up_skip_fires_only_on_time_slots() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let job = automation("strict", "0 * * * *", "UTC", CatchUp::Skip);
    let lag = stagger("strict");
    resume(&store, &job, utc("2025-01-01T00:30:00Z")).unwrap();
    let clock = FakeClock::at(utc("2025-01-01T03:00:00Z") + lag + SignedDuration::from_mins(6));
    let (mut scheduler, executor) = scheduler(&scratch, &clock);

    scheduler.tick(std::slice::from_ref(&job));
    assert_eq!(executor.taken(), []);
    assert_eq!(
        skips(&store, "strict"),
        [(
            SkipReason::Asleep,
            missed(3, "2025-01-01T01:00:00Z", "2025-01-01T03:00:00Z")
        )]
    );

    clock.set(utc("2025-01-01T04:00:00Z") + lag + SignedDuration::from_mins(4));
    scheduler.tick(std::slice::from_ref(&job));
    assert_eq!(
        executor.taken()[0].scheduled_for,
        utc("2025-01-01T04:00:00Z")
    );
}

#[test]
fn skips_slots_while_running_capped_or_paused() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let mut job = hourly("busy");
    let lag = stagger("busy");
    resume(&store, &job, utc("2025-01-01T00:30:00Z")).unwrap();
    let clock = FakeClock::at(utc("2025-01-01T01:00:00Z") + lag);
    let (mut scheduler, executor) = scheduler(&scratch, &clock);
    scheduler.tick(std::slice::from_ref(&job));
    let first = executor.taken().remove(0).run_id;

    clock.set(utc("2025-01-01T02:00:00Z") + lag);
    scheduler.tick(std::slice::from_ref(&job));
    assert_eq!(executor.taken(), []);

    let writer = store.writer("busy").unwrap();
    writer
        .append(
            &first,
            &RunEvent::ItemCreated {
                item: "main".into(),
                version: "1".into(),
                title: None,
                data: Default::default(),
            },
        )
        .unwrap();
    writer
        .append(
            &first,
            &RunEvent::ItemStatus {
                item: "main".into(),
                status: ItemStatus::Active,
                phase: None,
                stage: None,
                cause: None,
                counter: None,
            },
        )
        .unwrap();
    drop(writer);
    job.max_runs = 2;
    clock.set(utc("2025-01-01T03:00:00Z") + lag);
    scheduler.tick(std::slice::from_ref(&job));

    let mut state = store.state("busy").unwrap();
    state.enabled = false;
    state.pause_reason = Some(PauseReason::Manual);
    store.writer("busy").unwrap().save_state(&state).unwrap();
    job.active_pool = 2;
    clock.set(utc("2025-01-01T04:00:00Z") + lag);
    scheduler.tick(std::slice::from_ref(&job));

    assert_eq!(executor.taken(), []);
    let reasons: Vec<_> = skips(&store, "busy")
        .into_iter()
        .map(|skip| skip.0)
        .collect();
    assert_eq!(
        reasons,
        [
            SkipReason::AlreadyRunning,
            SkipReason::Capped,
            SkipReason::Paused
        ]
    );
}

fn queued_run(store: &RunStore, name: &str) -> String {
    let id = manual(store, name, "first", false);
    let queued = RunEvent::Skipped {
        reason: SkipReason::Capped,
        missed: None,
        queued: true,
    };
    let writer = store.writer(name).unwrap();
    writer.append(&id, &queued).unwrap();
    id
}

#[test]
fn ticks_start_queued_events_and_still_sweep_them_once_claimed() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let job = hourly("busy");
    let clock = FakeClock::at(Timestamp::now());
    let (mut scheduler, executor) = scheduler(&scratch, &clock);
    let id = queued_run(&store, "busy");
    scheduler.tick(std::slice::from_ref(&job));
    assert_eq!(*executor.1.lock().unwrap(), ["busy"]);

    let trigger = store.run("busy", &id).unwrap().trigger.unwrap();
    let claimed = RunEvent::Claimed {
        trigger,
        variables: Default::default(),
        concurrency_key: None,
    };
    let writer = store.writer("busy").unwrap();
    writer.append(&id, &claimed).unwrap();
    drop(writer);
    clock.set(Timestamp::now() + SignedDuration::from_mins(6));
    scheduler.tick(std::slice::from_ref(&job));

    let run = store.run("busy", &id).unwrap();
    assert_eq!(run.failure_reason, Some(FailureReason::StartTimeout));
    assert_eq!(executor.1.lock().unwrap().len(), 1);
}

#[test]
fn a_new_automation_never_fires_until_resumed() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let job = hourly("fresh");
    let clock = FakeClock::at(utc("2025-01-01T05:10:00Z"));
    let (mut scheduler, executor) = scheduler(&scratch, &clock);

    scheduler.tick(std::slice::from_ref(&job));

    assert_eq!(executor.taken(), []);
    assert_eq!(store.state("fresh").unwrap(), AutomationState::default());
    assert!(!scratch.0.join("automations/fresh").exists());
}

#[test]
fn realigns_a_pending_slot_the_schedule_no_longer_has() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let job = hourly("edited");
    let clock = FakeClock::at(utc("2025-01-01T01:45:00Z"));
    let (mut scheduler, executor) = scheduler(&scratch, &clock);
    for pending in [
        Some("2030-01-01T00:00:00Z"),
        Some("not a date"),
        Some("2025-01-01T01:30:00Z"),
        None,
    ] {
        let mut state = store.state("edited").unwrap();
        state.enabled = true;
        state.next_run_at = pending.map(str::to_string);
        store.writer("edited").unwrap().save_state(&state).unwrap();

        scheduler.tick(std::slice::from_ref(&job));

        assert_eq!(
            next_run_at(&store, "edited").as_deref(),
            Some("2025-01-01T02:00:00Z"),
            "{pending:?}"
        );
    }
    assert_eq!(executor.taken(), []);
    assert_eq!(runs(&store, "edited"), []);
}

#[test]
fn concurrent_ticks_claim_a_slot_once() {
    let scratch = Scratch::new();
    let job = Arc::new(hourly("shared"));
    resume(&scratch.store(), &job, utc("2025-01-01T00:30:00Z")).unwrap();
    let clock = FakeClock::at(utc("2025-01-01T01:00:00Z") + stagger("shared"));
    let barrier = Arc::new(Barrier::new(4));
    let executors: Vec<_> = (0..4)
        .map(|_| {
            let (mut scheduler, executor) = scheduler(&scratch, &clock);
            let (job, barrier) = (job.clone(), barrier.clone());
            let handle = thread::spawn(move || {
                barrier.wait();
                scheduler.tick(std::slice::from_ref(&job));
            });
            (handle, executor)
        })
        .collect();

    let fired: usize = executors
        .into_iter()
        .map(|(handle, executor)| {
            handle.join().unwrap();
            executor.taken().len()
        })
        .sum();
    assert_eq!(fired, 1);
    assert_eq!(runs(&scratch.store(), "shared").len(), 1);
}

#[test]
fn a_tick_that_loses_the_compare_and_set_leaves_the_slot_alone() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let job = hourly("raced");
    resume(&store, &job, utc("2025-01-01T00:30:00Z")).unwrap();
    let clock = FakeClock::at(utc("2025-01-01T01:00:00Z") + stagger("raced"));
    let (mut scheduler, executor) = scheduler(&scratch, &clock);
    let writer = store.writer("raced").unwrap();
    let ticking = thread::spawn(move || scheduler.tick(&[job]));
    thread::sleep(Duration::from_millis(300));

    let mut state = store.state("raced").unwrap();
    state.next_run_at = Some("2025-01-01T02:00:00Z".into());
    writer.save_state(&state).unwrap();
    drop(writer);
    ticking.join().unwrap();

    assert_eq!(executor.taken(), []);
    assert_eq!(runs(&store, "raced"), []);
}

#[test]
fn sweeps_runs_stuck_starting_or_past_their_deadline() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let mut job = hourly("sweep");
    job.schedule = None;
    let stuck = manual(&store, "sweep", "manual:stuck", false);
    let running = manual(&store, "sweep", "manual:running", false);
    store
        .writer("sweep")
        .unwrap()
        .append(&running, &RunEvent::Started)
        .unwrap();
    let corrupt = manual(&store, "sweep", "manual:corrupt", false);
    fs::write(
        scratch
            .0
            .join("automations/sweep/runs")
            .join(&corrupt)
            .join("events.jsonl"),
        "garbage\n",
    )
    .unwrap();
    let clock = FakeClock::at(SystemClock.now() + SignedDuration::from_mins(6));
    let (mut scheduler, _) = scheduler(&scratch, &clock);

    scheduler.tick(std::slice::from_ref(&job));
    let failure = |id: &str| store.run("sweep", id).unwrap().failure_reason;
    assert_eq!(failure(&stuck), Some(FailureReason::StartTimeout));
    assert_eq!(failure(&running), None);

    clock.set(SystemClock.now() + SignedDuration::from_hours(3));
    scheduler.tick(std::slice::from_ref(&job));
    assert_eq!(failure(&running), Some(FailureReason::Deadline));
    assert_eq!(store.state("sweep").unwrap().consecutive_failures, 2);
    scheduler.tick(std::slice::from_ref(&job));
    assert_eq!(store.state("sweep").unwrap().consecutive_failures, 2);
}

#[test]
fn time_waiting_for_an_agent_does_not_count_toward_the_deadline() {
    const HOUR_MS: u64 = 60 * 60 * 1000;
    let event = |at_ms: u64, event: serde_json::Value| -> LoggedEvent {
        let mut event = event;
        event["at_ms"] = at_ms.into();
        serde_json::from_value(event).unwrap()
    };
    let step = |status: &str| serde_json::json!({ "type": "step_status", "item": "routine", "step": "main", "attempt": 1, "status": status });
    let mut log = vec![
        event(
            0,
            serde_json::json!({ "type": "claimed", "source": "manual", "trigger_key": "manual:1" }),
        ),
        event(0, serde_json::json!({ "type": "started" })),
        event(
            0,
            serde_json::json!({ "type": "item_created", "item": "routine", "version": "1" }),
        ),
        event(
            0,
            serde_json::json!({ "type": "item_status", "item": "routine", "status": "active", "phase": "main" }),
        ),
        event(0, step("running")),
        event(
            HOUR_MS,
            serde_json::json!({ "type": "wait_armed", "item": "routine", "step": "main", "attempt": 1, "agent_out": "claude" }),
        ),
        event(HOUR_MS, step("waiting")),
    ];
    let deadline = SignedDuration::from_hours(2);
    let failure_at = |log: &[LoggedEvent], hours: u64| {
        let run = crate::store::events::reduce("r1", log.to_vec());
        let now = Timestamp::from_millisecond((hours * HOUR_MS) as i64).unwrap();
        let held = SignedDuration::from_millis(run.held_ms_at(hours * HOUR_MS) as i64);
        overdue(&run, deadline + held, now, true)
    };
    assert_eq!(failure_at(&log, 48), None);

    log.push(event(48 * HOUR_MS, step("running")));
    assert_eq!(failure_at(&log, 48), None);
    assert_eq!(failure_at(&log, 49), Some(FailureReason::Deadline));

    log.push(event(49 * HOUR_MS, step("succeeded")));
    let run = crate::store::events::reduce("r1", log.clone());
    assert_eq!(run.items[0].steps[0].elapsed_ms, 2 * HOUR_MS);

    log.push(event(
        50 * HOUR_MS,
        serde_json::json!({ "type": "failed", "reason": "step_failed" }),
    ));
    log.push(event(
        60 * HOUR_MS,
        serde_json::json!({ "type": "reopened" }),
    ));
    assert_eq!(failure_at(&log, 61), None);
    assert_eq!(failure_at(&log, 62), Some(FailureReason::Deadline));
}

#[test]
fn auto_pauses_after_three_failures_and_resume_skips_missed_slots() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let job = hourly("flaky");
    let now = utc("2030-01-01T00:30:00Z");
    resume(&store, &job, now).unwrap();
    for key in ["manual:1", "manual:2", "manual:3"] {
        manual(&store, "flaky", key, false);
    }
    manual(&store, "flaky", "test:1", true);
    let clock = FakeClock::at(now);
    let (mut scheduler, executor) = scheduler(&scratch, &clock);

    scheduler.tick(std::slice::from_ref(&job));
    let state = store.state("flaky").unwrap();
    assert_eq!(
        (
            state.enabled,
            state.pause_reason,
            state.consecutive_failures
        ),
        (false, Some(PauseReason::Auto), 3)
    );
    let toggle = state.last_toggle.unwrap();
    assert_eq!(
        (toggle.enabled, toggle.by, toggle.reason.as_deref()),
        (false, Actor::Auto, Some("3 consecutive failures"))
    );

    clock.set(utc("2030-01-01T05:10:00Z"));
    scheduler.tick(std::slice::from_ref(&job));
    assert_eq!(executor.taken(), []);
    let reasons: Vec<_> = skips(&store, "flaky")
        .into_iter()
        .map(|skip| skip.0)
        .collect();
    assert_eq!(reasons.len(), 2);
    assert!(reasons.contains(&SkipReason::Asleep) && reasons.contains(&SkipReason::Paused));

    resume(&store, &job, utc("2030-01-01T09:30:00Z")).unwrap();
    let state = store.state("flaky").unwrap();
    assert_eq!(
        (
            state.enabled,
            state.pause_reason,
            state.consecutive_failures
        ),
        (true, None, 0)
    );
    assert_eq!(state.next_run_at.as_deref(), Some("2030-01-01T10:00:00Z"));
}

#[test]
fn a_failing_automation_does_not_stop_the_others() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let (broken, healthy) = (hourly("broken"), hourly("healthy"));
    resume(&store, &healthy, utc("2025-01-01T00:30:00Z")).unwrap();
    fs::create_dir_all(scratch.0.join("automations/broken")).unwrap();
    fs::write(scratch.0.join("automations/broken/state.json"), "garbage").unwrap();
    let clock = FakeClock::at(utc("2025-01-01T01:00:00Z") + stagger("healthy"));
    let (mut scheduler, executor) = scheduler(&scratch, &clock);

    scheduler.tick(&[broken, healthy]);

    assert_eq!(executor.taken()[0].automation, "healthy");
}

/// Owns every run it is asked about, as an executor still creating the run's task.
struct BusyExecutor;

impl Executor for BusyExecutor {
    fn execute(&self, _: RunRequest, _: Option<Value>) {}

    fn owns(&self, _: &str) -> bool {
        true
    }
}

#[test]
fn a_run_its_executor_is_still_starting_only_fails_at_its_deadline() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let mut job = hourly("slow");
    job.schedule = None;
    let starting = manual(&store, "slow", "manual:slow", false);
    let clock = FakeClock::at(SystemClock.now() + SignedDuration::from_mins(30));
    let mut scheduler = Scheduler::new(scratch.store(), clock.clone(), Arc::new(BusyExecutor));
    BusyExecutor.execute(scheduler_request(), None);

    scheduler.tick(std::slice::from_ref(&job));
    assert_eq!(
        store.run("slow", &starting).unwrap().status,
        RunStatus::Starting
    );

    clock.set(SystemClock.now() + SignedDuration::from_hours(3));
    scheduler.tick(std::slice::from_ref(&job));
    let run = store.run("slow", &starting).unwrap();
    assert_eq!(run.failure_reason, Some(FailureReason::Deadline));
}

#[test]
fn an_event_its_executor_cannot_start_stays_queued() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let id = queued_run(&store, "busy");
    let clock = FakeClock::at(SystemClock.now() + SignedDuration::from_hours(3));
    let mut scheduler = Scheduler::new(scratch.store(), clock, Arc::new(BusyExecutor));

    scheduler.tick(&[hourly("busy")]);

    let run = store.run("busy", &id).unwrap();
    assert_eq!(run.status, RunStatus::Queued);
}

fn scheduler_request() -> RunRequest {
    RunRequest {
        automation: "slow".into(),
        run_id: "1700000000000-abcdef12".into(),
        definition_hash: "hash".into(),
        scheduled_for: utc("2025-01-01T00:00:00Z"),
        fired_at: utc("2025-01-01T00:00:00Z"),
        test: false,
    }
}

#[test]
fn runs_an_earlier_process_left_active_end_interrupted_without_counting() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let starting = manual(&store, "quit", "manual:starting", false);
    let running = manual(&store, "quit", "manual:running", false);
    let done = manual(&store, "quit", "manual:done", false);
    let writer = store.writer("quit").unwrap();
    writer.append(&running, &RunEvent::Started).unwrap();
    for (item, status) in [
        ("queued", ItemStatus::Queued),
        ("active", ItemStatus::Active),
        ("waiting", ItemStatus::Waiting),
        ("completed", ItemStatus::Completed),
    ] {
        let created = RunEvent::ItemCreated {
            item: item.into(),
            version: "1".into(),
            title: None,
            data: Default::default(),
        };
        writer.append(&done, &created).unwrap();
        let moved = RunEvent::ItemStatus {
            item: item.into(),
            status,
            phase: Some("fix".into()),
            stage: None,
            cause: None,
            counter: None,
        };
        writer.append(&done, &moved).unwrap();
    }
    let completed = RunEvent::Completed {
        outcome: RunOutcome::Dispatched,
    };
    writer.append(&done, &completed).unwrap();
    drop(writer);
    let clock = FakeClock::at(SystemClock.now() + SignedDuration::from_secs(1));
    let (mut scheduler, _) = scheduler(&scratch, &clock);

    scheduler.recover_interrupted(&[hourly("Not A Name"), hourly("quit"), hourly("never-ran")]);
    let status = |id: &str| store.run("quit", id).unwrap().status;
    for id in [&starting, &running] {
        let run = store.run("quit", id).unwrap();
        assert_eq!(run.failure_reason, Some(FailureReason::Interrupted));
    }
    assert_eq!(status(&done), RunStatus::Completed);
    let items: Vec<_> = store
        .run("quit", &done)
        .unwrap()
        .items
        .into_iter()
        .map(|item| (item.id, item.status, item.cause, item.phase))
        .collect();
    let interrupted = |id: &str| {
        (
            id.to_string(),
            ItemStatus::Failed,
            Some("interrupted".to_string()),
            Some("fix".to_string()),
        )
    };
    assert_eq!(
        items,
        [
            interrupted("queued"),
            interrupted("active"),
            (
                "waiting".into(),
                ItemStatus::Waiting,
                None,
                Some("fix".into())
            ),
            (
                "completed".into(),
                ItemStatus::Completed,
                None,
                Some("fix".into())
            ),
        ]
    );
    assert!(!scratch.0.join("automations").join("never-ran").exists());
    assert_eq!(store.state("quit").unwrap().consecutive_failures, 0);
}

#[test]
fn runs_started_or_reopened_before_the_recovery_reads_them_are_not_interrupted() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let reopened = manual(&store, "quit", "manual:reopened", false);
    let failed = RunEvent::Failed {
        reason: FailureReason::StepFailed,
    };
    let append = |event| {
        let writer = store.writer("quit").unwrap();
        writer.append(&reopened, event).unwrap();
    };
    append(&failed);
    thread::sleep(Duration::from_millis(5));
    let clock = FakeClock::at(SystemClock.now());
    let (mut scheduler, _) = scheduler(&scratch, &clock);
    let started = manual(&store, "quit", "manual:started", false);
    append(&RunEvent::Reopened);
    clock.set(SystemClock.now() + SignedDuration::from_secs(1));

    scheduler.recover_interrupted(&[hourly("quit")]);

    let status = |id: &str| store.run("quit", id).unwrap().status;
    assert_eq!(status(&started), RunStatus::Starting);
    assert_eq!(status(&reopened), RunStatus::Running);
}

#[test]
fn stagger_is_stable_and_bounded_per_automation() {
    assert_eq!(stagger("daily"), stagger("daily"));
    assert_ne!(stagger("daily"), stagger("weekly"));
    for name in ["a", "b", "c", "daily", "weekly"] {
        assert!(stagger(name) <= SignedDuration::from_secs(MAX_STAGGER_SECS as i64));
    }
}

fn app(data_dir: &Path, automations_dir: &Path) -> App<MockRuntime> {
    app_with_agents(data_dir, automations_dir, AgentCatalog::new(missing_agents))
}

fn app_with_agents(
    data_dir: &Path,
    automations_dir: &Path,
    agents: AgentCatalog,
) -> App<MockRuntime> {
    fs::write(
        data_dir.join("store.json"),
        json!({
            "automationsDir": automations_dir,
            "workspaces": [{
                "id": "w1",
                "name": "Acme",
                "repos": [{ "id": "r1", "name": "api" }]
            }]
        })
        .to_string(),
    )
    .unwrap();
    let mut context = mock_context(noop_assets());
    context.config_mut().identifier = data_dir.to_string_lossy().into_owned();
    mock_builder().manage(agents).build(context).unwrap()
}

struct ChannelExecutor(Mutex<mpsc::Sender<RunRequest>>);

impl Executor for ChannelExecutor {
    fn execute(&self, request: RunRequest, _: Option<Value>) {
        let _ = self.0.lock().unwrap().send(request);
    }
}

fn demo_definition(scratch: &Scratch) -> PathBuf {
    let automations = scratch.0.join("definitions");
    fs::create_dir_all(automations.join("demo")).unwrap();
    fs::write(
        automations.join("demo/AUTOMATION.md"),
        "---\nschema: 1\nname: demo\ntarget:\n  workspace: Acme\n  repos: [api]\nagent: { id: claude }\ntrigger:\n  schedule: { cron: '*/15 * * * *', tz: UTC }\n---\nDo the work.",
    )
    .unwrap();
    automations
}

struct TickedExecutor(Mutex<mpsc::Sender<()>>);

impl Executor for TickedExecutor {
    fn execute(&self, _: RunRequest, _: Option<Value>) {}

    fn wake_waiting(&self) {
        let _ = self.0.lock().unwrap().send(());
    }
}

#[test]
fn a_run_started_while_the_app_loads_the_definitions_is_not_interrupted() {
    let scratch = Scratch::new();
    let automations = demo_definition(&scratch);
    let store = scratch.store();
    let left_active = manual(&store, "demo", "manual:left", false);
    thread::sleep(Duration::from_millis(5));
    let loading = scratch.store();
    let agents = AgentCatalog::new(move || {
        manual(&loading, "demo", "manual:loading", false);
        thread::sleep(Duration::from_millis(5));
        missing_agents()
    });
    let app = app_with_agents(&scratch.0, &automations, agents);
    let (sender, ticked) = mpsc::channel();
    let executor = Arc::new(TickedExecutor(Mutex::new(sender)));
    executor.execute(scheduler_request(), None);

    start_scheduler(app.handle().clone(), executor).unwrap();

    ticked.recv_timeout(Duration::from_secs(20)).unwrap();
    let left_active = store.run("demo", &left_active).unwrap();
    assert_eq!(left_active.failure_reason, Some(FailureReason::Interrupted));
    let started = manual(&store, "demo", "manual:loading", false);
    let started = store.run("demo", &started).unwrap();
    assert_eq!(started.status, RunStatus::Starting);
}

#[test]
fn the_app_scheduler_fires_due_slots_of_loaded_definitions() {
    let scratch = Scratch::new();
    let automations = demo_definition(&scratch);
    let app = app(&scratch.0, &automations);
    let store = scratch.store();
    let mut state = AutomationState {
        enabled: true,
        pause_reason: None,
        ..AutomationState::default()
    };
    let past = SystemClock.now() - SignedDuration::from_hours(1);
    state.next_run_at = Some(rfc3339(
        past - SignedDuration::from_mins(i64::from(past.to_zoned(TimeZone::UTC).minute() % 15)),
    ));
    store.writer("demo").unwrap().save_state(&state).unwrap();
    let (sender, receiver) = mpsc::channel();

    start_scheduler(
        app.handle().clone(),
        Arc::new(ChannelExecutor(Mutex::new(sender))),
    )
    .unwrap();

    let request = receiver.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(request.automation, "demo");
    assert!(request.scheduled_for <= request.fired_at);
}

#[test]
fn the_app_scheduler_survives_an_unreadable_automations_directory() {
    let scratch = Scratch::new();
    let not_a_dir = scratch.0.join("file");
    fs::write(&not_a_dir, "").unwrap();
    let app = app(&scratch.0, &not_a_dir);

    assert!(scheduled(app.handle(), &scratch.store()).is_empty());
}

#[derive(Default)]
struct ResumingExecutor(Mutex<Vec<(String, Vec<String>)>>, Mutex<Vec<String>>);

impl Executor for ResumingExecutor {
    fn execute(&self, _: RunRequest, _: Option<Value>) {}

    fn resume(&self, request: RunRequest, items: Vec<String>) -> bool {
        assert_eq!(request.definition_hash, "hash");
        self.0.lock().unwrap().push((request.run_id, items));
        true
    }

    fn refill(&self, automation: &str) {
        self.1.lock().unwrap().push(automation.to_string());
    }
}

/// A run pinned to `hash` whose items moved to `active`, then were quit `quits` times each.
fn quit_run(
    store: &RunStore,
    key: &str,
    hash: &str,
    items: &[(&str, usize)],
    routine: bool,
) -> String {
    let trigger = RunTrigger {
        source: RunSource::Schedule,
        trigger_key: key.into(),
        scheduled_for: (key == "routine").then(|| "2026-11-03T10:00:00Z".into()),
        definition_hash: Some(hash.into()),
        test: false,
        task_id: None,
    };
    let Claim::Created(id) = store.writer("quit").unwrap().claim(trigger).unwrap() else {
        panic!("expected a new run");
    };
    let writer = store.writer("quit").unwrap();
    writer.append(&id, &RunEvent::Started).unwrap();
    for (item, quits) in items {
        let created = RunEvent::ItemCreated {
            item: (*item).into(),
            version: "1".into(),
            title: None,
            data: Default::default(),
        };
        writer.append(&id, &created).unwrap();
        let moved = RunEvent::ItemStatus {
            item: (*item).into(),
            status: ItemStatus::Active,
            phase: Some("fix".into()),
            stage: None,
            cause: None,
            counter: None,
        };
        writer.append(&id, &moved).unwrap();
        for _ in 0..*quits {
            let quit = RunEvent::ItemInterrupted {
                item: (*item).into(),
            };
            writer.append(&id, &quit).unwrap();
        }
    }
    if routine {
        writer.append(&id, &RunEvent::Interrupted).unwrap();
    } else {
        let completed = RunEvent::Completed {
            outcome: RunOutcome::Dispatched,
        };
        writer.append(&id, &completed).unwrap();
    }
    id
}

#[test]
fn items_the_app_quit_while_driving_resume_and_the_rest_end_interrupted() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let routine = quit_run(&store, "routine", "hash", &[("routine", 1)], true);
    let crashed = quit_run(&store, "crashed", "hash", &[("routine", 0)], true);
    let campaign = quit_run(
        &store,
        "campaign",
        "hash",
        &[("quit", 2), ("crashed", 0), ("looping", 4)],
        false,
    );
    let changed = quit_run(&store, "changed", "other", &[("quit", 1)], false);
    let executor = Arc::new(ResumingExecutor::default());
    executor.execute(scheduler_request(), None);
    let clock = FakeClock::at(SystemClock.now() + SignedDuration::from_secs(1));
    let mut scheduler = Scheduler::new(scratch.store(), clock, executor.clone());

    scheduler.recover_interrupted(&[hourly("quit")]);

    let mut resumed = executor.0.lock().unwrap().clone();
    resumed.sort();
    assert_eq!(
        resumed,
        [
            (routine.clone(), vec!["routine".to_string()]),
            (campaign.clone(), vec!["quit".to_string()]),
        ]
    );
    let run = |id: &str| store.run("quit", id).unwrap();
    assert_eq!(run(&routine).status, RunStatus::Interrupted);
    assert_eq!(
        run(&crashed).failure_reason,
        Some(FailureReason::Interrupted)
    );
    let statuses = |id: &str| {
        run(id)
            .items
            .into_iter()
            .map(|item| (item.id, item.status))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        statuses(&campaign),
        [
            ("quit".into(), ItemStatus::Active),
            ("crashed".into(), ItemStatus::Failed),
            ("looping".into(), ItemStatus::Failed),
        ]
    );
    assert_eq!(statuses(&changed), [("quit".into(), ItemStatus::Failed)]);
}

#[test]
fn a_handed_back_item_the_app_quit_while_driving_resumes_even_if_its_definition_changed() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let campaign = quit_run(&store, "campaign", "hash", &[("quit", 0)], false);
    let writer = store.writer("quit").unwrap();
    let moved = |status, cause: Option<&str>| RunEvent::ItemStatus {
        item: "quit".into(),
        status,
        phase: Some("fix".into()),
        stage: None,
        cause: cause.map(String::from),
        counter: None,
    };
    let handed_back = RunEvent::ItemHandedBack {
        item: "quit".into(),
        note: None,
        by: Actor::User,
        awaiting_slot: false,
    };
    let quit = RunEvent::ItemInterrupted {
        item: "quit".into(),
    };
    for event in [
        moved(ItemStatus::Paused, Some("human_takeover")),
        handed_back,
        moved(ItemStatus::Active, None),
        quit,
    ] {
        writer.append(&campaign, &event).unwrap();
    }
    drop(writer);
    let executor = Arc::new(ResumingExecutor::default());
    let clock = FakeClock::at(SystemClock.now() + SignedDuration::from_secs(1));
    let mut scheduler = Scheduler::new(scratch.store(), clock, executor.clone());
    let edited = Automation {
        definition_hash: "edited".into(),
        ..hourly("quit")
    };

    scheduler.recover_interrupted(&[edited]);

    assert_eq!(
        *executor.0.lock().unwrap(),
        [(campaign, vec!["quit".to_string()])]
    );
}

#[test]
fn an_executor_that_cannot_resume_ends_the_quit_items_as_interrupted() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let routine = quit_run(&store, "routine", "hash", &[("routine", 1)], true);
    let campaign = quit_run(&store, "campaign", "hash", &[("quit", 1)], false);
    let before_first_item = quit_run(&store, "before-first-item", "hash", &[], true);
    let clock = FakeClock::at(SystemClock.now() + SignedDuration::from_secs(1));
    let (mut scheduler, executor) = scheduler(&scratch, &clock);
    executor.quit();
    executor.inbox_changed("demo");

    scheduler.recover_interrupted(&[hourly("quit")]);

    for run in [&routine, &before_first_item] {
        let run = store.run("quit", run).unwrap();
        assert_eq!(run.failure_reason, Some(FailureReason::Interrupted));
    }
    let item = &store.run("quit", &campaign).unwrap().items[0];
    assert_eq!(
        (item.status, item.cause.as_deref()),
        (ItemStatus::Failed, Some("interrupted"))
    );
}

#[test]
fn retried_items_awaiting_a_slot_stay_queued_at_start_and_take_one_that_is_free() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let campaign = quit_run(
        &store,
        "campaign",
        "hash",
        &[("quit", 1), ("retried", 0)],
        false,
    );
    let writer = store.writer("quit").unwrap();
    let blocked = RunEvent::ItemStatus {
        item: "retried".into(),
        status: ItemStatus::Blocked,
        phase: Some("fix".into()),
        stage: None,
        cause: None,
        counter: None,
    };
    writer.append(&campaign, &blocked).unwrap();
    let retried = RunEvent::ItemRetried {
        item: "retried".into(),
        step: "fix".into(),
        definition_hash: "hash".into(),
        by: Actor::Cli,
        reset_counter: None,
        reset_active_time: false,
        reset_cost: false,
        awaiting_slot: true,
    };
    writer.append(&campaign, &retried).unwrap();
    drop(writer);
    let executor = Arc::new(ResumingExecutor::default());
    let clock = FakeClock::at(SystemClock.now() + SignedDuration::from_secs(1));
    let mut scheduler = Scheduler::new(scratch.store(), clock, executor.clone());

    scheduler.recover_interrupted(&[hourly("quit"), hourly("idle")]);

    assert_eq!(
        *executor.0.lock().unwrap(),
        [(campaign.clone(), vec!["quit".to_string()])]
    );
    assert_eq!(*executor.1.lock().unwrap(), ["quit"]);
    let run = store.run("quit", &campaign).unwrap();
    let item = &run.items[1];
    assert_eq!(
        (item.status, item.cause.as_deref()),
        (ItemStatus::Queued, Some(AWAITING_SLOT))
    );
}

fn stopping(stop: &str) -> Automation {
    Automation {
        completion: Completion {
            stop_after: Some(definition::StopAfter::Instant(stop.into())),
            ..Completion::default()
        },
        ..hourly("stopping")
    }
}

#[test]
fn a_tick_past_stop_after_pauses_without_waiting_for_a_slot() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let job = stopping("2030-01-01T00:40:00Z");
    resume(&store, &job, utc("2030-01-01T00:30:00Z")).unwrap();
    let clock = FakeClock::at(utc("2030-01-01T00:39:00Z"));
    let (mut scheduler, executor) = scheduler(&scratch, &clock);

    scheduler.tick(std::slice::from_ref(&job));
    assert!(store.state("stopping").unwrap().enabled);

    clock.set(utc("2030-01-01T00:40:00Z"));
    scheduler.tick(std::slice::from_ref(&job));
    let state = store.state("stopping").unwrap();
    assert_eq!(
        (state.enabled, state.pause_reason),
        (false, Some(PauseReason::StopAfter))
    );
    assert!(runs(&store, "stopping").is_empty());
    assert_eq!(executor.taken(), []);
}

#[test]
fn a_slot_due_before_stop_after_does_not_fire_past_it() {
    let scratch = Scratch::new();
    let store = scratch.store();
    let job = stopping("2030-01-01T01:30:00Z");
    resume(&store, &job, utc("2030-01-01T00:30:00Z")).unwrap();
    let clock = FakeClock::at(utc("2030-01-01T01:45:00Z"));
    let (mut scheduler, executor) = scheduler(&scratch, &clock);

    scheduler.tick(std::slice::from_ref(&job));

    assert_eq!(executor.taken(), []);
    assert_eq!(skips(&store, "stopping"), [(SkipReason::Paused, None)]);
}
