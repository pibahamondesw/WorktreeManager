use super::*;

const DIRECT: &str = "trigger:
  event:
    - { source: slack, type: message.posted, where: { channel: D0001 } }
";

/// The changes of whether the app's events are off, as told to the listener.
fn told(harness: &Harness) -> Arc<Mutex<Vec<bool>>> {
    let told = Arc::new(Mutex::new(Vec::new()));
    let record = told.clone();
    harness
        .socket
        .on_events_off(move |off| record.lock().unwrap().push(off));
    told
}

fn following_a_direct_message(channel: &str) -> Harness {
    let harness = Harness::new();
    harness
        .scratch
        .define("follower", &DIRECT.replace("D0001", channel));
    harness
        .scratch
        .set_state("follower", true, Some(channels(&[(channel, &ts(0))])));
    harness.slack.answer(
        "conversations.info D0001",
        Ok(json!({ "ok": true, "channel": { "is_im": true } })),
    );
    harness.slack.answer(
        "conversations.info G0001",
        Ok(json!({ "ok": true, "channel": { "name": "mpdm-ada--bob", "is_mpim": true } })),
    );
    harness
}

#[test]
fn a_direct_message_the_open_socket_missed_turns_the_events_off_until_one_arrives() {
    let mut harness = following_a_direct_message("D0001");
    let told = told(&harness);
    harness.socket.opened(Some(at(-600)));
    harness.messages(
        "conversations.history D0001",
        json!([message(100, "UBOB", "Are you there?")]),
    );

    assert_eq!(harness.keys(200).len(), 1);
    assert!(!harness.socket.events_off());
    harness.poll(260);
    assert!(harness.socket.events_off());

    harness.socket.heard(at(300));
    assert!(!harness.socket.events_off());
    assert_eq!(*told.lock().unwrap(), [true, false]);
}

#[test]
fn a_group_message_the_open_socket_missed_turns_the_events_off() {
    let mut harness = following_a_direct_message("G0001");
    harness.socket.opened(Some(at(-600)));
    harness.messages(
        "conversations.history G0001",
        json!([message(100, "UBOB", "Are you there?")]),
    );

    assert_eq!(harness.keys(200).len(), 1);
    harness.poll(260);
    assert!(harness.socket.events_off());
}

#[test]
fn a_direct_message_whose_delivery_arrives_after_the_poll_is_no_miss() {
    let mut harness = following_a_direct_message("D0001");
    harness.socket.opened(Some(at(-600)));
    harness.messages(
        "conversations.history D0001",
        json!([message(100, "UBOB", "Are you there?")]),
    );

    assert_eq!(harness.keys(100).len(), 1);
    harness.socket.heard(at(101));
    harness.poll(160);
    assert!(!harness.socket.events_off());
}

#[test]
fn silence_alone_does_not_turn_the_events_off() {
    let mut harness = following_a_direct_message("D0001");
    harness.socket.opened(Some(at(-600)));

    for minute in 1..=180 {
        harness.poll(minute * 60);
    }

    assert!(!harness.socket.events_off());
}

#[test]
fn channel_messages_never_turn_the_events_off() {
    let mut harness = Harness::new();
    harness.scratch.define("follower", FOLLOWER);
    harness
        .scratch
        .set_state("follower", true, Some(channels(&[("C0001", &ts(0))])));
    harness.socket.opened(Some(at(-600)));
    harness.messages(
        "conversations.history C0001",
        json!([message(100, "UBOB", "Is the build red?")]),
    );

    assert_eq!(harness.keys(200).len(), 1);
    harness.poll(260);
    assert!(!harness.socket.events_off());
}

#[test]
fn a_direct_message_from_before_the_socket_opened_is_no_miss() {
    let mut harness = following_a_direct_message("D0001");
    harness.socket.opened(Some(at(60)));
    harness.messages(
        "conversations.history D0001",
        json!([message(100, "UBOB", "Sent while it reconnected")]),
    );

    assert_eq!(harness.keys(200).len(), 1);
    harness.poll(260);
    assert!(!harness.socket.events_off());
}

#[test]
fn a_direct_message_followed_by_another_event_is_no_miss() {
    let mut harness = following_a_direct_message("D0001");
    harness.socket.opened(Some(at(-600)));
    harness.socket.heard(at(90));
    harness.messages(
        "conversations.history D0001",
        json!([message(100, "UBOB", "Brought to another computer")]),
    );

    assert_eq!(harness.keys(200).len(), 1);
    harness.poll(260);
    assert!(!harness.socket.events_off());
}

#[test]
fn a_direct_message_the_socket_brought_is_no_miss() {
    let mut harness = following_a_direct_message("D0001");
    harness.socket.opened(Some(at(-600)));
    let mut pushed = message(100, "UBOB", "Are you there?");
    pushed["channel"] = json!("D0001");
    assert_eq!(harness.receive(101, pushed).len(), 1);
    harness.messages(
        "conversations.history D0001",
        json!([message(100, "UBOB", "Are you there?")]),
    );

    assert_eq!(harness.keys(200), Vec::<String>::new());
    harness.poll(260);
    assert!(!harness.socket.events_off());
}

fn reacted_with(emoji: &str, seconds: i64) -> Value {
    reacted("C0001", seconds, json!([{ "name": emoji, "users": [ME] }]))
}

fn reacting() -> Harness {
    let harness = Harness::new();
    harness.scratch.define("reactor", REACTOR);
    harness.scratch.set_state("reactor", true, Some(seen(&[])));
    harness.socket.opened(Some(at(-600)));
    harness
}

#[test]
fn a_reaction_since_the_last_poll_the_open_socket_missed_turns_the_events_off() {
    let mut harness = reacting();
    harness.reactions(json!([reacted_with("robot_face", -100)]));
    assert_eq!(harness.keys(0).len(), 1);
    assert!(!harness.socket.events_off());

    harness.reactions(json!([
        reacted_with("robot_face", -50),
        reacted_with("robot_face", -100)
    ]));
    assert_eq!(harness.keys(60).len(), 1);
    harness.poll(120);
    assert!(harness.socket.events_off());
}

#[test]
fn a_reaction_unseen_by_an_automation_missing_from_the_last_poll_is_no_miss() {
    let mut harness = reacting();
    harness.reactions(json!([reacted_with("robot_face", -50)]));
    assert_eq!(harness.keys(0).len(), 1);
    harness.scratch.define("late", REACTOR);
    harness.scratch.set_state("late", true, Some(seen(&[])));

    assert_eq!(harness.keys(60).len(), 1);
    harness.poll(120);
    assert!(!harness.socket.events_off());
}

#[test]
fn a_reaction_with_events_arriving_since_the_last_poll_is_no_miss() {
    let mut harness = reacting();
    assert_eq!(harness.keys(0), Vec::<String>::new());
    harness.socket.heard(at(30));

    harness.reactions(json!([reacted_with("robot_face", -50)]));
    assert_eq!(harness.keys(60).len(), 1);
    harness.poll(120);
    assert!(!harness.socket.events_off());
}
