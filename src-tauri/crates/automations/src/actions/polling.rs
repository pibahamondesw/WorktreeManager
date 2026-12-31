//! The cycle the triggers of every polled service share: once a minute it finds the enabled
//! automations listening, polls what is due, backs off after failures or as long as the service
//! asks, and fires on the changes found. Each service only tells what to poll, how to read it and
//! which events it brings. One that keeps failing is told to the executor, for the Inbox. A panic
//! while polling a resource backs off like any other failure of it, so it stops neither its service
//! nor the others, and another credential does not wait for what the previous one could not read.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use tauri::Manager;
use wtm_base::service::{Service, ServiceError};

use super::circleci::{CircleciToken, CircleciTriggers, RestCircleci};
use super::events::EventRun;
use super::fire::{fire_trigger, Fired};
use super::github::{CliGithub, GithubTriggers};
use super::linear::{GraphqlLinear, LinearTriggers, SecretReader};
use super::*;
use crate::definition::AutomationEntry;
use crate::instants::{parse_rfc3339, rfc3339_millis};
use crate::outages::{out_of, service_settings, Reader, Unread};
use crate::watchers::retry_ms;

const TICK: Duration = Duration::from_secs(60);
pub(super) const INTERVAL_MS: u64 = 60 * 1000;
const MAX_BACKOFF_MS: u64 = 15 * 60 * 1000;

/// An enabled automation listening to a service, and its state when the poll started.
pub(super) type Enabled<'a> = (&'a AutomationDefinition, AutomationState);

/// The listeners of each resource a service polls on its own, such as a repository.
pub(super) type Listening<L> = BTreeMap<String, Vec<L>>;

/// A service whose changes fire automations.
pub(super) trait PolledService: Send {
    const SERVICE: Service;
    type Listener<'a>;

    fn listening<'a>(
        &mut self,
        firing: &Firing,
        enabled: Vec<Enabled<'a>>,
    ) -> Listening<Self::Listener<'a>>;

    fn automation<'a>(listener: &'a Self::Listener<'_>) -> &'a str;

    /// What `resource` is read with; `None` when there is none or the app cannot tell.
    fn credential(&self, resource: &str) -> Option<String>;

    fn interval_ms(&self, _resource: &str) -> u64 {
        INTERVAL_MS
    }

    /// Reads at once what the resources in `due` share, before each is polled.
    fn prepare(&mut self, _due: &Listening<Self::Listener<'_>>, _now: Timestamp) {}

    /// Fires the listeners on what is new in `resource` and moves their cursors past it.
    fn poll(
        &mut self,
        firing: &Firing,
        resource: &str,
        listeners: Vec<Self::Listener<'_>>,
    ) -> Result<Vec<EventRun>, ServiceError>;
}

/// When a resource was polled and when it can be again.
#[derive(Default)]
struct Schedule {
    credential: Option<String>,
    polled_at_ms: Option<i64>,
    failures: u32,
    retry_at_ms: Option<i64>,
}

impl Schedule {
    fn is_due(&self, now_ms: i64, interval_ms: u64) -> bool {
        let next = self
            .retry_at_ms
            .or_else(|| Some(self.polled_at_ms? + interval_ms as i64));
        next.map_or(true, |next| now_ms >= next)
    }

    fn succeeded(&mut self, now_ms: i64) {
        self.polled_at_ms = Some(now_ms);
        self.failures = 0;
        self.retry_at_ms = None;
    }

    fn failed(&mut self, error: &ServiceError, now_ms: i64) {
        self.failures += 1;
        let wait = retry_ms(error, INTERVAL_MS, self.failures, MAX_BACKOFF_MS);
        self.retry_at_ms = Some(now_ms + wait as i64);
    }
}

/// Fires automations on the changes of `S`, polling each of its resources when due.
pub(super) struct PolledTriggers<S> {
    pub(super) service: S,
    schedules: HashMap<String, Schedule>,
}

impl<S: PolledService> PolledTriggers<S> {
    pub(super) fn new(service: S) -> Self {
        Self {
            service,
            schedules: HashMap::new(),
        }
    }

