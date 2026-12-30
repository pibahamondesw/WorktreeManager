use serde_json::Map;
use std::sync::Mutex;
use wtm_base::test_support::write_executable;

use super::*;
use crate::actions::linear::Issue;
use crate::definition::{Capacity, Step, StepKind, TaskCreateEffect, Transition};
use crate::store::events::{reduce, LoggedEvent, StepEffect, StepStatus};
use wtm_base::agent_session::BlockKind;
use wtm_base::git::git_command;
use wtm_base::process::tail;
use wtm_base::service::{Service, ServiceError, ServiceFailure};

mod task_create;

const ITEM: &str = "routine";

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "wtm-publish-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(fs::canonicalize(dir).unwrap())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct FakeForge {
    head: String,
    remote_head: Option<String>,
    /// What reading `origin` fails with, once it has answered `remote_answers` times.
    remote_error: Option<ServiceError>,
    remote_answers: usize,
    push_error: Option<ServiceError>,
    /// What every call about a PR fails with.
    pr_error: Option<ServiceError>,
    /// What GitHub's check fails with.
    out: Option<ServiceError>,
    fast_forward_error: Option<String>,
    pr: Mutex<Option<PullRequest>>,
    commented: Vec<String>,
    dirty: Vec<String>,
    calls: Mutex<Vec<String>>,
}

impl FakeForge {
    fn with_pr(draft: bool) -> Self {
        Self {
            pr: Mutex::new(Some(pull_request(draft))),
            ..Self::at("abc")
        }
    }

    fn at(head: &str) -> Self {
        Self {
            head: head.into(),
            ..Self::default()
        }
    }

