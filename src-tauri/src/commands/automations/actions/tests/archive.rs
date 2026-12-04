use super::*;
use crate::commands::automations::actions::archive::{
    self, automation_archive, automation_references, automation_unarchive, Reference,
};
use crate::commands::automations::definition::{automations_get, automations_list};

impl Harness {
    fn archive(&self, by: Actor, force: bool) -> Result<AutomationState, String> {
        tauri::async_runtime::block_on(automation_archive(
            self.app.handle().clone(),
            "demo".into(),
            by,
            force,
        ))
    }

    fn unarchive(&self, name: &str, by: Actor) -> Result<AutomationState, String> {
        tauri::async_runtime::block_on(automation_unarchive(
            self.app.handle().clone(),
            name.into(),
            by,
        ))
    }

    fn references(&self, name: &str) -> Result<Vec<Reference>, String> {
        tauri::async_runtime::block_on(automation_references(
            self.app.handle().clone(),
            name.into(),
        ))
    }

    fn folder(&self, name: &str) -> PathBuf {
        self.scratch.0.join("definitions").join(name)
    }

    fn write(&self, name: &str, file: &str, text: &str) {
        let path = self.folder(name).join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

#[test]
fn an_archived_automation_keeps_its_files_and_history_but_takes_no_runs() {
    let harness = Harness::enabled(&hourly("  manual: true\n  cli: true\n"));
    harness.executed();

    let archived = harness.archive(Actor::Cli, false).unwrap();

    assert!(!archived.enabled);
    assert_eq!(archived.next_run_at, None);
    assert_eq!(archived.pause_reason, Some(PauseReason::Manual));
    let toggle = archived.last_toggle.clone().unwrap();
    assert_eq!(
        (toggle.enabled, toggle.by, toggle.reason.as_deref()),
        (false, Actor::Cli, Some("Archived"))
    );
    assert_eq!(archived.archived.as_ref().map(|by| by.by), Some(Actor::Cli));
    assert!(harness.folder("demo").join("AUTOMATION.md").is_file());
    assert_eq!(harness.archive(Actor::User, false), Ok(archived.clone()));

    let refused = Err("demo is archived; unarchive it first".to_string());
    assert_eq!(harness.run("demo", false, None).map(drop), refused);
    assert_eq!(harness.run("demo", true, None).map(drop), refused);
    assert_eq!(harness.resume("demo", Actor::User, None).map(drop), refused);
    assert_eq!(harness.fire("k1", None).map(drop), refused);
    assert!(harness.executed().is_empty());
    assert!(harness.scratch.store().run_ids("demo").unwrap().is_empty());
    assert_eq!(harness.state(), archived);
}

#[test]
fn the_owner_lists_an_archived_automation_with_who_archived_it() {
    let harness = Harness::new(&hourly(""));
    harness.scratch.define("other", &hourly(""));
    harness.archive(Actor::User, false).unwrap();

    let entries =
        tauri::async_runtime::block_on(automations_list(harness.app.handle().clone())).unwrap();
    let archived: Vec<_> = entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry.archived.as_ref().map(|a| a.by)))
        .collect();
    assert_eq!(archived, vec![("demo", Some(Actor::User)), ("other", None)]);
    let entry = tauri::async_runtime::block_on(automations_get(
        harness.app.handle().clone(),
        "demo".into(),
    ))
    .unwrap();
    assert!(entry.archived.is_some());
}

#[test]
fn unarchiving_restores_the_automation_paused_until_resumed() {
    let harness = Harness::enabled(&hourly(""));
    harness.archive(Actor::User, false).unwrap();

    let restored = harness.unarchive("demo", Actor::Cli).unwrap();

    assert_eq!(restored.archived, None);
    assert!(!restored.enabled);
    assert_eq!(harness.unarchive("demo", Actor::User), Ok(restored));
    let resumed = harness.resume("demo", Actor::User, None).unwrap();
    assert!(resumed.enabled);
    assert!(resumed.next_run_at.is_some());
}

#[test]
fn only_the_owner_archives_or_unarchives_an_automation_that_exists() {
    let harness = Harness::new(&hourly(""));
    let refused = Err("Only the engine pauses an automation automatically".to_string());
    assert_eq!(harness.archive(Actor::Auto, false), refused);
    assert_eq!(harness.unarchive("demo", Actor::Auto), refused);
    let missing = "No automation named ghost".to_string();
    assert_eq!(
        harness.unarchive("ghost", Actor::User),
        Err(missing.clone())
    );
    assert_eq!(harness.references("ghost"), Err(missing));
}

