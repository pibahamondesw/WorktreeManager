//! OpenCode's token usage, read from the database it keeps its conversations in. Each reply is a
//! message; a subagent has its own session, whose parent is the one that started it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use super::{TokenUsageSource, UsageRecord, UsageScope};

const BUSY_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) struct OpenCodeTokenUsage {
    data_home: Option<PathBuf>,
}

impl OpenCodeTokenUsage {
    pub(crate) fn new(data_home: Option<PathBuf>) -> Self {
        Self { data_home }
    }
}

struct Session {
    parent: Option<String>,
    folder: String,
}

impl TokenUsageSource for OpenCodeTokenUsage {
    fn records(&self, scope: &UsageScope) -> Result<Vec<UsageRecord>, String> {
        let database = self.data_home.as_ref().map(|home| home.join("opencode.db"));
        match database.filter(|path| path.exists()) {
            Some(path) => read(&path, scope).map_err(|e| format!("{}: {e}", path.display())),
            None => Ok(Vec::new()),
        }
    }
}

fn read(path: &Path, scope: &UsageScope) -> rusqlite::Result<Vec<UsageRecord>> {
    let database = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    database.busy_timeout(BUSY_TIMEOUT)?;
    let sessions = sessions(&database)?;
    let mut messages = database.prepare("SELECT data FROM message WHERE session_id = ?1")?;
    let mut records = Vec::new();
    for (id, session) in &sessions {
        let conversation = root(&sessions, id);
        let included = match scope {
            UsageScope::Folders(folders) => folders.contains(&session.folder),
            UsageScope::Conversations(ids) => {
                ids.contains(id) || ids.iter().any(|wanted| wanted == conversation)
            }
        };
        if included {
            for data in messages.query_map([id], |row| row.get::<_, String>(0))? {
                records.extend(parse(&data?, conversation));
            }
        }
    }
    Ok(records)
}

fn sessions(database: &Connection) -> rusqlite::Result<HashMap<String, Session>> {
    database
        .prepare("SELECT id, parent_id, directory FROM session")?
        .query_map([], |row| {
            let session = Session {
                parent: row.get(1)?,
                folder: row.get(2)?,
            };
            Ok((row.get(0)?, session))
        })?
        .collect()
}

fn root<'a>(sessions: &'a HashMap<String, Session>, id: &'a str) -> &'a str {
    let mut root = id;
    for _ in 0..sessions.len() {
        match sessions.get(root).and_then(|found| found.parent.as_ref()) {
            Some(parent) => root = parent,
            None => break,
        }
    }
    root
}

/// A fork copies its source's messages under new ids but keeps when each one was created.
fn parse(data: &str, conversation: &str) -> Option<UsageRecord> {
    let message: Value = serde_json::from_str(data).ok()?;
    if message["role"] != "assistant" {
        return None;
    }
    let tokens = |usage: &Value| usage.as_u64().unwrap_or_default();
    let usage = &message["tokens"];
    let model = message["modelID"].as_str()?;
    let created_ms = message["time"]["created"].as_i64()?;
    let record = UsageRecord {
        key: format!("opencode:{created_ms}:{model}"),
        at: created_ms / 1000,
        agent: "opencode".into(),
        conversations: [conversation.into()].into(),
        model: model.into(),
        requests: 1,
        input: tokens(&usage["input"]),
        cache_read: tokens(&usage["cache"]["read"]),
        cache_write: tokens(&usage["cache"]["write"]),
        output: tokens(&usage["output"]) + tokens(&usage["reasoning"]),
        reported_cost: reported_cost(&message, model),
        ..UsageRecord::default()
    };
    (record.prompt_tokens() + record.output > 0).then_some(record)
}

/// OpenCode also reports zero for subscriptions and models it has no price for; only its own
/// free models cost that.
fn reported_cost(message: &Value, model: &str) -> Option<f64> {
    let free = message["providerID"] == "opencode" && model.ends_with("-free");
    message["cost"].as_f64().filter(|cost| *cost > 0.0 || free)
}