    fn call(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

fn pull_request(draft: bool) -> PullRequest {
    PullRequest {
        number: 7,
        url: "https://github.com/o/r/pull/7".into(),
        title: "Old".into(),
        body: "Old body".into(),
        draft,
    }
}

impl Forge for FakeForge {
    fn check(&self) -> Result<(), ServiceError> {
        self.call("check".into());
        self.out.clone().map_or(Ok(()), Err)
    }

    fn head(&self, _: &Path) -> Result<String, String> {
        Ok(self.head.clone())
    }

    fn remote_head(&self, _: &Path, branch: &str) -> Result<Option<String>, ServiceError> {
        let call = format!("remote_head {branch}");
        self.call(call.clone());
        let asked = self.calls().iter().filter(|made| **made == call).count();
        match &self.remote_error {
            Some(error) if asked > self.remote_answers => Err(error.clone()),
            _ => Ok(self.remote_head.clone()),
        }
    }

    fn push(
        &self,
        worktree: &Path,
        branch: &str,
        lease: Option<&str>,
        env: &[(String, String)],
        timeout: Duration,
    ) -> Result<(), ServiceError> {
        let env: String = env
            .iter()
            .map(|(key, value)| format!(" {key}={value}"))
            .collect();
        let lease = lease.map_or(String::new(), |lease| format!(" lease={lease}"));
        self.call(format!(
            "push {} {branch} {}{lease}{env}",
            worktree.display(),
            timeout.as_secs()
        ));
        self.push_error.clone().map_or(Ok(()), Err)
    }

    fn fast_forward(&self, worktree: &Path, branch: &str) -> Result<(), String> {
        self.call(format!("fast_forward {} {branch}", worktree.display()));
        self.fast_forward_error.clone().map_or(Ok(()), Err)
    }

    fn last_subject(&self, _: &Path) -> Result<String, String> {
        Ok("Fix the offenses".into())
    }

    fn dirty_paths(&self, worktree: &Path) -> Result<Vec<String>, String> {
        self.call(format!("dirty {}", worktree.display()));
        Ok(self.dirty.clone())
    }

    fn open_pull_request(
        &self,
        _: &Path,
        branch: &str,
    ) -> Result<Option<PullRequest>, ServiceError> {
        self.call(format!("open {branch}"));
        if let Some(error) = &self.pr_error {
            return Err(error.clone());
        }
        Ok(self.pr.lock().unwrap().clone())
    }

    fn create_pull_request(
        &self,
        _: &Path,
        new: &NewPullRequest,
    ) -> Result<PullRequest, ServiceError> {
        self.call(format!("create {new:?}"));
        Ok(pull_request(new.draft))
    }

    fn edit_pull_request(
        &self,
        _: &Path,
        number: u64,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Result<(), ServiceError> {
        self.call(format!("edit {number} {title:?} {body:?}"));
        Ok(())
    }

    fn set_draft(&self, _: &Path, number: u64, draft: bool) -> Result<(), ServiceError> {
        self.call(format!("draft {number} {draft}"));
        Ok(())
    }

    fn has_comment(&self, _: &Path, _: u64, marker: &str) -> Result<bool, ServiceError> {
        Ok(self
            .commented
            .iter()
            .any(|comment| comment.contains(marker)))
    }

    fn comment(&self, _: &Path, number: u64, body: &str) -> Result<(), ServiceError> {
        self.call(format!("comment {number} {body}"));
        Ok(())
    }
}

type Answer = Box<dyn Fn(&str, &Value) -> Value + Send + Sync>;

struct FakeBridge {
    answer: Answer,
    calls: Mutex<Vec<(String, Value)>>,
}

impl FakeBridge {
    fn answering(answer: impl Fn(&str, &Value) -> Value + Send + Sync + 'static) -> Self {
        Self {
            answer: Box::new(answer),
            calls: Mutex::default(),
        }
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }
}

impl OperationsBridge for FakeBridge {
    fn call(&self, method: &str, params: Value) -> Value {
        let response = (self.answer)(method, &params);
        self.calls.lock().unwrap().push((method.into(), params));
        response
    }
}

fn ok(data: Value) -> Value {
    json!({ "ok": true, "data": data, "warnings": [] })
}

fn failure(code: &str) -> Value {
    json!({ "ok": false, "error": { "code": code, "message": format!("{code} happened") } })
}

fn silent() -> FakeBridge {
    FakeBridge::answering(|method, _| panic!("unexpected call to {method}"))
}

fn step(effects: Vec<Effect>) -> Step {
    Step {
        id: "publish".into(),
        label: "publish".into(),
        next: None,
        on_fail: Transition::Fail,
        on_noop: Default::default(),
        timeout_secs: Some(90),
        capacity: Capacity::Hold,
        uses: Vec::new(),
        task: Default::default(),
        defines_item: false,
        kind: StepKind::Publish(effects),
    }
}

fn task(worktree: &Path) -> ResolvedTask {
    ResolvedTask {
        id: "t1".into(),
        branch: "wtm/demo/1".into(),
        folders: vec![worktree.to_string_lossy().into_owned()],
        repo_ids: vec!["r1".into()],
        linear_issue_id: None,
    }
}

fn allowing(verbs: &[Verb]) -> Authorization {
    Authorization {
        allow: verbs.to_vec(),
        deny: Vec::new(),
        caps: BTreeMap::new(),
    }
}

fn tracker() -> LinearTracker {
    LinearTracker {
        team: "ENG".into(),
        project: Some("Lint".into()),
        assignee: "me".into(),
        labels: vec!["Code quality".into()],
        milestone: None,
        title: "Lint: {item.id}".into(),
        marker: "lint:{item.id}".into(),
        states: BTreeMap::from([("review".into(), "In Review".into())]),
    }
}

fn pr_effect(title: Option<&str>) -> PullRequestEffect {
    PullRequestEffect {
        repo: "r1".into(),
        title: title.map(String::from),
        body_template: None,
        lang: None,
        draft: None,
        assignee: None,
    }
}

struct Run {
    worktree: TempDir,
    folder: TempDir,
    authorization: Authorization,
    tracker: Option<LinearTracker>,
    staged: bool,
    stale: Vec<String>,
    bases: BTreeMap<String, String>,
    lease_env: Vec<(String, String)>,
    pushed: Vec<String>,
    published: Vec<(&'static str, String)>,
    chats: Vec<String>,
    done: usize,
    variables: Vec<(String, String)>,
    missing_task: Option<String>,
    /// A step without a task, which works in a scratch directory.
    taskless: bool,
    /// What the last `publish` recorded.
    recorded: std::cell::RefCell<Vec<RunEvent>>,
}

impl Run {
    fn allowing(verbs: &[Verb]) -> Self {
        Self {
            worktree: TempDir::new("worktree"),
            folder: TempDir::new("folder"),
            authorization: allowing(verbs),
            tracker: Some(tracker()),
            staged: false,
            stale: Vec::new(),
            bases: BTreeMap::new(),
            lease_env: Vec::new(),
            pushed: Vec::new(),
            published: Vec::new(),
            chats: Vec::new(),
            done: 0,
            variables: Vec::new(),
            missing_task: None,
            taskless: false,
            recorded: Default::default(),
        }
    }

    fn all() -> Self {
        Self::allowing(&Verb::ALL)
    }

    fn publish(
        &self,
        publisher: &mut Publisher,
        attempt: u32,
        effects: Vec<Effect>,
    ) -> (StepReport, Vec<StepEffect>) {
        let (published, recorded) = self.try_publish(publisher, attempt, effects);
        (published.unwrap(), recorded)
    }

    fn try_publish(
        &self,
        publisher: &mut Publisher,
        attempt: u32,
        effects: Vec<Effect>,
    ) -> (Result<StepReport, Box<ServiceOut>>, Vec<StepEffect>) {
        let step = step(effects.clone());
        let request = StepRequest {
            item: ITEM,
            step: &step,
            attempt,
            stage: None,
            active_time_left: Duration::from_secs(60),
        };
        let task = if self.taskless {
            ResolvedTask::scratch(&self.worktree.0)
        } else {
            task(&self.worktree.0)
        };
        let mut variables = vec![
            ("automation".to_string(), "demo".to_string()),
            ("item.id".to_string(), ITEM.to_string()),
            ("task.id".to_string(), task.id.clone()),
            ("task.branch".to_string(), task.branch.clone()),
        ];
        variables.extend(self.variables.iter().cloned());
        let stale_receipts = |repo: &str| match repo {
            "broken" => Err("receipts unreadable".to_string()),
            _ => Ok(self.stale.clone()),
        };
        let repo_names = BTreeMap::from([("r1".to_string(), "api".to_string())]);
        let scope = PublishScope {
            automation: "demo",
            run_id: "20261103-1",
            workspace_id: "w1",
            folder: &self.folder.0,
            task: &task,
            missing_task: self.missing_task.as_deref(),
            repo_names: &repo_names,
            bases: &self.bases,
            tracker: self.tracker.as_ref(),
            authorization: &self.authorization,
            staged: self.staged,
            variables: &variables,
            stale_receipts: &stale_receipts,
            lease_env: &self.lease_env,
            pushed: &self.pushed,
            published: &self.published,
            chats: &self.chats,
            done: self.done,
        };
        let mut recorded = Vec::new();
        let report = publisher.publish(&request, &effects, &scope, &mut |events| {
            recorded.extend(events);
            Ok(())
        });
        let mut events = vec![
            RunEvent::ItemCreated {
                item: ITEM.into(),
                version: "1".into(),
                title: None,
                data: Default::default(),
            },
            RunEvent::StepStatus {
                item: ITEM.into(),
                step: "publish".into(),
                attempt,
                status: StepStatus::Running,
                process_end: None,
                exit_code: None,
                outcome: None,
                stage: None,
                verdict: None,
                cause: None,
                head: None,
            },
        ];
        *self.recorded.borrow_mut() = recorded.clone();
        events.extend(recorded);
        let run = reduce(
            "run",
            events
                .into_iter()
                .map(|event| LoggedEvent { at_ms: 0, event }),
        );
        (report, run.items[0].steps[0].effects.clone())
    }
}

fn publisher(forge: &Arc<FakeForge>, bridge: &Arc<FakeBridge>) -> Publisher {
    publisher_with(forge, bridge, &Arc::default())
}

fn publisher_with(
    forge: &Arc<FakeForge>,
    bridge: &Arc<FakeBridge>,
    linear: &Arc<FakeLinear>,
) -> Publisher {
    Publisher::new(forge.clone(), bridge.clone(), linear.clone())
}

#[derive(Default)]
struct FakeLinear {
    /// What Linear's check fails with.
    out: Option<ServiceError>,
    /// The workspaces it was checked for.
    checked: Mutex<Vec<String>>,
}

impl FakeLinear {
    fn out(failure: ServiceFailure) -> Self {
        let error = ServiceError::new(Service::Linear, failure, format!("{failure:?}"));
        Self {
            out: Some(error),
            ..Self::default()
        }
    }

    fn checked(&self) -> Vec<String> {
        self.checked.lock().unwrap().clone()
    }
}

impl LinearSearch for FakeLinear {
    fn issues_matching(
        &self,
        workspace_id: &str,
        _: &Map<String, Value>,
        _: u64,
    ) -> Result<Vec<Issue>, ServiceError> {
        self.checked.lock().unwrap().push(workspace_id.into());
        self.out.clone().map_or(Ok(Vec::new()), Err)
    }
}

fn statuses(effects: &[StepEffect]) -> Vec<EffectStatus> {
    effects.iter().map(|effect| effect.status).collect()
}

fn push() -> Effect {
    Effect::GitPush {
        repo: "r1".into(),
        force_with_lease: false,
    }
}

#[test]
fn effects_whose_verb_is_not_allowed_or_is_denied_block_the_item() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(silent());
    let mut run = Run::allowing(&[Verb::Push]);
    let (report, effects) = run.publish(
        &mut publisher(&forge, &bridge),
        1,
        vec![Effect::TaskCreate(TaskCreateEffect::default())],
    );
    assert_eq!(report.verdict, Some(Verdict::Blocked));
    assert_eq!(report.cause.as_deref(), Some("unauthorized:task_create"));
    assert_eq!(statuses(&effects), [EffectStatus::Denied]);

    run.authorization.deny = vec![Verb::Push];
    let (report, effects) = run.publish(&mut publisher(&forge, &bridge), 1, vec![push()]);
    assert_eq!(report.cause.as_deref(), Some("unauthorized:push"));
    assert_eq!(effects[0].detail.as_deref(), Some("push is not allowed"));
    assert!(forge.calls().is_empty());
}

#[test]
fn caps_count_the_effects_each_verb_ran_for_the_item() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(silent());
    let mut run = Run::allowing(&[Verb::Push]);
    run.authorization.caps = BTreeMap::from([(Verb::Push, 2)]);
    let mut publisher = publisher(&forge, &bridge);

    let (report, _) = run.publish(&mut publisher, 1, vec![push(), push()]);
    assert_eq!(report.outcome, StepOutcome::Success);
    let (report, effects) = run.publish(&mut publisher, 2, vec![push()]);

    assert_eq!(report.verdict, Some(Verdict::Blocked));
    assert_eq!(report.cause.as_deref(), Some("cap:push"));
    assert_eq!(effects[0].status, EffectStatus::Capped);
    assert_eq!(effects[0].detail.as_deref(), Some("2 per item reached"));
}

#[test]
fn the_log_gives_each_verb_the_effects_the_item_executed_or_staged() {
    let recorded = |item: &str, effect: &str, status| RunEvent::EffectRecorded {
        item: item.into(),
        step: "publish".into(),
        attempt: 1,
        effect: effect.into(),
        status,
        detail: None,
        reference: None,
        warnings: Vec::new(),
        output: None,
    };
    let events = [
        recorded(ITEM, "linear.upsert", EffectStatus::Executed),
        recorded(ITEM, "linear.state", EffectStatus::Staged),
        recorded(ITEM, "git.push", EffectStatus::Executed),
        recorded(ITEM, "git.push", EffectStatus::Reconciled),
        recorded(ITEM, "git.push", EffectStatus::Failed),
        recorded(ITEM, "git.push", EffectStatus::Capped),
        recorded(ITEM, "later.effect", EffectStatus::Executed),
        recorded("other", "git.push", EffectStatus::Executed),
    ];

    assert_eq!(
        effect_counts(&events, ITEM),
        BTreeMap::from([(Verb::Push, 1), (Verb::LinearWrite, 2)])
    );
}

#[test]
fn reconciled_effects_do_not_count_toward_the_cap() {
    let forge = Arc::new(FakeForge {
        remote_head: Some("abc".into()),
        ..FakeForge::at("abc")
    });
    let bridge = Arc::new(silent());
    let mut run = Run::allowing(&[Verb::Push]);
    run.authorization.caps = BTreeMap::from([(Verb::Push, 1)]);

    let (report, effects) = run.publish(&mut publisher(&forge, &bridge), 1, vec![push(), push()]);

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(statuses(&effects), [EffectStatus::Reconciled; 2]);
    assert_eq!(effects[0].reference.as_deref(), Some("abc"));
}

/// A run whose item, on being resumed, already used the only `verb` its cap allows.
fn at_its_cap(verb: Verb, forge: FakeForge) -> (Run, Arc<FakeForge>, Publisher) {
    let mut run = Run::allowing(&[verb]);
    run.authorization.caps = BTreeMap::from([(verb, 1)]);
    let forge = Arc::new(forge);
    let publisher = publisher(&forge, &Arc::new(silent()));
    let publisher = publisher.with_counts(BTreeMap::from([(verb, 1)]));
    (run, forge, publisher)
}

fn with_open_pr() -> FakeForge {
    FakeForge {
        pr: Mutex::new(Some(pull_request(true))),
        ..FakeForge::at("abc")
    }
}

#[test]
fn an_item_at_its_cap_still_finds_the_pr_it_opened() {
    let (run, _, mut publisher) = at_its_cap(Verb::PrCreate, with_open_pr());

    let (report, effects) = run.publish(&mut publisher, 2, vec![Effect::PrCreate(pr_effect(None))]);

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(statuses(&effects), [EffectStatus::Reconciled]);
}

#[test]
fn an_item_at_its_cap_changes_nothing_on_its_pr() {
    let (run, forge, mut publisher) = at_its_cap(Verb::PrUpdate, with_open_pr());
    let update = PullRequestEffect {
        draft: Some(false),
        ..pr_effect(None)
    };

    let (report, effects) = run.publish(&mut publisher, 2, vec![Effect::PrUpdate(update)]);

    assert_eq!(report.cause.as_deref(), Some("cap:pr_update"));
    assert_eq!(statuses(&effects), [EffectStatus::Capped]);
    assert_eq!(forge.calls(), ["open wtm/demo/1"]);
}

#[test]
fn an_item_at_its_cap_does_not_ask_the_app_to_write() {
    let (run, _, mut publisher) = at_its_cap(Verb::LinearWrite, FakeForge::at("abc"));

    let (report, effects) = run.publish(
        &mut publisher,
        2,
        vec![Effect::LinearUpsert(LinearOverrides::default())],
    );

    assert_eq!(report.cause.as_deref(), Some("cap:linear_write"));
    assert_eq!(statuses(&effects), [EffectStatus::Capped]);
}

#[test]
fn staged_effects_stop_at_the_cap_too() {
    let (mut run, _, mut publisher) = at_its_cap(Verb::Push, FakeForge::at("abc"));
    run.staged = true;

    let (report, effects) = run.publish(&mut publisher, 2, vec![push()]);

    assert_eq!(report.cause.as_deref(), Some("cap:push"));
    assert_eq!(statuses(&effects), [EffectStatus::Capped]);
}

#[test]
fn test_runs_stage_every_effect_without_running_any() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(silent());
    let mut run = Run::all();
    run.staged = true;
    let mut update = pr_effect(Some("[{tracker.issue}] Lint"));
    update.body_template = Some("templates/pr.md".into());
    update.draft = Some(false);
    let effects = vec![
        push(),
        forced_push(),
        Effect::PrCreate(pr_effect(None)),
        Effect::PrCreate(PullRequestEffect {
            draft: Some(false),
            ..pr_effect(Some("Ready {pr.url}"))
        }),
        Effect::PrUpdate(update),
        Effect::PrComment {
            repo: "r1".into(),
            body: "See {pr.url}".into(),
        },
        Effect::PrReady { repo: "r1".into() },
        Effect::LinearUpsert(LinearOverrides::default()),
        Effect::LinearState {
            state: "review".into(),
        },
        Effect::TaskCreate(TaskCreateEffect::default()),
        Effect::TaskLog {
            entry: "Opened {pr.url}".into(),
        },
        Effect::TaskDeleteClean,
        Effect::ChatOpen(chat_open("Review {pr.url}")),
    ];

    for effect in &effects {
        assert_eq!(Verb::of_effect(effect.name()), Some(effect.verb()));
    }

    let (report, effects) = run.publish(&mut publisher(&forge, &bridge), 1, effects);

    assert_eq!(report.outcome, StepOutcome::Success);
    assert!(effects
        .iter()
        .all(|effect| effect.status == EffectStatus::Staged));
    let details: Vec<_> = effects
        .iter()
        .map(|effect| effect.detail.clone().unwrap())
        .collect();
    assert_eq!(
        details,
        [
            "Push wtm/demo/1 of api to origin",
            "Push wtm/demo/1 of api to origin, forcing with a lease over a commit the item pushed",
            "Open a draft PR for wtm/demo/1: the last commit's subject",
            "Open a ready PR for wtm/demo/1: Ready <PR URL>",
            "Update the PR for wtm/demo/1: title [<issue id>] Lint, body from templates/pr.md, draft false",
            "Comment on the PR for wtm/demo/1: See <PR URL>",
            "Mark the PR for wtm/demo/1 ready for review",
            "Create or update the ENG issue marked lint:routine: Lint: routine (labels Code quality)",
            "Move the issue marked lint:routine to In Review",
            "Create or reuse the task on wtm/demo/1",
            "Append to the task log: Opened <PR URL>",
            "Delete task t1 and its worktrees if they are clean",
            "Open a claude chat in task t1: Review <PR URL>",
        ]
    );
    assert!(forge.calls().is_empty());
}

#[test]
fn a_staged_effect_that_cannot_render_fails_the_step() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(silent());
    let mut run = Run::all();
    run.staged = true;
    run.tracker = None;

