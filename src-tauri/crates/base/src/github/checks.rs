use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// What a check says about the commit it ran on, the most pressing first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckState {
    Failing,
    Running,
    Passing,
    Skipped,
}

impl CheckState {
    /// Of a GraphQL `CheckRun`, which has a conclusion only once completed.
    pub fn of_check_run(status: &str, conclusion: Option<&str>) -> Self {
        if status == "COMPLETED" {
            Self::of(conclusion.unwrap_or(status))
        } else {
            Self::Running
        }
    }

    /// Of a GraphQL `CheckConclusionState`, `CheckRunState` or `StatusState`. A `STALE` check, which
    /// GitHub gave up waiting for, vouches for nothing and will not finish, so it is failing.
    pub fn of(state: &str) -> Self {
        match state {
            "SUCCESS" => Self::Passing,
            "NEUTRAL" | "SKIPPED" => Self::Skipped,
            "EXPECTED" | "IN_PROGRESS" | "PENDING" | "QUEUED" | "REQUESTED" | "WAITING" => {
                Self::Running
            }
            _ => Self::Failing,
        }
    }
}

/// The GraphQL selection a [`CheckContext`] is read from.
pub const CHECK_CONTEXT_FIELDS: &str = "__typename
    ... on CheckRun { databaseId name status conclusion startedAt detailsUrl
        checkSuite { app { databaseId } workflowRun { databaseId event workflow { databaseId } } } }
    ... on StatusContext { context state targetUrl }";

/// A check GitHub reports on a commit.
#[derive(Debug, Deserialize)]
#[serde(tag = "__typename")]
pub enum CheckContext {
    #[serde(rename_all = "camelCase")]
    CheckRun {
        database_id: Option<u64>,
        name: String,
        status: String,
        conclusion: Option<String>,
        started_at: Option<String>,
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
#[serde(rename_all = "camelCase")]
pub struct CheckSuite {
    app: Option<Entity>,
    workflow_run: Option<WorkflowRun>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowRun {
    database_id: Option<u64>,
    event: String,
    workflow: Entity,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entity {
    database_id: Option<u64>,
}

#[derive(Debug)]
pub struct Check<'a> {
    pub name: &'a str,
    pub state: CheckState,
    pub conclusion: &'a str,
    pub url: Option<&'a str>,
    pub app_id: Option<u64>,
    source: Source<'a>,
    execution: Execution<'a>,
}

/// What reports a check: two of the same name are the same check only if they share it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Source<'a> {
    Status,
    App(Option<u64>),
    Workflow { id: Option<u64>, event: &'a str },
}

/// Ordered from the oldest to the newest: one that has not started yet is the newest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Execution<'a> {
    not_started: bool,
    started_at: Option<&'a str>,
    check_id: Option<u64>,
    /// The workflow run, whose jobs may share a name, or else the check itself.
    run_id: Option<u64>,
}

impl CheckContext {
    pub fn check(&self) -> Check<'_> {
        match self {
            Self::CheckRun {
                database_id,
                name,
                status,
                conclusion,
                started_at,
                details_url,
                check_suite,
            } => {
                let suite = check_suite.as_ref();
                let app_id = suite
                    .and_then(|suite| suite.app.as_ref())
                    .and_then(|app| app.database_id);
                let run = suite.and_then(|suite| suite.workflow_run.as_ref());
                Check {
                    name,
                    state: CheckState::of_check_run(status, conclusion.as_deref()),
                    conclusion: conclusion.as_deref().unwrap_or(status),
                    url: details_url.as_deref(),
                    app_id,
                    source: run.map_or(Source::App(app_id), |run| Source::Workflow {
                        id: run.workflow.database_id,
                        event: &run.event,
                    }),
                    execution: Execution {
                        not_started: started_at.is_none(),
                        started_at: started_at.as_deref(),
                        check_id: *database_id,
                        run_id: run.map_or(*database_id, |run| run.database_id),
                    },
                }
            }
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
                source: Source::Status,
                execution: Execution::default(),
            },
        }
    }
}

