use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use super::login_shell::LoginShell;

use wtm_base::github::{current_checks, CheckContext, CheckState, CHECK_CONTEXT_FIELDS};
pub use wtm_base::github::{repo_alias, run_gh_launch, run_process};
use wtm_base::service::ServiceError;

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

pub(super) fn run_gh(args: &[&str], input: &[u8]) -> Result<Vec<u8>, ServiceError> {
    run_logged("gh", args, input)
}

fn run_logged(program: &str, args: &[&str], input: &[u8]) -> Result<Vec<u8>, ServiceError> {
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
            "pr{number}: pullRequest(number: {number}) {{ state isDraft mergeable reviewDecision latestReviews(first: 20) {{ nodes {{ state author {{ __typename }} }} }} latestOpinionatedReviews(first: 20) {{ nodes {{ state author {{ __typename }} }} }} labels(first: 20) {{ nodes {{ name color }} }} commits(last: 1) {{ nodes {{ commit {{ oid statusCheckRollup {{ state contexts(first: 100) {{ totalCount nodes {{ {CHECK_CONTEXT_FIELDS} }} checkRunCountsByState {{ state count }} statusContextCountsByState {{ state count }} }} }} }} }} }} }}"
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

fn count_checks_in(contexts: &Value, state: CheckState) -> u64 {
    ["checkRunCountsByState", "statusContextCountsByState"]
        .iter()
        .filter_map(|field| contexts[field].as_array())
        .flatten()
        .filter(|entry| entry["state"].as_str().map(CheckState::of) == Some(state))
        .filter_map(|entry| entry["count"].as_u64())
        .sum()
}

fn check_contexts(contexts: &Value) -> Vec<CheckContext> {
    contexts["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|node| CheckContext::deserialize(node).ok())
        .collect()
}

struct ChecksProgress {
    ci: &'static str,
    total: Option<u64>,
    done: Option<u64>,
    failed: Option<u64>,
}

impl ChecksProgress {
    fn of(pr: &Value) -> Self {
        let rollup = pr
            .pointer("/commits/nodes/0/commit/statusCheckRollup")
            .unwrap_or(&Value::Null);
        let contexts = &rollup["contexts"];
        let read = check_contexts(contexts);
        match contexts["totalCount"].as_u64() {
            Some(total) if total > 0 && total == read.len() as u64 => Self::of_current(&read),
            total => Self::as_github_counts(rollup, total),
        }
    }

    fn of_current(contexts: &[CheckContext]) -> Self {
        let checks = current_checks(contexts);
        let count = |state| checks.iter().filter(|check| check.state == state).count() as u64;
        let (total, running) = (checks.len() as u64, count(CheckState::Running));
        let failed = count(CheckState::Failing);
        Self {
            ci: match (failed, running) {
                (0, 0) => "passing",
                (0, _) => "running",
                _ => "failing",
            },
            total: Some(total),
            done: Some(total - running),
            failed: Some(failed),
        }
    }

    /// For a PR with more checks than one page: GitHub's counts include the replaced executions.
    fn as_github_counts(rollup: &Value, total: Option<u64>) -> Self {
        let contexts = &rollup["contexts"];
        let unfinished = count_checks_in(contexts, CheckState::Running);
        Self {
            ci: match rollup["state"].as_str() {
                Some("SUCCESS") => "passing",
                Some("FAILURE" | "ERROR") => "failing",
                Some("PENDING" | "EXPECTED") => "running",
                None => "none",
                _ => "unknown",
            },
            total,
            done: total.map(|total| total.saturating_sub(unfinished)),
            failed: total.map(|_| count_checks_in(contexts, CheckState::Failing)),
        }
    }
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
        let review = match pr["reviewDecision"].as_str() {
            Some("APPROVED") => "approved",
            Some("CHANGES_REQUESTED") => "changes_requested",
            _ if has_comment_review_only(pr) => "commented",
            _ => "pending",
        };
        let checks = ChecksProgress::of(pr);
        statuses.insert(
            number,
            GithubPrStatus {
                state: state.into(),
                is_draft,
                ci: checks.ci.into(),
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
                checks_total: checks.total,
                checks_done: checks.done,
                checks_failed: checks.failed,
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
    state: CheckState,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

/// The PR's checks GitHub answered, out of `total`.
#[derive(serde::Serialize, Debug, PartialEq)]
pub struct GithubPrChecks {
    checks: Vec<GithubPrCheck>,
    total: u64,
}

fn checks_payload(repo_slug: &str, number: u32) -> Result<Value, String> {
    let (owner, name) = validate_repo(repo_slug)?;
    if number == 0 {
        return Err("Invalid pull request number".into());
    }
    Ok(json!({
        "query": format!("query($owner: String!, $name: String!, $number: Int!) {{ repository(owner: $owner, name: $name) {{ pullRequest(number: $number) {{ commits(last: 1) {{ nodes {{ commit {{ statusCheckRollup {{ contexts(first: 100) {{ totalCount nodes {{ {CHECK_CONTEXT_FIELDS} }} }} }} }} }} }} }} }} }}"),
        "variables": {"owner": owner, "name": name, "number": number},
    }))
}

fn parse_checks(bytes: &[u8]) -> Result<GithubPrChecks, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| "Invalid GitHub response")?;
    let pr = value
        .pointer("/data/repository/pullRequest")
        .filter(|pr| pr.is_object())
        .ok_or("GitHub pull request unavailable")?;
    let contexts = pr
        .pointer("/commits/nodes/0/commit/statusCheckRollup/contexts")
        .unwrap_or(&Value::Null);
    let read = check_contexts(contexts);
    let mut checks: Vec<_> = current_checks(&read)
        .into_iter()
        .map(|check| GithubPrCheck {
            name: check.name.to_owned(),
            state: check.state,
            url: check.url.filter(|url| !url.is_empty()).map(str::to_owned),
        })
        .collect();
    checks.sort_by(|a, b| (a.state, &a.name).cmp(&(b.state, &b.name)));
    let replaced = (read.len() - checks.len()) as u64;
    let total = contexts["totalCount"]
        .as_u64()
        .unwrap_or_default()
        .saturating_sub(replaced);
    Ok(GithubPrChecks { checks, total })
}

pub(super) type GhRunner = fn(&[&str], &[u8]) -> Result<Vec<u8>, ServiceError>;

fn query_checks(repo_slug: &str, pr_number: u32, gh: GhRunner) -> Result<GithubPrChecks, String> {
    let payload = checks_payload(repo_slug, pr_number)?;
    let bytes = gh(
        &["api", "graphql", "--hostname", "github.com", "--input", "-"],
        &serde_json::to_vec(&payload).unwrap(),
    )?;
    parse_checks(&bytes)
}

#[tauri::command]
pub async fn github_pr_checks(repo_slug: String, pr_number: u32) -> Result<GithubPrChecks, String> {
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

pub(super) fn authentication(gh: GhRunner) -> Result<(), ServiceError> {
    let status = ["auth", "status", "--active", "--hostname", "github.com"];
    gh(&status, &[]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wtm_base::service::ServiceFailure;

    #[test]
    fn a_program_the_shell_does_not_find_is_not_installed() {
        let error = run_logged("wtm-missing-gh", &["--version"], &[]).unwrap_err();
        assert_eq!(error.failure, ServiceFailure::NotInstalled);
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
            Err(ServiceError::from_gh_exit(Some(4), ""))
        });
        assert_eq!(
            rejected.unwrap_err().failure,
            ServiceFailure::Unauthenticated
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
        let bytes = br#"{"data":{"repository":{"pr1":{"state":"OPEN","isDraft":false,"commits":{"nodes":[{"commit":{"statusCheckRollup":{"state":"FAILURE","contexts":{"totalCount":9,"checkRunCountsByState":[{"state":"SUCCESS","count":2},{"state":"STALE","count":1},{"state":"FAILURE","count":1},{"state":"TIMED_OUT","count":1},{"state":"CANCELLED","count":1},{"state":"ACTION_REQUIRED","count":1},{"state":"STARTUP_FAILURE","count":1}],"statusContextCountsByState":[{"state":"ERROR","count":1}]}}}}]}}}}}"#;
        let status = &parse_statuses(bytes).unwrap()[&1];
        assert_eq!(status.checks_done, Some(9));
        assert_eq!(status.checks_failed, Some(7));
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
        let bytes = serde_json::to_vec(&json!({"data": {"repository": {"pullRequest": {"commits": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": {"totalCount": 130, "nodes": [
            {"__typename": "CheckRun", "name": "lint", "status": "COMPLETED", "conclusion": "SUCCESS", "detailsUrl": "https://ci/lint"},
            {"__typename": "CheckRun", "name": "docs", "status": "COMPLETED", "conclusion": "SKIPPED", "detailsUrl": ""},
            {"__typename": "CheckRun", "name": "test", "status": "IN_PROGRESS", "conclusion": null, "detailsUrl": "https://ci/test"},
            {"__typename": "CheckRun", "name": "build", "status": "COMPLETED", "conclusion": "TIMED_OUT", "detailsUrl": "https://ci/build"},
            {"__typename": "StatusContext", "context": "deploy", "state": "ERROR", "targetUrl": "https://ci/deploy"},
            {"__typename": "StatusContext", "context": "preview", "state": "PENDING", "targetUrl": null},
            {"__typename": "CheckRun", "name": "audit", "status": "COMPLETED", "conclusion": "STALE", "detailsUrl": null},
            {"__typename": "FutureContext", "name": "ignored"}
        ]}}}}]}}}}}))
        .unwrap();
        let GithubPrChecks { checks, total } = parse_checks(&bytes).unwrap();
        assert_eq!(total, 130);
        let summary: Vec<_> = checks.iter().map(|c| (c.name.as_str(), c.state)).collect();
        assert_eq!(
            summary,
            [
                ("audit", CheckState::Failing),
                ("build", CheckState::Failing),
                ("deploy", CheckState::Failing),
                ("preview", CheckState::Running),
                ("test", CheckState::Running),
                ("lint", CheckState::Passing),
                ("docs", CheckState::Skipped),
            ]
        );
        assert_eq!(checks[1].url.as_deref(), Some("https://ci/build"));
        assert_eq!(checks[6].url, None);
    }

    /// Check `id` of a workflow's run `id`, listed from the newest run as GitHub may do.
    fn job(id: u64, name: &str, conclusion: &str) -> Value {
        json!({"__typename": "CheckRun", "databaseId": id, "name": name, "status": "COMPLETED",
            "conclusion": conclusion, "startedAt": format!("2026-11-05T12:0{id}:00Z"),
            "checkSuite": {"workflowRun": {"databaseId": id, "event": "pull_request", "workflow": {"databaseId": 1}}}})
    }

    #[test]
    fn lists_only_the_newest_execution_of_a_check() {
        let bytes = serde_json::to_vec(&json!({"data": {"repository": {"pullRequest": {"commits": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": {
            "totalCount": 130, "nodes": [job(2, "test", "SUCCESS"), job(1, "test", "CANCELLED")]
        }}}}]}}}}}))
        .unwrap();
        let GithubPrChecks { checks, total } = parse_checks(&bytes).unwrap();
        assert_eq!(total, 129);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].state, CheckState::Passing);
    }

    fn status_of_checks(github_state: &str, total: u64, nodes: Value) -> GithubPrStatus {
        let bytes = serde_json::to_vec(&json!({"data": {"repository": {"pr1": {
            "state": "OPEN", "isDraft": false, "commits": {"nodes": [{"commit": {"statusCheckRollup": {
                "state": github_state, "contexts": {"totalCount": total, "nodes": nodes,
                    "checkRunCountsByState": [{"state": "CANCELLED", "count": 1}, {"state": "SUCCESS", "count": total - 1}]}
            }}}]}
        }}}}))
        .unwrap();
        parse_statuses(&bytes).unwrap().remove(&1).unwrap()
    }

    fn checks_summary(status: &GithubPrStatus) -> (&str, Option<u64>, Option<u64>, Option<u64>) {
        (
            &status.ci,
            status.checks_total,
            status.checks_done,
            status.checks_failed,
        )
    }

    #[test]
    fn a_status_counts_only_the_newest_execution_of_a_check() {
        let replaced = json!([job(2, "test", "SUCCESS"), job(1, "test", "CANCELLED")]);
        let status = status_of_checks("FAILURE", 2, replaced);
        assert_eq!(
            checks_summary(&status),
            ("passing", Some(1), Some(1), Some(0))
        );

        let failed_again = json!([job(2, "test", "FAILURE"), job(1, "test", "SUCCESS")]);
        let status = status_of_checks("FAILURE", 2, failed_again);
        assert_eq!(
            checks_summary(&status),
            ("failing", Some(1), Some(1), Some(1))
        );
    }

    #[test]
    fn a_status_runs_until_the_newest_execution_finishes() {
        let mut running = job(2, "test", "SUCCESS");
        running["status"] = json!("IN_PROGRESS");
        let nodes = json!([running, job(1, "test", "CANCELLED")]);
        let status = status_of_checks("FAILURE", 2, nodes);
        assert_eq!(
            checks_summary(&status),
            ("running", Some(1), Some(0), Some(0))
        );
    }

    #[test]
    fn a_status_with_more_checks_than_one_page_is_the_one_github_gives() {
        let first_page = json!([job(2, "test", "SUCCESS"), job(1, "test", "CANCELLED")]);
        let status = status_of_checks("FAILURE", 130, first_page);
        assert_eq!(
            checks_summary(&status),
            ("failing", Some(130), Some(130), Some(1))
        );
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
        assert_eq!(checks.checks[0].name, "lint");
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
        assert!(parse_checks(bytes).unwrap().checks.is_empty());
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