    let (report, effects) = run.publish(
        &mut publisher(&forge, &bridge),
        1,
        vec![Effect::LinearUpsert(LinearOverrides::default())],
    );

    assert_eq!(report.outcome, StepOutcome::Failure);
    assert_eq!(
        report.cause.as_deref(),
        Some("Linear effects need tracker.linear")
    );
    assert_eq!(statuses(&effects), [EffectStatus::Failed]);
}

#[test]
fn pushes_reconcile_with_the_remote_and_never_run_on_stale_receipts() {
    let bridge = Arc::new(silent());
    let mut run = Run::allowing(&[Verb::Push]);
    let forge = Arc::new(FakeForge {
        remote_head: Some("old".into()),
        ..FakeForge::at("abc")
    });

    let (report, effects) = run.publish(&mut publisher(&forge, &bridge), 1, vec![push()]);
    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(effects[0].status, EffectStatus::Executed);
    let worktree = run.worktree.0.display();
    assert_eq!(
        forge.calls(),
        [
            "remote_head wtm/demo/1".to_string(),
            format!("push {worktree} wtm/demo/1 90")
        ]
    );

    run.stale = vec!["verify".into(), "lint".into()];
    let (report, effects) = run.publish(&mut publisher(&forge, &bridge), 2, vec![push()]);
    assert_eq!(report.cause.as_deref(), Some("stale_receipt:verify"));
    assert_eq!(
        effects[0].detail.as_deref(),
        Some("The receipts of verify, lint no longer match the worktree; run them again first")
    );

    let broken = Effect::GitPush {
        repo: "broken".into(),
        force_with_lease: false,
    };
    let (report, _) = run.publish(&mut publisher(&forge, &bridge), 3, vec![broken]);
    assert_eq!(report.cause.as_deref(), Some("receipts unreadable"));
}

fn forced_push() -> Effect {
    Effect::GitPush {
        repo: "r1".into(),
        force_with_lease: true,
    }
}

#[test]
fn forced_pushes_lease_only_over_a_commit_the_item_pushed() {
    let bridge = Arc::new(silent());
    let mut run = Run::allowing(&[Verb::Push, Verb::ForcePush]);
    let forge = Arc::new(FakeForge {
        remote_head: Some("old".into()),
        ..FakeForge::at("abc")
    });
    let worktree = run.worktree.0.display().to_string();
    let last_push = || forge.calls().last().unwrap().clone();

    let (report, effects) = run.publish(&mut publisher(&forge, &bridge), 1, vec![forced_push()]);
    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(last_push(), format!("push {worktree} wtm/demo/1 90"));
    assert_eq!(effects[0].detail.as_deref(), Some("Pushed wtm/demo/1"));

    run.pushed = vec!["first".into(), "old".into()];
    let (_, effects) = run.publish(&mut publisher(&forge, &bridge), 2, vec![forced_push()]);
    assert_eq!(
        last_push(),
        format!("push {worktree} wtm/demo/1 90 lease=old")
    );
    assert_eq!(
        effects[0].detail.as_deref(),
        Some("Pushed wtm/demo/1 with a lease on old")
    );

    run.publish(&mut publisher(&forge, &bridge), 3, vec![push()]);
    assert_eq!(last_push(), format!("push {worktree} wtm/demo/1 90"));
}

#[test]
fn forced_pushes_need_force_push_allowed() {
    let bridge = Arc::new(silent());
    let mut run = Run::allowing(&[Verb::Push, Verb::ForcePush]);
    run.authorization.deny = vec![Verb::ForcePush];
    let forge = Arc::new(FakeForge::at("abc"));

    let (report, effects) = run.publish(&mut publisher(&forge, &bridge), 1, vec![forced_push()]);

    assert_eq!(report.verdict, Some(Verdict::Blocked));
    assert_eq!(report.cause.as_deref(), Some("unauthorized:force_push"));
    assert_eq!(statuses(&effects), [EffectStatus::Denied]);
    assert!(forge.calls().is_empty());
}

#[test]
fn pushes_run_with_the_lease_environment_of_the_attempt() {
    let bridge = Arc::new(silent());
    let mut run = Run::allowing(&[Verb::Push]);
    run.lease_env = vec![("TEST_ENV_NUMBER".into(), "13".into())];
    let forge = Arc::new(FakeForge::at("abc"));

    let (report, _) = run.publish(&mut publisher(&forge, &bridge), 1, vec![push()]);

    assert_eq!(report.outcome, StepOutcome::Success);
    let worktree = run.worktree.0.display();
    assert_eq!(
        forge.calls().last().unwrap(),
        &format!("push {worktree} wtm/demo/1 90 TEST_ENV_NUMBER=13")
    );
}

#[test]
fn a_push_hooks_reject_fails_the_step_with_their_output() {
    let bridge = Arc::new(silent());
    let run = Run::allowing(&[Verb::Push]);
    let forge = Arc::new(FakeForge {
        push_error: Some("git push failed: pre-push: lint".into()),
        ..FakeForge::at("abc")
    });

    let (report, effects) = run.publish(&mut publisher(&forge, &bridge), 1, vec![push(), push()]);

    assert_eq!(
        report.cause.as_deref(),
        Some("git push failed: pre-push: lint")
    );
    assert_eq!(effects.len(), 1, "later effects do not run");
}

#[test]
fn effects_on_a_repository_without_a_worktree_fail() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(silent());
    let run = Run::all();
    let effect = Effect::PrReady { repo: "r9".into() };

    let (report, _) = run.publish(&mut publisher(&forge, &bridge), 1, vec![effect]);

    assert_eq!(
        report.cause.as_deref(),
        Some("task t1 has no worktree for repository r9")
    );
}

#[test]
fn pr_create_opens_a_draft_assigned_to_the_owner_with_the_repository_template() {
    let forge = Arc::new(FakeForge::at("abc"));
    let run = Run::all();
    fs::create_dir_all(run.worktree.0.join(".github")).unwrap();
    fs::write(
        run.worktree.0.join(".github/pull_request_template.md"),
        "## Context {verbatim}",
    )
    .unwrap();
    fs::write(
        run.worktree.0.join(".github/pull_request_template.es.md"),
        "## Contexto {verbatim}",
    )
    .unwrap();
    let effects = vec![
        Effect::PrCreate(PullRequestEffect {
            lang: Some("es".into()),
            ..pr_effect(None)
        }),
        Effect::TaskLog {
            entry: "Opened {pr.url} (#{pr.number})".into(),
        },
    ];
    let bridge_log = Arc::new(FakeBridge::answering(|_, _| {
        ok(json!({ "status": "appended", "path": "/vault/t1.md" }))
    }));

    let (report, effects) = run.publish(&mut publisher(&forge, &bridge_log), 1, effects);

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(
        effects[0].reference.as_deref(),
        Some("https://github.com/o/r/pull/7")
    );
    assert_eq!(
        forge.calls()[1],
        "create NewPullRequest { branch: \"wtm/demo/1\", title: \"Fix the offenses\", body: \"## Contexto {verbatim}\", draft: true, assignee: \"@me\" }"
    );
    assert_eq!(
        bridge_log.calls()[0].1["entry"],
        "Opened https://github.com/o/r/pull/7 (#7)"
    );
}

#[test]
fn pr_create_without_a_repository_template_opens_an_empty_body() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(silent());
    let run = Run::all();
    let effect = Effect::PrCreate(PullRequestEffect {
        draft: Some(false),
        assignee: Some("octocat".into()),
        ..pr_effect(Some("Lint {item.id}"))
    });

    run.publish(&mut publisher(&forge, &bridge), 1, vec![effect]);

    assert_eq!(
        forge.calls()[1],
        "create NewPullRequest { branch: \"wtm/demo/1\", title: \"Lint routine\", body: \"\", draft: false, assignee: \"octocat\" }"
    );
}

#[test]
fn a_retried_pr_create_reuses_the_open_pr_and_only_retitles_it() {
    let forge = Arc::new(FakeForge::with_pr(true));
    let bridge = Arc::new(silent());
    let run = Run::all();
    let effect = Effect::PrCreate(PullRequestEffect {
        body_template: Some("missing.md".into()),
        draft: Some(false),
        ..pr_effect(Some("New"))
    });

    let (report, effects) = run.publish(&mut publisher(&forge, &bridge), 2, vec![effect]);

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(effects[0].status, EffectStatus::Executed);
    assert_eq!(effects[0].detail.as_deref(), Some("Updated #7: title"));
    assert_eq!(
        forge.calls(),
        [
            "open wtm/demo/1",
            "open wtm/demo/1",
            "edit 7 Some(\"New\") None"
        ]
    );

    let untitled = Effect::PrCreate(pr_effect(None));
    let (_, effects) = run.publish(&mut publisher(&forge, &bridge), 3, vec![untitled]);
    assert_eq!(effects[0].status, EffectStatus::Reconciled);
    assert_eq!(effects[0].detail.as_deref(), Some("#7 is up to date"));
}

#[test]
fn pr_update_renders_the_automation_template_in_its_language() {
    let forge = Arc::new(FakeForge::with_pr(false));
    let bridge = Arc::new(silent());
    let run = Run::all();
    fs::create_dir_all(run.folder.0.join("templates")).unwrap();
    fs::write(run.folder.0.join("templates/pr.md"), "Body {item.id}").unwrap();
    fs::write(run.folder.0.join("templates/pr.es.md"), "Cuerpo {item.id}").unwrap();
    let effect = Effect::PrUpdate(PullRequestEffect {
        body_template: Some("templates/pr.md".into()),
        lang: Some("es".into()),
        draft: Some(true),
        ..pr_effect(Some("Old"))
    });

    let (report, effects) = run.publish(&mut publisher(&forge, &bridge), 1, vec![effect]);

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(
        effects[0].detail.as_deref(),
        Some("Updated #7: body, draft")
    );
    assert_eq!(
        forge.calls()[1..],
        ["edit 7 None Some(\"Cuerpo routine\")", "draft 7 true"]
    );
}

