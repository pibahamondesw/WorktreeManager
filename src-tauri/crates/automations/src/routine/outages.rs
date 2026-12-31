//! Steps whose agent, GitHub or Linear is out of service: the attempt waits without spending its
//! retries, its active time or the run's deadline, and goes on once a short turn of the agent, or
//! a query to the service, works again. The same query tells whether a service that triggers or
//! waits keep failing to read is out, so the owner knows until it answers.

use std::fs;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use super::super::definition::{AgentSettings, AgentStep, AutomationDefinition};
use super::super::outages::{
    external, service_block, service_of, service_settings, Outage, Reader, Refusal, Unread,
    CHECK_EVERY_MS,
};
use super::super::pipeline::{Execution, StepRequest};
use super::super::store::events::{ArmedWait, RunEvent};
use super::waits::now_ms;
use super::{agents, ItemSteps, ResolvedTask, RoutineExecutor, SessionLaunch};
use serde_json::Map;
use wtm_base::agent_session::{AgentBlock, TurnEnd};
use wtm_base::service::{Service, ServiceError};

const CHECK_PROMPT: &str = "Reply with exactly: OK";
const CHECK_TIMEOUT: Duration = Duration::from_secs(120);
const CHECK_DIR: &str = ".agent-check";

type ServiceCheck = Arc<dyn Fn() -> Result<(), ServiceError> + Send + Sync>;

/// Whether the services read with a token of the owner accept it now.
#[derive(Clone)]
pub struct TokenChecks {
    pub circleci: ServiceCheck,
    pub slack: ServiceCheck,
}

impl Default for TokenChecks {
    fn default() -> Self {
        Self {
            circleci: Arc::new(|| Ok(())),
            slack: Arc::new(|| Ok(())),
        }
    }
}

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
            let checked = checked_as(outage.service());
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

    pub(super) fn check_outage(&self, recorded: &Outage) -> Result<(), String> {
        let mut gone = recorded.readers.clone();
        gone.retain(|reader| !self.still_reads(recorded, reader));
        let current = self.store.forget_readers(recorded, &gone)?;
        let outage = current.as_ref().unwrap_or(recorded);
        let end = self.holds_work(outage).then(|| match outage.external() {
            Some(service) => {
                let reading = !outage.readers.is_empty() && !self.parks(&outage.automations);
                answered(self.check_service(service, outage.provider.as_deref(), reading))
            }
            None => self.check_turn(outage),
        });
        if self.halted() {
            return Ok(());
        }
        let block = match end {
            Some(TurnEnd::Blocked(block)) => Some(block),
            Some(TurnEnd::Completed { error: None, .. }) | None => return self.recovered(recorded),
            Some(_) if outage.is_unclear() => return self.recovered(recorded),
            Some(_) => None,
        };
        self.store
            .outage_goes_on(outage, block.as_ref(), now_ms())?;
        self.tell_affected(recorded);
        Ok(())
    }

    /// Whether the triggers still listen to the service, or the item still waits.
    fn still_reads(&self, outage: &Outage, reader: &Reader) -> bool {
        let automation = &reader.automation;
        if let Some((run_id, item)) = &reader.waiting {
            let key = (automation.clone(), run_id.clone(), item.clone());
            return self.parked.lock().unwrap().contains_key(&key);
        }
        let enabled = self
            .store
            .state(automation)
            .is_ok_and(|state| state.enabled);
        let definition = self.definitions.current(automation).filter(|_| enabled);
        definition
            .zip(outage.external())
            .is_some_and(|(definition, service)| {
                let settings = service_settings(service, &definition.target.workspace_id);
                !definition.trigger.event_types(service).is_empty()
                    && service_of(&settings) == outage.service()
            })
    }

    /// A workspace without a Linear key keeps triggers from `reading`, but nothing that writes
    /// waits for one: steps held back go on, and fail, instead of waiting for good.
    fn check_service(
        &self,
        service: Service,
        workspace: Option<&str>,
        reading: bool,
    ) -> Result<(), ServiceError> {
        let linear = &self.item_sources.linear;
        let workspace = workspace.unwrap_or_default();
        match service {
            Service::Github => self.forge.check(),
            Service::Linear if reading => {
                linear.issues_matching(workspace, &Map::new(), 1).map(drop)
            }
            Service::Linear => linear.check(workspace),
            Service::Circleci => (self.token_checks.circleci)(),
            Service::Slack => (self.token_checks.slack)(),
        }
    }

    /// Records the service as out when it does not answer a query of its own, on a thread of its
    /// own. One that answers fails its readers for another reason, so it is not asked again soon.
    pub(super) fn confirm_unread(&self, unread: Unread) {
        if let Some(outage) = self.store.outage(&unread.service) {
            return self.join_unread(&outage, &unread);
        }
        let service = checked_as(service_of(&unread.service));
        let answered_lately = {
            let answered = self.answered_at_ms.lock().unwrap();
            let last = answered.get(&service);
            last.is_some_and(|at| now_ms().saturating_sub(*at) < CHECK_EVERY_MS)
        };
        if answered_lately || !self.checking.lock().unwrap().insert(service.clone()) {
            return;
        }
        let executor = self.clone();
        thread::spawn(move || {
            executor.check_unread(&unread, &service);
            executor.checking.lock().unwrap().remove(&service);
        });
    }

    fn check_unread(&self, unread: &Unread, service: &str) {
        let (id, workspace) = service_of(&unread.service);
        let error = external(id).and_then(|service| {
            let check = self.check_service(service, workspace, true);
            check.err()
        });
        let Some(block) = error.as_ref().and_then(service_block) else {
            let mut answered = self.answered_at_ms.lock().unwrap();
            answered.insert(service.to_string(), now_ms());
            return;
        };
        match self.store.report_unread(unread, &block, now_ms()) {
            Ok(outage) => self.tell_affected(&outage),
            Err(error) => log::warn!("Service {id} is not recorded as out: {error}"),
        }
    }

    fn join_unread(&self, outage: &Outage, unread: &Unread) {
        let listed = |reader| outage.readers.contains(reader);
        if unread.readers.iter().all(listed) {
            return;
        }
        match self.store.keep_from_reading(outage, &unread.readers) {
            Ok(_) => self.tell_affected(outage),
            Err(error) => {
                let service = &outage.agent;
                log::warn!("Not every reader of {service} is listed: {error}");
            }
        }
    }

    /// The Inbox reads every outage again whatever automation it is told.
    fn tell_affected(&self, outage: &Outage) {
        if let Some(automation) = outage.affected().first() {
            (self.runs_changed)(automation);
        }
    }

    /// Whether something still waits for the agent; otherwise the next refused turn finds out.
    fn holds_work(&self, outage: &Outage) -> bool {
        let enabled = |automation: &String| {
            let state = self.store.state(automation);
            state.is_ok_and(|state| state.enabled)
        };
        !outage.readers.is_empty()
            || outage.automations.iter().any(enabled)
            || self.parks(&outage.automations)
    }

    fn parks(&self, automations: &[String]) -> bool {
        let parked = self.parked.lock().unwrap();
        parked
            .keys()
            .any(|(owner, _, _)| automations.contains(owner))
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
        let told = outage.affected();
        if let Some(outage) = &ended {
            for automation in told.union(&outage.affected()) {
                (self.runs_changed)(automation);
            }
            for automation in &outage.automations {
                self.refill(automation);
            }
        }
        Ok(())
    }
}

/// What tells apart the checks under way.
fn checked_as(service: (&str, Option<&str>)) -> String {
    format!("{service:?}")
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
