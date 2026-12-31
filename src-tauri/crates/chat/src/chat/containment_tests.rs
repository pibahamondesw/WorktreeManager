use super::containment::{locked, message_type};
use super::test_support::insert_live_session;
use super::tests::{spawn, Echo};
use super::*;

const PATIENCE: Duration = Duration::from_secs(60);

fn break_provider(session: &ChatSession) {
    session.shared.lock().unwrap().provider = Box::new(Echo { broken: true });
}

fn agent_stopped(session: &ChatSession) -> bool {
    locked(&session.process).is_none()
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "never saw that {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn poison(session: &ChatSession) {
    let shared = session.shared.clone();
    let holder = thread::spawn(move || {
        let _held = shared.lock().unwrap();
        panic!("broke while holding the session");
    });
    assert!(holder.join().is_err());
}

fn registered(registry: &ChatRegistry, task: &str) -> ChatSession {
    registry.primary_session(task, "claude").unwrap()
}

#[test]
fn a_panic_reading_the_output_fails_the_chat_once_and_stops_its_agent() {
    let statuses = Arc::new(Mutex::new(Vec::new()));
    let session = spawn("cat; sleep 60", Arc::default(), statuses.clone());
    session.send("one", &[]).unwrap();
    wait_until("the reply arrived", || {
        !session.shared.lock().unwrap().snapshot.items.is_empty()
    });

    break_provider(&session);
    session.send("two", &[]).unwrap();
    wait_until("the chat failed", || !session.status().is_live());
    assert!(agent_stopped(&session));

    let failed = ChatStatus::Failed {
        message: "The app could not read a message from the agent".into(),
    };
    assert_eq!(session.status(), failed);
    assert_eq!(*statuses.lock().unwrap(), [ChatStatus::Idle, failed]);
    let refused = session.interrupt().unwrap_err();
    assert!(refused.contains("restart it"), "{refused}");
}

#[test]
fn a_panic_reading_the_side_channel_fails_the_chat_and_stops_its_agent() {
    let session = spawn("sleep 60", Arc::default(), Arc::default());
    let (signal, signals) = std::sync::mpsc::channel();
    break_provider(&session);
    signal.send(()).unwrap();

    watch_side_channel(&session, &signals);

    assert!(matches!(session.status(), ChatStatus::Failed { .. }));
    assert!(agent_stopped(&session));
    assert!(!session.receive(String::new, |_, _| unreachable!("the chat ended")));
}

#[test]
fn closing_a_chat_whose_provider_panics_stops_its_agent() {
    let session = spawn("sleep 60", Arc::default(), Arc::default());
    break_provider(&session);

    session.terminate();

    assert_eq!(session.status(), ChatStatus::Exited { code: None });
    assert!(agent_stopped(&session));
}

#[test]
fn quitting_records_and_stops_every_chat_though_one_broke_while_held() {
    let registry = ChatRegistry::default();
    for (task, conversation) in [("t1", "c1"), ("t2", "c2"), ("t3", "c3")] {
        insert_live_session(&registry, task, "claude", Some(conversation));
    }
    let sessions = ["t1", "t2", "t3"].map(|task| registered(&registry, task));
    poison(&sessions[1]);

    assert_eq!(registry.live_conversations().len(), 3);
    registry.shutdown_all();

    assert!(sessions.iter().all(agent_stopped));
}

#[test]
fn a_chat_that_broke_while_held_leaves_the_others_reachable() {
    let registry = ChatRegistry::default();
    for (task, conversation) in [("t1", "c1"), ("t2", "c2")] {
        insert_live_session(&registry, task, "claude", Some(conversation));
    }
    poison(&registered(&registry, "t1"));

    let holds = |id: &str| registry.sessions.lock().unwrap().holder(id).is_some();
    assert!(holds("c1") && holds("c2"));
    assert!(!holds("c3"));
    registry.shutdown_all();
}

#[test]
fn a_message_type_names_what_each_protocol_sent_without_its_content() {
    let types = [
        (
            r#"{"type":"system","subtype":"init","cwd":"secret"}"#,
            "system init",
        ),
        (
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":"secret"}}"#,
            "stream_event content_block_delta",
        ),
        (
            r#"{"method":"item/completed","params":{"item":{"type":"agentMessage","text":"secret"}}}"#,
            "item/completed agentMessage",
        ),
        (
            r#"{"method":"session/update","params":{"update":{"sessionUpdate":"tool_call","title":"secret"}}}"#,
            "session/update tool_call",
        ),
        (r#"{"id":3,"result":"secret"}"#, "untyped"),
        ("secret", "untyped"),
    ];
    for (line, expected) in types {
        assert_eq!(message_type(line), expected);
    }
}
