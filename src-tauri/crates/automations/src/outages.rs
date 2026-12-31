//! Agents and services out: signed out, past a usage limit or, the services, unreachable. One
//! record per agent, or per provider of an agent that serves several, one per service and one per
//! workspace for Linear, shared by every automation, tells which steps wait, which triggers and
//! waits cannot read, what the Inbox shows and when the agent or service is checked again.

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Runtime, State};

use super::actions::blocking;
use super::agent_catalog::AgentCatalog;
use super::definition::AgentSettings;
use super::store::events::SkipReason;
use super::store::{lock_file, write_atomically, RunStore};
use wtm_base::agent_session::{truncate_to, AgentBlock, BlockKind};
use wtm_base::agents::permission::UnattendedPolicy;
use wtm_base::service::{Service, ServiceError, ServiceFailure};

const OUTAGES_FILE: &str = "agent-outages.json";
const LOCK_FILE: &str = ".agent-outages.lock";
pub(super) const MAX_CAUSE_CHARS: usize = 300;
/// Services are recorded as agents are, under ids no agent has.
const GITHUB: &str = "github";
const LINEAR: &str = "linear";
const CIRCLECI: &str = "circleci";
const SLACK: &str = "slack";
const MINUTE_MS: u64 = 60 * 1000;
pub(super) const CHECK_EVERY_MS: u64 = 5 * MINUTE_MS;
const MAX_CHECK_WAIT_MS: u64 = 60 * MINUTE_MS;
/// An agent refused again this soon never recovered: the same outage goes on, checked less often.
const RELAPSE_MS: u64 = 60 * MINUTE_MS;
/// How soon a write cut short is tried again at the earliest: until then, what it left may not show
/// up when the effect looks for it.
const SETTLE_MS: u64 = MINUTE_MS;
const MAX_UNCLEAR_CHECKS: u32 = 3;
/// Failures in a row after which something that may pass by itself is worth telling.
const MAX_PASSING_FAILURES: u32 = 3;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outage {
    pub agent: String,
    /// The provider refusing, when the agent serves several and the model names one, or the
    /// workspace whose key Linear refuses.
    #[serde(default)]
    pub provider: Option<String>,
    pub kind: BlockKind,
    /// What the agent said.
    pub message: String,
    pub since_ms: u64,
    /// When the agent said its limit renews.
    #[serde(default)]
    pub renews_at_ms: Option<u64>,
    pub next_check_ms: u64,
    /// Checks since it began that found the agent still out.
    #[serde(default)]
    pub checks: u32,
    /// The latest checks in a row that failed without saying the agent is out.
    #[serde(default)]
    pub unclear_checks: u32,
    /// The refused turn's settings, which the checks repeat.
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
    /// What it holds back, the first one refused first.
    pub automations: Vec<String>,
    /// What cannot read the service meanwhile and goes on trying by itself.
    #[serde(default)]
    pub readers: Vec<Reader>,
    /// The first run refused, empty when it was a trigger's poll.
    pub run_id: String,
    #[serde(default)]
    pub ended_at_ms: Option<u64>,
}

/// The triggers of an automation, or one of its items waiting on what a service says.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reader {
    pub automation: String,
    /// What the owner knows the item by; `None` for triggers and the only item of a routine.
    #[serde(default)]
    pub item: Option<String>,
    /// The run and id of the item that waits; `None` for triggers.
    #[serde(default)]
    pub waiting: Option<(String, String)>,
}

/// A service that readers keep failing to read.
#[derive(Clone, Debug, PartialEq)]
pub struct Unread {
    /// What the outage is recorded and looked up with.
    pub service: AgentSettings,
    pub readers: Vec<Reader>,
    /// The run of the waiting item, empty for triggers.
    pub run_id: String,
}

/// A turn the agent's service refused.
pub struct Refusal<'a> {
    pub agent: &'a AgentSettings,
    pub block: &'a AgentBlock,
    pub automation: &'a str,
    pub run_id: &'a str,
}

impl Outage {
    pub fn cause(&self) -> String {
        let service = self.external().map_or("agent", |_| &self.agent);
        let kind = match self.kind {
            BlockKind::SignedOut => "signed_out",
            BlockKind::UsageLimit => "usage_limit",
            BlockKind::Unreachable => "unreachable",
        };
        let message = truncate_to(&self.message, MAX_CAUSE_CHARS);
        format!("{service}_{kind}: {message}")
    }

    /// The service out, `None` for an agent.
    pub fn external(&self) -> Option<Service> {
        external(&self.agent)
    }