/// The checks of `contexts` that no newer execution replaced, in the same order. GitHub keeps
/// reporting the old ones when a workflow runs again on the commit, and does not list them by age.
pub fn current_checks(contexts: &[CheckContext]) -> Vec<Check<'_>> {
    let checks: Vec<Check> = contexts.iter().map(CheckContext::check).collect();
    let mut newest: HashMap<(&str, Source), Execution> = HashMap::new();
    for check in &checks {
        let execution = newest.entry((check.name, check.source)).or_default();
        *execution = check.execution.max(*execution);
    }
    checks
        .into_iter()
        .filter(|check| newest[&(check.name, check.source)].run_id == check.execution.run_id)
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    const FIRST: &str = "2026-11-05T12:00:00Z";
    const SECOND: &str = "2026-11-05T12:05:00Z";

    fn app_check(id: u64, started_at: Option<&str>, app: u64) -> Value {
        json!({ "__typename": "CheckRun", "databaseId": id, "name": "tests", "status": "COMPLETED",
            "conclusion": "SUCCESS", "startedAt": started_at, "detailsUrl": null,
            "checkSuite": { "app": { "databaseId": app }, "workflowRun": null } })
    }

    /// Check `id` of `run`, the execution of a workflow for an event.
    fn job(id: u64, started_at: Option<&str>, run: u64, workflow: u64, event: &str) -> Value {
        let mut job = app_check(id, started_at, 1);
        job["checkSuite"]["workflowRun"] =
            json!({ "databaseId": run, "event": event, "workflow": { "databaseId": workflow } });
        job
    }

    fn current_ids(contexts: Value) -> Vec<Option<u64>> {
        let contexts: Vec<CheckContext> = serde_json::from_value(contexts).unwrap();
        current_checks(&contexts)
            .iter()
            .map(|check| check.execution.check_id)
            .collect()
    }

    #[test]
    fn a_workflow_that_ran_again_counts_once_whatever_the_order() {
        let old = job(1, Some(FIRST), 10, 100, "pull_request");
        let new = job(2, Some(SECOND), 11, 100, "pull_request");
        assert_eq!(current_ids(json!([old, new])), [Some(2)]);
        assert_eq!(current_ids(json!([new, old])), [Some(2)]);
    }

    #[test]
    fn an_older_run_retried_after_a_newer_one_is_the_newest() {
        let retried = job(3, Some(SECOND), 10, 100, "pull_request");
        let other = job(2, Some(FIRST), 11, 100, "pull_request");
        assert_eq!(current_ids(json!([retried, other])), [Some(3)]);
    }

    #[test]
    fn an_execution_that_has_not_started_is_the_newest() {
        let queued = job(2, None, 11, 100, "pull_request");
        let finished = job(1, Some(SECOND), 10, 100, "pull_request");
        assert_eq!(current_ids(json!([queued, finished])), [Some(2)]);
    }

    #[test]
    fn executions_started_at_once_are_told_apart_by_their_id() {
        let old = job(1, Some(FIRST), 10, 100, "pull_request");
        let new = job(2, Some(FIRST), 11, 100, "pull_request");
        assert_eq!(current_ids(json!([new, old])), [Some(2)]);
    }

    #[test]
    fn checks_of_other_workflows_events_or_apps_all_count() {
        let contexts = json!([
            job(1, Some(FIRST), 10, 100, "pull_request"),
            job(2, Some(SECOND), 11, 200, "pull_request"),
            job(3, Some(SECOND), 12, 100, "push"),
            app_check(4, Some(SECOND), 1),
            app_check(5, Some(SECOND), 2),
        ]);
        assert_eq!(current_ids(contexts), [1, 2, 3, 4, 5].map(Some));
    }

    #[test]
    fn jobs_of_one_run_that_share_a_name_all_count() {
        let contexts = json!([
            job(1, Some(FIRST), 10, 100, "pull_request"),
            job(2, Some(SECOND), 11, 100, "pull_request"),
            job(3, Some(FIRST), 11, 100, "pull_request"),
        ]);
        assert_eq!(current_ids(contexts), [Some(2), Some(3)]);
    }

    #[test]
    fn a_check_an_app_reports_again_counts_once() {
        let contexts = json!([app_check(2, Some(SECOND), 1), app_check(1, Some(FIRST), 1),]);
        assert_eq!(current_ids(contexts), [Some(2)]);
    }

    #[test]
    fn a_status_and_a_check_run_of_the_same_name_both_count() {
        let status = json!({ "__typename": "StatusContext", "context": "tests", "state": "FAILURE",
            "targetUrl": null });
        let contexts = json!([status, app_check(1, Some(FIRST), 1)]);
        assert_eq!(current_ids(contexts), [None, Some(1)]);
    }

    #[test]
    fn only_a_completed_check_run_has_an_outcome() {
        for (status, conclusion, state) in [
            ("IN_PROGRESS", None, CheckState::Running),
            ("QUEUED", Some("SUCCESS"), CheckState::Running),
            ("COMPLETED", Some("SUCCESS"), CheckState::Passing),
            ("COMPLETED", Some("NEUTRAL"), CheckState::Skipped),
            ("COMPLETED", Some("STALE"), CheckState::Failing),
            ("COMPLETED", None, CheckState::Failing),
        ] {
            let read = CheckState::of_check_run(status, conclusion);
            assert_eq!(read, state, "{status} {conclusion:?}");
        }
    }

    #[test]
    fn status_contexts_run_until_they_succeed_or_fail() {
        assert_eq!(CheckState::of("EXPECTED"), CheckState::Running);
        assert_eq!(CheckState::of("PENDING"), CheckState::Running);
        assert_eq!(CheckState::of("SUCCESS"), CheckState::Passing);
        assert_eq!(CheckState::of("ERROR"), CheckState::Failing);
    }
}
