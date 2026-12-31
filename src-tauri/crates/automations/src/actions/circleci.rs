//! CircleCI workflows and jobs that fail or finish fire the automations whose `event` triggers
//! match them, whatever started their pipeline: a pull request, a push to main or a schedule. Each
//! CircleCI project an enabled automation listens to is polled with the owner's personal token
//! once a minute. A poll reads the pipelines of the last hours, skipping those already seen
//! finished, with their workflows and the jobs of the workflows that need them. Each automation
//! keeps the instant up to which it has seen workflows and jobs stop as its cursor: the first poll
//! after it is enabled only records one, and pausing it drops it, so outcomes meanwhile never fire
//! it.

mod api;
#[cfg(test)]
mod tests;
pub mod token;

use std::collections::{BTreeMap, HashMap, HashSet};

use jiff::SignedDuration;

use super::events::EventRun;
use super::polling::{Enabled, Firing, Listening, PolledService};
use super::*;
use crate::definition::{CircleciEventKind, CircleciEventTrigger, TargetRepo, CIRCLECI_OWNER};
use crate::instants::{parse_rfc3339, rfc3339_millis};
pub use api::{CircleciApi, RestCircleci, TokenReader};
use api::{CircleciReader, Job, Pipeline, Workflow};
pub use token::{CircleciToken, SecretItem};
use wtm_base::service::{Service, ServiceError};

/// How far back a poll reads pipelines: workflows of older ones that are still running are lost.
const LOOKBACK_HOURS: i64 = 6;
/// A pipeline whose workflows all stopped this long ago is not read again.
const SETTLED_MINUTES: i64 = 5;
/// The cursor trails each poll by this much, so outcomes CircleCI reports late still fire;
/// those seen twice fire once, by their trigger key.
const CURSOR_LAG_MINUTES: i64 = 5;
/// Failed jobs whose log excerpt a workflow event carries.
const MAX_LOGS: usize = 3;

const TERMINAL: [&str; 9] = [
    "success",
    "failed",
    "error",
    "canceled",
    "unauthorized",
    "not_run",
    "infrastructure_fail",
    "timedout",
    "terminated-unknown",
];
const FAILED: [&str; 5] = [
    "failed",
    "error",
    "infrastructure_fail",
    "timedout",
    "terminated-unknown",
];

/// Polls CircleCI for the automations listening to it, one project at a time.
pub struct CircleciTriggers {
    reader: CircleciReader,
    /// The pipelines of each project whose workflows all stopped a while ago: nothing new comes from
    /// them.
    settled: HashMap<String, HashSet<String>>,
    /// The project slug of each target repository, by id, or why it has none.
    projects: HashMap<String, Result<String, String>>,
    /// The log excerpt of each failed job read, by project and job id.
    logs: HashMap<String, HashMap<String, Option<String>>>,
}

/// An enabled automation listening to one project, the target repository behind it if any, and
/// its cursor.
pub(super) struct Listener<'a> {
    definition: &'a AutomationDefinition,
    repo: Option<&'a TargetRepo>,
    cursor: Option<String>,
}

/// What one poll read of a project.
#[derive(Debug, Default)]
struct Activity {
    pipelines: Vec<PipelineRun>,
    /// The login of the token's owner, when a trigger asks for `me`.
    me: Option<String>,
}

#[derive(Debug)]
struct PipelineRun {
    pipeline: Pipeline,
    workflows: Vec<WorkflowRun>,
}

#[derive(Debug)]
struct WorkflowRun {
    workflow: Workflow,
    jobs: Vec<Job>,
}

/// A workflow or job that stopped, as event triggers match it.
struct Outcome<'a> {
    pipeline: &'a Pipeline,
    run: &'a WorkflowRun,
    job: Option<&'a Job>,
}

