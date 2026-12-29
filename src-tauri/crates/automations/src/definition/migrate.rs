//! Turns a campaign into the routine that does the same: its selector becomes a `select` step and
//! each run takes one item. The change is shown before it is applied; what cannot be translated
//! leaves the file as it is and says why. Applying keeps the campaign beside the definition, to go
//! back to it, and never starts a run nor changes whether the automation is paused.

mod frontmatter;
#[cfg(test)]
mod tests;

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_norway::{Mapping, Value as Yaml};
use tauri::{AppHandle, Runtime};

use self::frontmatter::Frontmatter;
use super::edit::{definition_file, read_definition, text_hash, UNSAFE_EDIT};
use super::fields::Report;
use super::validate::IMPLICIT_STEP_ID;
use super::{
    load_automation, parse_definition, split_frontmatter, AutomationDefinition, AutomationEntry,
    Environment, ItemSource, Sources, TaskMode, Verb,
};
use crate::actions::archive::ensure_unarchived;
use crate::scheduler::{is_active, open_items};
use crate::selector::claim::is_choosing;
use crate::store::events::RunState;
use crate::store::{write_atomically, AutomationState, Pace, RunStore};

/// The campaign a routine was, beside its definition.
pub(super) const CAMPAIGN_FILE: &str = "AUTOMATION.campaign.md";
/// `pools.active` bounds the items at work, so runs that wait must not hold others back.
const UNBOUNDED_RUNS: u64 = 1000;
/// A campaign's items have no deadline.
const NO_DEADLINE: &str = "365d";
const CHANGED_SINCE_PREVIEW: &str =
    "AUTOMATION.md changed since the migration was previewed; preview it again";

#[derive(Debug, Serialize)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Preview {
    Ready {
        /// SHA-256 of the file as it is, to apply what was shown.
        hash: String,
        before: String,
        after: String,
        /// What works in another way as a routine.
        notes: Vec<String>,
    },
    /// Nothing can be applied, and why.
    Blocked { problems: Vec<String> },
}

#[derive(Debug, Serialize)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Applied {
    Applied {
        entry: Box<AutomationEntry>,
        /// Where the definition it replaced is kept.
        kept: String,
    },
    /// Nothing was written.
    Blocked { problems: Vec<String> },
}

/// The definition a migration works on.
struct Source<'a> {
    file: PathBuf,
    folder: PathBuf,
    name: &'a str,
    env: &'a Environment,
    text: String,
}

impl<'a> Source<'a> {
    fn read(dir: &Path, name: &'a str, env: &'a Environment) -> Result<Self, String> {
        let file = definition_file(dir, name)?;
        Ok(Self {
            text: read_definition(&file)?,
            folder: dir.join(name),
            file,
            name,
            env,
        })
    }

    fn definition(&self, text: &str) -> Result<AutomationDefinition, Vec<String>> {
        let mut report = Report::new(self.file.display().to_string());
        let parsed = parse_definition(&mut report, &self.folder, self.name, self.env, text);
        parsed.ok_or_else(|| {
            let errors = report.errors.into_iter();
            errors
                .map(|error| format!("{}: {}", error.field, error.message))
                .collect()
        })
    }

    fn write(&self, text: &str) -> Result<(), String> {
        let target = fs::canonicalize(&self.file).map_err(|error| error.to_string())?;
        write_atomically(&target, text.as_bytes()).map_err(|error| error.to_string())
    }

    fn applied(&self, kept: &Path) -> Applied {
        Applied::Applied {
            entry: Box::new(load_automation(&self.folder, self.env)),
            kept: kept.display().to_string(),
        }
    }
}

pub fn preview(
    store: &RunStore,
    dir: &Path,
    name: &str,
    env: &Environment,
) -> Result<Preview, String> {
    let source = Source::read(dir, name, env)?;
    Ok(match translated(store, &source)? {
        Ok(routine) => Preview::Ready {
            hash: text_hash(&source.text),
            before: source.text,
            after: routine.text,
            notes: routine.notes,
        },
        Err(problems) => Preview::Blocked { problems },
    })
}

/// Applies what `preview` shows. With the `hash` it answered, a file that changed since is left
/// as it is.
pub fn apply(
    store: &RunStore,
    dir: &Path,
    name: &str,
    env: &Environment,
    hash: Option<&str>,
) -> Result<Applied, String> {
    let _writer = store.writer(name)?;
    let source = Source::read(dir, name, env)?;
    if hash.is_some_and(|hash| hash != text_hash(&source.text)) {
        return Err(CHANGED_SINCE_PREVIEW.into());
    }
    let routine = match translated(store, &source)? {
        Ok(routine) => routine,
        Err(problems) => return Ok(Applied::Blocked { problems }),
    };
    let kept = source.folder.join(CAMPAIGN_FILE);
    write_atomically(&kept, source.text.as_bytes()).map_err(|error| error.to_string())?;
    source.write(&routine.text)?;
    Ok(source.applied(&kept))
}

