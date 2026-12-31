//! Loads the `AUTOMATION.md` definitions of the automations directory and validates them against
//! the spec in `docs/automations.md`. Every read goes to disk, so callers see edits on their next
//! call. A definition with errors is still listed, with its errors and without a definition.

mod call;
mod circleci_trigger;
mod defined_item;
pub mod edit;
mod fields;
mod github_trigger;
mod item_source;
mod linear_trigger;
pub mod migrate;
mod slack_trigger;
mod step_outputs;
mod validate;
pub mod variables;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, Runtime};

use crate::agent_catalog::AgentCatalog;
use crate::store::{Archived, RunStore};
pub use circleci_trigger::{CircleciEventKind, CircleciEventTrigger, OWNER as CIRCLECI_OWNER};
use fields::{is_automation_name, Report};
pub use github_trigger::{GithubEventKind, GithubEventTrigger, OWNER as GITHUB_OWNER};
pub use item_source::{
    AgentSource, FileSource, GithubSource, GithubVersion, ItemSource, LinearSource,
};
pub use slack_trigger::{SlackEventKind, SlackEventTrigger, SlackReactor, SlackThread};
use variables::Variable;
use wtm_base::agents::permission::{Grant, UnattendedPolicy};
use wtm_base::agents::AgentDescriptor;
use wtm_base::app_data::AppData;
use wtm_base::service::Service;

