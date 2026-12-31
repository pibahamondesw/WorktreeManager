//! Slack's Socket Mode: Slack pushes the events of the owner's Slack app over a WebSocket the app
//! opens with the app-level token, so they fire within seconds and without a public address. The
//! socket is open while an enabled automation listens to Slack and the token is saved. Each
//! envelope is acknowledged as soon as it arrives and its event handed over; a `disconnect`
//! reconnects at once, and a failure reconnects after a backoff. Polling stays on to catch up on
//! what the socket missed, slower while events arrive.

use std::fmt::Display;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use serde_json::{json, Value};
use tungstenite::Message;

use super::super::polling::guarded;
use super::api::{RestSlack, TokenReader};
use crate::watchers::backoff_ms;

#[cfg(test)]
mod tests;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How often an open socket checks that it is still wanted.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const IDLE: Duration = Duration::from_secs(5);
const RETRY_MS: u64 = 5 * 1000;
const MAX_RETRY_MS: u64 = 5 * 60 * 1000;

/// How far Slack's clock and this computer's may be apart.
pub(super) const CLOCK_MARGIN: jiff::SignedDuration = jiff::SignedDuration::from_secs(60);

type EventsOffListener = Arc<dyn Fn(bool) + Send + Sync>;

/// What the Slack triggers and the socket tell each other.
#[derive(Default)]
pub struct SocketState {
    wanted: AtomicBool,
    live: AtomicBool,
    token_changes: AtomicU64,
    delivery: Mutex<Delivery>,
    events_off_listener: Mutex<Option<EventsOffListener>>,
}

/// When the open socket said hello, when the last event arrived through any socket, the latest
/// event polling found that the socket may have missed, and whether Slack turned the app's events
/// off. One lock, so an event arriving cannot be lost between a check and its verdict.
#[derive(Clone, Copy, Default)]
pub struct Delivery {
    pub open_since: Option<Timestamp>,
    pub last_event_at: Option<Timestamp>,
    suspected_at: Option<Timestamp>,
    events_off: bool,
}

impl SocketState {
    /// Whether an enabled automation listens to Slack.
    pub fn want(&self, wanted: bool) {
        self.wanted.store(wanted, Ordering::Relaxed);
    }

    pub(super) fn wanted(&self) -> bool {
        self.wanted.load(Ordering::Relaxed)
    }

    /// The socket is open and events arrive through it.
    pub fn live(&self) -> bool {
        self.live.load(Ordering::Relaxed)
    }

    pub(super) fn set_live(&self, live: bool) {
        self.live.store(live, Ordering::Relaxed);
    }

    /// The app-level token was saved or removed: an open socket closes and opens again, maybe for
    /// another Slack app, so whether events are off is unknown again.
    pub fn token_changed(&self) {
        self.token_changes.fetch_add(1, Ordering::Relaxed);
        self.update(|delivery| {
            delivery.suspected_at = None;
            delivery.events_off = false;
        });
    }

    pub(super) fn token_version(&self) -> u64 {
        self.token_changes.load(Ordering::Relaxed)
    }

