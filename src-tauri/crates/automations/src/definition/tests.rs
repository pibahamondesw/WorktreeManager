use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{json, Value};

use super::fields::{duration_secs, is_step_id, string_list, template, Fields, Report};
use super::*;
use crate::agent_catalog::fixtures::missing_agents;
use wtm_base::agents::{
    permission::{PermissionMode, UnenforcedRules},
    AgentCapabilities, AgentDescriptor,
};

mod call;
mod defined_item;
mod select;
mod selector_agent;
mod slack_trigger;
mod step_outputs;
mod task_create;
mod variables;

const TARGET: &str = "target:\n  workspace: Acme\n  repos: [app]\n";
const AGENT: &str = "agent: { id: claude }\n";
const BODY: &str = "Do the work.";

static FOLDERS: AtomicUsize = AtomicUsize::new(0);

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "wm-automations-{}-{}",
        std::process::id(),
        FOLDERS.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn capabilities(enabled: bool) -> AgentCapabilities {
    AgentCapabilities {
        fork: None,
        review: enabled,
        rename: enabled,
        archive: enabled,
        models: enabled,
        effort: enabled,
        permission_modes: if enabled {
            &[PermissionMode::Interactive, PermissionMode::Unattended]
        } else {
            &[PermissionMode::Interactive]
        },
        interrupt: enabled,
        steer: enabled,
        compact: enabled,
        images: enabled,
        headless: enabled,
        tool_rules: enabled,
        classifier_approval: enabled,
        read_only: enabled,
        structured_output: enabled,
    }
}

fn descriptor(id: &'static str, installed: bool, enabled: bool) -> AgentDescriptor {
    AgentDescriptor {
        id,
        label: id,
        installed,
        capabilities: capabilities(enabled),
    }
}

fn workspaces() -> Value {
    json!([
        {
            "id": "w1",
            "name": "Acme",
            "repos": [
                { "id": "r1", "name": "app", "localPath": "/repos/rails" },
                { "id": "r2", "name": "api", "localPath": "/repos/api" }
            ]
        },
        { "name": "missing id" }
    ])
}

fn env() -> Environment {
    Environment {
        agents: vec![
            descriptor("claude", true, true),
            descriptor("codex", false, true),
            descriptor("basic", true, false),
            AgentDescriptor {
                capabilities: AgentCapabilities {
                    tool_rules: false,
                    classifier_approval: false,
                    ..capabilities(true)
                },
                ..descriptor("sandboxed", true, true)
            },
            AgentDescriptor {
                capabilities: AgentCapabilities {
                    read_only: false,
                    structured_output: false,
                    ..capabilities(true)
                },
                ..descriptor("plain", true, true)
            },
            AgentDescriptor {
                label: "OpenCode",
                capabilities: AgentCapabilities {
                    classifier_approval: false,
                    ..capabilities(true)
                },
                ..descriptor("opencode", true, true)
            },
        ],
        workspaces: stored_workspaces(&json!({ "workspaces": workspaces() })),
        now: "2026-10-29T12:00:00Z".parse().unwrap(),
    }
}

fn write_automation(dir: &Path, name: &str, frontmatter: &str, body: &str) -> PathBuf {
    let folder = dir.join(name);
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join(DEFINITION_FILE),
        format!("---\n{frontmatter}---\n{body}"),
    )
    .unwrap();
    folder
}

fn load_with(frontmatter: &str, body: &str, prepare: impl FnOnce(&Path)) -> AutomationEntry {
    let folder = write_automation(&temp_dir(), "demo", frontmatter, body);
    prepare(&folder);
    load_automation(&folder, &env())
}

fn load(frontmatter: &str) -> AutomationEntry {
    load_with(frontmatter, BODY, |_| {})
}

fn routine(extra: &str) -> String {
    format!("schema: 1\nname: demo\n{TARGET}{AGENT}{extra}")
}

fn valid(frontmatter: &str) -> AutomationDefinition {
    let entry = load(frontmatter);
    assert_eq!(entry.errors, Vec::new(), "{frontmatter}");
    entry.definition.unwrap()
}

fn issues(entry: &AutomationEntry) -> Vec<(&str, IssueKind)> {
    entry
        .errors
        .iter()
        .map(|issue| (issue.field.as_str(), issue.kind))
        .collect()
}

fn assert_issue(frontmatter: &str, field: &str, kind: IssueKind) {
    let entry = load(frontmatter);
    assert!(entry.definition.is_none(), "{frontmatter}");
    assert!(
        issues(&entry).contains(&(field, kind)),
        "{:#?}",
        entry.errors
    );
}

fn message(frontmatter: &str, field: &str) -> String {
    let entry = load(frontmatter);
    let issue = entry.errors.into_iter().find(|issue| issue.field == field);
    issue.unwrap().message
}

fn only_step(definition: &AutomationDefinition) -> &Step {
    assert_eq!(definition.steps.len(), 1);
    &definition.steps[0]
}

fn kind(step: &Step) -> Value {
    serde_json::to_value(&step.kind).unwrap()
}

#[test]
fn minimal_routine_fills_every_default() {
    let definition = valid(&routine(""));
    assert_eq!(definition.schema, 1);
    assert_eq!(definition.name, "demo");
    assert_eq!(definition.description, None);
    assert!(definition.trigger.manual);
    assert!(definition.trigger.schedule.is_none());
    assert_eq!(definition.concurrency.key, None);
    assert_eq!(definition.concurrency.max_runs, 1);
    assert_eq!(definition.target.workspace_id, "w1");
    assert_eq!(definition.target.task, TaskMode::PerRun);
    assert_eq!(
        definition.target.branch.as_deref(),
        Some("wtm/{automation}/{run.short_id}")
    );
    assert_eq!(definition.target.repos[0].id, "r1");
    assert_eq!(definition.target.repos[0].base, None);
    assert_eq!(
        definition.pools,
        Pools {
            active: 1,
            open_prs: 3,
            leases: BTreeMap::new(),
            valued: BTreeMap::new(),
        }
    );
    assert_eq!(
        definition.budgets,
        Budgets {
            active_time_secs: 3_600,
            repair_rounds: 3,
            wait_per_head_secs: 3_600,
            run_deadline_secs: 7_200,
            cost_usd: None,
        }
    );
    assert!(definition.authorization.allow.is_empty());
    assert_eq!(definition.report.inbox, InboxPolicy::OnFindings);
    assert_eq!(definition.completion, Completion::default());
    assert!(definition.tracker.is_none());
    assert_eq!(definition.instructions, BODY);
    assert_eq!(definition.hash.len(), 64);

    let step = only_step(&definition);
    assert_eq!((step.id.as_str(), step.label.as_str()), ("main", "main"));
    assert_eq!(step.timeout_secs, Some(3_600));
    assert_eq!(step.capacity, Capacity::Hold);
    assert_eq!(
        kind(step)["agent"]["agent"],
        json!({
            "id": "claude",
            "model": "default",
            "effort": null,
            "permission": {
                "mode": "auto",
                "allow": [],
                "deny": [],
                "pendingTimeoutSecs": 600,
                "pendingDefault": "deny",
                "unenforcedRules": "refuse"
            }
        })
    );
}

