//! Which of the automation's PRs are still open, asked to GitHub's GraphQL API in grouped
//! queries: the state of every PR first, then the files of the open ones only.

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use super::super::watchers::{GroupedQuery, PullRequestRef, WatchForge};
use super::{OpenPullRequest, OpenPullRequests};
use wtm_base::service::{ServiceError, ServiceFailure};

/// PRs per query, and files per page, GitHub answers well within its limits.
const BATCH: usize = 100;
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(10)];
const STATE: &str = "state";

#[cfg(test)]
mod tests;

/// GitHub's answer to a GraphQL query and its variables, partial data included.
type Graphql = Box<dyn Fn(&str, Value) -> Result<Value, ServiceError> + Send + Sync>;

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
    fn nodes(&self, prs: &[Created], fields: &str) -> Result<Vec<Option<Value>>, ServiceError> {
        let mut attempt = 0;
        loop {
            match self.nodes_once(prs, fields) {
                Err(error) if error.failure == ServiceFailure::Transient => {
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

    fn nodes_once(
        &self,
        prs: &[Created],
        fields: &str,
    ) -> Result<Vec<Option<Value>>, ServiceError> {
        let query = GroupedQuery::of(prs.iter().map(|created| &created.pr));
        let answer = (self.graphql)(&query.text(fields, ""), query.variables())?;
        prs.iter()
            .map(|created| query.node(&answer, &created.pr))
            .collect()
    }

    fn files(&self, created: &Created, first: &Value) -> Result<Vec<String>, ServiceError> {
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
    fn open(&self, urls: &[String]) -> Result<Vec<OpenPullRequest>, ServiceError> {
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
    fn parse(url: &str) -> Result<Self, ServiceError> {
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
