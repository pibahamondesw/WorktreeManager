//! The watchers `event` waits name: `pr_checks` decides a PR's checks and review on its exact
//! HEAD, `pr_integrated` whether its changes reached the base branch, `command` what a script of
//! the automation answers. GitHub and scripts are polled in the background, one at a time per
//! key and backing off after failures, so a scheduler tick never blocks on them; a verdict only
//! uses what was polled since the attempt was armed, and a wait expires only on an answer asked
//! for after its deadline, since the machine may have slept or GitHub been down until then.

mod command;
mod forge;
mod grouped;
mod pr_checks;
mod pr_integrated;
mod script;
#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use command::CommandWatcher;
pub use forge::{CliWatchForge, WatchForge};
pub(super) use grouped::GroupedQuery;
use pr_checks::{BotLgtm, PrChecks};
use pr_integrated::PrIntegrated;
use script::ShellScripts;

use super::definition::TargetRepo;
use super::instants::parse_rfc3339;
use super::publish::pushed_commits;
use super::store::events::{EffectStatus, RunEvent};
use super::wait::{Watch, WatchVerdict, Watchers};
use wtm_base::service::{ServiceError, ServiceFailure};

pub const PR_CHECKS: &str = "pr_checks";
pub const PR_INTEGRATED: &str = "pr_integrated";
pub const COMMAND: &str = "command";
const CONFLICT: &str = "conflict";
const PR_CLOSED: &str = "pr_closed";
const NO_CHECKOUT: &str = "no_checkout";
/// Below this many GraphQL points left, GitHub is not asked again until the limit resets.
const RATE_LIMIT_FLOOR: u64 = 100;
const DEFAULT_INTERVAL_SECS: u64 = 60;
const MAX_BACKOFF_MS: u64 = 15 * 60 * 1000;
/// What was fetched for a PR no wait asked about for this long is dropped.
const FORGET_AFTER_MS: u64 = 24 * 60 * 60 * 1000;

/// The watchers the engine registers, reading GitHub through `forge`.
pub fn registry(forge: Arc<dyn WatchForge>) -> Watchers {
    registry_with(forge, Arc::new(|job| drop(thread::spawn(job))))
}

fn registry_with(forge: Arc<dyn WatchForge>, spawn: Spawn) -> Watchers {
    let github = Arc::new(Github::new(forge));
    Watchers::default()
        .with(
            PR_CHECKS,
            Arc::new(PrChecks::new(github.clone(), spawn.clone())),
        )
        .with(
            PR_INTEGRATED,
            Arc::new(PrIntegrated::new(github, spawn.clone())),
        )
        .with(
            COMMAND,
            Arc::new(CommandWatcher::new(Arc::new(ShellScripts), spawn)),
        )
}

/// Runs a fetch off the caller's thread.
type Spawn = Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;

/// The params the validator normalized for either watcher.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct WatchParams {
    /// Context names, or prefixes ending in `*`.
    required: Vec<String>,
    /// Context names, or prefixes ending in `*`, that do not count when `required` is empty.
    ignore: Vec<String>,
    /// Context names, or prefixes ending in `*`, that must appear when `required` is empty.
    expect: Vec<String>,
    bot_lgtm: Option<BotLgtm>,
    unresolved_threads: u64,
    request_review_comment: Option<String>,
    interval_secs: Option<u64>,
    /// The repository whose worktree finds the PR by branch and checks the base branch.
    repo: Option<String>,
}

impl WatchParams {
    fn of(params: &Map<String, Value>) -> Result<Self, WatchVerdict> {
        serde_json::from_value(Value::Object(params.clone()))
            .map_err(|error| WatchVerdict::Failed(format!("invalid_params: {error}"), None))
    }

    fn interval_ms(&self) -> u64 {
        self.interval_secs.unwrap_or(DEFAULT_INTERVAL_SECS) * 1000
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PullRequestRef {
    pub(super) owner: String,
    pub(super) name: String,
    pub(super) number: u64,
}

impl PullRequestRef {
    pub(super) fn parse(url: &str) -> Option<Self> {
        let path = url.strip_prefix("https://github.com/")?;
        let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
        let [owner, name, "pull", number] = parts.as_slice() else {
            return None;
        };
        Some(Self {
            owner: owner.to_string(),
            name: name.to_string(),
            number: number.parse().ok().filter(|number| *number > 0)?,
        })
    }
}

impl fmt::Display for PullRequestRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}#{}", self.owner, self.name, self.number)
    }
}

