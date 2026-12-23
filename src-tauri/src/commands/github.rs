use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::login_shell::LoginShell;
use super::process::OwnedProcess;

mod error;
mod launch;

pub use error::{GithubError, GithubFailure};
pub(crate) use launch::run_gh_launch;

#[derive(serde::Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GithubPrStatus {
    state: String,
    is_draft: bool,
    ci: String,
    review: String,
    has_conflicts: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    head_sha: Option<String>,
    labels: Vec<GithubLabel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    checks_total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    checks_done: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    checks_failed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reviewed_by: Option<String>,
}

#[derive(serde::Serialize, Debug, PartialEq)]
pub struct GithubLabel {
    name: String,
    color: String,
}

fn validate_repo(slug: &str) -> Result<(&str, &str), String> {
    let parts: Vec<_> = slug.split('/').collect();
    if parts.len() != 2
        || parts.iter().any(|p| {
            p.is_empty()
                || !p
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
    {
        return Err("Invalid GitHub repository".into());
    }
    Ok((parts[0], parts[1]))
}

fn has_partial_data(output: &[u8]) -> bool {
    serde_json::from_slice::<Value>(output).is_ok_and(|value| {
        value["data"]["repository"].is_object() || value["data"].get(repo_alias(0)).is_some()
    })
}

pub(super) fn run_process(
    command: &mut Command,
    input: &[u8],
    timeout: Duration,
    allow_partial: bool,
) -> Result<Vec<u8>, GithubError> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut process =
        OwnedProcess::try_spawn(command).map_err(|error| GithubError::from_spawn(&error))?;
    let stdout = read_all(process.child_mut().stdout.take().unwrap());
    let stderr = read_all(process.child_mut().stderr.take().unwrap());
    let mut stdin = process.child_mut().stdin.take().unwrap();
    let payload = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&payload));
    let deadline = Instant::now() + timeout;
    let exit = loop {
        match process.poll()? {
            Some(code) => break Ok(code),
            None if Instant::now() >= deadline => break Err(GithubError::timed_out()),
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    process.terminate();
    let _ = writer.join();
    let output = stdout
        .join()
        .map_err(|_| "Could not read GitHub response")?
        .map_err(|_| "Could not read GitHub response")?;
    let printed = stderr.join().ok().and_then(Result::ok).unwrap_or_default();
    match exit? {
        Some(0) => Ok(output),
        _ if allow_partial && has_partial_data(&output) => Ok(output),
        code => Err(GithubError::from_exit(
            code,
            &String::from_utf8_lossy(&printed),
        )),
    }
}

fn read_all(mut stream: impl Read + Send + 'static) -> JoinHandle<std::io::Result<Vec<u8>>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).map(|_| bytes)
    })
}

pub(super) fn run_gh(args: &[&str], input: &[u8]) -> Result<Vec<u8>, GithubError> {
    run_logged("gh", args, input)
}

fn run_logged(program: &str, args: &[&str], input: &[u8]) -> Result<Vec<u8>, GithubError> {
    let allow_partial = args.first() == Some(&"api");
    run_gh_launch(&LoginShell::program(program, args), |command| {
        run_process(command, input, Duration::from_secs(30), allow_partial)
    })
    .inspect_err(|error| {
        let failed = format!("gh {} failed: {error}", args[..2.min(args.len())].join(" "));
        log::warn!("{failed}");
    })
}

#[derive(serde::Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GithubPrRef {
    repo_slug: String,
    number: u32,
}

type PrsByRepo = BTreeMap<String, BTreeSet<u32>>;

pub(super) fn repo_alias(index: usize) -> String {
    format!("repo{index}")
}

/// Leaves out malformed references, so one never fails the pull requests batched with it.
fn group_by_repo(prs: Vec<GithubPrRef>) -> PrsByRepo {
    let mut repos = PrsByRepo::new();
    for pr in prs {
        if pr.number > 0 && validate_repo(&pr.repo_slug).is_ok() {
            repos.entry(pr.repo_slug).or_default().insert(pr.number);
        }
    }
    repos
}

