//! A campaign run: a selection pass that queues the new items and completes, then drives each
//! item in its own task. Items outlive the run that created them; how each ends feeds the
//! automation's failure count.

use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::super::actions::intervene::start_items_due_a_slot;
use super::super::actions::queue::{has_queued, start_queued};
use super::super::actions::{self, now, Refill};
use super::super::definition::{
    AutomationDefinition, ItemSource, LinearOverrides, Target, TaskMode,
};
use super::super::operator::{pass_limits, take_granted};
use super::super::pipeline::RunLog;
use super::super::publish::{marked_issue, operation};
use super::super::scheduler::{is_active, record_failure, RunRequest};
use super::super::selector::script::ScriptSelector;
use super::super::selector::sources::SourceSelector;
use super::super::selector::{
    self, Candidate, Dispatch, Selection, SelectionPass, SelectionPolicy, Selector, SelectorInput,
    SelectorOutput,
};
use super::super::store::events::{ItemStatus, LoggedEvent, RunEvent, RunState, SkipReason};
use super::super::variables::Values;
use super::branch::checked_branch;
use super::commands::{item_variables, Item};
use super::selection_agent::{AgentSelector, SelectionAttempt};
use super::{
    bases, render, run_variables, ItemDrive, LinkedIssue, NewTask, ResolvedTask, RoutineExecutor,
    TaskFailure, WriterLog,
};
use wtm_base::service::ServiceError;

const SCRIPTS_DIR: &str = "scripts/";
/// The branch of a `per-item` task whose issue a Test run does not create.
const UNTRACKED_BRANCH: &str = "wtm/{automation}/{item.branch}";
/// Campaign items have no run deadline: their steps' timeouts and budgets bound them.
const ITEM_DEADLINE: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// A selector whose command could not be prepared fails the run as a failing selector does.
struct Unrunnable(String);

impl Selector for Unrunnable {
    fn select(&self, _: &SelectorInput) -> Result<SelectorOutput, ServiceError> {
        Err(self.0.clone().into())
    }
}

impl RoutineExecutor {
    pub(super) fn run_campaign(
        &self,
        definition: &AutomationDefinition,
        request: &RunRequest,
        payload: Option<&Value>,
    ) -> Result<(), String> {
        let items = self.selection_pass(definition, request, payload.is_some());
        let missed_release = self
            .refills_pending
            .lock()
            .unwrap()
            .remove(&request.automation);
        if missed_release {
            self.refill(&request.automation);
        }
        let items = items?;
        if definition.completion.has_limits() {
            self.pause_at_limit(&request.automation);
        }
        thread::scope(|scope| {
            for candidate in items {
                scope.spawn(move || {
                    let item = Item {
                        id: candidate.id,
                        version: candidate.version,
                        title: candidate.title,
                        data: candidate.data,
                    };
                    self.run_item(definition, request, payload, &item, None);
                });
            }
        });
        Ok(())
    }

    /// Selects the run's new items and completes it; none when it may not take any. While an agent
    /// it needs is out of service the pass waits for the refill that follows, unless it brings an
    /// event no later pass would see.
    fn selection_pass(
        &self,
        definition: &AutomationDefinition,
        request: &RunRequest,
        brings_event: bool,
    ) -> Result<Vec<Candidate>, String> {
        let name = &request.automation;
        let run = self.store.run(name, &request.run_id)?;
        if !is_active(run.status) {
            return Ok(Vec::new());
        }
        let settings = definition.selector.as_ref().ok_or("not a campaign")?;
        let limits = pass_limits(definition, &self.store.state(name)?, request.test);
        let recorded = recorded_selection(&run);
        let capped = limits.exhausted().then_some(SkipReason::Capped);
        let agent_out = || {
            let waits = !request.test && !brings_event;
            let outage = waits.then(|| self.outage_of(definition)).flatten();
            outage.map(|outage| outage.skip_reason())
        };
        let skip = capped.or_else(agent_out).filter(|_| recorded.is_none());
        if let Some(reason) = skip {
            let skipped = RunEvent::Skipped {
                reason,
                missed: None,
                queued: false,
            };
            self.store.writer(name)?.append(&request.run_id, &skipped)?;
            (self.runs_changed)(name);
            return Ok(Vec::new());
        }
        let policy = SelectionPolicy {
            active_pool: limits.max_active,
            open_prs: limits.max_open_prs,
            max_new_items: limits.max_new_items,
            exclusive_on: settings.exclusive_on.clone(),
            complete_when_empty: definition.completion.selector_empty,
        };
        let pass = SelectionPass {
            store: &self.store,
            automation: name,
            run_id: &request.run_id,
            policy: &policy,
        };
        let source = self.queue(&QueueRead {
            definition,
            source: &settings.source,
            request,
            variables: &run.variables,
            timeout: Duration::from_secs(settings.timeout_secs),
            recorded_as: SelectionAttempt::CAMPAIGN_PASS,
        });
        let selection = match recorded {
            Some(dispatch) => Selection::Dispatch(dispatch),
            None => {
                let selection =
                    selector::select(&pass, source.as_ref(), self.pull_requests.as_ref());
                (self.runs_changed)(name);
                selection?
            }
        };
        let Selection::Dispatch(dispatch) = selection else {
            return Ok(Vec::new());
        };
        if self.halted() {
            return Ok(Vec::new());
        }
        let items = dispatch.items.clone();
        selector::complete(&pass, dispatch)?;
        if limits.granted.is_some() {
            take_granted(&self.store, name, items.len() as u64)?;
        }
        (self.runs_changed)(name);
        Ok(items)
    }

