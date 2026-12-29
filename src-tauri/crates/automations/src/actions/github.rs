//! GitHub pull request activity fires the automations whose `event` triggers match it: pull
//! requests opened or pushed to, failed workflow runs, reviews received, comments mentioning
//! the owner, and review requests, assignments and labels added that are still in place. Each
//! GitHub repository of the target repositories of an enabled automation listening is polled
//! once a minute, backing off after failures as the Linear triggers do: one light query tells
//! which repositories changed, only those are read in full, and failed runs are only asked for
//! where an automation listens to them. A repository that changed more than one read shows, as
//! after the app was closed, is read back to the last poll, up to a limit past which the
//! automation notes in its state that it may have missed activity. Each automation keeps
//! per repository GitHub's newest instant it has seen and the heads of the open pull requests:
//! the first poll after it is enabled only records them, and pausing it drops them, so activity
//! meanwhile never fires it. Pull requests on its own branches and its own comments never fire
//! it.

mod api;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};

use jiff::SignedDuration;
use serde_json::json;

use super::events::EventRun;
use super::fire::{fire_trigger, Fired, FiredRun};
use super::*;
use crate::definition::{GithubEventKind, GithubEventTrigger, TargetRepo, GITHUB_OWNER};
use crate::instants::{parse_rfc3339, rfc3339_millis};
use crate::scheduler::pool_skip;
use crate::store::{AutomationState, GithubCursor, MissedActivity};
use crate::watchers::backoff_ms;
pub(super) use api::github_slug;
use api::{
    is_after, Activity, ActivityReader, Comment, FailedRuns, PullRequest, Review, Snapshot,
    TimelineEvent, WorkflowRun,
};
pub use api::{CliGithub, GithubActivity};

const INTERVAL_MS: u64 = 60 * 1000;
const MAX_BACKOFF_MS: u64 = 15 * 60 * 1000;
/// A repository not read for this long, or since the app started, may have changed unseen.
const GAP_MS: i64 = 5 * 60 * 1000;
/// After a gap, reads go back this long before the cursor: a workflow run that failed during it
/// may have been created, and its pull request updated, up to the longest a GitHub-hosted job
/// takes before.
const RUN_DURATION_MARGIN: SignedDuration = SignedDuration::from_hours(6);
/// Review and comment bodies are cut to this many characters in the payload.
const MAX_BODY_CHARS: usize = 4000;

/// Polls GitHub for the automations listening to it, one repository at a time.
pub struct GithubTriggers {
    reader: ActivityReader,
    polls: HashMap<String, Poll>,
    /// `owner/name` of each target repository, by id, or why it has none.
    repositories: HashMap<String, Result<String, String>>,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct ActivityFields {
    reviews: bool,
    comments: bool,
    timeline: bool,
    awaiting_review: bool,
}

impl ActivityFields {
    fn for_listeners(listeners: &[Listener]) -> Self {
        let mut fields = Self::default();
        for listener in listeners {
            for trigger in &listener.definition.trigger.github_events {
                if !listens(trigger, &listener.repo_id) {
                    continue;
                }
                match trigger.kind {
                    GithubEventKind::ReviewReceived => fields.reviews = true,
                    GithubEventKind::Mentioned => fields.comments = true,
                    GithubEventKind::ReviewRequested => {
                        fields.timeline = true;
                        fields.awaiting_review |= trigger.reviewer.as_deref() == Some(GITHUB_OWNER);
                    }
                    GithubEventKind::Assigned | GithubEventKind::Labeled => fields.timeline = true,
                    GithubEventKind::Opened
                    | GithubEventKind::Updated
                    | GithubEventKind::CiFailed => {}
                }
            }
        }
        fields
    }
}

#[derive(Default)]
struct Poll {
    fields: ActivityFields,
    due_at_ms: i64,
    failures: u32,
    read_at_ms: Option<i64>,
    /// What was last read of the repository.
    activity: Option<Activity>,
    /// Two reads in a row found the same. GitHub can show a review some seconds after the update
    /// it made to its pull request, so a repository that just changed is read once more.
    settled: bool,
}

impl Poll {
    /// Whether a snapshot is enough to know that `activity` is still current.
    fn trusts_snapshots(&self) -> bool {
        self.settled && self.failures == 0
    }