/// Goes back to the campaign a routine was, and keeps the routine beside it.
pub fn undo(
    store: &RunStore,
    dir: &Path,
    name: &str,
    env: &Environment,
) -> Result<Applied, String> {
    let _writer = store.writer(name)?;
    ensure_unarchived(store, name)?;
    let source = Source::read(dir, name, env)?;
    let campaign_file = source.folder.join(CAMPAIGN_FILE);
    let is_campaign = |definition: AutomationDefinition| definition.selector.is_some();
    if !campaign_file.is_file() || source.definition(&source.text).is_ok_and(is_campaign) {
        return Err(format!("{name} was not migrated from a campaign"));
    }
    let campaign = read_definition(&campaign_file)?;
    let mut problems = source.definition(&campaign).err().unwrap_or_default();
    let going_on = active_runs(store, name)?.len();
    if going_on > 0 {
        problems.push(format!(
            "The routine has runs that have not ended ({going_on}, counting those that wait); let them end or cancel them first, since a campaign cannot go on with them"
        ));
    }
    if !problems.is_empty() {
        return Ok(Applied::Blocked { problems });
    }
    let kept = free_routine_file(&source);
    write_atomically(&kept, source.text.as_bytes()).map_err(|error| error.to_string())?;
    source.write(&campaign)?;
    let _ = fs::remove_file(&campaign_file);
    Ok(source.applied(&kept))
}

/// `AUTOMATION.routine.md`, or the next name free when another routine is kept there.
fn free_routine_file(source: &Source) -> PathBuf {
    let named = |number: usize| match number {
        1 => source.folder.join("AUTOMATION.routine.md"),
        _ => source
            .folder
            .join(format!("AUTOMATION.routine-{number}.md")),
    };
    let mut number = 1;
    while named(number).exists() {
        number += 1;
    }
    named(number)
}

struct Routine {
    text: String,
    notes: Vec<String>,
}

/// The routine that does what the campaign does, or every reason it cannot be one.
fn translated(store: &RunStore, source: &Source) -> Result<Result<Routine, Vec<String>>, String> {
    let name = source.name;
    ensure_unarchived(store, name)?;
    let campaign = match source.definition(&source.text) {
        Ok(definition) => definition,
        Err(errors) => return Ok(Err(errors)),
    };
    if campaign.selector.is_none() {
        return Err(format!("{name} is already a routine"));
    }
    let state = store.state(name)?;
    let mut problems = untranslatable(&campaign, &state);
    if active_runs(store, name)?.iter().any(is_choosing) {
        problems.push("A selection pass is in progress; try again when it ends".into());
    }
    if keeps_another_campaign(source) {
        problems.push(format!(
            "{CAMPAIGN_FILE} already keeps another definition; move it out of the folder first"
        ));
    }
    if !problems.is_empty() {
        return Ok(Err(problems));
    }
    let text = routine_text(&campaign, &state, &source.text)?;
    let on_a_step = items_on_a_step(store, name)?;
    Ok(source.definition(&text).map(|routine| Routine {
        text,
        notes: notes(&campaign, &state, &routine, on_a_step),
    }))
}

fn active_runs(store: &RunStore, name: &str) -> Result<Vec<RunState>, String> {
    let runs = store.run_ids(name)?.into_iter();
    Ok(runs
        .filter_map(|id| store.run(name, &id).ok())
        .filter(|run| is_active(run.status))
        .collect())
}

fn items_on_a_step(store: &RunStore, name: &str) -> Result<usize, String> {
    let runs = store.run_ids(name)?.into_iter();
    let runs = runs.filter_map(|id| store.run(name, &id).ok());
    Ok(runs.map(|run| open_items(&run).count()).sum())
}

fn keeps_another_campaign(source: &Source) -> bool {
    let kept = source.folder.join(CAMPAIGN_FILE);
    kept.exists() && fs::read_to_string(kept).ok().as_deref() != Some(source.text.as_str())
}

