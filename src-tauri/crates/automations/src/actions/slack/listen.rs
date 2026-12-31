//! Starts what Slack triggers need beside their polling: the socket Slack pushes events through and
//! the thread that fires automations on them.

use std::net::TcpStream;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rustls_platform_verifier::BuilderVerifierExt;
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, Runtime};

use super::super::now;
use super::super::polling::{guarded, keep_polling, locked, valid, PolledTriggers};
use super::socket::{SlackSocket, Stream, WssSocket};
use super::{RestSlack, SlackAppToken, SlackToken, SlackTriggers};
use crate::definition::{self, AutomationEntry};
use crate::scheduler::Executor;
use crate::store::RunStore;

const EVENTS_OFF_EVENT: &str = "slack-events-off";
/// Events come in bursts, so the automations are not loaded again for each.
const LOADED_FOR: Duration = Duration::from_secs(5);

type Triggers = Arc<Mutex<PolledTriggers<SlackTriggers>>>;

pub(crate) fn start<R: Runtime>(
    app: &AppHandle<R>,
    executor: &Arc<dyn Executor>,
) -> Result<(), String> {
    let store = RunStore::of(app)?;
    let token = app.state::<SlackToken>().inner().clone();
    let app_token = app.state::<SlackAppToken>().inner().clone();
    let socket_state = app_token.state();
    let events_off_app = app.clone();
    socket_state.on_events_off(move |off| {
        let _ = events_off_app.emit_to("main", EVENTS_OFF_EVENT, off);
    });
    let slack = RestSlack::new(Arc::new(move || token.read()));
    let service = SlackTriggers::new(Arc::new(slack), socket_state.clone());
    let triggers = keep_polling(app, executor, service)?;
    let connection = WssSocket::new(Arc::new(move || app_token.read()), Arc::new(secure));
    let mut socket = SlackSocket::new(Arc::new(connection), socket_state);
    let (pushed, received) = mpsc::channel();
    thread::spawn(move || {
        let push = |callback| drop(pushed.send(callback));
        loop {
            thread::sleep(socket.step(&push));
        }
    });
    let (app, executor) = (app.clone(), executor.clone());
    thread::spawn(move || fire_received(&app, &store, executor.as_ref(), &triggers, received));
    Ok(())
}

pub(super) fn fire_received<R: Runtime>(
    app: &AppHandle<R>,
    store: &RunStore,
    executor: &dyn Executor,
    triggers: &Triggers,
    received: Receiver<Value>,
) {
    let mut loaded: Option<(Instant, Vec<AutomationEntry>)> = None;
    for callback in received {
        let fired = guarded(|| {
            let entries = match loaded.take() {
                Some((at, entries)) if at.elapsed() <= LOADED_FOR => (at, entries),
                _ => (Instant::now(), definition::load_current(app)?),
            };
            let (_, entries) = loaded.insert(entries);
            locked(triggers).receive(store, executor, &valid(entries), &callback, now());
            Ok::<_, String>(())
        });
        if let Err(error) = fired {
            let failed = format!("Slack triggers could not fire on a pushed event: {error}");
            log::warn!("{failed}");
        }
    }
}

/// TLS for Slack's socket, trusting what the operating system trusts.
pub(super) fn secure(host: &str, tcp: TcpStream) -> Result<Box<dyn Stream>, String> {
    let failed =
        |error: &dyn std::fmt::Display| format!("Slack's socket could not be secured: {error}");
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|builder| builder.with_platform_verifier())
        .map_err(|error| failed(&error))?
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|error| failed(&error))?;
    let connection =
        rustls::ClientConnection::new(Arc::new(config), name).map_err(|error| failed(&error))?;
    Ok(Box::new(rustls::StreamOwned::new(connection, tcp)))
}