impl Outcome<'_> {
    fn status(&self) -> &str {
        self.job
            .map_or(&self.run.workflow.status, |job| &job.status)
    }

    fn stopped_at(&self) -> Option<&str> {
        match self.job {
            Some(job) => job.stopped_at.as_deref(),
            None => self.run.workflow.stopped_at.as_deref(),
        }
    }

    fn failed(&self) -> bool {
        FAILED.contains(&self.status())
    }
}

impl CircleciTriggers {
    pub fn new(api: Arc<dyn CircleciApi>) -> Self {
        Self {
            reader: CircleciReader::new(api),
            settled: HashMap::new(),
            projects: HashMap::new(),
            logs: HashMap::new(),
        }
    }

    /// The project of `repo`'s checkout, resolved once; why not is logged once.
    fn project(&mut self, repo: &TargetRepo) -> Option<String> {
        let reader = &self.reader;
        let resolved = self.projects.entry(repo.id.clone()).or_insert_with(|| {
            let resolved = match &repo.local_path {
                Some(checkout) => reader.project_slug(checkout),
                None => Err("it has no local checkout".into()),
            };
            if let Err(error) = &resolved {
                let skipped = format!("CircleCI triggers skip {}: {error}", repo.name);
                log::warn!("{skipped}");
            }
            resolved
        });
        resolved.as_ref().ok().cloned()
    }

    /// The pipelines of the last hours that have not settled and match a listener, with their
    /// workflows, and the jobs of the workflows that stopped after `since` or, when a job trigger
    /// matches the pipeline, still run.
    fn read(
        &mut self,
        slug: &str,
        watched: &[(Listener, Timestamp)],
        since: Timestamp,
        now: Timestamp,
    ) -> Result<Activity, ServiceError> {
        let triggers = || {
            watched
                .iter()
                .flat_map(|(listener, _)| &listener.definition.trigger.circleci_events)
        };
        let me = if triggers().any(|trigger| trigger.author.as_deref() == Some(CIRCLECI_OWNER)) {
            Some(self.reader.me()?)
        } else {
            None
        };
        let settled = self.settled.entry(slug.into()).or_default();
        let listed = self
            .reader
            .pipelines(slug, now - SignedDuration::from_hours(LOOKBACK_HOURS))?;
        let mut pipelines = Vec::new();
        for pipeline in listed.iter().filter(|p| !settled.contains(&p.id)) {
            let mut matching = watched
                .iter()
                .flat_map(|(listener, _)| {
                    listener
                        .definition
                        .trigger
                        .circleci_events
                        .iter()
                        .filter(|trigger| matches_pipeline(trigger, listener, slug, pipeline, &me))
                })
                .peekable();
            if matching.peek().is_none() {
                continue;
            }
            let job_triggers = matching.any(|trigger| trigger.kind.is_job());
            let mut workflows = Vec::new();
            for workflow in self.reader.workflows(&pipeline.id)? {
                let terminal = TERMINAL.contains(&workflow.status.as_str());
                let stopped_after_since = workflow
                    .stopped_at
                    .as_deref()
                    .and_then(instant)
                    .is_some_and(|stopped| stopped > since);
                let jobs = if stopped_after_since || (!terminal && job_triggers) {
                    self.reader.jobs(&workflow.id)?
                } else {
                    Vec::new()
                };
                workflows.push(WorkflowRun { workflow, jobs });
            }
            pipelines.push(PipelineRun {
                pipeline: pipeline.clone(),
                workflows,
            });
        }
        settled.retain(|id| listed.iter().any(|p| &p.id == id));
        Ok(Activity { pipelines, me })
    }

    /// Fires `listener` once for each outcome after its cursor its triggers match.
    fn fire_outcomes(
        &mut self,
        firing: &Firing,
        (listener, cursor): &(Listener, Timestamp),
        slug: &str,
        activity: &Activity,
    ) -> Vec<EventRun> {
        let definition = listener.definition;
        let mut runs = Vec::new();
        for outcome in outcomes(activity, *cursor) {
            let matching = definition
                .trigger
                .circleci_events
                .iter()
                .find(|trigger| matches(trigger, listener, slug, &outcome, &activity.me));
            if let Some(trigger) = matching {
                let payload = self.payload(trigger.kind, listener.repo, slug, &outcome);
                runs.extend(firing.fire(definition, trigger_key(&outcome), payload));
            }
        }
        runs
    }

