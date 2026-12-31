//! Runs a routine or a campaign. A routine run resolves its task and drives its implicit item
//! through the steps; a campaign run selects items and drives each in its own task. Every agent
//! step is a turn of a headless session in the item's task and every command step a process in
//! one of its worktrees; each move is recorded in the run log, and how runs and campaign items end
//! feeds the automation's failure count.

mod app;
mod branch;
mod calls;
mod campaign;
mod commands;
mod defined;
mod leases;
mod live_turns;
mod missing_task;
mod outages;
mod prompt;
mod result;
mod resume;
mod select;
mod selection_agent;
mod spending;
mod takeover;
#[cfg(test)]
pub(super) mod tests;
mod waits;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::command::{CommandContext, CommandExecutor};
use super::definition::{
    AgentSettings, AgentStep, Authorization, AutomationDefinition, Capacity, Effect, ItemSource,
    Step, StepKind, StepTask, Target, TaskMode,
};
use super::instants::rfc3339;
use super::limits;
use super::outages::{ServiceOut, Unread, MAX_CAUSE_CHARS};
use super::outputs::attempt_result;
use super::pipeline::{
    drive, Execution, ItemMachine, Pipeline, RunLog, StepExecutor, StepReport, StepRequest,
};
use super::publish::{
    done_effects, effect_counts, opened_chats, published_values, pushed_commits, upserted_marker,
    went_through, Forge, PublishScope, Publisher,
};
use super::scheduler::{is_active, record_failure, Executor, RunRequest};
use super::selector::github::GithubPullRequests;
use super::selector::sources::ItemSources;
use super::selector::OpenPullRequests;
use super::store::events::{
    FailureReason, ItemStatus, LoggedEvent, PermissionResolution, ProcessEnd, RequestKind,
    RunEvent, RunOutcome, RunState, StepOutcome, ROUTINE_ITEM,
};
use super::store::RunStore;
use super::variables::Values;
use super::wait::Watchers;
use super::watchers::{self, CliWatchForge};
pub(super) use app::{resolved as resolved_task, task_of};
use commands::{Item, TaskCommands};
pub use leases::LeasePools;
use leases::{item_pools_before, NoLeasePools, Quotas, StepLeases};
pub use live_turns::LiveTurns;
pub use outages::TokenChecks;
use prompt::{Briefing, PriorStep, PromptInput};
use spending::SpendingCheck;
pub use spending::{Spending, SpendingScope, COST_BUDGET};
use takeover::Takeovers;
pub use takeover::HUMAN_TAKEOVER;
pub(super) use waits::is_waiting_routine;
use wtm_base::agent_session::{truncate_to, AgentBlock, AutomationItem, SettledRequest, TurnEnd};
use wtm_base::agents::permission::{Grant, UnattendedMode};

/// Why a campaign's item fails on the step that would choose a routine's item in its place.
const ITEM_ALREADY_DEFINED: &str = "item_already_defined";
const NOOP_REPLY: &str = "NOOP";
const APP_QUIT: &str = "app_quit";
/// Longest reply kept in the run log as a step's output.
const MAX_RECORDED_REPLY: usize = 64 * 1024;
const SESSION_NAME_CHARS: usize = 60;

/// The task a run works in: its id, branch and worktrees, the first one the working directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedTask {
    pub id: String,
    pub branch: String,
    pub folders: Vec<String>,
    /// The repository of each folder, in the same order.
    pub repo_ids: Vec<String>,
    pub linear_issue_id: Option<String>,
}

impl ResolvedTask {
    /// Where the item's steps without a task work: a directory of the run, with no task id,
    /// branch or repository.
    pub(super) fn scratch(directory: &std::path::Path) -> Self {
        Self {
            id: String::new(),
            branch: String::new(),
            folders: vec![directory.to_string_lossy().into_owned()],
            repo_ids: Vec::new(),
            linear_issue_id: None,
        }
    }

    pub fn is_scratch(&self) -> bool {
        self.id.is_empty()
    }

    /// An empty `repo_id`, for a target that lists no repository, is the first worktree.
    pub(super) fn worktree(&self, repo_id: &str) -> Option<&str> {
        if repo_id.is_empty() {
            return self.folders.first().map(String::as_str);
        }
        let index = self.repo_ids.iter().position(|id| id == repo_id)?;
        self.folders.get(index).map(String::as_str)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskFailure {
    pub message: String,
    /// Worktrees a failed creation left on disk.
    pub worktrees: Vec<String>,
    /// The app answered that the task does not exist.
    pub missing: bool,
    /// A service failed in a way that may pass by itself.
    pub temporary: bool,
}

impl TaskFailure {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            worktrees: Vec::new(),
            missing: false,
            temporary: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTask {
    pub workspace_id: String,
    pub branch: String,
    pub repo_ids: Vec<String>,
    /// Ref each repository's new branch starts from, by repository id; others use the default.
    pub bases: BTreeMap<String, String>,
    pub automation: String,
    pub linear_issue: Option<LinkedIssue>,
}

/// The Linear issue a task is linked to, as `wtm task create` takes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedIssue {
    pub id: String,
    pub identifier: String,
    pub title: String,
}

/// How an agent step's session starts. A step continues the item's shared session when it asks
/// for the same; otherwise the shared conversation is relaunched with the step's settings.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionLaunch {
    pub agent: AgentSettings,
    pub grants: Vec<Grant>,
    pub read_only: bool,
    /// The JSON schema every final reply follows, for steps with a `result`.
    pub output_schema: Option<Value>,
    /// The conversation the session continues.
    pub resume: Option<String>,
    /// The environment of the leases held when the step starts, such as a test slot.
    pub env: Vec<(String, String)>,
    /// What a new conversation is called, for the owner to find the item's sessions.
    pub name: String,
    /// The item whose shared conversation the task keeps in one of its chat tabs, if it does.
    pub task_tab: Option<AutomationItem>,
}

/// Task operations, run with the same validation and persistence as the UI and the CLI.
pub trait Tasks: Send + Sync {
    fn create(&self, task: &NewTask) -> Result<ResolvedTask, TaskFailure>;
    fn get(&self, task_id: &str) -> Result<ResolvedTask, TaskFailure>;
    /// The workspace's task on `branch`, if there is one.
    fn find(&self, workspace_id: &str, branch: &str) -> Result<Option<ResolvedTask>, TaskFailure>;
    /// Links the task to the Linear issue `identifier`, as `wtm task link-issue` does.
    fn link_issue(&self, task_id: &str, identifier: &str) -> Result<ResolvedTask, TaskFailure>;
}

/// Headless agent sessions.
pub trait Sessions: Send + Sync {
    fn available(&self, agent: &str) -> bool;
    fn start(&self, task: &ResolvedTask, launch: &SessionLaunch) -> Result<String, String>;
    /// The agent's id for the session's conversation, once it has one.
    fn conversation(&self, session_id: &str) -> Option<String>;
    fn run_turn(&self, session_id: &str, prompt: &str, timeout: Duration) -> TurnEnd;
    fn close(&self, session_id: &str);
    /// Requests the session settled without anyone so far, oldest first.
    fn settled_requests(&self, session_id: &str) -> Vec<SettledRequest>;
    /// Adds `message` to the session's turn in progress; `false` when `agent` cannot steer or no
    /// turn is running.
    fn steer(&self, agent: &str, session_id: &str, message: &str) -> bool;
    /// Stops the session's turn in progress, as the chat's Stop does.
    fn interrupt(&self, session_id: &str);
}

/// Runs a frontend operation as the CLI does and returns its response.
pub trait OperationsBridge: Send + Sync {
    fn call(&self, method: &str, params: Value) -> Value;
}

pub trait Definitions: Send + Sync {
    /// The valid definition named `name`, as it is on disk now.
    fn current(&self, name: &str) -> Option<AutomationDefinition>;
    /// `text`, a definition of `name` a run kept, read as it would be on disk now.
    fn kept(&self, name: &str, text: &str) -> Option<AutomationDefinition>;
}

/// Told the name of an automation whose runs gained something the Inbox shows.
pub type RunsChanged = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
pub struct RoutineExecutor {
    store: Arc<RunStore>,
    definitions: Arc<dyn Definitions>,
    tasks: Arc<dyn Tasks>,
    sessions: Arc<dyn Sessions>,
    forge: Arc<dyn Forge>,
    bridge: Arc<dyn OperationsBridge>,
    pull_requests: Arc<dyn OpenPullRequests>,
    item_sources: ItemSources,
    lease_pools: Arc<dyn LeasePools>,
    spending: SpendingCheck,
    quotas: Arc<Quotas>,
    /// Runs this process is executing, with their automation.
    in_flight: Arc<Mutex<HashMap<String, String>>>,
    /// Items being driven, by automation, run and item, and whether each is a routine's.
    driven: Arc<Mutex<HashMap<DrivenItem, bool>>>,
    /// Set when the app quits: items stop where they are, to resume on the next start.
    quitting: Arc<AtomicBool>,
    runs_changed: RunsChanged,
    /// Items resting on a wait, with the request of their run, until it can end.
    parked: Arc<Mutex<HashMap<DrivenItem, RunRequest>>>,
    /// Held while a run adopts a changed definition, so items woken together adopt it once.
    adoption: Arc<Mutex<()>>,
    watchers: Watchers,
    live_turns: LiveTurns,
    takeovers: Takeovers,
    /// Agents and services being checked now.
    checking: Arc<Mutex<HashSet<String>>>,
    /// When each service answered although something kept failing to read it.
    answered_at_ms: Arc<Mutex<HashMap<String, u64>>>,
    token_checks: TokenChecks,
    /// Automations whose freed slot a selection pass in flight held back.
    refills_pending: Arc<Mutex<HashSet<String>>>,
}

type DrivenItem = (String, String, String);

impl Executor for RoutineExecutor {
    fn execute(&self, request: RunRequest, payload: Option<Value>) {
        self.in_flight_thread(request, move |executor, request| {
            executor.run(request, payload.as_ref());
        });
    }