/// Where a wait finds its PR: the one the item's `github.pr_*` effects referenced, otherwise the
/// PR of the task's branch in the repository's worktree.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    Published(PullRequestRef),
    Branch { worktree: PathBuf, branch: String },
}

impl Target {
    fn of(watch: &Watch, params: &WatchParams) -> Result<Self, WatchVerdict> {
        if let Some(pr) = published_pull_request(watch) {
            return Ok(Self::Published(pr));
        }
        let task = watch.task.ok_or_else(|| failed("no_task"))?;
        let worktree =
            worktree(watch, params.repo.as_deref()).ok_or_else(|| failed("no_worktree"))?;
        Ok(Self::Branch {
            worktree,
            branch: task.branch.clone(),
        })
    }

    fn key(&self) -> String {
        match self {
            Self::Published(pr) => pr.to_string(),
            Self::Branch { worktree, branch } => format!("{}@{branch}", worktree.display()),
        }
    }

    fn resolve(&self, forge: &dyn WatchForge) -> Result<PullRequestRef, FetchError> {
        match self {
            Self::Published(pr) => Ok(pr.clone()),
            Self::Branch { worktree, branch } => {
                let url = forge
                    .branch_pull_request(worktree, branch)
                    .map_err(|error| unlisted(error, worktree))?
                    .ok_or_else(|| FetchError::Absent(format!("No PR has {branch} as its head")))?;
                PullRequestRef::parse(&url)
                    .ok_or_else(|| FetchError::Absent(format!("Not a GitHub PR: {url}")))
            }
        }
    }
}

/// A Test run stages its push and PR, so there is no PR to watch: the wait follows its success
/// route at once, recording that it was staged.
fn staged(watcher: &str) -> WatchVerdict {
    staged_because(watcher, "a Test run stages its PR")
}

fn staged_because(watcher: &str, reason: &str) -> WatchVerdict {
    WatchVerdict::Succeeded(Some(json!({
        "verdict": "staged",
        "detail": format!("{watcher} not watched: {reason}"),
    })))
}

/// The wait's deadline passed with nothing decided.
fn expired(evidence: Value) -> WatchVerdict {
    let mut evidence = evidence;
    evidence["verdict"] = json!("expired");
    WatchVerdict::Failed("timeout".into(), Some(evidence))
}

fn failed(cause: &str) -> WatchVerdict {
    WatchVerdict::Failed(cause.to_string(), None)
}

/// The newest PR the item's effects referenced, unless they referenced several repositories.
fn published_pull_request(watch: &Watch) -> Option<PullRequestRef> {
    let referenced: Vec<PullRequestRef> = watch
        .history
        .iter()
        .filter_map(|logged| match &logged.event {
            RunEvent::EffectRecorded {
                item,
                effect,
                status: EffectStatus::Executed | EffectStatus::Reconciled,
                reference: Some(reference),
                ..
            } if item == watch.item && effect.starts_with("github.pr_") => {
                PullRequestRef::parse(reference)
            }
            _ => None,
        })
        .collect();
    let repositories: BTreeSet<_> = referenced.iter().map(|pr| (&pr.owner, &pr.name)).collect();
    (repositories.len() == 1).then(|| referenced.last().cloned())?
}

/// The commit the item's `git.push` effects published last.
fn pushed_head(watch: &Watch) -> Option<String> {
    pushed_commits(watch.history.iter().map(|logged| &logged.event), watch.item).pop()
}

/// GitHub's answer on whether a PR merges cleanly into its base; `UNKNOWN` until it has computed
/// it, which a query starts.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Mergeability {
    Mergeable,
    Conflicting,
    #[serde(other)]
    Unknown,
}

/// A PR someone closed needs its owner: a repair would only publish it again, so the item
/// blocks whatever `on_fail` says. `how` completes "The PR <url> was …" for the Inbox.
fn closed(evidence: Value, how: &str) -> WatchVerdict {
    let mut evidence = evidence;
    evidence["verdict"] = json!(PR_CLOSED);
    let pr = evidence["pr"].as_str().unwrap_or_default().to_string();
    evidence["summary"] = json!(format!("The PR {pr} was {how}"));
    WatchVerdict::Blocked(PR_CLOSED.into(), Some(evidence))
}