    /// Untrusted: everything here comes from CircleCI.
    fn payload(
        &mut self,
        kind: CircleciEventKind,
        repo: Option<&TargetRepo>,
        slug: &str,
        outcome: &Outcome,
    ) -> Value {
        let pipeline = outcome.pipeline;
        let workflow = &outcome.run.workflow;
        let pipeline_url = format!("{}/{}", app_url(slug), pipeline.number);
        let workflow_url = format!("{pipeline_url}/workflows/{}", workflow.id);
        let mut payload = json!({
            "type": kind.name(),
            "project": {
                "slug": slug,
                "repo": repo.map(|repo| json!({ "id": repo.id, "name": repo.name })),
            },
            "pipeline": {
                "id": pipeline.id,
                "number": pipeline.number,
                "branch": pipeline.vcs.branch,
                "tag": pipeline.vcs.tag,
                "revision": pipeline.vcs.revision,
                "subject": pipeline.vcs.subject,
                "author": pipeline.trigger.actor,
                "trigger": pipeline.trigger.kind,
                "createdAt": pipeline.created_at,
                "url": pipeline_url,
            },
            "workflow": {
                "id": workflow.id,
                "name": workflow.name,
                "status": workflow.status,
                "createdAt": workflow.created_at,
                "stoppedAt": workflow.stopped_at,
                "url": workflow_url,
            },
        });
        match outcome.job {
            Some(job) => {
                let log = self.log(slug, job);
                payload["job"] = job_json(job, &workflow_url, log);
            }
            None => {
                let failed_jobs: Vec<Value> = outcome
                    .run
                    .jobs
                    .iter()
                    .filter(|job| FAILED.contains(&job.status.as_str()))
                    .enumerate()
                    .map(|(position, job)| {
                        let log = if position < MAX_LOGS {
                            self.log(slug, job)
                        } else {
                            None
                        };
                        job_json(job, &workflow_url, log)
                    })
                    .collect();
                payload["failedJobs"] = Value::Array(failed_jobs);
            }
        }
        payload
    }

    /// The end of a failed job's log, read once; a log that cannot be read is left out.
    fn log(&mut self, slug: &str, job: &Job) -> Option<String> {
        let number = job
            .job_number
            .filter(|_| FAILED.contains(&job.status.as_str()))?;
        let reader = &self.reader;
        self.logs
            .entry(slug.to_string())
            .or_default()
            .entry(job.id.clone())
            .or_insert_with(|| match reader.failed_log(slug, number) {
                Ok(log) => log,
                Err(error) => {
                    let unread = format!("The log of {slug} job {number} was not read: {error}");
                    log::warn!("{unread}");
                    None
                }
            })
            .clone()
    }

    /// Skips from now on the pipelines that have settled, once their outcomes fired.
    fn settle(&mut self, slug: &str, activity: &Activity, now: Timestamp) {
        let settled_before = now - SignedDuration::from_mins(SETTLED_MINUTES);
        let settled = activity
            .pipelines
            .iter()
            .filter(|run| has_settled(run, settled_before))
            .map(|run| run.pipeline.id.clone());
        self.settled.entry(slug.into()).or_default().extend(settled);
    }

    /// Logs are kept while their pipeline is still read.
    fn forget_logs(&mut self, slug: &str, activity: &Activity) {
        let jobs: HashSet<&str> = activity
            .pipelines
            .iter()
            .flat_map(|run| &run.workflows)
            .flat_map(|run| &run.jobs)
            .map(|job| job.id.as_str())
            .collect();
        if let Some(logs) = self.logs.get_mut(slug) {
            logs.retain(|id, _| jobs.contains(id.as_str()));
        }
    }
}