#[test]
fn pr_update_needs_an_open_pr_and_a_readable_template() {
    let bridge = Arc::new(silent());
    let run = Run::all();
    let none = Arc::new(FakeForge::at("abc"));
    let (report, _) = run.publish(
        &mut publisher(&none, &bridge),
        1,
        vec![Effect::PrUpdate(pr_effect(Some("New")))],
    );
    assert_eq!(report.cause.as_deref(), Some("No open PR for wtm/demo/1"));

    let open = Arc::new(FakeForge::with_pr(false));
    let effect = Effect::PrUpdate(PullRequestEffect {
        body_template: Some("gone.md".into()),
        ..pr_effect(None)
    });
    let (report, _) = run.publish(&mut publisher(&open, &bridge), 1, vec![effect]);
    assert!(report.cause.unwrap().contains("gone.md"));
}

#[test]
fn pr_comments_are_posted_once_per_head() {
    let bridge = Arc::new(silent());
    let run = Run::all();
    let comment = || Effect::PrComment {
        repo: "r1".into(),
        body: "review please".into(),
    };
    let fresh = Arc::new(FakeForge::with_pr(false));
    let (_, effects) = run.publish(&mut publisher(&fresh, &bridge), 1, vec![comment()]);
    assert_eq!(effects[0].status, EffectStatus::Executed);
    assert_eq!(
        fresh.calls()[1],
        "comment 7 review please\n\n<!-- wtm:demo:routine:publish:abc -->"
    );

    let commented = Arc::new(FakeForge {
        commented: vec!["review please\n\n<!-- wtm:demo:routine:publish:abc -->".into()],
        ..FakeForge::with_pr(false)
    });
    let (_, effects) = run.publish(&mut publisher(&commented, &bridge), 2, vec![comment()]);
    assert_eq!(effects[0].status, EffectStatus::Reconciled);
}

#[test]
fn pr_ready_marks_drafts_only() {
    let bridge = Arc::new(silent());
    let run = Run::all();
    let ready = || Effect::PrReady { repo: "r1".into() };

    let draft = Arc::new(FakeForge::with_pr(true));
    let (_, effects) = run.publish(&mut publisher(&draft, &bridge), 1, vec![ready()]);
    assert_eq!(effects[0].status, EffectStatus::Executed);
    assert_eq!(draft.calls()[1], "draft 7 false");

    let open = Arc::new(FakeForge::with_pr(false));
    let (_, effects) = run.publish(&mut publisher(&open, &bridge), 1, vec![ready()]);
    assert_eq!(effects[0].status, EffectStatus::Reconciled);
}

fn linear_bridge(created: bool, updated: bool, changed: bool) -> FakeBridge {
    FakeBridge::answering(move |method, _| {
        if method == "linear.issue-upsert" {
            ok(json!({ "identifier": "ENG-9", "created": created, "updated": updated }))
        } else {
            ok(json!({ "identifier": "ENG-9", "changed": changed }))
        }
    })
}

#[test]
fn linear_upsert_merges_the_tracker_and_names_the_issue_for_later_effects() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(linear_bridge(true, false, true));
    let run = Run::all();
    let overrides = LinearOverrides {
        title: Some("Override {item.id}".into()),
        marker: Some("custom:{item.id}".into()),
        labels: Some(Vec::new()),
        ..LinearOverrides::default()
    };
    let effects = vec![
        Effect::LinearUpsert(overrides),
        Effect::LinearState {
            state: "review".into(),
        },
        Effect::PrCreate(pr_effect(Some("[{tracker.issue}] Lint"))),
    ];

    let (report, effects) = run.publish(&mut publisher(&forge, &bridge), 1, effects);

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(
        statuses(&effects),
        [
            EffectStatus::Executed,
            EffectStatus::Executed,
            EffectStatus::Executed
        ]
    );
    assert_eq!(effects[0].detail.as_deref(), Some("Created ENG-9"));
    assert_eq!(
        effects[1].detail.as_deref(),
        Some("Moved ENG-9 to In Review")
    );
    let calls = bridge.calls();
    assert_eq!(
        calls[0].1,
        json!({
            "workspaceId": "w1",
            "team": "ENG",
            "project": "Lint",
            "assignee": "me",
            "labels": [],
            "milestone": null,
            "title": "Override routine",
            "marker": "custom:routine",
        })
    );
    assert_eq!(
        calls[1].1,
        json!({
            "workspaceId": "w1",
            "marker": "custom:routine",
            "state": "In Review",
            "issue": "ENG-9",
        })
    );
    assert!(forge.calls()[1].contains("title: \"[ENG-9] Lint\""));
}

#[test]
fn linear_upsert_renders_labels_and_milestone_and_keeps_what_did_not_resolve_as_warnings() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(FakeBridge::answering(|_, _| {
        ok(json!({
            "identifier": "ENG-9",
            "created": true,
            "updated": false,
            "warnings": ["Linear label lint:routine not found in team ENG; skipped it"],
        }))
    }));
    let mut run = Run::all();
    run.tracker = Some(LinearTracker {
        labels: vec!["Code quality".into(), "lint:{item.id}".into()],
        milestone: Some("M {item.id}".into()),
        ..tracker()
    });

    let (report, effects) = run.publish(
        &mut publisher(&forge, &bridge),
        1,
        vec![Effect::LinearUpsert(LinearOverrides::default())],
    );

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(statuses(&effects), [EffectStatus::Executed]);
    assert_eq!(
        effects[0].warnings,
        ["Linear label lint:routine not found in team ENG; skipped it"]
    );
    let params = &bridge.calls()[0].1;
    assert_eq!(params["labels"], json!(["Code quality", "lint:routine"]));
    assert_eq!(params["milestone"], "M routine");

    run.staged = true;
    let overrides = LinearOverrides {
        labels: Some(Vec::new()),
        milestone: Some("M2".into()),
        ..LinearOverrides::default()
    };
    let staged_detail = |effect| {
        let (_, effects) = run.publish(&mut publisher(&forge, &bridge), 1, vec![effect]);
        effects[0].detail.clone().unwrap()
    };
    assert_eq!(
        staged_detail(Effect::LinearUpsert(LinearOverrides::default())),
        "Create or update the ENG issue marked lint:routine: Lint: routine (labels Code quality, lint:routine; milestone M routine)"
    );
    assert_eq!(
        staged_detail(Effect::LinearUpsert(overrides)),
        "Create or update the ENG issue marked lint:routine: Lint: routine (milestone M2)"
    );
    assert_eq!(bridge.calls().len(), 1);
}

#[test]
fn a_staged_upsert_without_labels_or_milestone_names_only_the_issue() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(silent());
    let mut run = Run::all();
    run.staged = true;
    let unclassified = LinearOverrides {
        labels: Some(Vec::new()),
        ..LinearOverrides::default()
    };

    let (_, effects) = run.publish(
        &mut publisher(&forge, &bridge),
        1,
        vec![Effect::LinearUpsert(unclassified)],
    );

    assert_eq!(
        effects[0].detail.as_deref(),
        Some("Create or update the ENG issue marked lint:routine: Lint: routine")
    );
}

#[test]
fn linear_effects_reconcile_with_the_issue_the_marker_finds() {
    let forge = Arc::new(FakeForge::at("abc"));
    let run = Run::all();
    let effects = || {
        vec![
            Effect::LinearUpsert(LinearOverrides::default()),
            Effect::LinearState {
                state: "Done".into(),
            },
        ]
    };

    let unchanged = Arc::new(linear_bridge(false, false, false));
    let (_, effects_run) = run.publish(&mut publisher(&forge, &unchanged), 1, effects());
    assert_eq!(statuses(&effects_run), [EffectStatus::Reconciled; 2]);
    assert_eq!(effects_run[1].detail.as_deref(), Some("ENG-9 is in Done"));
    assert_eq!(unchanged.calls()[1].1["marker"], "lint:routine");

    let retitled = Arc::new(linear_bridge(false, true, false));
    let (_, effects_run) = run.publish(&mut publisher(&forge, &retitled), 1, effects());
    assert_eq!(effects_run[0].detail.as_deref(), Some("Updated ENG-9"));
}

#[test]
fn linear_state_finds_the_issue_by_the_tracker_marker_without_an_upsert() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(linear_bridge(false, false, true));
    let run = Run::all();

    run.publish(
        &mut publisher(&forge, &bridge),
        1,
        vec![Effect::LinearState {
            state: "started".into(),
        }],
    );

    assert_eq!(
        bridge.calls()[0].1,
        json!({ "workspaceId": "w1", "marker": "lint:routine", "state": "started" })
    );
}

#[test]
fn linear_state_moves_the_issue_an_earlier_step_published_without_the_marker_search() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(linear_bridge(false, false, true));
    let mut run = Run::all();
    run.published = vec![("tracker.issue", "ENG-4".into())];

    let (report, effects) = run.publish(
        &mut publisher(&forge, &bridge),
        1,
        vec![Effect::LinearState {
            state: "started".into(),
        }],
    );

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(statuses(&effects), [EffectStatus::Executed]);
    assert_eq!(
        bridge.calls()[0].1,
        json!({
            "workspaceId": "w1",
            "marker": "lint:routine",
            "state": "started",
            "issue": "ENG-4",
        })
    );
}

#[test]
fn linear_state_finds_the_issue_by_the_marker_the_log_recalls() {
    let forge = Arc::new(FakeForge::at("abc"));
    let upserted = Arc::new(linear_bridge(true, false, true));
    let run = Run::all();
    let custom = LinearOverrides {
        marker: Some("custom:{item.id}".into()),
        ..LinearOverrides::default()
    };

    run.publish(
        &mut publisher(&forge, &upserted),
        1,
        vec![Effect::LinearUpsert(custom)],
    );
    let upsert = run.recorded.borrow().clone();
    assert_eq!(
        upserted_marker(upsert.iter(), ITEM).as_deref(),
        Some("custom:routine")
    );
    let logged = [
        marked(ITEM, EffectStatus::Executed, "first:routine"),
        marked(ITEM, EffectStatus::Reconciled, "custom:routine"),
        marked(ITEM, EffectStatus::Failed, "failed:routine"),
        marked("other", EffectStatus::Executed, "other:routine"),
        recorded(ITEM, "linear.upsert", EffectStatus::Executed, Some("ENG-1")),
    ];
    let marker = upserted_marker(&logged, ITEM);
    assert_eq!(marker.as_deref(), Some("custom:routine"));
    assert_eq!(upserted_marker(&logged[2..], ITEM), None);

    let moved = Arc::new(linear_bridge(false, false, true));
    run.publish(
        &mut publisher(&forge, &moved).with_marker(marker),
        2,
        vec![Effect::LinearState {
            state: "started".into(),
        }],
    );
    assert_eq!(
        moved.calls()[0].1,
        json!({ "workspaceId": "w1", "marker": "custom:routine", "state": "started" })
    );
}

