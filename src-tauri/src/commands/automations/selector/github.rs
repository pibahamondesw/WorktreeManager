//! Which of the automation's PRs are still open, asked to GitHub's GraphQL API in grouped
//! queries: the state of every PR first, then the files of the open ones only.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::super::watchers::{PullRequestRef, WatchForge};
use super::{OpenPullRequest, OpenPullRequests};
use crate::commands::github::{repo_alias, GithubError, GithubFailure};

/// PRs per query, and files per page, GitHub answers well within its limits.
const BATCH: usize = 100;
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(10)];
const STATE: &str = "state";

#[cfg(test)]
mod tests;

/// GitHub's answer to a GraphQL query and its variables, partial data included.
type Graphql = Box<dyn Fn(&str, Value) -> Result<Value, GithubError> + Send + Sync>;

pub struct GithubPullRequests {
    graphql: Graphql,
    retry_delays: Vec<Duration>,
}

impl GithubPullRequests {
    pub fn new(forge: Arc<dyn WatchForge>) -> Self {
        let graphql = move |query: &str, variables| forge.graphql(query, variables);
        Self::retrying(Box::new(graphql), RETRY_DELAYS.to_vec())
    }

    /// Asks again after each of `retry_delays` while GitHub fails transiently.
    fn retrying(graphql: Graphql, retry_delays: Vec<Duration>) -> Self {
        Self {
            graphql,
            retry_delays,
        }
    }

    /// Each PR's node with `fields`, in order; `None` for a PR GitHub no longer has.
    fn nodes(&self, prs: &[Created], fields: &str) -> Result<Vec<Option<Value>>, GithubError> {
        let mut attempt = 0;
        loop {
            match self.nodes_once(prs, fields) {
                Err(error) if error.failure == GithubFailure::Transient => {
                    let Some(delay) = self.retry_delays.get(attempt) else {
                        return Err(error);
                    };
                    let retried = format!("Asking GitHub for open PRs again: {error}");
                    log::warn!("{retried}");
                    thread::sleep(*delay);
                    attempt += 1;
                }
                nodes => return nodes,
            }
        }
    }

    fn nodes_once(&self, prs: &[Created], fields: &str) -> Result<Vec<Option<Value>>, GithubError> {
        let query = GroupedQuery::of(prs);
        let answer = (self.graphql)(&query.text(fields), query.variables())?;
        prs.iter()
            .map(|created| node(&answer, &query.aliases(&created.pr), &created.pr))
            .collect()
    }

    fn files(&self, created: &Created, first: &Value) -> Result<Vec<String>, GithubError> {
        let mut page = first.clone();
        let mut files = Vec::new();
        loop {
            let paths = page["nodes"].as_array().into_iter().flatten();
            files.extend(paths.filter_map(|file| file["path"].as_str().map(String::from)));
            let next = &page["pageInfo"];
            let Some(cursor) = next["endCursor"]
                .as_str()
                .filter(|_| next["hasNextPage"] == true)
            else {
                return Ok(files);
            };
            let fields = files_fields(Some(cursor));
            match self
                .nodes(std::slice::from_ref(created), &fields)?
                .pop()
                .flatten()
            {
                Some(node) => page = node["files"].clone(),
                None => return Ok(files),
            }
        }
    }
}

impl OpenPullRequests for GithubPullRequests {
    fn open(&self, urls: &[String]) -> Result<Vec<OpenPullRequest>, GithubError> {
        let created = urls
            .iter()
            .map(|url| Created::parse(url))
            .collect::<Result<Vec<_>, _>>()?;
        let mut open = Vec::new();
        for batch in created.chunks(BATCH) {
            let states = self.nodes(batch, STATE)?;
            let still_open = batch.iter().zip(states).filter(|(_, node)| {
                node.as_ref()
                    .is_some_and(|node| node[STATE].as_str() == Some("OPEN"))
            });
            open.extend(still_open.map(|(created, _)| created.clone()));
        }
        let mut found = Vec::new();
        for batch in open.chunks(BATCH) {
            let nodes = self.nodes(batch, &files_fields(None))?;
            for (created, node) in batch.iter().zip(nodes) {
                let Some(node) = node else { continue };
                found.push(OpenPullRequest {
                    url: created.url.clone(),
                    files: self.files(created, &node["files"])?,
                });
            }
        }
        Ok(found)
    }
}