    pub(super) fn delivery(&self) -> Delivery {
        *self.delivery.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn opened(&self, open_since: Option<Timestamp>) {
        self.update(|delivery| delivery.open_since = open_since);
    }

    /// An event arrived, so Slack delivers the app's events.
    pub(super) fn heard(&self, at: Timestamp) {
        self.update(|delivery| {
            delivery.last_event_at = Some(at);
            delivery.events_off = false;
        });
    }

    /// Polling fired on an event that happened at `at` while the socket was open. It is a miss
    /// only if no event arrives around or after it by the next [`Self::confirm_missed`], since its
    /// delivery may still be on its way.
    pub(in crate::actions) fn suspect(&self, at: Timestamp) {
        self.update(|delivery| {
            delivery.suspected_at = delivery.suspected_at.max(Some(at));
        });
    }

    /// Slack turned the app's events off when no event arrived around or after the suspected one.
    pub(in crate::actions) fn confirm_missed(&self) {
        self.update(|delivery| {
            let Some(suspected_at) = delivery.suspected_at.take() else {
                return;
            };
            let heard_since = delivery
                .last_event_at
                .is_some_and(|last| last + CLOCK_MARGIN > suspected_at);
            if !heard_since {
                delivery.events_off = true;
            }
        });
    }

    /// Whether polling found an event the open socket should have brought and no event arrived
    /// since: Slack turned the app's events off.
    pub fn events_off(&self) -> bool {
        self.delivery().events_off
    }

    fn update(&self, change: impl FnOnce(&mut Delivery)) {
        let mut delivery = self.delivery.lock().unwrap_or_else(PoisonError::into_inner);
        let was_off = delivery.events_off;
        change(&mut delivery);
        let off = delivery.events_off;
        if off == was_off {
            return;
        }
        if off {
            log::warn!("Slack's socket missed an event: Slack turned off the app's events; turn Enable Events on again in the Slack app's Event Subscriptions");
        }
        let listener = self
            .events_off_listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(listener) = listener {
            listener(off);
        }
    }

    /// Calls `listener` each time whether the app's events are off changes.
    pub fn on_events_off(&self, listener: impl Fn(bool) + Send + Sync + 'static) {
        *self
            .events_off_listener
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(listener));
    }
}

/// Opens Socket Mode connections.
pub trait SocketApi: Send + Sync {
    /// A new connection, or `None` without an app-level token.
    fn open(&self) -> Result<Option<Box<dyn Connection>>, String>;
}

/// An open Socket Mode connection.
pub trait Connection: Send {
    /// The next text frame, or `None` when none arrived for a while.
    fn read(&mut self) -> Result<Option<String>, String>;
    fn send(&mut self, text: &str) -> Result<(), String>;
}

pub trait Stream: Read + Write + Send {}

impl<T: Read + Write + Send> Stream for T {}

/// Wraps a connection to `host` in TLS.
pub type Connector = Arc<dyn Fn(&str, TcpStream) -> Result<Box<dyn Stream>, String> + Send + Sync>;

/// Socket Mode over Slack's WebSocket, with the app-level token asked for on each
/// connection.
pub struct WssSocket {
    token: TokenReader,
    root: String,
    connector: Connector,
    read_timeout: Duration,
}

impl WssSocket {
    pub fn new(token: TokenReader, connector: Connector) -> Self {
        Self {
            token,
            root: super::api::API.into(),
            connector,
            read_timeout: READ_TIMEOUT,
        }
    }
}

impl SocketApi for WssSocket {
    fn open(&self) -> Result<Option<Box<dyn Connection>>, String> {
        let Some(token) = (self.token)()?.filter(|token| !token.trim().is_empty()) else {
            return Ok(None);
        };
        let url = socket_url(token, &self.root)?;
        connect(&url, &self.connector, self.read_timeout).map(Some)
    }
}

/// A WebSocket address Slack hands out for `token`, valid for a single connection.
pub(super) fn socket_url(token: String, root: &str) -> Result<String, String> {
    let api = RestSlack::at(Arc::new(move || Ok(Some(token.clone()))), root);
    let answer = api.post("apps.connections.open")?;
    answer["url"]
        .as_str()
        .map(String::from)
        .ok_or_else(|| "Slack answered apps.connections.open without an address".into())
}

fn connect(
    url: &str,
    connector: &Connector,
    read_timeout: Duration,
) -> Result<Box<dyn Connection>, String> {
    let failed = |error: &dyn Display| format!("Slack's socket could not be reached: {error}");
    let parsed = reqwest::Url::parse(url).map_err(|error| failed(&error))?;
    let host = parsed.host_str().unwrap_or_default().to_string();
    let port = parsed.port_or_known_default().unwrap_or(443);
    let tcp = TcpStream::connect((host.as_str(), port)).map_err(|error| failed(&error))?;
    let timeouts = tcp.try_clone().map_err(|error| failed(&error))?;
    set_timeouts(&timeouts, CONNECT_TIMEOUT).map_err(|error| failed(&error))?;
    let stream = connector(&host, tcp)?;
    let (socket, _) = tungstenite::client::client(url, stream).map_err(|error| failed(&error))?;
    set_timeouts(&timeouts, read_timeout).map_err(|error| failed(&error))?;
    Ok(Box::new(WssConnection { socket }))
}