    fn owns(&self, run_id: &str) -> bool {
        self.in_flight.lock().unwrap().contains_key(run_id)
    }

    fn resume(&self, request: RunRequest, items: Vec<String>) -> bool {
        self.in_flight_thread(request, move |executor, request| {
            if let Err(error) = executor.resume_run(request, &items) {
                did_not_resume(request, &error);
            }
        });
        true
    }

    fn quit(&self) {
        self.halt();
    }

    fn restart(&self, request: RunRequest) -> bool {
        self.in_flight_thread(request, |executor, request| {
            if let Err(error) = executor.restart_run(request) {
                did_not_resume(request, &error);
            }
        });
        true
    }

    fn wake_waiting(&self) {
        self.check_outages();
        self.wake_ready();
        self.refill_pending();
    }

    fn take_over(&self, automation: &str, run_id: &str, item: &str) -> bool {
        self.request_takeover(automation, run_id, item)
    }

    fn drive_again(&self, request: RunRequest, items: Vec<String>) {
        self.drive_items_again(request, items);
    }

    fn refill(&self, automation: &str) {
        RoutineExecutor::refill(self, automation);
    }

    fn service_unread(&self, unread: Unread) {
        self.confirm_unread(unread);
    }

    fn inbox_changed(&self, automation: &str) {
        (self.runs_changed)(automation);
    }

