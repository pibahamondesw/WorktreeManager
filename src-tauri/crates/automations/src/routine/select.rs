//! A `select` step: the run takes one item from the queue and its later steps work on it. The run
//! log keeps it as `item_defined`, recorded with the automation's lock, so no other run takes it
//! and an attempt the app quit after taking it goes on with it.

use std::time::Duration;

use super::super::definition::SelectStep;
use super::super::pipeline::{Execution, StepRequest};
use super::super::selector::claim::{claim, Claim, Claimant};
use super::super::selector::{SelectionPass, SelectionPolicy};
use super::super::store::events::{DefinedItem, ProcessEnd, RunEvent, StepOutcome};
use super::campaign::QueueRead;
use super::commands::Item;
use super::selection_agent::SelectionAttempt;
use super::{failed, report, ItemSteps};

impl ItemSteps<'_> {
    pub(super) fn select(
        &mut self,
        request: &StepRequest,
        select: &SelectStep,
        remaining: Duration,
    ) -> Execution {
        let taken = match self.taken_before_quitting(request) {
            Some(taken) => Ok(Claim::Item(taken)),
            None => self.take_from_queue(request, select, remaining),
        };
        let finished = match taken {
            Ok(Claim::Item(taken)) => self.work_on(request, &taken),
            Ok(Claim::Nothing(why)) => {
                self.took_nothing = true;
                Ok(report(ProcessEnd::Exited, StepOutcome::Noop, Some(why)))
            }
            Err(error) => Err(error),
        };
        Execution::Finished(finished.unwrap_or_else(|error| failed(ProcessEnd::Exited, error)))
    }

    fn taken_before_quitting(&self, request: &StepRequest) -> Option<DefinedItem> {
        self.run_history()
            .into_iter()
            .find_map(|logged| match logged.event {
                RunEvent::ItemDefined {
                    step,
                    attempt,
                    defined,
                    ..
                } if step == request.step.id && attempt == request.attempt => Some(defined),
                _ => None,
            })
    }

    /// While an agent the routine needs is out of service the run takes nothing, unless it brings
    /// an event no later run would see.
    fn take_from_queue(
        &self,
        request: &StepRequest,
        select: &SelectStep,
        remaining: Duration,
    ) -> Result<Claim, String> {
        let executor = self.executor;
        let definition = self.definition;
        let name = &self.request.automation;
        let outage = self
            .payload
            .is_none()
            .then(|| executor.outage_of(definition));
        if let Some(outage) = outage.flatten() {
            return Ok(Claim::Nothing(outage.cause()));
        }
        let state = executor.store.state(name)?;
        let changed = state.changed_variables();
        let policy = SelectionPolicy {
            active_pool: definition.active_pool(&changed),
            open_prs: definition.open_prs_pool(&changed),
            max_new_items: None,
            exclusive_on: select.exclusive_on.clone(),
            complete_when_empty: definition.completion.selector_empty,
        };
        let pass = SelectionPass {
            store: &executor.store,
            automation: name,
            run_id: &self.request.run_id,
            policy: &policy,
        };
        let variables = executor.store.run(name, &self.request.run_id)?.variables;
        let timeout = request.step.timeout_secs.map(Duration::from_secs);
        let queue = executor.queue(&QueueRead {
            definition,
            source: &select.source,
            request: self.request,
            variables: &variables,
            timeout: timeout.unwrap_or(remaining).min(remaining),
            recorded_as: SelectionAttempt {
                item: request.item,
                step: &request.step.id,
                attempt: request.attempt,
            },
        });
        let claimant = Claimant {
            step: &request.step.id,
            attempt: request.attempt,
            test: self.request.test,
        };
        let claimed = claim(
            &pass,
            &claimant,
            queue.as_ref(),
            executor.pull_requests.as_ref(),
        )?;
        if matches!(claimed, Claim::Item(_)) && !self.request.test {
            executor.refill(name);
        }
        Ok(claimed)
    }

    fn work_on(
        &mut self,
        request: &StepRequest,
        taken: &DefinedItem,
    ) -> Result<super::StepReport, String> {
        let item = Item::from(taken);
        self.commands.context_mut().define_item(&item)?;
        self.defined = Some(item);
        self.evidence.push(RunEvent::StepOutput {
            item: request.item.to_string(),
            step: request.step.id.clone(),
            attempt: request.attempt,
            reply: None,
            result: serde_json::to_value(taken).ok(),
        });
        Ok(report(ProcessEnd::Exited, StepOutcome::Success, None))
    }
}