const DEFINITION_FILE: &str = "AUTOMATION.md";
const DIRECTORY_PREFERENCE: &str = "automationsDir";
const DEFAULT_DIRECTORY: &str = ".worktreemanager/automations";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueKind {
    Read,
    Frontmatter,
    Schema,
    Missing,
    UnknownField,
    Invalid,
    Unsupported,
    UnknownAgent,
    Capability,
    UnknownWorkspace,
    UnknownRepo,
    AgentNotInstalled,
    Deprecated,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DefinitionIssue {
    /// The `AUTOMATION.md` the issue was found in.
    pub path: String,
    /// Field path inside the frontmatter, such as `steps[2].on_fail.goto`.
    pub field: String,
    pub kind: IssueKind,
    pub message: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationEntry {
    /// The folder name, which a valid definition repeats as its `name`.
    pub name: String,
    pub path: String,
    /// `None` exactly when `errors` is not empty.
    pub definition: Option<AutomationDefinition>,
    pub errors: Vec<DefinitionIssue>,
    pub warnings: Vec<DefinitionIssue>,
    /// Whether it was migrated from a campaign it can go back to.
    pub was_campaign: bool,
    /// Read from the run store by the commands that list automations for the owner.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<Archived>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationDefinition {
    pub schema: u64,
    pub name: String,
    pub description: Option<String>,
    pub trigger: Trigger,
    pub concurrency: Concurrency,
    pub target: Target,
    pub steps: Vec<Step>,
    /// Present in campaigns.
    pub selector: Option<SelectorSettings>,
    pub tracker: Option<Tracker>,
    pub pools: Pools,
    pub budgets: Budgets,
    pub authorization: Authorization,
    pub report: ReportPolicy,
    pub completion: Completion,
    /// Present when other automations may call it, with the inputs a call passes.
    pub inputs: Option<BTreeMap<String, Input>>,
    /// The step whose output a call gets; `None` is the step that completed the run.
    pub output: Option<String>,
    /// Values the owner changes without editing the file, by name.
    pub variables: BTreeMap<String, Variable>,
    /// The variable each limit takes its value from, by field; the limit holds its default.
    pub limit_variables: BTreeMap<String, String>,
    /// The Markdown body, included in every agent step prompt.
    pub instructions: String,
    /// SHA-256 of the file, pinned by every run.
    pub hash: String,
    /// The automation folder, which `scripts/…` and `schemas/…` paths are relative to.
    #[serde(skip)]
    pub folder: PathBuf,
}

/// An input a callable automation declares; a call that omits a required one is invalid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Input {
    pub required: bool,
    pub description: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectorSettings {
    pub source: ItemSource,
    /// Bounds `selector.run` only.
    pub timeout_secs: u64,
    /// `None` is up to `pools.active`.
    pub max_new_items: Option<u64>,
    pub exclusive_on: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Trigger {
    pub manual: bool,
    pub schedule: Option<Schedule>,
    pub events: Vec<EventTrigger>,
    pub linear_events: Vec<LinearEventTrigger>,
    pub github_events: Vec<GithubEventTrigger>,
    pub circleci_events: Vec<CircleciEventTrigger>,
    pub slack_events: Vec<SlackEventTrigger>,
    pub cli: bool,
    /// Routines only: a run that ends and frees a `concurrency` slot starts another.
    pub capacity: bool,
}

impl Trigger {
    /// The types of the events of `service` that fire the automation.
    pub fn event_types(&self, service: Service) -> Vec<&'static str> {
        match service {
            Service::Linear => self.linear_events.iter().map(|on| on.kind.name()).collect(),
            Service::Github => self.github_events.iter().map(|on| on.kind.name()).collect(),
            Service::Circleci => self
                .circleci_events
                .iter()
                .map(|on| on.kind.name())
                .collect(),
            Service::Slack => self.slack_events.iter().map(|on| on.kind.name()).collect(),
        }
    }
}

/// An app event that fires the automation when every condition matches.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventTrigger {
    #[serde(rename = "type")]
    pub kind: AppEventKind,
    /// Resolved from the workspace name or id.
    pub workspace_id: Option<String>,
    /// Only for `agent.*` events.
    pub agent: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppEventKind {
    #[serde(rename = "task.created")]
    TaskCreated,
    #[serde(rename = "task.deleted")]
    TaskDeleted,
    #[serde(rename = "agent.done")]
    AgentDone,
    #[serde(rename = "agent.waiting")]
    AgentWaiting,
    #[serde(rename = "pr.merged")]
    PrMerged,
    #[serde(rename = "pr.closed")]
    PrClosed,
    #[serde(rename = "pr.reopened")]
    PrReopened,
    #[serde(rename = "pr.ready")]
    PrReady,
    #[serde(rename = "pr.checks_passed")]
    PrChecksPassed,
    #[serde(rename = "pr.checks_failed")]
    PrChecksFailed,
    #[serde(rename = "pr.approved")]
    PrApproved,
    #[serde(rename = "pr.changes_requested")]
    PrChangesRequested,
}

pub const APP_EVENT_KINDS: [(&str, AppEventKind); 12] = [
    ("task.created", AppEventKind::TaskCreated),
    ("task.deleted", AppEventKind::TaskDeleted),
    ("agent.done", AppEventKind::AgentDone),
    ("agent.waiting", AppEventKind::AgentWaiting),
    ("pr.merged", AppEventKind::PrMerged),
    ("pr.closed", AppEventKind::PrClosed),
    ("pr.reopened", AppEventKind::PrReopened),
    ("pr.ready", AppEventKind::PrReady),
    ("pr.checks_passed", AppEventKind::PrChecksPassed),
    ("pr.checks_failed", AppEventKind::PrChecksFailed),
    ("pr.approved", AppEventKind::PrApproved),
    ("pr.changes_requested", AppEventKind::PrChangesRequested),
];

impl AppEventKind {
    pub fn name(self) -> &'static str {
        APP_EVENT_KINDS
            .iter()
            .find(|(_, kind)| *kind == self)
            .map_or("", |(name, _)| name)
    }

    pub fn is_agent(self) -> bool {
        matches!(self, Self::AgentDone | Self::AgentWaiting)
    }

    pub fn is_pr(self) -> bool {
        self.name().starts_with("pr.")
    }
}

/// A Linear issue change that fires the automation when every condition matches. The issues are
/// read with the Linear key of the target workspace.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinearEventTrigger {
    #[serde(rename = "type")]
    pub kind: LinearEventKind,
    /// A team key or name.
    pub team: Option<String>,
    /// A label name; for `issue.label_added`, one of the labels added.
    pub label: Option<String>,
    /// An email, name or display name, or `me` for the owner of the key.
    pub assignee: Option<String>,
    /// Only for `issue.state_changed`: the state the issue entered.
    pub state: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinearEventKind {
    #[serde(rename = "issue.created")]
    Created,
    #[serde(rename = "issue.label_added")]
    LabelAdded,
    #[serde(rename = "issue.state_changed")]
    StateChanged,
}

pub const LINEAR_EVENT_KINDS: [(&str, LinearEventKind); 3] = [
    ("issue.created", LinearEventKind::Created),
    ("issue.label_added", LinearEventKind::LabelAdded),
    ("issue.state_changed", LinearEventKind::StateChanged),
];

impl LinearEventKind {
    pub fn name(self) -> &'static str {
        LINEAR_EVENT_KINDS
            .iter()
            .find(|(_, kind)| *kind == self)
            .map_or("", |(name, _)| name)
    }

    /// The `<event>` of `issue:<id>:<event>:<at>` trigger keys.
    pub fn action(self) -> &'static str {
        self.name().trim_start_matches("issue.")
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    pub cron: String,
    pub tz: String,
    pub catch_up: CatchUp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CatchUp {
    Latest,
    Skip,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Concurrency {
    /// `None` takes the default of the run's trigger and target.
    pub key: Option<String>,
    pub max_runs: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub workspace_id: String,
    pub repos: Vec<TargetRepo>,
    pub task: TaskMode,
    pub existing_task: Option<String>,
    /// `None` for `existing`, whose task keeps its branch, for `none`, which has no task, and for
    /// `per-item` tasks of a tracked campaign, which work on the tracker issue's branch.
    pub branch: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetRepo {
    pub id: String,
    pub name: String,
    /// `None` starts from `origin/<default branch>`.
    pub base: Option<String>,
    /// The repository's main checkout, which selectors read as `WTM_BASE_<REPO>`.
    #[serde(skip)]
    pub local_path: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskMode {
    PerRun,
    PerItem,
    Existing,
    /// Items get no task: their steps work in a scratch directory of the run.
    None,
}

/// Whether a step works in the item's task or in the item's scratch directory of the run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepTask {
    #[default]
    Item,
    None,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub id: String,
    pub label: String,
    /// `None` goes to the following step; the last step's success completes the item.
    pub next: Option<String>,
    pub on_fail: Transition,
    pub on_noop: OnNoop,
    pub timeout_secs: Option<u64>,
    pub capacity: Capacity,
    /// Lease pools held for each attempt.
    pub uses: Vec<String>,
    pub task: StepTask,
    pub kind: StepKind,
    /// A routine's step whose result defines the item the later steps work on.
    pub defines_item: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Capacity {
    Hold,
    Release,
}

/// Where a `noop` attempt goes: on as a success, or to the item's completion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OnNoop {
    #[default]
    Continue,
    Complete,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Transition {
    Fail,
    Block,
    Defer,
    Continue,
    Goto {
        step: String,
        max: Option<GotoLimit>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GotoLimit {
    Count(u64),
    Budget(String),
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Agent(AgentStep),
    Command(CommandStep),
    Wait(WaitStep),
    Approval(ApprovalStep),
    /// Side effects the engine runs in order on the owner's behalf.
    Publish(Vec<Effect>),
    /// Runs another automation in the item's task and waits for its output.
    Call(CallStep),
    /// Takes the item a routine's later steps work on from a queue.
    Select(SelectStep),
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectStep {
    pub source: ItemSource,
    /// Keys of the item's `data` whose values no two items in progress share.
    pub exclusive_on: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallStep {
    pub automation: String,
    /// Template of each input, by name.
    pub inputs: BTreeMap<String, String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStep {
    /// The top-level agent with this step's overrides applied.
    pub agent: AgentSettings,
    pub skill: Option<String>,
    pub prompt: Option<String>,
    pub fresh_session: bool,
    pub readonly: bool,
    pub result: Option<ResultSchema>,
    /// `None` follows `on_fail`.
    pub on_reject: Option<Transition>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSettings {
    pub id: String,
    pub model: String,
    pub effort: Option<String>,
    /// v1 runs agent steps unattended only.
    pub permission: UnattendedPolicy,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultSchema {
    Verdict,
    /// Path of a JSON schema relative to the automation folder.
    Custom(String),
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandStep {
    pub command: Vec<String>,
    /// Id of the target repository whose worktree the command runs in.
    pub repo: String,
    pub env: BTreeMap<String, String>,
    pub bind: Option<Bind>,
    pub after: Vec<Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Bind {
    GitFingerprint,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitStep {
    DurationSecs(u64),
    /// An RFC 3339 instant.
    Until(String),
    Signal(String),
    /// Decided by the named watcher with the rest of the condition as its params.
    Event {
        watcher: String,
        params: Map<String, Value>,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalStep {
    pub title: String,
    pub detail: Option<String>,
    pub params: Map<String, Value>,
    pub default: Option<ApprovalDefault>,
    /// `None` follows `on_fail`.
    pub on_reject: Option<Transition>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDefault {
    Approve,
    Reject,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "effect")]
pub enum Effect {
    #[serde(rename = "git.push")]
    GitPush {
        repo: String,
        /// Forces over a commit the item pushed, with `--force-with-lease`; never a bare force.
        #[serde(rename = "forceWithLease")]
        force_with_lease: bool,
    },
    #[serde(rename = "github.pr_create")]
    PrCreate(PullRequestEffect),
    #[serde(rename = "github.pr_update")]
    PrUpdate(PullRequestEffect),
    #[serde(rename = "github.pr_comment")]
    PrComment { repo: String, body: String },
    #[serde(rename = "github.pr_ready")]
    PrReady { repo: String },
    #[serde(rename = "linear.upsert")]
    LinearUpsert(LinearOverrides),
    #[serde(rename = "linear.state")]
    LinearState { state: String },
    #[serde(rename = "wtm.task_create")]
    TaskCreate(TaskCreateEffect),
    #[serde(rename = "wtm.task_log")]
    TaskLog { entry: String },
    #[serde(rename = "wtm.task_delete_clean")]
    TaskDeleteClean,
    #[serde(rename = "wtm.chat_open")]
    ChatOpen(ChatOpenEffect),
}

/// Every `publish` effect and the verb its cap counts.
pub const EFFECT_VERBS: [(&str, Verb); 11] = [
    ("git.push", Verb::Push),
    ("github.pr_create", Verb::PrCreate),
    ("github.pr_update", Verb::PrUpdate),
    ("github.pr_comment", Verb::PrComment),
    ("github.pr_ready", Verb::PrReady),
    ("linear.upsert", Verb::LinearWrite),
    ("linear.state", Verb::LinearWrite),
    ("wtm.task_create", Verb::TaskCreate),
    ("wtm.task_log", Verb::TaskLog),
    ("wtm.task_delete_clean", Verb::TaskDelete),
    ("wtm.chat_open", Verb::ChatOpen),
];

impl Effect {
    pub fn name(&self) -> &'static str {
        match self {
            Self::GitPush { .. } => "git.push",
            Self::PrCreate(_) => "github.pr_create",
            Self::PrUpdate(_) => "github.pr_update",
            Self::PrComment { .. } => "github.pr_comment",
            Self::PrReady { .. } => "github.pr_ready",
            Self::LinearUpsert(_) => "linear.upsert",
            Self::LinearState { .. } => "linear.state",
            Self::TaskCreate(_) => "wtm.task_create",
            Self::TaskLog { .. } => "wtm.task_log",
            Self::TaskDeleteClean => "wtm.task_delete_clean",
            Self::ChatOpen(_) => "wtm.chat_open",
        }
    }

    pub fn verb(&self) -> Verb {
        match self {
            Self::GitPush { .. } => Verb::Push,
            Self::PrCreate(_) => Verb::PrCreate,
            Self::PrUpdate(_) => Verb::PrUpdate,
            Self::PrComment { .. } => Verb::PrComment,
            Self::PrReady { .. } => Verb::PrReady,
            Self::LinearUpsert(_) | Self::LinearState { .. } => Verb::LinearWrite,
            Self::TaskCreate(_) => Verb::TaskCreate,
            Self::TaskLog { .. } => Verb::TaskLog,
            Self::TaskDeleteClean => Verb::TaskDelete,
            Self::ChatOpen(_) => Verb::ChatOpen,
        }
    }

    /// Every verb the effect needs allowed: its own, and `force_push` for a forced push.
    pub fn verbs(&self) -> Vec<Verb> {
        match self {
            Self::GitPush {
                force_with_lease: true,
                ..
            } => vec![Verb::Push, Verb::ForcePush],
            _ => vec![self.verb()],
        }
    }
}

/// `github.pr_create` and `github.pr_update`; `None` keeps what the PR has, or the default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestEffect {
    /// Id of the target repository whose worktree's branch the PR is for.
    pub repo: String,
    pub title: Option<String>,
    /// Path relative to the automation folder; `None` uses the repository's template.
    pub body_template: Option<String>,
    pub lang: Option<String>,
    pub draft: Option<bool>,
    pub assignee: Option<String>,
}

/// `wtm.chat_open`: a chat in the item's task, opened as if the owner typed `message` in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatOpenEffect {
    pub agent: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Template of the conversation's name.
    pub name: Option<String>,
    /// Template of the message.
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub with_template: Option<bool>,
}

/// `wtm.task_create`: templates of what the task works on, rendered when the effect runs. Without
/// them it is the item's branch and repositories in the target workspace; without `branch` or an
/// item's task, the branch Linear suggests for `linear_issue`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCreateEffect {
    /// A workspace name or id; `repos` is then required.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Repository names or ids; each may render a JSON array of them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    /// Used exactly as rendered: no owner prefix and no suffix when it is taken.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Repositories whose worktree checks out `origin/<branch>` instead of a new branch.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub from_remote: Vec<String>,
    /// A Linear issue identifier; rendering it empty links none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linear_issue: Option<String>,
}

/// `linear.upsert` overrides of the `tracker.linear` fields.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinearOverrides {
    pub team: Option<String>,
    pub project: Option<String>,
    pub assignee: Option<String>,
    pub labels: Option<Vec<String>>,
    pub milestone: Option<String>,
    pub title: Option<String>,
    pub marker: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tracker {
    pub linear: LinearTracker,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinearTracker {
    pub team: String,
    pub project: Option<String>,
    pub assignee: String,
    /// Label name templates.
    pub labels: Vec<String>,
    /// Template of a milestone name in `project`.
    pub milestone: Option<String>,
    pub title: String,
    pub marker: String,
    pub states: BTreeMap<String, String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pools {
    pub active: u64,
    pub open_prs: u64,
    /// Global lease pools: the most leases of each this automation holds at once.
    pub leases: BTreeMap<String, u64>,
    /// Valued lease pools: the values this automation may lease and how long a lease is held.
    pub valued: BTreeMap<String, ValuedPool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValuedPool {
    pub values: Vec<String>,
    pub hold: LeaseHold,
}

/// How long an item keeps a lease it took for a step that `uses` the pool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseHold {
    /// For the attempt.
    #[default]
    Step,
    /// Until the item reaches a step that releases capacity, or rests.
    Active,
    /// Until the item rests or ends.
    Item,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Budgets {
    pub active_time_secs: u64,
    pub repair_rounds: u64,
    pub wait_per_head_secs: u64,
    pub run_deadline_secs: u64,
    /// Estimated US dollars the item's agent steps may cost; `None` sets no limit.
    pub cost_usd: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verb {
    Commit,
    Push,
    ForcePush,
    PrCreate,
    PrUpdate,
    PrComment,
    PrReply,
    PrReady,
    LinearWrite,
    TaskCreate,
    TaskDelete,
    TaskLog,
    ChatOpen,
}

impl Verb {
    pub const ALL: [Verb; 13] = [
        Self::Commit,
        Self::Push,
        Self::ForcePush,
        Self::PrCreate,
        Self::PrUpdate,
        Self::PrComment,
        Self::PrReply,
        Self::PrReady,
        Self::LinearWrite,
        Self::TaskCreate,
        Self::TaskDelete,
        Self::TaskLog,
        Self::ChatOpen,
    ];

    /// The grant agent steps receive for the verb; engine-only verbs have none.
    pub const fn grant(self) -> Option<Grant> {
        match self {
            Self::Commit => Some(Grant::Commit),
            Self::Push => Some(Grant::Push),
            Self::PrCreate => Some(Grant::PrCreate),
            Self::PrUpdate => Some(Grant::PrUpdate),
            Self::PrComment => Some(Grant::PrComment),
            Self::PrReply => Some(Grant::PrReply),
            Self::PrReady => Some(Grant::PrReady),
            Self::ForcePush
            | Self::LinearWrite
            | Self::TaskCreate
            | Self::TaskDelete
            | Self::TaskLog
            | Self::ChatOpen => None,
        }
    }

    /// The verb of the effect the run log and definitions call `name`.
    pub fn of_effect(name: &str) -> Option<Self> {
        EFFECT_VERBS
            .iter()
            .find(|(effect, _)| *effect == name)
            .map(|(_, verb)| *verb)
    }

    /// The name definitions use.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Push => "push",
            Self::ForcePush => "force_push",
            Self::PrCreate => "pr_create",
            Self::PrUpdate => "pr_update",
            Self::PrComment => "pr_comment",
            Self::PrReply => "pr_reply",
            Self::PrReady => "pr_ready",
            Self::LinearWrite => "linear_write",
            Self::TaskCreate => "task_create",
            Self::TaskDelete => "task_delete",
            Self::TaskLog => "task_log",
            Self::ChatOpen => "chat_open",
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Authorization {
    pub allow: Vec<Verb>,
    pub deny: Vec<Verb>,
    /// Verbs without an entry are capped at 20 effects per item.
    pub caps: BTreeMap<Verb, u64>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportPolicy {
    pub inbox: InboxPolicy,
    pub archive_noop: bool,
    pub notify: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxPolicy {
    Always,
    OnFindings,
    OnFailure,
    Never,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Completion {
    pub selector_empty: bool,
    pub stop_after: Option<StopAfter>,
    pub max_runs: Option<u64>,
}

impl Completion {
    /// Whether it ends the automation at an instant, after a duration or after a number of runs.
    pub fn has_limits(&self) -> bool {
        self.stop_after.is_some() || self.max_runs.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopAfter {
    /// An RFC 3339 instant.
    Instant(String),
    /// Counted from when the automation was first enabled, or resumed after reaching a limit.
    DurationSecs(u64),
}

#[derive(Clone, Debug, Deserialize)]
pub struct WorkspaceRef {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub repos: Vec<RepoRef>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RepoRef {
    pub id: String,
    pub name: String,
    #[serde(default, rename = "localPath")]
    pub local_path: Option<String>,
}

/// What a definition is validated against besides its own folder.
pub struct Environment {
    pub agents: Vec<AgentDescriptor>,
    pub workspaces: Vec<WorkspaceRef>,
    /// Start of the window checked for schedule slots closer than the minimum interval.
    pub now: Timestamp,
}

pub fn load_directory(dir: &Path, env: &Environment) -> Result<Vec<AutomationEntry>, String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("Could not read {}: {error}", dir.display())),
    };
    let mut folders: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|folder| folder.join(DEFINITION_FILE).is_file())
        .collect();
    folders.sort();
    Ok(folders
        .iter()
        .map(|folder| load_automation(folder, env))
        .collect())
}

pub fn load_named(dir: &Path, name: &str, env: &Environment) -> Result<AutomationEntry, String> {
    let folder = dir.join(name);
    if !is_automation_name(name) || !folder.join(DEFINITION_FILE).is_file() {
        return Err(format!("No automation named {name}"));
    }
    Ok(load_automation(&folder, env))
}

/// `text`, a definition of `name` a run kept, read with the folder and environment of now.
pub fn parse_kept(
    dir: &Path,
    name: &str,
    env: &Environment,
    text: &str,
) -> Option<AutomationDefinition> {
    let folder = dir.join(name);
    let mut report = Report::new(folder.join(DEFINITION_FILE).display().to_string());
    let definition = parse_definition(&mut report, &folder, name, env, text)?;
    report.errors.is_empty().then_some(definition)
}

/// The file's text while it still has the definition's hash.
pub fn source_text(definition: &AutomationDefinition) -> Option<String> {
    let text = fs::read_to_string(definition.folder.join(DEFINITION_FILE)).ok()?;
    (format!("{:x}", Sha256::digest(text.as_bytes())) == definition.hash).then_some(text)
}

fn load_automation(folder: &Path, env: &Environment) -> AutomationEntry {
    let name = folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let path = folder.join(DEFINITION_FILE).display().to_string();
    let mut report = Report::new(path.clone());
    let definition = match fs::read_to_string(folder.join(DEFINITION_FILE)) {
        Ok(text) => parse_definition(&mut report, folder, &name, env, &text),
        Err(error) => {
            report.error(IssueKind::Read, "", error.to_string());
            None
        }
    };
    let is_campaign = definition
        .as_ref()
        .is_some_and(|definition| definition.selector.is_some());
    AutomationEntry {
        was_campaign: !is_campaign && folder.join(migrate::CAMPAIGN_FILE).is_file(),
        name,
        path,
        definition,
        errors: report.errors,
        warnings: report.warnings,
        archived: None,
    }
}

fn parse_definition(
    report: &mut Report,
    folder: &Path,
    folder_name: &str,
    env: &Environment,
    text: &str,
) -> Option<AutomationDefinition> {
    let Some((frontmatter, body)) = split_frontmatter(text) else {
        report.error(
            IssueKind::Frontmatter,
            "",
            "must start with a YAML frontmatter block delimited by --- lines",
        );
        return None;
    };
    let frontmatter = match serde_norway::from_str::<Value>(frontmatter) {
        Ok(value @ Value::Object(_)) => value,
        Ok(_) => {
            report.error(IssueKind::Frontmatter, "", "must be a YAML map");
            return None;
        }
        Err(error) => {
            report.error(IssueKind::Frontmatter, "", error.to_string());
            return None;
        }
    };
    let context = validate::Context {
        env,
        folder,
        folder_name,
    };
    let hash = format!("{:x}", Sha256::digest(text.as_bytes()));
    validate::definition(report, &context, &frontmatter, body.trim(), hash)
}

fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let rest = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return Some((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

fn stored_preferences(file: &Path) -> Value {
    fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null)
}

fn automations_dir(preferences: &Value, home: Option<PathBuf>) -> Result<PathBuf, String> {
    match preferences
        .get(DIRECTORY_PREFERENCE)
        .and_then(Value::as_str)
    {
        Some(dir) if Path::new(dir).is_absolute() => Ok(PathBuf::from(dir)),
        _ => home
            .map(|home| home.join(DEFAULT_DIRECTORY))
            .ok_or_else(|| "Could not resolve the automations directory".into()),
    }
}

fn stored_workspaces(preferences: &Value) -> Vec<WorkspaceRef> {
    preferences
        .get("workspaces")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| serde_json::from_value(item.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

struct Sources {
    dir: PathBuf,
    workspaces: Vec<WorkspaceRef>,
    agents: AgentCatalog,
}

impl Sources {
    fn of<R: Runtime>(app: &AppHandle<R>) -> Result<Self, String> {
        let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
        let preferences = stored_preferences(&AppData::Preferences.path(&data_dir));
        Ok(Self {
            dir: automations_dir(&preferences, std::env::var_os("HOME").map(PathBuf::from))?,
            workspaces: stored_workspaces(&preferences),
            agents: app.state::<AgentCatalog>().inner().clone(),
        })
    }

    fn environment(self) -> (PathBuf, Environment) {
        let env = Environment {
            agents: self.agents.read(),
            workspaces: self.workspaces,
            now: Timestamp::now(),
        };
        (self.dir, env)
    }
}

/// Blocking: probes the agent catalog and reads every definition.
pub fn load_current<R: Runtime>(app: &AppHandle<R>) -> Result<Vec<AutomationEntry>, String> {
    let (dir, env) = Sources::of(app)?.environment();
    load_directory(&dir, &env)
}

pub fn load_current_named<R: Runtime>(
    app: &AppHandle<R>,
    name: &str,
) -> Result<AutomationEntry, String> {
    let (dir, env) = Sources::of(app)?.environment();
    load_named(&dir, name, &env)
}

pub fn load_kept<R: Runtime>(
    app: &AppHandle<R>,
    name: &str,
    text: &str,
) -> Option<AutomationDefinition> {
    let (dir, env) = Sources::of(app).ok()?.environment();
    parse_kept(&dir, name, &env, text)
}

fn with_archived(store: &RunStore, mut entry: AutomationEntry) -> AutomationEntry {
    entry.archived = store
        .state(&entry.name)
        .ok()
        .and_then(|state| state.archived);
    entry
}

#[tauri::command]
pub async fn automations_list<R: Runtime>(
    app: AppHandle<R>,
) -> Result<Vec<AutomationEntry>, String> {
    let store = RunStore::of(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let entries = load_current(&app)?;
        Ok(entries
            .into_iter()
            .map(|entry| with_archived(&store, entry))
            .collect())
    })
    .await
    .map_err(|_| "Could not load the automations".to_string())?
}

#[tauri::command]
pub async fn automations_get<R: Runtime>(
    app: AppHandle<R>,
    name: String,
) -> Result<AutomationEntry, String> {
    let sources = Sources::of(&app)?;
    let store = RunStore::of(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let (dir, env) = sources.environment();
        load_named(&dir, &name, &env).map(|entry| with_archived(&store, entry))
    })
    .await
    .map_err(|_| "Could not load the automation".to_string())?
}