    pub fn skip_reason(&self) -> SkipReason {
        match self.kind {
            BlockKind::SignedOut => SkipReason::AuthMissing,
            BlockKind::UsageLimit | BlockKind::Unreachable => SkipReason::UsageLimit,
        }
    }

    pub fn settings(&self) -> AgentSettings {
        AgentSettings {
            id: self.agent.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            permission: UnattendedPolicy::default(),
        }
    }

    /// What a check tells about: the agent, or one of its providers.
    pub fn service(&self) -> (&str, Option<&str>) {
        (&self.agent, self.provider.as_deref())
    }

    /// The automations it affects, once each.
    pub fn affected(&self) -> BTreeSet<&str> {
        let reading = self.readers.iter().map(|reader| &reader.automation);
        self.automations
            .iter()
            .chain(reading)
            .map(String::as_str)
            .collect()
    }

    /// Whether the check that just failed is the last one to give no answer: steps then go on and
    /// show what is wrong, instead of waiting for good.
    pub fn is_unclear(&self) -> bool {
        self.unclear_checks + 1 >= MAX_UNCLEAR_CHECKS
    }

    fn began(agent: &AgentSettings, block: &AgentBlock, run_id: &str, now_ms: u64) -> Self {
        Self {
            agent: agent.id.clone(),
            provider: service_of(agent).1.map(str::to_string),
            kind: block.kind,
            message: block.message.clone(),
            since_ms: now_ms,
            renews_at_ms: None,
            next_check_ms: now_ms,
            checks: 0,
            unclear_checks: 0,
            model: agent.model.clone(),
            effort: agent.effort.clone(),
            automations: Vec::new(),
            readers: Vec::new(),
            run_id: run_id.to_string(),
            ended_at_ms: None,
        }
    }

    fn is_open(&self) -> bool {
        self.ended_at_ms.is_none()
    }

    fn goes_on(&self, now_ms: u64) -> bool {
        self.ended_at_ms
            .map_or(true, |ended| now_ms.saturating_sub(ended) < RELAPSE_MS)
    }

    fn learn(&mut self, block: &AgentBlock, now_ms: u64) {
        self.kind = block.kind;
        self.message = block.message.clone();
        self.renews_at_ms = block
            .renews_at
            .and_then(|seconds| u64::try_from(seconds).ok())
            .map(|seconds| seconds * 1000)
            .filter(|renews_at| *renews_at > now_ms);
    }

    /// At the renewal the agent announced or sooner, since the owner may raise the limit before.
    fn schedule_check(&mut self, now_ms: u64) {
        let backoff = (CHECK_EVERY_MS << self.checks.min(4)).min(MAX_CHECK_WAIT_MS);
        self.next_check_ms = match (self.kind, self.renews_at_ms) {
            (BlockKind::SignedOut | BlockKind::Unreachable, _) => now_ms + CHECK_EVERY_MS,
            (BlockKind::UsageLimit, Some(renews_at)) => renews_at.min(now_ms + MAX_CHECK_WAIT_MS),
            (BlockKind::UsageLimit, None) => now_ms + backoff,
        };
    }

    fn hold(&mut self, automation: &str) {
        if !self.automations.iter().any(|held| held == automation) {
            self.automations.push(automation.to_string());
        }
    }

    fn keep_from(&mut self, readers: &[Reader]) {
        for reader in readers {
            if !self.readers.contains(reader) {
                self.readers.push(reader.clone());
            }
        }
    }
}

impl RunStore {
    pub fn outages(&self) -> Result<Vec<Outage>, String> {
        let mut outages = self.recorded_outages()?;
        outages.retain(Outage::is_open);
        Ok(outages)
    }

    /// The outage that keeps `agent` from working with its settings.
    pub fn outage(&self, agent: &AgentSettings) -> Option<Outage> {
        self.open_outages()
            .into_iter()
            .find(|outage| outage.service() == service_of(agent))
    }

    /// None when they cannot be read: an unreadable record holds nothing back.
    fn open_outages(&self) -> Vec<Outage> {
        self.outages().unwrap_or_else(|error| {
            log::warn!("{error}");
            Vec::new()
        })
    }

    /// Whether the agent or service that `Outage::service` names is out.
    pub fn is_out(&self, service: (&str, Option<&str>)) -> bool {
        let outages = self.open_outages();
        outages.iter().any(|outage| outage.service() == service)
    }

    /// Records a refused turn: the agent's first begins an outage and the others join it.
    pub fn report_outage(&self, refusal: &Refusal, now_ms: u64) -> Result<Outage, String> {
        let Refusal { agent, block, .. } = refusal;
        self.record_outage(agent, block, refusal.run_id, now_ms, |outage| {
            outage.hold(refusal.automation);
        })
    }

