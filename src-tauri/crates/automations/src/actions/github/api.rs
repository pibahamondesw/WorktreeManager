//! What GitHub event triggers read of a repository: its open pull requests, most recently
//! updated first, with their latest reviews, comments, review requests, assignments and labels
//! added, those waiting for the owner's review however long ago they were updated, and its failed
//! workflow runs, both past the first page only to catch up with what changed since the last
//! poll; and of many repositories at once, only what tells whether their open pull requests
//! changed. `gh` runs through the login shell as the watchers' does, so its own authentication
//! applies, and GraphQL pauses with GitHub's rate limit as theirs does.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};

use crate::instants::parse_rfc3339;
use crate::watchers::RateLimit;
use wtm_base::git::git_command;
use wtm_base::github::{repo_alias, run_gh_launch, run_process};
use wtm_base::login_shell::LoginShell;
use wtm_base::service::ServiceError;

const GH_TIMEOUT: Duration = Duration::from_secs(30);
const QUERY: &str = r#"query AutomationTriggerPullRequests(
  $owner: String!, $name: String!, $reviews: Boolean!, $comments: Boolean!, $timeline: Boolean!,
  $awaitingReview: Boolean!, $awaitingReviewSearch: String!, $after: String
) {
  rateLimit { remaining resetAt }
  viewer { login }
  repository(owner: $owner, name: $name) {
    nameWithOwner
    pullRequests(states: OPEN, first: 50, after: $after, orderBy: { field: UPDATED_AT, direction: DESC }) {
      pageInfo { hasNextPage endCursor }
      nodes {
        ...Described
        commits(last: 1) { nodes { commit { committedDate } } }
        reviews(last: 20) @include(if: $reviews) { nodes { databaseId state submittedAt url body author { login } } }
        comments(last: 20) @include(if: $comments) { nodes { databaseId createdAt url body author { login } } }
        timelineItems(last: 20, itemTypes: [REVIEW_REQUESTED_EVENT, ASSIGNED_EVENT, LABELED_EVENT]) @include(if: $timeline) {
          nodes {
            __typename
            ...Requested
            ... on AssignedEvent { id createdAt actor { login } assignee { ... on Actor { login } } }
            ... on LabeledEvent { id createdAt actor { login } label { name } }
          }
        }
      }
    }
  }
  search(query: $awaitingReviewSearch, type: ISSUE, first: 50) @include(if: $awaitingReview) {
    nodes {
      ... on PullRequest {
        ...Described
        timelineItems(last: 20, itemTypes: [REVIEW_REQUESTED_EVENT]) { nodes { __typename ...Requested } }
      }
    }
  }
}

fragment Described on PullRequest {
  number title url isDraft createdAt updatedAt headRefName baseRefName headRefOid
  author { login }
  labels(first: 20) { nodes { name } }
  assignees(first: 20) { nodes { login } }
  reviewRequests(first: 20) { nodes { requestedReviewer { ...Requestee } } }
}

fragment Requested on ReviewRequestedEvent {
  id createdAt actor { login } requestedReviewer { ...Requestee }
}

fragment Requestee on RequestedReviewer {
  ... on Actor { login }
  ... on Team { combinedSlug }
}"#;

/// Together with the first page of [`QUERY`], the same pull requests in the same order.
const SNAPSHOT_FIELDS: &str = "pullRequests(states: OPEN, first: 50, orderBy: { field: UPDATED_AT, direction: DESC }) { nodes { number updatedAt headRefOid } }";
/// Repositories asked for in one snapshot query.
const SNAPSHOT_BATCH: usize = 50;
const PULL_REQUESTS_PAGE: usize = 50;
const MAX_PULL_REQUEST_PAGES: usize = 10;
const LATEST_RUNS: usize = 30;
const CATCH_UP_RUNS_PAGE: usize = 100;
const MAX_CATCH_UP_RUN_PAGES: usize = 5;