impl PolledService for CircleciTriggers {
    const SERVICE: Service = Service::Circleci;
    type Listener<'a> = Listener<'a>;

    /// By the projects they listen to: those their triggers name, and those of their target
    /// repositories when a trigger names none.
    fn listening<'a>(
        &mut self,
        _firing: &Firing,
        enabled: Vec<Enabled<'a>>,
    ) -> Listening<Listener<'a>> {
        let mut listening: Listening<Listener<'a>> = Listening::new();
        for (definition, state) in enabled {
            let triggers = &definition.trigger.circleci_events;
            let defaults = triggers.iter().any(|trigger| trigger.project.is_none());
            let mut projects: BTreeMap<String, Option<&'a TargetRepo>> = definition
                .target
                .repos
                .iter()
                .filter(|_| defaults)
                .filter_map(|repo| Some((self.project(repo)?, Some(repo))))
                .collect();
            for slug in triggers
                .iter()
                .filter_map(|trigger| trigger.project.as_ref())
            {
                projects.entry(slug.clone()).or_insert(None);
            }
            for (slug, repo) in projects {
                listening.entry(slug).or_default().push(Listener {
                    definition,
                    repo,
                    cursor: state.circleci_cursor.clone(),
                });
            }
        }
        listening
    }

    fn automation<'a>(listener: &'a Listener<'_>) -> &'a str {
        &listener.definition.name
    }

    fn credential(&self, _slug: &str) -> Option<String> {
        self.reader.token()
    }

    fn poll(
        &mut self,
        firing: &Firing,
        slug: &str,
        listeners: Vec<Listener>,
    ) -> Result<Vec<EventRun>, ServiceError> {
        let watched: Vec<(Listener, Timestamp)> = listeners
            .into_iter()
            .filter_map(|listener| {
                let cursor = listener.cursor.as_deref();
                let seen = firing.seen_until(listener.definition, cursor, slug, |state, now| {
                    state.circleci_cursor = Some(now);
                })?;
                Some((listener, seen))
            })
            .collect();
        let Some(since) = watched.iter().map(|(_, cursor)| *cursor).min() else {
            return Ok(Vec::new());
        };
        let activity = self.read(slug, &watched, since, firing.now)?;
        let polled = format!(
            "Polled CircleCI for {slug}: {} pipelines to read",
            activity.pipelines.len()
        );
        log::info!("{polled}");
        let mut runs = Vec::new();
        for watcher in &watched {
            runs.extend(self.fire_outcomes(firing, watcher, slug, &activity));
            advance(firing, watcher.0.definition, watcher.1);
        }
        self.settle(slug, &activity, firing.now);
        self.forget_logs(slug, &activity);
        Ok(runs)
    }
}

/// Every workflow stopped, the last one before `settled_before`, or the pipeline made none.
fn has_settled(run: &PipelineRun, settled_before: Timestamp) -> bool {
    let stopped: Option<Vec<Timestamp>> = run
        .workflows
        .iter()
        .map(|run| {
            let workflow = &run.workflow;
            let terminal = TERMINAL.contains(&workflow.status.as_str());
            match workflow.stopped_at.as_deref().and_then(instant) {
                Some(stopped) if terminal => Some(stopped),
                None if terminal => instant(&workflow.created_at),
                _ => None,
            }
        })
        .collect();
    let last = match stopped {
        Some(stopped) if stopped.is_empty() => instant(&run.pipeline.created_at),
        Some(stopped) => stopped.into_iter().max(),
        None => None,
    };
    last.is_some_and(|last| last < settled_before)
}

/// The workflows and jobs that stopped after `cursor`.
fn outcomes(activity: &Activity, cursor: Timestamp) -> Vec<Outcome<'_>> {
    let mut outcomes = Vec::new();
    for pipeline_run in &activity.pipelines {
        for run in &pipeline_run.workflows {
            let outcome = |job| Outcome {
                pipeline: &pipeline_run.pipeline,
                run,
                job,
            };
            let workflow = outcome(None);
            if stopped_after(&workflow, cursor) {
                outcomes.push(workflow);
            }
            for job in &run.jobs {
                let job = outcome(Some(job));
                if stopped_after(&job, cursor) {
                    outcomes.push(job);
                }
            }
        }
    }
    outcomes
}