    /// How far back to read for listeners that saw everything until `since`.
    fn reads_from(&self, since: Option<Timestamp>, now_ms: i64) -> Option<Timestamp> {
        let is_gap = self.read_at_ms.map_or(true, |read| now_ms - read > GAP_MS);
        let margin = if is_gap {
            RUN_DURATION_MARGIN
        } else {
            SignedDuration::ZERO
        };
        since.and_then(|since| since.checked_sub(margin).ok())
    }

    /// Brings `activity` up to date, reading the pull requests unless `snapshot` matches it.
    fn refresh(
        &mut self,
        reader: &ActivityReader,
        slug: &str,
        snapshot: Option<Result<Snapshot, String>>,
        failed_runs: Option<Result<FailedRuns, String>>,
        from: Option<Timestamp>,
        now_ms: u64,
    ) -> Result<&Activity, String> {
        let failed_runs = failed_runs.transpose()?.unwrap_or_default();
        let known = self.activity.as_ref().map(Activity::snapshot);
        let current = match snapshot.transpose()? {
            Some(snapshot) if known.as_ref() == Some(&snapshot) => self.activity.take(),
            _ => None,
        };
        let activity = match current {
            Some(activity) => activity,
            None => {
                let read = reader.activity(slug, now_ms, self.fields, from)?;
                self.settled = known == Some(read.snapshot());
                read
            }
        };
        Ok(self.activity.insert(Activity {
            failed_runs,
            ..activity
        }))
    }
}

/// An enabled automation listening to one of its target repositories.
struct Listener<'a> {
    definition: &'a AutomationDefinition,
    repo_id: String,
    cursor: Option<GithubCursor>,
    /// Whether one of its triggers is for failed runs of the repository.
    wants_runs: bool,
    /// Whether the search for the owner's review requests finds all its triggers are for.
    only_searches: bool,
}

impl Listener<'_> {
    fn since(&self) -> Option<Timestamp> {
        let cursor = self.cursor.as_ref().filter(|_| !self.only_searches);
        cursor.and_then(|cursor| instant(&cursor.since))
    }

    fn runs_since(&self) -> Option<Timestamp> {
        let cursor = self.cursor.as_ref().filter(|_| self.wants_runs);
        cursor.and_then(runs_since)
    }

    /// When what `activity` leaves unread begins to matter: the last poll, if more changed since
    /// then than was read.
    fn missed_since(&self, activity: &Activity) -> Option<Timestamp> {
        let unread = [
            (activity.pull_requests_unread_before, self.since()),
            (activity.failed_runs.unread_before, self.runs_since()),
        ];
        unread
            .into_iter()
            .filter(|(unread_before, since)| is_after(*unread_before, *since))
            .filter_map(|(_, since)| since)
            .min()
    }
}

/// One piece of pull request activity, as event triggers match it.
#[derive(Debug, PartialEq)]
struct Change<'a> {
    kind: GithubEventKind,
    pr: &'a PullRequest,
    review: Option<&'a Review>,
    comment: Option<&'a Comment>,
    run: Option<&'a WorkflowRun>,
    event: Option<&'a TimelineEvent>,
}

impl GithubTriggers {
    pub fn new(github: Arc<dyn GithubActivity>) -> Self {
        Self {
            reader: ActivityReader::new(github),
            polls: HashMap::new(),
            repositories: HashMap::new(),
        }
    }