    fn start_queued(&self, automation: &str) {
        RoutineExecutor::start_queued(self, automation);
    }
}

fn did_not_resume(request: &RunRequest, error: &str) {
    log::warn!(
        "Automation run {}/{} did not resume: {error}",
        request.automation,
        request.run_id
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ending {
    Completed(RunOutcome),
    /// The run found no item to take from its queue, which says nothing of how its items go.
    NothingTaken,
    Failed(FailureReason),
    /// The item rests on a wait; the run goes on when it ends.
    Waiting,
}

impl RoutineExecutor {
    pub fn new(
        store: RunStore,
        definitions: Arc<dyn Definitions>,
        tasks: Arc<dyn Tasks>,
        sessions: Arc<dyn Sessions>,
        forge: Arc<dyn Forge>,
        bridge: Arc<dyn OperationsBridge>,
    ) -> Self {
        Self {
            store: Arc::new(store),
            definitions,
            tasks,
            live_turns: LiveTurns::new(sessions.clone()),
            sessions,
            forge,
            bridge,
            pull_requests: Arc::new(GithubPullRequests::new(Arc::new(CliWatchForge::default()))),
            item_sources: ItemSources::default(),
            lease_pools: Arc::new(NoLeasePools),
            spending: SpendingCheck::default(),
            quotas: Arc::default(),
            in_flight: Arc::default(),
            driven: Arc::default(),
            quitting: Arc::default(),
            runs_changed: Arc::new(|_| {}),
            parked: Arc::default(),
            adoption: Arc::default(),
            watchers: watchers::registry(Arc::new(CliWatchForge::default())),
            takeovers: Takeovers::default(),
            checking: Arc::default(),
            answered_at_ms: Arc::default(),
            token_checks: TokenChecks::default(),
            refills_pending: Arc::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_watchers(self, watchers: Watchers) -> Self {
        Self { watchers, ..self }
    }

    /// The agent turns this executor is running, to steer decisions into.
    pub fn live_turns(&self) -> &LiveTurns {
        &self.live_turns
    }

    pub fn with_lease_pools(self, lease_pools: Arc<dyn LeasePools>) -> Self {
        Self {
            lease_pools,
            ..self
        }
    }

    /// What declarative selectors read GitHub and Linear with, and Linear is checked with.
    pub fn with_item_sources(self, item_sources: ItemSources) -> Self {
        Self {
            item_sources,
            ..self
        }
    }

    /// How CircleCI and Slack are checked.
    pub fn with_token_checks(self, token_checks: TokenChecks) -> Self {
        Self {
            token_checks,
            ..self
        }
    }

    pub fn on_runs_changed(self, runs_changed: RunsChanged) -> Self {
        Self {
            runs_changed,
            ..self
        }
    }

    /// Works on the run on a thread of its own, as one of the runs this process is executing.
    fn in_flight_thread(
        &self,
        request: RunRequest,
        work: impl FnOnce(&Self, &RunRequest) + Send + 'static,
    ) {
        let executor = self.clone();
        let run_id = request.run_id.clone();
        let automation = request.automation.clone();
        self.in_flight
            .lock()
            .unwrap()
            .insert(run_id.clone(), automation);
        thread::spawn(move || {
            work(&executor, &request);
            executor.in_flight.lock().unwrap().remove(&run_id);
        });
    }

    /// Runs a claimed run to its end. `payload` is the untrusted data its trigger carried.
    pub fn run(&self, request: &RunRequest, payload: Option<&Value>) {
        if let Err(error) = self.try_run(request, payload, false) {
            log::warn!(
                "Automation run {}/{} stopped: {error}",
                request.automation,
                request.run_id
            );
        }
    }

    /// A `restarted` run reattaches to the task an earlier process resolved or created for it.
    fn try_run(
        &self,
        request: &RunRequest,
        payload: Option<&Value>,
        restarted: bool,
    ) -> Result<(), String> {
        let Some(definition) = self
            .definitions
            .current(&request.automation)
            .filter(|definition| definition.hash == request.definition_hash)
        else {
            return self.finish(request, Ending::Failed(FailureReason::DefinitionChanged));
        };
        self.keep(&definition);
        if agents(&definition).any(|agent| !self.sessions.available(&agent.id)) {
            return self.finish(request, Ending::Failed(FailureReason::AgentUnavailable));
        }
        if definition.selector.is_some() {
            return self.run_campaign(&definition, request, payload);
        }
        let mut log = WriterLog::of(&self.store, request);
        let task = if definition.target.task == TaskMode::None {
            None
        } else {
            let (task, created) = match self.routine_task(&definition, request, restarted) {
                Ok(resolved) => resolved,
                Err(_) if self.halted() => return Ok(()),
                Err(failure) => return self.task_failed(request, failure),
            };
            log.append(RunEvent::TaskResolved {
                task_id: task.id.clone(),
                created,
                item: None,
            })?;
            Some(task)
        };
        if self.halted() || !is_active(self.store.run(&request.automation, &request.run_id)?.status)
        {
            return Ok(());
        }
        log.append(RunEvent::Started)?;
        let called_by = self
            .store
            .run(&request.automation, &request.run_id)?
            .called_by;
        let item = Item {
            id: ROUTINE_ITEM.into(),
            version: definition.hash.clone(),
            data: called_inputs(payload, called_by.is_some()),
            title: called_by.and_then(|link| link.title),
        };
        log.append(RunEvent::ItemCreated {
            item: item.id.clone(),
            version: item.version.clone(),
            title: item.title.clone(),
            data: item.data.clone(),
        })?;
        let drive = ItemDrive {
            definition: &definition,
            request,
            payload,
            task: task.as_ref(),
            missing_task: None,
            item: &item,
            history: &[],
            deadline: run_deadline(&definition, request, 0),
        };
        self.finish_routine(&drive)
    }

    /// Drives the routine's item and ends the run with it, unless the app quits meanwhile. A
    /// called run that ends wakes its caller at once.
    fn finish_routine(&self, drive: &ItemDrive) -> Result<(), String> {
        let ending = self.drive_item(drive)?.1;
        if self.halted() {
            return Ok(());
        }
        self.finish(drive.request, ending)?;
        let request = drive.request;
        if drive.definition.completion.has_limits() {
            self.pause_at_limit(&request.automation);
        }
        self.start_queued(&request.automation);
        if drive.definition.refills_from_queue() {
            self.refill_after(request)?;
        } else if drive.definition.trigger.capacity {
            self.refill_routine(request);
        }
        let run = self.store.run(&request.automation, &request.run_id)?;
        if ending != Ending::Waiting && run.called_by.is_some() {
            self.wake_ready();
        }
        Ok(())
    }

    /// Keeps the definition's text, so a retry or a hand back can go on with it once the file
    /// changes.
    fn keep(&self, definition: &AutomationDefinition) {
        let kept = super::definition::source_text(definition)
            .ok_or_else(|| "the file changed".to_string())
            .and_then(|text| {
                self.store
                    .keep_definition(&definition.name, &definition.hash, &text)
            });
        if let Err(error) = kept {
            log::warn!(
                "Automation {} did not keep its definition: {error}",
                definition.name
            );
        }
    }

    /// The definition the run drives its items with: the file when it still has the hash the run
    /// pins, which a request for it from before it adopted another may not, else the text kept for
    /// a run that goes on with it.
    fn pinned(&self, request: &RunRequest, run: &RunState) -> Option<AutomationDefinition> {
        let name = &request.automation;
        let hash = run.pinned_hash().unwrap_or(&request.definition_hash);
        let current = self.definitions.current(name);
        if let Some(definition) = current.filter(|definition| definition.hash == hash) {
            return Some(definition);
        }
        if !run.goes_on_with_kept_definition() {
            return None;
        }
        let text = self.store.kept_definition(name, hash).ok()??;
        self.definitions
            .kept(name, &text)
            .filter(|definition| definition.hash == *hash)
    }

    fn task_failed(&self, request: &RunRequest, failure: TaskFailure) -> Result<(), String> {
        WriterLog::of(&self.store, request).append(RunEvent::TaskFailed {
            message: failure.message,
            worktrees: failure.worktrees,
            item: None,
        })?;
        self.finish(request, Ending::Failed(FailureReason::TaskCreateFailed))
    }

    fn halted(&self) -> bool {
        self.quitting.load(Ordering::SeqCst)
    }

    /// Drives the item through the steps until it rests, ends or the app quits.
    fn drive_item(&self, item_drive: &ItemDrive) -> Result<(ItemStatus, Ending), String> {
        let request = item_drive.request;
        let key = (
            request.automation.clone(),
            request.run_id.clone(),
            item_drive.item.id.clone(),
        );
        let routine = item_drive.item.id == ROUTINE_ITEM;
        self.driven.lock().unwrap().insert(key.clone(), routine);
        let driven = self.drive_steps(item_drive, &key);
        let mut items = self.driven.lock().unwrap();
        items.remove(&key);
        self.takeovers.clear(&key);
        drop(items);
        if let Ok((_, Ending::Waiting)) = driven {
            self.parked.lock().unwrap().insert(key, request.clone());
            (self.runs_changed)(&request.automation);
        }
        driven
    }

    fn drive_steps(
        &self,
        item_drive: &ItemDrive,
        key: &DrivenItem,
    ) -> Result<(ItemStatus, Ending), String> {
        let ItemDrive {
            definition,
            request,
            payload,
            task,
            missing_task,
            item,
            history,
            deadline,
        } = *item_drive;
        let run_dir = self.store.run_dir(&request.automation, &request.run_id)?;
        let scratch = commands::scratch_dir(&run_dir, &item.id);
        if task.is_none()
            || definition
                .steps
                .iter()
                .any(|step| step.task == StepTask::None)
        {
            std::fs::create_dir_all(&scratch)
                .map_err(|error| format!("{}: {error}", scratch.display()))?;
        }
        let scratch = ResolvedTask::scratch(&scratch);
        let task = task.unwrap_or(&scratch);
        let run = self.store.run(&request.automation, &request.run_id)?;
        let changed = run.variables;
        let leases = StepLeases {
            pools: self.lease_pools.clone(),
            quotas: self.quotas.clone(),
            automation: request.automation.clone(),
            run_id: request.run_id.clone(),
            limits: Arc::new(definition.lease_limits(&changed)),
            valued: Arc::new(definition.pools.valued.clone()),
            item_pools_before: Arc::new(item_pools_before(
                &definition.steps,
                &definition.pools.valued,
            )),
            deadline,
            kept: Default::default(),
        };
        let variables = run_variables(definition, request, &changed);
        let mut context = TaskCommands::new(&run_dir, variables, task, item, leases)?;
        let (defined, edited) = defined::logged_item(history, &item.id, &definition.steps);
        if let Some(defined) = &defined {
            context.define_item(defined)?;
        }
        context.edit_item_data(&edited)?;
        let recorded = || history.iter().map(|logged| &logged.event);
        let mut steps = ItemSteps {
            definition,
            request,
            task: task.clone(),
            missing_task: missing_task.map(String::from),
            scratch: &scratch,
            item,
            defined,
            sessions: self.sessions.as_ref(),
            runs_changed: self.runs_changed.as_ref(),
            log: WriterLog::of(&self.store, request),
            payload,
            deadline,
            grants: granted(&definition.authorization),
            commands: CommandExecutor::new(definition.folder.clone(), run_dir.clone(), context),
            publisher: Publisher::new(
                self.forge.clone(),
                self.bridge.clone(),
                self.item_sources.linear.clone(),
            )
            .with_marker(upserted_marker(recorded(), &item.id))
            .with_counts(effect_counts(recorded(), &item.id)),
            bases: bases(&definition.target),
            run_dir,
            shared_session: None,
            opened: Vec::new(),
            last_outcome: None,
            took_nothing: false,
            deadline_passed: false,
            settled: Vec::new(),
            prior: Vec::new(),
            evidence: Vec::new(),
            logged_evidence: 0,
            quitting: &self.quitting,
            shared_conversation: None,
            interrupted_conversation: None,
            watchers: &self.watchers,
            parked: false,
            live_turns: &self.live_turns,
            takeovers: &self.takeovers,
            key,
            handback_note: None,
            briefing: None,
            executor: self,
        };
        steps.resume_from(history);
        let pipeline = Pipeline {
            steps: &definition.steps,
            budgets: &definition.budgets,
            stages: &[],
        };
        let mut machine = ItemMachine::from_log(pipeline, &item.id, history);
        let mut log = WriterLog::of(&self.store, request);
        let status = drive(&mut machine, &mut steps, &mut log);
        steps.close_sessions();
        let status = status?;
        Ok((status, steps.ending(status)))
    }

    /// The routine's task and whether the run created it.
    fn routine_task(
        &self,
        definition: &AutomationDefinition,
        request: &RunRequest,
        restarted: bool,
    ) -> Result<(ResolvedTask, bool), TaskFailure> {
        if restarted {
            if let Some(task) = self.reattached_task(definition, request)? {
                return Ok((task, false));
            }
        }
        let run = self.store.run(&request.automation, &request.run_id);
        let caller_task = run
            .ok()
            .filter(|run| run.called_by.is_some())
            .and_then(|run| run.trigger?.task_id);
        if let Some(task_id) = caller_task {
            return Ok((self.tasks.get(&task_id)?, false));
        }
        let task = self.resolve_task(definition, request)?;
        Ok((task, definition.target.task == TaskMode::PerRun))
    }

    fn resolve_task(
        &self,
        definition: &AutomationDefinition,
        request: &RunRequest,
    ) -> Result<ResolvedTask, TaskFailure> {
        let target = &definition.target;
        if target.task != TaskMode::PerRun {
            return self.existing_task(definition, request);
        }
        let run = self.store.run(&request.automation, &request.run_id);
        let run = run.map_err(TaskFailure::new)?;
        let branch = per_run_branch(definition, request, &run.variables)?;
        self.tasks.create(&NewTask {
            workspace_id: target.workspace_id.clone(),
            branch,
            repo_ids: target.repos.iter().map(|repo| repo.id.clone()).collect(),
            bases: bases(target),
            automation: definition.name.clone(),
            linear_issue: None,
        })
    }

    /// The task an `existing` target works in: the one it names, else the one its app event
    /// supplied.
    fn existing_task(
        &self,
        definition: &AutomationDefinition,
        request: &RunRequest,
    ) -> Result<ResolvedTask, TaskFailure> {
        let task_id = match &definition.target.existing_task {
            Some(task_id) => task_id.clone(),
            None => self
                .store
                .run(&request.automation, &request.run_id)
                .ok()
                .and_then(|run| run.trigger?.task_id)
                .ok_or_else(|| {
                    TaskFailure::new("target.existing_task is not set and no event supplied a task")
                })?,
        };
        self.tasks.get(&task_id)
    }

    /// Ends the run unless the sweep already did, and counts it toward the auto-pause.
    fn finish(&self, request: &RunRequest, ending: Ending) -> Result<(), String> {
        let event = match ending {
            Ending::Completed(outcome) => RunEvent::Completed { outcome },
            Ending::NothingTaken => RunEvent::Completed {
                outcome: RunOutcome::Noop,
            },
            Ending::Failed(reason) => RunEvent::Failed { reason },
            Ending::Waiting => return Ok(()),
        };
        let name = &request.automation;
        let writer = self.store.writer(name)?;
        let run = self.store.run(name, &request.run_id)?;
        if !is_active(run.status) {
            return Ok(());
        }
        writer.append(&request.run_id, &event)?;
        (self.runs_changed)(name);
        if run.trigger.is_some_and(|trigger| trigger.test) {
            return Ok(());
        }
        let mut state = self.store.state(name)?;
        match ending {
            Ending::Failed(_) => record_failure(&mut state),
            Ending::NothingTaken => {}
            Ending::Completed(_) | Ending::Waiting => state.consecutive_failures = 0,
        }
        writer.save_state(&state)
    }

    /// Pauses the automation if the run that just ended was the last its limits allow. On an
    /// error its next trigger pauses it.
    fn pause_at_limit(&self, name: &str) {
        let Some(definition) = self.definitions.current(name) else {
            return;
        };
        let paused = self.store.writer(name).and_then(|writer| {
            let was_enabled = self.store.state(name)?.enabled;
            let completion = &definition.completion;
            let state = limits::enforce(&self.store, &writer, name, completion, Timestamp::now())?;
            Ok(was_enabled && !state.enabled)
        });
        match paused {
            Ok(true) => (self.runs_changed)(name),
            Ok(false) => {}
            Err(error) => log::warn!("Automation {name} did not check its limits: {error}"),
        }
    }
}

/// One item to drive and what it runs with.
#[derive(Clone, Copy)]
struct ItemDrive<'a> {
    definition: &'a AutomationDefinition,
    request: &'a RunRequest,
    payload: Option<&'a Value>,
    /// `None` when the target has no task: the item works in its scratch directory.
    task: Option<&'a ResolvedTask>,
    /// The task of an integrated item that the app no longer has, which it goes on without.
    missing_task: Option<&'a str>,
    item: &'a Item,
    /// The run's log so far, for an item that resumes; empty for a new one.
    history: &'a [LoggedEvent],
    deadline: Instant,
}

/// Appends to the run log, holding the automation's lock only while it writes.
struct WriterLog<'a> {
    store: &'a RunStore,
    request: &'a RunRequest,
}

impl<'a> WriterLog<'a> {
    fn of(store: &'a RunStore, request: &'a RunRequest) -> Self {
        Self { store, request }
    }
}

impl RunLog for WriterLog<'_> {
    fn append(&mut self, event: RunEvent) -> Result<LoggedEvent, String> {
        self.store
            .writer(&self.request.automation)?
            .record(&self.request.run_id, &event)
    }
}

struct ItemSteps<'a> {
    definition: &'a AutomationDefinition,
    request: &'a RunRequest,
    /// The item's task, or its scratch directory until it has one; a `wtm.task_create` effect
    /// may replace it.
    task: ResolvedTask,
    /// The deleted task of an integrated item, until a `wtm.task_create` gives it another.
    missing_task: Option<String>,
    scratch: &'a ResolvedTask,
    /// The item whose key the run log records its events under.
    item: &'a Item,
    /// The item a `defines_item` step defined, which the later steps work on.
    defined: Option<Item>,
    sessions: &'a dyn Sessions,
    runs_changed: &'a (dyn Fn(&str) + Send + Sync),
    log: WriterLog<'a>,
    payload: Option<&'a Value>,
    deadline: Instant,
    grants: Vec<Grant>,
    commands: CommandExecutor<TaskCommands>,
    publisher: Publisher,
    /// Ref each repository's branch starts from, by repository id.
    bases: BTreeMap<String, String>,
    run_dir: PathBuf,
    /// The session steps without `fresh_session` continue, with what it was launched with.
    shared_session: Option<(SessionLaunch, String)>,
    opened: Vec<String>,
    last_outcome: Option<StepOutcome>,
    took_nothing: bool,
    deadline_passed: bool,
    /// Requests already recorded in the run log, once each for the whole run.
    settled: Vec<SettledRequest>,
    /// What each finished attempt produced, oldest first.
    prior: Vec<PriorStep>,
    /// Evidence of the current attempt, recorded before its result.
    evidence: Vec<RunEvent>,
    /// How many of the first events of `evidence` the run log already has.
    logged_evidence: usize,
    quitting: &'a AtomicBool,
    /// A resumed item's shared conversation, by agent, for its next shared session.
    shared_conversation: Option<(String, String)>,
    /// The conversation of a resumed `fresh_session` attempt, by step and attempt.
    interrupted_conversation: Option<(String, u32, String)>,
    watchers: &'a Watchers,
    /// Set when the item rests on a wait that has not ended.
    parked: bool,
    live_turns: &'a LiveTurns,
    takeovers: &'a Takeovers,
    key: &'a DrivenItem,
    /// What the owner wrote handing the item back, for its next agent step.
    handback_note: Option<String>,
    /// What the shared conversation was last sent.
    briefing: Option<Briefing>,
    /// Starts the runs `call` steps wait on.
    executor: &'a RoutineExecutor,
}

impl StepExecutor for ItemSteps<'_> {
    /// A step the owner takes over before or while it runs pauses the item instead.
    fn execute(&mut self, request: &StepRequest) -> Execution {
        let execution = (!self.taken_over()).then(|| {
            let execution = self.run_step(request);
            self.define_item(request, execution)
        });
        match execution {
            Some(execution) if !self.taken_over() => {
                if let Some(report) = execution.report() {
                    self.last_outcome = Some(report.outcome);
                    self.remember(request, report);
                }
                execution
            }
            _ => Execution::Paused(HUMAN_TAKEOVER.into()),
        }
    }

