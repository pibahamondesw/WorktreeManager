//! `wait` and `approval` steps of an item. An attempt that cannot end yet parks the item: its
//! thread ends and the scheduler's tick, or a signal, drives it again once the wait can end.

use std::time::SystemTime;

use super::super::command::CommandContext;
use super::super::definition::{AutomationDefinition, Step, StepKind, WaitStep};
use super::super::outages::{out_of, service_settings, Reader, Unread};
use super::super::outputs::StepOutputs;
use super::super::pipeline::{Execution, StepReport, StepRequest};
use super::super::publish::published_values;
use super::super::scheduler::{fail_item, is_active, RunRequest, DEFINITION_CHANGED_CAUSE};
use super::super::store::events::{
    awaits_slot, ArmedWait, FailureReason, ItemState, ItemStatus, LoggedEvent, ProcessEnd,
    RunEvent, RunState, StepOutcome, ROUTINE_ITEM,
};
use super::super::wait::{self, parked_on, Ended, WaitLog, Watch, WatchScripts};
use super::calls::call_ended;
use super::commands::{Item, ItemScope};
use super::defined;
use super::{
    failed, render_partially, run_variables, DrivenItem, Ending, ItemSteps, ResolvedTask,
    RoutineExecutor,
};

impl RoutineExecutor {
    /// Drives again each parked item whose wait can end now.
    pub(super) fn wake_ready(&self) {
        let parked: Vec<_> = self.parked.lock().unwrap().clone().into_iter().collect();
        for (key, request) in parked {
            let ready = self.ready(&key, &request);
            if ready == Ok(false) || self.parked.lock().unwrap().remove(&key).is_none() {
                continue;
            }
            let (automation, run_id, item) = key;
            match ready {
                Ok(_) => self.wake(request, item),
                Err(error) => {
                    log::warn!(
                        "Automation item {automation}/{run_id}/{item} stopped waiting: {error}"
                    )
                }
            }
        }
        self.watchers.flush();
    }

    /// A changed definition wakes the item too: driving it reports why it cannot go on.
    fn ready(&self, key: &DrivenItem, request: &RunRequest) -> Result<bool, String> {
        let (automation, run_id, item) = key;
        let run = self.store.run(automation, run_id)?;
        let Some(definition) = self.pinned(request, &run) else {
            return Ok(true);
        };
        if run.is_routine() && !is_active(run.status) {
            return Err(format!("its run is {:?}", run.status).to_lowercase());
        }
        let history = self.store.events(automation, run_id)?;
        let (step_id, attempt) = parked_on(&history, item).ok_or("it no longer waits")?;
        let step = definition.steps.iter().find(|step| step.id == step_id);
        let Some(step) = step else { return Ok(true) };
        if let StepKind::Agent(agent) = &step.kind {
            return Ok(self.store.outage(&agent.agent).is_none());
        }
        let log = WaitLog::of(&history, item, &step_id, attempt);
        if let StepKind::Publish(_) = step.kind {
            let armed = log.armed.unwrap_or_default();
            let held = armed.agent_out.is_some_and(|id| {
                let service = (id.as_str(), armed.agent_out_provider.as_deref());
                self.store.is_out(service)
            });
            return Ok(!held);
        }
        if let StepKind::Call(_) = step.kind {
            return Ok(log.armed.is_none() || call_ended(&self.store, &log, now_ms()).is_some());
        }
        let task = match &step.kind {
            StepKind::Wait(WaitStep::Event { .. }) => self.waiting_task(&run, item),
            _ => None,
        };
        let scripts = match &task {
            Some(task) => {
                let scope = self.resting_scope(&definition, request, &run, &history, item, task)?;
                Some(scripts(&definition, request, item, step, attempt, scope))
            }
            None => None,
        };
        let now = now_ms();
        let watch = Watch {
            item,
            armed_at_ms: log.armed_at_ms.unwrap_or(now),
            now_ms: now,
            timeout_at_ms: log.armed.as_ref().and_then(|armed| armed.timeout_at_ms),
            history: &history,
            task: task.as_ref(),
            repos: &definition.target.repos,
            test: request.test,
            wait_per_head_secs: definition.budgets.wait_per_head_secs,
            scripts,
        };
        let ready = wait::resolve(step, &log, now, &self.watchers, &watch).is_some();
        if !ready {
            let unread = self.watchers.unread(step, &watch);
            if let Some(service) = unread.and_then(|(failures, error)| out_of(&error, failures)) {
                let service = service_settings(service, &definition.target.workspace_id);
                self.confirm_unread(Unread {
                    service,
                    readers: vec![waiting_reader(key, &run)],
                    run_id: run_id.clone(),
                });
            }
        }
        Ok(ready)
    }