    /// Polls the repositories that are due and fires the automations their activity matches.
    pub fn poll(
        &mut self,
        store: &RunStore,
        executor: &dyn Executor,
        definitions: &[&AutomationDefinition],
        now: Timestamp,
    ) -> Vec<EventRun> {
        let now_ms = now.as_millisecond();
        let mut runs = Vec::new();
        let asked_at_ms = now_ms.max(0) as u64;
        let mut listening = self.listening(store, definitions);
        listening.retain(|slug, _| self.polls.entry(slug.clone()).or_default().due_at_ms <= now_ms);
        for (slug, listeners) in &listening {
            let poll = self.polls.entry(slug.clone()).or_default();
            let fields = ActivityFields::for_listeners(listeners);
            if fields != poll.fields {
                poll.fields = fields;
                poll.settled = false;
                poll.activity = None;
            }
        }
        // Before the pull requests, so that the ones the runs are for are among them.
        let mut failed_runs = self.failed_runs(&listening, asked_at_ms);
        let mut snapshots = self.snapshots(listening.keys(), asked_at_ms);
        for (slug, listeners) in listening {
            let poll = self.polls.entry(slug.clone()).or_default();
            poll.due_at_ms = now_ms + INTERVAL_MS as i64;
            let failures = std::mem::take(&mut poll.failures);
            let snapshot = snapshots.remove(&slug);
            let failed_runs = failed_runs.remove(&slug);
            let since = listeners.iter().filter_map(Listener::since).min();
            let from = poll.reads_from(since, now_ms);
            let reader = &self.reader;
            let refreshed = poll.refresh(reader, &slug, snapshot, failed_runs, from, asked_at_ms);
            match refreshed {
                Ok(activity) => {
                    let polled = format!(
                        "Polled GitHub for {slug}: {} open pull requests, {} failed workflow runs",
                        activity.pull_requests.len(),
                        activity.failed_runs.runs.len()
                    );
                    log::info!("{polled}");
                    for listener in listeners {
                        runs.extend(see(store, executor, listener, &slug, activity, now));
                    }
                    poll.read_at_ms = Some(now_ms);
                }
                Err(error) => {
                    poll.failures = failures + 1;
                    poll.due_at_ms =
                        now_ms + backoff_ms(INTERVAL_MS, poll.failures, MAX_BACKOFF_MS) as i64;
                    let failed = format!("Polling GitHub for {slug} failed: {error}");
                    log::warn!("{failed}");
                }
            }
        }
        runs
    }

    /// The failed runs of the repositories where one of the listeners wants them.
    fn failed_runs(
        &self,
        listening: &BTreeMap<String, Vec<Listener>>,
        now_ms: u64,
    ) -> HashMap<String, Result<FailedRuns, String>> {
        listening
            .iter()
            .filter(|(_, listeners)| listeners.iter().any(|listener| listener.wants_runs))
            .map(|(slug, listeners)| {
                let since = listeners.iter().filter_map(Listener::runs_since).min();
                let from = self.polls[slug].reads_from(since, now_ms as i64);
                let runs = self.reader.failed_runs(slug, now_ms, from);
                (slug.clone(), runs)
            })
            .collect()
    }