/// GitHub and Git as GitHub event triggers reach them.
pub trait GithubActivity: Send + Sync {
    /// `owner/name` of the GitHub repository the `origin` of `checkout` points to.
    fn repository(&self, checkout: &str) -> Result<String, String>;
    /// GitHub's answer to a GraphQL query, partial data included.
    fn graphql(&self, query: &str, variables: Value) -> Result<Value, ServiceError>;
    /// GitHub's answer to a REST `GET` of `path`.
    fn rest(&self, path: &str) -> Result<Value, ServiceError>;
}

/// What one poll read of a repository.
#[derive(Debug, Default, PartialEq)]
pub struct Activity {
    /// The login `gh` acts as: the owner.
    pub viewer: String,
    pub pull_requests: Vec<PullRequest>,
    /// Those waiting for the owner's review, which may not be among the latest updated. GitHub's
    /// search takes a while to find new requests, so it does not replace `pull_requests`.
    pub awaiting_review: Vec<PullRequest>,
    /// Pull requests last updated before this instant were left unread; `None` when all were read.
    pub pull_requests_unread_before: Option<Timestamp>,
    pub failed_runs: FailedRuns,
}

#[derive(Debug, Default, PartialEq)]
pub struct FailedRuns {
    pub runs: Vec<WorkflowRun>,
    /// Runs created before this instant were left unread; `None` when all were read.
    pub unread_before: Option<Timestamp>,
}

impl Activity {
    pub fn snapshot(&self) -> Snapshot {
        let first_page = self.pull_requests.iter().take(PULL_REQUESTS_PAGE);
        let pull_requests = first_page.map(|pr| PullRequestSnapshot {
            number: pr.number,
            updated_at: pr.updated_at.clone(),
            head_ref_oid: pr.head_ref_oid.clone(),
        });
        Snapshot::of(&self.viewer, pull_requests)
    }
}

/// What changes whenever the activity of a repository's open pull requests does.
#[derive(Debug, PartialEq)]
pub struct Snapshot {
    viewer: String,
    /// When each pull request was updated and its head commit, by number.
    pull_requests: BTreeMap<u64, (String, String)>,
}

impl Snapshot {
    fn of(viewer: &str, pull_requests: impl Iterator<Item = PullRequestSnapshot>) -> Self {
        Self {
            viewer: viewer.to_string(),
            pull_requests: pull_requests
                .map(|pr| (pr.number, (pr.updated_at, pr.head_ref_oid)))
                .collect(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequestSnapshot {
    number: u64,
    updated_at: String,
    head_ref_oid: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub is_draft: bool,
    pub created_at: String,
    pub updated_at: String,
    pub head_ref_name: String,
    pub base_ref_name: String,
    pub head_ref_oid: String,
    #[serde(default, deserialize_with = "login")]
    pub author: String,
    #[serde(default, deserialize_with = "label_names")]
    pub labels: Vec<String>,
    #[serde(default, deserialize_with = "logins")]
    pub assignees: Vec<String>,
    /// The reviewers still asked for a review, as [`TimelineEvent::requested_reviewer`] names them.
    #[serde(default, deserialize_with = "requested_reviewers")]
    pub review_requests: Vec<String>,
    /// When the head commit was committed.
    #[serde(default, rename = "commits", deserialize_with = "head_committed_at")]
    pub committed_at: Option<String>,
    #[serde(default, deserialize_with = "nodes")]
    pub reviews: Vec<Review>,
    #[serde(default, deserialize_with = "nodes")]
    pub comments: Vec<Comment>,
    #[serde(default, rename = "timelineItems", deserialize_with = "nodes")]
    pub timeline: Vec<TimelineEvent>,
}

/// A review request, assignment or label added to a pull request.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TimelineEvent {
    #[serde(rename = "__typename")]
    pub typename: String,
    pub id: String,
    pub created_at: String,
    #[serde(default, deserialize_with = "login")]
    pub actor: String,
    /// A login, or `org/team` for a team; empty when GitHub does not tell.
    #[serde(default, deserialize_with = "requestee")]
    pub requested_reviewer: String,
    #[serde(default, deserialize_with = "requestee")]
    pub assignee: String,
    #[serde(default, deserialize_with = "label_name")]
    pub label: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub database_id: u64,
    pub state: String,
    #[serde(default)]
    pub submitted_at: Option<String>,
    pub url: String,
    #[serde(default)]
    pub body: String,
    #[serde(default, deserialize_with = "login")]
    pub author: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub database_id: u64,
    pub created_at: String,
    pub url: String,
    #[serde(default)]
    pub body: String,
    #[serde(default, deserialize_with = "login")]
    pub author: String,
}

/// A failed GitHub Actions run, as the REST API lists it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct WorkflowRun {
    pub id: u64,
    pub run_attempt: u64,
    #[serde(default)]
    pub name: Option<String>,
    pub head_sha: String,
    pub html_url: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub event: String,
    /// The numbers of the pull requests of the run's repository it ran for.
    #[serde(default, deserialize_with = "numbers")]
    pub pull_requests: Vec<u64>,
}

fn login<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    #[derive(Deserialize)]
    struct Actor {
        login: String,
    }
    Ok(Option::<Actor>::deserialize(deserializer)?.map_or_else(String::new, |actor| actor.login))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Requestee {
    login: Option<String>,
    combined_slug: Option<String>,
}

impl Requestee {
    fn name(self) -> String {
        self.login.or(self.combined_slug).unwrap_or_default()
    }
}

fn requestee<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<Requestee>::deserialize(deserializer)?.map_or_else(String::new, Requestee::name))
}