#[test]
fn pr_babysitter_example_from_the_spec_is_valid() {
    let definition = valid(
        "schema: 1
name: demo
description: Weekday triage of my open app PRs.
trigger:
  schedule: { cron: \"0 9 * * 1-5\", tz: America/Santiago }
target:
  workspace: Acme
  repos: [app]
  task: per-run
agent: { id: claude, model: default, effort: medium }
steps:
  - id: triage
    agent:
      skill: pr-triage
      readonly: true
      fresh_session: true
      result: verdict
budgets: { run_deadline: 45m }
report: { inbox: on_findings, archive_noop: true }
",
    );
    let schedule = definition.trigger.schedule.as_ref().unwrap();
    assert_eq!(schedule.cron, "0 9 * * 1-5");
    assert_eq!(schedule.catch_up, CatchUp::Latest);
    assert_eq!(definition.budgets.run_deadline_secs, 45 * 60);
    let step = &kind(only_step(&definition))["agent"];
    assert_eq!(step["agent"]["effort"], "medium");
    assert_eq!(step["result"], "verdict");
    assert_eq!(
        (&step["readonly"], &step["freshSession"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(step["skill"], "pr-triage");
}

#[test]
fn directory_lists_valid_and_invalid_definitions_and_ignores_other_entries() {
    let dir = temp_dir();
    write_automation(&dir, "b-broken", "schema: 1\nname: b-broken\n", BODY);
    write_automation(
        &dir,
        "a-valid",
        &routine("").replace("demo", "a-valid"),
        BODY,
    );
    fs::create_dir_all(dir.join("notes")).unwrap();
    fs::write(dir.join("README.md"), "ignored").unwrap();

    let entries = load_directory(&dir, &env()).unwrap();
    let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, ["a-valid", "b-broken"]);
    assert!(entries[0].definition.is_some());
    assert!(entries[1].definition.is_none());
    assert_eq!(
        issues(&entries[1]),
        [
            ("target", IssueKind::Missing),
            ("agent.id", IssueKind::Missing)
        ]
    );
    assert_eq!(
        entries[1].path,
        dir.join("b-broken")
            .join(DEFINITION_FILE)
            .display()
            .to_string()
    );
    assert_eq!(entries[1].errors[0].path, entries[1].path);
}

#[test]
fn a_missing_directory_has_no_automations_and_an_unreadable_one_fails() {
    let dir = temp_dir();
    assert!(load_directory(&dir.join("absent"), &env())
        .unwrap()
        .is_empty());
    fs::write(dir.join("file"), "").unwrap();
    assert!(load_directory(&dir.join("file"), &env())
        .unwrap_err()
        .starts_with("Could not read"));
}

#[test]
fn named_automations_are_loaded_by_folder_name_only() {
    let dir = temp_dir();
    write_automation(&dir, "demo", &routine(""), BODY);
    assert!(load_named(&dir, "demo", &env())
        .unwrap()
        .definition
        .is_some());
    assert_eq!(
        load_named(&dir, "absent", &env()).unwrap_err(),
        "No automation named absent"
    );
    assert!(load_named(&dir, "../demo", &env()).is_err());
}

#[test]
fn unreadable_files_are_read_errors() {
    let folder = temp_dir().join("demo");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join(DEFINITION_FILE), [0xff, 0xfe]).unwrap();
    let entry = load_automation(&folder, &env());
    assert_eq!(issues(&entry), [("", IssueKind::Read)]);
}

#[test]
fn frontmatter_must_be_a_delimited_yaml_map() {
    let dir = temp_dir().join("demo");
    fs::create_dir_all(&dir).unwrap();
    for text in [
        "no frontmatter",
        "---\nschema: 1\n",
        "---\nschema: [1\n---\n",
        "---\njust text\n---\n",
    ] {
        fs::write(dir.join(DEFINITION_FILE), text).unwrap();
        let entry = load_automation(&dir, &env());
        assert_eq!(issues(&entry), [("", IssueKind::Frontmatter)], "{text}");
    }
}

#[test]
fn byte_order_marks_and_crlf_lines_are_accepted() {
    let folder = temp_dir().join("demo");
    fs::create_dir_all(&folder).unwrap();
    let text = format!(
        "\u{feff}---\r\n{}---\r\n{BODY}\r\n",
        routine("").replace('\n', "\r\n")
    );
    fs::write(folder.join(DEFINITION_FILE), text).unwrap();
    let entry = load_automation(&folder, &env());
    assert_eq!(entry.errors, Vec::new());
    assert_eq!(entry.definition.unwrap().instructions, BODY);
}

#[test]
fn newer_schemas_report_only_the_version() {
    let entry = load(&format!("schema: 2\nunknown: true\n{TARGET}"));
    assert_eq!(issues(&entry), [("schema", IssueKind::Schema)]);
    assert!(entry.errors[0].message.contains("newer WorktreeManager"));
    assert_issue("schema: 0\nname: demo\n", "schema", IssueKind::Schema);
    assert_issue("name: demo\n", "schema", IssueKind::Missing);
}

#[test]
fn unknown_fields_are_errors_except_extensions() {
    assert_issue(&routine("color: blue\n"), "color", IssueKind::UnknownField);
    assert_issue(
        &format!(
            "schema: 1\nname: demo\n{AGENT}target:\n  workspace: Acme\n  repos: [api]\n  extra: 1\n"
        ),
        "target.extra",
        IssueKind::UnknownField,
    );
    valid(&routine("x-note: anything\n"));
}

#[test]
fn name_must_be_a_slug_equal_to_the_folder() {
    assert_issue(
        &routine("").replace("name: demo", "name: Demo"),
        "name",
        IssueKind::Invalid,
    );
    assert!(
        message(&routine("").replace("name: demo", "name: other"), "name")
            .contains("folder name demo")
    );
    assert_issue(
        &routine("").replace("name: demo", "name: 7"),
        "name",
        IssueKind::Invalid,
    );
}

#[test]
fn description_is_a_short_string() {
    let long = "a".repeat(501);
    assert_issue(
        &routine(&format!("description: {long}\n")),
        "description",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("description: [a]\n"),
        "description",
        IssueKind::Invalid,
    );
}

#[test]
fn instructions_are_required_unless_every_agent_step_has_a_prompt_or_skill() {
    let entry = load_with(&routine(""), "  \n", |_| {});
    assert_eq!(issues(&entry), [("instructions", IssueKind::Missing)]);
    let prompted = routine("steps:\n  - id: work\n    agent: { prompt: Work. }\n");
    assert!(load_with(&prompted, "", |_| {}).definition.is_some());
    let entry = load_with(&routine(""), &"a".repeat(15_001), |_| {});
    assert_eq!(issues(&entry), [("instructions", IssueKind::Invalid)]);
}

#[test]
fn schedules_accept_shorthand_and_maps() {
    let definition = valid(&routine(
        "trigger:\n  manual: false\n  schedule: \"*/15 * * * *\"\n",
    ));
    assert!(!definition.trigger.manual);
    let schedule = definition.trigger.schedule.unwrap();
    assert_eq!(schedule.tz, "America/Santiago");
    let definition = valid(&routine(
        "trigger:\n  cli: false\n  schedule: { cron: \"0 9 * * *\", tz: Europe/Madrid, catch_up: skip }\n",
    ));
    let schedule = definition.trigger.schedule.unwrap();
    assert_eq!(
        (schedule.tz.as_str(), schedule.catch_up),
        ("Europe/Madrid", CatchUp::Skip)
    );
}

#[test]
fn schedules_need_a_valid_cron_timezone_and_spacing() {
    assert_issue(
        &routine("trigger:\n  schedule: \"0 9 * *\"\n"),
        "trigger.schedule",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("trigger:\n  schedule: { cron: \"0 0 0 9 * *\" }\n"),
        "trigger.schedule.cron",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("trigger:\n  schedule: { cron: \"0 9 * * *\", tz: Mars/Olympus }\n"),
        "trigger.schedule.tz",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("trigger:\n  schedule: { tz: UTC }\n"),
        "trigger.schedule.cron",
        IssueKind::Missing,
    );
    assert!(message(
        &routine("trigger:\n  schedule: \"*/10 * * * *\"\n"),
        "trigger.schedule"
    )
    .contains("less than 15 minutes apart"));
}

#[test]
fn schedules_name_the_two_closest_slots_in_their_timezone() {
    assert_eq!(
        message(
            &routine("trigger:\n  schedule: { cron: \"*/10 * * * *\", tz: America/Santiago }\n"),
            "trigger.schedule.cron"
        ),
        "fires at 2026-10-29 09:10:00 -03 and 2026-10-29 09:20:00 -03, less than 15 minutes apart"
    );
}

#[test]
fn timezones_must_match_an_iana_name_exactly() {
    valid(&routine(
        "trigger:\n  schedule: { cron: \"0 9 * * *\", tz: US/Eastern }\n",
    ));
    assert_eq!(
        message(
            &routine("trigger:\n  schedule: { cron: \"0 9 * * *\", tz: america/santiago }\n"),
            "trigger.schedule.tz"
        ),
        "america/santiago is not an IANA timezone"
    );
}

#[test]
fn schedules_that_never_fire_are_invalid() {
    assert_eq!(
        message(
            &routine("trigger:\n  schedule: \"0 0 31 2 *\"\n"),
            "trigger.schedule"
        ),
        "never fires"
    );
}

#[test]
fn triggers_need_one_enabled_source_and_reject_unknown_ones() {
    assert_issue(
        &routine("trigger:\n  manual: false\n"),
        "trigger",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("trigger:\n  manual: \"yes\"\n"),
        "trigger.manual",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("trigger:\n  event: [{ source: gitlab, type: pr.merged }]\n"),
        "trigger.event[0].source",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("trigger:\n  cli: \"yes\"\n"),
        "trigger.cli",
        IssueKind::Invalid,
    );
}

#[test]
fn the_cli_trigger_alone_enables_a_definition() {
    let definition = valid(&routine("trigger:\n  manual: false\n  cli: true\n"));
    assert!(definition.trigger.cli);
    assert!(!definition.trigger.manual);
    assert!(!valid(&routine("")).trigger.cli);
}

#[test]
fn routines_may_refill_their_freed_concurrency_slots() {
    let definition = valid(&routine(
        "trigger:\n  schedule: '0 * * * *'\n  capacity: true\nconcurrency: { max_runs: 3 }\n",
    ));
    assert!(definition.trigger.capacity);
    assert!(!valid(&routine("")).trigger.capacity);
    assert_eq!(
        message(
            &routine("trigger:\n  manual: false\n  capacity: true\n"),
            "trigger"
        ),
        "must enable at least one of manual, schedule, event or cli"
    );
    let existing = |task: &str| {
        routine("trigger:\n  capacity: true\n  event:\n    - { source: app, type: pr.merged }\n")
            .replace(
                "repos: [app]",
                &format!("repos: [app]\n  task: existing{task}"),
            )
    };
    assert_eq!(
        message(&existing(""), "trigger.capacity"),
        "needs target.existing_task: the runs it starts have no event task"
    );
    assert!(valid(&existing("\n  existing_task: t1")).trigger.capacity);
}

#[test]
fn campaigns_reject_the_capacity_trigger() {
    let entry = load_campaign(&campaign(
        "selector: { run: [scripts/queue.sh] }\ntrigger: { capacity: true }\n",
    ));
    assert_eq!(
        issues(&entry),
        vec![("trigger.capacity", IssueKind::Invalid)]
    );
}

#[test]
fn app_event_triggers_declare_a_type_and_conditions() {
    let definition = valid(&routine(
        "trigger:\n  manual: false\n  event:\n    - { source: app, type: agent.done, where: { workspace: Acme, agent: claude } }\n    - { source: app, type: pr.merged }\n",
    ));
    let events = &definition.trigger.events;
    assert_eq!(
        (
            events[0].kind,
            events[0].workspace_id.as_deref(),
            events[0].agent.as_deref()
        ),
        (AppEventKind::AgentDone, Some("w1"), Some("claude"))
    );
    assert_eq!(
        (
            events[1].kind,
            events[1].workspace_id.as_deref(),
            events[1].agent.as_deref()
        ),
        (AppEventKind::PrMerged, None, None)
    );
    assert_eq!(
        serde_json::to_value(&events[0]).unwrap(),
        json!({ "type": "agent.done", "workspaceId": "w1", "agent": "claude" })
    );
    assert!(valid(&routine("")).trigger.events.is_empty());
    let event = |entry: &str| routine(&format!("trigger:\n  event: [{entry}]\n"));
    assert_issue(
        &event("{ source: jira, type: task.created }"),
        "trigger.event[0].source",
        IssueKind::Invalid,
    );
    assert_eq!(
        message(
            &event("{ source: jira, type: task.created }"),
            "trigger.event[0].source"
        ),
        "must be one of app, linear, github, circleci, slack"
    );
    assert_issue(
        &event("{ source: app, type: task.renamed }"),
        "trigger.event[0].type",
        IssueKind::Invalid,
    );
    assert_issue(
        &event("{ source: app }"),
        "trigger.event[0].type",
        IssueKind::Missing,
    );
    assert_issue(
        &event("{ source: app, type: task.created, where: { agent: claude } }"),
        "trigger.event[0].where.agent",
        IssueKind::UnknownField,
    );
    assert_issue(
        &event("{ source: app, type: agent.waiting, where: { agent: gemini } }"),
        "trigger.event[0].where.agent",
        IssueKind::UnknownAgent,
    );
    assert_issue(
        &event("{ source: app, type: task.deleted, where: { workspace: Personal } }"),
        "trigger.event[0].where.workspace",
        IssueKind::UnknownWorkspace,
    );
    assert_issue(
        &routine("trigger:\n  manual: false\n  event: []\n"),
        "trigger",
        IssueKind::Invalid,
    );
}

#[test]
fn app_events_supply_the_task_of_an_existing_target() {
    let existing =
        |trigger: &str| routine(trigger).replace("repos: [app]", "repos: [app]\n  task: existing");
    let definition = valid(&existing(
        "trigger: { manual: false, event: [{ source: app, type: agent.done }] }\n",
    ));
    assert_eq!(definition.target.existing_task, None);
    assert_eq!(definition.concurrency.key, None);
    assert_eq!(
        message(&existing(""), "target.existing_task"),
        "is required when task is existing, unless an event trigger supplies the task"
    );
}

#[test]
fn concurrency_keys_only_use_what_is_known_before_the_run_starts() {
    let keyed = |key: &str| routine(&format!("concurrency: {{ key: \"{key}\" }}\n"));
    let problem = |name: &str| {
        format!("uses {{{name}}}, unknown before the run starts; use {{automation}}, {{vars.<name>}} or, with target.task: existing, {{task.id}}")
    };
    for name in ["item.data.repo", "run.id", "task.id"] {
        assert_eq!(
            message(&keyed(&format!("{{{name}}}")), "concurrency.key"),
            problem(name)
        );
    }
    let existing = keyed("lane:{task.id}").replace(
        "repos: [app]",
        "repos: [app]\n  task: existing\n  existing_task: t1",
    );
    assert_eq!(
        valid(&existing).concurrency.key.as_deref(),
        Some("lane:{task.id}")
    );
}

#[test]
fn concurrency_keys_are_templates() {
    let definition = valid(&routine(
        "variables: { lane: { type: string, default: a } }\nconcurrency: { key: \"{automation}:{vars.lane}\", max_runs: 2 }\n",
    ));
    assert_eq!(
        definition.concurrency.key.as_deref(),
        Some("{automation}:{vars.lane}")
    );
    assert_eq!(definition.concurrency.max_runs, 2);
    assert_issue(
        &routine("concurrency: { key: \"{nope}\" }\n"),
        "concurrency.key",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("concurrency: { max_runs: 0 }\n"),
        "concurrency.max_runs",
        IssueKind::Invalid,
    );
}

#[test]
fn targets_resolve_workspaces_and_repos_by_name_or_id() {
    let definition = valid(&format!(
        "schema: 1\nname: demo\n{AGENT}target:\n  workspace: w1\n  repos: [r2, app]\n  base: {{ api: origin/dev }}\n  branch: \"bot/{{run.id}}\"\nsteps:\n  - id: check\n    command: [/bin/echo]\n    repo: api\n"
    ));
    let repos: Vec<_> = definition
        .target
        .repos
        .iter()
        .map(|repo| (repo.name.as_str(), repo.base.as_deref()))
        .collect();
    assert_eq!(repos, [("api", Some("origin/dev")), ("app", None)]);
    assert_eq!(definition.target.branch.as_deref(), Some("bot/{run.id}"));
    assert_eq!(kind(only_step(&definition))["command"]["repo"], "r2");

    let definition =
        valid(&routine("").replace("repos: [app]", "repos: [app]\n  base: origin/main"));
    assert_eq!(
        definition.target.repos[0].base.as_deref(),
        Some("origin/main")
    );
}

#[test]
fn targets_report_unknown_workspaces_and_repos() {
    assert_issue(
        &routine("").replace("workspace: Acme", "workspace: Personal"),
        "target.workspace",
        IssueKind::UnknownWorkspace,
    );
    assert_issue(
        &routine("").replace("[app]", "[app, web]"),
        "target.repos[1]",
        IssueKind::UnknownRepo,
    );
    assert_issue(
        &routine("").replace("[app]", "[app, r1]"),
        "target.repos[1]",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("").replace("[app]", "[]"),
        "target.repos",
        IssueKind::Invalid,
    );
    let bad_bases = routine("").replace("[app]", "[app]\n  base: { web: main, app: 1 }");
    assert_issue(&bad_bases, "target.base.web", IssueKind::UnknownRepo);
    assert_issue(&bad_bases, "target.base.app", IssueKind::Invalid);
    assert_issue(
        &routine("").replace("[app]", "[app]\n  branch: \"{task.nope}\""),
        "target.branch",
        IssueKind::Invalid,
    );
}

#[test]
fn an_invalid_workspace_skips_checks_that_depend_on_its_repos() {
    let entry = load(&format!(
        "schema: 1\nname: demo\n{AGENT}target:\n  workspace: Personal\n  repos: [web]\n  base: {{ web: main }}\nsteps:\n  - id: check\n    command: [/bin/echo]\n"
    ));
    assert_eq!(
        issues(&entry),
        [("target.workspace", IssueKind::UnknownWorkspace)]
    );
    let entry = load(&format!(
        "schema: 1\nname: demo\n{AGENT}target:\n  workspace: Personal\n  repos: [web]\n  base: main\n"
    ));
    assert_eq!(
        issues(&entry),
        [("target.workspace", IssueKind::UnknownWorkspace)]
    );
}

#[test]
fn task_modes_other_than_per_run_have_their_own_rules() {
    let definition = valid(&routine("").replace(
        "repos: [app]",
        "repos: [app]\n  task: existing\n  existing_task: t1",
    ));
    assert_eq!(definition.target.task, TaskMode::Existing);
    assert_eq!(definition.target.existing_task.as_deref(), Some("t1"));
    assert_eq!(definition.target.branch, None);
    assert_eq!(definition.concurrency.key, None);
    let with_task =
        |task: &str| routine("").replace("repos: [app]", &format!("repos: [app]\n  task: {task}"));
    assert_issue(
        &with_task("existing"),
        "target.existing_task",
        IssueKind::Missing,
    );
    assert_issue(&with_task("per-item"), "target.task", IssueKind::Invalid);
    assert_issue(&with_task("forever"), "target.task", IssueKind::Invalid);
}

#[test]
fn agents_must_be_in_the_catalog() {
    assert_issue(
        &routine("").replace("id: claude", "id: gemini"),
        "agent.id",
        IssueKind::UnknownAgent,
    );
    let entry = load(&routine(
        "steps:\n  - id: work\n    agent: { id: gemini }\n",
    ));
    assert_eq!(
        issues(&entry),
        [("steps[0].agent.id", IssueKind::UnknownAgent)]
    );
}

#[test]
fn agents_that_are_not_installed_only_warn() {
    let entry = load(&routine("").replace("id: claude", "id: codex"));
    assert!(entry.definition.is_some());
    assert_eq!(entry.warnings.len(), 1);
    assert_eq!(entry.warnings[0].field, "agent.id");
    assert_eq!(entry.warnings[0].kind, IssueKind::AgentNotInstalled);
}

#[test]
fn an_invalid_top_level_agent_is_reported_once() {
    let entry = load(&format!(
        "schema: 1\nname: demo\n{TARGET}agent: {{ id: gemini }}\nsteps:\n  - id: work\n    agent: {{ skill: s }}\n"
    ));
    assert_eq!(issues(&entry), [("agent.id", IssueKind::UnknownAgent)]);
}

#[test]
fn agent_steps_need_an_agent_id() {
    let without_agent = format!("schema: 1\nname: demo\n{TARGET}");
    assert_issue(&without_agent, "agent.id", IssueKind::Missing);
    assert_issue(
        &format!("{without_agent}steps:\n  - id: work\n    agent: {{ skill: s }}\n"),
        "steps[0].agent.id",
        IssueKind::Missing,
    );
}

#[test]
fn agents_need_the_capabilities_a_step_uses() {
    let entry =
        load(&routine("").replace("{ id: claude }", "{ id: basic, model: big, effort: high }"));
    let messages: Vec<_> = entry
        .errors
        .iter()
        .map(|issue| {
            assert_eq!(
                (issue.field.as_str(), issue.kind),
                ("agent", IssueKind::Capability)
            );
            issue.message.as_str()
        })
        .collect();
    assert_eq!(
        messages,
        [
            "basic lacks the headless capability this step needs",
            "basic lacks the models capability this step needs",
            "basic lacks the effort capability this step needs",
            "basic lacks the permission_modes capability this step needs",
        ]
    );
}

#[test]
fn step_agents_override_the_top_level_agent() {
    let definition = valid(&routine(
        "steps:
  - id: work
    agent:
      model: opus
      permission:
        mode: unattended
        allow: [\"Bash(make:*)\"]
        deny: [WebFetch]
        pending_timeout: 5m
        pending_default: allow
      on_reject: block
  - id: review
    agent: { id: codex, permission: strict, effort: high }
",
    ));
    let work = &kind(&definition.steps[0])["agent"];
    assert_eq!(
        work["agent"],
        json!({
            "id": "claude",
            "model": "opus",
            "effort": null,
            "permission": {
                "mode": "auto",
                "allow": ["Bash(make:*)"],
                "deny": ["WebFetch"],
                "pendingTimeoutSecs": 300,
                "pendingDefault": "allow",
                "unenforcedRules": "refuse"
            }
        })
    );
    assert_eq!(work["onReject"], "block");
    let review = &kind(&definition.steps[1])["agent"]["agent"];
    assert_eq!(
        (
            &review["id"],
            &review["effort"],
            &review["permission"]["mode"]
        ),
        (&json!("codex"), &json!("high"), &json!("strict"))
    );
}

#[test]
fn permissions_are_unattended_only() {
    let with_agent = |agent: &str| routine("").replace("{ id: claude }", agent);
    assert_issue(
        &with_agent("{ id: claude, permission: interactive }"),
        "agent.permission",
        IssueKind::Unsupported,
    );
    assert_issue(
        &with_agent("{ id: claude, permission: { mode: classifier } }"),
        "agent.permission.mode",
        IssueKind::Invalid,
    );
    assert_issue(
        &with_agent("{ id: claude, permission: { pending_default: maybe } }"),
        "agent.permission.pending_default",
        IssueKind::Invalid,
    );
}

#[test]
fn unattended_steps_default_to_auto_and_agents_without_a_classifier_run_strict() {
    let mode = |agent: &str| {
        let definition = valid(&routine("").replace("{ id: claude }", agent));
        kind(only_step(&definition))["agent"]["agent"]["permission"]["mode"].clone()
    };
    assert_eq!(mode("{ id: claude }"), "auto");
    assert_eq!(
        mode("{ id: claude, permission: { mode: strict } }"),
        "strict"
    );
    assert_eq!(mode("{ id: sandboxed, permission: auto }"), "strict");
}

#[test]
fn opencode_steps_run_strict_with_tool_rules_read_only_and_a_result() {
    let opencode = |agent: &str| routine(&format!("steps:\n  - id: review\n    agent: {agent}\n"));
    let definition = valid(&opencode(
        "{ id: opencode, fresh_session: true, readonly: true, permission: { mode: auto, allow: ['bash(git diff*)'], deny: [webfetch] } }",
    ));
    let permission = &kind(only_step(&definition))["agent"]["agent"]["permission"];
    assert_eq!(permission["mode"], "strict");
    assert_eq!(permission["allow"], json!(["bash(git diff*)"]));
    valid(
        &opencode("{ id: opencode }")
            .replace("steps:", "authorization: { allow: [commit, push] }\nsteps:"),
    );
    valid(&opencode(
        "{ id: opencode, fresh_session: true, result: verdict }",
    ));
}

#[test]
fn readonly_agent_steps_need_a_fresh_session() {
    assert_issue(
        &routine("steps:\n  - id: review\n    agent: { readonly: true }\n"),
        "steps[0].agent.readonly",
        IssueKind::Invalid,
    );
}

#[test]
fn custom_results_are_json_schemas_inside_the_folder() {
    let frontmatter =
        routine("steps:\n  - id: review\n    agent: { result: schemas/review.json }\n");
    let entry = load_with(&frontmatter, BODY, |folder| {
        fs::create_dir_all(folder.join("schemas")).unwrap();
        fs::write(folder.join("schemas/review.json"), "{}").unwrap();
    });
    assert_eq!(
        kind(only_step(&entry.definition.unwrap()))["agent"]["result"],
        json!({ "custom": "schemas/review.json" })
    );
    assert_issue(&frontmatter, "steps[0].agent.result", IssueKind::Invalid);
    assert_issue(
        &routine("steps:\n  - id: review\n    agent: { result: review.yaml }\n"),
        "steps[0].agent.result",
        IssueKind::Invalid,
    );
    assert!(message(
        &routine("steps:\n  - id: review\n    agent: { result: schemas/../x.json }\n"),
        "steps[0].agent.result"
    )
    .contains("leaves the automation folder"));
}

#[test]
fn files_linked_from_outside_the_folder_are_rejected() {
    let frontmatter = routine("steps:\n  - id: review\n    agent: { result: schemas/link.json }\n");
    let entry = load_with(&frontmatter, BODY, |folder| {
        let outside = folder.parent().unwrap().join("outside.json");
        fs::write(&outside, "{}").unwrap();
        fs::create_dir_all(folder.join("schemas")).unwrap();
        std::os::unix::fs::symlink(&outside, folder.join("schemas/link.json")).unwrap();
    });
    assert_eq!(
        issues(&entry),
        [("steps[0].agent.result", IssueKind::Invalid)]
    );
    assert!(entry.errors[0]
        .message
        .contains("leaves the automation folder"));
}

#[test]
fn command_steps_run_scripts_paths_or_programs_on_path() {
    let frontmatter = routine(
        "steps:
  - id: verify
    command: [scripts/verify.sh, \"{item.id}\"]
    env: { TARGET: \"{task.branch}\" }
    bind: git_fingerprint
    after: [[/usr/bin/true], [make, clean]]
    timeout: 10m
  - id: lint
    command: [/usr/bin/env, linter]
    capacity: release
    label: linting
",
    );
    let entry = load_with(&frontmatter, BODY, |folder| {
        fs::create_dir_all(folder.join("scripts")).unwrap();
        fs::write(folder.join("scripts/verify.sh"), "").unwrap();
    });
    let definition = entry.definition.unwrap();
    assert_eq!(
        kind(&definition.steps[0]),
        json!({ "command": {
            "command": ["scripts/verify.sh", "{item.id}"],
            "repo": "r1",
            "env": { "TARGET": "{task.branch}" },
            "bind": "git_fingerprint",
            "after": [["/usr/bin/true"], ["make", "clean"]]
        } })
    );
    assert_eq!(definition.steps[0].timeout_secs, Some(600));
    assert_eq!(definition.steps[1].timeout_secs, Some(1_800));
    assert_eq!(definition.steps[1].capacity, Capacity::Release);
    assert_eq!(definition.steps[1].label, "linting");
    assert_issue(&frontmatter, "steps[0].command[0]", IssueKind::Invalid);
}

#[test]
fn command_steps_report_bad_programs_and_repos() {
    assert_issue(
        &routine("steps:\n  - id: run\n    command: [bin/tool]\n"),
        "steps[0].command[0]",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("steps:\n  - id: run\n    command: []\n"),
        "steps[0].command",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("steps:\n  - id: run\n    command: [/bin/echo]\n    repo: web\n"),
        "steps[0].repo",
        IssueKind::UnknownRepo,
    );
    assert_issue(
        &routine("steps:\n  - id: run\n    command: [make, \"{oops}\"]\n"),
        "steps[0].command[1]",
        IssueKind::Invalid,
    );
    let two_repos =
        routine("steps:\n  - id: run\n    command: [/bin/echo]\n").replace("[app]", "[app, api]");
    assert_issue(&two_repos, "steps[0].repo", IssueKind::Missing);
}

#[test]
fn wait_steps_wait_for_one_time_or_signal() {
    let definition = valid(&routine(
        "steps:
  - id: pause
    wait: { time: 2h }
  - id: until
    wait: { time: \"2026-11-01T09:00:00-03:00\" }
  - id: release
    wait: { signal: go }
",
    ));
    let waits: Vec<_> = definition
        .steps
        .iter()
        .map(|step| (kind(step), step.timeout_secs, step.capacity))
        .collect();
    assert_eq!(
        waits,
        [
            (
                json!({ "wait": { "duration_secs": 7_200 } }),
                None,
                Capacity::Release
            ),
            (
                json!({ "wait": { "until": "2026-11-01T09:00:00-03:00" } }),
                None,
                Capacity::Release
            ),
            (
                json!({ "wait": { "signal": "go" } }),
                None,
                Capacity::Release
            ),
        ]
    );
    assert_issue(
        &routine("steps:\n  - id: pause\n    wait: { time: 2h, signal: go }\n"),
        "steps[0].wait",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("steps:\n  - id: pause\n    wait: { time: soon }\n"),
        "steps[0].wait.time",
        IssueKind::Invalid,
    );
}

#[test]
fn pr_checks_accepts_all_checks_but_ignored_ones_expected_ones_and_a_bot_lgtm_rule() {
    let definition = valid(&routine(
        "steps:
  - id: ci
    wait:
      event:
        watcher: pr_checks
        required: all
        ignore: [\"bors*\", approval-gate]
        expect: [coverage, \"deploy-*\"]
        bot_lgtm: { login: \"review-bot[bot]\", pattern: \"LGTM ✅\", app_id: 1234567 }
",
    ));
    assert_eq!(
        kind(&definition.steps[0]),
        json!({ "wait": { "event": { "watcher": "pr_checks", "params": {
            "ignore": ["bors*", "approval-gate"],
            "expect": ["coverage", "deploy-*"],
            "bot_lgtm": { "login": "review-bot[bot]", "pattern": "LGTM ✅", "app_id": 1_234_567 },
            "repo": "r1",
        } } } })
    );
    let event = |params: &str| {
        routine(&format!(
            "steps:\n  - id: ci\n    wait: {{ event: {{ watcher: pr_checks, {params} }} }}\n"
        ))
    };
    for (params, field, kind) in [
        ("required: some", "required", IssueKind::Invalid),
        ("ignore: [bors]", "ignore", IssueKind::Invalid),
        (
            "required: [tests], ignore: [bors]",
            "ignore",
            IssueKind::Invalid,
        ),
        (
            "required: all, ignore: [\"*\"]",
            "ignore[0]",
            IssueKind::Invalid,
        ),
        ("expect: [coverage]", "expect", IssueKind::Invalid),
        (
            "required: [tests], expect: [coverage]",
            "expect",
            IssueKind::Invalid,
        ),
        (
            "required: all, ignore: [coverage], expect: [coverage]",
            "expect",
            IssueKind::Invalid,
        ),
        (
            "required: all, ignore: [\"cov*\"], expect: [coverage]",
            "expect",
            IssueKind::Invalid,
        ),
        (
            "required: all, ignore: [bors-merge], expect: [\"bors*\"]",
            "expect",
            IssueKind::Invalid,
        ),
        (
            "required: all, expect: [\"a*b\"]",
            "expect[0]",
            IssueKind::Invalid,
        ),
        (
            "required: all, expect: coverage",
            "expect",
            IssueKind::Invalid,
        ),
        (
            "bot_lgtm: { pattern: LGTM }",
            "bot_lgtm.login",
            IssueKind::Missing,
        ),
        (
            "bot_lgtm: { login: bot, pattern: \" \" }",
            "bot_lgtm.pattern",
            IssueKind::Invalid,
        ),
        (
            "bot_lgtm: { login: bot, pattern: LGTM, app_id: 0 }",
            "bot_lgtm.app_id",
            IssueKind::Invalid,
        ),
        (
            "bot_lgtm: { login: bot, pattern: LGTM, app: 1 }",
            "bot_lgtm.app",
            IssueKind::UnknownField,
        ),
        ("bot_lgtm: [bot]", "bot_lgtm", IssueKind::Invalid),
    ] {
        assert_issue(
            &event(params),
            &format!("steps[0].wait.event.{field}"),
            kind,
        );
    }
}

#[test]
fn event_waits_name_a_watcher_and_normalize_its_params() {
    let definition = valid(&routine(
        "authorization: { allow: [pr_comment] }
steps:
  - id: ci
    wait:
      event:
        watcher: pr_checks
        required: [tests, \"lint*\"]
        bot_lgtm: review-bot[bot]
        unresolved_threads: 0
        request_review_comment: review please
        interval: 2m
  - id: human
    wait: { event: { watcher: pr_integrated, repo: app } }
",
    ));
    let waits: Vec<_> = definition.steps.iter().map(kind).collect();
    assert_eq!(
        waits,
        [
            json!({ "wait": { "event": { "watcher": "pr_checks", "params": {
                "required": ["tests", "lint*"],
                "bot_lgtm": "review-bot[bot]",
                "unresolved_threads": 0,
                "request_review_comment": "review please",
                "interval_secs": 120,
                "repo": "r1",
            } } } }),
            json!({ "wait": { "event": { "watcher": "pr_integrated", "params": { "repo": "r1" } } } }),
        ]
    );
    let event = |params: &str| {
        routine(&format!(
            "steps:\n  - id: ci\n    wait: {{ event: {{ {params} }} }}\n"
        ))
    };
    for (params, field, kind) in [
        (
            "watcher: merged",
            "steps[0].wait.event.watcher",
            IssueKind::Invalid,
        ),
        (
            "required: [tests]",
            "steps[0].wait.event.watcher",
            IssueKind::Missing,
        ),
        (
            "watcher: pr_checks, required: [\"*\"]",
            "steps[0].wait.event.required[0]",
            IssueKind::Invalid,
        ),
        (
            "watcher: pr_checks, required: [\"a*b\"]",
            "steps[0].wait.event.required[0]",
            IssueKind::Invalid,
        ),
        (
            "watcher: pr_checks, request_review_comment: \" \"",
            "steps[0].wait.event.request_review_comment",
            IssueKind::Invalid,
        ),
        (
            "watcher: pr_checks, unresolved_threads: -1",
            "steps[0].wait.event.unresolved_threads",
            IssueKind::Invalid,
        ),
        (
            "watcher: pr_checks, interval: 30s",
            "steps[0].wait.event.interval",
            IssueKind::Invalid,
        ),
        (
            "watcher: pr_checks, interval: soon",
            "steps[0].wait.event.interval",
            IssueKind::Invalid,
        ),
        (
            "watcher: pr_integrated, bot_lgtm: x",
            "steps[0].wait.event.bot_lgtm",
            IssueKind::UnknownField,
        ),
        (
            "watcher: pr_integrated, repo: web",
            "steps[0].wait.event.repo",
            IssueKind::UnknownRepo,
        ),
        (
            "watcher: pr_checks, request_review_comment: go",
            "steps[0].wait.event.request_review_comment",
            IssueKind::Invalid,
        ),
    ] {
        assert_issue(&event(params), field, kind);
    }
    let denied = routine(
        "authorization: { allow: [pr_comment], deny: [pr_comment] }\nsteps:\n  - id: ci\n    wait: { event: { watcher: pr_checks, request_review_comment: go } }\n",
    );
    assert_eq!(
        message(&denied, "steps[0].wait.event.request_review_comment"),
        "needs pr_comment in authorization.allow and not in deny"
    );
    assert_issue(
        &routine("steps:\n  - id: ci\n    wait: { time: 2h, event: { watcher: pr_integrated } }\n"),
        "steps[0].wait",
        IssueKind::Invalid,
    );
}

#[test]
fn command_watchers_run_a_script_of_the_automation_every_one_to_five_minutes() {
    let frontmatter = routine(
        "steps:
  - id: deployed
    wait:
      event:
        watcher: command
        command: [scripts/deployed.sh, \"{item.id}\"]
        env: { STAGE: \"{task.branch}\" }
        interval: 5m
        run_in_test: true
  - id: ready
    wait: { event: { watcher: command, command: [check-ready] } }
",
    );
    let entry = load_with(&frontmatter, BODY, |folder| {
        fs::create_dir_all(folder.join("scripts")).unwrap();
        fs::write(folder.join("scripts/deployed.sh"), "").unwrap();
    });
    let waits: Vec<_> = entry.definition.unwrap().steps.iter().map(kind).collect();
    assert_eq!(
        waits,
        [
            json!({ "wait": { "event": { "watcher": "command", "params": {
                "command": ["scripts/deployed.sh", "{item.id}"],
                "env": { "STAGE": "{task.branch}" },
                "run_in_test": true,
                "interval_secs": 300,
                "repo": "r1",
            } } } }),
            json!({ "wait": { "event": { "watcher": "command", "params": {
                "command": ["check-ready"],
                "repo": "r1",
            } } } }),
        ]
    );
    assert_issue(
        &frontmatter,
        "steps[0].wait.event.command[0]",
        IssueKind::Invalid,
    );
    let event = |params: &str| {
        routine(&format!(
            "steps:\n  - id: ci\n    wait: {{ event: {{ watcher: command, {params} }} }}\n"
        ))
    };
    for (params, field, kind) in [
        ("interval: 1m", "command", IssueKind::Missing),
        ("command: []", "command", IssueKind::Invalid),
        ("command: [bin/check]", "command[0]", IssueKind::Invalid),
        (
            "command: [check, \"{oops}\"]",
            "command[1]",
            IssueKind::Invalid,
        ),
        (
            "command: [check], env: { A: \"{oops}\" }",
            "env.A",
            IssueKind::Invalid,
        ),
        (
            "command: [check], run_in_test: yes",
            "run_in_test",
            IssueKind::Invalid,
        ),
        (
            "command: [check], interval: 6m",
            "interval",
            IssueKind::Invalid,
        ),
        (
            "command: [check], interval: 30s",
            "interval",
            IssueKind::Invalid,
        ),
        (
            "command: [check], required: [tests]",
            "required",
            IssueKind::UnknownField,
        ),
    ] {
        assert_issue(
            &event(params),
            &format!("steps[0].wait.event.{field}"),
            kind,
        );
    }
    assert_issue(
        &routine(
            "steps:\n  - id: ci\n    wait: { event: { watcher: pr_checks, command: [check] } }\n",
        ),
        "steps[0].wait.event.command",
        IssueKind::UnknownField,
    );
}

#[test]
fn approval_steps_need_a_default_when_they_time_out() {
    let definition = valid(&routine(
        "steps:
  - id: confirm
    timeout: 1d
    approval:
      title: \"Ship {item.title}?\"
      detail: Check the diff.
      params: { batch: 5 }
      default: reject
      on_reject: { goto: confirm, max: 2 }
",
    ));
    let step = only_step(&definition);
    assert_eq!(
        kind(step),
        json!({ "approval": {
            "title": "Ship {item.title}?",
            "detail": "Check the diff.",
            "params": { "batch": 5 },
            "default": "reject",
            "onReject": { "goto": { "step": "confirm", "max": { "count": 2 } } }
        } })
    );
    assert_eq!(step.capacity, Capacity::Release);
    assert_issue(
        &routine("steps:\n  - id: confirm\n    timeout: 1d\n    approval: { title: Ship? }\n"),
        "steps[0].approval.default",
        IssueKind::Missing,
    );
    assert_issue(
        &routine("steps:\n  - id: confirm\n    approval: { detail: x }\n"),
        "steps[0].approval.title",
        IssueKind::Missing,
    );
}

#[test]
fn steps_have_exactly_one_supported_kind() {
    assert_issue(
        &routine("steps:\n  - id: nothing\n"),
        "steps[0]",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("steps:\n  - id: both\n    agent: {}\n    command: [/bin/echo]\n"),
        "steps[0]",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("steps:\n  - id: run\n    command: [/bin/echo]\n    uses: [heavy_checks]\n"),
        "steps[0].uses[0]",
        IssueKind::Invalid,
    );
    let leased = valid(&routine(
        "pools: { heavy_checks: 1 }\nsteps:\n  - id: run\n    command: [/bin/echo]\n    uses: [heavy_checks]\n",
    ));
    assert_eq!(leased.steps[0].uses, ["heavy_checks"]);
    valid(&routine(
        "steps:\n  - id: run\n    command: [/bin/echo]\n    uses: []\n",
    ));
    assert_issue(&routine("steps: []\n"), "steps", IssueKind::Invalid);
    assert_issue(&routine("steps: run\n"), "steps", IssueKind::Invalid);
    assert_issue(
        &routine("steps:\n  - id: Run\n    command: [/bin/echo]\n"),
        "steps[0].id",
        IssueKind::Invalid,
    );
}

#[test]
fn transitions_name_existing_steps_and_bound_their_cycles() {
    let definition = valid(&routine(
        "steps:
  - id: implement
    agent: { skill: fix }
    on_fail: defer
  - id: verify
    command: [/bin/echo]
    on_fail: { goto: repair, max: repair_rounds }
    next: finish
  - id: repair
    agent: { skill: repair }
    on_fail: continue
    next: verify
  - id: finish
    command: [make, clean]
",
    ));
    assert_eq!(definition.steps[0].on_fail, Transition::Defer);
    assert_eq!(
        definition.steps[1].on_fail,
        Transition::Goto {
            step: "repair".into(),
            max: Some(GotoLimit::Budget("repair_rounds".into()))
        }
    );
    assert_eq!(definition.steps[2].next.as_deref(), Some("verify"));

    for (steps, field) in [
        (
            "  - id: a\n    command: [/bin/echo]\n    next: z\n",
            "steps[0].next",
        ),
        (
            "  - id: a\n    command: [/bin/echo]\n    on_fail: { goto: z }\n",
            "steps[0].on_fail.goto",
        ),
        (
            "  - id: a\n    approval: { title: t, on_reject: { goto: z } }\n",
            "steps[0].approval.on_reject.goto",
        ),
        (
            "  - id: a\n    command: [/bin/echo]\n    on_fail: { goto: a, max: forever }\n",
            "steps[0].on_fail.max",
        ),
        (
            "  - id: a\n    command: [/bin/echo]\n    on_fail: retry\n",
            "steps[0].on_fail",
        ),
        (
            "  - id: a\n    command: [/bin/echo]\n  - id: a\n    command: [make]\n",
            "steps[1].id",
        ),
    ] {
        assert_issue(
            &routine(&format!("steps:\n{steps}")),
            field,
            IssueKind::Invalid,
        );
    }
    assert_eq!(
        message(
            &routine(
                "steps:\n  - id: a\n    command: [/bin/echo]\n  - id: b\n    command: [make]\n    on_fail: { goto: a }\n  - id: c\n    agent: { skill: s }\n    next: b\n"
            ),
            "steps"
        ),
        "b → c → b form a cycle without a max; bound one of its gotos"
    );
}

#[test]
fn agent_and_command_steps_may_complete_the_item_on_noop() {
    let definition = valid(&routine(
        "steps:
  - id: pick
    command: [/bin/echo]
    on_noop: complete
  - id: triage
    agent: { result: verdict }
    on_noop: continue
  - id: report
    agent: {}
",
    ));
    let on_noop: Vec<_> = definition.steps.iter().map(|step| step.on_noop).collect();
    assert_eq!(
        on_noop,
        [OnNoop::Complete, OnNoop::Continue, OnNoop::Continue]
    );

    assert_issue(
        &routine(
            "steps:
  - id: a
    command: [/bin/echo]
    on_noop: stop
",
        ),
        "steps[0].on_noop",
        IssueKind::Invalid,
    );
    assert_eq!(
        message(
            &routine(
                "steps:
  - id: a
    wait: { signal: go }
    on_noop: complete
"
            ),
            "steps[0].on_noop"
        ),
        "only agent, command and select steps can end noop"
    );
}

#[test]
fn trackers_describe_the_linear_issue_per_item() {
    let definition = valid(&routine(
        "tracker:
  linear:
    team: ENG
    project: P-ENG-1
    labels: [Lint, \"lint:{item.data.cop}\"]
    milestone: \"{item.data.milestone_name}\"
    title: \"Lint: {item.title}\"
    states: { started: In Progress, done: Done }
",
    ));
    let linear = definition.tracker.unwrap().linear;
    assert_eq!(linear.team, "ENG");
    assert_eq!(linear.project.as_deref(), Some("P-ENG-1"));
    assert_eq!(linear.assignee, "me");
    assert_eq!(linear.marker, "wtm:{automation}:{item.id}");
    assert_eq!(linear.labels, ["Lint", "lint:{item.data.cop}"]);
    assert_eq!(
        linear.milestone.as_deref(),
        Some("{item.data.milestone_name}")
    );
    assert_eq!(linear.states.len(), 2);
    assert_issue(
        &routine("tracker:\n  linear: { project: P }\n"),
        "tracker.linear.team",
        IssueKind::Missing,
    );
    assert_issue(
        &routine("tracker:\n  linear: { team: ENG, states: { review: [x] } }\n"),
        "tracker.linear.states.review",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("tracker:\n  linear: { team: ENG, labels: [\"{{x}\"] }\n"),
        "tracker.linear.labels[0]",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("tracker:\n  linear: { team: ENG, milestone: \"{item.nope}\" }\n"),
        "tracker.linear.milestone",
        IssueKind::Invalid,
    );
}

#[test]
fn pools_set_built_in_limits_and_defer_global_pools() {
    let definition = valid(&routine("pools: { active: 5, open_prs: 2, x-note: 1 }\n"));
    assert_eq!(
        definition.pools,
        Pools {
            active: 5,
            open_prs: 2,
            leases: BTreeMap::new(),
            valued: BTreeMap::new(),
        }
    );
    let leased = valid(&routine("pools: { heavy_checks: 2 }\n"));
    assert_eq!(
        leased.pools.leases,
        BTreeMap::from([("heavy_checks".into(), 2)])
    );
    let valued = valid(&routine(
        "pools: { test_slot: { values: [13, \"14\"], hold: active }, other: { values: [a] } }\n",
    ));
    assert_eq!(
        valued.pools.leases,
        BTreeMap::from([("other".into(), 1), ("test_slot".into(), 2)])
    );
    assert_eq!(
        valued.pools.valued["test_slot"],
        ValuedPool {
            values: vec!["13".into(), "14".into()],
            hold: LeaseHold::Active,
        }
    );
    assert_eq!(valued.pools.valued["other"].hold, LeaseHold::Step);
    for (pools, field, kind) in [
        ("{ values: [13, 13] }", "values", IssueKind::Invalid),
        ("{ values: [] }", "values", IssueKind::Invalid),
        ("{ values: [1.5] }", "values[0]", IssueKind::Invalid),
        ("{ values: [1], hold: run }", "hold", IssueKind::Invalid),
        ("{ hold: item }", "values", IssueKind::Missing),
    ] {
        assert_issue(
            &routine(&format!("pools: {{ test_slot: {pools} }}\n")),
            &format!("pools.test_slot.{field}"),
            kind,
        );
    }
    assert_issue(
        &routine("pools: { heavy_checks: 0 }\n"),
        "pools.heavy_checks",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("pools: { active: 0 }\n"),
        "pools.active",
        IssueKind::Invalid,
    );
}

#[test]
fn budgets_are_durations_rounds_and_dollars() {
    let definition = valid(&routine(
        "budgets: { active_time: 45m, repair_rounds: 5, wait_per_head: 90s, run_deadline: 1d, cost_usd: 2.5 }\n",
    ));
    assert_eq!(
        definition.budgets,
        Budgets {
            active_time_secs: 2_700,
            repair_rounds: 5,
            wait_per_head_secs: 90,
            run_deadline_secs: 86_400,
            cost_usd: Some(2.5),
        }
    );
    assert_issue(
        &routine("budgets: { active_time: 1.5h }\n"),
        "budgets.active_time",
        IssueKind::Invalid,
    );
    for amount in ["0", "-1", "five"] {
        assert_issue(
            &routine(&format!("budgets: {{ cost_usd: {amount} }}\n")),
            "budgets.cost_usd",
            IssueKind::Invalid,
        );
    }
}

#[test]
fn authorization_lists_known_verbs_and_never_merge() {
    let definition = valid(&routine(
        "authorization: { allow: [commit, push], deny: [pr_ready], caps: { push: 3 } }\n",
    ));
    assert_eq!(
        definition.authorization,
        Authorization {
            allow: vec![Verb::Commit, Verb::Push],
            deny: vec![Verb::PrReady],
            caps: BTreeMap::from([(Verb::Push, 3)]),
        }
    );
    assert!(message(
        &routine("authorization: { allow: [merge] }\n"),
        "authorization.allow[0]"
    )
    .contains("never allowed"));
    assert_issue(
        &routine("authorization: { deny: [deploy] }\n"),
        "authorization.deny[0]",
        IssueKind::Invalid,
    );
    assert_issue(
        &routine("authorization: { caps: { push: -1 } }\n"),
        "authorization.caps.push",
        IssueKind::Invalid,
    );
}

#[test]
fn agents_without_tool_rules_reject_rules_and_granted_verbs() {
    let sandboxed = |extra: &str| routine(extra).replace("{ id: claude }", "{ id: sandboxed }");
    valid(&sandboxed("authorization: { deny: [push] }\n"));
    assert_eq!(
        message(
            &sandboxed("authorization: { allow: [commit] }\n"),
            "authorization.allow"
        ),
        "sandboxed lacks the tool_rules capability step main needs to enforce these verbs; set permission.unenforced_rules: ignore to run it with only the instructions to limit it"
    );
    assert_eq!(
        message(
            &routine(
                "authorization: { allow: [commit] }\nsteps:\n  - id: work\n    command: [/bin/echo]\n  - id: review\n    agent: { id: sandboxed }\n"
            ),
            "authorization.allow"
        ),
        "sandboxed lacks the tool_rules capability step review needs to enforce these verbs; set permission.unenforced_rules: ignore to run it with only the instructions to limit it"
    );
    assert_eq!(
        message(
            &sandboxed("").replace(
                "{ id: sandboxed }",
                "{ id: sandboxed, permission: { deny: [WebFetch] } }"
            ),
            "agent"
        ),
        "sandboxed lacks the tool_rules capability this step needs; set permission.unenforced_rules: ignore to run it with only the instructions to limit it"
    );
}

fn ignoring_unenforced_rules(extra: &str) -> String {
    routine(extra).replace(
        "{ id: claude }",
        "{ id: sandboxed, permission: { unenforced_rules: ignore } }",
    )
}

fn warnings(entry: &AutomationEntry) -> Vec<(&str, &str)> {
    entry
        .warnings
        .iter()
        .map(|issue| (issue.field.as_str(), issue.message.as_str()))
        .collect()
}

#[test]
fn agents_without_tool_rules_run_granted_verbs_when_the_owner_ignores_their_rules() {
    let entry = load(&ignoring_unenforced_rules(
        "authorization: { allow: [commit, push, pr_create, pr_ready], deny: [pr_ready] }\n",
    ));
    assert_eq!(entry.errors, Vec::new());
    assert_eq!(
        warnings(&entry),
        [(
            "authorization.allow",
            "sandboxed cannot apply tool rules: step main runs without the denials of merge, no_verify, force pushes, pr_update, pr_comment, pr_reply, pr_ready"
        )]
    );
    let definition = entry.definition.unwrap();
    let StepKind::Agent(step) = &only_step(&definition).kind else {
        panic!("expected an agent step");
    };
    assert_eq!(
        step.agent.permission.unenforced_rules,
        UnenforcedRules::Ignore
    );
}

#[test]
fn agents_without_tool_rules_run_their_own_rules_when_the_owner_ignores_them() {
    let entry = load(&ignoring_unenforced_rules("").replace(
        "unenforced_rules: ignore",
        "unenforced_rules: ignore, allow: [WebFetch], deny: [Edit]",
    ));
    assert_eq!(entry.errors, Vec::new());
    assert_eq!(
        warnings(&entry),
        [(
            "agent.permission",
            "sandboxed cannot apply tool rules: it runs without WebFetch, Edit"
        )]
    );
}

#[test]
fn agents_with_tool_rules_apply_them_even_when_the_owner_would_ignore_them() {
    let entry = load(&routine("authorization: { allow: [commit] }\n").replace(
        "{ id: claude }",
        "{ id: claude, permission: { unenforced_rules: ignore, deny: [Edit] } }",
    ));
    assert_eq!(entry.errors, Vec::new());
    assert_eq!(entry.warnings, Vec::new());
}

#[test]
fn ignoring_unenforced_rules_keeps_publish_effects_behind_their_verbs() {
    let frontmatter = ignoring_unenforced_rules(
        "steps:\n  - id: work\n    agent: {}\n  - id: ship\n    publish: [git.push]\n",
    );
    assert_eq!(
        message(&frontmatter, "steps[1].publish"),
        "git.push needs push in authorization.allow"
    );
    assert_issue(
        &ignoring_unenforced_rules("").replace("ignore", "maybe"),
        "agent.permission.unenforced_rules",
        IssueKind::Invalid,
    );
}

#[test]
fn readonly_and_result_steps_need_the_agent_to_support_them() {
    let step = |agent: &str| {
        routine(&format!(
            "steps:\n  - id: review\n    agent: {{ id: {agent}, fresh_session: true, readonly: true, result: verdict }}\n"
        ))
    };
    valid(&step("claude"));
    let entry = load(&step("plain"));
    let messages: Vec<_> = entry
        .errors
        .iter()
        .map(|issue| (issue.field.as_str(), issue.message.as_str()))
        .collect();
    assert_eq!(
        messages,
        [
            (
                "steps[0].agent",
                "plain lacks the read_only capability this step needs"
            ),
            (
                "steps[0].agent",
                "plain lacks the structured_output capability this step needs"
            ),
        ]
    );
}

#[test]
fn report_policies_choose_when_runs_reach_the_inbox() {
    let definition = valid(&routine(
        "report: { inbox: always, archive_noop: false, notify: false }\n",
    ));
    assert_eq!(
        definition.report,
        ReportPolicy {
            inbox: InboxPolicy::Always,
            archive_noop: false,
            notify: false,
        }
    );
    assert_issue(
        &routine("report: { inbox: sometimes }\n"),
        "report.inbox",
        IssueKind::Invalid,
    );
}

#[test]
fn completion_stops_after_an_instant_a_duration_or_a_run_count() {
    let definition = valid(&routine(
        "completion: { selector_empty: true, stop_after: 7d, max_runs: 10 }\n",
    ));
    assert_eq!(
        definition.completion,
        Completion {
            selector_empty: true,
            stop_after: Some(StopAfter::DurationSecs(604_800)),
            max_runs: Some(10),
        }
    );
    let definition = valid(&routine(
        "completion: { stop_after: \"2027-01-01T00:00:00Z\" }\n",
    ));
    assert_eq!(
        definition.completion.stop_after,
        Some(StopAfter::Instant("2027-01-01T00:00:00Z".into()))
    );
    assert_issue(
        &routine("completion: { max_runs: 0 }\n"),
        "completion.max_runs",
        IssueKind::Invalid,
    );
}

fn campaign(extra: &str) -> String {
    let target = TARGET.replace("repos: [app]", "repos: [app]\n  task: per-item");
    format!("schema: 1\nname: demo\n{target}{AGENT}{extra}")
}

fn load_campaign(frontmatter: &str) -> AutomationEntry {
    load_with(frontmatter, BODY, |folder| {
        fs::create_dir_all(folder.join("scripts")).unwrap();
        fs::write(folder.join("scripts/queue.sh"), "").unwrap();
    })
}

#[test]
fn campaigns_read_their_selector_and_work_in_per_item_tasks() {
    let entry = load_campaign(&campaign(
        "selector:\n  run: [scripts/queue.sh, \"{automation}\"]\n  timeout: 2m\n  max_new_items: 3\n  exclusive_on: [files]\n",
    ));
    assert_eq!(entry.errors, Vec::new());
    let definition = entry.definition.unwrap();

    let selector = definition.selector.unwrap();
    assert!(
        matches!(&selector.source, ItemSource::Script { run } if run == &["scripts/queue.sh", "{automation}"])
    );
    assert_eq!(selector.timeout_secs, 120);
    assert_eq!(selector.max_new_items, Some(3));
    assert_eq!(selector.exclusive_on, ["files"]);
    assert_eq!(definition.target.task, TaskMode::PerItem);
    assert_eq!(
        definition.target.branch.as_deref(),
        Some("wtm/{automation}/{item.branch}")
    );
    assert_eq!(
        definition.target.repos[0].local_path.as_deref(),
        Some("/repos/rails")
    );
    assert_eq!(definition.concurrency.key, None);

    let defaults = load_campaign(&campaign("selector: { run: [scripts/queue.sh] }\n"));
    let selector = defaults.definition.unwrap().selector.unwrap();
    assert_eq!((selector.timeout_secs, selector.max_new_items), (300, None));
}

#[test]
fn campaigns_check_their_selector_and_task_mode() {
    let issues_of = |frontmatter: &str| {
        let entry = load_campaign(frontmatter);
        assert!(entry.definition.is_none(), "{frontmatter}");
        entry
            .errors
            .iter()
            .map(|issue| (issue.field.clone(), issue.kind))
            .collect::<Vec<_>>()
    };
    assert!(
        issues_of(&campaign("selector: { run: [scripts/missing.sh] }\n"))
            .contains(&("selector.run[0]".into(), IssueKind::Invalid))
    );
    assert!(issues_of(&campaign(
        "selector: { run: [scripts/queue.sh], max_new_items: 0 }\n"
    ))
    .contains(&("selector.max_new_items".into(), IssueKind::Invalid)));
    assert!(issues_of(&campaign("selector: {}\n"))
        .contains(&("selector.run".into(), IssueKind::Missing)));
    assert!(
        issues_of(&routine("selector: { run: [scripts/queue.sh] }\n"))
            .contains(&("target.task".into(), IssueKind::Invalid))
    );
    let tracked = "selector: { run: [scripts/queue.sh] }\ntracker: { linear: { team: ENG } }\n";
    let on_issue_branch = load_campaign(&campaign(tracked)).definition.unwrap();
    assert_eq!(on_issue_branch.target.branch, None);
    let branched =
        campaign(tracked).replace("task: per-item", "task: per-item\n  branch: lint/{item.id}");
    let definition = load_campaign(&branched).definition.unwrap();
    assert_eq!(definition.target.branch.as_deref(), Some("lint/{item.id}"));
}

fn source_issues(frontmatter: &str) -> Vec<(String, IssueKind)> {
    let entry = load_campaign(frontmatter);
    assert!(entry.definition.is_none(), "{frontmatter}");
    entry
        .errors
        .iter()
        .map(|issue| (issue.field.clone(), issue.kind))
        .collect()
}

#[test]
fn campaigns_read_declarative_item_sources() {
    let source_of = |selector: &str| {
        let entry = load_campaign(&campaign(selector));
        assert_eq!(entry.errors, Vec::new(), "{selector}");
        entry.definition.unwrap().selector.unwrap().source
    };

    let github =
        source_of("selector:\n  github: { search: \"is:pr is:open review-requested:@me\" }\n");
    let ItemSource::Github(github) = github else {
        panic!("expected a GitHub source")
    };
    assert_eq!(github.search, "is:pr is:open review-requested:@me");
    assert_eq!((github.version, github.limit), (GithubVersion::Head, 50));
    let updated =
        source_of("selector:\n  github: { search: is:issue, version: updated, limit: 100 }\n");
    assert!(matches!(
        updated,
        ItemSource::Github(GithubSource {
            version: GithubVersion::Updated,
            limit: 100,
            ..
        })
    ));

    let linear = source_of(
        "selector:\n  linear: { filter: { assignee: { isMe: { eq: true } } }, limit: 250 }\n",
    );
    let ItemSource::Linear(linear) = linear else {
        panic!("expected a Linear source")
    };
    assert_eq!(linear.filter["assignee"], json!({ "isMe": { "eq": true } }));
    assert_eq!(linear.limit, 250);

    let file = source_of("selector:\n  file: { path: lint/queue.yaml }\n");
    let ItemSource::File(file) = file else {
        panic!("expected a file source")
    };
    assert_eq!(
        (file.repo.as_str(), file.path.as_str()),
        ("r1", "lint/queue.yaml")
    );
    assert_eq!(
        (
            file.list,
            file.id.as_str(),
            file.version,
            file.title.as_str()
        ),
        (None, "id", None, "title")
    );
    let named = source_of("selector:\n  file: { repo: app, path: q.json, list: items, id: key, version: rev, title: name }\n");
    assert!(matches!(
        named,
        ItemSource::File(FileSource {
            list: Some(_),
            version: Some(_),
            ..
        })
    ));
}

#[test]
fn campaigns_check_their_declarative_item_sources() {
    let has = |selector: &str, field: &str, kind: IssueKind| {
        let issues = source_issues(&campaign(selector));
        assert!(
            issues.contains(&(field.into(), kind)),
            "{selector}: {issues:?}"
        );
    };
    has(
        "selector:\n  run: [scripts/queue.sh]\n  github: { search: is:pr }\n",
        "selector.run",
        IssueKind::Invalid,
    );
    has(
        "selector:\n  github: { search: is:pr }\n  timeout: 1m\n",
        "selector.timeout",
        IssueKind::Invalid,
    );
    has(
        "selector:\n  github: { search: \" \" }\n",
        "selector.github.search",
        IssueKind::Invalid,
    );
    has(
        "selector:\n  github: {}\n",
        "selector.github.search",
        IssueKind::Missing,
    );
    has(
        "selector:\n  github: { search: is:pr, version: base }\n",
        "selector.github.version",
        IssueKind::Invalid,
    );
    has(
        "selector:\n  github: { search: is:pr, limit: 101 }\n",
        "selector.github.limit",
        IssueKind::Invalid,
    );
    has(
        "selector:\n  github: { search: is:pr, limit: 0 }\n",
        "selector.github.limit",
        IssueKind::Invalid,
    );
    has(
        "selector:\n  github: { search: is:pr, query: x }\n",
        "selector.github.query",
        IssueKind::UnknownField,
    );
    has(
        "selector:\n  linear: { filter: team }\n",
        "selector.linear.filter",
        IssueKind::Invalid,
    );
    has(
        "selector:\n  linear: { filter: {}, limit: 251 }\n",
        "selector.linear.limit",
        IssueKind::Invalid,
    );
    has(
        "selector:\n  file: { path: ../items.json }\n",
        "selector.file.path",
        IssueKind::Invalid,
    );
    has(
        "selector:\n  file: { path: /items.json }\n",
        "selector.file.path",
        IssueKind::Invalid,
    );
    has(
        "selector:\n  file: { path: items.txt }\n",
        "selector.file.path",
        IssueKind::Invalid,
    );
    has(
        "selector:\n  file: { path: items.json, repo: web }\n",
        "selector.file.repo",
        IssueKind::UnknownRepo,
    );
    has(
        "selector:\n  file: { path: items.json, repo: 1 }\n",
        "selector.file.repo",
        IssueKind::Invalid,
    );
    has(
        "selector:\n  file: { path: items.json, id: \"\" }\n",
        "selector.file.id",
        IssueKind::Invalid,
    );
    let two_repos = campaign("selector:\n  file: { path: items.json }\n")
        .replace("repos: [app]", "repos: [app, api]");
    assert!(source_issues(&two_repos).contains(&("selector.file.repo".into(), IssueKind::Missing)));
    let unknown_target = campaign("selector:\n  file: { path: items.json }\n")
        .replace("repos: [app]", "repos: [web]");
    assert!(!source_issues(&unknown_target)
        .iter()
        .any(|(field, _)| field.starts_with("selector")));
}

#[test]
fn field_readers_report_the_expected_shape() {
    let mut report = Report::new("file".into());
    assert!(Fields::of(&mut report, &json!([]), "target").is_none());
    assert!(string_list(&mut report, &json!("a"), "labels").is_none());
    assert!(string_list(&mut report, &json!(["a", 1, 2]), "labels").is_none());
    let fields: Vec<_> = report
        .errors
        .iter()
        .map(|issue| (issue.field.as_str(), issue.message.as_str()))
        .collect();
    assert_eq!(
        fields,
        [
            ("target", "must be a map"),
            ("labels", "must be a list"),
            ("labels[1]", "must be a string"),
            ("labels[2]", "must be a string"),
        ]
    );
}

#[test]
fn durations_are_whole_numbers_with_a_unit() {
    assert_eq!(duration_secs("90s"), Some(90));
    assert_eq!(duration_secs("7d"), Some(604_800));
    for invalid in [
        "",
        "5",
        "m",
        "1.5h",
        "-5m",
        "5w",
        "99999999999999999999d",
        "5é",
    ] {
        assert_eq!(duration_secs(invalid), None, "{invalid}");
    }
}

#[test]
fn templates_allow_known_variables_and_escaped_braces() {
    let mut report = Report::new("file".into());
    for text in ["{{literal}} {automation}", "{item.data.files}", "plain"] {
        assert_eq!(
            template(&mut report, &json!(text), "t").as_deref(),
            Some(text)
        );
    }
    for (text, problem) in [
        ("a } b", "unmatched }"),
        ("{run.id", "unclosed {"),
        ("{item.data.}", "unknown variable {item.data.}"),
    ] {
        assert!(template(&mut report, &json!(text), "t").is_none());
        assert!(report.errors.last().unwrap().message.contains(problem));
    }
}

#[test]
fn step_ids_are_short_snake_case() {
    assert!(is_step_id("awaiting_review2"));
    assert!(!is_step_id("2nd"));
    assert!(!is_step_id(""));
    assert!(!is_step_id(&"a".repeat(42)));
}

#[test]
fn the_directory_preference_defaults_to_the_home_folder() {
    let home = Some(PathBuf::from("/Users/me"));
    assert_eq!(
        automations_dir(
            &json!({ "automationsDir": "/skills/automations" }),
            home.clone()
        ),
        Ok(PathBuf::from("/skills/automations"))
    );
    assert_eq!(
        automations_dir(&json!({ "automationsDir": "skills" }), home),
        Ok(PathBuf::from("/Users/me/.worktreemanager/automations"))
    );
    assert!(automations_dir(&Value::Null, None).is_err());
    assert_eq!(
        stored_preferences(Path::new("/missing/store.json")),
        Value::Null
    );
}

mod commands {
    use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
    use tauri::App;

    use super::*;

    fn app(data_dir: &Path) -> App<MockRuntime> {
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = data_dir.to_string_lossy().into_owned();
        mock_builder()
            .manage(AgentCatalog::new(missing_agents))
            .build(context)
            .unwrap()
    }

    #[test]
    fn list_and_get_read_the_configured_directory_and_workspaces() {
        let data_dir = temp_dir();
        let automations = data_dir.join("automations");
        write_automation(&automations, "demo", &routine(""), BODY);
        fs::write(
            data_dir.join(PREFERENCES_FILE),
            json!({ "automationsDir": automations, "workspaces": workspaces() }).to_string(),
        )
        .unwrap();
        let app = app(&data_dir);

        let entries =
            tauri::async_runtime::block_on(automations_list(app.handle().clone())).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].definition.is_some());
        assert_eq!(entries[0].warnings[0].kind, IssueKind::AgentNotInstalled);

        let entry =
            tauri::async_runtime::block_on(automations_get(app.handle().clone(), "demo".into()))
                .unwrap();
        assert_eq!(entry.name, "demo");
        assert!(tauri::async_runtime::block_on(automations_get(
            app.handle().clone(),
            "absent".into()
        ))
        .is_err());
    }

    #[test]
    fn entries_serialize_for_the_frontend() {
        let json = serde_json::to_value(load(&routine(""))).unwrap();
        assert_eq!(json["definition"]["target"]["workspaceId"], "w1");
        assert_eq!(
            json["definition"]["steps"][0]["kind"]["agent"]["agent"]["id"],
            "claude"
        );
        let json = serde_json::to_value(load(&routine("color: blue\n"))).unwrap();
        assert_eq!(json["errors"][0]["kind"], "unknown_field");
        assert_eq!(json["definition"], Value::Null);
    }
}

const ALL_VERBS: &str = "authorization:
  allow: [push, force_push, pr_create, pr_update, pr_comment, pr_ready, linear_write, task_create, task_log, task_delete, chat_open]
tracker: { linear: { team: ENG } }
";

#[test]
fn publish_steps_list_effects_with_their_params() {
    let frontmatter = routine(&format!(
        "{ALL_VERBS}steps:
  - id: ship
    publish:
      - git.push
      - git.push: {{ force_with_lease: true }}
      - github.pr_create: {{ draft: false, lang: pt-BR, title: \"[{{tracker.issue}}] Lint\", body_template: templates/pr.md, assignee: octocat }}
      - github.pr_update: {{ draft: true }}
      - github.pr_comment: {{ body: review please }}
      - github.pr_ready
      - linear.upsert: {{ team: API, labels: [Lint], milestone: \"{{item.data.milestone}}\", title: \"Lint {{item.id}}\", marker: \"m:{{item.id}}\", project: P, assignee: me }}
      - linear.state: {{ state: review }}
      - wtm.task_create: null
      - wtm.task_log: {{ entry: \"Opened {{pr.url}}\" }}
      - wtm.task_delete_clean: {{}}
      - wtm.chat_open: {{ agent: codex, model: gpt-5, effort: high, name: \"Review {{item.id}}\", message: \"Look at {{item.data.url}}\", with_template: true }}
"
    ));
    let entry = load_with(&frontmatter, BODY, |folder| {
        fs::create_dir_all(folder.join("templates")).unwrap();
        fs::write(folder.join("templates/pr.md"), "## Context {{item.id}}").unwrap();
    });
    assert_eq!(entry.errors, Vec::new());
    let definition = entry.definition.unwrap();
    let step = only_step(&definition);
    assert_eq!(
        (step.timeout_secs, step.capacity),
        (Some(1_800), Capacity::Hold)
    );
    assert_eq!(
        kind(step),
        json!({ "publish": [
            { "effect": "git.push", "repo": "r1", "forceWithLease": false },
            { "effect": "git.push", "repo": "r1", "forceWithLease": true },
            { "effect": "github.pr_create", "repo": "r1", "title": "[{tracker.issue}] Lint",
              "bodyTemplate": "templates/pr.md", "lang": "pt-BR", "draft": false, "assignee": "octocat" },
            { "effect": "github.pr_update", "repo": "r1", "title": null, "bodyTemplate": null,
              "lang": null, "draft": true, "assignee": null },
            { "effect": "github.pr_comment", "repo": "r1", "body": "review please" },
            { "effect": "github.pr_ready", "repo": "r1" },
            { "effect": "linear.upsert", "team": "API", "project": "P", "assignee": "me",
              "labels": ["Lint"], "milestone": "{item.data.milestone}", "title": "Lint {item.id}",
              "marker": "m:{item.id}" },
            { "effect": "linear.state", "state": "review" },
            { "effect": "wtm.task_create" },
            { "effect": "wtm.task_log", "entry": "Opened {pr.url}" },
            { "effect": "wtm.task_delete_clean" },
            { "effect": "wtm.chat_open", "agent": "codex", "model": "gpt-5", "effort": "high",
              "name": "Review {item.id}", "message": "Look at {item.data.url}", "withTemplate": true },
        ] })
    );
    assert_issue(
        &frontmatter,
        "steps[0].publish[2].github.pr_create.body_template",
        IssueKind::Invalid,
    );
}

#[test]
fn publish_effects_need_their_verb_allowed_and_not_denied() {
    let entry = load(&routine(
        "authorization: { allow: [push, pr_ready], deny: [pr_ready] }
steps:
  - id: ship
    publish: [git.push, github.pr_ready, wtm.task_create]
",
    ));
    let messages: Vec<_> = entry
        .errors
        .iter()
        .map(|issue| (issue.field.as_str(), issue.message.as_str()))
        .collect();
    assert_eq!(
        messages,
        [
            (
                "steps[0].publish",
                "github.pr_ready needs pr_ready, which authorization.deny lists"
            ),
            (
                "steps[0].publish",
                "wtm.task_create needs task_create in authorization.allow"
            ),
        ]
    );
}

#[test]
fn forced_pushes_need_force_push_allowed_and_not_denied() {
    let forced = |authorization: &str| {
        routine(&format!(
            "authorization: {authorization}
steps:
  - id: ship
    publish: {{ git.push: {{ force_with_lease: true }} }}
"
        ))
    };
    assert_eq!(
        message(&forced("{ allow: [push] }"), "steps[0].publish"),
        "git.push needs force_push in authorization.allow"
    );
    assert_eq!(
        message(
            &forced("{ allow: [push, force_push], deny: [force_push] }"),
            "steps[0].publish"
        ),
        "git.push needs force_push, which authorization.deny lists"
    );
    valid(&forced("{ allow: [push, force_push] }"));
    assert_issue(
        &routine(
            "authorization: { allow: [push] }
steps:
  - id: ship
    publish: { git.push: { force_with_lease: yes please } }
",
        ),
        "steps[0].publish.git.push.force_with_lease",
        IssueKind::Invalid,
    );
}

#[test]
fn a_waiting_pr_routes_its_failures_through_on_fail() {
    let definition = valid(&routine(
        "steps:
  - id: repair
    wait: { signal: rebased }
  - id: human
    on_fail: { goto: repair, max: repair_rounds }
    wait: { event: { watcher: pr_integrated } }
",
    ));
    assert_eq!(
        definition.steps[1].on_fail,
        Transition::Goto {
            step: "repair".into(),
            max: Some(GotoLimit::Budget("repair_rounds".into())),
        }
    );
    assert_issue(
        &routine(
            "steps:
  - id: human
    on_fail: { goto: rebase, max: 2 }
    wait: { event: { watcher: pr_integrated } }
",
        ),
        "steps[0].on_fail.goto",
        IssueKind::Invalid,
    );
}

#[test]
fn linear_effects_need_a_tracker() {
    let frontmatter = routine(
        "authorization: { allow: [linear_write] }
steps:
  - id: ship
    publish: { linear.state: { state: done } }
",
    );
    assert_eq!(
        message(&frontmatter, "steps[0].publish"),
        "linear.state needs tracker.linear"
    );
    let invalid_tracker = routine(
        "authorization: { allow: [linear_write] }
tracker: { linear: {} }
steps:
  - id: ship
    publish: { linear.state: { state: done } }
",
    );
    assert_eq!(
        issues(&load(&invalid_tracker)),
        [("tracker.linear.team", IssueKind::Missing)]
    );
}

#[test]
fn publish_steps_report_malformed_effects() {
    let step = |publish: &str| {
        routine(&format!(
            "{ALL_VERBS}steps:\n  - id: ship\n    publish: {publish}\n"
        ))
    };
    assert_issue(&step("[]"), "steps[0].publish", IssueKind::Invalid);
    assert_issue(
        &step("[git.merge]"),
        "steps[0].publish[0]",
        IssueKind::Invalid,
    );
    assert_issue(&step("[42]"), "steps[0].publish[0]", IssueKind::Invalid);
    assert_issue(
        &step("{ git.push: {}, github.pr_ready: {} }"),
        "steps[0].publish",
        IssueKind::Invalid,
    );
    assert_issue(
        &step("{ git.push: { force: true } }"),
        "steps[0].publish.git.push.force",
        IssueKind::UnknownField,
    );
    assert_issue(
        &step("{ git.push: { repo: web } }"),
        "steps[0].publish.git.push.repo",
        IssueKind::UnknownRepo,
    );
    assert_issue(
        &step("{ github.pr_comment: {} }"),
        "steps[0].publish.github.pr_comment.body",
        IssueKind::Missing,
    );
    assert_issue(
        &step("{ github.pr_comment: { body: \"{pr.title}\" } }"),
        "steps[0].publish.github.pr_comment.body",
        IssueKind::Invalid,
    );
    assert_issue(
        &step("{ github.pr_create: { lang: \"../es\" } }"),
        "steps[0].publish.github.pr_create.lang",
        IssueKind::Invalid,
    );
    assert_issue(
        &step("{ github.pr_create: { body_template: ../pr.md } }"),
        "steps[0].publish.github.pr_create.body_template",
        IssueKind::Invalid,
    );
    assert_issue(
        &step("{ github.pr_update: { assignee: me } }"),
        "steps[0].publish.github.pr_update.assignee",
        IssueKind::UnknownField,
    );
    assert_issue(
        &step("{ linear.upsert: { labels: Lint } }"),
        "steps[0].publish.linear.upsert.labels",
        IssueKind::Invalid,
    );
    assert_issue(
        &step("{ linear.upsert: { labels: [\"{item.nope}\"] } }"),
        "steps[0].publish.linear.upsert.labels[0]",
        IssueKind::Invalid,
    );
    assert_issue(
        &step("{ linear.upsert: { milestone: \"{item.nope}\" } }"),
        "steps[0].publish.linear.upsert.milestone",
        IssueKind::Invalid,
    );
    assert_issue(
        &step("{ linear.state: {} }"),
        "steps[0].publish.linear.state.state",
        IssueKind::Missing,
    );
    assert_issue(
        &step("{ wtm.task_log: {} }"),
        "steps[0].publish.wtm.task_log.entry",
        IssueKind::Missing,
    );
    let two_repos = format!(
        "schema: 1\nname: demo\ntarget: {{ workspace: Acme, repos: [app, api] }}\n{AGENT}{ALL_VERBS}steps:\n  - id: ship\n    publish: git.push\n"
    );
    assert_issue(&two_repos, "steps[0].publish.repo", IssueKind::Missing);
}

#[test]
fn chat_open_omits_the_template_option_by_default() {
    let entry = load(&routine(&format!(
        "{ALL_VERBS}steps:\n  - id: hand\n    publish: {{ wtm.chat_open: {{ agent: claude, message: hi }} }}\n"
    )));
    assert!(entry.errors.is_empty(), "{:?}", entry.errors);
    let definition = entry.definition.unwrap();
    assert!(kind(only_step(&definition))["publish"][0]
        .get("withTemplate")
        .is_none());
}

#[test]
fn chat_open_accepts_explicitly_disabling_the_template() {
    let entry = load(&routine(&format!(
        "{ALL_VERBS}steps:\n  - id: hand\n    publish: {{ wtm.chat_open: {{ agent: claude, message: hi, with_template: false }} }}\n"
    )));
    assert!(entry.errors.is_empty(), "{:?}", entry.errors);
    let definition = entry.definition.unwrap();
    assert_eq!(
        kind(only_step(&definition))["publish"][0]["withTemplate"],
        false
    );
}

#[test]
fn chat_open_effects_need_a_message_and_an_agent_able_to_run_it() {
    let publish = |effect: &str| {
        load(&routine(&format!(
            "{ALL_VERBS}steps:\n  - id: hand\n    publish: {{ wtm.chat_open: {effect} }}\n"
        )))
    };
    let field = "steps[0].publish.wtm.chat_open";
    assert_eq!(
        issues(&publish("{ agent: claude }")),
        [(format!("{field}.message").as_str(), IssueKind::Missing)]
    );
    assert_eq!(
        issues(&publish("{ agent: gemini, message: hi }")),
        [(format!("{field}.agent").as_str(), IssueKind::UnknownAgent)]
    );
    assert_eq!(
        issues(&publish("{ agent: claude, message: \"{item.nope}\" }")),
        [(format!("{field}.message").as_str(), IssueKind::Invalid)]
    );
    assert_eq!(
        issues(&publish("{ agent: basic, model: default, message: hi }")),
        [(format!("{field}.agent").as_str(), IssueKind::Capability)]
    );
    assert_eq!(
        issues(&publish(
            "{ agent: claude, message: hi, with_template: 'true' }"
        )),
        [(
            format!("{field}.with_template").as_str(),
            IssueKind::Invalid
        )]
    );
    let limited = publish("{ agent: basic, model: big, effort: high, message: hi }");
    let messages: Vec<_> = limited
        .errors
        .iter()
        .map(|issue| issue.message.as_str())
        .collect();
    assert_eq!(
        messages,
        [
            "basic lacks the headless capability this effect needs",
            "basic lacks the models capability this effect needs",
            "basic lacks the effort capability this effect needs",
        ]
    );
    let unauthorized = load(&routine(
        "steps:\n  - id: hand\n    publish: { wtm.chat_open: { agent: claude, message: hi } }\n",
    ));
    assert_eq!(
        unauthorized.errors[0].message,
        "wtm.chat_open needs chat_open in authorization.allow"
    );
}

#[test]
fn pr_body_templates_must_be_text_templates() {
    let frontmatter = routine(&format!(
        "{ALL_VERBS}steps:\n  - id: ship\n    publish: {{ github.pr_create: {{ body_template: pr.md }} }}\n"
    ));
    let field = "steps[0].publish.github.pr_create.body_template";
    let binary = load_with(&frontmatter, BODY, |folder| {
        fs::write(folder.join("pr.md"), [0xff, 0xfe]).unwrap();
    });
    assert_eq!(issues(&binary), [(field, IssueKind::Invalid)]);
    let unbalanced = load_with(&frontmatter, BODY, |folder| {
        fs::write(folder.join("pr.md"), "{ not a variable").unwrap();
    });
    assert_eq!(issues(&unbalanced), [(field, IssueKind::Invalid)]);
}

#[test]
fn linear_event_triggers_declare_a_type_and_conditions() {
    let definition = valid(&routine(
        "trigger:\n  manual: false\n  event:\n    - { source: linear, type: issue.label_added, where: { team: ENG, label: \" Bug \", assignee: me } }\n    - { source: linear, type: issue.created }\n    - { source: app, type: task.created }\n",
    ));
    let linear = &definition.trigger.linear_events;
    assert_eq!(
        serde_json::to_value(linear).unwrap(),
        json!([
            { "type": "issue.label_added", "team": "ENG", "label": "Bug", "assignee": "me", "state": null },
            { "type": "issue.created", "team": null, "label": null, "assignee": null, "state": null }
        ])
    );
    assert_eq!(definition.trigger.events.len(), 1);
    assert_eq!(LinearEventKind::StateChanged.action(), "state_changed");
    let entered = valid(&routine(
        "trigger:\n  manual: false\n  event: [{ source: linear, type: issue.state_changed, where: { state: In Review } }]\n",
    ));
    assert!(entered.trigger.events.is_empty());
    assert_eq!(
        entered.trigger.linear_events[0].state.as_deref(),
        Some("In Review")
    );
    let event = |entry: &str| routine(&format!("trigger:\n  event: [{entry}]\n"));
    for (entry, field, kind) in [
        (
            "{ source: linear, type: task.created }",
            "trigger.event[0].type",
            IssueKind::Invalid,
        ),
        (
            "{ source: linear }",
            "trigger.event[0].type",
            IssueKind::Missing,
        ),
        (
            "{ source: linear, type: issue.created, where: { workspace: Acme } }",
            "trigger.event[0].where.workspace",
            IssueKind::UnknownField,
        ),
        (
            "{ source: linear, type: issue.created, where: { team: \" \" } }",
            "trigger.event[0].where.team",
            IssueKind::Invalid,
        ),
        (
            "{ source: linear, type: issue.created, where: { label: [Bug] } }",
            "trigger.event[0].where.label",
            IssueKind::Invalid,
        ),
        (
            "{ source: linear, type: issue.created, where: [] }",
            "trigger.event[0].where",
            IssueKind::Invalid,
        ),
        (
            "{ source: linear, type: issue.created, extra: 1 }",
            "trigger.event[0].extra",
            IssueKind::UnknownField,
        ),
        ("linear", "trigger.event[0]", IssueKind::Invalid),
        (
            "{ source: linear, type: issue.created, where: { state: Done } }",
            "trigger.event[0].where.state",
            IssueKind::UnknownField,
        ),
        (
            "{ source: linear, type: issue.state_changed, where: { state: \"\" } }",
            "trigger.event[0].where.state",
            IssueKind::Invalid,
        ),
    ] {
        assert_issue(&event(entry), field, kind);
    }
}

#[test]
fn linear_events_supply_no_task_to_an_existing_target() {
    let existing =
        |trigger: &str| routine(trigger).replace("repos: [app]", "repos: [app]\n  task: existing");
    for events in [
        "[{ source: linear, type: issue.created }]",
        "[{ source: app, type: agent.done }, { source: linear, type: issue.created }]",
    ] {
        assert_issue(
            &existing(&format!("trigger: {{ manual: false, event: {events} }}\n")),
            "target.existing_task",
            IssueKind::Missing,
        );
    }
}

#[test]
fn github_event_triggers_declare_a_type_and_conditions() {
    let definition = valid(&routine(
        "trigger:\n  manual: false\n  event:\n    - { source: github, type: pr.ci_failed, where: { repo: app, author: Ada, branch: \"fix/*\", label: \" bug \" } }\n    - { source: github, type: pr.mentioned }\n    - { source: github, type: pr.opened, where: { author: ANY } }\n    - { source: github, type: pr.review_received }\n    - { source: github, type: pr.review_requested }\n    - { source: github, type: pr.review_requested, where: { reviewer: acme/core, author: me } }\n    - { source: github, type: pr.assigned, where: { assignee: any } }\n    - { source: github, type: pr.labeled, where: { label: ship } }\n",
    ));
    assert!(definition.trigger.events.is_empty());
    assert_eq!(
        serde_json::to_value(&definition.trigger.github_events).unwrap(),
        json!([
            { "type": "pr.ci_failed", "repo": "r1", "author": "Ada", "branch": "fix/*", "label": "bug", "reviewer": null, "assignee": null },
            { "type": "pr.mentioned", "repo": null, "author": null, "branch": null, "label": null, "reviewer": null, "assignee": null },
            { "type": "pr.opened", "repo": null, "author": null, "branch": null, "label": null, "reviewer": null, "assignee": null },
            { "type": "pr.review_received", "repo": null, "author": "me", "branch": null, "label": null, "reviewer": null, "assignee": null },
            { "type": "pr.review_requested", "repo": null, "author": null, "branch": null, "label": null, "reviewer": "me", "assignee": null },
            { "type": "pr.review_requested", "repo": null, "author": "me", "branch": null, "label": null, "reviewer": "acme/core", "assignee": null },
            { "type": "pr.assigned", "repo": null, "author": null, "branch": null, "label": null, "reviewer": null, "assignee": null },
            { "type": "pr.labeled", "repo": null, "author": "me", "branch": null, "label": "ship", "reviewer": null, "assignee": null }
        ])
    );
    assert_eq!(GithubEventKind::ReviewReceived.action(), "review_received");
    assert_eq!(
        GithubEventKind::ReviewRequested.action(),
        "review_requested"
    );
    let event = |entry: &str| routine(&format!("trigger:\n  event: [{entry}]\n"));
    for (entry, field, kind) in [
        (
            "{ source: github, type: issue.created }",
            "trigger.event[0].type",
            IssueKind::Invalid,
        ),
        (
            "{ source: github }",
            "trigger.event[0].type",
            IssueKind::Missing,
        ),
        (
            "{ source: github, type: pr.opened, where: { workspace: Acme } }",
            "trigger.event[0].where.workspace",
            IssueKind::UnknownField,
        ),
        (
            "{ source: github, type: pr.opened, where: { author: \" \" } }",
            "trigger.event[0].where.author",
            IssueKind::Invalid,
        ),
        (
            "{ source: github, type: pr.opened, where: { reviewer: me } }",
            "trigger.event[0].where.reviewer",
            IssueKind::UnknownField,
        ),
        (
            "{ source: github, type: pr.review_requested, where: { assignee: me } }",
            "trigger.event[0].where.assignee",
            IssueKind::UnknownField,
        ),
        (
            "{ source: github, type: pr.assigned, where: { assignee: \" \" } }",
            "trigger.event[0].where.assignee",
            IssueKind::Invalid,
        ),
        (
            "{ source: github, type: pr.opened, where: { repo: api } }",
            "trigger.event[0].where.repo",
            IssueKind::UnknownRepo,
        ),
        (
            "{ source: github, type: pr.opened, where: [] }",
            "trigger.event[0].where",
            IssueKind::Invalid,
        ),
        (
            "{ source: github, type: pr.opened, extra: 1 }",
            "trigger.event[0].extra",
            IssueKind::UnknownField,
        ),
    ] {
        assert_issue(&event(entry), field, kind);
    }
    let existing =
        routine("trigger: { manual: false, event: [{ source: github, type: pr.opened }] }\n")
            .replace("repos: [app]", "repos: [app]\n  task: existing");
    assert_issue(&existing, "target.existing_task", IssueKind::Missing);
}

#[test]
fn circleci_event_triggers_declare_a_type_and_conditions() {
    let definition = valid(&routine(
        "trigger:\n  manual: false\n  event:\n    - { source: circleci, type: workflow.failed, where: { project: gh/acme/api, branch: \" main \", author: me } }\n    - { source: circleci, type: job.finished }\n    - { source: app, type: task.created }\n",
    ));
    assert_eq!(
        serde_json::to_value(&definition.trigger.circleci_events).unwrap(),
        json!([
            { "type": "workflow.failed", "project": "gh/acme/api", "branch": "main", "author": "me" },
            { "type": "job.finished", "project": null, "branch": null, "author": null }
        ])
    );
    assert_eq!(definition.trigger.events.len(), 1);
    let kinds = [
        CircleciEventKind::WorkflowFailed,
        CircleciEventKind::WorkflowFinished,
        CircleciEventKind::JobFailed,
        CircleciEventKind::JobFinished,
    ];
    let names: Vec<_> = kinds.iter().map(|kind| kind.name()).collect();
    assert_eq!(
        names,
        [
            "workflow.failed",
            "workflow.finished",
            "job.failed",
            "job.finished"
        ]
    );
    let jobs: Vec<_> = kinds.iter().map(|kind| kind.is_job()).collect();
    assert_eq!(jobs, [false, false, true, true]);
    let failures: Vec<_> = kinds.iter().map(|kind| kind.only_failures()).collect();
    assert_eq!(failures, [true, false, true, false]);
    let only = valid(&routine(
        "trigger: { manual: false, event: [{ source: circleci, type: job.failed }] }\n",
    ));
    assert_eq!(only.trigger.circleci_events.len(), 1);

    let event = |entry: &str| routine(&format!("trigger:\n  event: [{entry}]\n"));
    for (entry, field, kind) in [
        (
            "{ source: circleci, type: issue.created }",
            "trigger.event[0].type",
            IssueKind::Invalid,
        ),
        (
            "{ source: circleci }",
            "trigger.event[0].type",
            IssueKind::Missing,
        ),
        (
            "{ source: circleci, type: job.failed, where: { label: x } }",
            "trigger.event[0].where.label",
            IssueKind::UnknownField,
        ),
        (
            "{ source: circleci, type: job.failed, where: { branch: \" \" } }",
            "trigger.event[0].where.branch",
            IssueKind::Invalid,
        ),
        (
            "{ source: circleci, type: job.failed, where: { author: [a] } }",
            "trigger.event[0].where.author",
            IssueKind::Invalid,
        ),
        (
            "{ source: circleci, type: job.failed, where: { project: acme/api } }",
            "trigger.event[0].where.project",
            IssueKind::Invalid,
        ),
        (
            "{ source: circleci, type: job.failed, where: { project: \"gh/acme/a?b\" } }",
            "trigger.event[0].where.project",
            IssueKind::Invalid,
        ),
        (
            "{ source: circleci, type: job.failed, where: [] }",
            "trigger.event[0].where",
            IssueKind::Invalid,
        ),
    ] {
        assert_issue(&event(entry), field, kind);
    }
}

fn markdown_examples(document: &str) -> Vec<&str> {
    document
        .split("```markdown\n")
        .skip(1)
        .map(|block| block.split("\n```").next().unwrap())
        .collect()
}

fn write_example(dir: &Path, example: &str) -> PathBuf {
    let name = example
        .lines()
        .find_map(|line| line.strip_prefix("name: "))
        .unwrap();
    let folder = dir.join(name);
    fs::create_dir_all(folder.join("scripts")).unwrap();
    fs::write(folder.join(DEFINITION_FILE), example).unwrap();
    for script in example
        .split(|c: char| !(c.is_ascii_alphanumeric() || "/-_.".contains(c)))
        .filter(|word| word.starts_with("scripts/"))
    {
        fs::write(folder.join(script), "#!/bin/sh\n").unwrap();
    }
    folder
}

#[test]
fn authoring_skill_examples_are_valid() {
    let examples = markdown_examples(include_str!(
        "../../../../../vault-kit/skills/wtm-automation/reference.md"
    ));
    assert_eq!(examples.len(), 2);
    let dir = temp_dir();
    let shapes: Vec<bool> = examples
        .iter()
        .map(|example| {
            let entry = load_automation(&write_example(&dir, example), &env());
            assert_eq!(entry.errors, Vec::new(), "{example}");
            entry.definition.unwrap().selector.is_some()
        })
        .collect();
    assert_eq!(shapes, [false, true]);
}

#[test]
fn authoring_skill_templates_are_valid() {
    let templates = markdown_examples(include_str!(
        "../../../../../vault-kit/skills/wtm-automation/templates.md"
    ));
    assert_eq!(templates.len(), 3);
    let dir = temp_dir();
    let campaigns: Vec<bool> = templates
        .iter()
        .map(|template| {
            let entry = load_automation(&write_example(&dir, template), &env());
            assert_eq!(entry.errors, Vec::new(), "{template}");
            assert_eq!(entry.warnings, Vec::new(), "{template}");
            entry.definition.unwrap().selector.is_some()
        })
        .collect();
    assert_eq!(campaigns, [false, true, false]);
}

mod taskless;