    /// The snapshots of the repositories among `slugs` for which one is enough.
    fn snapshots<'a>(
        &self,
        slugs: impl Iterator<Item = &'a String>,
        now_ms: u64,
    ) -> HashMap<String, Result<Snapshot, String>> {
        let trusting: Vec<&str> = slugs
            .filter(|slug| self.polls.get(*slug).is_some_and(Poll::trusts_snapshots))
            .map(String::as_str)
            .collect();
        let snapshots = self.reader.snapshots(&trusting, now_ms);
        trusting
            .into_iter()
            .map(String::from)
            .zip(snapshots)
            .collect()
    }

    /// The enabled automations with GitHub event triggers, by the GitHub repository of each
    /// target repository they listen to. Paused ones drop their cursors.
    fn listening<'a>(
        &mut self,
        store: &RunStore,
        definitions: &[&'a AutomationDefinition],
    ) -> BTreeMap<String, Vec<Listener<'a>>> {
        let mut listening: BTreeMap<String, Vec<Listener<'a>>> = BTreeMap::new();
        for definition in definitions {
            let triggers = &definition.trigger.github_events;
            if triggers.is_empty() {
                continue;
            }
            let mut state = match store.state(&definition.name) {
                Ok(state) => state,
                Err(error) => {
                    let unreadable = format!("GitHub triggers of {}: {error}", definition.name);
                    log::warn!("{unreadable}");
                    continue;
                }
            };
            if !state.enabled {
                if !state.github_cursor.is_empty() {
                    update_state(store, definition, |state| state.github_cursor.clear());
                }
                continue;
            }
            for repo in &definition.target.repos {
                if !triggers.iter().any(|trigger| listens(trigger, &repo.id)) {
                    continue;
                }
                let Some(slug) = self.repository(repo) else {
                    continue;
                };
                let cursor = state.github_cursor.remove(&slug);
                listening.entry(slug).or_default().push(Listener {
                    definition,
                    repo_id: repo.id.clone(),
                    cursor,
                    wants_runs: triggers.iter().any(|trigger| {
                        trigger.kind == GithubEventKind::CiFailed && listens(trigger, &repo.id)
                    }),
                    only_searches: triggers
                        .iter()
                        .filter(|trigger| listens(trigger, &repo.id))
                        .all(is_searched),
                });
            }
        }
        listening
    }

    /// The GitHub repository of `repo`'s checkout, resolved once; why not is logged once.
    fn repository(&mut self, repo: &TargetRepo) -> Option<String> {
        let reader = &self.reader;
        let resolved = self.repositories.entry(repo.id.clone()).or_insert_with(|| {
            let resolved = match &repo.local_path {
                Some(checkout) => reader.repository(checkout),
                None => Err("it has no local checkout".into()),
            };
            if let Err(error) = &resolved {
                let skipped = format!("GitHub triggers skip {}: {error}", repo.name);
                log::warn!("{skipped}");
            }
            resolved
        });
        resolved.as_ref().ok().cloned()
    }
}

fn is_searched(trigger: &GithubEventTrigger) -> bool {
    trigger.kind == GithubEventKind::ReviewRequested
        && trigger.reviewer.as_deref() == Some(GITHUB_OWNER)
}

fn listens(trigger: &GithubEventTrigger, repo_id: &str) -> bool {
    trigger.repo.as_deref().map_or(true, |repo| repo == repo_id)
}

/// Fires `listener` for the activity after its cursor and moves the cursor past it. Without a
/// cursor, the activity only becomes one.
fn see(
    store: &RunStore,
    executor: &dyn Executor,
    listener: Listener,
    slug: &str,
    activity: &Activity,
    now: Timestamp,
) -> Vec<EventRun> {
    let definition = listener.definition;
    let missed_since = listener.missed_since(activity);
    let cursor = listener
        .cursor
        .filter(|cursor| instant(&cursor.since).is_some());
    let Some(cursor) = cursor else {
        let started = format!(
            "GitHub triggers of {} start on {slug} after {}",
            definition.name,
            stamp(now)
        );
        log::info!("{started}");
        let baseline = GithubCursor {
            since: stamp(now),
            heads: heads(activity),
            runs_since: Some(stamp(now)),
        };
        save_seen(store, definition, slug, baseline, None);
        return Vec::new();
    };
    let own = Own::of(definition);
    let mut runs = Vec::new();
    for change in changes(activity, &cursor, &own) {
        let triggers = &definition.trigger.github_events;
        if !triggers
            .iter()
            .any(|trigger| matches(trigger, &change, &listener.repo_id, &activity.viewer))
        {
            continue;
        }
        match fire(store, executor, definition, slug, &change, now) {
            Ok(fired) => runs.push(EventRun {
                automation: definition.name.clone(),
                fired,
            }),
            Err(error) => {
                let failed = format!(
                    "{} could not fire on {}: {error}",
                    definition.name,
                    trigger_key(&change)
                );
                log::warn!("{failed}");
            }
        }
    }
    let mut seen = advanced(cursor, activity);
    if !listener.wants_runs {
        seen.runs_since = Some(stamp(now));
    }
    let missed = missed_since.map(|since| MissedActivity {
        at: stamp(now),
        since: stamp(since),
    });
    let is_missing = missed.is_some();
    save_seen(store, definition, slug, seen, missed);
    if is_missing {
        let unread = format!(
            "{} may have missed activity of {slug}: too much changed since its last poll",
            definition.name
        );
        log::warn!("{unread}");
        executor.inbox_changed(&definition.name);
    }
    runs
}

