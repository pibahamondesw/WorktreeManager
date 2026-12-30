//! Steps whose agent, GitHub or Linear is out of service: the attempt waits without spending its
//! retries, its active time or the run's deadline, and goes on once a short turn of the agent, or
//! a query to the service, works again.

use std::fs;
use std::thread;
use std::time::Duration;

use super::super::definition::{AgentSettings, AgentStep, AutomationDefinition};
use super::super::outages::{service_block, Outage, Refusal};
use super::super::pipeline::{Execution, StepRequest};
use super::super::store::events::{ArmedWait, RunEvent};
use super::waits::now_ms;
use super::{agents, ItemSteps, ResolvedTask, RoutineExecutor, SessionLaunch};
use wtm_base::agent_session::{AgentBlock, TurnEnd};
use wtm_base::service::{Service, ServiceError};

const CHECK_PROMPT: &str = "Reply with exactly: OK";
const CHECK_TIMEOUT: Duration = Duration::from_secs(120);
const CHECK_DIR: &str = ".agent-check";

impl RoutineExecutor {
    /// The outage of an agent `definition` needs, which holds `automation` back from now on.
    pub(super) fn outage_of(&self, definition: &AutomationDefinition) -> Option<Outage> {
        agents(definition).find_map(|agent| self.held_by(agent, &definition.name))
    }

    pub(super) fn held_by(&self, agent: &AgentSettings, automation: &str) -> Option<Outage> {
        let outage = self.store.outage(agent)?;
        if outage.automations.iter().any(|held| held == automation) {
            return Some(outage);
        }
        let held = self.store.hold_for_outage(&outage, automation);
        held.unwrap_or_else(|error| {
            log::warn!("Automation {automation} is not listed as held back: {error}");
            Some(outage)
        })
    }

    pub(super) fn report_outage(&self, refusal: &Refusal) -> Result<Outage, String> {
        let outage = self.store.report_outage(refusal, now_ms())?;
        (self.runs_changed)(refusal.automation);
        Ok(outage)
    }

    /// Checks again, each on a thread of its own, the agents whose outage is due for it.
    pub(super) fn check_outages(&self) {
        let outages = self.store.outages().unwrap_or_default();
        for outage in outages {
            let due = outage.next_check_ms <= now_ms();
            let checked = format!("{:?}", outage.service());
            if !due || !self.checking.lock().unwrap().insert(checked.clone()) {
                continue;
            }
            let executor = self.clone();
            thread::spawn(move || {
                if let Err(error) = executor.check_outage(&outage) {
                    let agent = &outage.agent;
                    log::warn!("Agent {agent} was not checked: {error}");
                }
                executor.checking.lock().unwrap().remove(&checked);
            });
        }
    }

    fn check_outage(&self, outage: &Outage) -> Result<(), String> {
        let end = self.holds_work(outage).then(|| {
            let (_, workspace) = outage.service();
            match outage.external() {
                Some(Service::Github) => answered(self.forge.check()),
                Some(Service::Linear) => answered(
                    self.item_sources
                        .linear
                        .check(workspace.unwrap_or_default()),
                ),
                _ => self.check_turn(outage),
            }
        });
        if self.halted() {
            return Ok(());
        }
        let block = match end {
            Some(TurnEnd::Blocked(block)) => Some(block),
            Some(TurnEnd::Completed { error: None, .. }) | None => return self.recovered(outage),
            Some(_) if outage.is_unclear() => return self.recovered(outage),
            Some(_) => None,
        };
        self.store
            .outage_goes_on(outage, block.as_ref(), now_ms())?;
        (self.runs_changed)(&outage.automations[0]);
        Ok(())
    }

    /// Whether something still waits for the agent; otherwise the next refused turn finds out.
    fn holds_work(&self, outage: &Outage) -> bool {
        let parked = self.parked.lock().unwrap();
        outage.automations.iter().any(|automation| {
            let enabled = self
                .store
                .state(automation)
                .is_ok_and(|state| state.enabled);
            enabled || parked.keys().any(|(owner, _, _)| owner == automation)
        })
    }

    fn check_turn(&self, outage: &Outage) -> TurnEnd {
        let directory = self.store.root().join(CHECK_DIR);
        let launch = SessionLaunch {
            agent: outage.settings(),
            grants: Vec::new(),
            read_only: true,
            output_schema: None,
            resume: None,
            env: Vec::new(),
            name: "Availability check".into(),
            task_tab: None,
        };
        let session = fs::create_dir_all(&directory)
            .map_err(|error| error.to_string())
            .and_then(|()| {
                self.sessions
                    .start(&ResolvedTask::scratch(&directory), &launch)
            });
        match session {
            Ok(session) => {
                let end = self
                    .sessions
                    .run_turn(&session, CHECK_PROMPT, CHECK_TIMEOUT);
                self.sessions.close(&session);
                end
            }
            Err(message) => TurnEnd::Ended {
                code: None,
                message: Some(message),
            },
        }
    }

    fn recovered(&self, outage: &Outage) -> Result<(), String> {
        let ended = self.store.end_outage(outage, now_ms())?;
        self.wake_ready();
        for automation in ended.iter().flat_map(|outage| &outage.automations) {
            (self.runs_changed)(automation);
            self.refill(automation);
        }
        Ok(())
    }
}

/// What a service's check says, as an agent's turn would.
fn answered(check: Result<(), ServiceError>) -> TurnEnd {
    let error = check.err();
    match error.as_ref().and_then(service_block) {
        Some(block) => TurnEnd::Blocked(block),
        None => TurnEnd::Completed {
            reply: None,
            error: error.map(String::from),
        },
    }
}

impl ItemSteps<'_> {
    /// Rests a step whose agent is already known to be out, before it takes anything.
    pub(super) fn held_back(
        &mut self,
        request: &StepRequest,
        step: &AgentStep,
    ) -> Option<Execution> {
        let automation = &self.request.automation;
        let outage = self.executor.held_by(&step.agent, automation)?;
        Some(self.rest_until_back(request, &outage))
    }

    /// Rests a step its agent, or a service, refused; `None` when that cannot be recorded, so the step
    /// fails instead.
    pub(super) fn refused(
        &mut self,
        request: &StepRequest,
        agent: &AgentSettings,
        block: &AgentBlock,
    ) -> Option<Execution> {
        let reported = self.executor.report_outage(&Refusal {
            agent,
            block,
            automation: &self.request.automation,
            run_id: &self.request.run_id,
        });
        match reported {
            Ok(outage) => Some(self.rest_until_back(request, &outage)),
            Err(error) => {
                let agent = &agent.id;
                log::warn!("Agent {agent} is not recorded as out: {error}");
                None
            }
        }
    }

    fn rest_until_back(&mut self, request: &StepRequest, outage: &Outage) -> Execution {
        self.parked = true;
        self.evidence.push(RunEvent::WaitArmed {
            item: request.item.to_string(),
            step: request.step.id.clone(),
            attempt: request.attempt,
            wait: ArmedWait {
                wake_at_ms: outage.renews_at_ms,
                agent_out: Some(outage.agent.clone()),
                agent_out_provider: outage.provider.clone(),
                ..ArmedWait::default()
            },
        });
        Execution::HeldBack(outage.cause())
    }
}
