//! `pr_integrated`: the PR merged, or its changes are on the base branch although it was closed
//! without `mergedAt`, as a merge bot such as bors does.

use std::path::PathBuf;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::{
    base_checkout, closed, conflict, deserialize, expired, staged, unchecked, Batched, Github,
    Mergeability, PrJob, Spawn, Target, WatchForge, WatchParams, NO_CHECKOUT, PR_INTEGRATED,
};
use crate::wait::{Watch, WatchVerdict, Watcher};
use wtm_base::service::ServiceError;

/// What `pr_integrated` reads of a PR; `pr_checks` reads it too.
pub(super) const FIELDS: &str = "url number state mergedAt headRefOid baseRefName mergeable";
/// PRs per query: their state costs GitHub 1 point for up to 100.
const BATCH: usize = 100;

pub(super) struct PrIntegrated {
    github: Arc<Github>,
    polls: Batched<Integration, PrJob>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequest {
    url: String,
    number: u64,
    state: String,
    merged_at: Option<String>,
    head_ref_oid: String,
    base_ref_name: String,
    mergeable: Mergeability,
}

pub(super) struct Integration {
    pr: PullRequest,
    /// For a PR closed without merging: whether its changes are on the base branch, `None` when
    /// there is no checkout to tell.
    on_base: Option<bool>,
}

impl PrIntegrated {
    pub(super) fn new(github: Arc<Github>, spawn: Spawn) -> Self {
        Self {
            github,
            polls: Batched::new(spawn),
        }
    }

    fn watch(&self, params: &WatchParams, watch: &Watch) -> Result<WatchVerdict, WatchVerdict> {
        let target = Target::of(watch, params)?;
        let job = PrJob {
            target: target.clone(),
            checkout: base_checkout(watch, params.repo.as_deref()),
        };
        let polled = self.polls.latest(
            &target.key(),
            watch.now_ms,
            watch.armed_at_ms,
            params.interval_ms(),
            job,
        );
        let verdict = polled
            .latest
            .as_ref()
            .map_or(WatchVerdict::Pending, |latest| latest.verdict());
        let timed_out = watch
            .timeout_at_ms
            .is_some_and(|at| polled.answered_since(at));
        Ok(match verdict {
            WatchVerdict::Pending if timed_out => expired(json!({})),
            verdict => verdict,
        })
    }
}

impl Watcher for PrIntegrated {
    fn check(&self, params: &Map<String, Value>, watch: &Watch) -> WatchVerdict {
        if watch.test {
            return staged(PR_INTEGRATED);
        }
        WatchParams::of(params)
            .and_then(|params| self.watch(&params, watch))
            .unwrap_or_else(|verdict| verdict)
    }

    fn unread(&self, params: &Map<String, Value>, watch: &Watch) -> Option<(u32, ServiceError)> {
        let params = WatchParams::of(params).ok()?;
        self.polls
            .polls
            .failures(&Target::of(watch, &params).ok()?.key())
    }

    fn flush(&self) {
        let github = self.github.clone();
        self.polls.flush(move |jobs, now_ms, deliver| {
            let read =
                |node: &Value, job: PrJob| integration(github.forge.as_ref(), node, job.checkout);
            github.read_all(FIELDS, BATCH, jobs, now_ms, read, deliver);
        });
    }
}

/// The PR in `node`, with whether its changes are on the base branch once closed without merging.
pub(super) fn integration(
    forge: &dyn WatchForge,
    node: &Value,
    checkout: Option<PathBuf>,
) -> Result<Integration, String> {
    let pr: PullRequest = deserialize(node)?;
    let on_base = match (pr.state.as_str(), &pr.merged_at, checkout) {
        ("CLOSED", None, Some(checkout)) => {
            Some(forge.integrated(&checkout, pr.number, &pr.head_ref_oid, &pr.base_ref_name)?)
        }
        _ => None,
    };
    Ok(Integration { pr, on_base })
}

impl Integration {
    /// Whether a PR no longer open merged, or was closed with its changes on the base branch;
    /// `None` when it was closed without merging and there is no checkout to tell.
    pub(super) fn integrated(&self) -> Option<bool> {
        if self.pr.merged_at.is_some() {
            return Some(true);
        }
        self.on_base
    }

    fn verdict(&self) -> WatchVerdict {
        let pr = &self.pr;
        let evidence = |verdict: &str| {
            json!({
                "verdict": verdict,
                "pr": pr.url,
                "head": pr.head_ref_oid,
                "base": pr.base_ref_name,
                "merged_at": pr.merged_at,
            })
        };
        match (pr.merged_at.is_some(), pr.state.as_str(), self.on_base) {
            (true, _, _) => WatchVerdict::Succeeded(Some(evidence("merged"))),
            (false, "CLOSED", Some(true)) => WatchVerdict::Succeeded(Some(evidence("integrated"))),
            (false, "CLOSED", None) => unchecked(evidence(NO_CHECKOUT), &pr.base_ref_name),
            (false, "CLOSED", _) => closed(
                evidence("pr_closed"),
                &format!("closed without its changes on {}", pr.base_ref_name),
            ),
            (false, "OPEN", _) if pr.mergeable == Mergeability::Conflicting => {
                conflict(evidence("conflict"), &pr.base_ref_name)
            }
            _ => WatchVerdict::Pending,
        }
    }
}
