pub mod events;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, Runtime};

use super::instants::rfc3339;
use super::variables::Values;
use events::{parse_log, reduce, ItemState, LoggedEvent, RunEvent, RunState, RunTrigger};
use wtm_base::app_data::AppData;
use wtm_base::service::Service;

const EVENTS_FILE: &str = "events.jsonl";
const PAYLOAD_FILE: &str = "payload.json";
const MAX_PAGE: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseReason {
    New,
    Manual,
    Auto,
    Completed,
    StopAfter,
}

/// Who paused or resumed an automation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Actor {
    User,
    Cli,
    Auto,
}

/// The latest pause or resume: who did it, why and when (UTC RFC 3339).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Toggle {
    pub enabled: bool,
    pub by: Actor,
    #[serde(default)]
    pub reason: Option<String>,
    pub at: String,
}

impl Toggle {
    pub fn now(enabled: bool, by: Actor, reason: Option<String>) -> Self {
        Self {
            enabled,
            by,
            reason,
            at: utc_now(),
        }
    }
}

fn utc_now() -> String {
    rfc3339(jiff::Timestamp::now())
}

/// A value the operator set in place of the definition's, with who set it and when.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Override<T> {
    pub value: T,
    pub by: Actor,
    pub at: String,
}

impl<T> Override<T> {
    pub fn now(value: T, by: Actor) -> Self {
        Self {
            value,
            by,
            at: utc_now(),
        }
    }
}

/// How a campaign takes new items: as capacity allows, or only the ones Next granted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Pace {
    Continuous,
    Next { remaining: u64 },
}

/// Operator overrides of a campaign's definition; an absent field keeps the definition's value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_active: Option<Override<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_open_prs: Option<Override<u64>>,
    /// New items per selection pass, in place of `selector.max_new_items`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_size: Option<Override<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pace: Option<Override<Pace>>,
}

impl Overrides {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// A standing rule the owner recorded for the automation's agent steps, with who recorded it and
/// when.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub id: String,
    pub text: String,
    pub by: Actor,
    pub at: String,
}

impl Decision {
    pub fn now(text: String, by: Actor) -> Self {
        Self {
            id: uuid::Uuid::new_v4().simple().to_string()[..8].to_string(),
            text,
            by,
            at: utc_now(),
        }
    }
}

/// Who archived the automation and when (UTC RFC 3339).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Archived {
    pub by: Actor,
    pub at: String,
}

impl Archived {
    pub fn now(by: Actor) -> Self {
        Self { by, at: utc_now() }
    }
}

/// Fields this version does not know are kept in `other` so an older app never drops them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationState {
    pub enabled: bool,
    pub pause_reason: Option<PauseReason>,
    pub next_run_at: Option<String>,
    pub consecutive_failures: u32,
    /// From when `completion.max_runs` and a `completion.stop_after` duration count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits_since: Option<String>,
    pub cursor: Option<serde_json::Value>,
    /// The `updatedAt` up to which Linear event triggers have seen issue changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linear_cursor: Option<String>,
    /// How far GitHub event triggers have seen each `owner/name` repository.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub github_cursor: BTreeMap<String, GithubCursor>,
    /// The latest time more changed in each `owner/name` repository than its triggers could read.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub github_missed: BTreeMap<String, MissedActivity>,
    /// When CircleCI event triggers started listening: workflows and jobs that stopped after it
    /// fire.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub circleci_cursor: Option<String>,
    /// How far Slack event triggers have seen each followed channel and the owner's reactions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slack_cursor: Option<SlackCursor>,
    pub last_toggle: Option<Toggle>,
    #[serde(skip_serializing_if = "Overrides::is_empty")]
    pub overrides: Overrides,
    /// Values set in place of the defaults of the definition's variables, by name.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub variables: BTreeMap<String, Override<serde_json::Value>>,
    /// Oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<Decision>,
    /// Hidden from the list and closed to runs; its history stays readable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<Archived>,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// What GitHub event triggers have seen of one repository.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubCursor {
    /// GitHub's newest instant seen: pull requests, reviews and comments after it are new.
    pub since: String,
    /// The head commit of each open pull request seen, by number.
    pub heads: BTreeMap<u64, String>,
    /// The same for failed runs, or the last poll while no trigger is for them; `since` when
    /// missing.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub runs_since: Option<String>,
}

/// Activity after `since` that a poll at `at` left unread.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MissedActivity {
    pub at: String,
    pub since: String,
}

