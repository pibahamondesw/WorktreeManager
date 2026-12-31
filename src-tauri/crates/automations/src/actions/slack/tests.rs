use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::Manager;

mod events_off;
mod listening;
mod pushed;

use super::super::circleci::SecretItem;
use super::api::{BotProfile, ReactedItem};
use super::token::{slack_account, slack_token_remove, slack_token_save};
use super::*;
use crate::agent_catalog::{fixtures::missing_agents, AgentCatalog};
use crate::definition::{self, AutomationEntry};
use crate::instants::parse_rfc3339;
use crate::store::AutomationState;
use wtm_base::service::Service;

const TOKEN: &str = "xoxp-secret-123";
pub(super) const APP_TOKEN: &str = "xapp-secret-456";
const T0: &str = "2026-11-10T12:00:00.000Z";
const ME: &str = "UME";

fn at(seconds: i64) -> Timestamp {
    parse_rfc3339(T0).unwrap() + SignedDuration::from_secs(seconds)
}

/// The Slack timestamp `seconds` after T0.
fn ts(seconds: i64) -> String {
    ts_of(at(seconds))
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wtm-slack-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("definitions")).unwrap();
        fs::write(
            dir.join("store.json"),
            json!({
                "automationsDir": dir.join("definitions"),
                "workspaces": [{ "id": "w1", "name": "Acme", "repos": [
                    { "id": "r1", "name": "api", "localPath": "/src/api" }
                ] }]
            })
            .to_string(),
        )
        .unwrap();
        Self(dir)
    }

    fn define(&self, name: &str, frontmatter: &str) {
        let folder = self.0.join("definitions").join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("AUTOMATION.md"),
            format!(
                "---\nschema: 1\nname: {name}\nagent: {{ id: claude }}\ntarget: {{ workspace: Acme, repos: [api] }}\nconcurrency: {{ max_runs: 9 }}\npools: {{ active: 9 }}\n{frontmatter}---\nAnswer it.\n"
            ),
        )
        .unwrap();
    }

    fn app(&self) -> tauri::App<MockRuntime> {
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = self.0.to_string_lossy().into_owned();
        mock_builder()
            .manage(AgentCatalog::new(missing_agents))
            .build(context)
            .unwrap()
    }

    fn entries(&self) -> Vec<AutomationEntry> {
        let app = self.app();
        let entries = definition::load_current(app.handle()).unwrap();
        for entry in &entries {
            assert_eq!(entry.errors, Vec::new(), "{}", entry.name);
        }
        entries
    }

    fn store(&self) -> RunStore {
        RunStore::new(&self.0)
    }

    fn set_state(&self, name: &str, enabled: bool, cursor: Option<SlackCursor>) {
        let state = AutomationState {
            enabled,
            pause_reason: None,
            slack_cursor: cursor,
            ..AutomationState::default()
        };
        self.store()
            .writer(name)
            .unwrap()
            .save_state(&state)
            .unwrap();
    }

    fn cursor(&self, name: &str) -> Option<SlackCursor> {
        self.store().state(name).unwrap().slack_cursor
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn channels(entries: &[(&str, &str)]) -> SlackCursor {
    SlackCursor {
        channels: entries
            .iter()
            .map(|(channel, ts)| (channel.to_string(), ts.to_string()))
            .collect(),
        reactions: None,
        reaction_user: None,
        mentions: None,
    }
}

fn seen(keys: &[&str]) -> SlackCursor {
    SlackCursor {
        channels: BTreeMap::new(),
        reactions: Some(keys.iter().map(|key| key.to_string()).collect()),
        reaction_user: Some(ME.into()),
        mentions: None,
    }
}

#[derive(Default)]
struct FakeExecutor(Mutex<Vec<Option<Value>>>);

impl Executor for FakeExecutor {
    fn execute(&self, _request: RunRequest, payload: Option<Value>) {
        self.0.lock().unwrap().push(payload);
    }
}

/// Answers each method, by its `channel`, `ts` and `cursor`, with what it was given, an empty
/// answer otherwise, and records each call with its query.
struct FakeSlack {
    answers: Mutex<HashMap<String, Result<Value, ServiceError>>>,
    asked: Mutex<Vec<String>>,
    token: Mutex<Option<String>>,
}

impl Default for FakeSlack {
    fn default() -> Self {
        Self {
            answers: Mutex::default(),
            asked: Mutex::default(),
            token: Mutex::new(Some(TOKEN.into())),
        }
    }
}

fn rejected(message: &str) -> ServiceError {
    ServiceError::new(
        Service::Slack,
        ServiceFailure::Unauthenticated,
        message.into(),
    )
}

impl FakeSlack {
    fn answer(&self, key: &str, answer: Result<Value, String>) {
        self.answers
            .lock()
            .unwrap()
            .insert(key.into(), answer.map_err(ServiceError::from));
    }

    fn fail(&self, key: &str, error: ServiceError) {
        self.answers.lock().unwrap().insert(key.into(), Err(error));
    }

    fn limit(&self, key: &str, method: &str, seconds: u64) {
        self.fail(
            key,
            ServiceError::rate_limited(Service::Slack, method, Some(Duration::from_secs(seconds))),
        );
    }

    fn change_token(&self, token: Option<&str>) {
        *self.token.lock().unwrap() = token.map(String::from);
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }
}

impl SlackApi for FakeSlack {
    fn token(&self) -> Option<String> {
        self.token.lock().unwrap().clone()
    }

    fn call(&self, method: &str, query: &[(&str, String)]) -> Result<Value, ServiceError> {
        let pairs: Vec<String> = query.iter().map(|(k, v)| format!("{k}={v}")).collect();
        self.asked
            .lock()
            .unwrap()
            .push(format!("{method} {}", pairs.join("&")).trim().to_string());
        let mut key = method.to_string();
        for (name, value) in query {
            if ["channel", "ts", "cursor", "page"].contains(name) {
                key.push_str(&format!(" {value}"));
            }
        }
        let fallback = match method {
            "auth.test" => {
                json!({ "ok": true, "url": "https://acme.slack.com/", "team": "Acme", "user": "ada", "user_id": ME })
            }
            "conversations.info" => json!({ "ok": true, "channel": { "name": "general" } }),
            "reactions.list" => json!({ "ok": true, "items": [] }),
            _ => json!({ "ok": true, "messages": [] }),
        };
        self.answers
            .lock()
            .unwrap()
            .get(&key)
            .cloned()
            .unwrap_or(Ok(fallback))
    }
}

struct Harness {
    scratch: Scratch,
    executor: FakeExecutor,
    slack: Arc<FakeSlack>,
    socket: Arc<SocketState>,
    triggers: PolledTriggers<SlackTriggers>,
}

type Described = Vec<(String, String, bool, Option<SkipReason>)>;

impl Harness {
    fn new() -> Self {
        let slack = Arc::new(FakeSlack::default());
        let socket = Arc::new(SocketState::default());
        Self {
            scratch: Scratch::new(),
            executor: FakeExecutor::default(),
            triggers: PolledTriggers::new(SlackTriggers::new(slack.clone(), socket.clone())),
            socket,
            slack,
        }
    }

    fn poll(&mut self, seconds: i64) -> Described {
        let entries = self.scratch.entries();
        let definitions: Vec<_> = entries
            .iter()
            .filter_map(|entry| entry.definition.as_ref())
            .collect();
        let store = self.scratch.store();
        let runs = self
            .triggers
            .poll(&store, &self.executor, &definitions, at(seconds));
        self.described(runs)
    }

    fn receive(&mut self, seconds: i64, event: Value) -> Described {
        let entries = self.scratch.entries();
        let definitions: Vec<_> = entries
            .iter()
            .filter_map(|entry| entry.definition.as_ref())
            .collect();
        let store = self.scratch.store();
        let callback = json!({ "type": "event_callback", "event": event });
        let runs =
            self.triggers
                .receive(&store, &self.executor, &definitions, &callback, at(seconds));
        self.described(runs)
    }

    fn described(&self, runs: Vec<EventRun>) -> Described {
        let store = self.scratch.store();
        runs.into_iter()
            .map(|run| {
                let state = store.run(&run.automation, &run.fired.run.run_id).unwrap();
                let key = state.trigger.unwrap().trigger_key;
                (run.automation, key, run.fired.deduped, state.skip_reason)
            })
            .collect()
    }

    fn keys(&mut self, seconds: i64) -> Vec<String> {
        self.poll(seconds)
            .into_iter()
            .filter(|(_, _, deduped, _)| !deduped)
            .map(|(_, key, _, _)| key)
            .collect()
    }

    fn executed(&self) -> Vec<Value> {
        std::mem::take(&mut *self.executor.0.lock().unwrap())
            .into_iter()
            .map(Option::unwrap)
            .collect()
    }

    fn messages(&self, key: &str, messages: Value) {
        self.slack
            .answer(key, Ok(json!({ "ok": true, "messages": messages })));
    }

    fn reactions(&self, items: Value) {
        self.slack
            .answer("reactions.list", Ok(json!({ "ok": true, "items": items })));
    }
}

fn message(seconds: i64, user: &str, text: &str) -> Value {
    json!({ "type": "message", "ts": ts(seconds), "user": user, "text": text })
}

fn reply(seconds: i64, thread: i64, user: &str, text: &str) -> Value {
    let mut reply = message(seconds, user, text);
    reply["thread_ts"] = json!(ts(thread));
    reply
}

fn reacted(channel: &str, seconds: i64, reactions: Value) -> Value {
    let mut message = message(seconds, "UBOB", "Can someone look?");
    message["reactions"] = reactions;
    json!({ "type": "message", "channel": channel, "message": message })
}

const FOLLOWER: &str = "trigger:
  manual: false
  event:
    - { source: slack, type: message.posted, where: { channel: C0001 } }
";

#[test]
fn messages_after_the_cursor_fire_once_per_trigger_key() {
    let mut harness = Harness::new();
    harness.scratch.define("follower", FOLLOWER);
    harness.scratch.set_state("follower", true, None);

    assert_eq!(harness.poll(0), Vec::new());
    assert_eq!(harness.slack.asked(), ["auth.test"]);
    assert_eq!(
        harness.scratch.cursor("follower"),
        Some(channels(&[("C0001", &ts(0))]))
    );

    let mut bot = message(30, "", "Deploy finished");
    bot["user"] = Value::Null;
    bot["subtype"] = json!("bot_message");
    bot["bot_id"] = json!("B0009");
    bot["bot_profile"] = json!({ "name": "deployer" });
    let mut joined = message(35, "UEVE", "has joined");
    joined["subtype"] = json!("channel_join");
    let mut broadcast = reply(40, 10, "UBOB", "Also sent to the channel");
    broadcast["subtype"] = json!("thread_broadcast");
    harness.messages(
        "conversations.history C0001",
        json!([
            message(50, ME, "My own message"),
            broadcast,
            joined,
            bot,
            message(20, "UBOB", "Is the build red?"),
            message(-10, "UBOB", "Before the cursor"),
        ]),
    );

    assert_eq!(
        harness.keys(60),
        [
            format!("slack:C0001:{}:message", ts(20)),
            format!("slack:C0001:{}:message", ts(30)),
        ]
    );
    assert_eq!(
        harness.slack.asked(),
        [
            "conversations.info channel=C0001".to_string(),
            format!(
                "conversations.history channel=C0001&oldest={}&limit=200",
                ts(0)
            ),
        ]
    );
    let payloads = harness.executed();
    assert_eq!(
        payloads[0],
        json!({
            "source": "slack",
            "type": "message.posted",
            "concurrencyKey": format!("slack:C0001:{}", ts(20)),
            "team": "Acme",
            "channel": { "id": "C0001", "name": "general" },
            "message": {
                "ts": ts(20),
                "threadTs": null,
                "text": "Is the build red?",
                "author": { "user": "UBOB", "botId": null, "botName": null },
                "permalink": format!("https://acme.slack.com/archives/C0001/p{}", ts(20).replace('.', "")),
                },
            "reaction": null,
        })
    );
    assert_eq!(
        payloads[1]["message"]["author"],
        json!({ "user": null, "botId": "B0009", "botName": "deployer" })
    );
    assert_eq!(
        harness.scratch.cursor("follower"),
        Some(channels(&[("C0001", &ts(0))]))
    );

    let again = harness.poll(120);
    assert_eq!(again.len(), 2);
    assert!(again.iter().all(|(_, _, deduped, _)| *deduped));
    assert!(harness.executed().is_empty());

    harness.poll(420);
    assert_eq!(
        harness.scratch.cursor("follower"),
        Some(channels(&[("C0001", &ts(120))]))
    );
    assert_eq!(
        harness.slack.asked().last().unwrap(),
        &format!(
            "conversations.history channel=C0001&oldest={}&limit=200",
            ts(0)
        )
    );
    harness.poll(480);
    assert_eq!(
        harness.slack.asked().last().unwrap(),
        &format!(
            "conversations.history channel=C0001&oldest={}&limit=200",
            ts(120)
        )
    );
}

#[test]
fn messages_match_author_text_and_thread_position() {
    let mut harness = Harness::new();
    harness.scratch.define(
        "threads",
        "trigger:
  event:
    - { source: slack, type: message.posted, where: { channel: C0001, thread: replies, text: BUILD } }
    - { source: slack, type: message.posted, where: { channel: C0001, author: B0009, thread: any } }
",
    );
    harness
        .scratch
        .set_state("threads", true, Some(channels(&[("C0001", &ts(0))])));
    let mut open = message(-7200, "UBOB", "The build is red");
    open["thread_ts"] = json!(ts(-7200));
    open["latest_reply"] = json!(ts(40));
    let mut quiet = message(-3600, "UBOB", "Old thread");
    quiet["thread_ts"] = json!(ts(-3600));
    quiet["latest_reply"] = json!(ts(-60));
    let mut bot = message(30, "", "deploy done");
    bot["bot_id"] = json!("B0009");
    bot["user"] = Value::Null;
    harness.messages(
        "conversations.history C0001",
        json!([
            bot,
            message(20, "UBOB", "build broke at the top"),
            quiet,
            open
        ]),
    );
    harness.messages(
        &format!("conversations.replies C0001 {}", ts(-7200)),
        json!([
            open,
            reply(-60, -7200, "UBOB", "the build: earlier reply"),
            reply(40, -7200, "UEVE", "The BUILD is green again"),
            reply(45, -7200, "UEVE", "unrelated"),
        ]),
    );

    assert_eq!(
        harness.keys(60),
        [
            format!("slack:C0001:{}:message", ts(30)),
            format!("slack:C0001:{}:message", ts(40)),
        ]
    );
    let asked = harness.slack.asked();
    let floor = ts(60 - 24 * 3600);
    assert!(asked.contains(&format!(
        "conversations.history channel=C0001&oldest={floor}&limit=200"
    )));
    assert!(asked.contains(&format!(
        "conversations.replies channel=C0001&ts={}&oldest={}&limit=200",
        ts(-7200),
        ts(0)
    )));
    assert!(!asked
        .iter()
        .any(|call| call.contains(&format!("ts={}", ts(-3600)))));
    let reply_payload = &harness.executed()[1];
    assert_eq!(
        reply_payload["concurrencyKey"],
        format!("slack:C0001:{}", ts(-7200))
    );
    assert_eq!(reply_payload["message"]["threadTs"], ts(-7200));
    assert_eq!(
        reply_payload["message"]["permalink"],
        format!(
            "https://acme.slack.com/archives/C0001/p{}?thread_ts={}&cid=C0001",
            ts(40).replace('.', ""),
            ts(-7200)
        )
    );
}

#[test]
fn runs_about_one_thread_serialize() {
    let mut harness = Harness::new();
    harness.scratch.define(
        "single",
        "concurrency: { max_runs: 1 }\ntrigger:\n  event:\n    - { source: slack, type: message.posted, where: { channel: C0001, thread: any } }\n",
    );
    let path = harness.scratch.0.join("definitions/single/AUTOMATION.md");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace("concurrency: { max_runs: 9 }\n", "")).unwrap();
    harness
        .scratch
        .set_state("single", true, Some(channels(&[("C0001", &ts(0))])));
    let mut parent = message(10, "UBOB", "Question");
    parent["thread_ts"] = json!(ts(10));
    harness.messages(
        "conversations.history C0001",
        json!([
            message(30, "UEVE", "Elsewhere"),
            reply(20, 10, "UEVE", "Answer"),
            parent
        ]),
    );

    let fired = harness.poll(60);
    let skips: Vec<_> = fired.iter().map(|(_, _, _, skip)| *skip).collect();
    assert_eq!(skips, [None, Some(SkipReason::AlreadyRunning), None]);
}