/// A PR that conflicts with its base fails the wait, so `on_fail` can send it to be rebased.
fn conflict(evidence: Value, base: &str) -> WatchVerdict {
    let mut evidence = evidence;
    evidence["verdict"] = json!(CONFLICT);
    evidence["conflict"] = json!(format!(
        "The PR conflicts with {base}: rebase it onto origin/{base} and resolve the conflicts"
    ));
    WatchVerdict::Failed(CONFLICT.into(), Some(evidence))
}

/// A PR closed without merging whose base branch has nowhere to be checked fails the wait, so the
/// item stops with the reason instead of waiting for an answer that cannot come.
fn unchecked(evidence: Value, base: &str) -> WatchVerdict {
    let mut evidence = evidence;
    evidence["verdict"] = json!(NO_CHECKOUT);
    let pr = evidence["pr"].as_str().unwrap_or_default().to_string();
    evidence["summary"] = json!(format!(
        "The PR {pr} was closed without merging, and neither the task's worktree nor the repository's main checkout is there to check whether its changes are on {base}"
    ));
    WatchVerdict::Failed(NO_CHECKOUT.into(), Some(evidence))
}

/// Where a closed PR's base branch is checked: the task's worktree of `repo`, or the repository's
/// main checkout, while it is on disk, once the task is gone.
fn base_checkout(watch: &Watch, repo: Option<&str>) -> Option<PathBuf> {
    worktree(watch, repo).or_else(|| main_checkout(watch.repos, repo))
}

fn main_checkout(repos: &[TargetRepo], repo: Option<&str>) -> Option<PathBuf> {
    let target = match repo {
        Some(repo) => repos.iter().find(|target| target.id == repo)?,
        None => repos.first()?,
    };
    let checkout = PathBuf::from(target.local_path.as_deref()?);
    checkout.is_dir().then_some(checkout)
}

fn worktree(watch: &Watch, repo: Option<&str>) -> Option<PathBuf> {
    let task = watch.task?;
    let folder = match repo {
        Some(repo) => task.worktree(repo)?,
        None => task.folders.first()?,
    };
    Some(PathBuf::from(folder))
}

fn epoch_ms(instant: &str) -> Option<u64> {
    parse_rfc3339(instant).map(|instant| instant.as_millisecond().max(0) as u64)
}

/// GitHub's GraphQL rate limit, as queries that ask for `rateLimit` report it: once few points
/// are left, GitHub is not asked again until it resets.
#[derive(Default)]
pub(super) struct RateLimit {
    resumes_at_ms: AtomicU64,
}

impl RateLimit {
    pub(super) fn check(&self, now_ms: u64) -> Result<(), String> {
        let resumes_at_ms = self.resumes_at_ms.load(Ordering::SeqCst);
        if now_ms < resumes_at_ms {
            return Err(format!(
                "GitHub's rate limit is nearly spent until {resumes_at_ms}"
            ));
        }
        Ok(())
    }

    pub(super) fn observe(&self, answer: &Value, now_ms: u64) {
        let limit = &answer["data"]["rateLimit"];
        if limit["remaining"]
            .as_u64()
            .is_some_and(|remaining| remaining < RATE_LIMIT_FLOOR)
        {
            let resets_at_ms = limit["resetAt"].as_str().and_then(epoch_ms);
            self.resumes_at_ms
                .store(resets_at_ms.unwrap_or(now_ms), Ordering::SeqCst);
        }
    }
}

/// Why a fetch has nothing to judge.
#[derive(Clone, Debug, PartialEq, Eq)]
enum FetchError {
    /// The answer is that there is nothing to read, such as a branch without a PR.
    Absent(String),
    /// Nothing usable was answered, so what is awaited may have happened already.
    Unanswered(ServiceError),
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent(message) => f.write_str(message),
            Self::Unanswered(error) => error.fmt(f),
        }
    }
}

impl From<String> for FetchError {
    fn from(message: String) -> Self {
        Self::Unanswered(message.into())
    }
}

impl From<ServiceError> for FetchError {
    fn from(error: ServiceError) -> Self {
        match error.failure {
            ServiceFailure::NoAccess => Self::Absent(error.into()),
            _ => Self::Unanswered(error),
        }
    }
}

