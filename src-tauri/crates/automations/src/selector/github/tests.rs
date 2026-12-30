use std::sync::Mutex;

use serde_json::{json, Map};

use super::*;

/// What GitHub answers to each query, given the query and how many came before it.
type Answer = dyn Fn(&str, usize) -> Result<Value, ServiceError> + Send + Sync;

struct Github {
    queries: Arc<Mutex<Vec<(String, Value)>>>,
    pull_requests: GithubPullRequests,
}

impl Github {
    fn answering(
        answer: impl Fn(&str, usize) -> Result<Value, ServiceError> + Send + Sync + 'static,
    ) -> Self {
        let queries: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let recorded = queries.clone();
        let answer: Box<Answer> = Box::new(answer);
        let graphql = move |query: &str, variables: Value| {
            let mut queries = recorded.lock().unwrap();
            queries.push((query.to_string(), variables));
            answer(query, queries.len() - 1)
        };
        let pull_requests =
            GithubPullRequests::retrying(Box::new(graphql), vec![Duration::ZERO, Duration::ZERO]);
        Self {
            queries,
            pull_requests,
        }
    }

    fn queries(&self) -> Vec<String> {
        let queries = self.queries.lock().unwrap();
        queries.iter().map(|(query, _)| query.clone()).collect()
    }

    fn open(&self, urls: &[&str]) -> Result<Vec<OpenPullRequest>, ServiceError> {
        let urls: Vec<String> = urls.iter().map(|url| url.to_string()).collect();
        self.pull_requests.open(&urls)
    }
}

fn url(repo: &str, number: u64) -> String {
    format!("https://github.com/acme/{repo}/pull/{number}")
}

fn states(answers: &[(&str, &str)]) -> Value {
    let mut data = Map::new();
    for (alias, pr) in answers {
        let (repo, number) = alias.split_once('/').unwrap();
        let repository = data.entry(repo.to_string()).or_insert_with(|| json!({}));
        repository[format!("pr{number}")] = json!({ "state": pr });
    }
    json!({ "data": data })
}

fn files(paths: &[&str], next: Option<&str>) -> Value {
    let nodes: Vec<Value> = paths.iter().map(|path| json!({ "path": path })).collect();
    json!({
        "nodes": nodes,
        "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
    })
}

fn open_pr(url: String, files: &[&str]) -> OpenPullRequest {
    OpenPullRequest {
        url,
        files: files.iter().map(|file| file.to_string()).collect(),
    }
}

fn transient() -> ServiceError {
    ServiceError::from_gh_exit(Some(1), "gh: HTTP 503")
}

#[test]
fn no_prs_ask_github_nothing() {
    let github = Github::answering(|_, _| Ok(json!({})));
    assert_eq!(github.open(&[]), Ok(Vec::new()));
    assert!(github.queries().is_empty());
}

#[test]
fn closed_prs_of_several_repositories_take_one_query_and_no_files() {
    let github = Github::answering(|_, _| {
        Ok(states(&[
            ("repo0/1", "MERGED"),
            ("repo0/2", "CLOSED"),
            ("repo1/1", "MERGED"),
        ]))
    });

    let open = github.open(&[&url("api", 1), &url("api", 2), &url("web", 1)]);

    assert_eq!(open, Ok(Vec::new()));
    let queries = github.queries.lock().unwrap();
    assert_eq!(queries.len(), 1);
    let (query, variables) = &queries[0];
    assert_eq!(
        query,
        "query($owner0: String!, $name0: String!, $owner1: String!, $name1: String!) { \
         repo0: repository(owner: $owner0, name: $name0) { pr1: pullRequest(number: 1) { state } pr2: pullRequest(number: 2) { state } } \
         repo1: repository(owner: $owner1, name: $name1) { pr1: pullRequest(number: 1) { state } } }"
    );
    assert_eq!(
        variables,
        &json!({ "owner0": "acme", "name0": "api", "owner1": "acme", "name1": "web" })
    );
}

#[test]
fn only_open_prs_are_asked_for_their_files() {
    let github = Github::answering(|query, index| match index {
        0 => Ok(states(&[
            ("repo0/1", "MERGED"),
            ("repo0/2", "OPEN"),
            ("repo0/3", "OPEN"),
        ])),
        _ => {
            assert!(!query.contains("pr1:"), "{query}");
            Ok(json!({ "data": { "repo0": {
                "pr2": { "files": files(&["a.rb"], None) },
                "pr3": { "files": files(&["b.rb", "c.rb"], None) },
            } } }))
        }
    });

    let open = github.open(&[&url("api", 1), &url("api", 2), &url("api", 3)]);

    assert_eq!(
        open,
        Ok(vec![
            open_pr(url("api", 2), &["a.rb"]),
            open_pr(url("api", 3), &["b.rb", "c.rb"]),
        ])
    );
    assert_eq!(github.queries().len(), 2);
    assert!(github.queries()[1].contains("files(first: 100) {"));
}