const REACTOR: &str = "trigger:
  event:
    - { source: slack, type: reaction.added, where: { emoji: robot_face } }
    - { source: slack, type: reaction.added, where: { emoji: eyes, channel: C0002 } }
";

#[test]
fn own_reactions_fire_once_their_first_poll_recorded_those_already_made() {
    let mut harness = Harness::new();
    harness.scratch.define("reactor", REACTOR);
    harness.scratch.set_state("reactor", true, None);
    harness.reactions(json!([reacted(
        "C0001",
        -600,
        json!([{ "name": "robot_face", "users": [ME] }])
    )]));

    assert_eq!(harness.poll(0), Vec::new());
    let old = format!("C0001:{}:robot_face", ts(-600));
    assert_eq!(harness.scratch.cursor("reactor"), Some(seen(&[&old])));
    assert_eq!(
        harness.slack.asked(),
        ["auth.test", "reactions.list user=UME&full=true&limit=100"]
    );

    let mut linked = reacted(
        "C0001",
        -300,
        json!([
            { "name": "robot_face::skin-tone-2", "users": ["UBOB", ME] },
            { "name": "eyes", "users": [ME] },
            { "name": "tada", "users": [ME] },
            { "name": "robot_face", "users": ["UBOB"] },
        ]),
    );
    linked["message"]["permalink"] = json!("https://acme.slack.com/archives/C0001/p1");
    harness.reactions(json!([
        linked,
        reacted("C0002", -200, json!([{ "name": "eyes", "users": [ME] }])),
        reacted("C0003", -100, json!([{ "name": "robot_face", "users": [ME] }])),
        { "type": "file", "channel": "C0001" },
        reacted("C0001", -600, json!([{ "name": "robot_face", "users": [ME] }])),
    ]));
    harness.slack.answer(
        "conversations.info C0003",
        Ok(json!({ "ok": true, "channel": { "name": "partners", "is_ext_shared": true } })),
    );

    assert_eq!(
        harness.keys(60),
        [
            format!(
                "slack:C0001:{}:reaction:robot_face::skin-tone-2:UME",
                ts(-300)
            ),
            format!("slack:C0002:{}:reaction:eyes:UME", ts(-200)),
        ]
    );
    let payload = &harness.executed()[0];
    assert_eq!(payload["type"], "reaction.added");
    assert_eq!(
        payload["reaction"],
        json!({ "emoji": "robot_face::skin-tone-2", "user": ME })
    );
    assert_eq!(
        payload["message"]["permalink"],
        "https://acme.slack.com/archives/C0001/p1"
    );
    assert_eq!(payload["message"]["text"], "Can someone look?");
    let asked = harness.slack.asked();
    assert!(asked.contains(&"conversations.info channel=C0003".to_string()));
    assert!(!asked
        .iter()
        .any(|call| call.starts_with("conversations.history")));
    let remembered = harness
        .scratch
        .cursor("reactor")
        .unwrap()
        .reactions
        .unwrap();
    assert_eq!(remembered.len(), 6);
    assert_eq!(remembered.last(), Some(&old));

    assert_eq!(harness.poll(120), Vec::new());
    assert!(harness.executed().is_empty());
}