    pub(super) fn poll(
        &mut self,
        store: &RunStore,
        executor: &dyn Executor,
        definitions: &[&AutomationDefinition],
        now: Timestamp,
    ) -> Vec<EventRun> {
        let firing = Firing {
            service: S::SERVICE,
            store,
            executor,
            now,
        };
        let now_ms = now.as_millisecond();
        let enabled = firing.enabled(definitions);
        let mut due = self.service.listening(&firing, enabled);
        due.retain(|resource, _| self.is_due(resource, now_ms));
        self.service.prepare(&due, now);
        let mut runs = Vec::new();
        for (resource, listeners) in due {
            let readers = readers(listeners.iter().map(S::automation));
            let polled = guarded(|| self.service.poll(&firing, &resource, listeners));
            let schedule = self.schedules.entry(resource.clone()).or_default();
            match polled {
                Ok(fired) => {
                    schedule.succeeded(now_ms);
                    runs.extend(fired);
                }
                Err(error) => {
                    schedule.failed(&error, now_ms);
                    if let Some(service) = out_of(&error, schedule.failures) {
                        executor.service_unread(Unread {
                            service: service_settings(service, &resource),
                            readers,
                            run_id: String::new(),
                        });
                    }
                    let failed = format!("Polling {} {resource} failed: {error}", S::SERVICE);
                    log::warn!("{failed}");
                }
            }
        }
        runs
    }

    fn is_due(&mut self, resource: &str, now_ms: i64) -> bool {
        let credential = self.service.credential(resource);
        let schedule = self.schedules.entry(resource.into()).or_default();
        if schedule.credential != credential {
            *schedule = Schedule {
                credential,
                ..Schedule::default()
            };
        }
        schedule.is_due(now_ms, self.service.interval_ms(resource))
    }
}

/// The automations whose triggers read a resource, once each.
fn readers<'a>(automations: impl Iterator<Item = &'a str>) -> Vec<Reader> {
    let automations: BTreeSet<&str> = automations.collect();
    let reader = |automation: &str| Reader {
        automation: automation.to_string(),
        item: None,
        waiting: None,
    };
    automations.into_iter().map(reader).collect()
}

/// What firing automations on the events of `service` takes.
pub(super) struct Firing<'a> {
    pub service: Service,
    pub store: &'a RunStore,
    pub executor: &'a dyn Executor,
    pub now: Timestamp,
}

impl Firing<'_> {
    /// The enabled automations listening to the service. Paused ones forget what they have seen,
    /// so changes made meanwhile never fire them.
    pub fn enabled<'a>(&self, definitions: &[&'a AutomationDefinition]) -> Vec<Enabled<'a>> {
        let mut enabled = Vec::new();
        for definition in definitions {
            if definition.trigger.event_types(self.service).is_empty() {
                continue;
            }
            match self.store.state(&definition.name) {
                Ok(state) if state.enabled => enabled.push((*definition, state)),
                Ok(mut state) => {
                    if state.forget_seen(self.service) {
                        self.save(definition, |state| {
                            state.forget_seen(self.service);
                        });
                    }
                }
                Err(error) => {
                    let unreadable =
                        format!("{} triggers of {}: {error}", self.service, definition.name);
                    log::warn!("{unreadable}");
                }
            }
        }
        enabled
    }

    /// The instant `cursor` holds. Without one, `start` saves the current one, from which
    /// `definition` listens to `resource`.
    pub fn seen_until(
        &self,
        definition: &AutomationDefinition,
        cursor: Option<&str>,
        resource: &str,
        start: impl FnOnce(&mut AutomationState, String),
    ) -> Option<Timestamp> {
        let seen_until = cursor.and_then(parse_rfc3339);
        if seen_until.is_none() {
            self.start(definition, resource, |state| {
                start(state, rfc3339_millis(self.now));
            });
        }
        seen_until
    }

    /// Saves with `start` that `definition` listens to `resource` from now on.
    pub fn start(
        &self,
        definition: &AutomationDefinition,
        resource: &str,
        start: impl FnOnce(&mut AutomationState),
    ) {
        let started = format!(
            "{} triggers of {} start on {resource} after {}",
            self.service,
            definition.name,
            rfc3339_millis(self.now)
        );
        log::info!("{started}");
        self.save(definition, start);
    }

    /// Changes what `definition` has seen of the service.
    pub fn save(
        &self,
        definition: &AutomationDefinition,
        change: impl FnOnce(&mut AutomationState),
    ) {
        let saved = self.store.writer(&definition.name).and_then(|writer| {
            let mut state = self.store.state(&definition.name)?;
            change(&mut state);
            writer.save_state(&state)
        });
        if let Err(error) = saved {
            let unsaved = format!(
                "{} cursor of {} not saved: {error}",
                self.service, definition.name
            );
            log::warn!("{unsaved}");
        }
    }

    /// Fires `definition` once per `trigger_key` with an event of the service. One that cannot
    /// fire is logged and skipped.
    pub fn fire(
        &self,
        definition: &AutomationDefinition,
        trigger_key: String,
        mut payload: Value,
    ) -> Option<EventRun> {
        payload["source"] = json!(self.service);
        let trigger = RunTrigger {
            source: RunSource::Event,
            trigger_key: trigger_key.clone(),
            scheduled_for: None,
            definition_hash: Some(definition.hash.clone()),
            test: false,
            task_id: None,
        };
        let fired = check_payload(Some(&payload)).and_then(|()| {
            let fired = Fired {
                trigger,
                payload: Some(payload),
                now: self.now,
            };
            fire_trigger(self.store, self.executor, definition, fired)
        });
        match fired {
            Ok(fired) => Some(EventRun {
                automation: definition.name.clone(),
                fired,
            }),
            Err(error) => {
                let not_fired = format!(
                    "{} could not fire on {trigger_key}: {error}",
                    definition.name
                );
                log::warn!("{not_fired}");
                None
            }
        }
    }
}