fn heads(activity: &Activity) -> BTreeMap<u64, String> {
    activity
        .pull_requests
        .iter()
        .map(|pr| (pr.number, pr.head_ref_oid.clone()))
        .collect()
}

/// GitHub's newest instants in `activity`, when they are past the cursor, and the heads it shows.
/// Runs have their own: they are read apart from the pull requests, so one says nothing of what
/// happened to the others before it.
fn advanced(cursor: GithubCursor, activity: &Activity) -> GithubCursor {
    let since = instant(&cursor.since);
    let prs = &activity.pull_requests;
    let newest = prs
        .iter()
        .map(|pr| pr.updated_at.as_str())
        .chain(prs.iter().flat_map(|pr| {
            pr.reviews
                .iter()
                .filter_map(|review| review.submitted_at.as_deref())
        }))
        .chain(prs.iter().flat_map(|pr| {
            pr.comments
                .iter()
                .map(|comment| comment.created_at.as_str())
        }))
        .chain(
            prs.iter()
                .flat_map(|pr| pr.timeline.iter().map(|event| event.created_at.as_str())),
        )
        .filter_map(instant)
        .max()
        .filter(|newest| Some(*newest) > since);
    let runs_since = runs_since(&cursor);
    let newest_run = activity
        .failed_runs
        .runs
        .iter()
        .filter_map(|run| instant(&run.updated_at))
        .max();
    GithubCursor {
        runs_since: newest_run.max(runs_since).map(stamp),
        since: newest.map_or(cursor.since, stamp),
        heads: heads(activity),
    }
}

fn runs_since(cursor: &GithubCursor) -> Option<Timestamp> {
    instant(cursor.runs_since.as_ref().unwrap_or(&cursor.since))
}

fn save_seen(
    store: &RunStore,
    definition: &AutomationDefinition,
    slug: &str,
    cursor: GithubCursor,
    missed: Option<MissedActivity>,
) {
    update_state(store, definition, |state| {
        state.github_cursor.insert(slug.to_string(), cursor);
        if let Some(missed) = missed {
            state.github_missed.insert(slug.to_string(), missed);
        }
    });
}

fn update_state(
    store: &RunStore,
    definition: &AutomationDefinition,
    update: impl FnOnce(&mut AutomationState),
) {
    let saved = store.writer(&definition.name).and_then(|writer| {
        let mut state = store.state(&definition.name)?;
        update(&mut state);
        writer.save_state(&state)
    });
    if let Err(error) = saved {
        let unsaved = format!("GitHub cursor of {} not saved: {error}", definition.name);
        log::warn!("{unsaved}");
    }
}

/// What the automation does on GitHub as the owner: pull requests on the branches it names and
/// comments carrying its marker.
struct Own {
    branch_prefix: Option<String>,
    comment_marker: String,
}

impl Own {
    /// The fixed start of the automation's branch template, with its name in place, when it
    /// names the automation: a shorter prefix would claim the owner's own branches.
    fn of(definition: &AutomationDefinition) -> Self {
        let name = &definition.name;
        let branch_prefix = definition.target.branch.as_ref().and_then(|template| {
            let rendered = template.replace("{automation}", name);
            let fixed = rendered.split('{').next().unwrap_or_default();
            fixed.contains(name.as_str()).then(|| fixed.to_string())
        });
        Self {
            branch_prefix,
            comment_marker: format!("<!-- wtm:{name}:"),
        }
    }

