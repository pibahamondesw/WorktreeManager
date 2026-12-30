//! What each task consumed, kept by the app because agents prune their own logs and a deleted
//! task leaves nothing else to find them by.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use super::UsageRecord;
use wtm_base::app_data::AppData;
use wtm_base::user_file::UserFile;

static LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct TaskLedger {
    #[serde(default)]
    pub issue: Option<String>,
    #[serde(default)]
    pub records: Vec<UsageRecord>,
}

pub(crate) struct Ledgers {
    dir: PathBuf,
}

impl Ledgers {
    pub(crate) fn new(app_data: &Path) -> Self {
        Self {
            dir: AppData::TokenUsage.path(app_data),
        }
    }

    fn lock() -> MutexGuard<'static, ()> {
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn path(&self, task_id: &str) -> Result<PathBuf, String> {
        let valid = !task_id.is_empty()
            && task_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        valid
            .then(|| self.dir.join(format!("{task_id}.json")))
            .ok_or_else(|| format!("Invalid task ID: {task_id}"))
    }

    pub(crate) fn task(&self, task_id: &str) -> Result<TaskLedger, String> {
        read(&self.path(task_id)?)
    }

    /// Adds what the agents' logs hold now to what the task had recorded.
    pub(crate) fn record(
        &self,
        task_id: &str,
        issue: Option<String>,
        records: Vec<UsageRecord>,
    ) -> Result<TaskLedger, String> {
        let _guard = Self::lock();
        let path = self.path(task_id)?;
        let previous = read(&path)?;
        let updated = TaskLedger {
            issue,
            records: merge(previous.records.iter().cloned().chain(records)),
        };
        if updated != previous {
            fs::create_dir_all(&self.dir).map_err(|e| format!("token usage: {e}"))?;
            let json = serde_json::to_vec(&updated).map_err(|e| format!("token usage: {e}"))?;
            UserFile::new(&path).private().replace(json)?;
        }
        Ok(updated)
    }

    pub(crate) fn issue(&self, issue: &str) -> Result<Vec<UsageRecord>, String> {
        let files = match fs::read_dir(&self.dir) {
            Ok(files) => files,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("token usage: {error}")),
        };
        let mut records = Vec::new();
        for path in files.flatten().map(|entry| entry.path()) {
            if path.extension().is_some_and(|ext| ext == "json") {
                let ledger = read(&path)?;
                if ledger.issue.as_deref() == Some(issue) {
                    records.extend(ledger.records);
                }
            }
        }
        Ok(merge(records))
    }
}

fn read(path: &Path) -> Result<TaskLedger, String> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(TaskLedger::default()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// One record per request, oldest first. A fork copies its source's requests, which belong to
/// both conversations; a request logged while it streamed keeps its final count.
pub(crate) fn merge(records: impl IntoIterator<Item = UsageRecord>) -> Vec<UsageRecord> {
    let mut by_key: BTreeMap<String, UsageRecord> = BTreeMap::new();
    for record in records {
        match by_key.get_mut(&record.key) {
            Some(known) => {
                let mut conversations = std::mem::take(&mut known.conversations);
                conversations.extend(record.conversations.iter().cloned());
                if record.output > known.output {
                    *known = record;
                }
                known.conversations = conversations;
            }
            None => {
                by_key.insert(record.key.clone(), record);
            }
        }
    }
    let mut merged: Vec<_> = by_key.into_values().collect();
    merged.sort_by_key(|record| record.at);
    merged
}