    /// Records that readers cannot read a service, which `block` says how is out.
    pub fn report_unread(
        &self,
        unread: &Unread,
        block: &AgentBlock,
        now_ms: u64,
    ) -> Result<Outage, String> {
        self.record_outage(&unread.service, block, &unread.run_id, now_ms, |outage| {
            outage.keep_from(&unread.readers);
        })
    }

    fn record_outage(
        &self,
        agent: &AgentSettings,
        block: &AgentBlock,
        run_id: &str,
        now_ms: u64,
        affect: impl FnOnce(&mut Outage),
    ) -> Result<Outage, String> {
        self.change_outages(|outages| {
            let service = service_of(agent);
            let known = outages
                .iter()
                .position(|outage| outage.service() == service);
            let going_on = known.filter(|index| outages[*index].goes_on(now_ms));
            let mut outage = going_on.map_or_else(
                || Outage::began(agent, block, run_id, now_ms),
                |index| outages[index].clone(),
            );
            let joins = going_on.is_some() && outage.is_open();
            if outage.ended_at_ms.take().is_some() {
                outage.checks += 1;
            }
            outage.learn(block, now_ms);
            if joins && outage.kind == BlockKind::Unreachable {
                outage.next_check_ms = outage.next_check_ms.max(now_ms + SETTLE_MS);
            }
            if !joins {
                outage.model = agent.model.clone();
                outage.effort = agent.effort.clone();
                outage.unclear_checks = 0;
                outage.readers.clear();
                outage.schedule_check(now_ms);
            }
            affect(&mut outage);
            outages.retain(|outage| outage.service() != service);
            outages.push(outage.clone());
            outage
        })
    }

    /// Counts `automation` among what the outage holds back, unless it ended meanwhile.
    pub fn hold_for_outage(
        &self,
        outage: &Outage,
        automation: &str,
    ) -> Result<Option<Outage>, String> {
        self.change_open_outage(outage, |outage| outage.hold(automation))
    }

    /// Counts `readers` among what cannot read the service, unless its outage ended meanwhile.
    pub fn keep_from_reading(
        &self,
        outage: &Outage,
        readers: &[Reader],
    ) -> Result<Option<Outage>, String> {
        self.change_open_outage(outage, |outage| outage.keep_from(readers))
    }

    /// Drops the readers that no longer read the service.
    pub fn forget_readers(
        &self,
        outage: &Outage,
        gone: &[Reader],
    ) -> Result<Option<Outage>, String> {
        self.change_open_outage(outage, |outage| {
            outage.readers.retain(|reader| !gone.contains(reader));
        })
    }

    /// The agent is still out; `block` is what it said this time, if it did.
    pub fn outage_goes_on(
        &self,
        outage: &Outage,
        block: Option<&AgentBlock>,
        now_ms: u64,
    ) -> Result<Option<Outage>, String> {
        self.change_open_outage(outage, |outage| {
            match block {
                Some(block) => {
                    outage.unclear_checks = 0;
                    outage.learn(block, now_ms);
                }
                None => outage.unclear_checks += 1,
            }
            outage.renews_at_ms = outage.renews_at_ms.filter(|renews_at| *renews_at > now_ms);
            outage.checks += 1;
            outage.schedule_check(now_ms);
        })
    }

    /// The outage as it ended, with every automation it held back until then.
    pub fn end_outage(&self, outage: &Outage, now_ms: u64) -> Result<Option<Outage>, String> {
        self.change_open_outage(outage, |outage| outage.ended_at_ms = Some(now_ms))
    }

    fn change_open_outage(
        &self,
        changing: &Outage,
        change: impl FnOnce(&mut Outage),
    ) -> Result<Option<Outage>, String> {
        self.change_outages(|outages| {
            let open = outages
                .iter_mut()
                .find(|outage| outage.service() == changing.service() && outage.is_open())?;
            change(open);
            Some(open.clone())
        })
    }

    fn change_outages<T>(&self, change: impl FnOnce(&mut Vec<Outage>) -> T) -> Result<T, String> {
        let unsaved = |error: &dyn std::fmt::Display| format!("{OUTAGES_FILE}: {error}");
        fs::create_dir_all(self.root()).map_err(|error| unsaved(&error))?;
        let _lock = lock_file(&self.root().join(LOCK_FILE)).map_err(|error| unsaved(&error))?;
        let mut outages = self.recorded_outages()?;
        let changed = change(&mut outages);
        let bytes = serde_json::to_vec(&outages).map_err(|error| unsaved(&error))?;
        write_atomically(&self.outages_path(), &bytes).map_err(|error| unsaved(&error))?;
        Ok(changed)
    }