    fn pull_request(&self, pr: &PullRequest) -> bool {
        self.branch_prefix
            .as_ref()
            .is_some_and(|prefix| pr.head_ref_name.starts_with(prefix.as_str()))
    }
}

/// The activity after `cursor` of pull requests that are not the automation's own: opened,
/// pushed to, reviewed by others, comments by others mentioning the owner, and failed runs.
fn changes<'a>(activity: &'a Activity, cursor: &GithubCursor, own: &Own) -> Vec<Change<'a>> {
    let since = instant(&cursor.since);
    let after = |at: &str| instant(at) > since;
    let others = |author: &str| !author.is_empty() && !same(author, &activity.viewer);
    let change = |kind, pr| Change {
        kind,
        pr,
        review: None,
        comment: None,
        run: None,
        event: None,
    };
    let prs = || {
        activity
            .pull_requests
            .iter()
            .filter(|pr| !own.pull_request(pr))
    };
    let mut changes = Vec::new();
    for pr in prs() {
        let pushed = match cursor.heads.get(&pr.number) {
            Some(head) => *head != pr.head_ref_oid,
            None => pr.committed_at.as_deref().is_some_and(after),
        };
        if after(&pr.created_at) {
            changes.push(change(GithubEventKind::Opened, pr));
        } else if pushed {
            changes.push(change(GithubEventKind::Updated, pr));
        }
        for review in pr.reviews.iter().filter(|review| {
            review.submitted_at.as_deref().is_some_and(after)
                && review.state != "PENDING"
                && others(&review.author)
        }) {
            changes.push(Change {
                review: Some(review),
                ..change(GithubEventKind::ReviewReceived, pr)
            });
        }
        for comment in pr.comments.iter().filter(|comment| {
            after(&comment.created_at)
                && others(&comment.author)
                && !comment.body.contains(&own.comment_marker)
                && mentions(&comment.body, &activity.viewer)
        }) {
            changes.push(Change {
                comment: Some(comment),
                ..change(GithubEventKind::Mentioned, pr)
            });
        }
        for event in pr.timeline.iter().filter(|event| after(&event.created_at)) {
            if let Some(kind) = still_in_place(pr, event) {
                changes.push(Change {
                    event: Some(event),
                    ..change(kind, pr)
                });
            }
        }
    }
    for pr in activity
        .awaiting_review
        .iter()
        .filter(|pr| !own.pull_request(pr))
    {
        let request = latest_review_request(pr, &activity.viewer)
            .filter(|event| after(&event.created_at))
            .filter(|event| still_in_place(pr, event).is_some())
            .filter(|event| !changes.iter().any(|change| is_for(change, event)));
        if let Some(event) = request {
            changes.push(Change {
                event: Some(event),
                ..change(GithubEventKind::ReviewRequested, pr)
            });
        }
    }
    for run in activity
        .failed_runs
        .runs
        .iter()
        .filter(|run| instant(&run.updated_at) > runs_since(cursor))
    {
        let ran_for = |pr: &&PullRequest| {
            run.pull_requests.contains(&pr.number) || run.head_sha == pr.head_ref_oid
        };
        if let Some(pr) = prs().find(ran_for) {
            changes.push(Change {
                run: Some(run),
                ..change(GithubEventKind::CiFailed, pr)
            });
        }
    }
    changes
}

fn latest_review_request<'a>(pr: &'a PullRequest, reviewer: &str) -> Option<&'a TimelineEvent> {
    pr.timeline
        .iter()
        .filter(|event| same(reviewer, &event.requested_reviewer))
        .max_by_key(|event| instant(&event.created_at))
}

