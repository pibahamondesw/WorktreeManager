//! Tokens and estimated cost of a task, a Linear issue or a set of conversations, built from the
//! session logs each agent keeps on disk.

pub(crate) mod claude;
pub(crate) mod codex;
pub(crate) mod grok;
mod ledger;
pub(crate) mod opencode;
mod pricing;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime};

use super::agents::Agents;
use super::chat::claude::unix_seconds;
use ledger::{merge, Ledgers};

/// One request to a model, or a turn's when the agent only logs their sum. `input` excludes the
/// tokens read from or written to the cache.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageRecord {
    pub key: String,
    /// Unix seconds.
    pub at: i64,
    pub agent: String,
    /// More than one when a fork copied the request.
    pub conversations: BTreeSet<String>,
    pub model: String,
    pub requests: u64,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// Written to the longer-lived cache, which costs more.
    pub cache_write_long: u64,
    pub output: u64,
    pub fast: bool,
    /// US dollars, when the agent logs what the request cost.
    pub reported_cost: Option<f64>,
}

impl UsageRecord {
    fn prompt_tokens(&self) -> u64 {
        self.input + self.cache_read + self.cache_write + self.cache_write_long
    }
}

pub enum UsageScope {
    /// Every conversation started in one of these folders.
    Folders(Vec<String>),
    /// These conversations and their subagents, wherever they ran.
    Conversations(Vec<String>),
}

pub trait TokenUsageSource {
    /// The requests logged in `scope`; the same request may appear more than once.
    fn records(&self, scope: &UsageScope) -> Result<Vec<UsageRecord>, String>;
}

