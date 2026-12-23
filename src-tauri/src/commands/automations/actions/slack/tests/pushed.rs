use super::*;
use crate::commands::automations::actions::slack::token::{
    slack_app_token_remove, slack_app_token_save, slack_app_token_saved, slack_events_off,
};

fn pushed(seconds: i64, channel: &str, user: &str, text: &str) -> Value {
    let mut pushed = message(seconds, user, text);
    pushed["channel"] = json!(channel);
    pushed["channel_type"] = json!("channel");
    pushed
}

fn reaction(user: &str, emoji: &str, channel: &str, seconds: i64) -> Value {
    json!({
        "type": "reaction_added",
        "user": user,
        "reaction": emoji,
        "item": { "type": "message", "channel": channel, "ts": ts(seconds) },
        "item_user": "UCAROL",
        "event_ts": ts(0),
    })
}

fn fired(automation: &str, key: String) -> (String, String, bool, Option<SkipReason>) {
    (automation.to_string(), key, false, None)
}

#[test]
fn pushed_messages_fire_at_once_and_polling_them_again_fires_nothing_new() {
    let mut harness = Harness::new();
    harness.scratch.define("follower", FOLLOWER);
    harness
        .scratch
        .set_state("follower", true, Some(channels(&[("C0001", &ts(0))])));
    let key = format!("slack:C0001:{}:message", ts(20));

    assert_eq!(
        harness.receive(30, pushed(20, "C0001", "UBOB", "Is the build red?")),
        [fired("follower", key.clone())]
    );
    assert_eq!(
        harness.slack.asked(),
        ["auth.test", "conversations.info channel=C0001"]
    );
    let payload = &harness.executed()[0];
    assert_eq!(payload["type"], "message.posted");
    assert_eq!(
        payload["channel"],
        json!({ "id": "C0001", "name": "general" })
    );
    assert_eq!(
        payload["message"]["permalink"],
        format!(
            "https://acme.slack.com/archives/C0001/p{}",
            ts(20).replace('.', "")
        )
    );

    harness.messages(
        "conversations.history C0001",
        json!([message(20, "UBOB", "Is the build red?")]),
    );
    assert_eq!(
        harness.poll(60),
        [("follower".to_string(), key, true, None)]
    );
    assert_eq!(harness.executed(), Vec::<Value>::new());
    harness.slack.asked();

    let reply = pushed(70, "C0001", "UBOB", "In a thread");
    let mut reply = reply;
    reply["thread_ts"] = json!(ts(20));
    assert_eq!(harness.receive(80, reply), Vec::new());
    assert_eq!(harness.slack.asked(), Vec::<String>::new());
}

#[test]
fn pushed_messages_that_mention_the_owner_fire_mention_triggers() {
    let mut harness = Harness::new();
    harness.scratch.define("mentioned", MENTIONED);
    harness.scratch.set_state("mentioned", true, None);
    let mut attached = pushed(20, "C0009", "UBOB", "");
    attached["attachments"] = json!([{ "text": format!("cc <@{ME}>") }]);
    let mut edited = pushed(30, "C0009", "UBOB", &format!("<@{ME}> edited"));
    edited["subtype"] = json!("message_changed");

    assert_eq!(
        harness.receive(
            15,
            pushed(10, "C0009", "UBOB", &format!("<@{ME}> can you look?"))
        ),
        [fired(
            "mentioned",
            format!("slack:C0009:{}:message", ts(10))
        )]
    );
    assert_eq!(
        harness.receive(25, attached),
        [fired(
            "mentioned",
            format!("slack:C0009:{}:message", ts(20))
        )]
    );
    assert_eq!(harness.executed()[0]["type"], "message.mentioned");
    harness.slack.asked();
    for ignored in [
        pushed(40, "C0009", "UBOB", "No mention"),
        pushed(50, "C0009", ME, &format!("<@{ME}> note to self")),
        edited,
    ] {
        assert_eq!(harness.receive(60, ignored), Vec::new());
    }
    assert_eq!(harness.slack.asked(), Vec::<String>::new());
}

