use std::net::TcpStream;
use std::sync::mpsc;

use super::super::listen::{fire_received, secure};
use super::*;

/// Panics on the first run it is given.
#[derive(Default)]
struct FailingOnce(Mutex<Vec<Option<Value>>>);

impl Executor for FailingOnce {
    fn execute(&self, _request: RunRequest, payload: Option<Value>) {
        let mut executed = self.0.lock().unwrap_or_else(|held| held.into_inner());
        executed.push(payload);
        assert!(executed.len() > 1, "a bug");
    }
}

#[test]
fn an_event_that_panics_does_not_stop_the_next_ones() {
    let harness = Harness::new();
    harness.scratch.define("follower", FOLLOWER);
    harness.scratch.set_state("follower", true, None);
    let app = harness.scratch.app();
    let executor = FailingOnce::default();
    let (pushed, received) = mpsc::channel();
    for seconds in [10, 20, 30] {
        let mut event = message(seconds, "UBOB", "hi");
        event["channel"] = json!("C0001");
        pushed.send(json!({ "event": event })).unwrap();
    }
    drop(pushed);

    let store = harness.scratch.store();
    let triggers = Arc::new(Mutex::new(harness.triggers));
    fire_received(app.handle(), &store, &executor, &triggers, received);

    let executed = executor.0.lock().unwrap_or_else(|held| held.into_inner());
    let fired: Vec<_> = executed
        .iter()
        .map(|payload| payload.as_ref().unwrap()["message"]["ts"].clone())
        .collect();
    assert_eq!(fired, [json!(ts(10)), json!(ts(20)), json!(ts(30))]);
}

#[test]
fn the_socket_is_secured_for_a_valid_host_only() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let connect = || TcpStream::connect(listener.local_addr().unwrap()).unwrap();

    assert!(secure("wss-primary.slack.com", connect()).is_ok());
    let error = secure("not a host", connect()).err().unwrap();

    assert!(error.starts_with("Slack's socket could not be secured"));
}