const REACTED_BY_UBOB: &str = "trigger:
  event:
    - { source: slack, type: reaction.added, where: { emoji: eyes, user: UBOB } }
";

#[test]
fn reactions_of_someone_else_alone_never_read_the_owners_reactions() {
    let mut harness = Harness::new();
    harness.scratch.define("watcher", REACTED_BY_UBOB);
    harness.scratch.set_state("watcher", true, None);

    assert_eq!(harness.poll(0), Vec::new());
    assert_eq!(harness.slack.asked(), ["auth.test"]);
    assert_eq!(harness.poll(60), Vec::new());
    assert!(harness.slack.asked().is_empty());
}

#[test]
fn owner_reactions_made_while_only_someone_elses_were_awaited_never_fire() {
    let mut harness = Harness::new();
    let owner = REACTED_BY_UBOB.replace("UBOB", "me");
    harness.scratch.define("watcher", &owner);
    harness.scratch.set_state("watcher", true, None);
    assert_eq!(harness.poll(0), Vec::new());
    assert_eq!(harness.scratch.cursor("watcher"), Some(seen(&[])));

    harness.scratch.define("watcher", REACTED_BY_UBOB);
    assert_eq!(harness.poll(60), Vec::new());
    assert_eq!(
        harness.scratch.cursor("watcher"),
        Some(SlackCursor::default())
    );

    harness.reactions(json!([reacted(
        "C0001",
        90,
        json!([{ "name": "eyes", "users": [ME] }])
    )]));
    harness.scratch.define("watcher", &owner);
    assert_eq!(harness.poll(120), Vec::new());
    let made = format!("C0001:{}:eyes", ts(90));
    assert_eq!(harness.scratch.cursor("watcher"), Some(seen(&[&made])));
}

