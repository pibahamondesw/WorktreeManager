//! The runs the Inbox reads its entries from.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use tauri::{AppHandle, Runtime};

use crate::actions::intervene::{blocked_by, taken_over};
use crate::routine::COST_BUDGET;
use crate::scheduler::is_active;
use crate::store::events::{ItemState, ItemStatus, RunState, StepStatus};
use crate::store::RunStore;

/// The size and modification time of a run's log, which any new event changes.
type LogStamp = (u64, SystemTime);

/// Logs of runs the Inbox left out, as they were when read, so listing it again reads only the
/// ones written since. A run left out stays so while its log is the same, as the page only moves on.
static LEFT_OUT: Mutex<BTreeMap<PathBuf, LogStamp>> = Mutex::new(BTreeMap::new());

/// The newest `limit` runs, then every earlier one that may wait for the owner or that ended after
/// those started, so the result of one answered late shows too. Newest first.
pub fn inbox_runs(store: &RunStore, name: &str, limit: usize) -> Result<Vec<RunState>, String> {
    let page = store.list_runs(name, None, limit)?;
    let mut runs = page.runs;
    let Some(oldest_listed) = page.next_before else {
        return Ok(runs);
    };
    let mut earlier = store.run_ids(name)?;
    earlier.retain(|id| *id < oldest_listed);
    earlier.sort_unstable_by(|a, b| b.cmp(a));
    for id in earlier {
        runs.extend(earlier_run(store, name, &id, &oldest_listed)?);
    }
    Ok(runs)
}

fn earlier_run(
    store: &RunStore,
    name: &str,
    id: &str,
    oldest_listed: &str,
) -> Result<Option<RunState>, String> {
    let log = store.events_path(name, id)?;
    let stamp = log_stamp(&log);
    if stamp.is_some() && LEFT_OUT.lock().unwrap().get(&log).copied() == stamp {
        return Ok(None);
    }
    let run = match store.run(name, id) {
        Ok(run) => run,
        Err(error) => {
            let skipped = format!("{name}/{id}: {error}");
            log::warn!("Skipping unreadable automation run {skipped}");
            return Ok(None);
        }
    };
    if may_wait_for_owner(&run) || ended_after(&run, oldest_listed) {
        return Ok(Some(run));
    }
    if let Some(stamp) = stamp {
        LEFT_OUT.lock().unwrap().insert(log, stamp);
    }
    Ok(None)
}

fn log_stamp(log: &Path) -> Option<LogStamp> {
    let metadata = fs::metadata(log).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

/// Whether the owner can still answer, hand back or continue an item of the run. A
/// routine's waits end with its run.
fn may_wait_for_owner(run: &RunState) -> bool {
    let waits_go_on = is_active(run.status) || !run.is_routine();
    let pending = |item: &ItemState| {
        (waits_go_on && waits(item)) || taken_over(item) || blocked_by(item, COST_BUDGET)
    };
    run.items.iter().any(pending)
}

/// Whether the item rests on a step that waits; one with `capacity: hold` keeps its item active.
fn waits(item: &ItemState) -> bool {
    let attempt_waits = || {
        let last = item.steps.last();
        last.is_some_and(|attempt| attempt.status == StepStatus::Waiting)
    };
    item.status == ItemStatus::Waiting || (item.status == ItemStatus::Active && attempt_waits())
}

/// Whether the run ended once the one with `run_id`, which starts with its claim time, existed.
fn ended_after(run: &RunState, run_id: &str) -> bool {
    run.ended_at_ms
        .is_some_and(|ended| format!("{ended:013}").as_str() > run_id)
}

#[tauri::command]
pub async fn automation_inbox_runs<R: Runtime>(
    app: AppHandle<R>,
    name: String,
    limit: usize,
) -> Result<Vec<RunState>, String> {
    let store = RunStore::of(&app)?;
    tauri::async_runtime::spawn_blocking(move || inbox_runs(&store, &name, limit))
        .await
        .map_err(|_| "Could not list the Inbox runs".to_string())?
}

#[cfg(test)]
mod tests;
