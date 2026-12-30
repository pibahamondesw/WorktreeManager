use std::fs;

use serde_json::json;
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::App;
use wtm_base::app_data::AppData;

use super::*;
use crate::agent_catalog::{fixtures::missing_agents, AgentCatalog};
use crate::definition::{
    Effect, IssueKind, StepKind, StepTask, DEFINITION_FILE, DIRECTORY_PREFERENCE,
};
use crate::store::events::{RunEvent, RunOutcome, RunSource, RunTrigger};
use crate::store::{Actor, Claim, Override};

const CAMPAIGN: &str = "\
# Owned by the platform team
schema: 1
name: demo
trigger:
  schedule: { cron: \"0 9 * * *\", tz: UTC } # every morning
target:
  workspace: Acme
  repos: [app]
  task: per-item # one task each
  branch: \"fix/{item.branch}\"
agent: { id: claude }

# What to work on
selector:
  github:
    search: \"is:pr is:open\"
  exclusive_on: [files]
  max_new_items: 2
pools: { active: 4 }
steps:
  # Fixes it
  - id: fix
    agent: { prompt: Fix it. }
";

const ROUTINE: &str = "\
# Owned by the platform team
schema: 1
name: demo
trigger:
  schedule: { cron: \"0 9 * * *\", tz: UTC } # every morning
  capacity: true
target:
  workspace: Acme
  repos: [app]
  task: none
agent: { id: claude }

# What to work on
concurrency:
  max_runs: 1000
pools: { active: 4 }
steps:
  - id: select
    select:
      github:
        search: is:pr is:open
      exclusive_on:
      - files
  - id: create_task
    publish:
    - wtm.task_create:
        repos:
        - app
        branch: fix/{item.branch}
  # Fixes it
  - id: fix
    agent: { prompt: Fix it. }
authorization:
  allow:
  - task_create
budgets:
  run_deadline: 365d
";

const HEAD: &str = "schema: 1\nname: demo\nagent: { id: claude }\n";
const TASKLESS: &str = "target: { workspace: Acme, repos: [app], task: none }\n";
const PER_ITEM: &str = "target: { workspace: Acme, repos: [app], task: per-item }\n";
const LINEAR: &str = "selector: { linear: { filter: {} } }\n";
const BODY: &str = "\nDo the work.\n\n<!-- keep me -->\n";

struct Automations {
    dir: PathBuf,
}

impl Automations {
    fn with(frontmatter: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("wtm-migrate-{}", uuid::Uuid::new_v4()));
        let automations = Self { dir };
        fs::create_dir_all(automations.folder().join("scripts")).unwrap();
        automations.define(frontmatter);
        automations
    }

    fn folder(&self) -> PathBuf {
        self.dir.join("demo")
    }

    fn define(&self, frontmatter: &str) {
        fs::write(self.folder().join(DEFINITION_FILE), document(frontmatter)).unwrap();
    }

    fn file(&self, name: &str) -> String {
        fs::read_to_string(self.folder().join(name)).unwrap()
    }

    fn store(&self) -> RunStore {
        RunStore::new(&self.dir.join("data"))
    }

    fn save(&self, state: &AutomationState) {
        self.store()
            .writer("demo")
            .unwrap()
            .save_state(state)
            .unwrap();
    }

    fn preview(&self) -> Preview {
        preview(&self.store(), &self.dir, "demo", &env()).unwrap()
    }

    fn apply(&self) -> Applied {
        apply(&self.store(), &self.dir, "demo", &env(), None).unwrap()
    }

    fn undo(&self) -> Result<Applied, String> {
        undo(&self.store(), &self.dir, "demo", &env())
    }

    fn active_run(&self) -> String {
        let trigger = RunTrigger {
            source: RunSource::Manual,
            trigger_key: uuid::Uuid::new_v4().to_string(),
            scheduled_for: None,
            definition_hash: None,
            test: false,
            task_id: None,
        };
        let store = self.store();
        match store.writer("demo").unwrap().claim(trigger).unwrap() {
            Claim::Created(id) | Claim::Existing(id) => id,
        }
    }
}

impl Drop for Automations {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn env() -> Environment {
    Environment {
        agents: missing_agents(),
        workspaces: serde_json::from_value(json!([
            { "id": "w1", "name": "Acme", "repos": [{ "id": "r1", "name": "app" }] }
        ]))
        .unwrap(),
        now: "2026-11-17T12:00:00Z".parse().unwrap(),
    }
}

fn document(frontmatter: &str) -> String {
    format!("---\n{frontmatter}---{BODY}")
}

fn ready(preview: Preview) -> (String, Vec<String>) {
    match preview {
        Preview::Ready { after, notes, .. } => (after, notes),
        Preview::Blocked { problems } => panic!("blocked: {problems:?}"),
    }
}

fn routine_of(frontmatter: &str) -> AutomationDefinition {
    let automations = Automations::with(frontmatter);
    applied(automations.apply()).definition.unwrap()
}

fn applied(applied: Applied) -> AutomationEntry {
    match applied {
        Applied::Applied { entry, .. } => *entry,
        Applied::Blocked { problems } => panic!("blocked: {problems:?}"),
    }
}

fn problems(automations: &Automations) -> Vec<String> {
    let before = automations.file(DEFINITION_FILE);
    let Preview::Blocked { problems } = automations.preview() else {
        panic!("expected it blocked");
    };
    let applied = automations.apply();
    assert!(matches!(applied, Applied::Blocked { problems: found } if found == problems));
    assert_eq!(automations.file(DEFINITION_FILE), before);
    assert!(!automations.folder().join(CAMPAIGN_FILE).exists() || problems[0].contains("keeps"));
    problems
}

fn problem(frontmatter: &str) -> String {
    let problems = problems(&Automations::with(frontmatter));
    assert_eq!(problems.len(), 1, "{problems:?}");
    problems[0].clone()
}

fn owner_set<T>(value: T) -> Option<Override<T>> {
    Some(Override::now(value, Actor::Cli))
}

#[test]
fn a_campaign_becomes_a_routine_that_keeps_what_the_owner_wrote() {
    let automations = Automations::with(CAMPAIGN);

    let (after, notes) = ready(automations.preview());

    assert_eq!(after, document(ROUTINE));
    assert_eq!(
        notes,
        [
            "Each run takes one item, and pools.active (4) bounds the items at work at once",
            "The batch size no longer applies: the free slots fill one item at a time",
            "New tasks work on the branch fix/{item.branch} as written, without your name before it",
            "Test runs show the task each item would get instead of creating it, so the steps after it work in a scratch directory",
        ]
    );
    assert_eq!(automations.file(DEFINITION_FILE), document(CAMPAIGN));
}

fn retirement(entry: &AutomationEntry) -> Vec<(&str, &str)> {
    let warnings = entry.warnings.iter();
    warnings
        .filter(|warning| warning.kind == IssueKind::Deprecated)
        .map(|warning| (warning.field.as_str(), warning.message.as_str()))
        .collect()
}

#[test]
fn an_invalid_folder_name_is_never_suggested_in_a_migration_command() {
    let automations = Automations::with(CAMPAIGN);
    let folder = automations.dir.join("demo copy");
    fs::rename(automations.folder(), &folder).unwrap();

    let campaign = load_automation(&folder, &env());

    assert!(campaign.errors.iter().any(|error| error.field == "name"));
    assert_eq!(retirement(&campaign), []);
}

#[test]
fn a_campaign_stays_valid_and_warns_of_its_retirement_until_it_is_migrated() {
    let automations = Automations::with(CAMPAIGN);

    let campaign = load_automation(&automations.folder(), &env());

    assert_eq!(
        retirement(&campaign),
        [(
            "selector",
            "campaigns still work, but a later version will reject selector; preview the routine it becomes with `wtm automation migrate demo`"
        )]
    );
    assert_eq!(campaign.errors, Vec::new());
    assert!(campaign.definition.unwrap().selector.is_some());
    assert_eq!(retirement(&applied(automations.apply())), []);
}

#[test]
fn applying_writes_what_was_shown_and_leaves_the_state_alone() {
    let automations = Automations::with(CAMPAIGN);
    let paused = AutomationState {
        cursor: Some(json!(3)),
        ..AutomationState::default()
    };
    automations.save(&paused);
    let Preview::Ready { hash, before, .. } = automations.preview() else {
        panic!("expected it ready");
    };

    let store = automations.store();
    let entry = applied(apply(&store, &automations.dir, "demo", &env(), Some(&hash)).unwrap());

    assert!(entry.was_campaign);
    assert!(entry.definition.unwrap().refills_from_queue());
    assert_eq!(automations.file(DEFINITION_FILE), document(ROUTINE));
    assert_eq!(automations.file(CAMPAIGN_FILE), before);
    assert_eq!(store.state("demo").unwrap(), paused);
    assert!(store.run_ids("demo").unwrap().is_empty());
}

#[test]
fn a_file_that_changed_since_the_preview_is_left_as_it_is() {
    let automations = Automations::with(CAMPAIGN);

    let stale = apply(
        &automations.store(),
        &automations.dir,
        "demo",
        &env(),
        Some("other"),
    );

    assert_eq!(stale.unwrap_err(), CHANGED_SINCE_PREVIEW);
    assert_eq!(automations.file(DEFINITION_FILE), document(CAMPAIGN));
}

#[test]
fn every_source_goes_on_as_the_select_step() {
    let sources = [
        ("{ github: { search: \"is:pr\" } }", 300),
        ("{ linear: { filter: {}, limit: 7 } }", 300),
        ("{ file: { path: queue.yaml } }", 300),
        (
            "{ run: [scripts/select.sh, \"{automation}\"], timeout: 2m }",
            120,
        ),
        ("{ agent: { prompt: Pick. }, timeout: 20m }", 1200),
    ];
    for (source, timeout) in sources {
        let automations = Automations::with(&format!("{HEAD}{TASKLESS}selector: {source}\n"));
        let script = automations.folder().join("scripts/select.sh");
        wtm_base::test_support::write_executable(&script, "#!/bin/sh\n");
        let campaign = Source::read(&automations.dir, "demo", &env())
            .unwrap()
            .definition(&automations.file(DEFINITION_FILE))
            .unwrap();
        let read = |source: &ItemSource| serde_json::to_value(source).unwrap();

        let routine = applied(automations.apply()).definition.unwrap();

        let select = routine.select_step().unwrap();
        assert_eq!(
            read(&select.source),
            read(&campaign.selector.unwrap().source)
        );
        assert_eq!(routine.steps[0].timeout_secs, Some(timeout));
        let ids: Vec<_> = routine.steps.iter().map(|step| step.id.as_str()).collect();
        assert_eq!(ids, ["select", "main"]);
    }
}

#[test]
fn what_changes_for_a_script_or_an_agent_that_selects_is_told() {
    let notes_of = |source: &str| {
        let automations = Automations::with(&format!("{HEAD}{TASKLESS}selector: {source}\n"));
        let script = automations.folder().join("scripts/select.sh");
        wtm_base::test_support::write_executable(&script, "#!/bin/sh\n");
        ready(automations.preview()).1
    };

    assert!(notes_of("{ run: [scripts/select.sh] }")[1].contains("free is 1"));
    assert!(notes_of("{ agent: { prompt: Pick. } }")[1].contains("one item per run"));
}

#[test]
fn a_tracked_campaign_creates_each_task_on_its_issue_s_branch() {
    let tracked = format!(
        "{HEAD}{PER_ITEM}{LINEAR}authorization: {{ allow: [linear_write] }}\ntracker: {{ linear: {{ team: ENG }} }}\n"
    );

    let routine = routine_of(&tracked);

    assert_eq!(routine.steps[1].id, "create_task");
    let StepKind::Publish(effects) = &routine.steps[1].kind else {
        panic!("expected it to publish");
    };
    let names: Vec<_> = effects.iter().map(Effect::name).collect();
    assert_eq!(names, ["linear.upsert", "wtm.task_create"]);
    let Effect::TaskCreate(task) = &effects[1] else {
        panic!("expected it to create the task");
    };
    assert_eq!(task.linear_issue.as_deref(), Some("{tracker.issue}"));
    assert_eq!(task.branch, None);
    assert_eq!(
        routine.authorization.allow,
        [Verb::LinearWrite, Verb::TaskCreate]
    );
    assert_eq!(routine.steps[2].task, StepTask::Item);
}

#[test]
fn a_campaign_whose_agent_has_no_tool_rules_may_create_its_tasks() {
    let codex = format!("{HEAD}{PER_ITEM}{LINEAR}").replace("claude", "codex");

    let routine = routine_of(&codex);

    assert_eq!(routine.authorization.allow, [Verb::TaskCreate]);
}

#[test]
fn step_ids_the_campaign_has_are_not_reused() {
    let taken = format!(
        "{HEAD}{PER_ITEM}{LINEAR}steps:\n- {{ id: select, command: [/bin/true] }}\n- {{ id: select_2, command: [/bin/true] }}\n"
    );

    let routine = routine_of(&taken);

    let ids: Vec<_> = routine.steps.iter().map(|step| step.id.as_str()).collect();
    assert_eq!(ids, ["select_3", "create_task", "select", "select_2"]);
}

#[test]
fn keys_written_in_one_line_or_with_other_line_ends_are_changed_too() {
    let inline = format!(
        "{HEAD}{TASKLESS}{LINEAR}trigger: {{ cli: true }}\nconcurrency:\n\n  # One pass at a time\n  max_runs: 1\n  key: \"{{automation}}\"\nbudgets:\n  run_deadline: 1h # of a pass\n  active_time: 2h\nsteps: [{{ id: work, command: [/bin/true] }}]"
    );
    for text in [
        format!("{inline}\n"),
        format!("{inline}\n").replace('\n', "\r\n"),
    ] {
        let automations = Automations::with("");
        let document = format!("---\n{text}---\nWork.\n");
        fs::write(automations.folder().join(DEFINITION_FILE), document).unwrap();

        let (after, _) = ready(automations.preview());

        let crlf = text.contains("\r\n");
        let line_end = if crlf { "\r\n" } else { "\n" };
        for expected in [
            "  # One pass at a time\n  max_runs: 1000\n  key: \"{automation}\"\n",
            "budgets:\n  run_deadline: 365d\n  active_time: 2h\n",
            "trigger:\n  cli: true\n  capacity: true\n",
            "- id: work\n  command:\n  - /bin/true\n",
        ] {
            let expected = expected.replace('\n', line_end);
            assert!(after.contains(&expected), "{expected}: {after}");
        }
        assert_eq!(
            after.matches('\r').count(),
            if crlf {
                after.matches('\n').count() - 3
            } else {
                0
            }
        );
    }
}

#[test]
fn the_limits_set_live_are_written_in_the_definition() {
    let automations = Automations::with(&format!(
        "{HEAD}{TASKLESS}{LINEAR}pools:\n  active: 2 # at work\n"
    ));
    let mut state = AutomationState::default();
    state.overrides.max_active = owner_set(5);
    state.overrides.max_open_prs = owner_set(9);
    state.overrides.batch_size = owner_set(1);
    automations.save(&state);

    let (after, notes) = ready(automations.preview());

    assert!(
        after.contains("pools:\n  active: 5\n  open_prs: 9\n"),
        "{after}"
    );
    assert_eq!(
        notes,
        [
            "Each run takes one item, and pools.active (5) bounds the items at work at once",
            "The batch size no longer applies: the free slots fill one item at a time",
            "The limits set live are now in the definition (pools.active: 5, pools.open_prs: 9)",
        ]
    );
}

#[test]
fn what_has_no_translation_is_explained_and_changes_nothing() {
    let taskless = format!("{HEAD}{TASKLESS}{LINEAR}");
    let per_item = format!("{HEAD}{PER_ITEM}{LINEAR}");
    let cases = [
        (
            format!("{taskless}completion: {{ max_runs: 3 }}\n"),
            "completion.max_runs counts selection passes",
        ),
        (
            format!("{HEAD}{LINEAR}target: {{ workspace: Acme, repos: [app], task: existing }}\ntrigger: {{ event: [{{ source: app, type: agent.done }}] }}\n"),
            "set target.existing_task",
        ),
        (
            format!("{per_item}authorization: {{ deny: [task_create] }}\n"),
            "authorization.deny has task_create",
        ),
        (
            format!("{taskless}x-shared: &shared {{ a: 1 }}\nnonsense: true\n"),
            "nonsense: unknown field",
        ),
    ];
    for (campaign, reason) in cases {
        let problem = problem(&campaign);
        assert!(problem.contains(reason), "{problem}");
    }
}

#[test]
fn a_campaign_that_goes_on_with_next_is_not_translated() {
    let automations = Automations::with(CAMPAIGN);
    let mut state = AutomationState::default();
    state.overrides.pace = owner_set(Pace::Next { remaining: 0 });
    automations.save(&state);

    assert!(problems(&automations)[0].contains("switch it to Continuous first"));
}

#[test]
fn a_selection_pass_in_progress_holds_the_migration_back() {
    let automations = Automations::with(CAMPAIGN);
    automations.active_run();

    assert!(problems(&automations)[0].contains("try again when it ends"));
}

#[test]
fn another_campaign_kept_in_the_folder_is_never_overwritten() {
    let automations = Automations::with(CAMPAIGN);
    let kept = automations.folder().join(CAMPAIGN_FILE);
    fs::write(&kept, "mine").unwrap();

    assert!(problems(&automations)[0].contains("already keeps another definition"));
    assert_eq!(automations.file(CAMPAIGN_FILE), "mine");
}

#[test]
fn a_frontmatter_that_cannot_change_in_part_is_left_as_it_is() {
    let shared = format!(
        "{HEAD}{TASKLESS}selector: {{ linear: &source {{ filter: {{}} }} }}\nx-same: *source\n"
    );
    let automations = Automations::with(&shared);

    let refused = preview(&automations.store(), &automations.dir, "demo", &env());

    assert_eq!(refused.unwrap_err(), UNSAFE_EDIT);
}

#[test]
fn a_routine_goes_back_to_the_campaign_it_was() {
    let automations = Automations::with(CAMPAIGN);
    automations.apply();
    let edited = ROUTINE.replace("Fix it.", "Fix it well.");
    automations.define(&edited);

    let entry = applied(automations.undo().unwrap());

    assert!(entry.definition.unwrap().selector.is_some() && !entry.was_campaign);
    assert_eq!(automations.file(DEFINITION_FILE), document(CAMPAIGN));
    assert_eq!(automations.file("AUTOMATION.routine.md"), document(&edited));
    assert!(!automations.folder().join(CAMPAIGN_FILE).exists());

    automations.apply();
    applied(automations.undo().unwrap());
    assert_eq!(automations.file("AUTOMATION.routine.md"), document(&edited));
    assert_eq!(
        automations.file("AUTOMATION.routine-2.md"),
        document(ROUTINE)
    );
}

#[test]
fn a_routine_with_runs_in_progress_does_not_go_back() {
    let automations = Automations::with(CAMPAIGN);
    automations.apply();
    let run_id = automations.active_run();
    let blocked = automations.undo().unwrap();
    let Applied::Blocked { problems } = blocked else {
        panic!("expected it blocked");
    };
    assert!(problems[0].starts_with("The routine has runs that have not ended (1, "));
    assert_eq!(automations.file(DEFINITION_FILE), document(ROUTINE));

    let store = automations.store();
    let writer = store.writer("demo").unwrap();
    let ended = RunEvent::Completed {
        outcome: RunOutcome::Reported,
    };
    writer.append(&run_id, &ended).unwrap();
    drop(writer);

    applied(automations.undo().unwrap());
}

#[test]
fn only_a_migrated_routine_goes_back_and_only_a_campaign_migrates() {
    let automations = Automations::with(CAMPAIGN);
    let not_migrated = "demo was not migrated from a campaign";
    assert_eq!(automations.undo().unwrap_err(), not_migrated);
    automations.apply();
    let again = preview(&automations.store(), &automations.dir, "demo", &env());
    assert_eq!(again.unwrap_err(), "demo is already a routine");

    automations.define(&CAMPAIGN.replace("4", "3"));

    assert_eq!(automations.undo().unwrap_err(), not_migrated);
}

#[test]
fn the_commands_migrate_and_go_back() {
    let automations = Automations::with(CAMPAIGN);
    let data_dir = automations.dir.join("app");
    fs::create_dir_all(&data_dir).unwrap();
    let preferences = json!({
        DIRECTORY_PREFERENCE: automations.dir,
        "workspaces": [
            { "id": "w1", "name": "Acme", "repos": [{ "id": "r1", "name": "app" }] }
        ],
    });
    fs::write(
        AppData::Preferences.path(&data_dir),
        preferences.to_string(),
    )
    .unwrap();
    let mut context = mock_context(noop_assets());
    context.config_mut().identifier = data_dir.to_string_lossy().into_owned();
    let app: App<MockRuntime> = mock_builder()
        .manage(AgentCatalog::new(missing_agents))
        .build(context)
        .unwrap();
    let handle = || app.handle().clone();

    let preview = automation_migration_preview(handle(), "demo".into());
    let preview = tauri::async_runtime::block_on(preview).unwrap();
    let Preview::Ready { hash, .. } = preview else {
        panic!("expected it ready");
    };
    let migrated = automation_migration_apply(handle(), "demo".into(), Some(hash));
    applied(tauri::async_runtime::block_on(migrated).unwrap());
    let undone = automation_migration_undo(handle(), "demo".into());
    applied(tauri::async_runtime::block_on(undone).unwrap());

    assert_eq!(automations.file(DEFINITION_FILE), document(CAMPAIGN));
}

#[test]
fn the_items_on_a_step_are_said_to_start_over_if_the_app_quits() {
    let automations = Automations::with(CAMPAIGN);
    let run_id = automations.active_run();
    let store = automations.store();
    let writer = store.writer("demo").unwrap();
    let item = RunEvent::ItemCreated {
        item: "a".into(),
        version: "1".into(),
        title: None,
        data: Default::default(),
    };
    writer.append(&run_id, &item).unwrap();
    let outcome = RunOutcome::Dispatched;
    writer
        .append(&run_id, &RunEvent::Completed { outcome })
        .unwrap();
    drop(writer);

    let (_, notes) = ready(automations.preview());

    assert!(
        notes[1].starts_with("Items on a step now (1) go on"),
        "{notes:?}"
    );
}
