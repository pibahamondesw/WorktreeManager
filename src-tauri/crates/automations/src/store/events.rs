use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::Actor;
use crate::variables::Values;
use wtm_base::agents::permission::UnattendedMode;

/// The item of the events a selection pass's agent records: none, as no item id is empty.
pub const SELECTION_ITEM: &str = "";
/// The step of the events a selection pass's agent records.
pub const SELECTOR_STEP: &str = "selector";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoggedEvent {
    pub at_ms: u64,
    #[serde(flatten)]
    pub event: RunEvent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunEvent {
    Claimed {
        #[serde(flatten)]
        trigger: RunTrigger,
        /// The variables the owner had changed, which the run works with to its end.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        variables: Values,
        /// Missing in runs claimed before it was recorded and in records of slots missed asleep.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        concurrency_key: Option<String>,
    },
    Skipped {
        reason: SkipReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        missed: Option<MissedSlots>,
        /// An event waiting for a slot, which another `claimed` starts. Older versions read it as
        /// skipped.
        #[serde(default, skip_serializing_if = "is_false")]
        queued: bool,
    },
    Started,
    Interrupted,
    Resumed,
    /// A routine's ended run goes on: an item of it was handed back or retried.
    Reopened,
    Completed {
        outcome: RunOutcome,
    },
    Failed {
        reason: FailureReason,
    },
    Canceled,
    /// The app quit while it drove the item; the next start may resume it from the log.
    ItemInterrupted {
        item: String,
    },
    ItemCreated {
        item: String,
        version: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
        data: serde_json::Map<String, serde_json::Value>,
    },
    /// A routine's step whose result defines the item: from here on the item's variables,
    /// environment and prompts use this id, version, title and data. `item` stays the key of the
    /// item's events.
    ItemDefined {
        item: String,
        step: String,
        attempt: u32,
        #[serde(flatten)]
        defined: DefinedItem,
    },
    ItemStatus {
        item: String,
        status: ItemStatus,
        #[serde(default)]
        phase: Option<String>,
        #[serde(default)]
        stage: Option<String>,
        #[serde(default)]
        cause: Option<String>,
        /// The goto counter this move consumed, such as `budget:repair_rounds`.
        #[serde(default)]
        counter: Option<String>,
    },
    StepStatus {
        item: String,
        step: String,
        attempt: u32,
        status: StepStatus,
        #[serde(default)]
        process_end: Option<ProcessEnd>,
        #[serde(default)]
        exit_code: Option<i32>,
        #[serde(default)]
        outcome: Option<StepOutcome>,
        #[serde(default)]
        stage: Option<String>,
        #[serde(default)]
        verdict: Option<Verdict>,
        #[serde(default)]
        cause: Option<String>,
        /// The PR HEAD a `wait` attempt watched.
        #[serde(default)]
        head: Option<String>,
    },
    /// A selector candidate that did not become an item.
    CandidateSkipped {
        item: String,
        version: String,
        reason: SkipReason,
    },
    /// Where a `command` attempt's receipt and log live, relative to the run directory. A
    /// `reused` receipt is an earlier attempt's whose fingerprint still matches.
    StepReceipt {
        item: String,
        step: String,
        attempt: u32,
        #[serde(default)]
        stage: Option<String>,
        receipt: String,
        log: String,
        #[serde(default)]
        reused: bool,
    },
    /// The task the run works in, created for it or named by the definition; in campaigns, the
    /// task of `item`.
    TaskResolved {
        task_id: String,
        created: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<String>,
    },
    /// The run's or `item`'s task could not be resolved; `worktrees` are those a failed creation
    /// left on disk.
    TaskFailed {
        message: String,
        #[serde(default)]
        worktrees: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<String>,
    },
    /// Why the selector failed the run.
    SelectorFailed {
        message: String,
    },
    SessionStarted {
        item: String,
        step: String,
        attempt: u32,
        session_id: String,
        /// The agent's id for the conversation, which the task's chat can resume.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conversation_id: Option<String>,
    },
    /// What an agent attempt replied, and the structured result read from it. The reply is the
    /// evidence of a result that could not be read.
    StepOutput {
        item: String,
        step: String,
        attempt: u32,
        reply: Option<String>,
        #[serde(default)]
        result: Option<serde_json::Value>,
    },
    /// A tool request the agent made that its unattended policy did not allow, or that no one
    /// answered in time.
    PermissionRequested {
        item: String,
        step: String,
        attempt: u32,
        tool: String,
        #[serde(default)]
        input: Option<serde_json::Value>,
        resolution: PermissionResolution,
        /// The agent's id for the request, unique within its session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default)]
        kind: RequestKind,
        /// How the asking step ran unattended; missing in runs recorded before it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<UnattendedMode>,
    },
    /// One effect of a `publish` attempt: what it did, would do in a Test run, or why not.
    EffectRecorded {
        item: String,
        step: String,
        attempt: u32,
        effect: String,
        status: EffectStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        /// What the effect produced or reused: a PR URL, an issue identifier, a task id or a
        /// pushed commit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        /// Auxiliary cleanup that did not complete; it never fails the effect.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        warnings: Vec<String>,
        /// What the effect adds to its step's output, such as a task's branch and worktrees.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<serde_json::Value>,
    },
    /// A `wait` or `approval` attempt started waiting: when its `time` is due and when it times
    /// out, and the approval's rendered title and detail.
    WaitArmed {
        item: String,
        step: String,
        attempt: u32,
        #[serde(flatten)]
        wait: ArmedWait,
    },
    /// What the owner or the CLI sent a waiting `signal` or `approval` attempt.
    StepSignaled {
        item: String,
        step: String,
        attempt: u32,
        payload: serde_json::Value,
        by: Actor,
    },
    /// The owner hands a taken-over item back: it goes on from the step they took over, and the
    /// next agent step reads the note. A campaign item handed back while its `pools.active` is full
    /// stays queued `awaiting_slot` until it takes a freed slot.
    ItemHandedBack {
        item: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        by: Actor,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        awaiting_slot: bool,
    },
    /// The owner retries a failed or blocked item from `step`, on the definition with
    /// `definition_hash`, which the run pins from then on. `reset_counter` is the exhausted
    /// counter that blocked the item, which starts again from zero; `reset_active_time` likewise gives
    /// an item blocked by `budget:active_time` a fresh budget, counting only later attempts, and
    /// `reset_cost` one blocked by `budget:cost_usd`, counting only later requests. A
    /// campaign item retried while its `pools.active` is full stays queued `awaiting_slot` until it
    /// takes a freed slot.
    ItemRetried {
        item: String,
        step: String,
        definition_hash: String,
        by: Actor,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reset_counter: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        reset_active_time: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        reset_cost: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        awaiting_slot: bool,
    },
    /// A retried or handed-back item awaiting a slot takes one that freed and goes on.
    ItemSlotTaken {
        item: String,
    },
    /// The run goes on with the current definition, `definition_hash`, which it pins from then
    /// on: its `items` waited on a step the definition still has with the same id and kind, and
    /// re-arm their wait with it.
    DefinitionAdopted {
        definition_hash: String,
        items: Vec<String>,
    },
    /// The run was started by a `call` step of another automation's item, recorded right after
    /// its claim.
    CalledBy(CallLink),
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArmedWait {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Why the title or detail kept placeholders as written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unrendered: Vec<String>,
    /// The run a `call` attempt started and waits on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<CalledRun>,
    /// The agent out of service an agent attempt waits for, or `github` or `linear` for a
    /// publish attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_out: Option<String>,
    /// Which of its outages it is, when it can have several: the agent's provider or the workspace
    /// whose Linear it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_out_provider: Option<String>,
}

/// The run of another automation a `call` attempt started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalledRun {
    pub automation: String,
    pub run_id: String,
    /// The callee's `output` step when the call started; `None` takes the step that completed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

/// The `call` attempt that started a run: the caller's automation, run, item, step and attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallLink {
    pub automation: String,
    pub run_id: String,
    pub item: String,
    pub step: String,
    pub attempt: u32,
    /// 1 for a run an automation fired otherwise calls, one more for each call nested in it.
    pub depth: u32,
    /// The caller item's title, which the called run's item takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectStatus {
    Executed,
    /// A Test run recorded the effect without executing it.
    Staged,
    /// What the effect asks for already holds, such as a PR for the branch.
    Reconciled,
    /// Nothing to do, such as a task log with the vault disabled.
    Skipped,
    Denied,
    Capped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StepEffect {
    pub effect: String,
    pub status: EffectStatus,
    pub detail: Option<String>,
    pub reference: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunTrigger {
    pub source: RunSource,
    pub trigger_key: String,
    #[serde(default)]
    pub scheduled_for: Option<String>,
    #[serde(default)]
    pub definition_hash: Option<String>,
    #[serde(default)]
    pub test: bool,
    /// The task an app event fired for: runs for one task serialize, and work in it when
    /// `task: existing` names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

/// The schedule slots an `asleep` skip stands for, as UTC RFC 3339 instants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissedSlots {
    pub count: u64,
    pub first: String,
    pub last: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunSource {
    Manual,
    Schedule,
    Event,
    Cli,
    /// A continuous campaign taking the slot an item freed.
    Capacity,
    /// A `call` step of another automation.
    Call,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Skipped,
    /// An event waiting for a slot; `skip_reason` tells which limit it waits on.
    Queued,
    Starting,
    Running,
    Interrupted,
    Completed,
    Failed,
    Canceled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    Asleep,
    AlreadyRunning,
    Capped,
    Deduped,
    Filtered,
    Paused,
    AuthMissing,
    /// The agent the automation needs used up its limit.
    UsageLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    TaskCreateFailed,
    AgentUnavailable,
    SelectorFailed,
    StepFailed,
    StartTimeout,
    Deadline,
    DefinitionChanged,
    /// The app quit, or stopped unexpectedly, while the run was active and it could not resume.
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionResolution {
    Denied,
    Allowed,
}

/// A tool permission, or a question the agent asked the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    #[default]
    Permission,
    Question,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PermissionRequest {
    pub item: String,
    pub step: String,
    pub attempt: u32,
    pub tool: String,
    pub input: Option<serde_json::Value>,
    pub resolution: PermissionResolution,
    pub request_id: Option<String>,
    pub session_id: Option<String>,
    pub kind: RequestKind,
    pub mode: Option<UnattendedMode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Noop,
    Reported,
    NeedsAttention,
    Dispatched,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    Queued,
    Active,
    Waiting,
    Paused,
    Blocked,
    Deferred,
    Completed,
    Failed,
    Canceled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Pending,
    Running,
    Waiting,
    Succeeded,
    Failed,
    Rejected,
    Canceled,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessEnd {
    TurnCompleted,
    Exited,
    Crashed,
    TimedOut,
    Killed,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepOutcome {
    Success,
    Failure,
    Reject,
    Noop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Reject,
    Blocked,
    Defer,
    Noop,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunState {
    pub id: String,
    pub trigger: Option<RunTrigger>,
    /// The variables changed when it was claimed, by name; the others have their default.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: Values,
    /// `concurrency.max_runs` counts the active runs that share it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concurrency_key: Option<String>,
    pub status: RunStatus,
    pub skip_reason: Option<SkipReason>,
    pub missed_slots: Option<MissedSlots>,
    pub failure_reason: Option<FailureReason>,
    pub outcome: Option<RunOutcome>,
    pub claimed_at_ms: Option<u64>,
    pub ended_at_ms: Option<u64>,
    /// When a routine's run last went on after it ended; its deadline counts from then.
    pub reopened_at_ms: Option<u64>,
    /// The definition the latest retry pinned, over the one the run was claimed with.
    pub retried_hash: Option<String>,
    /// The current definition the run's waiting items adopted after it changed, unless a retry
    /// pinned another since.
    pub adopted_hash: Option<String>,
    pub items: Vec<ItemState>,
    pub task_id: Option<String>,
    pub task_error: Option<TaskError>,
    pub selector_error: Option<String>,
    /// The conversation of a `selector.agent` selection pass.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selector_session: Option<SelectorSession>,
    pub permission_requests: Vec<PermissionRequest>,
    /// The `call` attempt that started the run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub called_by: Option<CallLink>,
    /// Time its items spent waiting for an agent out of service, not counting a wait in progress.
    #[serde(skip)]
    pub held_ms: u64,
}

/// The id of a routine's implicit item.
pub const ROUTINE_ITEM: &str = "routine";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SelectorSession {
    pub session_id: String,
    pub conversation_id: Option<String>,
    /// The agent's final reply, and the result read from it once it was valid.
    pub reply: Option<String>,
    pub result: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskError {
    pub message: String,
    pub worktrees: Vec<String>,
}

/// The item a routine's step defined with its result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DefinedItem {
    pub id: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub data: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ItemState {
    pub id: String,
    pub version: String,
    pub title: Option<String>,
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    pub data: serde_json::Map<String, serde_json::Value>,
    pub status: ItemStatus,
    pub phase: Option<String>,
    pub stage: Option<String>,
    pub cause: Option<String>,
    pub counters: BTreeMap<String, u64>,
    pub steps: Vec<StepAttemptState>,
    /// The item's own task, in campaigns.
    pub task_id: Option<String>,
    /// Times the owner continued it with another `cost_usd` budget.
    #[serde(skip_serializing_if = "is_zero")]
    pub cost_resets: u32,
    /// The item a step of a routine defined, which its later steps work on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defined: Option<DefinedItem>,
    /// The step that defined it.
    #[serde(skip)]
    pub defined_by: Option<String>,
    #[serde(skip)]
    pub handed_back: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StepAttemptState {
    pub step: String,
    pub attempt: u32,
    pub status: StepStatus,
    pub process_end: Option<ProcessEnd>,
    pub exit_code: Option<i32>,
    pub outcome: Option<StepOutcome>,
    pub stage: Option<String>,
    pub verdict: Option<Verdict>,
    pub cause: Option<String>,
    pub head: Option<String>,
    pub session_id: Option<String>,
    pub conversation_id: Option<String>,
    pub reply: Option<String>,
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<StepEffect>,
    /// When the attempt last went pending, running or waiting, while it is open.
    pub opened_at_ms: Option<u64>,
    /// Time from each opening to the status that closed it, as the item's budgets charge it.
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait: Option<ArmedWait>,
    /// The payload that resolved a `signal` wait, or an approval's answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<serde_json::Value>,
}

impl RunStatus {
    fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Skipped | Self::Completed | Self::Failed | Self::Canceled
        )
    }
}

impl ItemStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Canceled)
    }
}

fn is_false(flag: &bool) -> bool {
    !flag
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

/// The cause of a retried or handed-back campaign item queued until a slot of `pools.active` frees.
pub const AWAITING_SLOT: &str = "awaiting_slot";

/// An item queued for a slot: it holds one in the count, but nothing drives it yet.
pub fn awaits_slot(item: &ItemState) -> bool {
    item.status == ItemStatus::Queued && item.cause.as_deref() == Some(AWAITING_SLOT)
}

impl StepAttemptState {
    fn agent_is_out(&self) -> bool {
        let agent_out = self.wait.as_ref().and_then(|wait| wait.agent_out.as_ref());
        agent_out.is_some()
    }

    fn waits_for_agent(&self) -> bool {
        self.status == StepStatus::Waiting && self.agent_is_out()
    }

    /// How long the attempt waited for its agent, if it did; that time is none of its own.
    fn stop_waiting_for_agent(&mut self, at_ms: u64) -> u64 {
        if !self.waits_for_agent() {
            return 0;
        }
        self.wait = None;
        let since = self.opened_at_ms.take().unwrap_or(at_ms);
        at_ms.saturating_sub(since)
    }

    /// Keeps the time an attempt ran before it began to wait for its agent.
    fn stop_running(&mut self, at_ms: u64, next: StepStatus) {
        if self.status == StepStatus::Running && next == StepStatus::Waiting && self.agent_is_out()
        {
            let since = self.opened_at_ms.unwrap_or(at_ms);
            self.elapsed_ms += at_ms.saturating_sub(since);
        }
    }

    fn clock(&mut self, at_ms: u64) {
        if self.status.is_terminal() {
            let opened_at_ms = self.opened_at_ms.take().unwrap_or(at_ms);
            self.elapsed_ms += at_ms.saturating_sub(opened_at_ms);
        } else {
            self.opened_at_ms = Some(at_ms);
        }
    }
}

impl ItemState {
    /// Whether the item rests on a step whose agent is out of service. It keeps its status, and
    /// with it its slot, so that a campaign takes no other item meanwhile.
    pub fn waits_for_agent(&self) -> bool {
        self.agent_wait().is_some()
    }

    pub fn goes_on_handed_back(&self) -> bool {
        self.handed_back && matches!(self.status, ItemStatus::Queued | ItemStatus::Active)
    }

    fn agent_wait(&self) -> Option<&StepAttemptState> {
        let on_a_step = matches!(self.status, ItemStatus::Active | ItemStatus::Waiting);
        let latest = self.steps.last().filter(|_| on_a_step)?;
        latest.waits_for_agent().then_some(latest)
    }
}

impl StepStatus {
    fn is_terminal(self) -> bool {
        !matches!(self, Self::Pending | Self::Running | Self::Waiting)
    }
}

/// Parses an `events.jsonl` body. A last line without its newline is an append cut short and
/// is ignored; any other unreadable line is corruption.
pub fn parse_log(body: &str) -> Result<Vec<LoggedEvent>, String> {
    let complete = body.rfind('\n').map_or("", |end| &body[..end]);
    complete
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| {
            serde_json::from_str(line).map_err(|e| format!("line {}: {e}", index + 1))
        })
        .collect()
}

pub fn reduce(id: &str, events: impl IntoIterator<Item = LoggedEvent>) -> RunState {
    let mut run = RunState {
        id: id.to_string(),
        trigger: None,
        variables: Values::new(),
        concurrency_key: None,
        status: RunStatus::Starting,
        skip_reason: None,
        missed_slots: None,
        failure_reason: None,
        outcome: None,
        claimed_at_ms: None,
        ended_at_ms: None,
        reopened_at_ms: None,
        retried_hash: None,
        adopted_hash: None,
        items: Vec::new(),
        task_id: None,
        task_error: None,
        selector_error: None,
        selector_session: None,
        permission_requests: Vec::new(),
        called_by: None,
        held_ms: 0,
    };
    for logged in events {
        run.apply(logged);
    }
    run
}

impl RunState {
    pub fn waits_for_agent(&self) -> bool {
        self.items.iter().any(ItemState::waits_for_agent)
    }

    /// Whether its items go on with the text it kept of the definition it pins once the file
    /// changes: a retry chose it, or an item waits for an agent out of service or goes on handed
    /// back.
    pub fn goes_on_with_kept_definition(&self) -> bool {
        self.retried_hash.is_some()
            || self.waits_for_agent()
            || self.items.iter().any(ItemState::goes_on_handed_back)
    }

    /// Time its items spent waiting for an agent out of service, which its deadline leaves out.
    pub fn held_ms_at(&self, now_ms: u64) -> u64 {
        let waits = self.items.iter().filter_map(ItemState::agent_wait);
        let since = waits.filter_map(|attempt| attempt.opened_at_ms).min();
        self.held_ms + since.map_or(0, |since| now_ms.saturating_sub(since))
    }

    /// When its deadline counts from: a reopened run, from when it went on.
    pub fn started_at_ms(&self) -> Option<u64> {
        self.reopened_at_ms.or(self.claimed_at_ms)
    }

    /// The runs its `call` steps started.
    pub fn called_runs(&self) -> impl Iterator<Item = &CalledRun> {
        let attempts = self.items.iter().flat_map(|item| &item.steps);
        attempts.filter_map(|attempt| attempt.wait.as_ref()?.call.as_ref())
    }

    fn apply(&mut self, LoggedEvent { at_ms, event }: LoggedEvent) {
        match event {
            RunEvent::Claimed {
                trigger,
                variables,
                concurrency_key,
            } => {
                if self.trigger.is_none() || self.status == RunStatus::Queued {
                    self.status = RunStatus::Starting;
                    self.skip_reason = None;
                    self.variables = variables;
                    self.concurrency_key = concurrency_key;
                    self.trigger = Some(trigger);
                    self.claimed_at_ms = Some(at_ms);
                }
            }
            RunEvent::Started => self.transition(&[RunStatus::Starting], RunStatus::Running),
            RunEvent::Interrupted => self.transition(
                &[RunStatus::Starting, RunStatus::Running],
                RunStatus::Interrupted,
            ),
            RunEvent::Resumed => self.transition(&[RunStatus::Interrupted], RunStatus::Running),
            RunEvent::Reopened => self.reopen(at_ms),
            RunEvent::Skipped {
                reason,
                queued: true,
                ..
            } => {
                self.transition(&[RunStatus::Starting], RunStatus::Queued);
                self.skip_reason = Some(reason);
            }
            RunEvent::Skipped { reason, missed, .. } => {
                if self.end(at_ms, RunStatus::Skipped) {
                    self.skip_reason = Some(reason);
                    self.missed_slots = missed;
                }
            }
            RunEvent::Completed { outcome } => {
                if self.end(at_ms, RunStatus::Completed) {
                    self.outcome = Some(outcome);
                }
            }
            RunEvent::Failed { reason } => {
                if self.end(at_ms, RunStatus::Failed) {
                    self.failure_reason = Some(reason);
                }
            }
            RunEvent::Canceled => {
                self.end(at_ms, RunStatus::Canceled);
            }
            RunEvent::ItemCreated {
                item,
                version,
                title,
                data,
            } => self.create_item(item, version, title, data),
            RunEvent::ItemDefined {
                item,
                step,
                defined,
                ..
            } => {
                if let Some(item) = self.open_item(&item) {
                    item.defined = Some(defined);
                    item.defined_by = Some(step);
                }
            }
            RunEvent::ItemStatus {
                item,
                status,
                phase,
                stage,
                cause,
                counter,
            } => {
                if let Some(item) = self.open_item(&item) {
                    item.status = status;
                    item.phase = phase;
                    item.stage = stage;
                    item.cause = cause;
                    if let Some(counter) = counter {
                        *item.counters.entry(counter).or_default() += 1;
                    }
                }
            }
            RunEvent::StepStatus {
                item,
                step,
                attempt,
                status,
                process_end,
                exit_code,
                outcome,
                stage,
                verdict,
                cause,
                head,
            } => {
                let mut held_ms = 0;
                if outcome == Some(StepOutcome::Noop) {
                    self.forget_defined(&item, &step);
                }
                if let Some(attempt) = self
                    .open_item(&item)
                    .and_then(|item| item.open_attempt(step, attempt))
                {
                    held_ms = attempt.stop_waiting_for_agent(at_ms);
                    attempt.stop_running(at_ms, status);
                    attempt.status = status;
                    attempt.process_end = process_end;
                    attempt.exit_code = exit_code;
                    attempt.outcome = outcome;
                    attempt.stage = stage;
                    attempt.verdict = verdict;
                    attempt.cause = cause;
                    attempt.head = head;
                    attempt.clock(at_ms);
                }
                self.held_ms += held_ms;
            }
            RunEvent::TaskResolved {
                task_id,
                item: None,
                ..
            } => self.task_id = Some(task_id),
            RunEvent::TaskResolved {
                task_id,
                item: Some(item),
                ..
            } => {
                if let Some(item) = self.open_item(&item) {
                    item.task_id = Some(task_id);
                }
            }
            RunEvent::TaskFailed {
                message,
                worktrees,
                item: None,
            } => self.task_error = Some(TaskError { message, worktrees }),
            RunEvent::SelectorFailed { message } => self.selector_error = Some(message),
            RunEvent::SessionStarted {
                item,
                session_id,
                conversation_id,
                ..
            } if item == SELECTION_ITEM => {
                self.selector_session = Some(SelectorSession {
                    session_id,
                    conversation_id,
                    reply: None,
                    result: None,
                })
            }
            RunEvent::StepOutput {
                item,
                reply,
                result,
                ..
            } if item == SELECTION_ITEM => {
                if let Some(session) = &mut self.selector_session {
                    session.reply = reply;
                    session.result = result;
                }
            }
            RunEvent::SessionStarted {
                item,
                step,
                attempt,
                session_id,
                conversation_id,
            } => {
                if let Some(attempt) = self
                    .open_item(&item)
                    .and_then(|item| item.open_attempt(step, attempt))
                {
                    attempt.session_id = Some(session_id);
                    attempt.conversation_id = conversation_id;
                }
            }
            RunEvent::StepOutput {
                item,
                step,
                attempt,
                reply,
                result,
            } => {
                if let Some(attempt) = self
                    .open_item(&item)
                    .and_then(|item| item.open_attempt(step, attempt))
                {
                    attempt.reply = reply;
                    attempt.result = result;
                }
            }
            RunEvent::PermissionRequested {
                item,
                step,
                attempt,
                tool,
                input,
                resolution,
                request_id,
                session_id,
                kind,
                mode,
            } => self.permission_requests.push(PermissionRequest {
                item,
                step,
                attempt,
                tool,
                input,
                resolution,
                request_id,
                session_id,
                kind,
                mode,
            }),
            RunEvent::EffectRecorded {
                item,
                step,
                attempt,
                effect,
                status,
                detail,
                reference,
                warnings,
                ..
            } => {
                if let Some(attempt) = self
                    .open_item(&item)
                    .and_then(|item| item.open_attempt(step, attempt))
                {
                    attempt.effects.push(StepEffect {
                        effect,
                        status,
                        detail,
                        reference,
                        warnings,
                    });
                }
            }
            RunEvent::WaitArmed {
                item,
                step,
                attempt,
                wait,
            } => {
                if let Some(attempt) = self
                    .open_item(&item)
                    .and_then(|item| item.open_attempt(step, attempt))
                {
                    attempt.wait = Some(wait);
                }
            }
            RunEvent::StepSignaled {
                item,
                step,
                attempt,
                payload,
                ..
            } => {
                if let Some(attempt) = self
                    .open_item(&item)
                    .and_then(|item| item.open_attempt(step, attempt))
                {
                    attempt.signal = Some(payload);
                }
            }
            RunEvent::ItemHandedBack {
                item,
                awaiting_slot,
                ..
            } => {
                if let Some(item) = self.open_item(&item) {
                    item.handed_back = true;
                    item.status = ItemStatus::Queued;
                    item.cause = awaiting_slot.then(|| AWAITING_SLOT.to_string());
                }
            }
            RunEvent::ItemRetried {
                item,
                step,
                definition_hash,
                reset_counter,
                reset_cost,
                awaiting_slot,
                ..
            } => {
                if let Some(item) = self.items.iter_mut().find(|state| state.id == item) {
                    item.status = ItemStatus::Queued;
                    item.phase = Some(step);
                    item.cause = awaiting_slot.then(|| AWAITING_SLOT.to_string());
                    if let Some(counter) = reset_counter {
                        item.counters.remove(&counter);
                    }
                    item.cost_resets += u32::from(reset_cost);
                    self.retried_hash = Some(definition_hash);
                    self.adopted_hash = None;
                }
            }
            RunEvent::DefinitionAdopted {
                definition_hash, ..
            } => {
                self.retried_hash = None;
                self.adopted_hash = Some(definition_hash);
            }
            RunEvent::CalledBy(link) => self.called_by = Some(link),
            RunEvent::ItemSlotTaken { item } => {
                if let Some(item) = self.open_item(&item).filter(|item| awaits_slot(item)) {
                    item.cause = None;
                }
            }
            RunEvent::CandidateSkipped { .. }
            | RunEvent::ItemInterrupted { .. }
            | RunEvent::TaskFailed { item: Some(_), .. }
            | RunEvent::StepReceipt { .. }
            | RunEvent::Unknown => {}
        }
    }

    fn reopen(&mut self, at_ms: u64) {
        if matches!(self.status, RunStatus::Completed | RunStatus::Failed) {
            self.status = RunStatus::Running;
            self.outcome = None;
            self.failure_reason = None;
            self.ended_at_ms = None;
            self.reopened_at_ms = Some(at_ms);
            self.held_ms = 0;
        }
    }

    /// Whether the run is a routine's, by its implicit item. A campaign's run stays one after its
    /// automation becomes a routine.
    pub fn is_routine(&self) -> bool {
        matches!(self.items.as_slice(), [item] if item.id == ROUTINE_ITEM)
    }

    /// The definition the run drives its items with now.
    pub fn pinned_hash(&self) -> Option<&str> {
        self.retried_hash
            .as_deref()
            .or(self.adopted_hash.as_deref())
            .or_else(|| self.trigger.as_ref()?.definition_hash.as_deref())
    }

    fn transition(&mut self, from: &[RunStatus], to: RunStatus) {
        if from.contains(&self.status) {
            self.status = to;
        }
    }

    fn end(&mut self, at_ms: u64, status: RunStatus) -> bool {
        if self.status.is_terminal() {
            return false;
        }
        self.status = status;
        self.ended_at_ms = Some(at_ms);
        true
    }

    /// A retried step that chooses the item again and finds none leaves the run without the item
    /// it had.
    fn forget_defined(&mut self, item: &str, step: &str) {
        let item = self.open_item(item);
        if let Some(item) = item.filter(|item| item.defined_by.as_deref() == Some(step)) {
            item.defined = None;
            item.defined_by = None;
        }
    }

    fn create_item(
        &mut self,
        id: String,
        version: String,
        title: Option<String>,
        data: serde_json::Map<String, serde_json::Value>,
    ) {
        if self.items.iter().any(|item| item.id == id) {
            return;
        }
        self.items.push(ItemState {
            id,
            version,
            title,
            data,
            status: ItemStatus::Queued,
            phase: None,
            stage: None,
            cause: None,
            counters: BTreeMap::new(),
            steps: Vec::new(),
            task_id: None,
            cost_resets: 0,
            defined: None,
            defined_by: None,
            handed_back: false,
        });
    }

    fn open_item(&mut self, id: &str) -> Option<&mut ItemState> {
        self.items
            .iter_mut()
            .find(|item| item.id == id)
            .filter(|item| !item.status.is_terminal())
    }
}

impl ItemState {
    fn open_attempt(&mut self, step: String, attempt: u32) -> Option<&mut StepAttemptState> {
        let index = match self
            .steps
            .iter()
            .position(|existing| existing.step == step && existing.attempt == attempt)
        {
            Some(index) => index,
            None => {
                self.steps.push(StepAttemptState {
                    step,
                    attempt,
                    status: StepStatus::Pending,
                    process_end: None,
                    exit_code: None,
                    outcome: None,
                    stage: None,
                    verdict: None,
                    cause: None,
                    head: None,
                    session_id: None,
                    conversation_id: None,
                    reply: None,
                    result: None,
                    effects: Vec::new(),
                    opened_at_ms: None,
                    elapsed_ms: 0,
                    wait: None,
                    signal: None,
                });
                self.steps.len() - 1
            }
        };
        Some(&mut self.steps[index]).filter(|attempt| !attempt.status.is_terminal())
    }
}
