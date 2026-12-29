//! `wtm automation fire`: external callers start a run with source `cli`, deduplicated by the
//! trigger key they pass.

use super::*;

const MAX_TRIGGER_KEY_CHARS: usize = 200;

#[derive(Debug, PartialEq, Serialize)]
pub struct FiredRun {
    #[serde(flatten)]
    pub run: StartedRun,
    /// The key had already fired: `run` is the existing run and nothing new started.
    pub deduped: bool,
}

/// Claims the run for `key` and hands it to `executor` without waiting for it. A key that already
/// fired returns its run; a paused automation or one over its capacity records a skipped run.
pub fn fire(
    store: &RunStore,
    executor: &dyn Executor,
    definition: &AutomationDefinition,
    key: &str,
    payload: Option<Value>,
    now: Timestamp,
) -> Result<FiredRun, String> {
    let name = &definition.name;
    if !definition.trigger.cli {
        return Err(format!(
            "{name} does not accept wtm automation fire; declare trigger.cli: true"
        ));
    }
    check_trigger_key(key)?;
    check_payload(payload.as_ref())?;
    let trigger = RunTrigger {
        source: RunSource::Cli,
        trigger_key: format!("cli:{key}"),
        scheduled_for: None,
        definition_hash: Some(definition.hash.clone()),
        test: false,
        task_id: None,
    };
    let fired = Fired {
        trigger,
        payload,
        now,
    };
    fire_trigger(store, executor, definition, fired)
}

/// A trigger firing with the untrusted data it carries.
pub(super) struct Fired {
    pub trigger: RunTrigger,
    pub payload: Option<Value>,
    pub now: Timestamp,
}

/// Claims the run for the trigger key and launches it, unless the key already fired or the
/// automation is archived. A paused automation records it skipped. Without a free slot, or behind
/// others waiting for one, an event is queued; any other trigger is skipped.
pub(super) fn fire_trigger(
    store: &RunStore,
    executor: &dyn Executor,
    definition: &AutomationDefinition,
    fired: Fired,
) -> Result<FiredRun, String> {
    let name = &definition.name;
    let writer = store.writer(name)?;
    archive::ensure_unarchived(store, name)?;
    let active = active_runs(store, name)?;
    let keys = ConcurrencyKeys::of(definition, &store.state(name)?);
    let key = keys.key(&fired.trigger, fired.payload.as_ref());
    let run_id = match writer.claim_keyed(fired.trigger.clone(), key.clone())? {
        Claim::Existing(run_id) => return existing(store, name, &run_id),
        Claim::Created(run_id) => run_id,
    };
    let state = limits::enforce(store, &writer, name, &definition.completion, fired.now)?;
    let event = fired
        .payload
        .as_ref()
        .filter(|_| state.enabled && fired.trigger.source == RunSource::Event);
    if let Some(payload) = event {
        let behind = queue::has_queued(store, name)?.then_some(SkipReason::Capped);
        let skip = queue::event_skip(store, definition, &state, &active, &key)?;
        if let Some(reason) = skip.or(behind) {
            queue::enqueue(store, &writer, name, &run_id, reason, payload)?;
            drop(writer);
            queue::start_queued(store, executor, definition, fired.now)?;
            let run = existing(store, name, &run_id)?;
            return Ok(FiredRun {
                deduped: false,
                ..run
            });
        }
    }
    let skip = match event {
        _ if !state.enabled => Some(SkipReason::Paused),
        Some(_) => None,
        None => capacity_skip(store, &Automation::of(definition, &state), &active, &key),
    };
    let request = run_request(definition, run_id, false, fired.now);
    let run = launch(writer, executor, request, skip, fired.payload)?;
    Ok(FiredRun {
        run,
        deduped: false,
    })
}

fn existing(store: &RunStore, name: &str, run_id: &str) -> Result<FiredRun, String> {
    let run = store.run(name, run_id)?;
    Ok(FiredRun {
        run: StartedRun {
            run_id: run.id,
            status: run.status,
            skip_reason: run.skip_reason,
        },
        deduped: true,
    })
}

fn check_trigger_key(key: &str) -> Result<(), String> {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "._:/@-".contains(c);
    if key.is_empty() || key.chars().count() > MAX_TRIGGER_KEY_CHARS || !key.chars().all(allowed) {
        return Err(
            "The trigger key must be 1 to 200 characters from A-Z, a-z, 0-9 and . _ : / @ -".into(),
        );
    }
    Ok(())
}

#[tauri::command]
pub async fn automation_fire<R: Runtime>(
    app: AppHandle<R>,
    engine: State<'_, AutomationEngine>,
    name: String,
    key: String,
    payload: Option<Value>,
) -> Result<FiredRun, String> {
    let executor = engine.0.clone();
    blocking(move || {
        let definition = valid_definition(&app, &name)?;
        let store = RunStore::of(&app)?;
        fire(&store, executor.as_ref(), &definition, &key, payload, now())
    })
    .await
}
