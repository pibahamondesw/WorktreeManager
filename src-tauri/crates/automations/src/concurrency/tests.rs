use serde_json::json;

use super::*;

fn keys(template: Option<&str>, existing_task: Option<&str>) -> ConcurrencyKeys {
    ConcurrencyKeys {
        template: template.map(String::from),
        existing_task: existing_task.map(String::from),
        automation: "demo".into(),
        variables: vec![("vars.lane".into(), "fast".into())],
    }
}

fn trigger(source: RunSource, task_id: Option<&str>) -> RunTrigger {
    RunTrigger {
        source,
        trigger_key: "key".into(),
        scheduled_for: None,
        definition_hash: None,
        test: false,
        task_id: task_id.map(String::from),
    }
}

#[test]
fn a_run_without_a_configured_key_shares_the_automations() {
    let key = keys(None, None).key(&trigger(RunSource::Schedule, None), None);
    assert_eq!(key, "demo");
}

#[test]
fn an_event_about_a_task_takes_its_key() {
    let event = trigger(RunSource::Event, Some("t1"));
    let key = keys(None, None).key(&event, Some(&json!({ "source": "app" })));
    assert_eq!(key, "task:t1");
}

#[test]
fn an_event_about_a_pull_request_takes_the_key_of_its_repository() {
    let payload = json!({ "repo": "acme/api", "concurrencyKey": "pr:2" });
    let key = keys(None, None).key(&trigger(RunSource::Event, None), Some(&payload));
    assert_eq!(key, "acme/api:pr:2");
}

#[test]
fn an_event_about_a_thread_takes_its_key() {
    let payload = json!({ "concurrencyKey": "slack:C1:1.0" });
    let key = keys(None, None).key(&trigger(RunSource::Event, None), Some(&payload));
    assert_eq!(key, "slack:C1:1.0");
}

#[test]
fn an_event_without_a_subject_shares_the_automations_key() {
    let event = trigger(RunSource::Event, None);
    assert_eq!(keys(None, None).key(&event, Some(&json!({}))), "demo");
    assert_eq!(keys(None, None).key(&event, None), "demo");
}

#[test]
fn a_payload_from_the_cli_does_not_choose_the_key() {
    let payload = json!({ "concurrencyKey": "pr:2" });
    let key = keys(None, None).key(&trigger(RunSource::Cli, None), Some(&payload));
    assert_eq!(key, "demo");
}

#[test]
fn a_configured_key_replaces_the_events_own() {
    let event = trigger(RunSource::Event, Some("t1"));
    let key = keys(Some("{automation}-{vars.lane}"), None).key(&event, None);
    assert_eq!(key, "demo-fast");
}

#[test]
fn the_task_is_the_one_the_run_works_in() {
    let named = keys(Some(TASK_KEY), Some("fixed"));
    let brought = |source| trigger(source, Some("t1"));
    assert_eq!(named.key(&brought(RunSource::Event), None), "task:fixed");
    assert_eq!(named.key(&brought(RunSource::Call), None), "task:t1");
    let open = keys(Some(TASK_KEY), None);
    assert_eq!(open.key(&brought(RunSource::Manual), None), "task:t1");
}