    /// Reads the items of a campaign's selector or of a `select` step.
    pub(super) fn queue<'a>(&'a self, read: &QueueRead<'a>) -> Box<dyn Selector + 'a> {
        match read.source {
            ItemSource::Script { run } => match script_selector(read, run) {
                Ok(script) => Box::new(script),
                Err(error) => Box::new(Unrunnable(error)),
            },
            ItemSource::Agent(source) => Box::new(AgentSelector {
                executor: self,
                source,
                request: read.request,
                recorded_as: read.recorded_as,
                timeout: read.timeout,
            }),
            source => Box::new(SourceSelector {
                source,
                sources: &self.item_sources,
                target: &read.definition.target,
            }),
        }
    }

    /// Drives the retried and handed-back items awaiting the slot an item freed, then starts a selection pass for
    /// the slots still free. A pass still in flight may have missed it, so the automation waits
    /// for that pass to end, or for the next tick.
    pub(super) fn refill(&self, automation: &str) {
        if self.halted() {
            return;
        }
        let Some(definition) = self.definitions.current(automation) else {
            return;
        };
        let refilled = start_items_due_a_slot(&self.store, self, &definition, now())
            .and_then(|()| start_queued(&self.store, self, &definition, now()))
            .and_then(|()| {
                let held = definition.refills_from_queue() && self.outage_of(&definition).is_some();
                if held {
                    return Ok(Refill::Idle);
                }
                actions::refill(&self.store, self, &definition, now())
            });
        match refilled {
            Ok(Refill::Busy) => {
                self.refills_pending
                    .lock()
                    .unwrap()
                    .insert(automation.to_string());
            }
            Ok(_) => {}
            Err(error) => log::warn!("Automation {automation} did not refill: {error}"),
        }
    }

    /// Starts the queued events that fit in the free slots, unless the app quits.
    pub(super) fn start_queued(&self, automation: &str) {
        if self.halted() || !has_queued(&self.store, automation).unwrap_or_default() {
            return;
        }
        let started = self
            .definitions
            .current(automation)
            .map(|definition| start_queued(&self.store, self, &definition, now()));
        if let Some(Err(error)) = started {
            log::warn!("Automation {automation} did not start its queued events: {error}");
        }
    }

    /// Starts the run a routine's ended run frees a slot for, when it opts in. Failing to start it
    /// leaves the ended run as it is.
    pub(super) fn refill_routine(&self, ended: &RunRequest) {
        let automation = &ended.automation;
        let refilled = self.definitions.current(automation).map(|definition| {
            let run = self.store.run(automation, &ended.run_id)?;
            actions::refill_routine(&self.store, self, &definition, &run, now())
        });
        if let Some(Err(error)) = refilled {
            log::warn!("Automation {automation} did not refill a freed slot: {error}");
        }
    }

    /// Retries the refills a pass in flight held back.
    pub(super) fn refill_pending(&self) {
        let pending = std::mem::take(&mut *self.refills_pending.lock().unwrap());
        for automation in pending {
            self.refill(&automation);
        }
    }

    /// Starts the run that takes the next item once `request`'s run took one, which happens when it
    /// ends or its item waits. A run that took none starts another only for a slot freed while it
    /// was choosing.
    pub(super) fn refill_after(&self, request: &RunRequest) -> Result<(), String> {
        if request.test {
            return Ok(());
        }
        let automation = &request.automation;
        let run = self.store.run(automation, &request.run_id)?;
        let took_an_item = run.items.iter().any(|item| item.defined.is_some());
        let missed_release = self.refills_pending.lock().unwrap().remove(automation);
        if took_an_item || missed_release {
            self.refill(automation);
        }
        Ok(())
    }

