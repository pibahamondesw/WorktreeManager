use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::Listener as _;

use super::super::circleci::SecretItem;
use super::super::slack::{token::slack_app_token_remove, SlackAppToken, SlackToken};
use super::*;
use crate::agent_catalog::{fixtures::missing_agents, AgentCatalog};
use crate::store::{GithubCursor, SlackCursor};

const EVENTS: &str = "    - { source: linear, type: issue.created }
    - { source: github, type: pr.opened }
    - { source: circleci, type: workflow.failed }
    - { source: slack, type: message.posted, where: { channel: C0001 } }
";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wtm-polling-{}", uuid::Uuid::new_v4()));
        let folder = dir.join("definitions/listener");
        fs::create_dir_all(&folder).unwrap();
        let preferences = json!({
            "automationsDir": dir.join("definitions"),
            "workspaces": [{ "id": "w1", "name": "Acme", "repos": [{ "id": "r1", "name": "api" }] }]
        });
        fs::write(dir.join("store.json"), preferences.to_string()).unwrap();
        let definition = format!(
            "---\nschema: 1\nname: listener\nagent: {{ id: claude }}\ntarget: {{ workspace: Acme, repos: [api] }}\ntrigger:\n  event:\n{EVENTS}---\nTriage it.\n"
        );
        fs::write(folder.join("AUTOMATION.md"), definition).unwrap();
        Self(dir)
    }

    fn app(&self) -> tauri::App<MockRuntime> {
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = self.0.to_string_lossy().into_owned();
        mock_builder()
            .manage(AgentCatalog::new(missing_agents))
            .build(context)
            .unwrap()
    }

    fn store(&self) -> RunStore {
        RunStore::new(&self.0)
    }

    fn save(&self, state: &AutomationState) {
        let writer = self.store().writer("listener").unwrap();
        writer.save_state(state).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct FakeExecutor(Mutex<Vec<Option<Value>>>);

impl Executor for FakeExecutor {
    fn execute(&self, _request: RunRequest, payload: Option<Value>) {
        self.0.lock().unwrap().push(payload);
    }
}

/// Polls `broken` and `working`, fires on each poll and panics where told.
#[derive(Default)]
struct FakeService {
    panics_listening: bool,
    fixed: bool,
    polled: Vec<String>,
}

impl PolledService for FakeService {
    const SERVICE: Service = Service::Linear;
    type Listener<'a> = Enabled<'a>;

    fn listening<'a>(
        &mut self,
        _firing: &Firing,
        enabled: Vec<Enabled<'a>>,
    ) -> Listening<Enabled<'a>> {
        assert!(!std::mem::take(&mut self.panics_listening), "a bug");
        ["broken", "working"]
            .map(|resource| (resource.to_string(), enabled.clone()))
            .into()
    }

    fn credential(&self, _resource: &str) -> Option<String> {
        None
    }

    fn poll(
        &mut self,
        firing: &Firing,
        resource: &str,
        listeners: Vec<Enabled>,
    ) -> Result<Vec<EventRun>, ServiceError> {
        self.polled.push(resource.into());
        assert!(self.fixed || resource != "broken", "a bug");
        let key = format!("{resource}:{}", firing.now);
        let payload = json!({ "type": "issue.created" });
        Ok(listeners
            .iter()
            .filter_map(|(definition, _)| firing.fire(definition, key.clone(), payload.clone()))
            .collect())
    }
}

#[test]
fn a_resource_that_panics_backs_off_without_stopping_the_others() {
    let scratch = Scratch::new();
    let store = scratch.store();
    scratch.save(&AutomationState {
        enabled: true,
        ..AutomationState::default()
    });
    let app = scratch.app();
    let entries = definition::load_current(app.handle()).unwrap();
    let definitions = valid(&entries);
    let executor = FakeExecutor::default();
    let mut triggers = PolledTriggers::new(FakeService::default());
    let start = now();
    let mut poll = |seconds: i64, fixed: bool| {
        triggers.service.fixed = fixed;
        let at = start + jiff::SignedDuration::from_secs(seconds);
        triggers.poll(&store, &executor, &definitions, at);
        std::mem::take(&mut triggers.service.polled)
    };

    assert_eq!(poll(0, false), ["broken", "working"]);
    assert_eq!(poll(60, true), ["working"]);
    assert_eq!(poll(120, true), ["broken", "working"]);
    assert_eq!(poll(180, true), ["broken", "working"]);
    assert_eq!(
        executor.0.lock().unwrap()[0],
        Some(json!({ "source": "linear", "type": "issue.created" }))
    );
}

#[test]
fn a_poll_that_panics_does_not_stop_the_next_one() {
    let scratch = Scratch::new();
    let app = scratch.app();
    let store = scratch.store();
    let triggers = Mutex::new(PolledTriggers::new(FakeService {
        panics_listening: true,
        ..FakeService::default()
    }));
    let poll = || poll_once(app.handle(), &store, &FakeExecutor::default(), &triggers);

    poll();
    assert!(locked(&triggers).service.polled.is_empty());
    poll();
    assert_eq!(locked(&triggers).service.polled, ["broken", "working"]);
}

#[test]
fn a_panic_is_told_as_an_error_with_its_cause() {
    let error = |panics: fn()| {
        guarded(|| {
            panics();
            Ok::<_, String>(())
        })
        .unwrap_err()
    };

    assert_eq!(error(|| panic!("a bug")), "stopped unexpectedly: a bug");
    assert_eq!(error(|| panic!("bug {}", 7)), "stopped unexpectedly: bug 7");
    assert_eq!(
        error(|| std::panic::panic_any(7)),
        "stopped unexpectedly: unknown cause"
    );
}

struct NoSecret;

impl SecretItem for NoSecret {
    fn read(&self) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn write(&self, _value: Option<&str>) -> Result<(), String> {
        Ok(())
    }
}

fn wait_until(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !condition() {
        assert!(Instant::now() < deadline, "the condition never held");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn every_service_is_polled_once_started_and_slack_tells_its_events_are_off() {
    let scratch = Scratch::new();
    let paused = AutomationState {
        linear_cursor: Some("2026-11-10T12:00:00Z".into()),
        github_cursor: [("acme/api".to_string(), GithubCursor::default())].into(),
        circleci_cursor: Some("2026-11-10T12:00:00Z".into()),
        slack_cursor: Some(SlackCursor::default()),
        ..AutomationState::default()
    };
    scratch.save(&paused);
    let app = scratch.app();
    let app_token = SlackAppToken::new(Arc::new(NoSecret), Arc::default());
    let socket = app_token.state();
    app.manage(CircleciToken(Arc::new(NoSecret)));
    app.manage(SlackToken::new(Arc::new(NoSecret)));
    app.manage(app_token);
    tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
        .build()
        .unwrap();
    let told = Arc::new(Mutex::new(Vec::new()));
    let heard = told.clone();
    app.listen_any("slack-events-off", move |event| {
        heard.lock().unwrap().push(event.payload().to_string());
    });

    start(
        app.handle(),
        Arc::new(FakeExecutor::default()),
        Arc::new(|| Ok(None)),
    )
    .unwrap();

    let store = scratch.store();
    wait_until(|| {
        let mut state = store.state("listener").unwrap();
        Service::all().all(|service| !state.forget_seen(service))
    });
    socket.suspect(now());
    socket.confirm_missed();
    wait_until(|| *told.lock().unwrap() == ["true"]);
    slack_app_token_remove(app.state()).unwrap();
    wait_until(|| *told.lock().unwrap() == ["true", "false"]);
}