    /// What the parked item's steps would see, from the log, without writing its data file.
    fn resting_scope(
        &self,
        definition: &AutomationDefinition,
        request: &RunRequest,
        run: &RunState,
        history: &[LoggedEvent],
        item: &str,
        task: &ResolvedTask,
    ) -> Result<ItemScope, String> {
        let state = run
            .items
            .iter()
            .find(|state| state.id == item)
            .ok_or("it is not in its run")?;
        let run_dir = self.store.run_dir(&request.automation, &request.run_id)?;
        let variables = run_variables(definition, request, &run.variables);
        let mut scope = ItemScope::new(&run_dir, variables, task, &Item::from(state));
        let (defined, edited) = defined::logged_item(history, item, &definition.steps);
        if let Some(defined) = &defined {
            scope.define(defined);
        }
        scope.edit(&edited);
        scope.show_outputs(&StepOutputs::from_log(history, item));
        Ok(scope)
    }

    /// The task the item works in: its own in a campaign, the run's in a routine.
    fn waiting_task(&self, run: &RunState, item: &str) -> Option<ResolvedTask> {
        let own = run.items.iter().find(|state| state.id == item);
        let task_id = own.and_then(|state| state.task_id.as_deref());
        self.tasks.get(task_id.or(run.task_id.as_deref())?).ok()
    }

    /// The waiting items of a completed campaign run, or the waiting item of a running routine
    /// run, whose definition changed adopt the current one when it still has their step with the
    /// same id and kind, and re-arm their wait with it; a campaign's items also adopt a routine,
    /// never the reverse. The rest fail so a retry can take them from their wait step, and a
    /// routine's run fails with them. The run
    /// pins one definition, so it adopts only once none of its items is driven on the one it
    /// pinned: until then `items` stay parked. Items woken together go on with the definition the
    /// first of them adopted.
    pub(super) fn adopt_current_definition(
        &self,
        request: &RunRequest,
        items: &[String],
    ) -> Result<(), String> {
        let adoption = self.adoption.lock().unwrap();
        let run = &self.store.run(&request.automation, &request.run_id)?;
        if self.pinned(request, run).is_some() {
            drop(adoption);
            return self.redrive(request, items, false);
        }
        if run.waits_for_agent() || handed_back(run, items) {
            drop(adoption);
            return self.fail_without_definition(request, run, items);
        }
        let routine = is_waiting_routine(run);
        if is_active(run.status) != routine {
            return Err("its definition changed".into());
        }
        if run.items.iter().any(goes_on_pinned) {
            self.park_again(request, run, items);
            return Ok(());
        }
        let name = &request.automation;
        let current = self.definitions.current(name);
        let adoptable = current.filter(|definition| !routine || definition.selector.is_none());
        let history = self.store.events(name, &run.id)?;
        let writer = self.store.writer(name)?;
        let mut adopted = Vec::new();
        for item in waiting(run) {
            match &adoptable {
                Some(definition) if keeps_its_wait(definition, &history, item) => {
                    adopted.push(item.id.clone());
                }
                _ => fail_item(&writer, run, item, DEFINITION_CHANGED_CAUSE)?,
            }
        }
        let adopting = adoptable.filter(|_| !adopted.is_empty());
        if let Some(definition) = &adopting {
            self.keep(definition);
            let event = RunEvent::DefinitionAdopted {
                definition_hash: definition.hash.clone(),
                items: adopted.clone(),
            };
            writer.append(&run.id, &event)?;
        }
        drop(writer);
        drop(adoption);
        if routine && adopting.is_none() {
            return self.finish(request, Ending::Failed(FailureReason::DefinitionChanged));
        }
        (self.runs_changed)(name);
        let Some(definition) = adopting else {
            return Ok(());
        };
        let driven: Vec<String> = adopted
            .into_iter()
            .filter(|item| items.contains(item) || self.unpark(request, item))
            .collect();
        let request = RunRequest {
            definition_hash: definition.hash,
            ..request.clone()
        };
        self.redrive(&request, &driven, false)
    }