#[derive(Clone)]
struct Created {
    url: String,
    pr: PullRequestRef,
}

impl Created {
    fn parse(url: &str) -> Result<Self, GithubError> {
        let pr = PullRequestRef::parse(url).ok_or_else(|| format!("Not a GitHub PR: {url}"))?;
        Ok(Self {
            url: url.to_string(),
            pr,
        })
    }
}

fn files_fields(after: Option<&str>) -> String {
    let after = after.map_or(String::new(), |cursor| {
        format!(", after: {}", json!(cursor))
    });
    format!(
        "files(first: {BATCH}{after}) {{ nodes {{ path }} pageInfo {{ hasNextPage endCursor }} }}"
    )
}

fn pr_alias(number: u64) -> String {
    format!("pr{number}")
}

/// One query for PRs of several repositories: a `repository` per repository, a `pullRequest` per
/// PR inside it.
struct GroupedQuery {
    repositories: BTreeMap<(String, String), Vec<u64>>,
}

impl GroupedQuery {
    fn of(prs: &[Created]) -> Self {
        let mut repositories: BTreeMap<(String, String), Vec<u64>> = BTreeMap::new();
        for Created { pr, .. } in prs {
            let numbers = repositories
                .entry((pr.owner.clone(), pr.name.clone()))
                .or_default();
            if !numbers.contains(&pr.number) {
                numbers.push(pr.number);
            }
        }
        Self { repositories }
    }

    fn text(&self, fields: &str) -> String {
        let mut parameters = Vec::new();
        let mut selections = Vec::new();
        for (index, numbers) in self.repositories.values().enumerate() {
            let pull_requests: Vec<String> = numbers
                .iter()
                .map(|number| {
                    let alias = pr_alias(*number);
                    format!("{alias}: pullRequest(number: {number}) {{ {fields} }}")
                })
                .collect();
            parameters.push(format!("$owner{index}: String!, $name{index}: String!"));
            selections.push(format!(
                "{}: repository(owner: $owner{index}, name: $name{index}) {{ {} }}",
                repo_alias(index),
                pull_requests.join(" ")
            ));
        }
        format!(
            "query({}) {{ {} }}",
            parameters.join(", "),
            selections.join(" ")
        )
    }

    fn variables(&self) -> Value {
        let mut variables = Map::new();
        for (index, (owner, name)) in self.repositories.keys().enumerate() {
            variables.insert(format!("owner{index}"), json!(owner));
            variables.insert(format!("name{index}"), json!(name));
        }
        Value::Object(variables)
    }

    /// The repository and PR aliases `pr` is answered under.
    fn aliases(&self, pr: &PullRequestRef) -> [String; 2] {
        let key = (pr.owner.clone(), pr.name.clone());
        let index = self.repositories.keys().take_while(|k| **k != key).count();
        [repo_alias(index), pr_alias(pr.number)]
    }
}

/// The PR's node in `answer`, `None` when GitHub says it does not exist. A repository GitHub
/// does not find or a PR it did not answer is an error: its PRs could be open.
fn node(
    answer: &Value,
    [repo, alias]: &[String; 2],
    pr: &PullRequestRef,
) -> Result<Option<Value>, GithubError> {
    let node = &answer["data"][repo][alias];
    if node.is_object() {
        return Ok(Some(node.clone()));
    }
    let repository_answered = answer["data"][repo].is_object();
    let path: Vec<&str> = if repository_answered {
        vec![repo, alias]
    } else {
        vec![repo]
    };
    let error = graphql_errors(answer).find(|error| error["path"] == json!(path));
    if repository_answered && error.is_some_and(|error| error["type"] == "NOT_FOUND") {
        return Ok(None);
    }
    let message = error
        .or_else(|| graphql_errors(answer).find(|error| error.get("path").is_none()))
        .and_then(|error| error["message"].as_str())
        .unwrap_or("GitHub did not answer");
    let name = format!("{}/{}#{}", pr.owner, pr.name, pr.number);
    Err(GithubError::from_exit(None, message).during(&format!("PR {name}")))
}

fn graphql_errors(answer: &Value) -> impl Iterator<Item = &Value> {
    answer["errors"].as_array().into_iter().flatten()
}