fn is_for(change: &Change, event: &TimelineEvent) -> bool {
    change.event.is_some_and(|known| known.id == event.id)
}

/// The kind of `event` when the pull request still has the review request, assignee or label it
/// added.
fn still_in_place(pr: &PullRequest, event: &TimelineEvent) -> Option<GithubEventKind> {
    let has = |names: &[String], name: &str| names.iter().any(|candidate| same(name, candidate));
    let (kind, in_place) = match event.typename.as_str() {
        "ReviewRequestedEvent" => (
            GithubEventKind::ReviewRequested,
            has(&pr.review_requests, &event.requested_reviewer),
        ),
        "AssignedEvent" => (
            GithubEventKind::Assigned,
            has(&pr.assignees, &event.assignee),
        ),
        "LabeledEvent" => (GithubEventKind::Labeled, has(&pr.labels, &event.label)),
        _ => return None,
    };
    in_place.then_some(kind)
}

/// Whether `body` mentions `@login`, as GitHub links it.
fn mentions(body: &str, login: &str) -> bool {
    let login_char = |c: char| c.is_ascii_alphanumeric() || c == '-';
    let body = body.to_ascii_lowercase();
    let mention = format!("@{}", login.to_ascii_lowercase());
    !login.is_empty()
        && body.match_indices(&mention).any(|(at, _)| {
            let before = body[..at].chars().next_back();
            let after = body[at + mention.len()..].chars().next();
            !before.is_some_and(login_char) && !after.is_some_and(login_char)
        })
}

fn matches(trigger: &GithubEventTrigger, change: &Change, repo_id: &str, viewer: &str) -> bool {
    let pr = change.pr;
    let login = |who| owner_as(who, viewer);
    let event = |field: fn(&TimelineEvent) -> &String| change.event.map_or("", |e| field(e));
    trigger.kind == change.kind
        && listens(trigger, repo_id)
        && trigger
            .author
            .as_deref()
            .map_or(true, |author| same(login(author), &pr.author))
        && trigger.reviewer.as_deref().map_or(true, |reviewer| {
            requested(login(reviewer), event(|e| &e.requested_reviewer))
        })
        && trigger.assignee.as_deref().map_or(true, |assignee| {
            same(login(assignee), event(|e| &e.assignee))
        })
        && trigger
            .branch
            .as_deref()
            .map_or(true, |branch| match branch.strip_suffix('*') {
                Some(prefix) => pr.head_ref_name.starts_with(prefix),
                None => pr.head_ref_name == branch,
            })
        && trigger.label.as_deref().map_or(true, |label| {
            if change.kind == GithubEventKind::Labeled {
                same(label, event(|e| &e.label))
            } else {
                pr.labels.iter().any(|name| same(label, name))
            }
        })
}

/// `who`, with `me` standing for the owner's login.
fn owner_as<'a>(who: &'a str, viewer: &'a str) -> &'a str {
    if who == GITHUB_OWNER {
        viewer
    } else {
        who
    }
}

/// Whether `reviewer`, a login or a team as `org/team` or `team`, is who `requested` names.
fn requested(reviewer: &str, requested: &str) -> bool {
    let team = requested.split_once('/').map(|(_, team)| team);
    same(reviewer, requested) || team.is_some_and(|team| same(reviewer, team))
}

fn same(wanted: &str, name: &str) -> bool {
    !name.is_empty() && wanted.eq_ignore_ascii_case(name)
}

fn fire(
    store: &RunStore,
    executor: &dyn Executor,
    definition: &AutomationDefinition,
    slug: &str,
    change: &Change,
    now: Timestamp,
) -> Result<FiredRun, String> {
    let payload = payload(slug, change);
    check_payload(Some(&payload))?;
    let trigger = RunTrigger {
        source: RunSource::Event,
        trigger_key: trigger_key(change),
        scheduled_for: None,
        definition_hash: Some(definition.hash.clone()),
        test: false,
        task_id: None,
    };
    let fired = Fired {
        trigger,
        payload: Some(payload),
        now,
    };
    fire_trigger(store, executor, definition, fired, |automation, active| {
        pull_request_capacity_skip(store, automation, active, slug, change.pr.number)
    })
}