fn read_lines(path: &Path, each: impl FnMut(&str)) -> Result<(), String> {
    File::open(path)
        .and_then(|file| each_line(BufReader::new(file), each))
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn each_line(mut reader: impl BufRead, mut each: impl FnMut(&str)) -> std::io::Result<()> {
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 {
        each(&String::from_utf8_lossy(&line));
        line.clear();
    }
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageTotals {
    pub requests: u64,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    /// Estimated US dollars at API list prices, without the models that have none.
    pub cost: f64,
    pub cache_savings: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelUsage {
    pub agent: String,
    pub model: String,
    /// False when some of its requests have no known cost, so the totals leave them out.
    pub priced: bool,
    #[serde(flatten)]
    pub totals: UsageTotals,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub totals: UsageTotals,
    /// Most expensive first.
    pub models: Vec<ModelUsage>,
    /// Unix seconds of the first and last request.
    pub first_at: Option<i64>,
    pub last_at: Option<i64>,
    pub prices_as_of: &'static str,
}

impl UsageTotals {
    fn add(&mut self, record: &UsageRecord) {
        self.requests += record.requests;
        self.input += record.input;
        self.cache_read += record.cache_read;
        self.cache_write += record.cache_write + record.cache_write_long;
        self.output += record.output;
        if let Some(cost) = pricing::cost(record) {
            self.cost += cost.total;
            self.cache_savings += cost.cache_savings;
        }
    }
}

fn summarize(records: &[UsageRecord]) -> TokenUsage {
    let mut totals = UsageTotals::default();
    let mut by_model: BTreeMap<(&str, &str), ModelUsage> = BTreeMap::new();
    for record in records {
        totals.add(record);
        let model = by_model
            .entry((&record.agent, &record.model))
            .or_insert_with(|| ModelUsage {
                agent: record.agent.clone(),
                model: record.model.clone(),
                priced: true,
                totals: UsageTotals::default(),
            });
        model.priced &= pricing::cost(record).is_some();
        model.totals.add(record);
    }
    let mut models: Vec<_> = by_model.into_values().collect();
    models.sort_by(|a, b| b.totals.cost.total_cmp(&a.totals.cost));
    TokenUsage {
        totals,
        models,
        first_at: records.iter().map(|record| record.at).min(),
        last_at: records.iter().map(|record| record.at).max(),
        prices_as_of: pricing::PRICES_AS_OF,
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageTask {
    pub id: String,
    pub issue: Option<String>,
    pub folders: Vec<String>,
    /// A folder may have belonged to an earlier task, whose usage is not this one's.
    pub created_at: String,
}

pub struct UsageHistory {
    agents: Agents,
    app_data: PathBuf,
}

impl UsageHistory {
    pub fn of<R: Runtime>(app: &AppHandle<R>) -> Result<Self, String> {
        Ok(Self {
            agents: Agents::of(app),
            app_data: app
                .path()
                .app_data_dir()
                .map_err(|e| format!("app data dir: {e}"))?,
        })
    }

    fn ledgers(&self) -> Ledgers {
        Ledgers::new(&self.app_data)
    }

    /// What every agent logged, and why the ones that could not be read are missing.
    fn logged(&self, scope: &UsageScope) -> (Vec<UsageRecord>, Result<(), String>) {
        let mut records = Vec::new();
        let mut complete = Ok(());
        for source in self
            .agents
            .adapters()
            .iter()
            .map(|agent| agent.token_usage_source())
        {
            match source.records(scope) {
                Ok(logged) => records.extend(logged),
                Err(error) => complete = complete.and(Err(error)),
            }
        }
        (records, complete)
    }

    /// Keeps what could be read even when it reports a failure: the task may be about to go.
    fn record(&self, task: UsageTask) -> Result<Vec<UsageRecord>, String> {
        let created_at = unix_seconds(&task.created_at).unwrap_or_default();
        let scope = UsageScope::Folders(with_canonical(task.folders));
        let (mut records, complete) = self.logged(&scope);
        records.retain(|record| record.at >= created_at);
        let ledger = self.ledgers().record(&task.id, task.issue, records)?;
        complete.map(|()| ledger.records)
    }

    fn task(&self, task: UsageTask) -> Result<TokenUsage, String> {
        Ok(summarize(&self.record(task)?))
    }

    fn issue(&self, issue: &str, tasks: Vec<UsageTask>) -> Result<TokenUsage, String> {
        let recorded: Vec<_> = tasks.into_iter().map(|task| self.record(task)).collect();
        recorded.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(summarize(&self.ledgers().issue(issue)?))
    }

    /// The requests of `conversations` within `period`, in Unix seconds. `tasks` are the ones they
    /// belong to, whose records keep what the agents have pruned.
    pub fn conversations(
        &self,
        conversations: Vec<String>,
        tasks: &BTreeSet<&String>,
        period: RangeInclusive<i64>,
    ) -> Result<TokenUsage, String> {
        let (usage, complete) = self.readable_conversations(conversations, tasks, period)?;
        complete.map(|()| usage)
    }

    /// Like `conversations`, with what could be read even when an agent's logs could not, and that
    /// failure.
    pub fn readable_conversations(
        &self,
        conversations: Vec<String>,
        tasks: &BTreeSet<&String>,
        period: RangeInclusive<i64>,
    ) -> Result<(TokenUsage, Result<(), String>), String> {
        let ledgers = self.ledgers();
        let mut records = Vec::new();
        for task_id in tasks {
            records.extend(ledgers.task(task_id)?.records);
        }
        records.retain(|record| {
            conversations
                .iter()
                .any(|id| record.conversations.contains(id))
        });
        let mut complete = Ok(());
        if !conversations.is_empty() {
            let (logged, read) = self.logged(&UsageScope::Conversations(conversations));
            complete = read;
            records.extend(logged);
        }
        let mut records = merge(records);
        records.retain(|record| period.contains(&record.at));
        Ok((summarize(&records), complete))
    }
}

/// An agent may log the folder it ran in with its symlinks resolved.
fn with_canonical(folders: Vec<String>) -> Vec<String> {
    let resolved: Vec<_> = folders
        .iter()
        .filter_map(|folder| {
            std::fs::canonicalize(folder)
                .ok()?
                .to_str()
                .map(String::from)
        })
        .filter(|resolved| !folders.contains(resolved))
        .collect();
    folders.into_iter().chain(resolved).collect()
}

pub async fn read_history<R: Runtime, T: Send + 'static>(
    app: &AppHandle<R>,
    read: impl FnOnce(UsageHistory) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let history = UsageHistory::of(app)?;
    tauri::async_runtime::spawn_blocking(move || read(history))
        .await
        .map_err(|_| "Could not read the token usage".to_string())?
}

#[tauri::command]
pub async fn token_usage_task<R: Runtime>(
    app: AppHandle<R>,
    task: UsageTask,
) -> Result<TokenUsage, String> {
    read_history(&app, |history| history.task(task)).await
}

/// `tasks` are the issue's current tasks; the deleted ones count with what they had recorded.
#[tauri::command]
pub async fn token_usage_issue<R: Runtime>(
    app: AppHandle<R>,
    issue: String,
    tasks: Vec<UsageTask>,
) -> Result<TokenUsage, String> {
    read_history(&app, move |history| history.issue(&issue, tasks)).await
}