const REACTED_BY: &str = "trigger:
  event:
    - { source: slack, type: reaction.added, where: { emoji: eyes, user: any } }
";

#[test]
fn reactions_of_anyone_fire_with_the_message_they_react_to() {
    let mut harness = Harness::new();
    harness.scratch.define("anyone", REACTED_BY);
    harness.scratch.define(
        "bob",
        &REACTED_BY.replace("user: any", "user: UBOB, channel: C0001"),
    );
    harness
        .scratch
        .define("owner", &REACTED_BY.replace("user: any", "user: me"));
    for name in ["anyone", "bob", "owner"] {
        harness.scratch.set_state(name, true, None);
    }
    harness.messages(
        "conversations.history C0001",
        json!([message(-100, "UCAROL", "Please review")]),
    );
    let key = format!("slack:C0001:{}:reaction:eyes:UBOB", ts(-100));

    assert_eq!(
        harness.receive(0, reaction("UBOB", "eyes", "C0001", -100)),
        [fired("anyone", key.clone()), fired("bob", key)]
    );
    let payload = &harness.executed()[0];
    assert_eq!(payload["type"], "reaction.added");
    assert_eq!(
        payload["reaction"],
        json!({ "emoji": "eyes", "user": "UBOB" })
    );
    assert_eq!(payload["message"]["text"], "Please review");
    assert_eq!(payload["message"]["author"]["user"], "UCAROL");
    assert_eq!(
        harness.slack.asked(),
        [
            "auth.test".to_string(),
            format!(
                "conversations.history channel=C0001&latest={0}&oldest={0}&inclusive=true&limit=200",
                ts(-100)
            ),
            "conversations.info channel=C0001".to_string(),
        ]
    );

    harness.messages(
        &format!("conversations.replies C0001 {}", ts(-50)),
        json!([
            message(-90, "UCAROL", "Parent"),
            reply(-50, -90, "UCAROL", "Reply")
        ]),
    );
    assert_eq!(
        harness.receive(10, reaction("UEVE", "eyes", "C0001", -50)),
        [fired(
            "anyone",
            format!("slack:C0001:{}:reaction:eyes:UEVE", ts(-50))
        )]
    );
    assert_eq!(harness.executed()[0]["message"]["text"], "Reply");
    assert!(harness.slack.asked().contains(&format!(
        "conversations.replies channel=C0001&ts={0}&oldest={0}&inclusive=true&limit=200",
        ts(-50)
    )));

    let mut file = reaction("UBOB", "eyes", "C0001", -100);
    file["item"] = json!({ "type": "file", "file": "F1" });
    for ignored in [reaction("UBOB", "tada", "C0001", -100), file] {
        assert_eq!(harness.receive(20, ignored), Vec::new());
    }
    assert_eq!(harness.slack.asked(), Vec::<String>::new());
}

#[test]
fn reactions_to_messages_slack_cannot_find_are_skipped() {
    let mut harness = Harness::new();
    harness.scratch.define("anyone", REACTED_BY);
    harness.scratch.set_state("anyone", true, None);
    harness.slack.answer(
        "conversations.history C0001",
        Err("Slack answered conversations.history: not_in_channel".into()),
    );

    assert_eq!(
        harness.receive(0, reaction("UBOB", "eyes", "C0001", -100)),
        Vec::new()
    );
    harness.slack.answer(
        "conversations.history C0002",
        Ok(json!({ "ok": true, "messages": [] })),
    );
    assert_eq!(
        harness.receive(0, reaction("UBOB", "eyes", "C0002", -100)),
        Vec::new()
    );
    assert!(harness
        .slack
        .asked()
        .iter()
        .any(|call| call.starts_with("conversations.replies channel=C0002")));
}