fn logins<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let actors: Vec<Requestee> = nodes(deserializer)?;
    Ok(actors.into_iter().map(Requestee::name).collect())
}

fn requested_reviewers<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ReviewRequest {
        requested_reviewer: Option<Requestee>,
    }
    let requests: Vec<ReviewRequest> = nodes(deserializer)?;
    Ok(requests
        .into_iter()
        .filter_map(|request| request.requested_reviewer.map(Requestee::name))
        .collect())
}

fn label_name<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    #[derive(Deserialize)]
    struct Label {
        name: String,
    }
    Ok(Option::<Label>::deserialize(deserializer)?.map_or_else(String::new, |label| label.name))
}

fn nodes<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    #[derive(Deserialize)]
    struct Connection<T> {
        nodes: Vec<T>,
    }
    Ok(Option::<Connection<T>>::deserialize(deserializer)?.map_or_else(Vec::new, |c| c.nodes))
}

fn label_names<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    struct Label {
        name: String,
    }
    let labels: Vec<Label> = nodes(deserializer)?;
    Ok(labels.into_iter().map(|label| label.name).collect())
}

fn head_committed_at<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    struct Node {
        commit: Commit,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Commit {
        committed_date: String,
    }
    let commits: Vec<Node> = nodes(deserializer)?;
    Ok(commits.into_iter().last().map(|n| n.commit.committed_date))
}

fn numbers<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u64>, D::Error> {
    #[derive(Deserialize)]
    struct Numbered {
        number: u64,
    }
    let numbered = Vec::<Numbered>::deserialize(deserializer)?;
    Ok(numbered.into_iter().map(|pr| pr.number).collect())
}

#[derive(Deserialize)]
struct Data {
    viewer: Viewer,
    repository: Option<NamedRepository>,
    search: Option<Search>,
}