    fn recorded_outages(&self) -> Result<Vec<Outage>, String> {
        match fs::read(self.outages_path()) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|error| format!("{OUTAGES_FILE}: {error}"))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(format!("{OUTAGES_FILE}: {error}")),
        }
    }

    fn outages_path(&self) -> PathBuf {
        self.root().join(OUTAGES_FILE)
    }
}

/// A service that refused an effect because it is out, and how.
#[derive(Debug, PartialEq)]
pub struct ServiceOut {
    /// What the outage is recorded and looked up with.
    pub service: AgentSettings,
    pub block: AgentBlock,
}

pub fn github() -> AgentSettings {
    settings(GITHUB, String::new())
}

/// Each workspace has its own key, which only it loses or uses up.
pub fn linear(workspace_id: &str) -> AgentSettings {
    settings(LINEAR, format!("{workspace_id}/"))
}

/// What an outage of `service` is recorded and looked up with. Only Linear has one per workspace.
pub fn service_settings(service: Service, workspace_id: &str) -> AgentSettings {
    match service {
        Service::Github => github(),
        Service::Linear => linear(workspace_id),
        Service::Circleci => settings(CIRCLECI, String::new()),
        Service::Slack => settings(SLACK, String::new()),
    }
}

fn settings(id: &str, model: String) -> AgentSettings {
    AgentSettings {
        id: id.into(),
        model,
        effort: None,
        permission: UnattendedPolicy::default(),
    }
}

pub(super) fn external(id: &str) -> Option<Service> {
    match id {
        GITHUB => Some(Service::Github),
        LINEAR => Some(Service::Linear),
        CIRCLECI => Some(Service::Circleci),
        SLACK => Some(Service::Slack),
        _ => None,
    }
}

/// The service that may be out for a reader that failed `failures` times in a row, the last one with
/// `error`: a refused credential says so at once.
pub fn out_of(error: &ServiceError, failures: u32) -> Option<Service> {
    let refused = error.failure == ServiceFailure::Unauthenticated;
    let lasting = error.is_temporary() && failures >= MAX_PASSING_FAILURES;
    error.service.filter(|_| refused || lasting)
}

/// How `error` says its service is out, `None` when it is about something else.
pub fn service_block(error: &ServiceError) -> Option<AgentBlock> {
    let kind = match error.failure {
        ServiceFailure::Unauthenticated => BlockKind::SignedOut,
        ServiceFailure::RateLimited => BlockKind::UsageLimit,
        ServiceFailure::Transient => BlockKind::Unreachable,
        ServiceFailure::NotInstalled | ServiceFailure::NoAccess | ServiceFailure::Other => {
            return None
        }
    };
    Some(AgentBlock {
        kind,
        message: error.to_string(),
        renews_at: error.retry_after.and_then(renewal),
    })
}

/// The unix second by which `wait` is over.
fn renewal(wait: Duration) -> Option<i64> {
    let renews_at = SystemTime::now()
        .checked_add(wait)?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?;
    i64::try_from(renews_at.as_secs() + 1).ok()
}

/// An agent that serves several providers names its models `provider/model`.
pub(super) fn service_of(agent: &AgentSettings) -> (&str, Option<&str>) {
    let provider = agent.model.split_once('/').map(|(provider, _)| provider);
    (&agent.id, provider)
}

/// An outage as the Inbox shows it.
#[derive(Debug, PartialEq, Serialize)]
pub struct NamedOutage {
    pub agent_label: String,
    #[serde(flatten)]
    pub outage: Outage,
}

#[tauri::command]
pub async fn automation_outages<R: Runtime>(
    app: AppHandle<R>,
    catalog: State<'_, AgentCatalog>,
) -> Result<Vec<NamedOutage>, String> {
    let catalog = catalog.inner().clone();
    blocking(move || {
        let outages = RunStore::of(&app)?.outages()?;
        let agents = if outages.is_empty() {
            Vec::new()
        } else {
            catalog.read()
        };
        let label = |(id, provider): (&str, Option<&str>)| {
            if let Some(service) = external(id) {
                return service.to_string();
            }
            let agent = agents.iter().find(|agent| agent.id == id);
            let label = agent.map_or(id, |agent| agent.label);
            provider.map_or(label.to_string(), |provider| {
                format!("{label} ({provider})")
            })
        };
        let named = outages.into_iter().map(|outage| NamedOutage {
            agent_label: label(outage.service()),
            outage,
        });
        Ok(named.collect())
    })
    .await
}