fn marked(item: &str, status: EffectStatus, marker: &str) -> RunEvent {
    RunEvent::EffectRecorded {
        item: item.into(),
        step: "publish".into(),
        attempt: 1,
        effect: "linear.upsert".into(),
        status,
        detail: None,
        reference: Some("ENG-1".into()),
        warnings: Vec::new(),
        output: Some(json!({ "marker": marker })),
    }
}

#[test]
fn linear_failures_fail_the_step_with_the_operation_message() {
    let forge = Arc::new(FakeForge::at("abc"));
    let run = Run::all();
    let upsert = || vec![Effect::LinearUpsert(LinearOverrides::default())];

    let unconfigured = Arc::new(FakeBridge::answering(|_, _| {
        failure("linear_not_configured")
    }));
    let (report, _) = run.publish(&mut publisher(&forge, &unconfigured), 1, upsert());
    assert_eq!(
        report.cause.as_deref(),
        Some("linear_not_configured happened")
    );

    let bare = Arc::new(FakeBridge::answering(
        |_, _| json!({ "ok": false, "error": { "code": "app_closed" } }),
    ));
    let (report, _) = run.publish(&mut publisher(&forge, &bare), 1, upsert());
    assert_eq!(report.cause.as_deref(), Some("app_closed"));

    let empty = Arc::new(FakeBridge::answering(|_, _| json!({ "ok": false })));
    let (report, _) = run.publish(&mut publisher(&forge, &empty), 1, upsert());
    assert_eq!(report.cause.as_deref(), Some("The operation failed"));

    let anonymous = Arc::new(FakeBridge::answering(|_, _| ok(json!({}))));
    let (report, _) = run.publish(&mut publisher(&forge, &anonymous), 1, upsert());
    assert_eq!(
        report.cause.as_deref(),
        Some("The app answered without identifier")
    );
}

fn chat_open(message: &str) -> ChatOpenEffect {
    ChatOpenEffect {
        agent: "claude".into(),
        model: None,
        effort: None,
        name: None,
        message: message.into(),
        with_template: None,
    }
}

#[test]
fn chat_open_opens_the_task_chat_once_per_step_and_records_its_conversation() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(FakeBridge::answering(|_, params| {
        let continued = params["agent"] == "codex";
        ok(json!({ "conversationId": "c1", "continued": continued }))
    }));
    let mut run = Run::all();
    let named = Effect::ChatOpen(ChatOpenEffect {
        model: Some("opus".into()),
        effort: Some("high".into()),
        name: Some("Review {item.id}".into()),
        with_template: Some(true),
        ..chat_open("Look at {task.branch}")
    });
    let (report, effects) = run.publish(&mut publisher(&forge, &bridge), 1, vec![named.clone()]);
    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(effects[0].status, EffectStatus::Executed);
    assert_eq!(effects[0].detail.as_deref(), Some("Opened a claude chat"));
    assert_eq!(effects[0].reference.as_deref(), Some("claude:c1"));
    let (method, mut params) = bridge.calls().remove(0);
    let variables = params.as_object_mut().unwrap().remove("variables").unwrap();
    assert_eq!(method, "task.chat");
    assert_eq!(
        params,
        json!({
            "id": "t1", "agent": "claude", "message": "Look at wtm/demo/1",
            "model": "opus", "effort": "high", "name": "Review routine", "withTemplate": true,
        })
    );
    assert_eq!(variables["task.branch"], "wtm/demo/1");
    assert_eq!(variables["item.id"], "routine");

    run.chats = vec!["codex:c0".into(), "claude:c1".into()];
    let (_, effects) = run.publish(&mut publisher(&forge, &bridge), 2, vec![named]);
    assert_eq!(effects[0].status, EffectStatus::Reconciled);
    assert_eq!(effects[0].reference.as_deref(), Some("claude:c1"));
    assert_eq!(bridge.calls().len(), 1);

    run.chats.clear();
    let codex = Effect::ChatOpen(ChatOpenEffect {
        agent: "codex".into(),
        ..chat_open("Go on")
    });
    let (_, effects) = run.publish(&mut publisher(&forge, &bridge), 3, vec![codex]);
    assert_eq!(
        effects[0].detail.as_deref(),
        Some("Sent the message to the codex chat running in the task")
    );
    let params = &bridge.calls()[1].1;
    assert_eq!(params["agent"], "codex");
    assert_eq!(params["message"], "Go on");
    assert!(params.get("withTemplate").is_none());
}

#[test]
fn chat_open_needs_its_verb_and_fails_with_the_operation() {
    let forge = Arc::new(FakeForge::at("abc"));
    let effect = || vec![Effect::ChatOpen(chat_open("Review"))];
    let (report, effects) = Run::allowing(&[Verb::TaskLog]).publish(
        &mut publisher(&forge, &Arc::new(silent())),
        1,
        effect(),
    );
    assert_eq!(report.cause.as_deref(), Some("unauthorized:chat_open"));
    assert_eq!(statuses(&effects), [EffectStatus::Denied]);

    let failing = Arc::new(FakeBridge::answering(|_, _| failure("chat_failed")));
    let (report, effects) = Run::all().publish(&mut publisher(&forge, &failing), 1, effect());
    assert_eq!(report.cause.as_deref(), Some("chat_failed happened"));
    assert_eq!(statuses(&effects), [EffectStatus::Failed]);
}

#[test]
fn opened_chats_are_those_of_the_item_and_step_that_went_through() {
    let recorded = |item: &str, step: &str, effect: &str, status, reference: Option<&str>| {
        RunEvent::EffectRecorded {
            item: item.into(),
            step: step.into(),
            attempt: 1,
            effect: effect.into(),
            status,
            detail: None,
            reference: reference.map(String::from),
            warnings: Vec::new(),
            output: None,
        }
    };
    let events = [
        recorded(
            ITEM,
            "hand",
            "wtm.chat_open",
            EffectStatus::Executed,
            Some("claude:c1"),
        ),
        recorded(
            ITEM,
            "hand",
            "wtm.chat_open",
            EffectStatus::Reconciled,
            Some("codex:c2"),
        ),
        recorded(
            ITEM,
            "hand",
            "wtm.chat_open",
            EffectStatus::Failed,
            Some("claude:c3"),
        ),
        recorded(ITEM, "hand", "wtm.chat_open", EffectStatus::Staged, None),
        recorded(
            ITEM,
            "other",
            "wtm.chat_open",
            EffectStatus::Executed,
            Some("claude:c4"),
        ),
        recorded(
            "2",
            "hand",
            "wtm.chat_open",
            EffectStatus::Executed,
            Some("claude:c5"),
        ),
        recorded(
            ITEM,
            "hand",
            "wtm.task_log",
            EffectStatus::Executed,
            Some("/vault"),
        ),
    ];
    assert_eq!(
        opened_chats(&events, ITEM, "hand"),
        ["claude:c1", "codex:c2"]
    );
}

#[test]
fn task_log_entries_are_keyed_per_attempt() {
    let forge = Arc::new(FakeForge::at("abc"));
    let run = Run::all();
    let log = || {
        vec![Effect::TaskLog {
            entry: "Integrated {item.id}".into(),
        }]
    };
    for (status, expected) in [
        ("appended", EffectStatus::Executed),
        ("present", EffectStatus::Reconciled),
        ("vault_disabled", EffectStatus::Skipped),
    ] {
        let bridge = Arc::new(FakeBridge::answering(move |_, _| {
            ok(json!({ "status": status, "path": "/vault/t1.md" }))
        }));
        let (_, effects) = run.publish(&mut publisher(&forge, &bridge), 4, log());
        assert_eq!(effects[0].status, expected);
        assert_eq!(
            bridge.calls()[0],
            (
                "task.log-append".into(),
                json!({
                    "id": "t1",
                    "entry": "Integrated routine",
                    "key": "wtm:demo:20261103-1:routine:publish:4"
                })
            )
        );
    }
}

#[test]
fn task_delete_clean_deletes_only_clean_tasks_and_keeps_cleanup_warnings() {
    let run = Run::all();
    let bridge = Arc::new(FakeBridge::answering(|method, _| match method {
        "task.get" => ok(json!({ "id": "t1" })),
        _ => json!({
            "ok": true,
            "data": { "id": "t1" },
            "warnings": [{ "stage": "archive_note", "message": "archive_note did not complete" }]
        }),
    }));
    let clean = Arc::new(FakeForge::at("abc"));

    let (report, effects) = run.publish(
        &mut publisher(&clean, &bridge),
        1,
        vec![Effect::TaskDeleteClean],
    );

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(effects[0].status, EffectStatus::Executed);
    assert_eq!(effects[0].warnings, ["archive_note did not complete"]);
    assert_eq!(
        bridge.calls()[1],
        (
            "task.delete".into(),
            json!({ "id": "t1", "deleteWorktrees": true })
        )
    );

    let dirty = Arc::new(FakeForge {
        dirty: vec!["a.rb".into()],
        ..FakeForge::at("abc")
    });
    let (report, effects) = run.publish(
        &mut publisher(&dirty, &bridge),
        2,
        vec![Effect::TaskDeleteClean],
    );
    assert_eq!(report.verdict, Some(Verdict::Blocked));
    assert_eq!(report.cause.as_deref(), Some("dirty_task"));
    assert_eq!(
        effects[0].detail,
        Some(format!("{}/a.rb", run.worktree.0.display()))
    );
    assert_eq!(bridge.calls().len(), 3, "the dirty task is never deleted");
}

#[test]
fn task_delete_clean_reconciles_a_deleted_task_and_fails_on_other_errors() {
    let forge = Arc::new(FakeForge::at("abc"));
    let run = Run::all();
    let gone = Arc::new(FakeBridge::answering(|_, _| failure("not_found")));
    let (_, effects) = run.publish(
        &mut publisher(&forge, &gone),
        1,
        vec![Effect::TaskDeleteClean],
    );
    assert_eq!(effects[0].status, EffectStatus::Reconciled);

    let closed = Arc::new(FakeBridge::answering(|_, _| failure("app_closed")));
    let (report, _) = run.publish(
        &mut publisher(&forge, &closed),
        1,
        vec![Effect::TaskDeleteClean],
    );
    assert_eq!(report.cause.as_deref(), Some("app_closed happened"));
}