    fn drain_events(&mut self) -> Vec<RunEvent> {
        let logged = std::mem::take(&mut self.logged_evidence);
        std::mem::take(&mut self.evidence).split_off(logged)
    }

    fn halted(&self) -> bool {
        self.quitting.load(Ordering::SeqCst)
    }
}

impl<'a> ItemSteps<'a> {
    fn taken_over(&self) -> bool {
        self.takeovers.requested(self.key)
    }

    /// The item the steps work on: the one a step defined, else the run's.
    fn worked_item(&self) -> &Item {
        self.defined.as_ref().unwrap_or(self.item)
    }

    /// A successful attempt of a `defines_item` step defines the item from its result; a result
    /// that cannot define one fails the attempt. A `noop`, such as an empty queue, defines none.
    fn define_item(&mut self, request: &StepRequest, execution: Execution) -> Execution {
        let claimed = matches!(request.step.kind, StepKind::Select(_));
        let defines = request.step.defines_item && !claimed;
        let Some(report) = execution.report().filter(|_| defines) else {
            return execution;
        };
        if report.outcome != StepOutcome::Success {
            return execution;
        }
        let result = attempt_result(&self.evidence);
        let process_end = report.process_end;
        let defined = defined::defined_item(result.as_ref(), &self.item.version)
            .map(|defined| (Item::from(&defined), defined))
            .and_then(|(item, defined)| {
                self.commands.context_mut().define_item(&item)?;
                Ok((item, defined))
            });
        match defined {
            Ok((item, defined)) => {
                self.evidence.push(RunEvent::ItemDefined {
                    item: request.item.to_string(),
                    step: request.step.id.clone(),
                    attempt: request.attempt,
                    defined,
                });
                self.defined = Some(item);
                execution
            }
            Err(error) => {
                Execution::Finished(failed(process_end, format!("invalid_result: {error}")))
            }
        }
    }