impl From<FetchError> for ServiceError {
    fn from(error: FetchError) -> Self {
        match error {
            FetchError::Absent(message) => message.into(),
            FetchError::Unanswered(error) => error,
        }
    }
}

/// Why a branch's PR could not be looked for. A remote outside GitHub or a worktree gone from disk
/// never gets better, so it counts as an answer and lets the wait expire.
fn unlisted(error: ServiceError, worktree: &Path) -> FetchError {
    if error.failure == ServiceFailure::Other || !worktree.is_dir() {
        return FetchError::Absent(error.into());
    }
    error.into()
}

/// GitHub's GraphQL API, paused until the rate limit resets once few points are left.
struct Github {
    forge: Arc<dyn WatchForge>,
    rate_limit: RateLimit,
}

impl Github {
    fn new(forge: Arc<dyn WatchForge>) -> Self {
        Self {
            forge,
            rate_limit: RateLimit::default(),
        }
    }

    fn query(&self, query: &str, variables: Value, now_ms: u64) -> Result<Value, FetchError> {
        self.rate_limit.check(now_ms)?;
        let answer = self.forge.graphql(query, variables)?;
        self.rate_limit.observe(&answer, now_ms);
        Ok(answer)
    }

    /// Each PR's node with `fields`, asked in grouped queries of up to `batch` PRs.
    fn pull_requests(
        &self,
        fields: &str,
        prs: &[PullRequestRef],
        batch: usize,
        now_ms: u64,
    ) -> Vec<Result<Value, FetchError>> {
        prs.chunks(batch)
            .flat_map(|chunk| self.grouped(fields, chunk, now_ms))
            .collect()
    }

    fn grouped(
        &self,
        fields: &str,
        prs: &[PullRequestRef],
        now_ms: u64,
    ) -> Vec<Result<Value, FetchError>> {
        let query = GroupedQuery::of(prs);
        let text = query.text(fields, "rateLimit { remaining resetAt }");
        let answer = match self.query(&text, query.variables(), now_ms) {
            Ok(answer) => answer,
            Err(error) => return prs.iter().map(|_| Err(error.clone())).collect(),
        };
        prs.iter()
            .map(|pr| match query.node(&answer, pr) {
                Ok(Some(node)) => Ok(node),
                Ok(None) => Err(FetchError::Absent(format!("GitHub has no PR {pr}"))),
                Err(error) => Err(error.into()),
            })
            .collect()
    }

    /// Finds each job's PR, reads them with `fields` in grouped queries of up to `batch` PRs and
    /// `read`s each answer, delivering each job's result by its index as soon as it is ready: a
    /// slow or failing job leaves the others alone.
    fn read_all<T: Send>(
        &self,
        fields: &str,
        batch: usize,
        jobs: Vec<PrJob>,
        now_ms: u64,
        read: impl Fn(&Value, PrJob) -> Result<T, String> + Sync,
        deliver: &Deliver<'_, T>,
    ) {
        let forge = self.forge.as_ref();
        let found: Vec<Result<PullRequestRef, FetchError>> = thread::scope(|scope| {
            let finding: Vec<_> = jobs
                .iter()
                .map(|job| scope.spawn(|| job.target.resolve(forge)))
                .collect();
            finding
                .into_iter()
                .map(|found| found.join().unwrap())
                .collect()
        });
        let prs: Vec<PullRequestRef> = found.iter().filter_map(|pr| pr.clone().ok()).collect();
        let mut nodes = self.pull_requests(fields, &prs, batch, now_ms).into_iter();
        let read = &read;
        thread::scope(|scope| {
            for (index, (pr, job)) in found.into_iter().zip(jobs).enumerate() {
                let node = pr.and_then(|_| nodes.next().expect("a node per PR found"));
                scope.spawn(move || deliver(index, node.and_then(|node| Ok(read(&node, job)?))));
            }
        });
    }
}

/// Records the result of the job at an index.
type Deliver<'a, T> = dyn Fn(usize, Result<T, FetchError>) + Sync + 'a;

/// A PR a watcher fetches: where to find it, and where to check its base branch once closed.
struct PrJob {
    target: Target,
    checkout: Option<PathBuf>,
}

fn deserialize<T: DeserializeOwned>(node: &Value) -> Result<T, String> {
    T::deserialize(node).map_err(|error| format!("Unexpected GitHub answer: {error}"))
}