/// `concurrency.max_runs` counts the active runs for the same pull request, as their payloads
/// tell; the `active` pool counts every run.
fn pull_request_capacity_skip(
    store: &RunStore,
    automation: &Automation,
    active: &[RunState],
    slug: &str,
    number: u64,
) -> Option<SkipReason> {
    let same_pr = active
        .iter()
        .filter_map(|run| store.payload(&automation.name, &run.id).ok().flatten())
        .filter(|payload| payload["repo"] == slug && payload["pr"]["number"] == number)
        .count() as u64;
    if same_pr >= automation.max_runs {
        Some(SkipReason::AlreadyRunning)
    } else {
        pool_skip(automation, active)
    }
}

/// `pr:<n>:<action>:<head sha>` for opened and pushed pull requests, the review, comment or
/// timeline event id in place of the head for the others, and `workflow_run:<id>:<attempt>` for
/// failed runs.
fn trigger_key(change: &Change) -> String {
    if let Some(run) = change.run {
        return format!("workflow_run:{}:{}", run.id, run.run_attempt);
    }
    let subject = change
        .review
        .map(|review| review.database_id.to_string())
        .or_else(|| {
            change
                .comment
                .map(|comment| comment.database_id.to_string())
        })
        .or_else(|| change.event.map(|event| event.id.clone()))
        .unwrap_or_else(|| change.pr.head_ref_oid.clone());
    format!("pr:{}:{}:{subject}", change.pr.number, change.kind.action())
}

/// Untrusted: everything here comes from GitHub.
fn payload(slug: &str, change: &Change) -> Value {
    let pr = change.pr;
    json!({
        "source": "github",
        "type": change.kind.name(),
        "repo": slug,
        "concurrencyKey": format!("pr:{}", pr.number),
        "pr": {
            "number": pr.number,
            "title": pr.title,
            "url": pr.url,
            "author": pr.author,
            "headRefName": pr.head_ref_name,
            "baseRefName": pr.base_ref_name,
            "headSha": pr.head_ref_oid,
            "isDraft": pr.is_draft,
            "labels": pr.labels,
            "assignees": pr.assignees,
            "reviewRequests": pr.review_requests,
            "createdAt": pr.created_at,
            "updatedAt": pr.updated_at,
        },
        "review": change.review.map(|review| json!({
            "id": review.database_id,
            "state": review.state,
            "author": review.author,
            "body": cut(&review.body),
            "url": review.url,
            "submittedAt": review.submitted_at,
        })),
        "comment": change.comment.map(|comment| json!({
            "id": comment.database_id,
            "author": comment.author,
            "body": cut(&comment.body),
            "url": comment.url,
            "createdAt": comment.created_at,
        })),
        "workflowRun": change.run.map(|run| json!({
            "id": run.id,
            "attempt": run.run_attempt,
            "name": run.name,
            "url": run.html_url,
            "headSha": run.head_sha,
            "event": run.event,
            "updatedAt": run.updated_at,
        })),
        "timelineEvent": change.event.map(|event| json!({
            "id": event.id,
            "actor": event.actor,
            "createdAt": event.created_at,
            "requestedReviewer": non_empty(&event.requested_reviewer),
            "assignee": non_empty(&event.assignee),
            "label": non_empty(&event.label),
        })),
    })
}

fn non_empty(name: &str) -> Option<&str> {
    (!name.is_empty()).then_some(name)
}

fn cut(body: &str) -> String {
    body.chars().take(MAX_BODY_CHARS).collect()
}

fn instant(text: &str) -> Option<Timestamp> {
    parse_rfc3339(text)
}

fn stamp(instant: Timestamp) -> String {
    rfc3339_millis(instant)
}