    /// The item's task, or its scratch directory for a step without a task.
    fn workplace(&self, step: &Step) -> ResolvedTask {
        match step.task {
            StepTask::Item => self.task.clone(),
            StepTask::None => self.scratch.clone(),
        }
    }

    fn run_step(&mut self, request: &StepRequest) -> Execution {
        if request.step.defines_item && request.item != ROUTINE_ITEM {
            return Execution::Finished(failed(ProcessEnd::Exited, ITEM_ALREADY_DEFINED));
        }
        if let Some(execution) = self.without_task(request.step) {
            return execution;
        }
        let Some(remaining) = self.deadline.checked_duration_since(Instant::now()) else {
            self.deadline_passed = true;
            return Execution::Parked;
        };
        if let StepKind::Agent(step) = &request.step.kind {
            if let Some(execution) = self.held_back(request, step) {
                return execution;
            }
        }
        if request.step.capacity == Capacity::Release {
            self.commands.context().leases().release_active();
        }
        match &request.step.kind {
            StepKind::Command(_) => self.command(request),
            kind => match self.commands.context().hold_leases(request) {
                Err(error) => Execution::Finished(failed(ProcessEnd::Crashed, error)),
                Ok(leases) => match kind {
                    StepKind::Agent(step) => self
                        .agent_turn(request, step, remaining, leases.env.clone())
                        .map_or_else(
                            |block| {
                                self.refused(request, &step.agent, &block)
                                    .unwrap_or_else(|| {
                                        Execution::Finished(ended_report(TurnEnd::Blocked(block)))
                                    })
                            },
                            Execution::Finished,
                        ),
                    StepKind::Publish(effects) => self.publish(request, effects, &leases.env),
                    StepKind::Call(call) => self.call(request, call),
                    StepKind::Select(select) => self.select(request, select, remaining),
                    _ => self.wait(request),
                },
            },
        }
    }

