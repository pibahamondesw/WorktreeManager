//! `pr_checks`: the PR's required checks, a trusted bot's LGTM and its review threads, judged on
//! the exact HEAD. What it watches is per PR and HEAD: a new HEAD starts over, with its own
//! `wait_per_head` budget and its own review request.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::pr_integrated::{self, integration};
use super::{
    base_checkout, closed, conflict, deserialize, epoch_ms, expired, pushed_head, staged,
    unchecked, Batched, Github, Mergeability, Polled, PrJob, PullRequestRef, Spawn, Target,
    WatchParams, PR_CHECKS,
};
use crate::wait::{Watch, WatchVerdict, Watcher};
use wtm_base::github::CheckState;

/// The longest review or thread text kept as evidence.
const MAX_EVIDENCE_TEXT: usize = 2_000;
/// PRs per query: 20 cost GitHub 21 points and answer in about 3 s.
const BATCH: usize = 20;
const CHECKS: &str = "/commits/nodes/0/commit/statusCheckRollup/contexts";
const THREADS: &str = "/reviewThreads";

/// What `pr_checks` reads of a PR, after what `pr_integrated` reads: the first page of its checks
/// and threads, which [`OpenHead`] completes.
fn fields() -> String {
    format!(
        "{} {} {}
      reviews(last: 50) {{ nodes {{ author {{ __typename login }} state body url commit {{ oid }} }} }}
      comments(last: 30) {{ nodes {{ body createdAt }} }}",
        pr_integrated::FIELDS,
        checks_page(None),
        threads_page(None),
    )
}

fn checks_page(after: Option<&str>) -> String {
    let check = "nodes { __typename
        ... on CheckRun { name status conclusion detailsUrl checkSuite { app { databaseId } } }
        ... on StatusContext { context state targetUrl } }
        checkRunCountsByState { state count } statusContextCountsByState { state count }";
    let contexts = page("contexts", after, check);
    format!(
        "commits(last: 1) {{ nodes {{ commit {{ committedDate statusCheckRollup {{ {contexts} }} }} }} }}"
    )
}

fn threads_page(after: Option<&str>) -> String {
    let thread =
        "nodes { isResolved path line comments(first: 1) { nodes { author { login } body url } } }";
    page("reviewThreads", after, thread)
}

fn page(list: &str, after: Option<&str>, fields: &str) -> String {
    let after = after.map_or(String::new(), |cursor| {
        format!(", after: {}", json!(cursor))
    });
    format!(
        "{list}(first: 100{after}) {{ {fields} totalCount pageInfo {{ hasNextPage endCursor }} }}"
    )
}

pub(super) struct PrChecks {
    github: Arc<Github>,
    polls: Batched<PullRequest, PrJob>,
    /// The HEAD whose review each PR's request comment asked for.
    requested: Arc<Mutex<HashMap<String, String>>>,
    spawn: Spawn,
}

impl PrChecks {
    pub(super) fn new(github: Arc<Github>, spawn: Spawn) -> Self {
        Self {
            github,
            polls: Batched::new(spawn.clone()),
            requested: Arc::default(),
            spawn,
        }
    }

    fn watch(&self, params: &WatchParams, watch: &Watch) -> Result<WatchVerdict, WatchVerdict> {
        let target = Target::of(watch, params)?;
        let job = PrJob {
            target: target.clone(),
            checkout: base_checkout(watch, params.repo.as_deref()),
        };
        let polled = self.polls.latest(
            &target.key(),
            watch.now_ms,
            watch.armed_at_ms,
            params.interval_ms(),
            job,
        );
        let expected = pushed_head(watch);
        let pr = polled.latest.as_deref().filter(|pr| {
            expected
                .as_ref()
                .map_or(true, |head| *head == pr.head_ref_oid)
        });
        if let (Some(pr), Some(body)) = (pr, &params.request_review_comment) {
            self.request_review(pr, params, body);
        }
        Ok(judge(pr, &polled, expected.as_deref(), params, watch))
    }

    /// Posts the comment that asks the bot to review a HEAD it has not reviewed, once per HEAD.
    fn request_review(&self, pr: &PullRequest, params: &WatchParams, body: &str) {
        let reviewed = params
            .bot_lgtm
            .as_ref()
            .is_some_and(|bot| pr.bot_review(bot).is_some());
        if pr.state != "OPEN" || reviewed || pr.requested_since_head(body) {
            return;
        }
        let previous = self
            .requested
            .lock()
            .unwrap()
            .insert(pr.url.clone(), pr.head_ref_oid.clone());
        if previous.as_ref() == Some(&pr.head_ref_oid) {
            return;
        }
        let (github, url, body) = (self.github.clone(), pr.url.clone(), body.to_string());
        let requested = self.requested.clone();
        (self.spawn)(Box::new(move || {
            if let Err(error) = github.forge.comment(&url, &body) {
                log::warn!("Could not request a review on {url}: {error}");
                requested.lock().unwrap().remove(&url);
            }
        }));
    }
}