#[test]
fn reactions_only_paused_automations_match_read_nothing() {
    let mut harness = Harness::new();
    harness.scratch.define("paused", REACTED_BY);
    harness.scratch.set_state("paused", false, None);

    assert_eq!(
        harness.receive(0, reaction("UBOB", "eyes", "C0001", -100)),
        Vec::new()
    );
    assert_eq!(harness.slack.asked(), ["auth.test"]);
}

#[test]
fn the_owners_reaction_pushed_and_polled_fires_once() {
    let mut harness = Harness::new();
    harness.scratch.define("reactor", REACTOR);
    harness.scratch.set_state("reactor", true, Some(seen(&[])));
    harness.messages(
        "conversations.history C0001",
        json!([message(-100, "UBOB", "Can someone look?")]),
    );
    let key = format!("slack:C0001:{}:reaction:robot_face:UME", ts(-100));

    assert_eq!(
        harness.receive(0, reaction(ME, "robot_face", "C0001", -100)),
        [fired("reactor", key.clone())]
    );
    harness.reactions(json!([reacted(
        "C0001",
        -100,
        json!([{ "name": "robot_face", "users": [ME] }])
    )]));
    assert_eq!(harness.poll(60), [("reactor".to_string(), key, true, None)]);
}

#[test]
fn pushed_events_wait_until_slack_tells_whose_the_token_is() {
    let mut harness = Harness::new();
    harness.scratch.define("follower", FOLLOWER);
    harness.scratch.set_state("follower", true, None);
    harness.slack.answer(
        "auth.test",
        Err("Slack answered auth.test: invalid_auth".into()),
    );
    let event = || pushed(0, "C0001", "UBOB", "hi");

    assert_eq!(harness.receive(0, event()), Vec::new());
    assert_eq!(harness.slack.asked(), ["auth.test"]);
    assert_eq!(harness.receive(30, event()), Vec::new());
    assert_eq!(harness.slack.asked(), Vec::<String>::new());
    harness.slack.answer(
        "auth.test",
        Ok(json!({ "ok": true, "url": "https://acme.slack.com/", "user_id": ME })),
    );
    assert_eq!(harness.receive(61, event()).len(), 1);
    assert_eq!(harness.slack.asked()[0], "auth.test");
    assert_eq!(
        harness
            .receive(3700, pushed(1, "C0001", "UBOB", "hi"))
            .len(),
        1
    );
    assert_eq!(harness.slack.asked()[0], "auth.test");
}

#[test]
fn pushed_events_skip_shared_and_unknown_channels_and_other_events() {
    let mut harness = Harness::new();
    harness.scratch.define("follower", FOLLOWER);
    harness.scratch.define(
        "other",
        &FOLLOWER.replace("C0001", "C0002").replace("message.posted", "message.posted, where: { channel: C0003 } }\n    - { source: slack, type: message.posted"),
    );
    harness.scratch.set_state("follower", true, None);
    harness.scratch.set_state("other", true, None);
    harness.slack.answer(
        "conversations.info C0001",
        Ok(json!({ "ok": true, "channel": { "name": "partners", "is_ext_shared": true } })),
    );
    harness.slack.answer(
        "conversations.info C0002",
        Err("Slack answered conversations.info: channel_not_found".into()),
    );
    let mut without_channel = pushed(0, "C0001", "UBOB", "hi");
    without_channel["channel"] = Value::Null;

    for ignored in [
        pushed(0, "C0001", "UBOB", "hi"),
        pushed(0, "C0002", "UBOB", "hi"),
        without_channel,
        json!({ "type": "channel_created" }),
    ] {
        assert_eq!(harness.receive(0, ignored), Vec::new());
    }
}

#[test]
fn nothing_is_asked_without_slack_triggers() {
    let mut harness = Harness::new();
    assert_eq!(
        harness.receive(0, pushed(0, "C0001", "UBOB", "hi")),
        Vec::new()
    );
    assert_eq!(harness.slack.asked(), Vec::<String>::new());
}