#[test]
fn effects_of_an_item_whose_task_was_deleted_skip_the_task_and_reconcile_its_deletion() {
    let forge = Arc::new(FakeForge::at("abc"));
    let bridge = Arc::new(linear_bridge(false, false, true));
    let run = Run {
        missing_task: Some("t-gone".into()),
        ..Run::all()
    };

    let (report, effects) = run.publish(
        &mut publisher(&forge, &bridge),
        1,
        vec![
            push(),
            Effect::LinearState {
                state: "done".into(),
            },
            Effect::TaskLog {
                entry: "Merged".into(),
            },
            Effect::TaskDeleteClean,
        ],
    );

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(
        statuses(&effects),
        [
            EffectStatus::Skipped,
            EffectStatus::Executed,
            EffectStatus::Skipped,
            EffectStatus::Reconciled
        ]
    );
    assert_eq!(
        effects[0].detail.as_deref(),
        Some("Task t-gone no longer exists")
    );
    assert_eq!(effects[3].reference.as_deref(), Some("t-gone"));
    let methods: Vec<_> = bridge
        .calls()
        .into_iter()
        .map(|(method, _)| method)
        .collect();
    assert_eq!(methods, ["linear.issue-state"]);
    assert!(forge.calls().is_empty());
}

// ---- CliForge, against real repositories and a stand-in for gh ----

const FAKE_GH: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$FAKE_GH_DIR/calls"
[ -z "$FAKE_GH_FAIL" ] || { echo "gh: not logged in" >&2; exit 1; }
case "$1 $2" in
  "pr list") cat "$FAKE_GH_DIR/list.json" ;;
  "pr create") cp "$FAKE_GH_DIR/created.json" "$FAKE_GH_DIR/list.json"; echo "https://github.com/o/r/pull/7" ;;
  "pr view") cat "$FAKE_GH_DIR/view.json" ;;
esac
"#;

const PR_JSON: &str =
    r#"[{"number":7,"url":"https://github.com/o/r/pull/7","title":"T","isDraft":true}]"#;