fn batch_payload(repos: &PrsByRepo) -> Value {
    let mut parameters = Vec::new();
    let mut selections = Vec::new();
    let mut variables = serde_json::Map::new();
    for (index, (slug, numbers)) in repos.iter().enumerate() {
        let (owner, name) = slug.split_once('/').unwrap_or_default();
        let fields = numbers.iter().map(|number| format!(
            "pr{number}: pullRequest(number: {number}) {{ state isDraft mergeable reviewDecision latestReviews(first: 20) {{ nodes {{ state author {{ __typename }} }} }} latestOpinionatedReviews(first: 20) {{ nodes {{ state author {{ __typename }} }} }} labels(first: 20) {{ nodes {{ name color }} }} commits(last: 1) {{ nodes {{ commit {{ oid statusCheckRollup {{ state contexts(first: 1) {{ totalCount checkRunCountsByState {{ state count }} statusContextCountsByState {{ state count }} }} }} }} }} }} }}"
        )).collect::<Vec<_>>().join(" ");
        let alias = repo_alias(index);
        parameters.push(format!("$owner{index}: String!, $name{index}: String!"));
        selections.push(format!(
            "{alias}: repository(owner: $owner{index}, name: $name{index}) {{ {fields} }}"
        ));
        variables.insert(format!("owner{index}"), owner.into());
        variables.insert(format!("name{index}"), name.into());
    }
    let query = format!(
        "query({}) {{ {} }}",
        parameters.join(", "),
        selections.join(" ")
    );
    json!({"query": query, "variables": variables})
}

const UNFINISHED_CHECK_STATES: [&str; 6] = [
    "EXPECTED",
    "IN_PROGRESS",
    "PENDING",
    "QUEUED",
    "REQUESTED",
    "WAITING",
];

const FAILED_CHECK_STATES: [&str; 6] = [
    "ACTION_REQUIRED",
    "CANCELLED",
    "ERROR",
    "FAILURE",
    "STARTUP_FAILURE",
    "TIMED_OUT",
];

fn count_checks_in(contexts: &Value, states: &[&str]) -> u64 {
    ["checkRunCountsByState", "statusContextCountsByState"]
        .iter()
        .filter_map(|field| contexts[field].as_array())
        .flatten()
        .filter(|entry| states.contains(&entry["state"].as_str().unwrap_or("")))
        .filter_map(|entry| entry["count"].as_u64())
        .sum()
}

struct ChecksProgress {
    total: u64,
    done: u64,
    failed: u64,
}

fn checks_progress(pr: &Value) -> Option<ChecksProgress> {
    let contexts = pr.pointer("/commits/nodes/0/commit/statusCheckRollup/contexts")?;
    let total = contexts["totalCount"].as_u64()?;
    let unfinished = count_checks_in(contexts, &UNFINISHED_CHECK_STATES);
    Some(ChecksProgress {
        total,
        done: total.saturating_sub(unfinished),
        failed: count_checks_in(contexts, &FAILED_CHECK_STATES),
    })
}