/// One page of the open pull requests of a repository, with the search made along with it.
struct Page {
    viewer: String,
    repository: NamedRepository,
    awaiting_review: Vec<PullRequest>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NamedRepository {
    name_with_owner: String,
    pull_requests: PullRequestPage,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequestPage {
    page_info: PageInfo,
    nodes: Vec<PullRequest>,
}

impl PullRequestPage {
    fn next(&self) -> Option<String> {
        let cursor = self.page_info.end_cursor.clone();
        cursor.filter(|_| self.page_info.has_next_page)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
struct Search {
    nodes: Vec<PullRequest>,
}

#[derive(Deserialize)]
struct Viewer {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository<T> {
    #[serde(deserialize_with = "nodes", bound(deserialize = "T: Deserialize<'de>"))]
    pull_requests: Vec<T>,
}

#[derive(Deserialize)]
struct Runs {
    workflow_runs: Vec<WorkflowRun>,
}

/// Reads repositories' activity through `github`, with one rate limit for all of them.
pub struct ActivityReader {
    github: Arc<dyn GithubActivity>,
    rate_limit: RateLimit,
}

impl ActivityReader {
    pub fn new(github: Arc<dyn GithubActivity>) -> Self {
        Self {
            github,
            rate_limit: RateLimit::default(),
        }
    }

    pub fn repository(&self, checkout: &str) -> Result<String, String> {
        self.github.repository(checkout)
    }

    /// The snapshot of each of `slugs`, in order, or why it has none.
    pub fn snapshots(&self, slugs: &[&str], now_ms: u64) -> Vec<Result<Snapshot, ServiceError>> {
        slugs
            .chunks(SNAPSHOT_BATCH)
            .flat_map(|batch| {
                self.snapshot_batch(batch, now_ms)
                    .unwrap_or_else(|error| batch.iter().map(|_| Err(error.clone())).collect())
            })
            .collect()
    }

    fn snapshot_batch(
        &self,
        slugs: &[&str],
        now_ms: u64,
    ) -> Result<Vec<Result<Snapshot, ServiceError>>, ServiceError> {
        self.rate_limit.check(now_ms)?;
        let (query, variables) = snapshot_query(slugs);
        let answer = self.github.graphql(&query, variables)?;
        self.rate_limit.observe(&answer, now_ms);
        let data = &answer["data"];
        let viewer = Viewer::deserialize(&data["viewer"]).map_err(unexpected)?;
        let snapshot = |(index, slug): (usize, &&str)| {
            let repository = &data[repo_alias(index)];
            Option::<Repository<PullRequestSnapshot>>::deserialize(repository)
                .map_err(unexpected)?
                .map(|found| Snapshot::of(&viewer.login, found.pull_requests.into_iter()))
                .ok_or_else(|| no_repository(slug).into())
        };
        Ok(slugs.iter().enumerate().map(snapshot).collect())
    }

    /// The pull request activity of `slug` (`owner/name`) GitHub reports now, without its failed
    /// runs: the latest updated pull requests, and the ones before them down to those updated
    /// at `from`.
    pub(super) fn activity(
        &self,
        slug: &str,
        now_ms: u64,
        fields: super::ActivityFields,
        from: Option<Timestamp>,
    ) -> Result<Activity, ServiceError> {
        let first = self.first_page(slug, now_ms, fields)?;
        self.catch_up(slug, now_ms, fields, from, first)
    }

    fn first_page(
        &self,
        slug: &str,
        now_ms: u64,
        fields: super::ActivityFields,
    ) -> Result<Page, ServiceError> {
        let first = self.read(slug, slug, now_ms, fields, None)?;
        // Searches, unlike `repository`, find nothing under the former name of a renamed one.
        let current_name = &first.repository.name_with_owner;
        if fields.awaiting_review && !current_name.eq_ignore_ascii_case(slug) {
            return self.read(slug, current_name, now_ms, fields, None);
        }
        Ok(first)
    }

    fn catch_up(
        &self,
        slug: &str,
        now_ms: u64,
        fields: super::ActivityFields,
        from: Option<Timestamp>,
        first: Page,
    ) -> Result<Activity, ServiceError> {
        let without_search = super::ActivityFields {
            awaiting_review: false,
            ..fields
        };
        let mut next = first.repository.pull_requests.next();
        let mut pull_requests = first.repository.pull_requests.nodes;
        let mut pages = 1;
        while pages < MAX_PULL_REQUEST_PAGES && is_after(oldest_update(&pull_requests), from) {
            let Some(after) = next else { break };
            let page = self.read(slug, slug, now_ms, without_search, Some(&after))?;
            next = page.repository.pull_requests.next();
            pull_requests.extend(page.repository.pull_requests.nodes);
            pages += 1;
        }
        let pull_requests_unread_before = next.and_then(|_| oldest_update(&pull_requests));
        if pages > 1 {
            // One updated meanwhile moved to the first page before its own was read.
            let latest = self.read(slug, slug, now_ms, without_search, None)?;
            pull_requests = replaced_by(latest.repository.pull_requests.nodes, pull_requests);
        }
        Ok(Activity {
            viewer: first.viewer,
            pull_requests_unread_before,
            pull_requests,
            awaiting_review: first.awaiting_review,
            failed_runs: FailedRuns::default(),
        })
    }

    /// One page of the activity of `slug`, searching review requests in `searched`.
    fn read(
        &self,
        slug: &str,
        searched: &str,
        now_ms: u64,
        fields: super::ActivityFields,
        after: Option<&str>,
    ) -> Result<Page, ServiceError> {
        let (owner, name) = slug
            .split_once('/')
            .ok_or_else(|| format!("{slug} is not owner/name"))?;
        self.rate_limit.check(now_ms)?;
        let answer = self.github.graphql(
            QUERY,
            json!({
                "owner": owner, "name": name,
                "reviews": fields.reviews, "comments": fields.comments, "timeline": fields.timeline,
                "awaitingReview": fields.awaiting_review,
                "awaitingReviewSearch": awaiting_review_search(searched),
                "after": after,
            }),
        )?;
        self.rate_limit.observe(&answer, now_ms);
        let data = Data::deserialize(&answer["data"]).map_err(unexpected)?;
        let repository = data.repository.ok_or_else(|| no_repository(slug))?;
        if fields.awaiting_review && data.search.is_none() {
            return Err(format!("GitHub could not search review requests of {slug}").into());
        }
        Ok(Page {
            viewer: data.viewer.login,
            repository,
            awaiting_review: data.search.map_or_else(Vec::new, |search| search.nodes),
        })
    }

    /// The latest failed workflow runs of `slug` (`owner/name`) and, when all of them were created
    /// after `from`, the ones before them down to it.
    pub fn failed_runs(
        &self,
        slug: &str,
        now_ms: u64,
        from: Option<Timestamp>,
    ) -> Result<FailedRuns, ServiceError> {
        let latest = self.runs_page(slug, now_ms, &format!("per_page={LATEST_RUNS}"))?;
        let read = FailedRuns::of(latest, LATEST_RUNS);
        match from {
            Some(from) if is_after(read.unread_before, Some(from)) => {
                self.failed_runs_from(slug, now_ms, from)
            }
            _ => Ok(read),
        }
    }

    fn failed_runs_from(
        &self,
        slug: &str,
        now_ms: u64,
        from: Timestamp,
    ) -> Result<FailedRuns, ServiceError> {
        let created = from.strftime("%Y-%m-%dT%H:%M:%SZ");
        let mut runs = Vec::new();
        for page in 1..=MAX_CATCH_UP_RUN_PAGES {
            let filter =
                format!("per_page={CATCH_UP_RUNS_PAGE}&page={page}&created=%3E%3D{created}");
            runs.extend(self.runs_page(slug, now_ms, &filter)?);
            if runs.len() < page * CATCH_UP_RUNS_PAGE {
                break;
            }
        }
        Ok(FailedRuns::of(
            runs,
            MAX_CATCH_UP_RUN_PAGES * CATCH_UP_RUNS_PAGE,
        ))
    }

    fn runs_page(
        &self,
        slug: &str,
        now_ms: u64,
        filter: &str,
    ) -> Result<Vec<WorkflowRun>, ServiceError> {
        self.rate_limit.check(now_ms)?;
        let path = format!("repos/{slug}/actions/runs?status=failure&{filter}");
        let page = Runs::deserialize(&self.github.rest(&path)?).map_err(unexpected)?;
        Ok(page.workflow_runs)
    }
}

impl FailedRuns {
    /// `runs`, newest first, as read with room for `limit`.
    fn of(runs: Vec<WorkflowRun>, limit: usize) -> Self {
        let oldest = runs.last().and_then(|run| parse_rfc3339(&run.created_at));
        Self {
            unread_before: oldest.filter(|_| runs.len() >= limit),
            runs,
        }
    }
}

/// `latest`, followed by those of `earlier` it does not have.
fn replaced_by(latest: Vec<PullRequest>, mut earlier: Vec<PullRequest>) -> Vec<PullRequest> {
    let numbers: BTreeSet<u64> = latest.iter().map(|pr| pr.number).collect();
    earlier.retain(|pr| !numbers.contains(&pr.number));
    latest.into_iter().chain(earlier).collect()
}

fn oldest_update(pull_requests: &[PullRequest]) -> Option<Timestamp> {
    pull_requests
        .last()
        .and_then(|pr| parse_rfc3339(&pr.updated_at))
}

/// Whether both instants are known and `instant` is the later one.
pub(super) fn is_after(instant: Option<Timestamp>, since: Option<Timestamp>) -> bool {
    since.is_some() && instant > since
}

fn awaiting_review_search(slug: &str) -> String {
    format!("is:open is:pr user-review-requested:@me repo:{slug} sort:updated-desc")
}

/// Asks for each of `slugs` under its [`repo_alias`].
fn snapshot_query(slugs: &[&str]) -> (String, Value) {
    let mut parameters = Vec::new();
    let mut fields = String::new();
    let mut variables = serde_json::Map::new();
    for (index, slug) in slugs.iter().enumerate() {
        let (owner, name) = slug.split_once('/').unwrap_or((slug, ""));
        parameters.push(format!("$owner{index}: String!, $name{index}: String!"));
        fields += &format!(
            " {}: repository(owner: $owner{index}, name: $name{index}) {{ {SNAPSHOT_FIELDS} }}",
            repo_alias(index)
        );
        variables.insert(format!("owner{index}"), json!(owner));
        variables.insert(format!("name{index}"), json!(name));
    }
    let parameters = parameters.join(", ");
    let query = format!(
        "query AutomationTriggerSnapshots({parameters}) {{ rateLimit {{ remaining resetAt }} viewer {{ login }}{fields} }}"
    );
    (query, Value::Object(variables))
}

fn no_repository(slug: &str) -> String {
    format!("GitHub has no repository {slug}")
}

fn unexpected(error: serde_json::Error) -> String {
    format!("Unexpected GitHub answer: {error}")
}

/// `owner/name` of a GitHub remote URL, over HTTPS or SSH.
pub(in crate::actions) fn github_slug(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let path = [
        "git@github.com:",
        "ssh://git@github.com/",
        "https://github.com/",
    ]
    .iter()
    .find_map(|prefix| url.strip_prefix(prefix))?;
    let (owner, name) = path.split_once('/')?;
    let valid = !owner.is_empty() && !name.is_empty() && !name.contains('/');
    valid.then(|| format!("{owner}/{name}"))
}

/// `gh` through the login shell, and the checkout's own Git configuration for its remote.
pub struct CliGithub {
    gh: String,
}

impl Default for CliGithub {
    fn default() -> Self {
        Self::with("gh")
    }
}

impl CliGithub {
    pub(super) fn with(gh: &str) -> Self {
        Self { gh: gh.to_string() }
    }

    fn api(&self, args: &[&str], input: &[u8], partial: bool) -> Result<Value, ServiceError> {
        let answer = run_gh_launch(&LoginShell::program(&self.gh, args), |command| {
            run_process(command, input, GH_TIMEOUT, partial)
        })?;
        serde_json::from_slice(&answer).map_err(|_| "Invalid GitHub response".into())
    }
}

impl GithubActivity for CliGithub {
    fn repository(&self, checkout: &str) -> Result<String, String> {
        let output = git_command()
            .args(["-C", checkout, "remote", "get-url", "origin"])
            .output()
            .map_err(|error| format!("git remote: {error}"))?;
        let url = String::from_utf8_lossy(&output.stdout);
        github_slug(&url).ok_or_else(|| format!("{checkout} has no GitHub origin"))
    }

    fn graphql(&self, query: &str, variables: Value) -> Result<Value, ServiceError> {
        let payload = json!({ "query": query, "variables": variables });
        let args = ["api", "graphql", "--hostname", "github.com", "--input", "-"];
        self.api(&args, payload.to_string().as_bytes(), true)
    }

    fn rest(&self, path: &str) -> Result<Value, ServiceError> {
        self.api(&["api", "--hostname", "github.com", path], &[], false)
    }
}