/// What was last fetched under each key, refreshed in the background once due.
struct Polls<T> {
    entries: Mutex<HashMap<String, Poll<T>>>,
    spawn: Spawn,
    pace: Pace<T>,
}

/// How long after a fetch started the next one is due, given the interval asked for and the
/// fetches and failures in a row under the key, this one included.
type Pace<T> = fn(&Result<T, FetchError>, u64, &Streak) -> u64;

#[derive(Default)]
struct Streak {
    fetches: u32,
    failures: u32,
}

struct Poll<T> {
    /// The latest fetch and when it started.
    latest: Option<(u64, Arc<T>)>,
    /// When the latest fetch that got an answer started, even one with nothing to read.
    answered_at_ms: Option<u64>,
    due_at_ms: u64,
    streak: Streak,
    /// Why the latest fetch failed, while it is among `streak.failures`.
    error: Option<ServiceError>,
    fetching: bool,
    asked_at_ms: u64,
}

impl<T> Poll<T> {
    fn fresh(&self, since_ms: u64) -> bool {
        self.latest.as_ref().is_some_and(|(at, _)| *at >= since_ms)
    }

    fn new() -> Self {
        Self {
            latest: None,
            answered_at_ms: None,
            due_at_ms: 0,
            streak: Streak::default(),
            error: None,
            fetching: false,
            asked_at_ms: 0,
        }
    }
}

/// What is known under a key, read at once so that both come from the same fetches.
struct Polled<T> {
    /// The latest fetch, if it started since the moment asked for.
    latest: Option<Arc<T>>,
    answered_at_ms: Option<u64>,
}

impl<T> Polled<T> {
    /// Whether a fetch that started at `at_ms` or later got an answer.
    fn answered_since(&self, at_ms: u64) -> bool {
        self.answered_at_ms
            .is_some_and(|answered| answered >= at_ms)
    }
}

/// Every `interval` while fetches succeed, backing off up to 15 minutes after failures.
fn steady<T>(fetched: &Result<T, FetchError>, interval_ms: u64, streak: &Streak) -> u64 {
    match fetched {
        Ok(_) => interval_ms,
        Err(_) => backoff_ms(interval_ms, streak.failures, MAX_BACKOFF_MS),
    }
}

impl<T: Send + Sync + 'static> Polls<T> {
    fn new(spawn: Spawn) -> Arc<Self> {
        Self::paced(spawn, steady)
    }

    fn paced(spawn: Spawn, pace: Pace<T>) -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::default(),
            spawn,
            pace,
        })
    }

    /// The latest fetch under `key` started at or after `since_ms`. A fetch starts once
    /// `interval_ms`, or the backoff after failures, has passed, or at once when the last one
    /// succeeded before `since_ms`; never while one is under way.
    fn latest(
        self: &Arc<Self>,
        key: &str,
        now_ms: u64,
        since_ms: u64,
        interval_ms: u64,
        fetch: impl FnOnce() -> Result<T, FetchError> + Send + 'static,
    ) -> Polled<T> {
        if self.claim(key, now_ms, since_ms) {
            let polls = Arc::clone(self);
            let key = key.to_string();
            (self.spawn)(Box::new(move || {
                let fetched = fetch();
                polls.fetched(&key, fetched, now_ms, interval_ms);
            }));
        }
        self.polled(key, since_ms)
    }

    /// Whether a fetch under `key` is due now, marking it under way when it is.
    fn claim(&self, key: &str, now_ms: u64, since_ms: u64) -> bool {
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|_, poll| {
            poll.fetching || now_ms.saturating_sub(poll.asked_at_ms) < FORGET_AFTER_MS
        });
        let poll = entries.entry(key.to_string()).or_insert_with(Poll::new);
        poll.asked_at_ms = now_ms;
        let stale = poll.streak.failures == 0 && poll.latest.is_some() && !poll.fresh(since_ms);
        let due = !poll.fetching && (now_ms >= poll.due_at_ms || stale);
        poll.fetching |= due;
        due
    }

    fn polled(&self, key: &str, since_ms: u64) -> Polled<T> {
        let entries = self.entries.lock().unwrap();
        let poll = entries.get(key);
        let fresh = poll.filter(|poll| poll.fresh(since_ms));
        Polled {
            latest: fresh
                .and_then(|poll| poll.latest.as_ref())
                .map(|(_, latest)| latest.clone()),
            answered_at_ms: poll.and_then(|poll| poll.answered_at_ms),
        }
    }

    /// The failures in a row under `key` and the latest one's error, if its last fetch failed.
    fn failures(&self, key: &str) -> Option<(u32, ServiceError)> {
        let entries = self.entries.lock().unwrap();
        let poll = entries.get(key)?;
        Some((poll.streak.failures, poll.error.clone()?))
    }

    fn fetched(
        &self,
        key: &str,
        fetched: Result<T, FetchError>,
        started_ms: u64,
        interval_ms: u64,
    ) {
        let mut entries = self.entries.lock().unwrap();
        let poll = entries.entry(key.to_string()).or_insert_with(Poll::new);
        poll.fetching = false;
        poll.streak.fetches += 1;
        match &fetched {
            Ok(_) => {
                poll.streak.failures = 0;
                poll.error = None;
            }
            Err(error) => {
                poll.streak.failures += 1;
                poll.error = Some(error.clone().into());
                log::warn!("Watching {key} failed: {error}");
            }
        }
        if !matches!(fetched, Err(FetchError::Unanswered(_))) {
            poll.answered_at_ms = Some(started_ms);
        }
        poll.due_at_ms = started_ms + (self.pace)(&fetched, interval_ms, &poll.streak);
        if let Ok(latest) = fetched {
            poll.latest = Some((started_ms, Arc::new(latest)));
        }
    }
}