/// What Slack event triggers have seen.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SlackCursor {
    /// The Slack timestamp after which messages of each channel are new, by channel id.
    pub channels: BTreeMap<String, String>,
    /// The owner's latest reactions seen, as `<channel>:<ts>:<emoji>`; `None` until reaction
    /// triggers start listening.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reactions: Option<Vec<String>>,
    /// The Slack user whose reactions `reactions` holds: another token's reactions start over.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reaction_user: Option<String>,
    /// The Slack timestamp after which mentions of the owner are new; `None` until mention
    /// triggers start listening.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mentions: Option<String>,
}

impl Default for AutomationState {
    fn default() -> Self {
        Self {
            enabled: false,
            pause_reason: Some(PauseReason::New),
            next_run_at: None,
            consecutive_failures: 0,
            limits_since: None,
            cursor: None,
            linear_cursor: None,
            github_cursor: BTreeMap::new(),
            github_missed: BTreeMap::new(),
            circleci_cursor: None,
            slack_cursor: None,
            last_toggle: None,
            overrides: Overrides::default(),
            variables: BTreeMap::new(),
            decisions: Vec::new(),
            archived: None,
            other: serde_json::Map::new(),
        }
    }
}

impl AutomationState {
    /// Drops what the event triggers of `service` have seen; whether there was anything.
    pub fn forget_seen(&mut self, service: Service) -> bool {
        match service {
            Service::Linear => self.linear_cursor.take().is_some(),
            Service::Github => !std::mem::take(&mut self.github_cursor).is_empty(),
            Service::Circleci => self.circleci_cursor.take().is_some(),
            Service::Slack => self.slack_cursor.take().is_some(),
        }
    }