#[test]
fn only_reactions_poll_slower_while_the_socket_brings_events() {
    let mut harness = Harness::new();
    harness.scratch.define("follower", FOLLOWER);
    harness.scratch.define("reactor", REACTOR);
    harness
        .scratch
        .set_state("follower", true, Some(channels(&[("C0001", &ts(0))])));
    harness.scratch.set_state("reactor", true, Some(seen(&[])));
    let polled = |harness: &Harness| {
        let asked = harness.slack.asked();
        let read = |method: &str| asked.iter().any(|call| call.starts_with(method));
        (read("conversations.history"), read("reactions.list"))
    };

    assert!(!harness.socket.wanted());
    harness.poll(0);
    assert!(harness.socket.wanted());
    assert_eq!(polled(&harness), (true, true));
    harness.socket.set_live(true);
    harness.poll(60);
    assert_eq!(polled(&harness), (true, false));
    harness.poll(899);
    assert_eq!(polled(&harness), (true, false));
    harness.poll(960);
    assert_eq!(polled(&harness), (true, true));
    harness.socket.set_live(false);
    harness.poll(1020);
    assert_eq!(polled(&harness), (true, true));

    harness.scratch.set_state("follower", false, None);
    harness.scratch.set_state("reactor", false, None);
    harness.poll(1080);
    assert!(!harness.socket.wanted());
}

#[test]
fn the_app_token_is_saved_once_slack_opens_a_socket_with_it() {
    let server = serve(vec![
        (
            200,
            json!({ "ok": false, "error": "invalid_auth" }).to_string(),
        ),
        (
            200,
            json!({ "ok": true, "url": "wss://wss.slack.test/link" }).to_string(),
        ),
    ]);
    let item = Arc::new(MemoryItem(Mutex::new(Ok(None))));
    let socket = Arc::new(SocketState::default());
    let app = mock_builder()
        .manage(SlackAppToken::at(item.clone(), socket.clone(), &server.url))
        .build(mock_context(noop_assets()))
        .unwrap();
    let state = || app.state::<SlackAppToken>();
    let save =
        |value: &str| tauri::async_runtime::block_on(slack_app_token_save(state(), value.into()));

    assert_eq!(slack_app_token_saved(state()), Ok(false));
    assert_eq!(
        save(TOKEN),
        Err("Paste the App-Level Token, which starts with xapp-".into())
    );
    assert_eq!(
        save(APP_TOKEN),
        Err("Slack answered apps.connections.open: invalid_auth".into())
    );
    assert_eq!(item.read(), Ok(None));
    assert_eq!(socket.token_version(), 0);
    assert_eq!(save(&format!("  {APP_TOKEN}\n")), Ok(()));
    assert_eq!(item.read(), Ok(Some(APP_TOKEN.to_string())));
    assert_eq!(slack_app_token_saved(state()), Ok(true));
    assert_eq!(state().read(), Ok(Some(APP_TOKEN.to_string())));
    assert_eq!(socket.token_version(), 1);
    assert!(server
        .requests
        .lock()
        .unwrap()
        .iter()
        .all(|head| head.starts_with("post ") && head.contains(&format!("bearer {APP_TOKEN}"))));

    socket.suspect(at(0));
    socket.confirm_missed();
    assert!(slack_events_off(state()));
    slack_app_token_remove(state()).unwrap();
    assert_eq!(item.read(), Ok(None));
    assert_eq!(socket.token_version(), 2);
    assert!(!slack_events_off(state()));
    *item.0.lock().unwrap() = Err("Failed to read from keychain: denied".into());
    assert_eq!(
        slack_app_token_saved(state()),
        Err("Failed to read from keychain: denied".into())
    );
    let token = SlackAppToken::new(Arc::new(MemoryItem(Mutex::new(Ok(None)))), socket.clone());
    assert_eq!(token.root, "https://slack.com/api");
    assert!(Arc::ptr_eq(&token.state(), &socket));
}
