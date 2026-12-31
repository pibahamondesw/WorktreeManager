use std::collections::VecDeque;
use std::net::TcpListener;
use std::sync::Mutex;
use std::thread;

use super::super::tests::{serve, token, APP_TOKEN};
use super::*;

enum Step {
    Frame(Value),
    Text(&'static str),
    Quiet,
    Fail(&'static str),
    Unwant,
    ChangeToken,
}

struct FakeConnection {
    steps: VecDeque<Step>,
    state: Arc<SocketState>,
    sent: Arc<Mutex<Vec<String>>>,
    send_fails: bool,
}

impl Connection for FakeConnection {
    fn read(&mut self) -> Result<Option<String>, String> {
        match self.steps.pop_front() {
            Some(Step::Frame(frame)) => Ok(Some(frame.to_string())),
            Some(Step::Text(text)) => Ok(Some(text.into())),
            Some(Step::Quiet) => Ok(None),
            Some(Step::Fail(error)) => Err(error.into()),
            Some(Step::Unwant) => {
                self.state.want(false);
                Ok(None)
            }
            Some(Step::ChangeToken) => {
                self.state.token_changed();
                Ok(None)
            }
            None => Err("no more frames".into()),
        }
    }

    fn send(&mut self, text: &str) -> Result<(), String> {
        if self.send_fails {
            return Err("broken pipe".into());
        }
        self.sent.lock().unwrap().push(text.into());
        Ok(())
    }
}

enum Open {
    NoToken,
    Panics,
    Fails(&'static str),
    Connects(Vec<Step>, bool),
}

struct FakeApi {
    opens: Mutex<VecDeque<Open>>,
    state: Arc<SocketState>,
    sent: Arc<Mutex<Vec<String>>>,
}

impl SocketApi for FakeApi {
    fn open(&self) -> Result<Option<Box<dyn Connection>>, String> {
        let next = self.opens.lock().unwrap().pop_front();
        match next.expect("an open") {
            Open::NoToken => Ok(None),
            Open::Panics => panic!("a bug"),
            Open::Fails(error) => Err(error.into()),
            Open::Connects(steps, send_fails) => Ok(Some(Box::new(FakeConnection {
                steps: steps.into(),
                state: self.state.clone(),
                sent: self.sent.clone(),
                send_fails,
            }))),
        }
    }
}

struct Harness {
    socket: SlackSocket,
    state: Arc<SocketState>,
    sent: Arc<Mutex<Vec<String>>>,
    delivered: Mutex<Vec<Value>>,
}

impl Harness {
    fn new(opens: Vec<Open>) -> Self {
        let state = Arc::new(SocketState::default());
        state.want(true);
        let sent = Arc::new(Mutex::new(Vec::new()));
        let api = FakeApi {
            opens: Mutex::new(opens.into()),
            state: state.clone(),
            sent: sent.clone(),
        };
        Self {
            socket: SlackSocket::new(Arc::new(api), state.clone()),
            state,
            sent,
            delivered: Mutex::new(Vec::new()),
        }
    }

    fn step(&mut self) -> Duration {
        let delivered = &self.delivered;
        self.socket
            .step(&|payload| delivered.lock().unwrap().push(payload))
    }

    fn sent(&self) -> Vec<Value> {
        std::mem::take(&mut *self.sent.lock().unwrap())
            .iter()
            .map(|text| serde_json::from_str(text).unwrap())
            .collect()
    }

    fn delivered(&self) -> Vec<Value> {
        std::mem::take(&mut *self.delivered.lock().unwrap())
    }
}

fn envelope(id: &str, kind: &str, payload: Value) -> Step {
    Step::Frame(json!({ "envelope_id": id, "type": kind, "payload": payload }))
}

fn callback(text: &str) -> Value {
    json!({ "type": "event_callback", "event": { "type": "message", "text": text } })
}

#[test]
fn a_socket_that_panics_opens_again_after_a_while() {
    let hello = Step::Frame(json!({ "type": "hello" }));
    let steps = vec![hello, Step::Unwant];
    let mut harness = Harness::new(vec![Open::Panics, Open::Connects(steps, false)]);
    harness.state.set_live(true);

    assert_eq!(harness.step(), Duration::from_millis(2 * RETRY_MS));
    assert!(!harness.state.live());
    assert_eq!(harness.step(), Duration::ZERO);
}

#[test]
fn the_socket_stays_closed_until_wanted_and_with_a_token() {
    let mut harness = Harness::new(vec![Open::NoToken]);
    harness.state.want(false);
    assert_eq!(harness.step(), IDLE);

    harness.state.want(true);
    assert_eq!(harness.step(), IDLE);
    assert!(!harness.state.live());
}

#[test]
fn each_envelope_is_acknowledged_and_its_event_handed_over() {
    let mut harness = Harness::new(vec![Open::Connects(
        vec![
            Step::Frame(json!({ "type": "hello", "num_connections": 1 })),
            Step::Quiet,
            Step::Text("not json"),
            envelope("e1", "events_api", callback("first")),
            envelope("e2", "slash_commands", json!({ "command": "/x" })),
            envelope("e3", "events_api", callback("second")),
            Step::Frame(json!({ "type": "disconnect", "reason": "refresh_requested" })),
        ],
        false,
    )]);

    assert_eq!(harness.step(), Duration::ZERO);
    assert_eq!(
        harness.sent(),
        [
            json!({ "envelope_id": "e1" }),
            json!({ "envelope_id": "e2" }),
            json!({ "envelope_id": "e3" }),
        ]
    );
    assert_eq!(harness.delivered(), [callback("first"), callback("second")]);
    assert!(!harness.state.live());
}

#[test]
fn the_socket_is_live_only_once_events_arrive_and_records_when_it_opened_and_heard_them() {
    let mut harness = Harness::new(vec![Open::Connects(
        vec![
            Step::Frame(json!({ "type": "hello" })),
            Step::Quiet,
            envelope("e1", "events_api", callback("first")),
            Step::Quiet,
        ],
        false,
    )]);
    harness
        .state
        .opened(Some(Timestamp::now() - CLOCK_MARGIN * 10));
    harness.state.suspect(Timestamp::now() - CLOCK_MARGIN * 5);
    harness.state.confirm_missed();
    assert!(harness.state.events_off());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let state = harness.state.clone();
    let record = seen.clone();
    harness.socket.step(&move |_| {
        let clock = state.delivery();
        record.lock().unwrap().push((
            state.live(),
            clock.open_since.is_some(),
            clock.last_event_at.is_some(),
            state.events_off(),
        ));
    });

    assert_eq!(*seen.lock().unwrap(), [(true, true, true, false)]);
    assert!(!harness.state.live());
    assert!(harness.state.delivery().open_since.is_none());
    assert!(harness.state.delivery().last_event_at.is_some());
}

#[test]
fn failures_reconnect_after_a_growing_backoff_reset_by_a_hello() {
    let mut harness = Harness::new(vec![
        Open::Fails("Slack answered apps.connections.open: invalid_auth"),
        Open::Connects(vec![Step::Fail("Slack's socket failed: reset")], false),
        Open::Connects(
            vec![Step::Frame(
                json!({ "type": "disconnect", "reason": "link_disabled" }),
            )],
            false,
        ),
        Open::Connects(
            vec![
                Step::Frame(json!({ "type": "hello" })),
                Step::Fail("Slack's socket failed: reset"),
            ],
            false,
        ),
        Open::Connects(vec![envelope("e1", "events_api", callback("lost"))], true),
    ]);

    assert_eq!(harness.step(), Duration::from_secs(10));
    assert_eq!(harness.step(), Duration::from_secs(20));
    assert_eq!(harness.step(), Duration::from_secs(40));
    assert_eq!(harness.step(), Duration::from_secs(10));
    assert_eq!(harness.step(), Duration::from_secs(20));
    assert_eq!(harness.delivered(), Vec::<Value>::new());
}

#[test]
fn the_socket_closes_when_nothing_listens_or_the_token_changes() {
    let mut harness = Harness::new(vec![
        Open::Connects(vec![Step::ChangeToken, Step::Fail("unread")], false),
        Open::Connects(vec![Step::Unwant, Step::Fail("unread")], false),
    ]);

    assert_eq!(harness.step(), Duration::ZERO);
    assert_eq!(harness.step(), Duration::ZERO);
    assert_eq!(harness.step(), IDLE);
}

/// Answers the WebSocket handshake, sends `frames` with a ping first, records the text the
/// client sends until it has sent `acks`, and then closes.
fn websocket(frames: Vec<Value>, acks: usize) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/link?ticket=t", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut socket = tungstenite::accept(stream).unwrap();
        socket.send(Message::Ping(Vec::new().into())).unwrap();
        for frame in frames {
            socket.send(Message::text(frame.to_string())).unwrap();
        }
        let mut received = Vec::new();
        while received.len() < acks {
            if let Message::Text(text) = socket.read().unwrap() {
                received.push(text.to_string());
            }
        }
        thread::sleep(Duration::from_millis(50));
        socket.close(None).unwrap();
        while socket.read().is_ok() {}
        received
    });
    (url, server)
}