    pub fn changed_variables(&self) -> Values {
        self.variables
            .iter()
            .map(|(name, set)| (name.clone(), set.value.clone()))
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    Created(String),
    Existing(String),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunPage {
    pub runs: Vec<RunState>,
    pub next_before: Option<String>,
}

#[derive(Clone)]
pub struct RunStore {
    root: PathBuf,
}

/// Holds the automation's exclusive lock until dropped; every write goes through it.
pub struct AutomationWriter {
    dir: PathBuf,
    _lock: File,
}

fn read_state(dir: &Path) -> Result<AutomationState, String> {
    match fs::read(dir.join("state.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("state.json: {e}")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(AutomationState::default()),
        Err(error) => Err(format!("state.json: {error}")),
    }
}

impl RunStore {
    pub fn new(app_data: &Path) -> Self {
        Self {
            root: AppData::Automations.path(app_data),
        }
    }

    pub fn of<R: Runtime>(app: &AppHandle<R>) -> Result<Self, String> {
        app.path()
            .app_data_dir()
            .map(|dir| Self::new(&dir))
            .map_err(|e| format!("app data dir: {e}"))
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    fn automation_dir(&self, name: &str) -> Result<PathBuf, String> {
        is_automation_name(name)
            .then(|| self.root.join(name))
            .ok_or_else(|| format!("Invalid automation name: {name}"))
    }

    pub fn state(&self, name: &str) -> Result<AutomationState, String> {
        read_state(&self.automation_dir(name)?)
    }

    /// Newest first. `before` is the `next_before` of the previous page.
    pub fn list_runs(
        &self,
        name: &str,
        before: Option<&str>,
        limit: usize,
    ) -> Result<RunPage, String> {
        let runs_dir = self.automation_dir(name)?.join("runs");
        let mut ids = run_ids(&runs_dir)?;
        ids.retain(|id| before.map_or(true, |before| id.as_str() < before));
        ids.sort_unstable_by(|a, b| b.cmp(a));
        let limit = limit.clamp(1, MAX_PAGE);
        let next_before = (ids.len() > limit).then(|| ids[limit - 1].clone());
        let runs = ids
            .iter()
            .take(limit)
            .filter_map(|id| match read_run(&runs_dir, id) {
                Ok(run) => Some(run),
                Err(error) => {
                    log::warn!("Skipping unreadable automation run {name}/{id}: {error}");
                    None
                }
            })
            .collect();
        Ok(RunPage { runs, next_before })
    }

    /// Time since its deadline counts that `run`, or a run it called, waited for an agent out of
    /// service.
    pub fn held_ms(&self, run: &RunState, now_ms: u64) -> u64 {
        let called = run
            .called_runs()
            .filter_map(|called| self.run(&called.automation, &called.run_id).ok())
            .filter(|called| called.claimed_at_ms >= run.started_at_ms());
        let held_in_calls: u64 = called.map(|called| self.held_ms(&called, now_ms)).sum();
        run.held_ms_at(now_ms) + held_in_calls
    }

    pub fn run(&self, name: &str, run_id: &str) -> Result<RunState, String> {
        let runs_dir = self.automation_dir(name)?.join("runs");
        if !is_run_id(run_id) || !runs_dir.join(run_id).join(EVENTS_FILE).is_file() {
            return Err(format!("No run {run_id} for automation {name}"));
        }
        read_run(&runs_dir, run_id)
    }
}

impl RunStore {
    /// Where a run keeps its log and the files its steps leave, such as receipts.
    pub fn run_dir(&self, name: &str, run_id: &str) -> Result<PathBuf, String> {
        Ok(self.automation_dir(name)?.join("runs").join(run_id))
    }

    pub(crate) fn events_path(&self, name: &str, run_id: &str) -> Result<PathBuf, String> {
        Ok(self.run_dir(name, run_id)?.join(EVENTS_FILE))
    }

    pub fn run_ids(&self, name: &str) -> Result<Vec<String>, String> {
        run_ids(&self.automation_dir(name)?.join("runs"))
    }

    /// Blocks until no other writer, in this or another process, holds the automation.
    pub fn writer(&self, name: &str) -> Result<AutomationWriter, String> {
        let dir = self.automation_dir(name)?;
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let lock = lock_file(&dir.join(".lock")).map_err(|e| format!("lock {name}: {e}"))?;
        Ok(AutomationWriter { dir, _lock: lock })
    }

    /// The run's log as recorded, oldest first.
    pub fn events(&self, name: &str, run_id: &str) -> Result<Vec<LoggedEvent>, String> {
        self.run(name, run_id)?;
        let path = self.events_path(name, run_id)?;
        parse_log(&fs::read_to_string(path).map_err(|e| e.to_string())?)
    }

    /// The trigger payload the run carried, if any.
    pub fn payload(&self, name: &str, run_id: &str) -> Result<Option<serde_json::Value>, String> {
        let path = self.run_dir(name, run_id)?.join(PAYLOAD_FILE);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| format!("{PAYLOAD_FILE}: {e}")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("{PAYLOAD_FILE}: {error}")),
        }
    }

    /// Keeps the text of the definition with `hash`, once, so a retry can go back to it.
    pub fn keep_definition(&self, name: &str, hash: &str, text: &str) -> Result<(), String> {
        let path = self.definition_path(name, hash)?;
        if path.is_file() {
            return Ok(());
        }
        write_atomically(&path, text.as_bytes()).map_err(|e| format!("definition {hash}: {e}"))
    }

    /// The text kept for the definition with `hash`, if a run kept it.
    pub fn kept_definition(&self, name: &str, hash: &str) -> Result<Option<String>, String> {
        match fs::read_to_string(self.definition_path(name, hash)?) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("definition {hash}: {error}")),
        }
    }

    fn definition_path(&self, name: &str, hash: &str) -> Result<PathBuf, String> {
        if hash.is_empty() || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("Invalid definition hash: {hash}"));
        }
        let file = format!("{hash}.md");
        Ok(self.automation_dir(name)?.join("definitions").join(file))
    }

    /// The trigger payload of the newest run that carried one, among the runs in `task_id` when
    /// given, so a run in one task never acts on another task's event.
    pub fn latest_payload(
        &self,
        name: &str,
        task_id: Option<&str>,
    ) -> Result<Option<serde_json::Value>, String> {
        let runs_dir = self.automation_dir(name)?.join("runs");
        let mut ids = run_ids(&runs_dir)?;
        ids.sort_unstable_by(|a, b| b.cmp(a));
        let in_task = |id: &String| match task_id {
            None => true,
            Some(task_id) => self.run(name, id).is_ok_and(|run| {
                run.trigger.and_then(|trigger| trigger.task_id).as_deref() == Some(task_id)
            }),
        };
        Ok(ids.iter().filter(|id| in_task(id)).find_map(|id| {
            let bytes = fs::read(runs_dir.join(id).join(PAYLOAD_FILE)).ok()?;
            serde_json::from_slice(&bytes).ok()
        }))
    }
}