    /// Drives one item in its task. A resumed item brings the run's log and the task it had.
    pub(super) fn run_item(
        &self,
        definition: &AutomationDefinition,
        request: &RunRequest,
        payload: Option<&Value>,
        item: &Item,
        resumed: Option<(&[LoggedEvent], Option<&str>)>,
    ) {
        let (history, task_id) = resumed.unwrap_or_default();
        let status = self
            .item_task(definition, request, item, (history, task_id))
            .and_then(|(task, missing_task)| {
                let drive = ItemDrive {
                    definition,
                    request,
                    payload,
                    task: task.as_ref(),
                    missing_task,
                    item,
                    history,
                    deadline: Instant::now() + ITEM_DEADLINE,
                };
                Ok(self.drive_item(&drive)?.0)
            });
        let holds_slot = matches!(status, Ok(ItemStatus::Queued | ItemStatus::Active));
        let result = status.and_then(|status| self.count_item(request, status));
        if let Err(error) = result {
            log::warn!(
                "Automation item {}/{}/{} stopped: {error}",
                request.automation,
                request.run_id,
                item.id
            );
        }
        (self.runs_changed)(&request.automation);
        if !holds_slot && !request.test {
            self.refill(&request.automation);
        }
    }

    /// Resolves the item's task, or reattaches to the one it had, and records it; an item without
    /// one fails, unless the task was deleted once its PR integrated or while it waits on the PR:
    /// it goes on without it.
    /// Items of a target without tasks get none until a `wtm.task_create` gives them one.
    fn item_task<'a>(
        &self,
        definition: &AutomationDefinition,
        request: &RunRequest,
        item: &Item,
        (history, task_id): (&[LoggedEvent], Option<&'a str>),
    ) -> Result<(Option<ResolvedTask>, Option<&'a str>), String> {
        if definition.target.task == TaskMode::None && task_id.is_none() {
            return Ok((None, None));
        }
        let mut log = WriterLog::of(&self.store, request);
        let resolved = match task_id {
            Some(task_id) => match self.reattach(definition, history, &item.id, task_id) {
                Ok(Some(task)) => Ok((task, false)),
                Ok(None) => return Ok((None, Some(task_id))),
                Err(failure) => Err(failure),
            },
            None => self.resolve_item_task(definition, request, item),
        };
        match resolved {
            Ok((task, created)) => {
                log.append(RunEvent::TaskResolved {
                    task_id: task.id.clone(),
                    created,
                    item: Some(item.id.clone()),
                })?;
                Ok((Some(task), None))
            }
            Err(failure) => {
                let cause = format!("task_create_failed: {}", failure.message);
                log.append(RunEvent::TaskFailed {
                    message: failure.message,
                    worktrees: failure.worktrees,
                    item: Some(item.id.clone()),
                })?;
                log.append(RunEvent::ItemStatus {
                    item: item.id.clone(),
                    status: ItemStatus::Failed,
                    phase: None,
                    stage: None,
                    cause: Some(cause.clone()),
                    counter: None,
                })?;
                if !failure.temporary {
                    self.count_item(request, ItemStatus::Failed)?;
                }
                Err(cause)
            }
        }
    }

    /// A `per-item` task is the workspace's task on the item's branch, created when missing and
    /// linked to the item's tracker issue unless it has another.
    fn resolve_item_task(
        &self,
        definition: &AutomationDefinition,
        request: &RunRequest,
        item: &Item,
    ) -> Result<(ResolvedTask, bool), TaskFailure> {
        let target = &definition.target;
        if target.task == TaskMode::Existing {
            return Ok((self.existing_task(definition, request)?, false));
        }
        let run = self.store.run(&request.automation, &request.run_id);
        let run = run.map_err(TaskFailure::new)?;
        let mut variables = run_variables(definition, request, &run.variables);
        variables.extend(item_variables(item));
        let (branch, issue) = match target.branch.as_deref() {
            Some(template) => (
                render(template, &variables).map_err(TaskFailure::new)?,
                None,
            ),
            None => self.tracker_branch(definition, request, &variables)?,
        };
        let branch = checked_branch(branch)?;
        if let Some(task) = self.tasks.find(&target.workspace_id, &branch)? {
            return match issue.filter(|_| task.linear_issue_id.is_none()) {
                Some(issue) => Ok((self.tasks.link_issue(&task.id, &issue.identifier)?, false)),
                None => Ok((task, false)),
            };
        }
        let task = self.tasks.create(&NewTask {
            workspace_id: target.workspace_id.clone(),
            branch,
            repo_ids: target.repos.iter().map(|repo| repo.id.clone()).collect(),
            bases: bases(target),
            automation: definition.name.clone(),
            linear_issue: issue,
        })?;
        Ok((task, true))
    }