    /// An item that waited for an agent or was handed back goes on with the definition its run
    /// kept; without that text it fails, for a retry to choose another.
    fn fail_without_definition(
        &self,
        request: &RunRequest,
        run: &RunState,
        items: &[String],
    ) -> Result<(), String> {
        self.park_again(request, run, items);
        let writer = self.store.writer(&request.automation)?;
        let held = run
            .items
            .iter()
            .filter(|item| item.waits_for_agent() || item.goes_on_handed_back());
        for item in held.filter(|item| items.contains(&item.id)) {
            self.unpark(request, &item.id);
            fail_item(&writer, run, item, DEFINITION_CHANGED_CAUSE)?;
        }
        drop(writer);
        (self.runs_changed)(&request.automation);
        self.finish(request, Ending::Failed(FailureReason::DefinitionChanged))
    }

    fn park_again(&self, request: &RunRequest, run: &RunState, items: &[String]) {
        let mut parked = self.parked.lock().unwrap();
        for item in waiting(run).filter(|item| items.contains(&item.id)) {
            let key = (
                request.automation.clone(),
                request.run_id.clone(),
                item.id.clone(),
            );
            parked.insert(key, request.clone());
        }
    }

    /// Whether the item was parked, so that whoever unparks it drives it.
    fn unpark(&self, request: &RunRequest, item: &str) -> bool {
        let key = (
            request.automation.clone(),
            request.run_id.clone(),
            item.to_string(),
        );
        self.parked.lock().unwrap().remove(&key).is_some()
    }

    /// The Inbox learns at once that what it showed as waiting is moving on.
    fn wake(&self, request: RunRequest, item: String) {
        self.drive_items_again(request, vec![item]);
    }
}

impl ItemSteps<'_> {
    /// Arms the attempt the first time and ends it when its wait can end; otherwise the item
    /// parks.
    pub(super) fn wait(&mut self, request: &StepRequest) -> Execution {
        self.try_wait(request)
            .unwrap_or_else(|error| Execution::Finished(failed(ProcessEnd::Crashed, error)))
    }

    fn try_wait(&mut self, request: &StepRequest) -> Result<Execution, String> {
        let (automation, run_id) = (&self.request.automation, &self.request.run_id);
        let history = self.log.store.events(automation, run_id)?;
        let mut log = WaitLog::of(&history, request.item, &request.step.id, request.attempt);
        let now = now_ms();
        if log.armed.is_none() {
            log.armed_at_ms = Some(now);
            let armed = self.armed(request, now, &history);
            self.evidence.push(RunEvent::WaitArmed {
                item: request.item.to_string(),
                step: request.step.id.clone(),
                attempt: request.attempt,
                wait: armed.clone(),
            });
            log.armed = Some(armed);
        }
        let watch = Watch {
            item: request.item,
            armed_at_ms: log.armed_at_ms.unwrap_or(now),
            now_ms: now,
            timeout_at_ms: log.armed.as_ref().and_then(|armed| armed.timeout_at_ms),
            history: &history,
            task: self.missing_task.is_none().then_some(&self.task),
            repos: &self.definition.target.repos,
            test: self.request.test,
            wait_per_head_secs: self.definition.budgets.wait_per_head_secs,
            scripts: Some(self.scripts(request)?),
        };
        let ended = wait::resolve(request.step, &log, now, self.watchers, &watch);
        self.watchers.flush();
        let Some(ended) = ended else {
            self.parked = true;
            return Ok(Execution::Parked);
        };
        Ok(Execution::Finished(self.ended(request, ended)?))
    }

    fn scripts(&self, request: &StepRequest) -> Result<WatchScripts<'_>, String> {
        let context = self.commands.context();
        let scope = ItemScope {
            variables: context.variables().to_vec(),
            env: context.env(request)?,
        };
        Ok(scripts(
            self.definition,
            self.request,
            request.item,
            request.step,
            request.attempt,
            scope,
        ))
    }

    /// An approval's title and detail render with the item's variables and what its effects
    /// published; a placeholder without a value stays as written and is recorded.
    fn armed(&self, request: &StepRequest, now: u64, history: &[LoggedEvent]) -> ArmedWait {
        let StepKind::Approval(approval) = &request.step.kind else {
            return wait::arm(request.step, now, None);
        };
        let mut variables = self.commands.context().variables().to_vec();
        variables.extend(
            published_values(history, request.item)
                .into_iter()
                .map(|(name, value)| (name.to_string(), value)),
        );
        let (title, mut unrendered) = render_partially(&approval.title, &variables);
        let detail = approval.detail.as_ref().map(|detail| {
            let (detail, problems) = render_partially(detail, &variables);
            unrendered.extend(problems);
            detail
        });
        if !unrendered.is_empty() {
            let kept = unrendered.join("; ");
            log::warn!(
                "Automation {}/{} approval {} of item {} kept placeholders: {kept}",
                self.request.automation,
                self.request.run_id,
                request.step.id,
                request.item,
            );
        }
        ArmedWait {
            detail,
            unrendered,
            ..wait::arm(request.step, now, Some(title))
        }
    }

    /// The answer or signal becomes the attempt's result, and edited params the item's data.
    pub(super) fn ended(
        &mut self,
        request: &StepRequest,
        ended: Ended,
    ) -> Result<StepReport, String> {
        let process_end = if ended.timed_out() {
            ProcessEnd::TimedOut
        } else {
            ProcessEnd::Exited
        };
        if let StepKind::Approval(approval) = &request.step.kind {
            if ended.outcome == StepOutcome::Success {
                let data = wait::approved_data(approval, ended.output.as_ref());
                self.commands.context_mut().edit_item_data(&data)?;
            }
        }
        if let Some(output) = &ended.output {
            self.evidence.push(RunEvent::StepOutput {
                item: request.item.to_string(),
                step: request.step.id.clone(),
                attempt: request.attempt,
                reply: None,
                result: Some(output.clone()),
            });
        }
        Ok(StepReport {
            process_end,
            exit_code: None,
            outcome: ended.outcome,
            verdict: ended.verdict,
            cause: ended.cause,
            head: None,
        })
    }
}

