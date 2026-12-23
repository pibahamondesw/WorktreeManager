//! One GraphQL query for PRs of several repositories, and each PR's node in its answer.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use super::PullRequestRef;
use crate::commands::github::{repo_alias, GithubError};

fn pr_alias(number: u64) -> String {
    format!("pr{number}")
}

/// A `repository` per repository, a `pullRequest` per PR inside it.
pub(in crate::commands::automations) struct GroupedQuery {
    repositories: BTreeMap<(String, String), Vec<u64>>,
}

impl GroupedQuery {
    pub(in crate::commands::automations) fn of<'a>(
        prs: impl IntoIterator<Item = &'a PullRequestRef>,
    ) -> Self {
        let mut repositories: BTreeMap<(String, String), Vec<u64>> = BTreeMap::new();
        for pr in prs {
            let numbers = repositories
                .entry((pr.owner.clone(), pr.name.clone()))
                .or_default();
            if !numbers.contains(&pr.number) {
                numbers.push(pr.number);
            }
        }
        Self { repositories }
    }

    /// The query asking `fields` of each PR, and `tail` at the top level.
    pub(in crate::commands::automations) fn text(&self, fields: &str, tail: &str) -> String {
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
        selections.extend((!tail.is_empty()).then(|| tail.to_string()));
        format!(
            "query({}) {{ {} }}",
            parameters.join(", "),
            selections.join(" ")
        )
    }

    pub(in crate::commands::automations) fn variables(&self) -> Value {
        let mut variables = Map::new();
        for (index, (owner, name)) in self.repositories.keys().enumerate() {
            variables.insert(format!("owner{index}"), json!(owner));
            variables.insert(format!("name{index}"), json!(name));
        }
        Value::Object(variables)
    }

    /// The PR's node in `answer`, `None` when GitHub says it does not exist. A repository GitHub
    /// does not find or a PR it did not answer is an error.
    pub(in crate::commands::automations) fn node(
        &self,
        answer: &Value,
        pr: &PullRequestRef,
    ) -> Result<Option<Value>, GithubError> {
        let key = (pr.owner.clone(), pr.name.clone());
        let index = self.repositories.keys().take_while(|k| **k != key).count();
        let (repo, alias) = (repo_alias(index), pr_alias(pr.number));
        let node = &answer["data"][&repo][&alias];
        if node.is_object() {
            return Ok(Some(node.clone()));
        }
        let repository_answered = answer["data"][&repo].is_object();
        let path: Vec<&str> = if repository_answered {
            vec![&repo, &alias]
        } else {
            vec![&repo]
        };
        let error = graphql_errors(answer).find(|error| error["path"] == json!(path));
        if repository_answered && error.is_some_and(|error| error["type"] == "NOT_FOUND") {
            return Ok(None);
        }
        let message = error
            .or_else(|| graphql_errors(answer).find(|error| error.get("path").is_none()))
            .and_then(|error| error["message"].as_str())
            .unwrap_or("GitHub did not answer");
        Err(GithubError::from_exit(None, message).during(&format!("PR {pr}")))
    }
}

fn graphql_errors(answer: &Value) -> impl Iterator<Item = &Value> {
    answer["errors"].as_array().into_iter().flatten()
}