#[test]
fn an_automation_with_an_active_run_is_not_archived() {
    let harness = Harness::new(&format!("{TARGET}trigger: {{ manual: true }}\n"));
    harness.run("demo", false, None).unwrap();

    assert_eq!(
        harness.archive(Actor::User, true),
        Err("demo has 1 active run; let them end or cancel them before archiving".into())
    );
    assert_eq!(harness.state().archived, None);
}

#[test]
fn an_automation_with_items_waiting_or_taken_over_is_not_archived() {
    let harness = Harness::new(CAMPAIGN);
    let writer = harness.scratch.store().writer("demo").unwrap();
    let trigger = RunTrigger {
        source: RunSource::Manual,
        trigger_key: "manual:1".into(),
        scheduled_for: None,
        definition_hash: None,
        test: false,
        task_id: None,
    };
    let (Claim::Created(run_id) | Claim::Existing(run_id)) = writer.claim(trigger).unwrap();
    for (item, status) in [
        ("a", ItemStatus::Waiting),
        ("b", ItemStatus::Paused),
        ("c", ItemStatus::Blocked),
    ] {
        writer
            .append(
                &run_id,
                &RunEvent::ItemCreated {
                    item: item.into(),
                    version: "1".into(),
                    title: None,
                    data: Default::default(),
                },
            )
            .unwrap();
        writer
            .append(
                &run_id,
                &RunEvent::ItemStatus {
                    item: item.into(),
                    status,
                    phase: None,
                    stage: None,
                    cause: None,
                    counter: None,
                },
            )
            .unwrap();
    }
    writer
        .append(
            &run_id,
            &RunEvent::Completed {
                outcome: RunOutcome::Dispatched,
            },
        )
        .unwrap();
    drop(writer);

    assert_eq!(
        harness.archive(Actor::User, true),
        Err(
            "demo has 2 items in progress or waiting; let them end or cancel them before archiving"
                .into()
        )
    );
}

#[test]
fn other_automations_that_name_it_are_reported_before_archiving() {
    let harness = Harness::new(&hourly(""));
    harness.scratch.define("caller", &hourly(""));
    harness.write(
        "caller",
        "scripts/next.sh",
        "wtm automation fire demo --key x\n",
    );
    harness.write("caller", "notes/a/b/c/d/deep.md", "demo\n");
    harness.scratch.define("lookalike", &hourly(""));
    harness.write(
        "lookalike",
        "scripts/run.sh",
        "wtm automation runs demo-two\n",
    );
    harness.write("lookalike", ".git/HEAD", "demo\n");
    harness.scratch.define("archived", &hourly(""));
    harness.write("archived", "scripts/run.sh", "wtm automation items demo\n");
    let archived_state = AutomationState {
        archived: Some(crate::commands::automations::store::Archived::now(
            Actor::User,
        )),
        ..AutomationState::default()
    };
    let store = harness.scratch.store();
    store
        .writer("archived")
        .unwrap()
        .save_state(&archived_state)
        .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        harness.folder("caller").join("scripts/next.sh"),
        harness.folder("lookalike").join("scripts/linked.sh"),
    )
    .unwrap();

    let references = harness.references("demo").unwrap();

    assert_eq!(
        references,
        vec![Reference {
            automation: "caller".into(),
            files: vec!["scripts/next.sh".into()],
        }]
    );
    assert_eq!(
        harness.archive(Actor::User, false),
        Err(
            "demo is mentioned by caller (scripts/next.sh); pass --force to archive it anyway"
                .into()
        )
    );
    assert_eq!(harness.state().archived, None);
    assert!(harness
        .archive(Actor::User, true)
        .unwrap()
        .archived
        .is_some());
}

#[test]
fn app_events_skip_an_archived_automation() {
    let harness = Harness::enabled(&on_events(
        "    - { source: app, type: agent.done, where: { workspace: Acme, agent: claude } }\n",
        "",
    ));
    harness.archive(Actor::User, false).unwrap();

    assert!(harness.fired(agent_done("t1", "claude", 5)).is_empty());
    assert!(harness.scratch.store().run_ids("demo").unwrap().is_empty());
}

#[test]
fn a_resume_or_run_that_raced_an_archive_is_refused_under_the_lock() {
    let harness = Harness::new(&hourly("  manual: true\n"));
    let definition = valid_definition(harness.app.handle(), "demo").unwrap();
    let store = harness.scratch.store();
    archive::archive(&store, "demo", Actor::User, &[], false).unwrap();

    let refused = Err("demo is archived; unarchive it first".to_string());
    assert_eq!(
        resume(&store, &definition, Actor::Cli, None, now()).map(drop),
        refused
    );
    let executor = harness.executor.as_ref();
    for test in [false, true] {
        assert_eq!(
            start_run(&store, executor, &definition, test, None, None, now()).map(drop),
            refused
        );
    }
    assert!(!harness.state().enabled);
    assert!(store.run_ids("demo").unwrap().is_empty());
}
