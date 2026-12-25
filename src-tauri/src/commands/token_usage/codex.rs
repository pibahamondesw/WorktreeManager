//! Codex's token usage, read from its session logs. A subagent logs its own thread, which names
//! the session it belongs to. Codex compresses the logs of sessions that have been idle for days.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{each_line, TokenUsageSource, UsageRecord, UsageScope};
use crate::commands::chat::claude::unix_seconds;

pub(crate) struct CodexTokenUsage {
    codex_home: Option<PathBuf>,
}

impl CodexTokenUsage {
    pub(crate) fn new(codex_home: Option<PathBuf>) -> Self {
        Self { codex_home }
    }
}

struct Thread {
    id: String,
    session: String,
    cwd: String,
}

impl TokenUsageSource for CodexTokenUsage {
    fn records(&self, scope: &UsageScope) -> Result<Vec<UsageRecord>, String> {
        let mut records = Vec::new();
        let logs = self.codex_home.iter().flat_map(|home| {
            ["sessions", "archived_sessions"]
                .into_iter()
                .flat_map(|dir| session_logs(&home.join(dir)))
        });
        for log in logs {
            let logged = read(&log, scope);
            records.extend(logged.map_err(|error| format!("{}: {error}", log.display()))?);
        }
        Ok(records)
    }
}

fn read(log: &Path, scope: &UsageScope) -> io::Result<Vec<UsageRecord>> {
    let mut records = Vec::new();
    let mut reader = open(log)?;
    let mut meta = String::new();
    reader.read_line(&mut meta)?;
    if let Some(thread) = thread(&meta).filter(|thread| in_scope(thread, scope)) {
        let mut model = String::new();
        each_line(reader, |line| {
            records.extend(parse(line, &thread, &mut model));
        })?;
    }
    Ok(records)
}

fn open(log: &Path) -> io::Result<Box<dyn BufRead>> {
    let file = File::open(log)?;
    Ok(if log.extension().is_some_and(|ext| ext == "zst") {
        Box::new(BufReader::new(zstd::Decoder::new(file)?))
    } else {
        Box::new(BufReader::new(file))
    })
}

fn is_session_log(path: &Path) -> bool {
    let name = path.to_string_lossy();
    name.ends_with(".jsonl") || name.ends_with(".jsonl.zst")
}

fn in_scope(thread: &Thread, scope: &UsageScope) -> bool {
    match scope {
        UsageScope::Folders(folders) => folders.contains(&thread.cwd),
        UsageScope::Conversations(ids) => ids.contains(&thread.session) || ids.contains(&thread.id),
    }
}

fn session_logs(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .flat_map(|path| {
            if path.is_dir() {
                session_logs(&path)
            } else if is_session_log(&path) {
                vec![path]
            } else {
                Vec::new()
            }
        })
        .collect()
}

fn thread(meta: &str) -> Option<Thread> {
    let meta: Value = serde_json::from_str(meta).ok()?;
    let payload = &meta["payload"];
    let id = payload["id"].as_str()?.to_string();
    Some(Thread {
        session: payload["session_id"].as_str().unwrap_or(&id).to_string(),
        cwd: payload["cwd"].as_str()?.to_string(),
        id,
    })
}

/// Codex may log a request's usage again without a new request; the thread's running total,
/// which only a request changes, identifies it.
fn parse(line: &str, thread: &Thread, model: &mut String) -> Option<UsageRecord> {
    if !line.contains("\"turn_context\"") && !line.contains("\"token_count\"") {
        return None;
    }
    let event: Value = serde_json::from_str(line).ok()?;
    let payload = &event["payload"];
    if event["type"] == "turn_context" {
        *model = payload["model"].as_str()?.to_string();
        return None;
    }
    if payload["type"] != "token_count" {
        return None;
    }
    let total = payload["info"]["total_token_usage"]["total_tokens"].as_u64()?;
    let usage = &payload["info"]["last_token_usage"];
    let tokens = |name: &str| usage[name].as_u64().unwrap_or_default();
    let prompt = tokens("input_tokens");
    let cache_read = tokens("cached_input_tokens").min(prompt);
    let cache_write = tokens("cache_write_input_tokens").min(prompt - cache_read);
    Some(UsageRecord {
        key: format!("{}:{total}", thread.id),
        at: unix_seconds(event["timestamp"].as_str()?)?,
        agent: "codex".into(),
        conversations: [thread.session.clone()].into(),
        model: model.clone(),
        requests: 1,
        input: prompt - cache_read - cache_write,
        cache_read,
        cache_write,
        output: tokens("output_tokens"),
        ..UsageRecord::default()
    })
}