/// An item as the board shows it: the newest of its id, with the run that holds it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunItem {
    pub run_id: String,
    pub test: bool,
    #[serde(flatten)]
    pub item: ItemState,
}

impl RunStore {
    /// The newest item of each id across the automation's runs, oldest first. Test runs' items
    /// are kept apart from the others.
    pub fn latest_items(&self, name: &str) -> Result<Vec<RunItem>, String> {
        let runs_dir = self.automation_dir(name)?.join("runs");
        let mut ids = run_ids(&runs_dir)?;
        ids.sort_unstable();
        let mut items: Vec<RunItem> = Vec::new();
        for id in ids {
            let run = match read_run(&runs_dir, &id) {
                Ok(run) => run,
                Err(error) => {
                    log::warn!("Skipping unreadable automation run {name}/{id}: {error}");
                    continue;
                }
            };
            let test = run.trigger.as_ref().is_some_and(|trigger| trigger.test);
            for item in run.items {
                items.retain(|known| known.test != test || known.item.id != item.id);
                items.push(RunItem {
                    run_id: run.id.clone(),
                    test,
                    item,
                });
            }
        }
        Ok(items)
    }
}

impl AutomationWriter {
    fn state(&self) -> Result<AutomationState, String> {
        read_state(&self.dir)
    }

    pub fn save_state(&self, state: &AutomationState) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
        write_atomically(&self.dir.join("state.json"), &bytes).map_err(|e| e.to_string())
    }

    /// Records a firing once per `trigger_key` and per `scheduled_for`; firing again returns the
    /// run that already holds either key. Test runs are never deduplicated. The run keeps the
    /// variables changed by now, whatever is set later.
    pub fn claim(&self, trigger: RunTrigger) -> Result<Claim, String> {
        self.claim_with(trigger, None)
    }

    /// Claims a run that counts toward `concurrency.max_runs` under `key`.
    pub fn claim_keyed(&self, trigger: RunTrigger, key: String) -> Result<Claim, String> {
        self.claim_with(trigger, Some(key))
    }

    fn claim_with(
        &self,
        trigger: RunTrigger,
        concurrency_key: Option<String>,
    ) -> Result<Claim, String> {
        let keys = if trigger.test {
            Vec::new()
        } else {
            self.index_paths(&trigger)
        };
        let reserved = keys
            .iter()
            .find_map(|key| fs::read_to_string(key).ok())
            .filter(|id| is_run_id(id));
        if let Some(id) = &reserved {
            if self.events_path(id).exists() {
                return Ok(Claim::Existing(id.clone()));
            }
        }
        let id = reserved.unwrap_or_else(new_run_id);
        for key in &keys {
            write_atomically(key, id.as_bytes()).map_err(|e| e.to_string())?;
        }
        let claimed = RunEvent::Claimed {
            trigger,
            variables: self.state()?.changed_variables(),
            concurrency_key,
        };
        let line = line(&logged(&claimed))?;
        write_atomically(&self.events_path(&id), line.as_bytes()).map_err(|e| e.to_string())?;
        Ok(Claim::Created(id))
    }

    pub fn save_payload(&self, run_id: &str, payload: &serde_json::Value) -> Result<(), String> {
        let bytes = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
        let path = self.dir.join("runs").join(run_id).join(PAYLOAD_FILE);
        write_atomically(&path, &bytes).map_err(|e| e.to_string())
    }

    pub fn append(&self, run_id: &str, event: &RunEvent) -> Result<(), String> {
        self.record(run_id, event).map(drop)
    }

    /// Appends the event and returns it as logged, with its timestamp.
    pub fn record(&self, run_id: &str, event: &RunEvent) -> Result<LoggedEvent, String> {
        if !is_run_id(run_id) {
            return Err(format!("Invalid run id: {run_id}"));
        }
        let mut file = File::options()
            .read(true)
            .write(true)
            .open(self.events_path(run_id))
            .map_err(|e| format!("run {run_id}: {e}"))?;
        drop_truncated_tail(&mut file).map_err(|e| e.to_string())?;
        let logged = logged(event);
        file.write_all(line(&logged)?.as_bytes())
            .map_err(|e| e.to_string())?;
        Ok(logged)
    }

    fn events_path(&self, run_id: &str) -> PathBuf {
        self.dir.join("runs").join(run_id).join(EVENTS_FILE)
    }

    fn index_paths(&self, trigger: &RunTrigger) -> Vec<PathBuf> {
        let index = self.dir.join("index");
        std::iter::once(index.join("trigger_key").join(digest(&trigger.trigger_key)))
            .chain(
                trigger
                    .scheduled_for
                    .iter()
                    .map(|slot| index.join("scheduled_at").join(digest(slot))),
            )
            .collect()
    }
}