fn reads_the_owners_reactions(user: &str) -> bool {
    let mut harness = Harness::new();
    harness
        .scratch
        .define("watcher", &REACTED_BY_UBOB.replace("UBOB", user));
    harness.scratch.set_state("watcher", true, None);
    harness.poll(0);
    harness.poll(60);
    harness
        .slack
        .asked()
        .iter()
        .filter(|call| call.starts_with("reactions.list"))
        .count()
        == 2
}

#[test]
fn reactions_of_the_owner_by_alias_are_read() {
    assert!(reads_the_owners_reactions("me"));
}

#[test]
fn reactions_of_the_owner_by_id_are_read() {
    assert!(reads_the_owners_reactions(ME));
}

#[test]
fn reactions_of_anyone_are_read() {
    assert!(reads_the_owners_reactions("any"));
}

#[test]
fn reactions_are_read_until_a_page_brings_nothing_new() {
    let slack = Arc::new(FakeSlack::default());
    let page = |seconds: i64, next: &str| {
        json!({
            "ok": true,
            "items": [reacted("C0001", seconds, json!([{ "name": "eyes", "users": [ME] }]))],
            "response_metadata": { "next_cursor": next }
        })
    };
    slack.answer("reactions.list", Ok(page(30, "p2")));
    slack.answer("reactions.list p2", Ok(page(20, "p3")));
    slack.answer("reactions.list p3", Ok(page(10, "p4")));
    let reader = SlackReader::new(slack.clone());
    let known = format!("C0001:{}:eyes", ts(20));

    let items = reader.reactions(ME, |seen| seen == known).unwrap();
    assert_eq!(items.len(), 2);
    let items = reader.reactions(ME, |_| false).unwrap();
    assert_eq!(items.len(), 3);
    let calls = slack.asked();
    assert_eq!(calls.len(), 5);
    assert_eq!(
        calls[4],
        "reactions.list user=UME&full=true&limit=100&cursor=p3"
    );
    assert!(ReactedItem::default().reactions_of(ME).next().is_none());
}

#[test]
fn messages_are_read_a_few_pages_at_most() {
    let slack = Arc::new(FakeSlack::default());
    for page in 0..6 {
        let key = match page {
            0 => "conversations.history C0001".to_string(),
            page => format!("conversations.history C0001 c{page}"),
        };
        slack.answer(
            &key,
            Ok(json!({
                "ok": true,
                "messages": [message(page, "UBOB", "hi")],
                "response_metadata": { "next_cursor": format!("c{}", page + 1) }
            })),
        );
    }
    let reader = SlackReader::new(slack.clone());
    assert_eq!(reader.history("C0001", &ts(0)).unwrap().len(), 5);
    slack.answer("conversations.history C0002", Ok(json!({ "ok": true })));
    assert_eq!(reader.history("C0002", &ts(0)).unwrap(), Vec::new());
    slack.answer(
        "conversations.history C0003",
        Ok(json!({ "ok": true, "messages": [{}] })),
    );
    let unexpected = reader.history("C0003", &ts(0)).unwrap_err();
    assert!(
        unexpected
            .to_string()
            .starts_with("Unexpected Slack answer: "),
        "{unexpected}"
    );
}

#[test]
fn channels_shared_with_other_organizations_fire_nothing() {
    let mut harness = Harness::new();
    harness.scratch.define("follower", FOLLOWER);
    harness
        .scratch
        .set_state("follower", true, Some(channels(&[("C0001", &ts(0))])));
    harness.slack.answer(
        "conversations.info C0001",
        Ok(json!({ "ok": true, "channel": { "name": "partners", "is_pending_ext_shared": true } })),
    );
    harness.messages(
        "conversations.history C0001",
        json!([message(20, "UBOB", "hello")]),
    );

    assert_eq!(harness.poll(360), Vec::new());
    assert_eq!(
        harness.slack.asked(),
        ["auth.test", "conversations.info channel=C0001"]
    );
    assert_eq!(
        harness.scratch.cursor("follower"),
        Some(channels(&[("C0001", &ts(60))]))
    );

    harness.poll(420);
    assert!(harness.slack.asked().is_empty());
    harness.poll(360 + 3600);
    assert_eq!(
        harness.slack.asked(),
        ["auth.test", "conversations.info channel=C0001"]
    );
}

#[test]
fn catching_up_reads_a_day_back_at_most() {
    let mut harness = Harness::new();
    harness.scratch.define("follower", FOLLOWER);
    let stale = ts(-3 * 24 * 3600);
    harness
        .scratch
        .set_state("follower", true, Some(channels(&[("C0001", &stale)])));
    harness.messages(
        "conversations.history C0001",
        json!([
            message(-3600, "UBOB", "while closed"),
            message(-2 * 24 * 3600, "UBOB", "too old")
        ]),
    );

    assert_eq!(
        harness.keys(0),
        [format!("slack:C0001:{}:message", ts(-3600))]
    );
    assert_eq!(
        harness.slack.asked().last().unwrap(),
        &format!(
            "conversations.history channel=C0001&oldest={}&limit=200",
            ts(-24 * 3600)
        )
    );
    assert_eq!(
        harness.scratch.cursor("follower"),
        Some(channels(&[("C0001", &ts(-300))]))
    );
}

#[test]
fn paused_automations_drop_their_cursor_and_unfollowed_channels_are_forgotten() {
    let mut harness = Harness::new();
    harness.scratch.define("follower", FOLLOWER);
    harness.scratch.define("paused", FOLLOWER);
    harness.scratch.define("idle", FOLLOWER);
    harness.scratch.define("broken", FOLLOWER);
    harness
        .scratch
        .define("scheduled", "trigger: { cli: true }\n");
    let mut stale = channels(&[("C0001", &ts(0)), ("C0009", &ts(0)), ("C0008", "not a ts")]);
    stale.reactions = Some(vec!["C0001:1.0:eyes".into()]);
    stale.mentions = Some(ts(0));
    harness.scratch.set_state("follower", true, Some(stale));
    harness
        .scratch
        .set_state("paused", false, Some(channels(&[("C0001", &ts(0))])));
    harness.scratch.set_state("idle", false, None);
    harness.scratch.set_state("broken", true, None);
    fs::write(harness.scratch.0.join("automations/broken/state.json"), "{").unwrap();

    harness.poll(0);
    assert_eq!(
        harness.scratch.cursor("follower"),
        Some(channels(&[("C0001", &ts(0))]))
    );
    assert_eq!(harness.scratch.cursor("paused"), None);
    assert_eq!(harness.scratch.cursor("idle"), None);

    harness
        .scratch
        .set_state("follower", true, Some(channels(&[("C0001", "garbage")])));
    harness.poll(60);
    assert_eq!(
        harness.scratch.cursor("follower"),
        Some(channels(&[("C0001", &ts(60))]))
    );
}

