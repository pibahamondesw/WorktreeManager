//! The `cost_usd` budget: what an item's agent steps may cost. It is checked before each agent step
//! and while its turn runs, which is interrupted once the budget is spent. The item then blocks
//! until its owner retries it with another budget of the same size.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use super::super::pipeline::StepReport;
use super::super::store::events::{LoggedEvent, ProcessEnd, RunEvent, Verdict};
use super::{failed, ItemSteps, RoutineExecutor};
use wtm_base::agent_session::TurnEnd;

/// The cause of an item that spent its `cost_usd` budget.
pub const COST_BUDGET: &str = "budget:cost_usd";
const CHECK_EVERY: Duration = Duration::from_secs(60);

/// The requests a budget counts.
#[derive(Clone, Debug, PartialEq)]
pub struct SpendingScope {
    pub conversations: Vec<String>,
    /// The task the item works in, unless it has none.
    pub task_id: Option<String>,
    pub since_ms: u64,
}

/// Knows what agents' requests cost.
pub trait Spending: Send + Sync {
    /// Estimated US dollars, without the requests of models that have no known price.
    fn cost(&self, scope: &SpendingScope) -> Result<f64, String>;
}

struct Unmeasured;

impl Spending for Unmeasured {
    fn cost(&self, _: &SpendingScope) -> Result<f64, String> {
        Err("nothing measures it".into())
    }
}

#[derive(Clone)]
pub(super) struct SpendingCheck {
    source: Arc<dyn Spending>,
    pub(super) every: Duration,
}

impl Default for SpendingCheck {
    fn default() -> Self {
        Self {
            source: Arc::new(Unmeasured),
            every: CHECK_EVERY,
        }
    }
}

impl RoutineExecutor {
    /// What measures the cost of the items with a `cost_usd` budget.
    pub fn with_spending(self, source: Arc<dyn Spending>) -> Self {
        Self {
            spending: SpendingCheck {
                source,
                every: CHECK_EVERY,
            },
            ..self
        }
    }
}

pub(super) struct CostBudget {
    limit: f64,
    scope: SpendingScope,
    check: SpendingCheck,
}

impl CostBudget {
    /// `running` is the conversation of the turn in progress, which the run log may lack yet. A
    /// cost that cannot be read does not stop the item.
    pub(super) fn is_spent(&self, running: Option<String>) -> bool {
        let mut scope = self.scope.clone();
        scope.conversations.extend(running);
        if scope.conversations.is_empty() {
            return false;
        }
        match self.check.source.cost(&scope) {
            Ok(cost) => cost >= self.limit,
            Err(error) => {
                log::warn!("The cost of an automation item could not be read: {error}");
                false
            }
        }
    }
}

impl ItemSteps<'_> {
    pub(super) fn cost_budget(&self, item: &str) -> Option<CostBudget> {
        let limit = self.definition.budgets.cost_usd?;
        let task_id = (!self.task.is_scratch()).then(|| self.task.id.clone());
        Some(CostBudget {
            limit,
            scope: scope(&self.run_history(), item, task_id),
            check: self.executor.spending.clone(),
        })
    }

    /// Runs the turn, and whether it was interrupted because the budget ran out. How it ended then
    /// says nothing: Claude may start another turn to read what its background agents reported.
    pub(super) fn run_turn_within(
        &self,
        budget: Option<&CostBudget>,
        session_id: &str,
        prompt: &str,
        timeout: Duration,
    ) -> (TurnEnd, bool) {
        let sessions = self.sessions;
        let Some(budget) = budget else {
            return (sessions.run_turn(session_id, prompt, timeout), false);
        };
        let spent = AtomicBool::new(false);
        let end = thread::scope(|scope| {
            let (turn, ended) = mpsc::channel::<()>();
            let spent = &spent;
            scope.spawn(move || {
                while ended.recv_timeout(budget.check.every) == Err(RecvTimeoutError::Timeout) {
                    // Background agents outlive the turn an interrupt stops.
                    if spent.load(Ordering::SeqCst) {
                        sessions.close(session_id);
                    } else if budget.is_spent(sessions.conversation(session_id)) {
                        spent.store(true, Ordering::SeqCst);
                        sessions.interrupt(session_id);
                    }
                }
            });
            let end = sessions.run_turn(session_id, prompt, timeout);
            drop(turn);
            end
        });
        (end, spent.load(Ordering::SeqCst))
    }
}

/// The item's conversations, counted since the run began or its owner last let it go on with
/// another budget. Handing it back is one of those: what they spent meanwhile is theirs.
fn scope(history: &[LoggedEvent], item: &str, task_id: Option<String>) -> SpendingScope {
    let mut scope = SpendingScope {
        conversations: Vec::new(),
        task_id,
        since_ms: history.first().map_or(0, |logged| logged.at_ms),
    };
    for logged in history {
        match &logged.event {
            RunEvent::SessionStarted {
                item: started,
                conversation_id: Some(conversation),
                ..
            } if started == item && !scope.conversations.contains(conversation) => {
                scope.conversations.push(conversation.clone());
            }
            RunEvent::ItemRetried {
                item: retried,
                reset_cost: true,
                ..
            }
            | RunEvent::ItemHandedBack { item: retried, .. }
                if retried == item =>
            {
                scope.since_ms = logged.at_ms
            }
            _ => {}
        }
    }
    scope
}

/// Blocks the item whatever the step's `on_fail` says.
pub(super) fn exhausted() -> StepReport {
    StepReport {
        verdict: Some(Verdict::Blocked),
        ..failed(ProcessEnd::Killed, COST_BUDGET)
    }
}