#[tauri::command]
pub async fn automation_state<R: Runtime>(
    app: AppHandle<R>,
    name: String,
) -> Result<AutomationState, String> {
    let store = RunStore::of(&app)?;
    tauri::async_runtime::spawn_blocking(move || store.state(&name))
        .await
        .map_err(|_| "Could not read the automation state".to_string())?
}

#[tauri::command]
pub async fn automation_runs_list<R: Runtime>(
    app: AppHandle<R>,
    name: String,
    before: Option<String>,
    limit: usize,
) -> Result<RunPage, String> {
    let store = RunStore::of(&app)?;
    tauri::async_runtime::spawn_blocking(move || store.list_runs(&name, before.as_deref(), limit))
        .await
        .map_err(|_| "Could not list automation runs".to_string())?
}

#[tauri::command]
pub async fn automation_items_list<R: Runtime>(
    app: AppHandle<R>,
    name: String,
) -> Result<Vec<RunItem>, String> {
    let store = RunStore::of(&app)?;
    tauri::async_runtime::spawn_blocking(move || store.latest_items(&name))
        .await
        .map_err(|_| "Could not list automation items".to_string())?
}

#[tauri::command]
pub async fn automation_run_get<R: Runtime>(
    app: AppHandle<R>,
    name: String,
    run_id: String,
) -> Result<RunState, String> {
    let store = RunStore::of(&app)?;
    tauri::async_runtime::spawn_blocking(move || store.run(&name, &run_id))
        .await
        .map_err(|_| "Could not read the automation run".to_string())?
}

fn is_automation_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && name.len() <= 63
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// `<13-digit claim millis>-<8 hex>`: names sort by claim time.
fn is_run_id(id: &str) -> bool {
    id.split_once('-').is_some_and(|(millis, suffix)| {
        millis.len() == 13
            && millis.bytes().all(|b| b.is_ascii_digit())
            && suffix.len() == 8
            && suffix.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

static LAST_RUN_MS: AtomicU64 = AtomicU64::new(0);

/// Ids sort by creation: two runs claimed in the same millisecond still get increasing prefixes.
fn new_run_id() -> String {
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let now = now_ms();
    let previous = LAST_RUN_MS
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
            Some(now.max(last + 1))
        })
        .unwrap();
    format!("{:013}-{}", now.max(previous + 1), &suffix[..8])
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn digest(key: &str) -> String {
    format!("{:x}", Sha256::digest(key.as_bytes()))
}

fn logged(event: &RunEvent) -> LoggedEvent {
    LoggedEvent {
        at_ms: now_ms(),
        event: event.clone(),
    }
}

fn line(logged: &LoggedEvent) -> Result<String, String> {
    serde_json::to_string(logged)
        .map(|json| json + "\n")
        .map_err(|e| e.to_string())
}

fn run_ids(runs_dir: &Path) -> Result<Vec<String>, String> {
    let entries = match fs::read_dir(runs_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("runs: {error}")),
    };
    Ok(entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|id| is_run_id(id))
        .collect())
}

fn read_run(runs_dir: &Path, id: &str) -> Result<RunState, String> {
    let body =
        fs::read_to_string(runs_dir.join(id).join(EVENTS_FILE)).map_err(|e| e.to_string())?;
    Ok(reduce(id, parse_log(&body)?))
}

/// Cuts a last line left without its newline by an interrupted append, so the next event
/// starts on its own line.
fn drop_truncated_tail(file: &mut File) -> io::Result<()> {
    let mut body = Vec::new();
    file.read_to_end(&mut body)?;
    if body.last().is_some_and(|&last| last != b'\n') {
        let keep = body
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |end| end + 1);
        file.set_len(keep as u64)?;
    }
    file.seek(SeekFrom::End(0)).map(drop)
}

pub(super) fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or(path);
    fs::create_dir_all(dir)?;
    let staged = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    fs::write(&staged, bytes)?;
    fs::rename(&staged, path).inspect_err(|_| drop(fs::remove_file(&staged)))
}

pub(super) fn lock_file(path: &Path) -> io::Result<File> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    wtm_base::platform::lock_exclusive(&file)?;
    Ok(file)
}

#[cfg(test)]
mod tests;