#[test]
fn polls_back_off_per_channel_and_all_of_them_when_the_token_fails() {
    let mut harness = Harness::new();
    harness.scratch.define(
        "both",
        "trigger:
  event:
    - { source: slack, type: message.posted, where: { channel: C0001 } }
    - { source: slack, type: message.posted, where: { channel: C0002 } }
",
    );
    harness.scratch.set_state(
        "both",
        true,
        Some(channels(&[("C0001", &ts(0)), ("C0002", &ts(0))])),
    );
    harness.slack.answer(
        "auth.test",
        Err("Slack answered auth.test: invalid_auth".into()),
    );

    harness.poll(0);
    assert_eq!(harness.slack.asked(), ["auth.test"]);
    harness.poll(60);
    assert_eq!(harness.slack.asked(), Vec::<String>::new());
    harness.slack.answer(
        "auth.test",
        Ok(json!({ "ok": true, "url": "", "user": "ada", "user_id": ME })),
    );
    harness.slack.answer(
        "conversations.history C0001",
        Err("Slack answered conversations.history: not_in_channel".into()),
    );
    harness.messages(
        "conversations.history C0002",
        json!([message(150, "UBOB", "hi")]),
    );
    harness.poll(120);
    let asked = harness.slack.asked();
    assert_eq!(
        asked.iter().filter(|call| call.contains("history")).count(),
        2
    );
    let payload = &harness.executed()[0];
    assert_eq!(payload["message"]["permalink"], Value::Null);

    harness.poll(180);
    let asked = harness.slack.asked();
    assert!(asked.iter().any(|call| call.contains("channel=C0002&")));
    assert!(!asked.iter().any(|call| call.contains("channel=C0001&")));
    harness.poll(240);
    assert!(!harness
        .slack
        .asked()
        .iter()
        .any(|call| call.contains("channel=C0001&")));
    harness.poll(360);
    assert!(harness
        .slack
        .asked()
        .iter()
        .any(|call| call.contains("channel=C0001&")));

    harness.slack.answer("auth.test", Ok(json!({ "ok": true })));
    harness.poll(120 + 3600);
    assert_eq!(harness.slack.asked(), ["auth.test"]);
}

fn follower_after_a_poll() -> Harness {
    let mut harness = Harness::new();
    harness.scratch.define("follower", FOLLOWER);
    harness
        .scratch
        .set_state("follower", true, Some(channels(&[("C0001", &ts(0))])));
    harness.poll(0);
    assert_eq!(harness.slack.asked()[0], "auth.test");
    harness
}

fn history_reads(harness: &Harness) -> usize {
    let asked = harness.slack.asked();
    asked.iter().filter(|call| call.contains("history")).count()
}

#[test]
fn a_rate_limited_channel_waits_what_slack_asks() {
    let mut harness = follower_after_a_poll();
    let history = "conversations.history";
    harness
        .slack
        .limit("conversations.history C0001", history, 300);

    harness.poll(60);
    assert_eq!(history_reads(&harness), 1);
    harness.messages("conversations.history C0001", json!([]));
    harness.poll(359);
    assert_eq!(history_reads(&harness), 0);
    harness.poll(360);
    assert_eq!(history_reads(&harness), 1);
    harness.poll(420);
    assert_eq!(history_reads(&harness), 1);
}

#[test]
fn another_token_is_asked_whose_it_is_and_does_not_wait_for_the_previous_one() {
    let mut harness = follower_after_a_poll();
    let history = "conversations.history";
    harness
        .slack
        .limit("conversations.history C0001", history, 3000);
    harness.poll(60);
    harness.slack.asked();

    harness.slack.change_token(Some("xoxp-other"));
    harness.poll(120);

    assert_eq!(
        harness.slack.asked()[..2],
        ["auth.test", "conversations.info channel=C0001"]
    );
}

#[test]
fn a_rejected_token_is_asked_whose_it_is_again_once() {
    let mut harness = follower_after_a_poll();
    let revoked = || rejected("Slack answered: token_revoked");
    harness.slack.fail("conversations.history C0001", revoked());
    harness.slack.fail("auth.test", revoked());

    harness.poll(60);
    assert_eq!(history_reads(&harness), 1);
    harness.poll(180);
    assert_eq!(harness.slack.asked(), ["auth.test"]);
    harness.receive(200, message(200, "UBOB", "hi"));
    assert!(harness.slack.asked().is_empty());
}

#[test]
fn a_reaction_in_a_channel_slack_cannot_check_is_skipped_and_the_others_fire() {
    let mut harness = Harness::new();
    harness.scratch.define("reactor", REACTOR);
    harness.scratch.set_state("reactor", true, Some(seen(&[])));
    let robot = || json!([{ "name": "robot_face", "users": [ME] }]);
    harness.reactions(json!([
        reacted("C0001", -60, robot()),
        reacted("C0002", -30, robot())
    ]));
    harness.slack.answer(
        "conversations.info C0001",
        Err("Slack answered conversations.info: channel_not_found".into()),
    );

    assert_eq!(
        harness.keys(0),
        [format!("slack:C0002:{}:reaction:robot_face:UME", ts(-30))]
    );
    let skipped = format!("C0001:{}:robot_face", ts(-60));
    let fired = format!("C0002:{}:robot_face", ts(-30));
    assert_eq!(
        harness.scratch.cursor("reactor"),
        Some(seen(&[&skipped, &fired]))
    );
    assert_eq!(harness.keys(60), Vec::<String>::new());

    harness.slack.answer(
        "reactions.list",
        Err("Slack is rate limiting reactions.list".into()),
    );
    harness.poll(120);
    assert_eq!(
        harness.scratch.cursor("reactor"),
        Some(seen(&[&skipped, &fired]))
    );
}

#[test]
fn reactions_seen_with_another_token_start_over() {
    let mut harness = Harness::new();
    harness.scratch.define("reactor", REACTOR);
    let mut theirs = seen(&[]);
    theirs.reaction_user = Some("UOLD".into());
    harness.scratch.set_state("reactor", true, Some(theirs));
    harness.reactions(json!([reacted(
        "C0001",
        -60,
        json!([{ "name": "robot_face", "users": [ME] }])
    )]));

    assert_eq!(harness.poll(0), Vec::new());
    let old = format!("C0001:{}:robot_face", ts(-60));
    assert_eq!(harness.scratch.cursor("reactor"), Some(seen(&[&old])));
}