/// What `work` returns, or an error when it panics.
pub(super) fn guarded<T, E: From<String>>(work: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|panic| {
        let cause = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("unknown cause");
        Err(format!("stopped unexpectedly: {cause}").into())
    })
}

/// Starts the triggers of every service. The Linear keys belong to the app; the tokens only
/// automations use are among its managed state.
pub fn start<R: Runtime>(
    app: &AppHandle<R>,
    executor: Arc<dyn Executor>,
    linear_keys: SecretReader,
) -> Result<(), String> {
    for service in Service::all() {
        match service {
            Service::Github => {
                let github = GithubTriggers::new(Arc::new(CliGithub::default()));
                keep_polling(app, &executor, github)?;
            }
            Service::Linear => {
                let linear = GraphqlLinear::new(linear_keys.clone());
                keep_polling(app, &executor, LinearTriggers::new(Arc::new(linear)))?;
            }
            Service::Circleci => {
                let token = app.state::<CircleciToken>().inner().clone();
                let circleci = RestCircleci::new(Arc::new(move || token.read()));
                keep_polling(app, &executor, CircleciTriggers::new(Arc::new(circleci)))?;
            }
            Service::Slack => slack::listen::start(app, &executor)?,
        }
    }
    Ok(())
}

/// Polls `service` once a minute, on a thread of its own, for as long as the app runs.
pub(super) fn keep_polling<R: Runtime, S: PolledService + 'static>(
    app: &AppHandle<R>,
    executor: &Arc<dyn Executor>,
    service: S,
) -> Result<Arc<Mutex<PolledTriggers<S>>>, String> {
    let store = RunStore::of(app)?;
    let triggers = Arc::new(Mutex::new(PolledTriggers::new(service)));
    let (app, executor, polled) = (app.clone(), executor.clone(), triggers.clone());
    thread::spawn(move || loop {
        poll_once(&app, &store, executor.as_ref(), &polled);
        thread::sleep(TICK);
    });
    Ok(triggers)
}

fn poll_once<R: Runtime, S: PolledService>(
    app: &AppHandle<R>,
    store: &RunStore,
    executor: &dyn Executor,
    triggers: &Mutex<PolledTriggers<S>>,
) {
    let polled = guarded(|| {
        let entries = definition::load_current(app)?;
        locked(triggers).poll(store, executor, &valid(&entries), now());
        Ok::<_, String>(())
    });
    if let Err(error) = polled {
        let failed = format!("{} triggers could not poll: {error}", S::SERVICE);
        log::warn!("{failed}");
    }
}

/// A panic while it was held leaves the triggers usable: what they had not saved is read again.
pub(super) fn locked<T>(triggers: &Mutex<T>) -> MutexGuard<'_, T> {
    triggers.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn valid(entries: &[AutomationEntry]) -> Vec<&AutomationDefinition> {
    entries
        .iter()
        .filter_map(|entry| entry.definition.as_ref())
        .collect()
}