/// Whether the run is a routine's whose item rests on a wait: such a run stays active meanwhile.
pub(in super::super) fn is_waiting_routine(run: &RunState) -> bool {
    run.is_routine() && waiting(run).next().is_some()
}

fn waiting(run: &RunState) -> impl Iterator<Item = &ItemState> {
    run.items
        .iter()
        .filter(|item| item.status == ItemStatus::Waiting)
}

fn handed_back(run: &RunState, items: &[String]) -> bool {
    run.items
        .iter()
        .any(|item| items.contains(&item.id) && item.goes_on_handed_back())
}

/// An item driven, or about to be, on the definition its run pinned.
fn goes_on_pinned(item: &ItemState) -> bool {
    let queued = item.status == ItemStatus::Queued && !awaits_slot(item);
    queued || matches!(item.status, ItemStatus::Active | ItemStatus::Paused)
}

/// Whether `definition` still has the step the item waits on, with its kind: an `approval`
/// armed with its title, a `call` armed with its run, else a `wait`.
fn keeps_its_wait(
    definition: &AutomationDefinition,
    history: &[LoggedEvent],
    item: &ItemState,
) -> bool {
    parked_on(history, &item.id).is_some_and(|(step_id, attempt)| {
        let armed = item
            .steps
            .iter()
            .find(|armed| armed.step == step_id && armed.attempt == attempt)
            .and_then(|armed| armed.wait.as_ref());
        let approval = armed.is_some_and(|wait| wait.title.is_some());
        let call = armed.is_some_and(|wait| wait.call.is_some());
        let same_kind = |step: &Step| match step.kind {
            StepKind::Approval(_) => approval,
            StepKind::Call(_) => call,
            StepKind::Wait(_) => !approval && !call,
            _ => false,
        };
        let kept = |step: &Step| step.id == step_id && same_kind(step);
        definition.steps.iter().any(kept)
    })
}

/// The waiting `item` as the owner knows it: a routine has only one, which needs no name.
fn waiting_reader((automation, run_id, item): &DrivenItem, run: &RunState) -> Reader {
    let state = run.items.iter().find(|state| state.id == *item);
    let title = state.and_then(|state| state.title.clone());
    let named = item != ROUTINE_ITEM || title.is_some();
    Reader {
        automation: automation.clone(),
        item: named.then(|| title.unwrap_or_else(|| item.clone())),
        waiting: Some((run_id.clone(), item.clone())),
    }
}

fn scripts<'a>(
    definition: &'a AutomationDefinition,
    request: &RunRequest,
    item: &str,
    step: &Step,
    attempt: u32,
    scope: ItemScope,
) -> WatchScripts<'a> {
    WatchScripts {
        folder: &definition.folder,
        attempt: format!(
            "{:?}",
            (
                &request.automation,
                &request.run_id,
                item,
                &step.id,
                attempt
            )
        ),
        variables: scope.variables,
        env: scope.env,
    }
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}
