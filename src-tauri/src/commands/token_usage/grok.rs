//! Grok Build's token usage, read from the summary it keeps of each session. It adds up tokens
//! by turn, and a session's turns include its subagents'.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{TokenUsageSource, UsageRecord, UsageScope};
use crate::commands::chat::claude::unix_seconds;

const TICKS_PER_DOLLAR: f64 = 1e10;

pub(crate) struct GrokTokenUsage {
    grok_home: Option<PathBuf>,
}

impl GrokTokenUsage {
    pub(crate) fn new(grok_home: Option<PathBuf>) -> Self {
        Self { grok_home }
    }
}

impl TokenUsageSource for GrokTokenUsage {
    fn records(&self, scope: &UsageScope) -> Result<Vec<UsageRecord>, String> {
        let sessions = self
            .grok_home
            .iter()
            .filter_map(|home| fs::read_dir(home.join("agent-host/sessions")).ok())
            .flatten()
            .flatten();
        let mut records = Vec::new();
        for session in sessions {
            let conversation = session.file_name().to_string_lossy().into_owned();
            let included = match scope {
                UsageScope::Folders(folders) => ran_in(&session.path(), folders)?,
                UsageScope::Conversations(ids) => ids.contains(&conversation),
            };
            if included {
                let saved = read_json(&session.path().join("usage.json"))?;
                for usage in unfinished_saves(&session.path()).chain([saved]) {
                    for turn in usage["turns"].as_array().into_iter().flatten() {
                        records.extend(turn_records(turn, &conversation));
                    }
                }
            }
        }
        Ok(records)
    }
}

/// Closing Grok right after a turn can leave its usage in the temporary file it saves through.
fn unfinished_saves(session: &Path) -> impl Iterator<Item = Value> {
    fs::read_dir(session)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|file| {
            let name = file.file_name().to_string_lossy().into_owned();
            name.starts_with("usage.json.") && name.ends_with(".tmp")
        })
        .filter_map(|file| serde_json::from_slice(&fs::read(file.path()).ok()?).ok())
}

fn ran_in(session: &Path, folders: &[String]) -> Result<bool, String> {
    let meta = read_json(&session.join("meta.json"))?;
    Ok(meta["workspacePaths"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|path| folders.iter().any(|folder| folder == path)))
}

/// Null when the session has no such file: Grok writes them as it needs them.
fn read_json(path: &Path) -> Result<Value, String> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Value::Null),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// A fork keeps the ids of the turns it copies.
fn turn_records(turn: &Value, conversation: &str) -> Vec<UsageRecord> {
    let (Some(id), Some(at)) = (
        turn["turnId"].as_str(),
        turn["endedAt"].as_str().and_then(unix_seconds),
    ) else {
        return Vec::new();
    };
    turn["modelUsage"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(model, usage)| {
            let tokens = |name: &str| usage[name].as_u64().unwrap_or_default();
            let prompt = tokens("inputTokens");
            let cache_read = tokens("cachedReadTokens").min(prompt);
            let cache_write = tokens("cacheCreationTokens").min(prompt - cache_read);
            UsageRecord {
                key: format!("grok:{id}:{model}"),
                at,
                agent: "grok".into(),
                conversations: [conversation.into()].into(),
                model: model.clone(),
                requests: tokens("modelCalls"),
                input: prompt - cache_read - cache_write,
                cache_read,
                cache_write,
                output: tokens("outputTokens"),
                reported_cost: reported_cost(usage),
                ..UsageRecord::default()
            }
        })
        .collect()
}

fn reported_cost(usage: &Value) -> Option<f64> {
    let complete = usage["costIsPartial"] != true;
    usage["costUsdTicks"]
        .as_f64()
        .filter(|ticks| complete && *ticks > 0.0)
        .map(|ticks| ticks / TICKS_PER_DOLLAR)
}