/// Polls whose due fetches wait for the scheduler's tick to end, to be made together.
struct Batched<T, J> {
    polls: Arc<Polls<T>>,
    due: Mutex<Vec<Due<J>>>,
}

struct Due<J> {
    key: String,
    started_ms: u64,
    interval_ms: u64,
    job: J,
}

impl<T: Send + Sync + 'static, J: Send + 'static> Batched<T, J> {
    fn new(spawn: Spawn) -> Self {
        Self {
            polls: Polls::new(spawn),
            due: Mutex::default(),
        }
    }

    /// As [`Polls::latest`], except that a due fetch waits for [`Batched::flush`].
    fn latest(&self, key: &str, now_ms: u64, since_ms: u64, interval_ms: u64, job: J) -> Polled<T> {
        if self.polls.claim(key, now_ms, since_ms) {
            self.due.lock().unwrap().push(Due {
                key: key.to_string(),
                started_ms: now_ms,
                interval_ms,
                job,
            });
        }
        self.polls.polled(key, since_ms)
    }

    /// Makes the due fetches off the caller's thread: `fetch` delivers every job's result by its
    /// index, given the latest moment one was due.
    fn flush(&self, fetch: impl FnOnce(Vec<J>, u64, &Deliver<'_, T>) + Send + 'static) {
        let due = mem::take(&mut *self.due.lock().unwrap());
        if due.is_empty() {
            return;
        }
        let polls = self.polls.clone();
        (self.polls.spawn)(Box::new(move || {
            let now_ms = due
                .iter()
                .map(|due| due.started_ms)
                .max()
                .unwrap_or_default();
            let mut jobs = Vec::new();
            let mut keys = Vec::new();
            for Due {
                key,
                started_ms,
                interval_ms,
                job,
            } in due
            {
                jobs.push(job);
                keys.push((key, started_ms, interval_ms));
            }
            fetch(jobs, now_ms, &|index, fetched| {
                let (key, started_ms, interval_ms) = &keys[index];
                polls.fetched(key, fetched, *started_ms, *interval_ms);
            });
        }));
    }
}

/// `interval_ms` doubled for each of `times`, at most `max_ms` and never less than `interval_ms`.
/// How long to wait after `error`: what the service asks, or longer after each of `failures`.
pub(super) fn retry_ms(error: &ServiceError, interval_ms: u64, failures: u32, max_ms: u64) -> u64 {
    match error.retry_after {
        Some(wait) => interval_ms.max(wait.as_millis() as u64),
        None => backoff_ms(interval_ms, failures, max_ms),
    }
}

pub(super) fn backoff_ms(interval_ms: u64, times: u32, max_ms: u64) -> u64 {
    let doubled = interval_ms.saturating_mul(1 << times.min(16));
    doubled.min(max_ms).max(interval_ms)
}