#[test]
fn a_reopened_pr_counts_again() {
    let github = Github::answering(|query, index| match (index, query.contains("files")) {
        (0, _) => Ok(states(&[("repo0/1", "CLOSED")])),
        (_, false) => Ok(states(&[("repo0/1", "OPEN")])),
        (_, true) => {
            Ok(json!({ "data": { "repo0": { "pr1": { "files": files(&["a.rb"], None) } } } }))
        }
    });
    assert_eq!(github.open(&[&url("api", 1)]), Ok(Vec::new()));
    assert_eq!(
        github.open(&[&url("api", 1)]),
        Ok(vec![open_pr(url("api", 1), &["a.rb"])])
    );
}

#[test]
fn files_beyond_the_first_page_are_followed() {
    let github = Github::answering(|query, index| match index {
        0 => Ok(states(&[("repo0/1", "OPEN")])),
        1 => {
            Ok(json!({ "data": { "repo0": { "pr1": { "files": files(&["a.rb"], Some("c1")) } } } }))
        }
        2 => {
            assert!(
                query.contains(r#"files(first: 100, after: "c1")"#),
                "{query}"
            );
            Ok(json!({ "data": { "repo0": { "pr1": { "files": files(&["b.rb"], Some("c2")) } } } }))
        }
        _ => Ok(json!({ "data": { "repo0": { "pr1": { "files": files(&["c.rb"], None) } } } })),
    });
    assert_eq!(
        github.open(&[&url("api", 1)]),
        Ok(vec![open_pr(url("api", 1), &["a.rb", "b.rb", "c.rb"])])
    );
    assert_eq!(github.queries().len(), 4);
}

#[test]
fn a_pr_deleted_while_its_files_were_read_keeps_the_files_read() {
    let deleted = json!({
        "data": { "repo0": { "pr1": null } },
        "errors": [{ "type": "NOT_FOUND", "path": ["repo0", "pr1"], "message": "Could not resolve to a PullRequest" }],
    });
    let github = Github::answering(move |_, index| match index {
        0 => Ok(states(&[("repo0/1", "OPEN")])),
        1 => {
            Ok(json!({ "data": { "repo0": { "pr1": { "files": files(&["a.rb"], Some("c1")) } } } }))
        }
        _ => Ok(deleted.clone()),
    });
    assert_eq!(
        github.open(&[&url("api", 1)]),
        Ok(vec![open_pr(url("api", 1), &["a.rb"])])
    );
}

#[test]
fn a_deleted_pr_is_not_open_and_does_not_hide_the_others() {
    let github = Github::answering(|_, index| match index {
        0 => Ok(json!({
            "data": { "repo0": { "pr1": null, "pr2": { "state": "OPEN" } } },
            "errors": [{ "type": "NOT_FOUND", "path": ["repo0", "pr1"], "message": "Could not resolve to a PullRequest with the number of 1." }],
        })),
        _ => Ok(json!({
            "data": { "repo0": { "pr2": null } },
            "errors": [{ "type": "NOT_FOUND", "path": ["repo0", "pr2"], "message": "Could not resolve to a PullRequest" }],
        })),
    });
    assert_eq!(
        github.open(&[&url("api", 1), &url("api", 2)]),
        Ok(Vec::new())
    );
    assert_eq!(github.queries().len(), 2);
}

#[test]
fn a_repository_github_does_not_find_fails_the_answer() {
    let github = Github::answering(|_, _| {
        Ok(json!({
            "data": { "repo0": null, "repo1": { "pr1": { "state": "MERGED" } } },
            "errors": [{ "type": "NOT_FOUND", "path": ["repo0"], "message": "Could not resolve to a Repository with the name 'acme/api'." }],
        }))
    });
    let error = github.open(&[&url("api", 1), &url("web", 1)]).unwrap_err();
    assert_eq!(error.failure, ServiceFailure::NoAccess);
    assert_eq!(
        error.to_string(),
        "PR acme/api#1: GitHub could not find it or your account has no access to it: Could not resolve to a Repository with the name 'acme/api'."
    );
    assert_eq!(github.queries().len(), 1);
}

#[test]
fn a_pr_github_left_unanswered_fails_the_answer_without_explaining_another() {
    let github = Github::answering(|_, _| {
        Ok(json!({
            "data": { "repo0": { "pr1": null, "pr2": null } },
            "errors": [{ "type": "NOT_FOUND", "path": ["repo0", "pr2"], "message": "Could not resolve to a PullRequest" }],
        }))
    });
    let error = github.open(&[&url("api", 1), &url("api", 2)]).unwrap_err();
    assert_eq!(error.failure, ServiceFailure::Other);
    assert_eq!(
        error.to_string(),
        "PR acme/api#1: GitHub command failed: GitHub did not answer"
    );
}

#[test]
fn an_answer_without_data_or_errors_fails() {
    let github = Github::answering(|_, _| Ok(json!({})));
    let error = github.open(&[&url("api", 1)]).unwrap_err();
    assert_eq!(error.failure, ServiceFailure::Other);
    assert_eq!(
        error.to_string(),
        "PR acme/api#1: GitHub command failed: GitHub did not answer"
    );
}

#[test]
fn a_transient_failure_is_asked_again() {
    let github = Github::answering(|_, index| match index {
        0 => Err(transient()),
        1 => Ok(json!({
            "data": { "repo0": { "pr1": null } },
            "errors": [{ "path": ["repo0", "pr1"], "message": "Something went wrong while executing your query." }],
        })),
        _ => Ok(states(&[("repo0/1", "MERGED")])),
    });
    assert_eq!(github.open(&[&url("api", 1)]), Ok(Vec::new()));
    assert_eq!(github.queries().len(), 3);
}

#[test]
fn an_error_of_the_whole_query_explains_an_unanswered_pr() {
    let github = Github::answering(|_, _| {
        Ok(json!({ "errors": [{ "message": "Something went wrong while executing your query." }] }))
    });
    let error = github.open(&[&url("api", 1)]).unwrap_err();
    assert_eq!(error.failure, ServiceFailure::Transient);
    assert_eq!(github.queries().len(), 3);
}

#[test]
fn a_transient_failure_that_persists_is_reported_as_transient() {
    let github = Github::answering(|_, _| Err(transient()));
    let error = github.open(&[&url("api", 1)]).unwrap_err();
    assert_eq!(error.failure, ServiceFailure::Transient);
    assert_eq!(github.queries().len(), 3);
}

#[test]
fn a_permanent_failure_is_not_asked_again() {
    let github = Github::answering(|_, _| Err(ServiceError::from_gh_exit(Some(4), "")));
    let error = github.open(&[&url("api", 1)]).unwrap_err();
    assert_eq!(error.failure, ServiceFailure::Unauthenticated);
    assert_eq!(github.queries().len(), 1);
}

#[test]
fn more_prs_than_a_query_holds_are_asked_in_batches() {
    let urls: Vec<String> = (1..=150).map(|number| url("api", number)).collect();
    let urls: Vec<&str> = urls.iter().map(String::as_str).collect();
    let merged = Github::answering(|query, _| {
        let numbers = query
            .split("pullRequest(number: ")
            .skip(1)
            .map(|rest| rest.split(')').next().unwrap());
        let answers: Vec<String> = numbers.map(|number| format!("repo0/{number}")).collect();
        let answers: Vec<(&str, &str)> = answers
            .iter()
            .map(|alias| (alias.as_str(), "MERGED"))
            .collect();
        Ok(states(&answers))
    });
    assert_eq!(merged.open(&urls), Ok(Vec::new()));
    let queries = merged.queries();
    assert_eq!(queries.len(), 2);
    assert_eq!(queries[0].matches("pullRequest(").count(), BATCH);
    assert_eq!(queries[1].matches("pullRequest(").count(), 50);
}

#[test]
fn a_url_that_is_not_a_github_pr_fails_without_asking() {
    let github = Github::answering(|_, _| Ok(json!({})));
    let error = github
        .open(&["https://example.com/acme/api/pull/1"])
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Not a GitHub PR: https://example.com/acme/api/pull/1"
    );
    assert!(github.queries().is_empty());
}

#[test]
fn the_same_pr_is_asked_once() {
    let github = Github::answering(|_, _| Ok(states(&[("repo0/1", "MERGED")])));
    assert_eq!(
        github.open(&[&url("api", 1), &url("api", 1)]),
        Ok(Vec::new())
    );
    assert_eq!(github.queries()[0].matches("pullRequest(").count(), 1);
}