fn reviews<'a>(pr: &'a Value, list: &str) -> impl Iterator<Item = &'a Value> {
    pr.pointer(&format!("/{list}/nodes"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn has_review_in(pr: &Value, list: &str, states: &[&str]) -> bool {
    reviews(pr, list).any(|review| states.contains(&review["state"].as_str().unwrap_or("")))
}

fn has_comment_review_only(pr: &Value) -> bool {
    has_review_in(pr, "latestReviews", &["COMMENTED"])
        && !has_review_in(
            pr,
            "latestOpinionatedReviews",
            &["APPROVED", "CHANGES_REQUESTED"],
        )
}

fn reviewed_by(pr: &Value, list: &str, review_state: &str) -> &'static str {
    let reviewer_types: Vec<_> = reviews(pr, list)
        .filter(|review| review["state"].as_str() == Some(review_state))
        .map(|review| review.pointer("/author/__typename").and_then(Value::as_str))
        .collect();
    let only_bots = !reviewer_types.is_empty()
        && reviewer_types
            .iter()
            .all(|author_type| *author_type == Some("Bot"));
    if only_bots {
        "bot"
    } else {
        "human"
    }
}

fn repo_statuses(repo: &Value) -> HashMap<u32, GithubPrStatus> {
    let mut statuses = HashMap::new();
    for (alias, pr) in repo.as_object().into_iter().flatten() {
        let Some(number) = alias.strip_prefix("pr").and_then(|n| n.parse().ok()) else {
            continue;
        };
        let state = match pr["state"].as_str() {
            Some("OPEN") => "open",
            Some("CLOSED") => "closed",
            Some("MERGED") => "merged",
            _ => continue,
        };
        let Some(is_draft) = pr["isDraft"].as_bool() else {
            continue;
        };
        let ci = match pr
            .pointer("/commits/nodes/0/commit/statusCheckRollup/state")
            .and_then(Value::as_str)
        {
            Some("SUCCESS") => "passing",
            Some("FAILURE" | "ERROR") => "failing",
            Some("PENDING" | "EXPECTED") => "running",
            None => "none",
            _ => "unknown",
        };
        let review = match pr["reviewDecision"].as_str() {
            Some("APPROVED") => "approved",
            Some("CHANGES_REQUESTED") => "changes_requested",
            _ if has_comment_review_only(pr) => "commented",
            _ => "pending",
        };
        let progress = checks_progress(pr);
        statuses.insert(
            number,
            GithubPrStatus {
                state: state.into(),
                is_draft,
                ci: ci.into(),
                review: review.into(),
                has_conflicts: pr["mergeable"].as_str() == Some("CONFLICTING"),
                head_sha: pr
                    .pointer("/commits/nodes/0/commit/oid")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                labels: pr
                    .pointer("/labels/nodes")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|label| {
                        Some(GithubLabel {
                            name: label["name"].as_str()?.to_owned(),
                            color: format!("#{}", label["color"].as_str().unwrap_or_default()),
                        })
                    })
                    .collect(),
                checks_total: progress.as_ref().map(|p| p.total),
                checks_done: progress.as_ref().map(|p| p.done),
                checks_failed: progress.as_ref().map(|p| p.failed),
                reviewed_by: match review {
                    "approved" => {
                        Some(reviewed_by(pr, "latestOpinionatedReviews", "APPROVED").into())
                    }
                    "commented" => Some(reviewed_by(pr, "latestReviews", "COMMENTED").into()),
                    _ => None,
                },
            },
        );
    }
    statuses
}

type PrStatuses = HashMap<String, GithubPrStatus>;

/// Statuses by `owner/name#number`. A pull request GitHub cannot show is left out.
fn parse_batch(repos: &PrsByRepo, bytes: &[u8]) -> Result<PrStatuses, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| "Invalid GitHub response")?;
    let data = value["data"]
        .as_object()
        .ok_or("GitHub pull requests unavailable")?;
    let mut statuses = PrStatuses::new();
    for (index, slug) in repos.keys().enumerate() {
        let repo = data.get(&repo_alias(index)).unwrap_or(&Value::Null);
        for (number, status) in repo_statuses(repo) {
            statuses.insert(format!("{slug}#{number}"), status);
        }
    }
    Ok(statuses)
}

fn query_statuses(prs: Vec<GithubPrRef>, gh: GhRunner) -> Result<PrStatuses, String> {
    let repos = group_by_repo(prs);
    if repos.is_empty() {
        return Ok(PrStatuses::new());
    }
    let bytes = gh(
        &["api", "graphql", "--hostname", "github.com", "--input", "-"],
        &serde_json::to_vec(&batch_payload(&repos)).unwrap(),
    )?;
    parse_batch(&repos, &bytes)
}

#[tauri::command]
pub async fn github_pr_status_batch(prs: Vec<GithubPrRef>) -> Result<PrStatuses, String> {
    tauri::async_runtime::spawn_blocking(move || query_statuses(prs, run_gh))
        .await
        .map_err(|_| "GitHub task failed".to_string())?
}

#[derive(serde::Serialize, Debug, PartialEq)]
pub struct GithubPrCheck {
    name: String,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

const CHECK_STATE_ORDER: [&str; 4] = ["failing", "running", "passing", "skipped"];

fn checks_payload(repo_slug: &str, number: u32) -> Result<Value, String> {
    let (owner, name) = validate_repo(repo_slug)?;
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    Ok(json!({
        "query": "query($owner: String!, $name: String!, $number: Int!) { repository(owner: $owner, name: $name) { pullRequest(number: $number) { commits(last: 1) { nodes { commit { statusCheckRollup { contexts(first: 100) { nodes { __typename ... on CheckRun { name status conclusion detailsUrl } ... on StatusContext { context state targetUrl } } } } } } } } } }",
        "variables": {"owner": owner, "name": name, "number": number},
    }))
}

fn check_run_state(status: Option<&str>, conclusion: Option<&str>) -> &'static str {
    if status != Some("COMPLETED") {
        return "running";
    }
    match conclusion {
        Some("SUCCESS") => "passing",
        Some("SKIPPED" | "NEUTRAL" | "STALE") => "skipped",
        _ => "failing",
    }
}