    fn agent_turn(
        &mut self,
        request: &StepRequest,
        step: &AgentStep,
        remaining: Duration,
        env: Vec<(String, String)>,
    ) -> Result<StepReport, AgentBlock> {
        let budget = self.cost_budget(request.item);
        if budget.as_ref().is_some_and(|budget| budget.is_spent(None)) {
            return Ok(spending::exhausted());
        }
        let timeout = request
            .step
            .timeout_secs
            .map_or(remaining, |secs| Duration::from_secs(secs).min(remaining))
            .min(request.active_time_left);
        let output_schema = match step
            .result
            .as_ref()
            .map(|result| result::schema_of(result, &self.definition.folder))
            .transpose()
        {
            Ok(schema) => schema,
            Err(error) => {
                return Ok(failed(
                    ProcessEnd::Crashed,
                    format!("result_schema: {error}"),
                ))
            }
        };
        let outputs = self.commands.context().outputs();
        if let Some(missing) = prompt::missing_output(step.prompt.as_deref(), outputs) {
            return Ok(failed(ProcessEnd::Crashed, missing));
        }
        let decisions = match self.log.store.state(&self.request.automation) {
            Ok(state) => state.decisions,
            Err(error) => return Ok(failed(ProcessEnd::Crashed, format!("decisions: {error}"))),
        };
        let workplace = self.workplace(request.step);
        let grants = if workplace.is_scratch() {
            Vec::new()
        } else {
            self.grants.clone()
        };
        let launch = SessionLaunch {
            agent: step.agent.clone(),
            grants,
            read_only: step.readonly,
            output_schema,
            resume: None,
            env,
            name: session_name(
                self.worked_item(),
                step.fresh_session.then_some(request.step.id.as_str()),
            ),
            task_tab: (!step.fresh_session).then(|| AutomationItem {
                automation: self.request.automation.clone(),
                run_id: self.request.run_id.clone(),
                item: request.item.to_string(),
            }),
        };
        let session_id = match self.session_for(request, step, &workplace, launch) {
            Ok(session_id) => session_id,
            Err(error) => {
                return Ok(failed(
                    ProcessEnd::Crashed,
                    format!("session_start: {error}"),
                ))
            }
        };
        let item_turn = self.takeovers.running(self.key, &session_id);
        if self.taken_over() {
            return Ok(failed(ProcessEnd::Killed, HUMAN_TAKEOVER));
        }
        let conversation = self.record_session(request, &session_id);
        let handback_note = self.handback_note.take();
        let briefing = self.briefing.clone().filter(|_| !step.fresh_session);
        let prompt = prompt::agent_prompt(&PromptInput {
            definition: self.definition,
            step,
            attempt: request,
            request: self.request,
            task: &workplace,
            item: self.worked_item(),
            payload: self.payload,
            prior: &self.prior,
            outputs: self.commands.context().outputs(),
            variables: self.commands.context().variables(),
            decisions: &decisions,
            handback_note: handback_note.as_deref(),
            briefing: briefing.as_ref(),
        });
        let sent = Briefing::new(
            self.prior.len(),
            self.worked_item(),
            &self.definition.hash,
            Some(&decisions),
        );
        let live = self
            .live_turns
            .running(&session_id, &self.request.automation, &step.agent.id);
        let (end, stopped) = self.run_turn_within(budget.as_ref(), &session_id, &prompt, timeout);
        drop((live, item_turn));
        if !step.fresh_session && matches!(end, TurnEnd::Completed { .. }) {
            self.briefing = Some(sent);
        }
        if conversation.is_none() && self.sessions.conversation(&session_id).is_some() {
            self.record_session(request, &session_id);
        }
        self.record_settled_requests(request, &session_id, step.agent.permission.mode);
        if stopped {
            return Ok(spending::exhausted());
        }
        if end == TurnEnd::TimedOut && timeout == remaining {
            self.deadline_passed = true;
            return Ok(failed(ProcessEnd::TimedOut, "deadline"));
        }
        match end {
            TurnEnd::Blocked(block) => Err(block),
            end => Ok(self.turn_report(request, end, step)),
        }
    }

    fn command(&mut self, request: &StepRequest) -> Execution {
        let execution = self.commands.execute(request);
        self.evidence.extend(self.commands.drain_events());
        execution
    }