fn plain() -> Connector {
    Arc::new(|_, tcp| Ok(Box::new(tcp) as Box<dyn Stream>))
}

fn wss(api: &str, connector: Connector) -> WssSocket {
    let mut socket = WssSocket::new(token(Ok(Some(APP_TOKEN))), connector);
    socket.root = api.into();
    socket.read_timeout = Duration::from_millis(10);
    socket
}

#[test]
fn slack_hands_out_the_socket_and_its_envelopes_are_acknowledged_over_it() {
    let (url, server) = websocket(
        vec![
            json!({ "type": "hello" }),
            json!({ "envelope_id": "e1", "type": "events_api", "payload": callback("hi") }),
        ],
        1,
    );
    let api = serve(vec![(200, json!({ "ok": true, "url": url }).to_string())]);
    let state = Arc::new(SocketState::default());
    state.want(true);
    let mut socket = SlackSocket::new(Arc::new(wss(&api.url, plain())), state);
    let delivered = Mutex::new(Vec::new());

    let wait = socket.step(&|payload| delivered.lock().unwrap().push(payload));

    assert_eq!(wait, Duration::from_secs(10));
    assert_eq!(*delivered.lock().unwrap(), [callback("hi")]);
    assert_eq!(
        server.join().unwrap(),
        [json!({ "envelope_id": "e1" }).to_string()]
    );
    let requests = api.requests.lock().unwrap();
    assert!(
        requests[0].starts_with("post /apps.connections.open "),
        "{}",
        requests[0]
    );
    assert!(requests[0].contains(&format!("authorization: bearer {APP_TOKEN}\r\n")));
}