fn untranslatable(campaign: &AutomationDefinition, state: &AutomationState) -> Vec<String> {
    let mut problems = Vec::new();
    if campaign.completion.max_runs.is_some() {
        problems.push(
            "completion.max_runs counts selection passes in a campaign and items in a routine; remove it or set completion.stop_after".to_string(),
        );
    }
    if let Some(Pace::Next { .. }) = state.overrides.pace.as_ref().map(|pace| pace.value) {
        problems.push(
            "It takes items one by one with Next, which a routine has not; switch it to Continuous first".into(),
        );
    }
    let target = &campaign.target;
    if target.task == TaskMode::Existing && target.existing_task.is_none() {
        problems.push(
            "Its items work in the task of the event that starts the run, and the runs a freed slot starts have no event; set target.existing_task".into(),
        );
    }
    for verb in task_verbs(campaign) {
        if campaign.authorization.deny.contains(&verb) {
            problems.push(format!(
                "authorization.deny has {}, which the step that creates each item's task needs",
                verb.name()
            ));
        }
    }
    problems
}

fn creates_tasks(campaign: &AutomationDefinition) -> bool {
    campaign.target.task == TaskMode::PerItem
}

/// A tracked campaign without a branch of its own works on the branch of each item's issue.
fn works_on_issue_branch(campaign: &AutomationDefinition) -> bool {
    creates_tasks(campaign) && campaign.target.branch.is_none()
}

/// What the effects that create an item's task need allowed.
fn task_verbs(campaign: &AutomationDefinition) -> Vec<Verb> {
    [
        (creates_tasks(campaign), Verb::TaskCreate),
        (works_on_issue_branch(campaign), Verb::LinearWrite),
    ]
    .into_iter()
    .filter_map(|(needed, verb)| needed.then_some(verb))
    .collect()
}

fn routine_text(
    campaign: &AutomationDefinition,
    state: &AutomationState,
    text: &str,
) -> Result<String, String> {
    let (written, _) = split_frontmatter(text).ok_or(UNSAFE_EDIT)?;
    let mut frontmatter = Frontmatter::parse(written)?;
    let mut added = vec![select_step(campaign, &frontmatter)];
    if creates_tasks(campaign) {
        added.push(task_step(campaign));
        frontmatter.set("target", "task", Some("none".into()));
        frontmatter.set("target", "branch", None);
        allow(&mut frontmatter, &task_verbs(campaign));
    }
    let max_runs = ("max_runs", Yaml::from(UNBOUNDED_RUNS));
    let concurrency = ("concurrency", mapping([max_runs.clone()]));
    let mut in_place_of_selector = Vec::new();
    match frontmatter.get("concurrency") {
        Some(_) => frontmatter.set("concurrency", max_runs.0, Some(max_runs.1)),
        None => in_place_of_selector.push(concurrency),
    }
    if frontmatter.get("steps").is_some() {
        frontmatter.prepend_steps(added);
    } else {
        added.push(mapping([
            ("id", IMPLICIT_STEP_ID.into()),
            ("agent", Yaml::Mapping(Mapping::new())),
        ]));
        in_place_of_selector.push(("steps", Yaml::Sequence(added)));
    }
    frontmatter.replace("selector", in_place_of_selector);
    frontmatter.set("trigger", "capacity", Some(true.into()));
    frontmatter.set("budgets", "run_deadline", Some(NO_DEADLINE.into()));
    for (pool, limit) in live_limits(state) {
        frontmatter.set("pools", pool, Some(limit.into()));
    }
    let routine = frontmatter.finish()?;
    let start = written.as_ptr() as usize - text.as_ptr() as usize;
    let end = start + written.len();
    Ok(format!("{}{routine}{}", &text[..start], &text[end..]))
}

fn select_step(campaign: &AutomationDefinition, frontmatter: &Frontmatter) -> Yaml {
    let selector = frontmatter.get("selector").and_then(Yaml::as_mapping);
    let mut source = selector.cloned().unwrap_or_default();
    source.shift_remove("max_new_items");
    let timeout = source.shift_remove("timeout");
    let id = free_step_id(campaign, "select");
    let mut step = vec![("id", id.into()), ("select", Yaml::Mapping(source))];
    step.extend(timeout.map(|timeout| ("timeout", timeout)));
    mapping(step)
}

/// The task a `per-item` target gave each item: reused on its branch, else created.
fn task_step(campaign: &AutomationDefinition) -> Yaml {
    let repos = campaign.target.repos.iter();
    let repos: Vec<Yaml> = repos.map(|repo| repo.name.as_str().into()).collect();
    let mut effects = Vec::new();
    let place = match &campaign.target.branch {
        Some(branch) => ("branch", branch.as_str().into()),
        None => {
            effects.push(Yaml::from("linear.upsert"));
            ("linear_issue", "{tracker.issue}".into())
        }
    };
    let task = mapping([("repos", Yaml::Sequence(repos)), place]);
    effects.push(mapping([("wtm.task_create", task)]));
    mapping([
        ("id", free_step_id(campaign, "create_task").into()),
        ("publish", Yaml::Sequence(effects)),
    ])
}