    fn publish(
        &mut self,
        request: &StepRequest,
        effects: &[Effect],
        lease_env: &[(String, String)],
    ) -> Execution {
        let stale: BTreeMap<&str, Result<Vec<String>, String>> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::GitPush { repo, .. } => Some(repo.as_str()),
                _ => None,
            })
            .map(|repo| (repo, self.stale_receipts(request, repo)))
            .collect();
        let stale_receipts = |repo: &str| stale[repo].clone();
        let history = self.run_history();
        let pushed = pushed_commits(history.iter().map(|logged| &logged.event), request.item);
        let published = published_values(&history, request.item);
        let events = history.iter().map(|logged| &logged.event);
        let chats = opened_chats(events, request.item, &request.step.id);
        let done = done_effects(history.iter().map(|logged| &logged.event), request, effects);
        let definition = self.definition;
        let repo_names: BTreeMap<_, _> = definition
            .target
            .repos
            .iter()
            .map(|repo| (repo.id.clone(), repo.name.clone()))
            .collect();
        let scope = PublishScope {
            automation: &self.request.automation,
            run_id: &self.request.run_id,
            workspace_id: &definition.target.workspace_id,
            folder: &definition.folder,
            task: &self.task,
            missing_task: self.missing_task.as_deref(),
            repo_names: &repo_names,
            bases: &self.bases,
            tracker: definition.tracker.as_ref().map(|tracker| &tracker.linear),
            authorization: &definition.authorization,
            staged: self.request.test,
            variables: self.commands.context().variables(),
            stale_receipts: &stale_receipts,
            lease_env,
            pushed: &pushed,
            published: &published,
            chats: &chats,
            done: done.len(),
        };
        self.logged_evidence = done.len();
        self.evidence.extend(done);
        let mut record = |events: Vec<RunEvent>| {
            let quitting = self.quitting.load(Ordering::SeqCst);
            if quitting && !events.iter().all(went_through) {
                return Err(APP_QUIT.to_string());
            }
            self.evidence.extend(events.iter().cloned());
            for event in events {
                self.log.append(event)?;
                self.logged_evidence += 1;
            }
            if quitting {
                return Err(APP_QUIT.to_string());
            }
            Ok(())
        };
        let published = self
            .publisher
            .publish(request, effects, &scope, &mut record);
        if let Some((task, _)) = self.publisher.take_task() {
            self.switch_task(task);
        }
        published.map_or_else(
            |out| {
                let ServiceOut { service, block } = *out;
                self.refused(request, &service, &block).unwrap_or_else(|| {
                    Execution::Finished(failed(ProcessEnd::Exited, block.message))
                })
            },
            Execution::Finished,
        )
    }

    /// The item's next steps work in `task`. Its conversations stay in the task they ran in, so
    /// the next agent step starts a new one.
    fn switch_task(&mut self, task: ResolvedTask) {
        if task.id == self.task.id {
            return;
        }
        self.commands.context_mut().switch_task(&task);
        self.task = task;
        self.missing_task = None;
        self.leave_conversations();
    }

    fn leave_conversations(&mut self) {
        self.briefing = None;
        self.shared_session = None;
        self.shared_conversation = None;
        self.interrupted_conversation = None;
    }

    /// The run log so far; empty if unreadable, so nothing to force over and no PR yet.
    fn run_history(&self) -> Vec<LoggedEvent> {
        self.log
            .store
            .events(&self.request.automation, &self.request.run_id)
            .unwrap_or_default()
    }

    /// Bound command steps of `repo` whose latest receipt no longer matches its worktree.
    fn stale_receipts(&self, request: &StepRequest, repo: &str) -> Result<Vec<String>, String> {
        let mut stale = Vec::new();
        for step in &self.definition.steps {
            let StepKind::Command(command) = &step.kind else {
                continue;
            };
            if command.repo != repo || command.bind.is_none() {
                continue;
            }
            let bound = StepRequest {
                step,
                attempt: 0,
                ..*request
            };
            if self.commands.stale(&bound, command)? {
                stale.push(step.id.clone());
            }
        }
        Ok(stale)
    }

    /// Records the session and the conversation it holds so far.
    fn record_session(&mut self, request: &StepRequest, session_id: &str) -> Option<String> {
        let conversation = self.sessions.conversation(session_id);
        let started = RunEvent::SessionStarted {
            item: request.item.to_string(),
            step: request.step.id.clone(),
            attempt: request.attempt,
            session_id: session_id.to_string(),
            conversation_id: conversation.clone(),
        };
        if let Err(error) = self.log.append(started) {
            log::warn!("Could not record automation session {session_id}: {error}");
        }
        conversation
    }

    /// Logs what the agent asked for and its policy settled, for the owner to allowlist.
    fn record_settled_requests(
        &mut self,
        request: &StepRequest,
        session_id: &str,
        mode: UnattendedMode,
    ) {
        let recorded = self.settled.len();
        for settled in self.sessions.settled_requests(session_id) {
            if self.settled.contains(&settled) {
                continue;
            }
            let asking = SettledAsk {
                item: request.item,
                step: &request.step.id,
                attempt: request.attempt,
                session_id,
                mode,
            };
            let event = settled_event(&asking, &settled);
            if let Err(error) = self.log.append(event) {
                log::warn!("Could not record a permission request of {session_id}: {error}");
            }
            self.settled.push(settled);
        }
        if self.settled.len() > recorded {
            (self.runs_changed)(&self.request.automation);
        }
    }

    /// A fresh step gets its own session. Any other continues the shared one, relaunching its
    /// conversation when the step asks for different settings of the same agent. A resumed item
    /// continues the conversations its interrupted attempts had.
    fn session_for(
        &mut self,
        request: &StepRequest,
        step: &AgentStep,
        workplace: &ResolvedTask,
        launch: SessionLaunch,
    ) -> Result<String, String> {
        if step.fresh_session {
            let interrupted =
                self.interrupted_conversation
                    .as_ref()
                    .is_some_and(|(step, attempt, _)| {
                        *step == request.step.id && *attempt == request.attempt
                    });
            let resume = interrupted
                .then(|| self.interrupted_conversation.take())
                .flatten()
                .map(|(_, _, conversation)| conversation);
            return self.open(workplace, &SessionLaunch { resume, ..launch });
        }
        let resume = match self.shared_session.take() {
            Some((current, session_id)) if current == launch => {
                self.shared_session = Some((current, session_id.clone()));
                return Ok(session_id);
            }
            Some((current, session_id)) if current.agent.id == launch.agent.id => {
                let conversation = self.sessions.conversation(&session_id);
                self.sessions.close(&session_id);
                conversation
            }
            _ => self
                .shared_conversation
                .take()
                .filter(|(agent, _)| *agent == launch.agent.id)
                .map(|(_, conversation)| conversation),
        };
        if resume.is_none() {
            self.briefing = None;
        }
        let session_id = self.open(
            workplace,
            &SessionLaunch {
                resume,
                ..launch.clone()
            },
        )?;
        self.shared_session = Some((launch, session_id.clone()));
        Ok(session_id)
    }

    fn open(&mut self, workplace: &ResolvedTask, launch: &SessionLaunch) -> Result<String, String> {
        let session_id = self.sessions.start(workplace, launch)?;
        self.opened.push(session_id.clone());
        Ok(session_id)
    }

    /// How the process ended is kept apart from what the turn produced.
    fn turn_report(&mut self, request: &StepRequest, end: TurnEnd, step: &AgentStep) -> StepReport {
        let TurnEnd::Completed { reply, error: None } = end else {
            return ended_report(end);
        };
        let recorded = |result| RunEvent::StepOutput {
            item: request.item.to_string(),
            step: request.step.id.clone(),
            attempt: request.attempt,
            reply: reply.as_deref().map(truncated),
            result,
        };
        let Some(schema) = &step.result else {
            self.evidence.push(recorded(None));
            let noop = reply
                .as_deref()
                .is_some_and(|reply| reply.trim() == NOOP_REPLY);
            let outcome = if noop {
                StepOutcome::Noop
            } else {
                StepOutcome::Success
            };
            return report(ProcessEnd::TurnCompleted, outcome, None);
        };
        match result::read(reply.as_deref(), schema) {
            Ok(result) => {
                let report = StepReport {
                    verdict: result.verdict,
                    ..report(ProcessEnd::TurnCompleted, result.outcome(), None)
                };
                self.evidence.push(recorded(Some(result.value)));
                report
            }
            Err(error) => {
                self.evidence.push(recorded(None));
                failed(
                    ProcessEnd::TurnCompleted,
                    format!("invalid_result: {error}"),
                )
            }
        }
    }

    fn remember(&mut self, request: &StepRequest, report: &StepReport) {
        self.keep_prior(PriorStep {
            step: request.step.id.clone(),
            attempt: request.attempt,
            outcome: report.outcome,
            verdict: report.verdict,
            cause: report.cause.clone(),
            reply: None,
            result: None,
            exit_code: report.exit_code,
            receipt: None,
            log: None,
        });
    }

    /// Keeps what the attempt produced, with its evidence, for the agent steps that follow.
    fn keep_prior(&mut self, mut prior: PriorStep) {
        for event in &self.evidence {
            if let RunEvent::StepOutput { reply, result, .. } = event {
                prior.reply = reply.clone().filter(|_| result.is_none());
            }
            if let RunEvent::StepReceipt { receipt, log, .. } = event {
                prior.receipt = Some(self.run_path(receipt));
                prior.log = Some(self.run_path(log));
            }
        }
        prior.result = attempt_result(&self.evidence);
        let mut outputs = self.commands.context().outputs().clone();
        outputs.record(&prior.step, prior.outcome, prior.result.as_ref());
        self.commands.context_mut().set_outputs(outputs);
        self.prior.push(prior);
    }

    fn run_path(&self, relative: &str) -> String {
        self.run_dir.join(relative).to_string_lossy().into_owned()
    }

    /// Sessions stop with the run; their conversations stay resumable from the task.
    fn close_sessions(&self) {
        for session_id in &self.opened {
            self.sessions.close(session_id);
        }
    }

    fn ending(&self, status: ItemStatus) -> Ending {
        if self.parked {
            return Ending::Waiting;
        }
        match status {
            ItemStatus::Completed if self.last_outcome == Some(StepOutcome::Noop) => {
                if self.took_nothing {
                    Ending::NothingTaken
                } else {
                    Ending::Completed(RunOutcome::Noop)
                }
            }
            ItemStatus::Completed => Ending::Completed(RunOutcome::Reported),
            ItemStatus::Blocked | ItemStatus::Deferred | ItemStatus::Paused => {
                Ending::Completed(RunOutcome::NeedsAttention)
            }
            _ if self.deadline_passed => Ending::Failed(FailureReason::Deadline),
            _ => Ending::Failed(FailureReason::StepFailed),
        }
    }
}

/// The attempt and session that asked for a request its policy settled.
struct SettledAsk<'a> {
    item: &'a str,
    step: &'a str,
    attempt: u32,
    session_id: &'a str,
    mode: UnattendedMode,
}