    /// The branch of the item's tracker issue and the issue, which the marker makes the same on
    /// every try. A Test run stages Linear writes, so its item works on the default branch
    /// instead, without an issue.
    fn tracker_branch(
        &self,
        definition: &AutomationDefinition,
        request: &RunRequest,
        variables: &[(String, String)],
    ) -> Result<(String, Option<LinkedIssue>), TaskFailure> {
        let render = |template: &str| render(template, variables);
        let Some(tracker) = definition.tracker.as_ref().filter(|_| !request.test) else {
            return Ok((render(UNTRACKED_BRANCH).map_err(TaskFailure::new)?, None));
        };
        let issue = marked_issue(
            &definition.target.workspace_id,
            &tracker.linear,
            &LinearOverrides::default(),
            &render,
        )
        .map_err(ServiceError::from)
        .and_then(|params| operation(self.bridge.call("linear.issue-upsert", params)))
        .map_err(|error| TaskFailure {
            temporary: error.is_temporary(),
            ..TaskFailure::new(format!("tracker issue: {error}"))
        })?;
        let branch = issue["branchName"]
            .as_str()
            .filter(|branch| !branch.is_empty())
            .map(String::from)
            .ok_or_else(|| TaskFailure::new("tracker issue: Linear answered without a branch"))?;
        let linked = serde_json::from_value(issue)
            .map_err(|error| TaskFailure::new(format!("tracker issue: {error}")))?;
        Ok((branch, Some(linked)))
    }

    /// A completed item resets the failure count and a failed one counts, as runs do, until the
    /// automation becomes a routine, whose count follows its own runs.
    fn count_item(&self, request: &RunRequest, status: ItemStatus) -> Result<(), String> {
        let current = self.definitions.current(&request.automation);
        let routine = current.is_some_and(|definition| definition.selector.is_none());
        if routine || request.test || !matches!(status, ItemStatus::Completed | ItemStatus::Failed)
        {
            return Ok(());
        }
        let writer = self.store.writer(&request.automation)?;
        let mut state = self.store.state(&request.automation)?;
        if status == ItemStatus::Completed {
            state.consecutive_failures = 0;
        } else {
            record_failure(&mut state);
        }
        writer.save_state(&state)
    }
}

/// The items a pass the app quit before it completed already queued, which a restarted run
/// starts instead of selecting again; the selector's cursor of that pass is not kept.
fn recorded_selection(run: &RunState) -> Option<Dispatch> {
    let items = run.items.iter().map(|item| Candidate {
        id: item.id.clone(),
        version: item.version.clone(),
        title: item.title.clone(),
        data: item.data.clone(),
    });
    Some(Dispatch {
        items: items.collect(),
        cursor: None,
    })
    .filter(|dispatch| !dispatch.items.is_empty())
}

/// One read of a queue and the run it is for.
pub(super) struct QueueRead<'a> {
    pub definition: &'a AutomationDefinition,
    pub source: &'a ItemSource,
    pub request: &'a RunRequest,
    /// The variables the run was claimed with.
    pub variables: &'a Values,
    pub timeout: Duration,
    pub recorded_as: SelectionAttempt<'a>,
}

/// `selector.run` with the run's values, in the automation folder, with each repository's main
/// checkout as `WTM_BASE_<REPO>`.
fn script_selector(read: &QueueRead, run: &[String]) -> Result<ScriptSelector, String> {
    let definition = read.definition;
    let variables = run_variables(definition, read.request, read.variables);
    let mut argv = run
        .iter()
        .map(|template| render(template, &variables))
        .collect::<Result<Vec<_>, _>>()?;
    if argv[0].starts_with(SCRIPTS_DIR) {
        argv[0] = definition
            .folder
            .join(&argv[0])
            .to_string_lossy()
            .into_owned();
    }
    Ok(ScriptSelector {
        argv,
        cwd: definition.folder.clone(),
        env: selector_env(&definition.target, read.request),
        timeout: read.timeout,
    })
}

fn selector_env(target: &Target, request: &RunRequest) -> Vec<(String, String)> {
    let mut env = vec![
        ("WTM_AUTOMATION".to_string(), request.automation.clone()),
        ("WTM_RUN_ID".to_string(), request.run_id.clone()),
    ];
    env.extend(target.repos.iter().filter_map(|repo| {
        let path = repo.local_path.clone()?;
        Some((format!("WTM_BASE_{}", env_name(&repo.name)), path))
    }));
    env
}

/// `my-api` → `MY_API`.
fn env_name(repo: &str) -> String {
    repo.chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() => c.to_ascii_uppercase(),
            _ => '_',
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn repository_names_become_env_names() {
        assert_eq!(super::env_name("my-api.v2"), "MY_API_V2");
    }
}