fn status_context_state(state: Option<&str>) -> &'static str {
    match state {
        Some("SUCCESS") => "passing",
        Some("PENDING" | "EXPECTED") => "running",
        _ => "failing",
    }
}

fn parse_checks(bytes: &[u8]) -> Result<Vec<GithubPrCheck>, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| "Invalid GitHub response")?;
    let pr = value
        .pointer("/data/repository/pullRequest")
        .filter(|pr| pr.is_object())
        .ok_or("GitHub pull request unavailable")?;
    let contexts = pr
        .pointer("/commits/nodes/0/commit/statusCheckRollup/contexts/nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut checks: Vec<_> = contexts
        .iter()
        .filter_map(|node| {
            let text = |key: &str| node[key].as_str();
            let (name, state, url) = match text("__typename")? {
                "CheckRun" => (
                    text("name")?,
                    check_run_state(text("status"), text("conclusion")),
                    text("detailsUrl"),
                ),
                "StatusContext" => (
                    text("context")?,
                    status_context_state(text("state")),
                    text("targetUrl"),
                ),
                _ => return None,
            };
            Some(GithubPrCheck {
                name: name.to_owned(),
                state,
                url: url.filter(|url| !url.is_empty()).map(str::to_owned),
            })
        })
        .collect();
    checks.sort_by(|a, b| {
        let rank = |check: &GithubPrCheck| CHECK_STATE_ORDER.iter().position(|s| *s == check.state);
        rank(a).cmp(&rank(b)).then_with(|| a.name.cmp(&b.name))
    });
    Ok(checks)
}

pub(super) type GhRunner = fn(&[&str], &[u8]) -> Result<Vec<u8>, GithubError>;

fn query_checks(
    repo_slug: &str,
    pr_number: u32,
    gh: GhRunner,
) -> Result<Vec<GithubPrCheck>, String> {
    let payload = checks_payload(repo_slug, pr_number)?;
    let bytes = gh(
        &["api", "graphql", "--hostname", "github.com", "--input", "-"],
        &serde_json::to_vec(&payload).unwrap(),
    )?;
    parse_checks(&bytes)
}

#[tauri::command]
pub async fn github_pr_checks(
    repo_slug: String,
    pr_number: u32,
) -> Result<Vec<GithubPrCheck>, String> {
    tauri::async_runtime::spawn_blocking(move || query_checks(&repo_slug, pr_number, run_gh))
        .await
        .map_err(|_| "GitHub task failed".to_string())?
}

fn mark_ready(repo_slug: &str, pr_number: u32, gh: GhRunner) -> Result<(), String> {
    validate_repo(repo_slug)?;
    if pr_number == 0 {
        return Err("Invalid pull request number".into());
    }
    let number = pr_number.to_string();
    let repo = format!("github.com/{repo_slug}");
    gh(&["pr", "ready", &number, "--repo", &repo], &[])?;
    Ok(())
}

#[tauri::command]
pub async fn github_pr_ready(repo_slug: String, pr_number: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || mark_ready(&repo_slug, pr_number, run_gh))
        .await
        .map_err(|_| "GitHub task failed".to_string())?
}