fn set_timeouts(tcp: &TcpStream, timeout: Duration) -> std::io::Result<()> {
    tcp.set_read_timeout(Some(timeout))?;
    tcp.set_write_timeout(Some(timeout))
}

struct WssConnection {
    socket: tungstenite::WebSocket<Box<dyn Stream>>,
}

impl Connection for WssConnection {
    fn read(&mut self) -> Result<Option<String>, String> {
        match self.socket.read() {
            Ok(Message::Text(text)) => Ok(Some(text.to_string())),
            Ok(Message::Close(_)) => Err("Slack closed the socket".into()),
            Ok(_) => Ok(None),
            Err(tungstenite::Error::Io(error))
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                Ok(None)
            }
            Err(error) => Err(socket_failed(error)),
        }
    }

    fn send(&mut self, text: &str) -> Result<(), String> {
        self.socket.send(Message::text(text)).map_err(socket_failed)
    }
}

fn socket_failed(error: tungstenite::Error) -> String {
    format!("Slack's socket failed: {error}")
}

/// Why a connection ended.
#[derive(Debug, PartialEq)]
enum Ended {
    /// Slack asked to reconnect, or the token changed or nothing listens any more.
    Closed,
    Lost(String),
}

/// Keeps a Socket Mode connection open while it is wanted.
pub struct SlackSocket {
    api: Arc<dyn SocketApi>,
    state: Arc<SocketState>,
    failures: u32,
}

impl SlackSocket {
    pub fn new(api: Arc<dyn SocketApi>, state: Arc<SocketState>) -> Self {
        Self {
            api,
            state,
            failures: 0,
        }
    }

    /// Opens a connection when one is wanted and hands each event over to `deliver` until it
    /// ends; how long to wait before the next step.
    pub fn step(&mut self, deliver: &dyn Fn(Value)) -> Duration {
        if !self.state.wanted() {
            return IDLE;
        }
        let version = self.state.token_version();
        let connected = guarded(|| {
            let connection = self.api.open()?;
            Ok(connection.map(|mut open| self.session(open.as_mut(), version, deliver)))
        });
        let ended = match connected {
            Ok(None) => return IDLE,
            Ok(Some(ended)) => ended,
            Err(error) => Ended::Lost(error),
        };
        self.state.set_live(false);
        self.state.opened(None);
        match ended {
            Ended::Closed => {
                self.failures = 0;
                Duration::ZERO
            }
            Ended::Lost(error) => {
                self.failures += 1;
                let delay = backoff_ms(RETRY_MS, self.failures, MAX_RETRY_MS);
                let lost = format!("Slack's socket is closed, retrying in {delay} ms: {error}");
                log::warn!("{lost}");
                Duration::from_millis(delay)
            }
        }
    }

    fn session(
        &mut self,
        connection: &mut dyn Connection,
        version: u64,
        deliver: &dyn Fn(Value),
    ) -> Ended {
        loop {
            if !self.state.wanted() || self.state.token_version() != version {
                return Ended::Closed;
            }
            let text = match connection.read() {
                Ok(Some(text)) => text,
                Ok(None) => continue,
                Err(error) => return Ended::Lost(error),
            };
            let frame: Value = serde_json::from_str(&text).unwrap_or_default();
            if let Some(id) = frame["envelope_id"].as_str() {
                if let Err(error) = connection.send(&json!({ "envelope_id": id }).to_string()) {
                    return Ended::Lost(error);
                }
            }
            match frame["type"].as_str().unwrap_or_default() {
                "hello" => {
                    self.failures = 0;
                    self.state.opened(Some(Timestamp::now()));
                    log::info!("Slack's socket is open");
                }
                "disconnect" if frame["reason"] == "link_disabled" => {
                    return Ended::Lost("Socket Mode is off for the Slack app".into());
                }
                "disconnect" => return Ended::Closed,
                "events_api" => {
                    self.state.set_live(true);
                    self.state.heard(Timestamp::now());
                    deliver(frame["payload"].clone());
                }
                _ => {}
            }
        }
    }
}