fn stopped_after(outcome: &Outcome, cursor: Timestamp) -> bool {
    TERMINAL.contains(&outcome.status())
        && outcome
            .stopped_at()
            .and_then(instant)
            .is_some_and(|stopped| stopped > cursor)
}

fn matches(
    trigger: &CircleciEventTrigger,
    listener: &Listener,
    slug: &str,
    outcome: &Outcome,
    me: &Option<String>,
) -> bool {
    trigger.kind.is_job() == outcome.job.is_some()
        && (!trigger.kind.only_failures() || outcome.failed())
        && matches_pipeline(trigger, listener, slug, outcome.pipeline, me)
}

fn matches_pipeline(
    trigger: &CircleciEventTrigger,
    listener: &Listener,
    slug: &str,
    pipeline: &Pipeline,
    me: &Option<String>,
) -> bool {
    (match &trigger.project {
        Some(project) => project.eq_ignore_ascii_case(slug),
        None => listener.repo.is_some(),
    }) && trigger.branch.as_ref().map_or(true, |wanted| {
        pipeline
            .vcs
            .branch
            .as_deref()
            .is_some_and(|branch| branch_matches(wanted, branch))
    }) && trigger.author.as_ref().map_or(true, |wanted| {
        let wanted = match wanted.as_str() {
            CIRCLECI_OWNER => me.as_deref().unwrap_or_default(),
            login => login,
        };
        !wanted.is_empty() && wanted.eq_ignore_ascii_case(&pipeline.trigger.actor)
    })
}

/// `wanted` is the branch, or a prefix of it ending in `*`.
fn branch_matches(wanted: &str, branch: &str) -> bool {
    match wanted.strip_suffix('*') {
        Some(prefix) => branch.starts_with(prefix),
        None => wanted == branch,
    }
}

/// Moves the cursor to a while before this poll, never back.
fn advance(firing: &Firing, definition: &AutomationDefinition, cursor: Timestamp) {
    let trailing = firing.now - SignedDuration::from_mins(CURSOR_LAG_MINUTES);
    if trailing > cursor {
        firing.save(definition, |state| {
            state.circleci_cursor = Some(stamp(trailing));
        });
    }
}

/// `circleci:<workflow id>:<status>`, with the job id before the status for jobs. A rerun is a
/// new workflow, so it fires again.
fn trigger_key(outcome: &Outcome) -> String {
    let workflow = &outcome.run.workflow.id;
    match outcome.job {
        Some(job) => format!("circleci:{workflow}:{}:{}", job.id, job.status),
        None => format!("circleci:{workflow}:{}", outcome.run.workflow.status),
    }
}

fn job_json(job: &Job, workflow_url: &str, log: Option<String>) -> Value {
    json!({
        "id": job.id,
        "name": job.name,
        "number": job.job_number,
        "type": job.kind,
        "status": job.status,
        "startedAt": job.started_at,
        "stoppedAt": job.stopped_at,
        "url": job.job_number.map(|number| format!("{workflow_url}/jobs/{number}")),
        "log": log,
    })
}

/// The CircleCI app's address of the pipelines of `slug`.
fn app_url(slug: &str) -> String {
    let path = match slug.split_once('/') {
        Some(("gh", rest)) => format!("github/{rest}"),
        Some(("bb", rest)) => format!("bitbucket/{rest}"),
        _ => slug.to_string(),
    };
    format!("https://app.circleci.com/pipelines/{path}")
}

fn instant(text: &str) -> Option<Timestamp> {
    parse_rfc3339(text)
}

fn stamp(instant: Timestamp) -> String {
    rfc3339_millis(instant)
}