#[test]
fn events_that_cannot_fire_or_cursors_that_cannot_be_saved_are_logged() {
    let mut harness = Harness::new();
    harness.scratch.define("follower", FOLLOWER);
    harness
        .scratch
        .set_state("follower", true, Some(channels(&[("C0001", &ts(0))])));
    harness.slack.answer(
        "conversations.info C0001",
        Ok(json!({ "ok": true, "channel": { "name": "x".repeat(70 * 1024) } })),
    );
    harness.messages(
        "conversations.history C0001",
        json!([message(20, "UBOB", "hi")]),
    );
    assert_eq!(harness.poll(60), Vec::new());
    assert!(harness.executed().is_empty());

    harness.scratch.define("paused", FOLLOWER);
    harness
        .scratch
        .set_state("paused", false, Some(channels(&[("C0001", &ts(0))])));
    let lock = harness.scratch.0.join("automations/paused/.lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    harness.poll(120);
    assert_eq!(
        harness.scratch.cursor("paused"),
        Some(channels(&[("C0001", &ts(0))]))
    );
}

#[test]
fn slack_timestamps_compare_by_their_microseconds() {
    assert_eq!(micros("1700000000.000100"), Some(1_700_000_000_000_100));
    assert_eq!(micros("1700000000.5"), Some(1_700_000_000_500_000));
    assert_eq!(micros("1700000000"), Some(1_700_000_000_000_000));
    assert_eq!(micros("1700000000.1234567"), None);
    assert_eq!(micros("1700000000.-1"), None);
    assert_eq!(micros("now"), None);
    assert_eq!(
        ts_of(parse_rfc3339("2023-11-14T22:13:20.000100Z").unwrap()),
        "1700000000.000100"
    );
    assert!(newer("1700000000.5", "1700000000.000100"));
    assert!(!newer("1700000000.5", "garbage"));
    assert_eq!(later("1.0", "2.0"), "2.0");
    assert_eq!(later("2.0", "1.0"), "2.0");
    let remembered = remember(
        (0..MAX_SEEN_REACTIONS + 5).map(|n| format!("k{n}")),
        vec!["k0".into(), "old".into()],
    );
    assert_eq!(remembered.len(), MAX_SEEN_REACTIONS);
    assert_eq!(
        remember(["a".to_string()].into_iter(), vec!["a".into(), "b".into()]),
        ["a", "b"]
    );
    let bot = Message {
        bot_profile: Some(BotProfile { name: None }),
        ..Message::default()
    };
    assert_eq!(bot.bot_profile.unwrap().name, None);
}

pub(super) struct Server {
    pub(super) url: String,
    pub(super) requests: Arc<Mutex<Vec<String>>>,
}

/// Answers each request in turn with a status and body, recording its head.
pub(super) fn serve(responses: Vec<(u16, String)>) -> Server {
    let without_headers = responses
        .into_iter()
        .map(|(status, body)| (status, "", body))
        .collect();
    serve_with_headers(without_headers)
}

fn serve_with_headers(responses: Vec<(u16, &'static str, String)>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    thread::spawn(move || {
        for (status, headers, body) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let head = read_head(&mut stream);
            recorded.lock().unwrap().push(head);
            let response = format!(
                "HTTP/1.1 {status} X\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    Server { url, requests }
}

fn read_head(stream: &mut std::net::TcpStream) -> String {
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        head.push_str(&line.to_ascii_lowercase());
        if line == "\r\n" {
            return head;
        }
    }
}

pub(super) fn token(saved: Result<Option<&'static str>, &'static str>) -> TokenReader {
    Arc::new(move || {
        saved
            .map(|token| token.map(String::from))
            .map_err(String::from)
    })
}

#[test]
fn requests_carry_the_token_and_the_query() {
    let server = serve(vec![(
        200,
        json!({ "ok": true, "user_id": ME }).to_string(),
    )]);
    let slack = RestSlack::at(token(Ok(Some(TOKEN))), &server.url);

    let answer = slack
        .call(
            "conversations.history",
            &[("channel", "C0001".into()), ("oldest", "1.5".into())],
        )
        .unwrap();
    assert_eq!(answer["user_id"], ME);
    let requests = server.requests.lock().unwrap();
    assert!(
        requests[0].starts_with("get /conversations.history?channel=c0001&oldest=1.5 "),
        "{}",
        requests[0]
    );
    assert!(requests[0].contains(&format!("authorization: bearer {TOKEN}\r\n")));
    assert_eq!(
        RestSlack::new(token(Ok(None))).root,
        "https://slack.com/api"
    );
}

#[test]
fn failures_never_carry_the_token() {
    let server = serve(vec![
        (
            200,
            json!({ "ok": false, "error": format!("invalid_auth {TOKEN}") }).to_string(),
        ),
        (
            200,
            json!({ "ok": false, "error": "missing_scope", "needed": "channels:read" }).to_string(),
        ),
        (200, json!({ "ok": false }).to_string()),
        (
            429,
            json!({ "ok": false, "error": "ratelimited" }).to_string(),
        ),
        (500, "<html>oops</html>".into()),
        (200, "<html>ok</html>".into()),
    ]);
    let slack = RestSlack::at(token(Ok(Some(TOKEN))), &server.url);
    let mut failures: Vec<String> = (0..6)
        .map(|_| slack.call("auth.test", &[]).unwrap_err().to_string())
        .collect();
    assert_eq!(
        failures,
        [
            "Slack answered auth.test: invalid_auth <redacted>",
            "Slack answered auth.test: missing_scope (needs channels:read)",
            "Slack answered auth.test: no details",
            "Slack is rate limiting auth.test",
            "Slack answered auth.test with 500 Internal Server Error",
            "Slack answered auth.test with 200 OK",
        ]
    );
    let unreachable = RestSlack::at(token(Ok(Some(TOKEN))), "http://127.0.0.1:9");
    let failure = unreachable.call("auth.test", &[]).unwrap_err().to_string();
    assert!(
        failure.starts_with("Slack could not be reached: "),
        "{failure}"
    );
    failures.push(failure);
    let invalid = RestSlack::at(token(Ok(Some(TOKEN))), "not a url");
    let failure = invalid.call("auth.test", &[]).unwrap_err().to_string();
    assert!(
        failure.starts_with("Slack could not be reached: "),
        "{failure}"
    );
    let missing = "No Slack token is saved; add one in Settings > Integrations > Slack";
    for (saved, expected) in [
        (Ok(None), missing),
        (Ok(Some("  ")), missing),
        (
            Err("Failed to read from keychain: denied"),
            "Failed to read from keychain: denied",
        ),
    ] {
        let slack = RestSlack::at(token(saved), "http://127.0.0.1:9");
        assert_eq!(
            slack.call("auth.test", &[]).unwrap_err().to_string(),
            expected
        );
    }
    for failure in &failures {
        assert!(!failure.contains(TOKEN));
    }
}

#[test]
fn a_rate_limited_method_is_not_called_again_with_that_token_until_slack_allows_it() {
    let ok = || json!({ "ok": true }).to_string();
    let server = serve_with_headers(vec![
        (429, "Retry-After: 0\r\n", String::new()),
        (429, "Retry-After: 3000\r\n", String::new()),
        (200, "", ok()),
        (200, "", ok()),
    ]);
    let saved = Arc::new(Mutex::new(TOKEN));
    let read = saved.clone();
    let slack = RestSlack::at(
        Arc::new(move || Ok(Some(read.lock().unwrap().to_string()))),
        &server.url,
    );
    let history = || slack.call("conversations.history", &[]);

    let first = history().unwrap_err().to_string();
    assert_eq!(
        first,
        "Slack is rate limiting conversations.history for 0 s"
    );
    let second = history().unwrap_err().to_string();
    assert_eq!(
        second,
        "Slack is rate limiting conversations.history for 3000 s"
    );
    let waiting = history().unwrap_err();
    assert!(waiting.retry_after.is_some());
    assert_eq!(server.requests.lock().unwrap().len(), 2);

    slack.call("conversations.info", &[]).unwrap();
    *saved.lock().unwrap() = "xoxp-other";
    history().unwrap();
    assert_eq!(slack.token().as_deref(), Some("xoxp-other"));
}

#[test]
fn a_token_slack_rejects_is_told_apart() {
    let revoked = json!({ "ok": false, "error": "token_revoked" }).to_string();
    let server = serve(vec![(200, revoked)]);
    let slack = RestSlack::at(token(Ok(Some(TOKEN))), &server.url);

    assert_eq!(
        slack.call("auth.test", &[]).unwrap_err(),
        rejected("Slack answered auth.test: token_revoked")
    );
}

pub(super) struct MemoryItem(pub(super) Mutex<Result<Option<String>, String>>);

impl SecretItem for MemoryItem {
    fn read(&self) -> Result<Option<String>, String> {
        self.0.lock().unwrap().clone()
    }

    fn write(&self, value: Option<&str>) -> Result<(), String> {
        *self.0.lock().unwrap() = Ok(value.map(String::from));
        Ok(())
    }
}

#[test]
fn the_token_is_saved_once_slack_accepts_it_and_never_read_back() {
    let account = json!({ "ok": true, "url": "https://acme.slack.com/", "team": "Acme", "user": "ada", "user_id": ME });
    let server = serve(vec![
        (
            200,
            json!({ "ok": false, "error": "invalid_auth" }).to_string(),
        ),
        (200, account.to_string()),
        (200, account.to_string()),
    ]);
    let item = Arc::new(MemoryItem(Mutex::new(Ok(None))));
    let app = mock_builder()
        .manage(SlackToken::at(item.clone(), &server.url))
        .build(mock_context(noop_assets()))
        .unwrap();
    let state = || app.state::<SlackToken>();

    assert_eq!(
        tauri::async_runtime::block_on(slack_account(state())),
        Ok(None)
    );
    assert_eq!(
        tauri::async_runtime::block_on(slack_token_save(state(), "xoxb-bot".into())),
        Err("Paste the User OAuth Token, which starts with xoxp-".into())
    );
    assert_eq!(
        tauri::async_runtime::block_on(slack_token_save(state(), TOKEN.into())),
        Err("Slack answered auth.test: invalid_auth".into())
    );
    assert_eq!(item.read(), Ok(None));
    let connected = SlackAccount {
        url: "https://acme.slack.com/".into(),
        team: "Acme".into(),
        user: "ada".into(),
        user_id: ME.into(),
    };
    assert_eq!(
        tauri::async_runtime::block_on(slack_token_save(state(), format!("  {TOKEN}\n"))),
        Ok(connected.clone())
    );
    assert_eq!(item.read(), Ok(Some(TOKEN.to_string())));
    assert_eq!(
        tauri::async_runtime::block_on(slack_account(state())),
        Ok(Some(connected))
    );
    let requests = server.requests.lock().unwrap().clone();
    assert!(requests
        .iter()
        .all(|head| head.contains(&format!("bearer {TOKEN}"))));

    slack_token_remove(state()).unwrap();
    assert_eq!(item.read(), Ok(None));
    *item.0.lock().unwrap() = Ok(Some(" ".into()));
    assert_eq!(state().read(), Ok(None));
    *item.0.lock().unwrap() = Err("Failed to read from keychain: denied".into());
    assert_eq!(
        tauri::async_runtime::block_on(slack_account(state())),
        Err("Failed to read from keychain: denied".into())
    );
}

#[test]
fn tokens_are_checked_with_slack_itself() {
    let token = SlackToken::new(Arc::new(MemoryItem(Mutex::new(Ok(None)))));
    assert_eq!(token.root, "https://slack.com/api");
    let missing = token.check().unwrap_err();
    assert_eq!(missing.failure, ServiceFailure::Unauthenticated);
}

#[test]
fn accounts_need_a_user() {
    let slack = Arc::new(FakeSlack::default());
    slack.answer("auth.test", Ok(json!({ "ok": true, "team": "Acme" })));
    assert_eq!(
        SlackReader::new(slack).account().unwrap_err().to_string(),
        "Slack answered auth.test without a user"
    );
}

fn mentioned_cursor(since: &str) -> SlackCursor {
    SlackCursor {
        mentions: Some(since.into()),
        ..SlackCursor::default()
    }
}

fn found(channel: &str, message: Value) -> Value {
    let mut found = message;
    found["channel"] = json!({ "id": channel, "name": "random" });
    found
}

fn search(slack: &FakeSlack, page: u64, pages: u64, matches: Value) {
    slack.answer(
        &format!("search.messages {page}"),
        Ok(json!({ "ok": true, "messages": { "matches": matches, "paging": { "page": page, "pages": pages } } })),
    );
}

fn search_call(page: u64) -> String {
    format!("search.messages query=<@{ME}>&sort=timestamp&sort_dir=desc&count=100&page={page}")
}

const MENTIONED: &str = "trigger:
  event:
    - { source: slack, type: message.mentioned }
";

#[test]
fn mentions_anywhere_after_the_cursor_fire_once() {
    let mut harness = Harness::new();
    harness.scratch.define("mentioned", MENTIONED);
    harness.scratch.set_state("mentioned", true, None);

    assert_eq!(harness.poll(0), Vec::new());
    assert_eq!(harness.slack.asked(), ["auth.test"]);
    assert_eq!(
        harness.scratch.cursor("mentioned"),
        Some(mentioned_cursor(&ts(0)))
    );

    let mut in_thread = found("C0007", message(40, "UBOB", "<@UME> can you look?"));
    in_thread["permalink"] = json!(format!(
        "https://acme.slack.com/archives/C0007/p1?thread_ts={}&cid=C0007",
        ts(10)
    ));
    in_thread["username"] = json!("bob");
    let mut bot = found("C0008", message(30, "", ""));
    bot["bot_id"] = json!("B0009");
    bot["username"] = json!("deployer");
    search(
        &harness.slack,
        1,
        1,
        json!([
            found("C0007", message(50, ME, "note to self <@UME>")),
            in_thread,
            bot,
            found("C0007", message(-10, "UBOB", "<@UME> before the cursor")),
        ]),
    );

    assert_eq!(
        harness.keys(60),
        [
            format!("slack:C0008:{}:message", ts(30)),
            format!("slack:C0007:{}:message", ts(40)),
        ]
    );
    let asked = harness.slack.asked();
    assert_eq!(asked[0], search_call(1));
    let payloads = harness.executed();
    assert_eq!(payloads[0]["type"], "message.mentioned");
    assert_eq!(
        payloads[0]["message"]["author"],
        json!({ "user": null, "botId": "B0009", "botName": "deployer" })
    );
    assert_eq!(
        payloads[1]["message"]["author"],
        json!({ "user": "UBOB", "botId": null, "botName": null })
    );
    assert_eq!(payloads[1]["message"]["threadTs"], ts(10));
    assert_eq!(
        payloads[1]["concurrencyKey"],
        format!("slack:C0007:{}", ts(10))
    );
    assert_eq!(
        payloads[1]["channel"],
        json!({ "id": "C0007", "name": "general" })
    );
    assert_eq!(
        harness.scratch.cursor("mentioned"),
        Some(mentioned_cursor(&ts(0)))
    );

    let again = harness.poll(120);
    assert!(again.iter().all(|(_, _, deduped, _)| *deduped));
    harness.poll(960);
    assert_eq!(
        harness.scratch.cursor("mentioned"),
        Some(mentioned_cursor(&ts(60)))
    );
}

#[test]
fn a_mention_in_a_followed_channel_fires_once() {
    let mut harness = Harness::new();
    harness.scratch.define(
        "both",
        "trigger:
  event:
    - { source: slack, type: message.posted, where: { channel: C0001 } }
    - { source: slack, type: message.mentioned }
",
    );
    let mut cursor = channels(&[("C0001", &ts(0))]);
    cursor.mentions = Some(ts(0));
    harness.scratch.set_state("both", true, Some(cursor));
    let mention = message(20, "UBOB", "<@UME> ping");
    harness.messages("conversations.history C0001", json!([mention]));
    search(&harness.slack, 1, 1, json!([found("C0001", mention)]));

    let fired = harness.poll(60);
    assert_eq!(fired.len(), 2);
    let fresh: Vec<_> = fired
        .iter()
        .filter(|(_, _, deduped, _)| !deduped)
        .map(|(_, key, _, _)| key.clone())
        .collect();
    assert_eq!(fresh, [format!("slack:C0001:{}:message", ts(20))]);
    assert_eq!(harness.executed().len(), 1);
}

#[test]
fn mentions_match_channel_and_author_outside_shared_channels() {
    let mut harness = Harness::new();
    harness.scratch.define(
        "filtered",
        "trigger:
  event:
    - { source: slack, type: message.mentioned, where: { channel: C0002, author: UBOB } }
    - { source: slack, type: message.mentioned, where: { channel: C0003 } }
    - { source: slack, type: message.mentioned, where: { channel: C0004, text: DEPLOY } }
",
    );
    harness
        .scratch
        .set_state("filtered", true, Some(mentioned_cursor(&ts(0))));
    harness.slack.answer(
        "conversations.info C0003",
        Ok(json!({ "ok": true, "channel": { "name": "partners", "is_ext_shared": true } })),
    );
    search(
        &harness.slack,
        1,
        1,
        json!([
            found("C0004", message(50, "UEVE", "<@UME> can you deploy?")),
            found("C0004", message(45, "UEVE", "<@UME> unrelated")),
            found("C0003", message(40, "UEVE", "<@UME> from a partner")),
            found("C0002", message(30, "UEVE", "<@UME> from eve")),
            found("C0002", message(20, "UBOB", "<@UME> from bob")),
            found("C0001", message(10, "UBOB", "<@UME> elsewhere")),
        ]),
    );

    assert_eq!(
        harness.keys(60),
        [
            format!("slack:C0002:{}:message", ts(20)),
            format!("slack:C0004:{}:message", ts(50)),
        ]
    );
    let info: Vec<_> = harness
        .slack
        .asked()
        .into_iter()
        .filter(|call| call.starts_with("conversations.info"))
        .collect();
    assert_eq!(
        info,
        [
            "conversations.info channel=C0002",
            "conversations.info channel=C0003",
            "conversations.info channel=C0004"
        ]
    );
}

#[test]
fn mentions_are_searched_until_the_cursor_or_a_few_pages() {
    let slack = Arc::new(FakeSlack::default());
    let mut threaded = found("C0001", reply(30, 5, "UBOB", "a"));
    threaded["permalink"] = json!("https://acme.slack.com/archives/C0001/p1?thread_ts=2.000002");
    search(&slack, 1, 3, json!([threaded]));
    search(
        &slack,
        2,
        3,
        json!([
            found("C0001", message(20, "UBOB", "b")),
            found("C0001", message(-10, "UBOB", "c"))
        ]),
    );
    let reader = SlackReader::new(slack.clone());
    let mentions = reader.mentions(ME, &ts(0)).unwrap();
    assert_eq!(mentions.len(), 3);
    assert_eq!(mentions[0].message.thread_ts, Some(ts(5)));
    assert_eq!(slack.asked(), [search_call(1), search_call(2)]);

    for page in 1..=6 {
        search(
            &slack,
            page,
            9,
            json!([found("C0001", message(100 - page as i64, "UBOB", "x"))]),
        );
    }
    assert_eq!(reader.mentions(ME, &ts(0)).unwrap().len(), 5);

    let slack = Arc::new(FakeSlack::default());
    let reader = SlackReader::new(slack.clone());
    assert_eq!(reader.mentions(ME, &ts(0)).unwrap(), Vec::new());
    slack.answer(
        "search.messages 1",
        Ok(json!({ "ok": true, "messages": { "matches": [{}] } })),
    );
    assert!(reader.mentions(ME, &ts(0)).is_err());
}

#[test]
fn mentions_catch_up_a_day_back_and_back_off_on_failures() {
    let mut harness = Harness::new();
    harness.scratch.define("mentioned", MENTIONED);
    harness.scratch.set_state(
        "mentioned",
        true,
        Some(mentioned_cursor(&ts(-3 * 24 * 3600))),
    );
    search(
        &harness.slack,
        1,
        1,
        json!([
            found("C0001", message(-3600, "UBOB", "<@UME> while closed")),
            found("C0001", message(-2 * 24 * 3600, "UBOB", "<@UME> too old")),
        ]),
    );

    assert_eq!(
        harness.keys(0),
        [format!("slack:C0001:{}:message", ts(-3600))]
    );
    assert_eq!(
        harness.scratch.cursor("mentioned"),
        Some(mentioned_cursor(&ts(-900)))
    );

    harness.slack.answer(
        "search.messages 1",
        Err("Slack is rate limiting search.messages".into()),
    );
    harness.poll(60);
    harness.slack.asked();
    harness.poll(120);
    assert_eq!(harness.slack.asked(), Vec::<String>::new());
    harness.poll(180);
    assert_eq!(harness.slack.asked(), [search_call(1)]);
}

#[test]
fn a_refused_call_tells_its_kind() {
    let cases = [
        ("token_revoked", ServiceFailure::Unauthenticated),
        ("missing_scope", ServiceFailure::NoAccess),
        ("internal_error", ServiceFailure::Transient),
        ("invalid_arguments", ServiceFailure::Other),
    ];
    let answers = cases
        .iter()
        .map(|(error, _)| (200, json!({ "ok": false, "error": error }).to_string()))
        .collect();
    let server = serve(answers);
    let slack = RestSlack::at(token(Ok(Some(TOKEN))), &server.url);
    for (code, failure) in cases {
        let error = slack.call("auth.test", &[]).unwrap_err();
        assert_eq!(error.service, Some(Service::Slack));
        assert_eq!(error.failure, failure, "{code}");
    }
}