fn git(dir: &Path, args: &[&str]) -> String {
    let output = git_command()
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn isolated_git() -> Vec<(String, String)> {
    vec![
        ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
    ]
}

/// A clone of an empty bare remote with one commit on `main`.
fn clone_with_remote() -> (TempDir, TempDir) {
    let remote = TempDir::new("remote");
    git(&remote.0, &["init", "-q", "--bare", "-b", "main"]);
    let clone = TempDir::new("clone");
    git(&clone.0, &["init", "-q", "-b", "main"]);
    git(&clone.0, &["config", "user.email", "wtm@example.com"]);
    git(&clone.0, &["config", "user.name", "WTM"]);
    git(
        &clone.0,
        &["remote", "add", "origin", &remote.0.to_string_lossy()],
    );
    fs::write(clone.0.join("a.txt"), "one").unwrap();
    git(&clone.0, &["add", "a.txt"]);
    git(&clone.0, &["commit", "-q", "-m", "First change"]);
    (remote, clone)
}

fn hook(clone: &Path, script: &str) {
    let path = clone.join(".git/hooks/pre-push");
    write_executable(&path, script);
}

#[test]
fn cli_forge_reads_and_pushes_the_worktree_with_its_hooks() {
    let (remote, clone) = clone_with_remote();
    let forge = CliForge::with("gh", isolated_git());
    let head = forge.head(&clone.0).unwrap();
    assert_eq!(forge.last_subject(&clone.0).unwrap(), "First change");
    assert_eq!(forge.remote_head(&clone.0, "wtm/x").unwrap(), None);
    let record_env = "echo \"${TEST_ENV_NUMBER:-none}\" >> .git/hook-env";
    hook(
        &clone.0,
        &format!("#!/bin/sh\n{record_env}\necho hook ran >&2\nexit 1\n"),
    );

    let rejected = forge
        .push(&clone.0, "wtm/x", None, &[], Duration::from_secs(60))
        .unwrap_err();
    let rejected = rejected.to_string();
    assert!(rejected.contains("hook ran"), "{rejected}");

    hook(&clone.0, &format!("#!/bin/sh\n{record_env}\n"));
    let lease_env = [("TEST_ENV_NUMBER".to_string(), "13".to_string())];
    forge
        .push(&clone.0, "wtm/x", None, &lease_env, Duration::from_secs(60))
        .unwrap();
    assert_eq!(
        fs::read_to_string(clone.0.join(".git/hook-env")).unwrap(),
        "none\n13\n"
    );
    assert_eq!(
        forge.remote_head(&clone.0, "wtm/x").unwrap(),
        Some(head.clone())
    );
    assert_eq!(git(&remote.0, &["rev-parse", "wtm/x"]), head);

    fs::write(clone.0.join("a.txt"), "two").unwrap();
    fs::write(clone.0.join("b.txt"), "new").unwrap();
    assert_eq!(forge.dirty_paths(&clone.0).unwrap(), ["a.txt", "b.txt"]);
}

#[test]
fn cli_forge_forces_a_rewritten_branch_only_while_origin_holds_the_lease() {
    let (remote, clone) = clone_with_remote();
    let forge = CliForge::with("gh", isolated_git());
    let timeout = Duration::from_secs(60);
    forge.push(&clone.0, "wtm/x", None, &[], timeout).unwrap();
    let pushed = forge.head(&clone.0).unwrap();
    git(
        &clone.0,
        &["commit", "-q", "--allow-empty", "-m", "Someone else's"],
    );
    git(&clone.0, &["push", "-q", "origin", "HEAD:refs/heads/wtm/x"]);
    let theirs = forge.head(&clone.0).unwrap();
    git(&clone.0, &["reset", "-q", "--hard", &pushed]);
    git(
        &clone.0,
        &["commit", "-q", "--amend", "-m", "Rebased change"],
    );
    let rebased = forge.head(&clone.0).unwrap();

    let unforced = forge.push(&clone.0, "wtm/x", None, &[], timeout);
    assert!(unforced.unwrap_err().to_string().contains("rejected"));
    let stale = forge.push(&clone.0, "wtm/x", Some(&pushed), &[], timeout);
    assert!(stale.unwrap_err().to_string().contains("stale info"));
    assert_eq!(git(&remote.0, &["rev-parse", "wtm/x"]), theirs);

    forge
        .push(&clone.0, "wtm/x", Some(&theirs), &[], timeout)
        .unwrap();
    assert_eq!(git(&remote.0, &["rev-parse", "wtm/x"]), rebased);
}

#[test]
fn cli_forge_fast_forwards_to_the_remote_branch_and_never_over_local_commits() {
    let (_remote, clone) = clone_with_remote();
    let forge = CliForge::with("gh", isolated_git());
    let first = forge.head(&clone.0).unwrap();
    git(
        &clone.0,
        &[
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "Pushed by the author",
        ],
    );
    git(
        &clone.0,
        &["push", "-q", "origin", "HEAD:refs/heads/feature"],
    );
    let pushed = forge.head(&clone.0).unwrap();
    git(&clone.0, &["checkout", "-q", "-b", "feature", &first]);

    forge.fast_forward(&clone.0, "feature").unwrap();
    assert_eq!(forge.head(&clone.0).unwrap(), pushed);

    git(&clone.0, &["reset", "-q", "--hard", &first]);
    git(&clone.0, &["commit", "-q", "--allow-empty", "-m", "Local"]);
    let diverged = forge.fast_forward(&clone.0, "feature").unwrap_err();
    assert!(diverged.starts_with("git merge"), "{diverged}");
    let missing = forge.fast_forward(&clone.0, "gone").unwrap_err();
    assert!(missing.starts_with("git fetch"), "{missing}");
}

#[test]
fn cli_forge_reports_a_gh_that_cannot_start_as_not_installed() {
    let dir = TempDir::new("missing-gh");
    let forge = CliForge::with("/nonexistent/wtm-gh", Vec::new());
    let error = forge.set_draft(&dir.0, 7, true).unwrap_err();
    assert_eq!(error.failure, ServiceFailure::NotInstalled);
    assert!(error.to_string().starts_with("gh pr ready: "), "{error}");
}

#[test]
fn cli_forge_stops_a_push_whose_hooks_outlast_the_timeout() {
    let (_remote, clone) = clone_with_remote();
    hook(&clone.0, "#!/bin/sh\nsleep 30\n");
    let forge = CliForge::with("gh", isolated_git());

    let error = forge
        .push(&clone.0, "wtm/x", None, &[], Duration::from_millis(1500))
        .unwrap_err();

    assert_eq!(error.failure, ServiceFailure::Transient);
    let message = error.to_string();
    assert!(message.starts_with("git push timed out"), "{message}");
}

#[test]
fn cli_forge_stops_a_gh_that_never_answers() {
    let dir = TempDir::new("silent-gh");
    let program = dir.0.join("gh");
    write_executable(&program, "#!/bin/sh\nsleep 60\n");
    let forge = CliForge::with(&program.to_string_lossy(), Vec::new())
        .answering_within(Duration::from_millis(100));

    let error = forge.comment(&dir.0, 7, "hi").unwrap_err();

    assert_eq!(error.failure, ServiceFailure::Transient);
    assert_eq!(error.to_string(), "gh pr comment: GitHub command timed out");
}

#[test]
fn cli_forge_stops_an_origin_that_never_answers() {
    let (_remote, clone) = clone_with_remote();
    let mut env = isolated_git();
    env.push(("GIT_SSH_COMMAND".into(), "sleep 60 #".into()));
    git(
        &clone.0,
        &["remote", "set-url", "origin", "ssh://git@example.com/o/r"],
    );
    let forge = CliForge::with("gh", env).answering_within(Duration::from_millis(500));

    let unread = forge.remote_head(&clone.0, "wtm/x").unwrap_err();
    let unfetched = forge.fast_forward(&clone.0, "wtm/x").unwrap_err();

    assert_eq!(unread.failure, ServiceFailure::Transient);
    assert_eq!(unread.to_string(), "git ls-remote: timed out");
    assert_eq!(unfetched, "git fetch: timed out");
}

#[test]
fn cli_forge_reports_a_missing_worktree_as_its_own_failure() {
    let forge = CliForge::with("gh", isolated_git());
    let missing = Path::new("/nonexistent/wtm-worktree");
    let error = forge.remote_head(missing, "wtm/x").unwrap_err();
    assert_eq!(error.failure, ServiceFailure::Other);
    let error = forge.fast_forward(missing, "wtm/x").unwrap_err();
    assert!(error.starts_with("git fetch: "), "{error}");
}

#[test]
fn cli_forge_reports_git_failures() {
    let outside = TempDir::new("outside");
    let forge = CliForge::default();
    assert!(forge
        .head(&outside.0)
        .unwrap_err()
        .starts_with("git rev-parse"));
    assert!(forge
        .remote_head(&outside.0, "main")
        .unwrap_err()
        .to_string()
        .starts_with("git ls-remote"));
}

fn github_error(failure: ServiceFailure) -> ServiceError {
    let mut error = ServiceError::unreachable(Service::Github, format!("{failure:?}"));
    error.failure = failure;
    error
}

/// How the step ends, what it records and what it calls.
fn publish_refused(
    forge: FakeForge,
    effects: Vec<Effect>,
) -> (
    Result<StepReport, Box<ServiceOut>>,
    Vec<EffectStatus>,
    Vec<String>,
) {
    let forge = Arc::new(forge);
    let mut publisher = publisher(&forge, &Arc::new(silent()));
    let (published, recorded) = Run::all().try_publish(&mut publisher, 1, effects);
    (published, statuses(&recorded), forge.calls())
}

#[test]
fn an_effect_github_refuses_while_out_of_service_holds_the_step_back() {
    for (failure, kind) in [
        (ServiceFailure::Unauthenticated, BlockKind::SignedOut),
        (ServiceFailure::Transient, BlockKind::Unreachable),
    ] {
        let forge = FakeForge {
            pr_error: Some(github_error(ServiceFailure::Transient)),
            out: Some(github_error(failure)),
            ..FakeForge::at("abc")
        };
        let effects = vec![push(), Effect::PrCreate(pr_effect(None))];

        let (published, recorded, calls) = publish_refused(forge, effects);

        let ServiceOut { service, block } = *published.unwrap_err();
        assert_eq!(service, github());
        assert_eq!((block.kind, block.message), (kind, format!("{failure:?}")));
        assert_eq!(recorded, [EffectStatus::Executed]);
        assert_eq!(calls.last().unwrap(), "check");
    }
}

#[test]
fn effects_already_done_in_the_attempt_do_not_run_again() {
    let bridge = Arc::new(FakeBridge::answering(|_, _| {
        ok(json!({ "identifier": "ENG-1", "changed": true }))
    }));
    let effects = vec![
        Effect::LinearState {
            state: "review".into(),
        },
        Effect::PrReady { repo: "r1".into() },
    ];
    let mut run = Run::all();
    run.done = 1;

    let forge = Arc::new(FakeForge::with_pr(true));
    let (report, recorded) = run.publish(&mut publisher(&forge, &bridge), 1, effects);

    assert_eq!(report.outcome, StepOutcome::Success);
    assert_eq!(statuses(&recorded), [EffectStatus::Executed]);
    assert_eq!(recorded[0].effect, "github.pr_ready");
    assert!(bridge.calls().is_empty());
}

fn effect_of_attempt(attempt: u32, effect: &str, status: EffectStatus) -> RunEvent {
    RunEvent::EffectRecorded {
        item: ITEM.into(),
        step: "publish".into(),
        attempt,
        effect: effect.into(),
        status,
        detail: None,
        reference: None,
        warnings: Vec::new(),
        output: None,
    }
}

fn done_in_second_attempt(history: &[RunEvent], effects: &[Effect]) -> Vec<RunEvent> {
    let step = step(effects.to_vec());
    let request = StepRequest {
        item: ITEM,
        step: &step,
        attempt: 2,
        stage: None,
        active_time_left: Duration::from_secs(60),
    };
    done_effects(history, &request, effects)
}

#[test]
fn an_attempt_goes_on_from_its_first_effect_that_did_not_go_through() {
    let pushed = effect_of_attempt(2, "git.push", EffectStatus::Reconciled);
    let history = [
        effect_of_attempt(1, "git.push", EffectStatus::Executed),
        effect_of_attempt(1, "github.pr_ready", EffectStatus::Executed),
        pushed.clone(),
        effect_of_attempt(2, "github.pr_ready", EffectStatus::Failed),
    ];
    let effects = [push(), Effect::PrReady { repo: "r1".into() }];

    assert_eq!(done_in_second_attempt(&history, &effects), [pushed]);
}

#[test]
fn an_effect_an_older_version_recorded_again_counts_as_done_once() {
    let pushed = effect_of_attempt(2, "git.push", EffectStatus::Executed);
    let history = [
        pushed.clone(),
        effect_of_attempt(2, "git.push", EffectStatus::Reconciled),
    ];
    let effects = [push(), push()];

    assert_eq!(done_in_second_attempt(&history, &effects), [pushed]);
}

#[test]
fn a_push_that_does_not_reach_github_holds_the_step_back() {
    let forge = FakeForge {
        push_error: Some(github_error(ServiceFailure::Transient)),
        out: Some(github_error(ServiceFailure::Unauthenticated)),
        ..FakeForge::at("abc")
    };
    let (published, recorded, _) = publish_refused(forge, vec![push()]);
    assert_eq!(published.unwrap_err().block.kind, BlockKind::SignedOut);
    assert_eq!(recorded, []);
}

#[test]
fn a_rate_limit_holds_the_step_back_without_asking_github() {
    let forge = FakeForge {
        pr_error: Some(github_error(ServiceFailure::RateLimited)),
        ..FakeForge::at("abc")
    };
    let (published, _, calls) = publish_refused(forge, vec![Effect::PrCreate(pr_effect(None))]);
    assert_eq!(published.unwrap_err().block.kind, BlockKind::UsageLimit);
    assert_eq!(calls, ["open wtm/demo/1"]);
}

#[test]
fn a_failure_while_github_answers_is_the_effects_own() {
    for failure in [ServiceFailure::Transient, ServiceFailure::Unauthenticated] {
        let forge = FakeForge {
            pr_error: Some(github_error(failure)),
            ..FakeForge::at("abc")
        };
        let (published, recorded, _) =
            publish_refused(forge, vec![Effect::PrCreate(pr_effect(None))]);
        assert_eq!(published.unwrap().cause, Some(format!("{failure:?}")));
        assert_eq!(recorded, [EffectStatus::Failed]);
    }
}

#[test]
fn a_rejected_push_or_a_missing_permission_fails_without_asking_github() {
    for failure in [ServiceFailure::Other, ServiceFailure::NoAccess] {
        let forge = FakeForge {
            push_error: Some(github_error(failure)),
            out: Some(github_error(ServiceFailure::Transient)),
            ..FakeForge::at("abc")
        };
        let (published, recorded, calls) = publish_refused(forge, vec![push()]);
        assert_eq!(published.unwrap().outcome, StepOutcome::Failure);
        assert_eq!(recorded, [EffectStatus::Failed]);
        assert!(!calls.contains(&"check".to_string()));
    }
}

#[test]
fn cli_forge_tells_a_refused_push_from_one_that_did_not_arrive() {
    let (_remote, clone) = clone_with_remote();
    let forge = CliForge::with("gh", isolated_git());
    let push = || {
        let timeout = Duration::from_secs(60);
        let pushed = forge.push(&clone.0, "wtm/x", None, &[], timeout);
        pushed.unwrap_err().failure
    };
    hook(&clone.0, "#!/bin/sh\necho connection refused >&2\nexit 1\n");
    assert_eq!(push(), ServiceFailure::Other);
    let failing = "echo '! [remote rejected] x -> x (Internal Server Error)' >&2";
    hook(&clone.0, &format!("#!/bin/sh\n{failing}\nexit 1\n"));
    assert_eq!(push(), ServiceFailure::Transient);

    git(
        &clone.0,
        &["remote", "set-url", "origin", "/nonexistent/wtm-remote"],
    );
    assert_eq!(push(), ServiceFailure::Transient);
    let unread = forge.remote_head(&clone.0, "wtm/x").unwrap_err();
    assert_eq!(unread.failure, ServiceFailure::Transient);
}

#[test]
fn cli_forge_checks_github_with_a_query_of_the_owner() {
    let gh = FakeGh::new(false);
    gh.forge.check().unwrap();
    assert_eq!(
        gh.calls(),
        ["api graphql --hostname github.com -f query=query { viewer { login } }"]
    );

    let error = FakeGh::new(true).forge.check().unwrap_err();
    assert_eq!(error.failure, ServiceFailure::Unauthenticated);
}

struct FakeGh {
    dir: TempDir,
    forge: CliForge,
}

impl FakeGh {
    fn new(fail: bool) -> Self {
        let dir = TempDir::new("gh");
        let program = dir.0.join("gh");
        write_executable(&program, FAKE_GH);
        let mut env = vec![(
            "FAKE_GH_DIR".to_string(),
            dir.0.to_string_lossy().into_owned(),
        )];
        if fail {
            env.push(("FAKE_GH_FAIL".into(), "1".into()));
        }
        let forge = CliForge::with(&program.to_string_lossy(), env);
        Self { dir, forge }
    }

    fn write(&self, file: &str, contents: &str) {
        fs::write(self.dir.0.join(file), contents).unwrap();
    }

    fn calls(&self) -> Vec<String> {
        let calls = fs::read_to_string(self.dir.0.join("calls")).unwrap_or_default();
        calls.lines().map(String::from).collect()
    }
}

#[test]
fn cli_forge_finds_creates_and_edits_pull_requests_with_gh() {
    let gh = FakeGh::new(false);
    let worktree = &gh.dir.0;
    gh.write("list.json", "[]");
    gh.write("created.json", PR_JSON);
    assert_eq!(gh.forge.open_pull_request(worktree, "wtm/x").unwrap(), None);
    let new = NewPullRequest {
        branch: "wtm/x".into(),
        title: "T".into(),
        body: "B".into(),
        draft: true,
        assignee: "@me".into(),
    };

    let created = gh.forge.create_pull_request(worktree, &new).unwrap();
    gh.forge
        .edit_pull_request(worktree, 7, Some("T2"), Some("B2"))
        .unwrap();
    gh.forge.edit_pull_request(worktree, 7, None, None).unwrap();
    gh.forge.set_draft(worktree, 7, true).unwrap();
    gh.forge.set_draft(worktree, 7, false).unwrap();
    gh.forge.comment(worktree, 7, "hi").unwrap();

    assert_eq!(
        created,
        PullRequest {
            number: 7,
            url: "https://github.com/o/r/pull/7".into(),
            title: "T".into(),
            body: String::new(),
            draft: true,
        }
    );
    assert_eq!(
        gh.calls()[1..],
        [
            "pr create --head wtm/x --title T --body B --assignee @me --draft",
            "pr list --head wtm/x --state open --limit 1 --json number,url,title,body,isDraft",
            "pr edit 7 --title T2 --body B2",
            "pr edit 7",
            "pr ready 7 --undo",
            "pr ready 7",
            "pr comment 7 --body hi",
        ]
    );
}

#[test]
fn cli_forge_reads_pr_comments_for_a_marker() {
    let gh = FakeGh::new(false);
    gh.write(
        "view.json",
        r#"{"comments":[{"body":"x <!-- m -->"},{"author":"bot"}]}"#,
    );
    assert!(gh.forge.has_comment(&gh.dir.0, 7, "<!-- m -->").unwrap());
    assert!(!gh.forge.has_comment(&gh.dir.0, 7, "<!-- n -->").unwrap());
    gh.write("view.json", "not json");
    assert!(gh
        .forge
        .has_comment(&gh.dir.0, 7, "m")
        .unwrap_err()
        .to_string()
        .starts_with("gh pr view"));
}

#[test]
fn cli_forge_reports_gh_failures_and_unreadable_answers() {
    let failing = FakeGh::new(true);
    let error = failing
        .forge
        .open_pull_request(&failing.dir.0, "wtm/x")
        .unwrap_err();
    assert_eq!(error.failure, ServiceFailure::Unauthenticated);
    assert_eq!(
        error.to_string(),
        "gh pr list: GitHub CLI is not signed in. Run gh auth login --hostname github.com: not logged in"
    );

    let gh = FakeGh::new(false);
    let worktree = &gh.dir.0;
    gh.write("list.json", "{");
    assert!(gh.forge.open_pull_request(worktree, "b").is_err());
    gh.write("list.json", r#"[{"url":"u","title":"t"}]"#);
    assert_eq!(
        gh.forge
            .open_pull_request(worktree, "b")
            .unwrap_err()
            .to_string(),
        "gh answered a PR without number"
    );
    gh.write("list.json", r#"[{"number":1,"title":"t"}]"#);
    assert_eq!(
        gh.forge
            .open_pull_request(worktree, "b")
            .unwrap_err()
            .to_string(),
        "gh answered a PR without url"
    );
    gh.write("list.json", "[]");
    gh.write("created.json", "[]");
    let new = NewPullRequest {
        branch: "b".into(),
        title: "T".into(),
        body: String::new(),
        draft: false,
        assignee: "@me".into(),
    };
    assert_eq!(
        gh.forge
            .create_pull_request(worktree, &new)
            .unwrap_err()
            .to_string(),
        "gh pr create: no open PR for b afterwards"
    );
}

#[test]
fn failure_output_keeps_its_tail_on_a_character_boundary() {
    let output = format!("{}a", "é".repeat(3000));
    let kept = tail(&output);
    assert!(kept.len() < 4 * 1024 && kept.ends_with("éa"));
}

fn recorded(item: &str, effect: &str, status: EffectStatus, reference: Option<&str>) -> RunEvent {
    RunEvent::EffectRecorded {
        item: item.into(),
        step: "publish".into(),
        attempt: 1,
        effect: effect.into(),
        status,
        detail: None,
        reference: reference.map(String::from),
        warnings: Vec::new(),
        output: None,
    }
}

#[test]
fn the_published_pull_request_is_the_last_one_the_items_pr_effects_referenced() {
    let events = [
        recorded(
            ITEM,
            "github.pr_create",
            EffectStatus::Executed,
            Some("https://github.com/acme/api/pull/3"),
        ),
        recorded(
            ITEM,
            "github.pr_update",
            EffectStatus::Reconciled,
            Some("https://github.com/acme/api/pull/4/"),
        ),
        recorded(
            ITEM,
            "github.pr_comment",
            EffectStatus::Failed,
            Some("https://github.com/acme/api/pull/5"),
        ),
        recorded(
            ITEM,
            "github.pr_ready",
            EffectStatus::Executed,
            Some("not a PR"),
        ),
        recorded(ITEM, "github.pr_ready", EffectStatus::Executed, None),
        recorded(
            ITEM,
            "git.push",
            EffectStatus::Executed,
            Some("https://github.com/acme/api/pull/6"),
        ),
        recorded(
            "other",
            "github.pr_create",
            EffectStatus::Executed,
            Some("https://github.com/acme/api/pull/7"),
        ),
    ];

    assert_eq!(
        published_pull_request(&events, ITEM),
        [
            ("pr.number", "4".to_string()),
            ("pr.url", "https://github.com/acme/api/pull/4/".to_string())
        ]
    );
    assert_eq!(published_pull_request(&events[2..], ITEM), []);
}

#[test]
fn the_published_issue_is_the_last_one_the_items_linear_effects_referenced() {
    let events = [
        recorded(ITEM, "linear.upsert", EffectStatus::Executed, Some("ENG-1")),
        recorded(
            ITEM,
            "linear.state",
            EffectStatus::Reconciled,
            Some("ENG-2"),
        ),
        recorded(ITEM, "linear.state", EffectStatus::Failed, Some("ENG-3")),
        recorded(ITEM, "git.push", EffectStatus::Executed, Some("abc")),
        recorded(
            "other",
            "linear.upsert",
            EffectStatus::Executed,
            Some("ENG-4"),
        ),
    ];

    assert_eq!(
        published_issue(&events, ITEM),
        [("tracker.issue", "ENG-2".to_string())]
    );
    assert_eq!(published_issue(&events[2..], ITEM), []);
}

#[test]
fn effects_render_the_pr_an_earlier_step_published_until_one_of_theirs_finds_another() {
    let forge = Arc::new(FakeForge::with_pr(true));
    let bridge = Arc::new(FakeBridge::answering(|_, _| {
        ok(json!({ "status": "appended", "path": "/vault/t1.md" }))
    }));
    let mut run = Run::all();
    run.published = vec![
        ("pr.number", "3".into()),
        ("pr.url", "https://github.com/acme/api/pull/3".into()),
    ];
    let entry = |entry: &str| Effect::TaskLog {
        entry: entry.into(),
    };
    let effects = vec![
        entry("Integrated {pr.url} (#{pr.number})"),
        Effect::PrReady { repo: "r1".into() },
        entry("Ready {pr.url}"),
    ];

    let (report, _) = run.publish(&mut publisher(&forge, &bridge), 1, effects);

    assert_eq!(report.outcome, StepOutcome::Success);
    let entries: Vec<_> = bridge
        .calls()
        .iter()
        .map(|(_, params)| params["entry"].clone())
        .collect();
    assert_eq!(
        entries,
        [
            "Integrated https://github.com/acme/api/pull/3 (#3)",
            "Ready https://github.com/o/r/pull/7"
        ]
    );
}

fn linear_failure(details: Value) -> Value {
    json!({ "ok": false, "error": {
        "code": "linear_failed",
        "message": "Linear said no",
        "details": details,
    } })
}

#[test]
fn a_linear_failure_keeps_its_kind_across_the_app() {
    let limited = json!({ "service": "linear", "failure": "rate_limited", "retryAfterMs": 3000 });
    let error = operation(linear_failure(limited)).unwrap_err();
    assert_eq!(error.service, Some(Service::Linear));
    assert_eq!(error.failure, ServiceFailure::RateLimited);
    assert_eq!(error.retry_after, Some(Duration::from_secs(3)));
    assert_eq!(error.to_string(), "Linear said no");

    for unknown in [
        Value::Null,
        json!({ "service": "other", "failure": "transient" }),
        json!({ "service": "linear", "failure": "new" }),
    ] {
        let error = operation(linear_failure(unknown)).unwrap_err();
        assert_eq!(error, ServiceError::from("Linear said no"));
    }
}

/// How moving the item's issue ends when Linear fails it with `failure`, and what else it asks.
fn move_failing(
    failure: &'static str,
    linear: FakeLinear,
) -> (
    Result<StepReport, Box<ServiceOut>>,
    Vec<EffectStatus>,
    Vec<String>,
) {
    let bridge = Arc::new(FakeBridge::answering(move |_, _| {
        linear_failure(json!({ "service": "linear", "failure": failure, "retryAfterMs": 60_000 }))
    }));
    let forge = Arc::new(FakeForge {
        out: Some(github_error(ServiceFailure::Transient)),
        ..FakeForge::at("abc")
    });
    let linear = Arc::new(linear);
    let mut publisher = publisher_with(&forge, &bridge, &linear);
    let moved = Effect::LinearState {
        state: "Done".into(),
    };
    let (published, recorded) = Run::all().try_publish(&mut publisher, 1, vec![push(), moved]);
    assert!(!forge.calls().contains(&"check".to_string()));
    (published, statuses(&recorded), linear.checked())
}

#[test]
fn an_effect_linear_refuses_while_out_of_service_holds_the_step_back() {
    for (failure, out, kind) in [
        (
            "unauthenticated",
            ServiceFailure::Unauthenticated,
            BlockKind::SignedOut,
        ),
        (
            "transient",
            ServiceFailure::Transient,
            BlockKind::Unreachable,
        ),
    ] {
        let (published, recorded, checked) = move_failing(failure, FakeLinear::out(out));

        let ServiceOut { service, block } = *published.unwrap_err();
        assert_eq!(service, linear("w1"));
        assert_eq!((block.kind, block.message), (kind, format!("{out:?}")));
        assert_eq!(recorded, [EffectStatus::Executed]);
        assert_eq!(checked, ["w1"]);
    }
}

#[test]
fn a_linear_rate_limit_holds_the_step_back_until_it_renews_without_asking() {
    let (published, _, checked) = move_failing("rate_limited", FakeLinear::default());

    let block = published.unwrap_err().block;
    assert_eq!(block.kind, BlockKind::UsageLimit);
    assert!(block.renews_at.is_some());
    assert_eq!(checked, Vec::<String>::new());
}

#[test]
fn a_failure_while_linear_answers_is_the_effects_own() {
    for (failure, checks) in [("transient", 1), ("unauthenticated", 1), ("other", 0)] {
        let (published, recorded, checked) = move_failing(failure, FakeLinear::default());

        assert_eq!(published.unwrap().cause, Some("Linear said no".into()));
        assert_eq!(recorded, [EffectStatus::Executed, EffectStatus::Failed]);
        assert_eq!(checked.len(), checks);
    }
}

#[test]
fn an_outage_of_a_service_no_effect_uses_holds_nothing_back() {
    let bridge = Arc::new(FakeBridge::answering(|_, _| {
        linear_failure(json!({ "service": "slack", "failure": "transient" }))
    }));
    let forge = Arc::new(FakeForge::at("abc"));
    let moved = Effect::LinearState {
        state: "Done".into(),
    };

    let (report, _) = Run::all().publish(&mut publisher(&forge, &bridge), 1, vec![moved]);

    assert_eq!(report.cause, Some("Linear said no".into()));
}