impl Watcher for PrChecks {
    fn check(&self, params: &Map<String, Value>, watch: &Watch) -> WatchVerdict {
        if watch.test {
            return staged(PR_CHECKS);
        }
        WatchParams::of(params)
            .and_then(|params| self.watch(&params, watch))
            .unwrap_or_else(|verdict| verdict)
    }

    fn flush(&self) {
        let github = self.github.clone();
        self.polls.flush(move |jobs, now_ms, deliver| {
            let read = |node: &Value, job: PrJob| {
                let mut pr: PullRequest = deserialize(node)?;
                pr.integrated = if pr.state == "OPEN" {
                    pr.read_remaining_pages(&github, now_ms)?;
                    Some(false)
                } else {
                    integration(github.forge.as_ref(), node, job.checkout)?.integrated()
                };
                Ok(pr)
            };
            github.read_all(&fields(), BATCH, jobs, now_ms, read, deliver);
        });
    }
}

/// The verdict on `pr`, the PR on the HEAD the item pushed, if GitHub shows it yet. The HEAD's
/// budget ends the wait only once GitHub answered a query that started after it.
fn judge(
    pr: Option<&PullRequest>,
    polled: &Polled<PullRequest>,
    expected: Option<&str>,
    params: &WatchParams,
    watch: &Watch,
) -> WatchVerdict {
    let (since_ms, waiting_on, evidence) = match pr {
        None => {
            let waiting_on = match (&polled.latest, expected) {
                (Some(_), Some(head)) => format!("head:{head}"),
                _ => "pr".to_string(),
            };
            (watch.armed_at_ms, vec![waiting_on], json!({}))
        }
        Some(pr) => {
            let evidence = json!({ "pr": pr.url, "head": pr.head_ref_oid });
            match pr.verdict(params, evidence.clone()) {
                Ok(verdict) => return verdict,
                Err(waiting_on) => {
                    let since_ms = pr
                        .head_committed_ms()
                        .map_or(watch.armed_at_ms, |at| at.max(watch.armed_at_ms));
                    (since_ms, waiting_on, evidence)
                }
            }
        }
    };
    if !polled.answered_since(watch.expires_at_ms(since_ms)) {
        return WatchVerdict::Pending;
    }
    let mut evidence = evidence;
    evidence["waiting_on"] = json!(waiting_on);
    expired(evidence)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PullRequest {
    url: String,
    state: String,
    head_ref_oid: String,
    base_ref_name: String,
    mergeable: Mergeability,
    commits: Nodes<CommitNode>,
    reviews: Nodes<Review>,
    review_threads: Page<Thread>,
    comments: Nodes<Comment>,
    /// Whether the PR, no longer open, merged or has its changes on the base branch; `None` when it
    /// was closed without merging and there is no checkout to tell.
    #[serde(skip)]
    integrated: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(bound = "T: Deserialize<'de>")]
struct Nodes<T> {
    nodes: Vec<T>,
}

/// The nodes read so far of a list GitHub answers in pages.
#[derive(Debug, Deserialize)]
#[serde(bound = "T: Deserialize<'de>", rename_all = "camelCase")]
struct Page<T> {
    nodes: Vec<T>,
    total_count: u64,
    page_info: PageInfo,
    check_run_counts_by_state: Option<Vec<StateCount>>,
    status_context_counts_by_state: Option<Vec<StateCount>>,
}

#[derive(Debug, Deserialize)]
struct StateCount {
    state: String,
    count: usize,
}

impl Page<Context> {
    /// Whether the checks read are as many in each state as GitHub counted with the last page.
    fn matches_counts(&self) -> bool {
        let mut read: HashMap<&str, usize> = HashMap::new();
        for check in &self.nodes {
            *read.entry(check.check().conclusion).or_default() += 1;
        }
        let runs = self.check_run_counts_by_state.iter().flatten();
        let mut counted: HashMap<&str, usize> = HashMap::new();
        for counts in runs.chain(self.status_context_counts_by_state.iter().flatten()) {
            *counted.entry(&counts.state).or_default() += counts.count;
        }
        counted.retain(|_, count| *count > 0);
        read == counted
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

/// The HEAD of an open PR whose lists are read page by page.
struct OpenHead<'a> {
    github: &'a Github,
    pr: PullRequestRef,
    oid: String,
    now_ms: u64,
}

impl OpenHead<'_> {
    fn changed(&self) -> String {
        format!("{} changed while it was read", self.pr)
    }

    /// GitHub reorders the checks as they finish, so one may move past the page being read and
    /// leave another unread in a list of the same size: the count of each state tells.
    fn complete_checks(&self, checks: &mut Page<Context>) -> Result<(), String> {
        if !checks.page_info.has_next_page {
            return Ok(());
        }
        self.complete(checks, CHECKS, checks_page)?;
        if checks.matches_counts() {
            Ok(())
        } else {
            Err(self.changed())
        }
    }

    /// Adds to `list`, found at `path` of the PR's node, the pages after the ones it has. GitHub's
    /// cursors are offsets, so a list that changed size meanwhile may have skipped a node: that, or
    /// a HEAD that moved, fails the read.
    fn complete<T: DeserializeOwned>(
        &self,
        list: &mut Page<T>,
        path: &str,
        page: fn(Option<&str>) -> String,
    ) -> Result<(), String> {
        while list.page_info.has_next_page {
            let fields = format!("headRefOid {}", page(list.page_info.end_cursor.as_deref()));
            let prs = std::slice::from_ref(&self.pr);
            let node = self
                .github
                .pull_requests(&fields, prs, 1, self.now_ms)
                .remove(0)
                .map_err(|error| error.to_string())?;
            let next: Page<T> = deserialize(node.pointer(path).unwrap_or(&Value::Null))?;
            if node["headRefOid"] != self.oid || next.total_count != list.total_count {
                return Err(self.changed());
            }
            let mut nodes = std::mem::take(&mut list.nodes);
            nodes.extend(next.nodes);
            *list = Page { nodes, ..next };
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct CommitNode {
    commit: Commit,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Commit {
    committed_date: Option<String>,
    status_check_rollup: Option<Rollup>,
}

#[derive(Debug, Deserialize)]
struct Rollup {
    contexts: Page<Context>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "__typename")]
enum Context {
    #[serde(rename_all = "camelCase")]
    CheckRun {
        name: String,
        status: String,
        conclusion: Option<String>,
        details_url: Option<String>,
        check_suite: Option<CheckSuite>,
    },
    #[serde(rename_all = "camelCase")]
    StatusContext {
        context: String,
        state: String,
        target_url: Option<String>,
    },
}

#[derive(Debug, Deserialize)]
struct CheckSuite {
    app: Option<App>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct App {
    database_id: u64,
}

#[derive(Debug, Deserialize)]
struct Author {
    #[serde(rename = "__typename", default)]
    kind: String,
    login: String,
}

/// Whose review of the HEAD is the LGTM: a login's, approving or saying "lgtm" in any case, or a
/// bot account's containing `pattern` verbatim; with `app_id`, that GitHub App's checks on the
/// HEAD must also pass.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum BotLgtm {
    Login(String),
    Rule {
        login: String,
        pattern: String,
        app_id: Option<u64>,
    },
}

impl BotLgtm {
    fn login(&self) -> &str {
        match self {
            Self::Login(login) | Self::Rule { login, .. } => login,
        }
    }

    fn authored(&self, author: &Author) -> bool {
        same_login(&author.login, self.login())
            && (matches!(self, Self::Login(_)) || author.kind == "Bot")
    }

    fn approves(&self, review: &Review) -> bool {
        match self {
            Self::Login(_) => {
                review.state == "APPROVED" || review.body.to_lowercase().contains("lgtm")
            }
            Self::Rule { pattern, .. } => review.body.contains(pattern.as_str()),
        }
    }

    fn app_id(&self) -> Option<u64> {
        match self {
            Self::Login(_) => None,
            Self::Rule { app_id, .. } => *app_id,
        }
    }
}

#[derive(Debug, Deserialize)]
struct Review {
    author: Option<Author>,
    state: String,
    body: String,
    url: Option<String>,
    commit: Option<ReviewCommit>,
}

#[derive(Debug, Deserialize)]
struct ReviewCommit {
    oid: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    is_resolved: bool,
    path: Option<String>,
    line: Option<u64>,
    comments: Nodes<ThreadComment>,
}

#[derive(Debug, Deserialize)]
struct ThreadComment {
    author: Option<Author>,
    body: String,
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Comment {
    body: String,
    created_at: String,
}

struct Check<'a> {
    name: &'a str,
    state: CheckState,
    conclusion: &'a str,
    url: Option<&'a str>,
    app_id: Option<u64>,
}

impl Context {
    fn check(&self) -> Check<'_> {
        match self {
            Self::CheckRun {
                name,
                status,
                conclusion,
                details_url,
                check_suite,
            } => Check {
                name,
                state: CheckState::of_check_run(status, conclusion.as_deref()),
                conclusion: conclusion.as_deref().unwrap_or(status),
                url: details_url.as_deref(),
                app_id: check_suite
                    .as_ref()
                    .and_then(|suite| suite.app.as_ref())
                    .map(|app| app.database_id),
            },
            Self::StatusContext {
                context,
                state,
                target_url,
            } => Check {
                name: context,
                state: CheckState::of(state),
                conclusion: state,
                url: target_url.as_deref(),
                app_id: None,
            },
        }
    }
}

impl PullRequest {
    fn read_remaining_pages(&mut self, github: &Github, now_ms: u64) -> Result<(), String> {
        let head = OpenHead {
            github,
            pr: PullRequestRef::parse(&self.url).ok_or("Unexpected PR URL")?,
            oid: self.head_ref_oid.clone(),
            now_ms,
        };
        let commit = self.commits.nodes.last_mut().map(|node| &mut node.commit);
        if let Some(rollup) = commit.and_then(|commit| commit.status_check_rollup.as_mut()) {
            head.complete_checks(&mut rollup.contexts)?;
        }
        head.complete(&mut self.review_threads, THREADS, threads_page)
    }

    fn head_commit(&self) -> Option<&Commit> {
        self.commits.nodes.last().map(|node| &node.commit)
    }

    fn head_committed_ms(&self) -> Option<u64> {
        self.head_commit()?
            .committed_date
            .as_deref()
            .and_then(epoch_ms)
    }

    /// The newest check of each name, in the order GitHub lists them.
    fn checks(&self) -> Vec<Check<'_>> {
        let contexts = self
            .head_commit()
            .and_then(|commit| commit.status_check_rollup.as_ref())
            .map_or(&[][..], |rollup| &rollup.contexts.nodes[..]);
        let mut checks: Vec<Check> = Vec::new();
        for check in contexts.iter().map(Context::check) {
            checks.retain(|kept| kept.name != check.name);
            checks.push(check);
        }
        checks
    }

    /// The bot's newest review of the HEAD.
    fn bot_review(&self, bot: &BotLgtm) -> Option<&Review> {
        self.reviews.nodes.iter().rev().find(|review| {
            review
                .author
                .as_ref()
                .is_some_and(|author| bot.authored(author))
                && review.commit.as_ref().map(|commit| &commit.oid) == Some(&self.head_ref_oid)
        })
    }

    /// The failed checks of the GitHub App on the HEAD, once it has some and none is running.
    fn failed_app_checks(&self, app_id: u64) -> Result<Vec<String>, Vec<String>> {
        let checks: Vec<Check> = self
            .checks()
            .into_iter()
            .filter(|check| check.app_id == Some(app_id))
            .collect();
        if checks.is_empty()
            || checks
                .iter()
                .any(|check| check.state == CheckState::Running)
        {
            return Err(vec![format!("bot_app:{app_id}")]);
        }
        Ok(checks
            .iter()
            .filter(|check| check.state == CheckState::Failing)
            .map(|check| check.name.to_string())
            .collect())
    }

    /// Whether a comment with `body` was posted since the HEAD was committed.
    fn requested_since_head(&self, body: &str) -> bool {
        let since_ms = self.head_committed_ms().unwrap_or_default();
        self.comments.nodes.iter().any(|comment| {
            comment.body.trim() == body.trim()
                && epoch_ms(&comment.created_at).is_some_and(|at| at >= since_ms)
        })
    }

    /// `ci_green`, `ci_failed`, `review_findings`, `conflict`, `integrated` or `pr_closed`, or
    /// what is still awaited.
    fn verdict(&self, params: &WatchParams, evidence: Value) -> Result<WatchVerdict, Vec<String>> {
        let mut evidence = evidence;
        if self.state != "OPEN" {
            let state = self.state.to_lowercase();
            evidence["state"] = json!(state);
            match self.integrated {
                Some(true) => {
                    evidence["verdict"] = json!("integrated");
                    return Ok(WatchVerdict::Succeeded(Some(evidence)));
                }
                None => return Ok(unchecked(evidence, &self.base_ref_name)),
                Some(false) => {}
            }
            return Ok(closed(
                evidence,
                &format!("{state} before its checks passed"),
            ));
        }
        if self.mergeable == Mergeability::Conflicting {
            return Ok(conflict(evidence, &self.base_ref_name));
        }
        let checks: Vec<Check> = self
            .checks()
            .into_iter()
            .filter(|check| {
                !params
                    .ignore
                    .iter()
                    .any(|pattern| matches(pattern, check.name))
            })
            .collect();
        let required: Vec<&Check> = checks
            .iter()
            .filter(|check| {
                params.required.is_empty()
                    || params
                        .required
                        .iter()
                        .any(|pattern| matches(pattern, check.name))
            })
            .collect();
        let named = |state| {
            required
                .iter()
                .filter(move |check| check.state == state)
                .map(|check| check.name.to_string())
        };
        let pending: Vec<String> = named(CheckState::Running).collect();
        let failed: Vec<Value> = required
            .iter()
            .filter(|check| check.state == CheckState::Failing)
            .map(|check| json!({ "name": check.name, "conclusion": check.conclusion, "url": check.url }))
            .collect();
        if !failed.is_empty() && pending.is_empty() {
            evidence["verdict"] = json!("ci_failed");
            evidence["failed_checks"] = json!(failed);
            return Ok(WatchVerdict::Failed("ci_failed".into(), Some(evidence)));
        }
        let mut waiting_on: Vec<String> = pending
            .into_iter()
            .chain(named(CheckState::Failing))
            .chain(missing(&params.required, &checks))
            .chain(missing(&params.expect, &checks))
            .collect();
        if params.required.is_empty() && checks.is_empty() {
            waiting_on.push("checks".into());
        }
        if !waiting_on.is_empty() {
            return Err(waiting_on);
        }
        self.review(params, evidence)
    }

    fn review(&self, params: &WatchParams, evidence: Value) -> Result<WatchVerdict, Vec<String>> {
        let mut evidence = evidence;
        let mut findings = false;
        if let Some(bot) = &params.bot_lgtm {
            let review = self
                .bot_review(bot)
                .ok_or_else(|| vec![format!("bot_lgtm:{}", bot.login())])?;
            let failed_app_checks = match bot.app_id() {
                Some(app_id) => self.failed_app_checks(app_id)?,
                None => Vec::new(),
            };
            if !failed_app_checks.is_empty() {
                findings = true;
                evidence["bot_app_checks"] = json!(failed_app_checks);
            }
            if !bot.approves(review) {
                findings = true;
                evidence["bot_review"] = json!({
                    "author": bot.login(),
                    "state": review.state,
                    "body": excerpt(&review.body),
                    "url": review.url,
                });
            }
        }
        let unresolved: Vec<Value> = self
            .review_threads
            .nodes
            .iter()
            .filter(|thread| !thread.is_resolved)
            .map(Thread::evidence)
            .collect();
        if unresolved.len() as u64 > params.unresolved_threads {
            findings = true;
            evidence["unresolved_threads"] = json!(unresolved);
        }
        if findings {
            evidence["verdict"] = json!("review_findings");
            return Ok(WatchVerdict::Failed(
                "review_findings".into(),
                Some(evidence),
            ));
        }
        if self.mergeable == Mergeability::Unknown {
            return Err(vec!["mergeable".into()]);
        }
        evidence["verdict"] = json!("ci_green");
        Ok(WatchVerdict::Succeeded(Some(evidence)))
    }
}

impl Thread {
    fn evidence(&self) -> Value {
        let first = self.comments.nodes.first();
        json!({
            "path": self.path,
            "line": self.line,
            "author": first.and_then(|comment| comment.author.as_ref()).map(|author| &author.login),
            "body": first.map(|comment| excerpt(&comment.body)),
            "url": first.and_then(|comment| comment.url.as_ref()),
        })
    }
}

fn matches(pattern: &str, name: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == pattern,
    }
}

/// Required or expected patterns no check matches yet, such as `coverage` before `tests` ends.
fn missing<'a>(required: &'a [String], checks: &'a [Check]) -> impl Iterator<Item = String> + 'a {
    required
        .iter()
        .filter(|pattern| !checks.iter().any(|check| matches(pattern, check.name)))
        .map(|pattern| format!("missing:{pattern}"))
}

/// GraphQL names bots without the `[bot]` suffix REST and the UI show.
fn same_login(login: &str, bot: &str) -> bool {
    let bare = |login: &str| login.trim_end_matches("[bot]").to_lowercase();
    bare(login) == bare(bot)
}

fn excerpt(text: &str) -> String {
    text.chars().take(MAX_EVIDENCE_TEXT).collect()
}