fn free_step_id(campaign: &AutomationDefinition, wanted: &str) -> String {
    let taken = |id: &String| campaign.steps.iter().any(|step| step.id == *id);
    let numbered = (2..).map(|number| format!("{wanted}_{number}"));
    std::iter::once(wanted.to_string())
        .chain(numbered)
        .find(|id| !taken(id))
        .unwrap_or_default()
}

fn allow(frontmatter: &mut Frontmatter, verbs: &[Verb]) {
    let mut allowed = match frontmatter.child("authorization", "allow") {
        Some(Yaml::Sequence(allowed)) => allowed.clone(),
        _ => Vec::new(),
    };
    for verb in verbs {
        let verb = Yaml::from(verb.name());
        if !allowed.contains(&verb) {
            allowed.push(verb);
        }
    }
    frontmatter.set("authorization", "allow", Some(Yaml::Sequence(allowed)));
}

/// The limits the owner set live, which a routine reads from its definition.
fn live_limits(state: &AutomationState) -> Vec<(&'static str, u64)> {
    let overrides = &state.overrides;
    [
        ("active", &overrides.max_active),
        ("open_prs", &overrides.max_open_prs),
    ]
    .into_iter()
    .filter_map(|(pool, limit)| Some((pool, limit.as_ref()?.value)))
    .collect()
}

fn mapping<'a>(entries: impl IntoIterator<Item = (&'a str, Yaml)>) -> Yaml {
    let entries = entries.into_iter();
    Yaml::Mapping(entries.map(|(key, value)| (key.into(), value)).collect())
}

fn notes(
    campaign: &AutomationDefinition,
    state: &AutomationState,
    routine: &AutomationDefinition,
    on_a_step: usize,
) -> Vec<String> {
    let selector = campaign.selector.as_ref();
    let source = selector.map(|selector| &selector.source);
    let batched = selector.is_some_and(|selector| selector.max_new_items.is_some())
        || state.overrides.batch_size.is_some();
    let live = live_limits(state);
    let written: Vec<String> = live
        .iter()
        .map(|(pool, limit)| format!("pools.{pool}: {limit}"))
        .collect();
    let active = routine.active_pool(&state.changed_variables());
    let choosing = match source {
        Some(ItemSource::Script { .. }) => Some(
            "The selector script is asked for one item at a time (free is 1); it should list the most important first",
        ),
        Some(ItemSource::Agent(_)) => Some(
            "The selector agent chooses one item per run, so it runs once for each item and once more to find nothing left",
        ),
        _ => None,
    };
    [
        Some(format!(
            "Each run takes one item, and pools.active ({active}) bounds the items at work at once"
        )),
        (on_a_step > 0).then(|| {
            format!("Items on a step now ({on_a_step}) go on, but one starts over if the app quits before it waits or ends")
        }),
        choosing.map(String::from),
        batched.then(|| "The batch size no longer applies: the free slots fill one item at a time".into()),
        (!written.is_empty()).then(|| {
            format!("The limits set live are now in the definition ({})", written.join(", "))
        }),
        campaign.target.branch.as_ref().filter(|_| creates_tasks(campaign)).map(|branch| {
            format!("New tasks work on the branch {branch} as written, without your name before it")
        }),
        creates_tasks(campaign).then(|| {
            "Test runs show the task each item would get instead of creating it, so the steps after it work in a scratch directory".into()
        }),
    ]
    .into_iter()
    .flatten()
    .collect()
}

async fn with_definitions<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    action: impl FnOnce(&RunStore, &Path, &Environment) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let store = RunStore::of(&app)?;
    let sources = Sources::of(&app)?;
    crate::actions::blocking(move || {
        let (dir, env) = sources.environment();
        action(&store, &dir, &env)
    })
    .await
}

#[tauri::command]
pub async fn automation_migration_preview<R: Runtime>(
    app: AppHandle<R>,
    name: String,
) -> Result<Preview, String> {
    with_definitions(app, move |store, dir, env| preview(store, dir, &name, env)).await
}

#[tauri::command]
pub async fn automation_migration_apply<R: Runtime>(
    app: AppHandle<R>,
    name: String,
    hash: Option<String>,
) -> Result<Applied, String> {
    with_definitions(app, move |store, dir, env| {
        apply(store, dir, &name, env, hash.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn automation_migration_undo<R: Runtime>(
    app: AppHandle<R>,
    name: String,
) -> Result<Applied, String> {
    with_definitions(app, move |store, dir, env| undo(store, dir, &name, env)).await
}