fn settled_event(asking: &SettledAsk, settled: &SettledRequest) -> RunEvent {
    let resolution = if settled.allowed {
        PermissionResolution::Allowed
    } else {
        PermissionResolution::Denied
    };
    let kind = if settled.question {
        RequestKind::Question
    } else {
        RequestKind::Permission
    };
    RunEvent::PermissionRequested {
        item: asking.item.to_string(),
        step: asking.step.to_string(),
        attempt: asking.attempt,
        tool: settled.tool.clone(),
        input: settled.input.clone(),
        resolution,
        request_id: Some(settled.id.clone()),
        session_id: Some(asking.session_id.to_string()),
        kind,
        mode: Some(asking.mode),
    }
}

/// A turn that did not complete cleanly.
fn ended_report(end: TurnEnd) -> StepReport {
    match end {
        TurnEnd::Ended { code, message } => {
            let process_end = match code {
                Some(_) => ProcessEnd::Exited,
                None => ProcessEnd::Crashed,
            };
            let cause = message.map_or_else(
                || "agent_exited".into(),
                |message| format!("agent_exited: {message}"),
            );
            StepReport {
                exit_code: code,
                ..failed(process_end, cause)
            }
        }
        TurnEnd::TimedOut => failed(ProcessEnd::TimedOut, "timeout"),
        TurnEnd::Completed { error, .. } => agent_error(error.unwrap_or_default()),
        TurnEnd::Blocked(block) => agent_error(block.message),
    }
}

fn agent_error(message: String) -> StepReport {
    let message = truncate_to(&message, MAX_CAUSE_CHARS);
    failed(ProcessEnd::TurnCompleted, format!("agent_error: {message}"))
}

/// The item's title, or its id without one, followed by the step of a fresh session.
fn session_name(item: &Item, fresh_step: Option<&str>) -> String {
    let title = item
        .title
        .as_deref()
        .map(|title| truncate_to(title, SESSION_NAME_CHARS))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| truncate_to(&item.id, SESSION_NAME_CHARS));
    match fresh_step {
        Some(step) => format!("{title} · {step}"),
        None => title,
    }
}

fn truncated(reply: &str) -> String {
    let mut end = reply.len().min(MAX_RECORDED_REPLY);
    while !reply.is_char_boundary(end) {
        end -= 1;
    }
    reply[..end].to_string()
}

fn report(process_end: ProcessEnd, outcome: StepOutcome, cause: Option<String>) -> StepReport {
    StepReport {
        process_end,
        exit_code: None,
        outcome,
        verdict: None,
        cause,
        head: None,
    }
}

fn failed(process_end: ProcessEnd, cause: impl Into<String>) -> StepReport {
    report(process_end, StepOutcome::Failure, Some(cause.into()))
}

fn agent_steps(definition: &AutomationDefinition) -> impl Iterator<Item = &AgentStep> {
    definition.steps.iter().filter_map(|step| match &step.kind {
        StepKind::Agent(agent) => Some(agent),
        _ => None,
    })
}

/// The agents of the steps and of the selector or `select` step.
fn agents(definition: &AutomationDefinition) -> impl Iterator<Item = &AgentSettings> {
    let selector = definition.selector.as_ref();
    let sources = selector
        .map(|selector| &selector.source)
        .into_iter()
        .chain(definition.select_step().map(|select| &select.source));
    let choosers = sources.filter_map(|source| match source {
        ItemSource::Agent(source) => Some(&source.agent),
        _ => None,
    });
    agent_steps(definition)
        .map(|step| &step.agent)
        .chain(choosers)
}

/// The operations `authorization` lets agent steps run; the other verbs are engine effects.
fn granted(authorization: &Authorization) -> Vec<Grant> {
    authorization
        .allow
        .iter()
        .filter(|verb| !authorization.deny.contains(verb))
        .filter_map(|verb| verb.grant())
        .collect()
}

/// The run's deadline counts from when it fired, but for the time it waited for an agent out of
/// service.
fn run_deadline(definition: &AutomationDefinition, request: &RunRequest, held_ms: u64) -> Instant {
    let deadline = request.fired_at
        + SignedDuration::from_secs(definition.budgets.run_deadline_secs as i64)
        + SignedDuration::from_millis(held_ms as i64);
    let now = Timestamp::now();
    let remaining: Duration = deadline.duration_since(now).try_into().unwrap_or_default();
    Instant::now() + remaining
}

/// A called run's item works on the inputs its call passed, which it carries as its payload.
fn called_inputs(payload: Option<&Value>, called: bool) -> serde_json::Map<String, Value> {
    match payload {
        Some(Value::Object(inputs)) if called => inputs.clone(),
        _ => Default::default(),
    }
}

fn per_run_branch(
    definition: &AutomationDefinition,
    request: &RunRequest,
    changed: &Values,
) -> Result<String, TaskFailure> {
    let template = definition.target.branch.as_deref().unwrap_or_default();
    let branch =
        render(template, &run_variables(definition, request, changed)).map_err(TaskFailure::new)?;
    branch::checked_branch(branch)
}

/// `changed` are the variables the run was claimed with.
fn run_variables(
    definition: &AutomationDefinition,
    request: &RunRequest,
    changed: &Values,
) -> Vec<(String, String)> {
    let short_id = request
        .run_id
        .split_once('-')
        .map_or(request.run_id.as_str(), |(_, suffix)| suffix);
    let mut variables = vec![
        ("automation".to_string(), request.automation.clone()),
        ("run.id".to_string(), request.run_id.clone()),
        ("run.short_id".to_string(), short_id.to_string()),
        (
            "run.scheduled_for".to_string(),
            rfc3339(request.scheduled_for),
        ),
    ];
    variables.extend(definition.template_variables(changed));
    variables
}

fn bases(target: &Target) -> BTreeMap<String, String> {
    target
        .repos
        .iter()
        .filter_map(|repo| Some((repo.id.clone(), repo.base.clone()?)))
        .collect()
}

/// Fills a validated template; a variable without a value here is an error.
pub(super) fn render<S: AsRef<str>>(
    template: &str,
    variables: &[(S, String)],
) -> Result<String, String> {
    let (rendered, problems) = render_partially(template, variables);
    problems.into_iter().next().map_or(Ok(rendered), Err)
}

/// Fills what it can: a placeholder without a value, or an unbalanced brace, stays as written,
/// with why.
pub(super) fn render_partially<S: AsRef<str>>(
    template: &str,
    variables: &[(S, String)],
) -> (String, Vec<String>) {
    let mut rendered = String::new();
    let mut problems = Vec::new();
    let mut rest = template;
    while let Some(position) = rest.find(['{', '}']) {
        rendered.push_str(&rest[..position]);
        let tail = &rest[position..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            rendered.push_str(&tail[..1]);
            rest = &tail[2..];
            continue;
        }
        let Some(end) = tail.find('}').filter(|_| tail.starts_with('{')) else {
            problems.push("unbalanced braces in template".into());
            rest = tail;
            break;
        };
        let name = &tail[1..end];
        match variables
            .iter()
            .find(|(variable, _)| variable.as_ref() == name)
        {
            Some((_, value)) => rendered.push_str(value),
            None => {
                problems.push(format!("{{{name}}} has no value for this run"));
                rendered.push_str(&tail[..=end]);
            }
        }
        rest = &tail[end + 1..];
    }
    rendered.push_str(rest);
    (rendered, problems)
}