pub(super) fn authentication(gh: GhRunner) -> Result<(), GithubError> {
    let status = ["auth", "status", "--active", "--hostname", "github.com"];
    gh(&status, &[]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_the_shell_does_not_find_is_not_installed() {
        let error = run_logged("wtm-missing-gh", &["--version"], &[]).unwrap_err();
        assert_eq!(error.failure, GithubFailure::NotInstalled);
    }

    #[test]
    fn marks_a_pull_request_ready_through_gh() {
        let ready = mark_ready("org/repo", 7, |args, _| {
            assert_eq!(args, ["pr", "ready", "7", "--repo", "github.com/org/repo"]);
            Ok(Vec::new())
        });
        assert_eq!(ready, Ok(()));
        assert!(mark_ready("org/repo", 7, |_, _| Err("denied".into())).is_err());
        assert!(mark_ready("org/repo", 0, |_, _| Ok(Vec::new())).is_err());
        assert!(tauri::async_runtime::block_on(github_pr_ready("org/repo;bad".into(), 7)).is_err());
    }

    #[test]
    fn authentication_is_what_gh_auth_status_says() {
        assert_eq!(authentication(|_, _| Ok(Vec::new())), Ok(()));
        let rejected = authentication(|args, _| {
            assert_eq!(args[..2], ["auth", "status"]);
            Err(GithubError::from_exit(Some(4), ""))
        });
        assert_eq!(
            rejected.unwrap_err().failure,
            GithubFailure::Unauthenticated
        );
    }

    #[test]
    fn gh_resolves_through_the_login_shell() {
        assert_eq!(
            run_gh(&["--version"], b"").is_ok(),
            crate::commands::login_shell::cli_available("gh")
        );
    }

    fn parse_statuses(bytes: &[u8]) -> Result<HashMap<u32, GithubPrStatus>, String> {
        let value: Value = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        Ok(repo_statuses(&value["data"]["repository"]))
    }

    fn pr_ref(repo_slug: &str, number: u32) -> GithubPrRef {
        GithubPrRef {
            repo_slug: repo_slug.into(),
            number,
        }
    }

    #[test]
    fn one_query_covers_every_repository_without_repeating_or_malformed_prs() {
        let prs = [
            ("org/web", 2),
            ("org/api", 2),
            ("org/web", 2),
            ("org/web", 3),
            ("org/web;bad", 2),
            ("org/web", 0),
        ];
        let repos = group_by_repo(prs.map(|(slug, number)| pr_ref(slug, number)).to_vec());
        let payload = batch_payload(&repos);
        let query = payload["query"].as_str().unwrap();
        assert_eq!(query.matches("repository(").count(), 2);
        assert_eq!(query.matches("pr2: pullRequest(number: 2)").count(), 2);
        assert_eq!(query.matches("pullRequest(").count(), 3);
        assert_eq!(
            payload["variables"],
            json!({"owner0": "org", "name0": "api", "owner1": "org", "name1": "web"})
        );
    }

    #[test]
    fn an_inaccessible_repository_does_not_affect_the_others() {
        let statuses = query_statuses(vec![pr_ref("org/gone", 1), pr_ref("org/web", 1)], |_, _| {
            Ok(br#"{"data":{"repo0":null,"repo1":{"pr1":{"state":"OPEN","isDraft":false}}},"errors":[{"type":"NOT_FOUND"}]}"#.to_vec())
        })
        .unwrap();
        assert_eq!(statuses.keys().collect::<Vec<_>>(), ["org/web#1"]);
    }

    #[test]
    fn a_batch_reports_failures_and_skips_github_without_valid_prs() {
        let offline: GhRunner = |_, _| Err("offline".into());
        assert_eq!(
            query_statuses(vec![pr_ref("org/web", 1)], offline).unwrap_err(),
            "offline"
        );
        let unavailable: GhRunner = |_, _| Ok(br#"{"data":null}"#.to_vec());
        assert!(query_statuses(vec![pr_ref("org/web", 1)], unavailable).is_err());
        let only_malformed = github_pr_status_batch(vec![pr_ref("bad", 1)]);
        assert!(tauri::async_runtime::block_on(only_malformed)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn a_batch_of_only_inaccessible_repositories_is_an_answer() {
        assert!(has_partial_data(br#"{"data":{"repo0":null}}"#));
        assert!(!has_partial_data(br#"{"data":{"repository":null}}"#));
        assert!(!has_partial_data(b"bad"));
    }

    #[test]
    fn partial_response_preserves_valid_prs() {
        let bytes = br#"{"data":{"repository":{"pr1":{"state":"OPEN","isDraft":true,"reviewDecision":"APPROVED","commits":{"nodes":[{"commit":{"oid":"abc123","statusCheckRollup":{"state":"FAILURE"}}}]}},"pr2":null}},"errors":[{"message":"missing"}]}"#;
        let statuses = parse_statuses(bytes).unwrap();
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[&1].ci, "failing");
        assert_eq!(statuses[&1].review, "approved");
        assert!(statuses[&1].is_draft);
        assert_eq!(statuses[&1].head_sha.as_deref(), Some("abc123"));
        assert!(!statuses[&1].has_conflicts);
        assert!(parse_statuses(b"bad").is_err());
    }

    #[test]
    fn process_times_out_and_reports_failures() {
        let mut slow = Command::new("/bin/sh");
        slow.args(["-c", "sleep 10"]);
        assert_eq!(
            run_process(&mut slow, &[], Duration::from_millis(30), false).unwrap_err(),
            GithubError::timed_out()
        );
        let mut failed = Command::new("/bin/sh");
        failed.args(["-c", "echo 'gh: HTTP 502' >&2; exit 1"]);
        let error = run_process(&mut failed, &[], Duration::from_secs(5), false).unwrap_err();
        assert_eq!(error.failure, GithubFailure::Transient);
    }
    #[test]
    fn process_preserves_graphql_data_on_nonzero_exit_and_passes_stdin() {
        let payload = br#"{"data":{"repository":{"pr1":null}},"errors":[{"message":"missing"}]}"#;
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "cat; exit 1"]);
        assert_eq!(
            run_process(&mut command, payload, Duration::from_secs(5), true).unwrap(),
            payload
        );
    }

    #[test]
    fn counts_finished_checks_across_check_runs_and_status_contexts() {
        let bytes = br#"{"data":{"repository":{"pr1":{"state":"OPEN","isDraft":false,"commits":{"nodes":[{"commit":{"statusCheckRollup":{"state":"PENDING","contexts":{"totalCount":6,"checkRunCountsByState":[{"state":"SUCCESS","count":2},{"state":"IN_PROGRESS","count":1},{"state":"QUEUED","count":1}],"statusContextCountsByState":[{"state":"PENDING","count":1},{"state":"FAILURE","count":1}]}}}}]}}}}}"#;
        let status = &parse_statuses(bytes).unwrap()[&1];
        assert_eq!(status.ci, "running");
        assert_eq!(status.checks_total, Some(6));
        assert_eq!(status.checks_done, Some(3));
        assert_eq!(status.checks_failed, Some(1));
    }

    #[test]
    fn counts_failed_checks_of_every_failing_conclusion() {
        let bytes = br#"{"data":{"repository":{"pr1":{"state":"OPEN","isDraft":false,"commits":{"nodes":[{"commit":{"statusCheckRollup":{"state":"FAILURE","contexts":{"totalCount":8,"checkRunCountsByState":[{"state":"SUCCESS","count":2},{"state":"FAILURE","count":1},{"state":"TIMED_OUT","count":1},{"state":"CANCELLED","count":1},{"state":"ACTION_REQUIRED","count":1},{"state":"STARTUP_FAILURE","count":1}],"statusContextCountsByState":[{"state":"ERROR","count":1}]}}}}]}}}}}"#;
        let status = &parse_statuses(bytes).unwrap()[&1];
        assert_eq!(status.checks_done, Some(8));
        assert_eq!(status.checks_failed, Some(6));
    }

    fn approval_author(reviews: Value) -> Option<String> {
        let bytes = serde_json::to_vec(&json!({"data": {"repository": {"pr1": {
            "state": "OPEN", "isDraft": false, "reviewDecision": "APPROVED",
            "latestReviews": {"nodes": [{"state": "COMMENTED", "author": {"__typename": "User"}}]},
            "latestOpinionatedReviews": {"nodes": reviews}, "commits": {"nodes": []}
        }}}}))
        .unwrap();
        parse_statuses(&bytes)
            .unwrap()
            .remove(&1)
            .unwrap()
            .reviewed_by
    }

    #[test]
    fn approval_only_from_bots_is_a_bot_approval() {
        let reviews = json!([
            {"state": "APPROVED", "author": {"__typename": "Bot"}},
            {"state": "COMMENTED", "author": {"__typename": "User"}}
        ]);
        assert_eq!(approval_author(reviews).as_deref(), Some("bot"));
    }

    #[test]
    fn approval_from_any_person_is_a_human_approval() {
        let reviews = json!([
            {"state": "APPROVED", "author": {"__typename": "Bot"}},
            {"state": "APPROVED", "author": {"__typename": "User"}}
        ]);
        assert_eq!(approval_author(reviews).as_deref(), Some("human"));
    }

    #[test]
    fn comment_reviews_without_a_decision_are_commented() {
        let review_of = |decision: Value| {
            let bytes = serde_json::to_vec(&json!({"data": {"repository": {"pr1": {
                "state": "OPEN", "isDraft": false, "reviewDecision": decision,
                "latestReviews": {"nodes": [{"state": "COMMENTED", "author": {"__typename": "User"}}]},
                "commits": {"nodes": []}
            }}}}))
            .unwrap();
            parse_statuses(&bytes).unwrap().remove(&1).unwrap().review
        };
        assert_eq!(review_of(json!(null)), "commented");
        assert_eq!(review_of(json!("REVIEW_REQUIRED")), "commented");
        assert_eq!(review_of(json!("CHANGES_REQUESTED")), "changes_requested");
    }

    #[test]
    fn comments_next_to_an_approval_or_change_request_are_not_commented() {
        for opinion in ["APPROVED", "CHANGES_REQUESTED"] {
            let bytes = serde_json::to_vec(&json!({"data": {"repository": {"pr1": {
                "state": "OPEN", "isDraft": false, "reviewDecision": null,
                "latestReviews": {"nodes": [{"state": "COMMENTED", "author": {"__typename": "Bot"}}]},
                "latestOpinionatedReviews": {"nodes": [{"state": opinion, "author": {"__typename": "User"}}]},
                "commits": {"nodes": []}
            }}}}))
            .unwrap();
            let status = parse_statuses(&bytes).unwrap().remove(&1).unwrap();
            assert_eq!(status.review, "pending");
            assert_eq!(status.reviewed_by, None);
        }
    }

    #[test]
    fn comments_only_from_bots_are_bot_comments() {
        let bytes = |reviews: Value| {
            serde_json::to_vec(&json!({"data": {"repository": {"pr1": {
                "state": "OPEN", "isDraft": false, "reviewDecision": null,
                "latestReviews": {"nodes": reviews}, "commits": {"nodes": []}
            }}}}))
            .unwrap()
        };
        let commenter = |reviews: Value| {
            parse_statuses(&bytes(reviews))
                .unwrap()
                .remove(&1)
                .unwrap()
                .reviewed_by
        };
        let bot = json!({"state": "COMMENTED", "author": {"__typename": "Bot"}});
        let person = json!({"state": "COMMENTED", "author": {"__typename": "User"}});
        assert_eq!(commenter(json!([bot])).as_deref(), Some("bot"));
        assert_eq!(commenter(json!([bot, person])).as_deref(), Some("human"));
    }

    #[test]
    fn approval_without_visible_reviews_is_a_human_approval() {
        assert_eq!(approval_author(json!([])).as_deref(), Some("human"));
    }

    #[test]
    fn reports_merge_conflicts() {
        let bytes = br#"{"data":{"repository":{"pr1":{"state":"OPEN","isDraft":false,"mergeable":"CONFLICTING","reviewDecision":null,"commits":{"nodes":[]}}}}}"#;
        assert!(parse_statuses(bytes).unwrap()[&1].has_conflicts);
    }

    #[test]
    fn parses_pull_request_labels() {
        let bytes = br#"{"data":{"repository":{"pr1":{"state":"OPEN","isDraft":false,"reviewDecision":null,"labels":{"nodes":[{"name":"bug","color":"d73a4a"},{"name":"risk:low"}]},"commits":{"nodes":[]}},"pr2":{"state":"OPEN","isDraft":false,"reviewDecision":null,"commits":{"nodes":[]}}}}}"#;
        let statuses = parse_statuses(bytes).unwrap();
        assert_eq!(
            statuses[&1].labels,
            [
                GithubLabel {
                    name: "bug".into(),
                    color: "#d73a4a".into()
                },
                GithubLabel {
                    name: "risk:low".into(),
                    color: "#".into()
                }
            ]
        );
        assert!(statuses[&2].labels.is_empty());
    }

    #[test]
    fn checks_payload_validates_inputs() {
        let payload = checks_payload("org/repo", 7).unwrap();
        assert_eq!(payload["variables"]["number"], 7);
        assert!(checks_payload("org/repo;bad", 7).is_err());
        assert!(checks_payload("org/repo", 0).is_err());
    }

    #[test]
    fn parses_check_runs_and_status_contexts_sorted_by_state() {
        let bytes = serde_json::to_vec(&json!({"data": {"repository": {"pullRequest": {"commits": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": {"nodes": [
            {"__typename": "CheckRun", "name": "lint", "status": "COMPLETED", "conclusion": "SUCCESS", "detailsUrl": "https://ci/lint"},
            {"__typename": "CheckRun", "name": "docs", "status": "COMPLETED", "conclusion": "SKIPPED", "detailsUrl": ""},
            {"__typename": "CheckRun", "name": "test", "status": "IN_PROGRESS", "conclusion": null, "detailsUrl": "https://ci/test"},
            {"__typename": "CheckRun", "name": "build", "status": "COMPLETED", "conclusion": "TIMED_OUT", "detailsUrl": "https://ci/build"},
            {"__typename": "StatusContext", "context": "deploy", "state": "ERROR", "targetUrl": "https://ci/deploy"},
            {"__typename": "StatusContext", "context": "preview", "state": "PENDING", "targetUrl": null},
            {"__typename": "FutureContext", "name": "ignored"}
        ]}}}}]}}}}}))
        .unwrap();
        let checks = parse_checks(&bytes).unwrap();
        let summary: Vec<_> = checks.iter().map(|c| (c.name.as_str(), c.state)).collect();
        assert_eq!(
            summary,
            [
                ("build", "failing"),
                ("deploy", "failing"),
                ("preview", "running"),
                ("test", "running"),
                ("lint", "passing"),
                ("docs", "skipped"),
            ]
        );
        assert_eq!(checks[0].url.as_deref(), Some("https://ci/build"));
        assert_eq!(checks[5].url, None);
    }

    #[test]
    fn queries_checks_through_gh_graphql() {
        let checks = query_checks("org/repo", 7, |args, input| {
            assert_eq!(args[..2], ["api", "graphql"]);
            let payload: Value = serde_json::from_slice(input).unwrap();
            assert_eq!(payload["variables"]["number"], 7);
            Ok(br#"{"data":{"repository":{"pullRequest":{"commits":{"nodes":[{"commit":{"statusCheckRollup":{"contexts":{"nodes":[{"__typename":"CheckRun","name":"lint","status":"COMPLETED","conclusion":"SUCCESS","detailsUrl":null}]}}}}]}}}}}"#.to_vec())
        })
        .unwrap();
        assert_eq!(checks[0].name, "lint");
        assert_eq!(
            query_checks("org/repo", 7, |_, _| Err("denied".into())).unwrap_err(),
            "denied"
        );
        assert!(
            tauri::async_runtime::block_on(github_pr_checks("org/repo;bad".into(), 7)).is_err()
        );
    }

    #[test]
    fn checks_without_rollup_are_empty_and_missing_prs_fail() {
        let bytes = br#"{"data":{"repository":{"pullRequest":{"commits":{"nodes":[{"commit":{"statusCheckRollup":null}}]}}}}}"#;
        assert!(parse_checks(bytes).unwrap().is_empty());
        assert!(parse_checks(br#"{"data":{"repository":{"pullRequest":null}}}"#).is_err());
        assert!(parse_checks(b"bad").is_err());
    }

    #[test]
    fn normalizes_all_ci_and_review_states() {
        for (raw, expected) in [
            ("SUCCESS", "passing"),
            ("FAILURE", "failing"),
            ("ERROR", "failing"),
            ("PENDING", "running"),
            ("EXPECTED", "running"),
            ("NEW", "unknown"),
        ] {
            let bytes = serde_json::to_vec(&json!({"data": {"repository": {"pr1": {
                "state": "OPEN", "isDraft": false, "reviewDecision": "REVIEW_REQUIRED",
                "commits": {"nodes": [{"commit": {"statusCheckRollup": {"state": raw}}}]}
            }}}}))
            .unwrap();
            let status = parse_statuses(&bytes).unwrap().remove(&1).unwrap();
            assert_eq!(status.ci, expected);
            assert_eq!(status.review, "pending");
            assert_eq!(status.reviewed_by, None);
        }
        for (raw, expected) in [
            ("APPROVED", "approved"),
            ("CHANGES_REQUESTED", "changes_requested"),
            ("REVIEW_REQUIRED", "pending"),
        ] {
            let bytes = serde_json::to_vec(&json!({"data": {"repository": {"pr1": {
                "state": "MERGED", "isDraft": false, "reviewDecision": raw,
                "commits": {"nodes": [{"commit": {"statusCheckRollup": null}}]}
            }}}}))
            .unwrap();
            let status = parse_statuses(&bytes).unwrap().remove(&1).unwrap();
            assert_eq!(status.state, "merged");
            assert_eq!(status.review, expected);
            assert_eq!(status.ci, "none");
        }
    }
}