#[test]
fn sockets_that_cannot_be_opened_say_why() {
    let refused = serve(vec![(
        200,
        json!({ "ok": true, "url": "ws://127.0.0.1:9/link" }).to_string(),
    )]);
    let without_address = serve(vec![(200, json!({ "ok": true }).to_string())]);
    let invalid = serve(vec![(
        200,
        json!({ "ok": true, "url": "not a url" }).to_string(),
    )]);
    let http = serve(vec![(400, "no".into())]);
    let url = format!("ws://{}", http.url.trim_start_matches("http://"));
    let not_a_socket = serve(vec![(200, json!({ "ok": true, "url": url }).to_string())]);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("wss://{}", listener.local_addr().unwrap());
    let insecure = serve(vec![(200, json!({ "ok": true, "url": url }).to_string())]);
    let refusing: Connector = Arc::new(|host, _| Err(format!("no TLS for {host}")));

    let error = |socket: WssSocket| match socket.open() {
        Err(error) => error,
        Ok(_) => panic!("opened"),
    };
    assert!(error(wss(&refused.url, plain())).starts_with("Slack's socket could not be reached: "));
    assert_eq!(
        error(wss(&without_address.url, plain())),
        "Slack answered apps.connections.open without an address"
    );
    assert!(error(wss(&invalid.url, plain())).starts_with("Slack's socket could not be reached: "));
    assert!(
        error(wss(&not_a_socket.url, plain())).starts_with("Slack's socket could not be reached: ")
    );
    assert_eq!(error(wss(&insecure.url, refusing)), "no TLS for 127.0.0.1");
    let mut no_token = wss("http://127.0.0.1:9", plain());
    no_token.token = token(Ok(Some(" ")));
    assert!(no_token.open().unwrap().is_none());
    assert_eq!(
        WssSocket::new(token(Ok(None)), plain()).root,
        "https://slack.com/api"
    );
}

#[test]
fn a_socket_dropped_without_closing_reconnects_after_a_backoff() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/link", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut socket = tungstenite::accept(stream).unwrap();
        socket
            .send(Message::text(json!({ "type": "hello" }).to_string()))
            .unwrap();
    });
    let api = serve(vec![(200, json!({ "ok": true, "url": url }).to_string())]);
    let mut connection = wss(&api.url, plain()).open().unwrap().unwrap();
    server.join().unwrap();

    let error = loop {
        if let Err(error) = connection.read() {
            break error;
        }
    };
    assert!(error.starts_with("Slack's socket failed: "), "{error}");
    let error = connection.send("{}").unwrap_err();
    assert!(error.starts_with("Slack's socket failed: "), "{error}");
}
