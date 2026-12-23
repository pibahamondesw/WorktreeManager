//! Embedded PTY sessions, one per task and agent. A session keeps running while the app is open, whether or
//! not a webview pane is attached; attaching replays the retained scrollback. This layer knows
//! nothing about which agent it runs — see `agents` for how a `LaunchSpec` is built.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, Manager, Runtime, State};

use super::agent_alerts;
use super::agents::{self, LaunchContext, LaunchSpec};
use super::doppler;
use super::login_shell::{test_home, LoginShell, SHIM_DIR_ENV};

const SCROLLBACK_CAP: usize = 2 * 1024 * 1024;
const READ_BUF: usize = 32 * 1024;
const KILL_GRACE: Duration = Duration::from_millis(500);
const BATCH_WINDOW: Duration = Duration::from_millis(8);
const EXIT_EVENT: &str = "terminal-exit";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TermStatus {
    Running,
    Exited { code: Option<i32> },
}

#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum TermEvent {
    Data { data: String },
    Exit { code: Option<i32> },
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExitPayload {
    task_id: String,
    agent: String,
    code: Option<i32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalOpenResult {
    pub created: bool,
    pub status: TermStatus,
    pub replay: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalInfo {
    pub task_id: String,
    pub agent: String,
    pub status: TermStatus,
}

/// Sessions by `(task, agent)`, plus a lock that runs `terminal_open` calls one at a time: a pane
/// that remounts while its first open is still spawning must attach to that session, not start a
/// second one whose insert kills the first.
#[derive(Default)]
pub struct TerminalRegistry(
    Mutex<HashMap<(String, String), TerminalSession>>,
    tokio::sync::Mutex<()>,
);

impl TerminalRegistry {
    fn remove_task(&self, task_id: &str) -> Vec<TerminalSession> {
        let mut sessions = self.0.lock().unwrap();
        let keys: Vec<_> = sessions
            .keys()
            .filter(|(id, _)| id == task_id)
            .cloned()
            .collect();
        keys.into_iter()
            .filter_map(|key| sessions.remove(&key))
            .collect()
    }

    pub fn shutdown_all(&self) {
        let sessions: Vec<TerminalSession> =
            self.0.lock().unwrap().drain().map(|(_, s)| s).collect();
        for mut session in sessions {
            session.terminate();
        }
    }
}

pub struct Scrollback {
    buf: VecDeque<u8>,
    cap: usize,
    trimmed: bool,
}

impl Scrollback {
    fn new(cap: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(cap.min(READ_BUF)),
            cap,
            trimmed: false,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        if bytes.len() >= self.cap {
            self.buf.clear();
            self.buf.extend(&bytes[bytes.len() - self.cap..]);
            self.trimmed = true;
            return;
        }
        let overflow = (self.buf.len() + bytes.len()).saturating_sub(self.cap);
        if overflow > 0 {
            self.buf.drain(..overflow);
            self.trimmed = true;
        }
        self.buf.extend(bytes);
    }

    /// Retained bytes as text, starting at an escape-sequence boundary when the buffer was trimmed
    /// so the replay never begins mid-sequence.
    fn replay(&self) -> String {
        let bytes: Vec<u8> = self.buf.iter().copied().collect();
        let start = if self.trimmed {
            bytes.windows(2).position(|w| w == b"\x1b[").unwrap_or(0)
        } else {
            0
        };
        String::from_utf8_lossy(&bytes[start..]).into_owned()
    }
}

/// Split off an incomplete trailing UTF-8 sequence so it can be prepended to the next read.
fn split_utf8_tail(bytes: &[u8]) -> (&[u8], &[u8]) {
    match std::str::from_utf8(bytes) {
        Ok(_) => (bytes, &[]),
        Err(e) if e.error_len().is_some() => (bytes, &[]),
        Err(e) => bytes.split_at(e.valid_up_to()),
    }
}

/// Read the PTY on its own thread, so a batch can close on time while the next read blocks.
fn spawn_pty_reader(mut reader: Box<dyn Read + Send>) -> Receiver<Vec<u8>> {
    let (chunks, received) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = vec![0u8; READ_BUF];
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            let _ = chunks.send(buf[..n].to_vec());
        }
    });
    received
}

/// The next chunk plus every chunk that arrives within `window` of it, in order. `None` once the
/// reader has finished and everything it read was returned.
fn next_batch(chunks: &Receiver<Vec<u8>>, window: Duration) -> Option<Vec<u8>> {
    let mut batch = chunks.recv().ok()?;
    let deadline = Instant::now() + window;
    while let Ok(chunk) = chunks.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        batch.extend_from_slice(&chunk);
    }
    Some(batch)
}

pub struct TerminalSession {
    master: Option<Box<dyn MasterPty + Send>>,
    writer: Option<Box<dyn Write + Send>>,
    child: Arc<Mutex<Box<dyn Child + Send + Sync>>>,
    scrollback: Arc<Mutex<Scrollback>>,
    channel: Arc<Mutex<Option<Channel<TermEvent>>>>,
    status: Arc<Mutex<TermStatus>>,
    reader: Option<JoinHandle<()>>,
    pid: Option<u32>,
    agent: String,
    canonical_dir: String,
}

impl TerminalSession {
    pub fn spawn(
        spec: &LaunchSpec,
        agent: &str,
        cols: u16,
        rows: u16,
        on_exit: impl FnOnce(Option<i32>) + Send + 'static,
    ) -> Result<Self, String> {
        Self::spawn_batching(spec, agent, cols, rows, BATCH_WINDOW, on_exit)
    }

    fn spawn_batching(
        spec: &LaunchSpec,
        agent: &str,
        cols: u16,
        rows: u16,
        batch_window: Duration,
        on_exit: impl FnOnce(Option<i32>) + Send + 'static,
    ) -> Result<Self, String> {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("open pty: {e}"))?;

        let mut cmd = CommandBuilder::new(&spec.program);
        cmd.args(&spec.args);
        cmd.cwd(&spec.cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        if std::env::var_os("LANG").is_none() {
            cmd.env("LANG", "en_US.UTF-8");
        }
        for (k, v) in test_home().into_iter().flatten() {
            cmd.env(k, v);
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        for k in &spec.env_remove {
            cmd.env_remove(k);
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("spawn {}: {e}", spec.program))?;
        drop(pair.slave);
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("pty reader: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("pty writer: {e}"))?;

        let pid = child.process_id();
        let child = Arc::new(Mutex::new(child));
        let scrollback = Arc::new(Mutex::new(Scrollback::new(SCROLLBACK_CAP)));
        let channel: Arc<Mutex<Option<Channel<TermEvent>>>> = Arc::new(Mutex::new(None));
        let status = Arc::new(Mutex::new(TermStatus::Running));

        let chunks = spawn_pty_reader(reader);
        let reader_handle = {
            let (child, scrollback, channel, status) = (
                child.clone(),
                scrollback.clone(),
                channel.clone(),
                status.clone(),
            );
            thread::spawn(move || {
                let mut carry: Vec<u8> = Vec::new();
                while let Some(batch) = next_batch(&chunks, batch_window) {
                    carry.extend_from_slice(&batch);
                    let (valid, tail) = split_utf8_tail(&carry);
                    let text = String::from_utf8_lossy(valid).into_owned();
                    let tail = tail.to_vec();
                    {
                        let mut sb = scrollback.lock().unwrap();
                        sb.push(valid);
                        if let Some(ch) = channel.lock().unwrap().as_ref() {
                            let _ = ch.send(TermEvent::Data { data: text });
                        }
                    }
                    carry = tail;
                }
                let code = child
                    .lock()
                    .unwrap()
                    .wait()
                    .ok()
                    .map(|s| s.exit_code() as i32);
                *status.lock().unwrap() = TermStatus::Exited { code };
                if let Some(ch) = channel.lock().unwrap().as_ref() {
                    let _ = ch.send(TermEvent::Exit { code });
                }
                on_exit(code);
            })
        };

        Ok(Self {
            master: Some(pair.master),
            writer: Some(writer),
            child,
            scrollback,
            channel,
            status,
            reader: Some(reader_handle),
            pid,
            agent: agent.to_string(),
            canonical_dir: spec.cwd.clone(),
        })
    }

    pub fn status(&self) -> TermStatus {
        *self.status.lock().unwrap()
    }

    /// Install the webview sink and return the retained scrollback. Both happen under the
    /// scrollback lock the reader thread takes to emit, so no live chunk can slip between them.
    fn attach(&mut self, channel: Channel<TermEvent>) -> String {
        let sb = self.scrollback.lock().unwrap();
        *self.channel.lock().unwrap() = Some(channel);
        sb.replay()
    }

    fn detach(&self) {
        *self.channel.lock().unwrap() = None;
    }

    /// Detach only while `attachment` is still the sink, so a pane unmounting late cannot blank
    /// the pane that attached after it.
    fn detach_attachment(&self, attachment: u32) {
        let mut channel = self.channel.lock().unwrap();
        if channel.as_ref().is_some_and(|sink| sink.id() == attachment) {
            *channel = None;
        }
    }

    /// Signal the whole process group (the PTY child leads its own session) after `delay`, so
    /// commands a script started stop too, while the scrollback stays available for review.
    fn interrupt_after(&self, delay: Duration) {
        let Some(pid) = self.pid else {
            return;
        };
        let status = self.status.clone();
        let running = move || *status.lock().unwrap() == TermStatus::Running;
        thread::spawn(move || {
            thread::sleep(delay);
            if !running() {
                return;
            }
            let _ = crate::platform::signal_tree(pid, false);
            thread::sleep(KILL_GRACE * 4);
            if running() {
                let _ = crate::platform::signal_tree(pid, true);
            }
        });
    }

    fn write(&mut self, data: &str) -> Result<(), String> {
        let writer = self.writer.as_mut().ok_or("terminal closed")?;
        writer
            .write_all(data.as_bytes())
            .map_err(|e| format!("pty write: {e}"))?;
        writer.flush().map_err(|e| format!("pty flush: {e}"))
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        let master = self.master.as_ref().ok_or("terminal closed")?;
        master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("pty resize: {e}"))
    }

    /// Close the controlling tty (SIGHUP), give the child a moment to flush, then kill it.
    fn terminate(&mut self) {
        self.detach();
        self.writer.take();
        self.master.take();
        let deadline = Instant::now() + KILL_GRACE;
        loop {
            let exited = matches!(self.child.lock().unwrap().try_wait(), Ok(Some(_)));
            if exited || Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let _ = self.child.lock().unwrap().kill();
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

fn session_store<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|d| d.join("agent-sessions"))
        .map_err(|e| format!("app data dir: {e}"))
}

fn canonical(path: &str) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| PathBuf::from(path))
        .to_string_lossy()
        .to_string()
}

fn exit_notifier<R: Runtime>(
    app: AppHandle<R>,
    task_id: String,
    agent: String,
) -> impl FnOnce(Option<i32>) + Send + 'static {
    move |code| {
        let _ = app.emit(
            EXIT_EVENT,
            ExitPayload {
                task_id,
                agent,
                code,
            },
        );
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn terminal_open<R: Runtime>(
    app: AppHandle<R>,
    registry: State<'_, TerminalRegistry>,
    task_id: String,
    agent: String,
    folders: Vec<String>,
    branch_name: Option<String>,
    cols: u16,
    rows: u16,
    on_event: Channel<TermEvent>,
) -> Result<TerminalOpenResult, String> {
    if folders.is_empty() {
        return Err("No folders to open".to_string());
    }
    let (cols, rows) = (cols.max(2), rows.max(1));

    let _one_open_at_a_time = registry.1.lock().await;
    let key = (task_id.clone(), agent.clone());
    let stale = {
        let mut sessions = registry.0.lock().unwrap();
        match sessions.get_mut(&key) {
            Some(session) if session.status() == TermStatus::Running => {
                let _ = session.resize(cols, rows);
                let replay = session.attach(on_event);
                return Ok(TerminalOpenResult {
                    created: false,
                    status: TermStatus::Running,
                    replay,
                });
            }
            Some(_) => sessions.remove(&key),
            None => None,
        }
    };
    if let Some(mut stale) = stale {
        stale.terminate();
    }

    let store = session_store(&app)?;
    let spec_agent = agent.clone();
    let spec = tauri::async_runtime::spawn_blocking(move || {
        let canonical_dir = canonical(&folders[0]);
        let extra: Vec<String> = folders[1..].iter().map(|f| canonical(f)).collect();
        let ctx = LaunchContext {
            canonical_dir: &canonical_dir,
            extra_dirs: &extra,
            branch_name: branch_name.as_deref(),
            session_store: &store,
        };
        agents::launch_spec(&spec_agent, &ctx)
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))??;

    let mut spec = spec;
    spec.env
        .push((agent_alerts::TASK_ENV.into(), task_id.clone()));
    spec.env
        .push((agent_alerts::SURFACE_ENV.into(), "terminal".into()));
    let mut session = TerminalSession::spawn(
        &spec,
        &agent,
        cols,
        rows,
        exit_notifier(app.clone(), task_id.clone(), agent.clone()),
    )?;
    let replay = session.attach(on_event);
    let previous = registry.0.lock().unwrap().insert(key, session);
    if let Some(mut previous) = previous {
        previous.terminate();
    }
    Ok(TerminalOpenResult {
        created: true,
        status: TermStatus::Running,
        replay,
    })
}

#[tauri::command]
pub fn terminal_write(
    registry: State<'_, TerminalRegistry>,
    task_id: String,
    agent: String,
    data: String,
) -> Result<(), String> {
    let mut sessions = registry.0.lock().unwrap();
    sessions
        .get_mut(&(task_id, agent))
        .ok_or("no terminal for task")?
        .write(&data)
}

#[tauri::command]
pub fn terminal_resize(
    registry: State<'_, TerminalRegistry>,
    task_id: String,
    agent: String,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    let sessions = registry.0.lock().unwrap();
    sessions
        .get(&(task_id, agent))
        .ok_or("no terminal for task")?
        .resize(cols.max(2), rows.max(1))
}

#[tauri::command]
pub fn terminal_detach(
    registry: State<'_, TerminalRegistry>,
    task_id: String,
    agent: String,
    attachment: u32,
) {
    if let Some(session) = registry.0.lock().unwrap().get(&(task_id, agent)) {
        session.detach_attachment(attachment);
    }
}

/// Stop one agent's terminal without forgetting its session, so the chat/terminal switch can
/// hand the task over and a later terminal still resumes the conversation.
#[tauri::command]
pub async fn terminal_stop(
    registry: State<'_, TerminalRegistry>,
    task_id: String,
    agent: String,
) -> Result<(), String> {
    let _after_any_open = registry.1.lock().await;
    let removed = registry.0.lock().unwrap().remove(&(task_id, agent));
    if let Some(mut session) = removed {
        tauri::async_runtime::spawn_blocking(move || session.terminate())
            .await
            .map_err(|e| format!("Task failed: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
pub async fn terminal_close<R: Runtime>(
    app: AppHandle<R>,
    registry: State<'_, TerminalRegistry>,
    task_id: String,
) -> Result<(), String> {
    let _after_any_open = registry.1.lock().await;
    let store = session_store(&app)?;
    let removed = registry.remove_task(&task_id);
    tauri::async_runtime::spawn_blocking(move || {
        for mut session in removed {
            session.terminate();
            let ctx = LaunchContext {
                canonical_dir: &session.canonical_dir,
                extra_dirs: &[],
                branch_name: None,
                session_store: &store,
            };
            agents::forget_session(&session.agent, &ctx);
        }
    })
    .await
    .map_err(|e| format!("Task failed: {e}"))
}

#[tauri::command]
pub fn terminal_list(registry: State<'_, TerminalRegistry>) -> Vec<TerminalInfo> {
    registry
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|((_, name), _)| !is_script_session(name))
        .map(|((task_id, _), s)| TerminalInfo {
            task_id: task_id.clone(),
            agent: s.agent.clone(),
            status: s.status(),
        })
        .collect()
}

const SCRIPT_COLS: u16 = 120;
const SCRIPT_ROWS: u16 = 32;

/// Setup and teardown scripts share the agent terminal registry under `setup:<repoId>` and
/// `teardown:<repoId>`, so they can be attached, typed into and closed with the task.
fn is_script_session(name: &str) -> bool {
    name.starts_with("setup:") || name.starts_with("teardown:")
}

/// Run a repository script in a PTY and return its exit code (`None` when killed by a signal or
/// after `timeout_secs`). The finished session stays attachable until the task closes its
/// sessions; output is only shown there, never returned, since it may carry secrets.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn run_task_script<R: Runtime>(
    app: AppHandle<R>,
    registry: State<'_, TerminalRegistry>,
    task_id: String,
    session: String,
    script: String,
    cwd: String,
    env: Vec<(String, String)>,
    timeout_secs: Option<u64>,
) -> Result<Option<i32>, String> {
    if !is_script_session(&session) {
        return Err(format!("Not a script session: {session}"));
    }
    if !std::path::Path::new(&cwd).is_dir() {
        return Err(format!("Script directory not found: {cwd}"));
    }
    let key = (task_id, session.clone());
    let spec = LoginShell::repo_script(&script)
        .current_dir(&cwd)
        .envs(env)
        .envs(script_shims(&app))
        .terminal();
    let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
    let previous = {
        let mut sessions = registry.0.lock().unwrap();
        if sessions
            .get(&key)
            .is_some_and(|existing| existing.status() == TermStatus::Running)
        {
            return Err("This script is already running.".to_string());
        }
        let on_exit = move |code| {
            let _ = exit_tx.send(code);
        };
        let started = spawn_script(&spec, &session, on_exit)?;
        if let Some(seconds) = timeout_secs {
            started.interrupt_after(Duration::from_secs(seconds));
        }
        sessions.insert(key.clone(), started)
    };
    if let Some(mut previous) = previous {
        tauri::async_runtime::spawn_blocking(move || previous.terminate());
    }
    Ok(exit_rx.await.unwrap_or(None))
}

fn spawn_script(
    spec: &LaunchSpec,
    session: &str,
    on_exit: impl FnOnce(Option<i32>) + Send + 'static,
) -> Result<TerminalSession, String> {
    TerminalSession::spawn(spec, session, SCRIPT_COLS, SCRIPT_ROWS, on_exit)
}

pub(crate) struct HeadlessExit {
    /// `None` when the exit status could not be read.
    pub code: Option<i32>,
    pub timed_out: bool,
    /// The retained scrollback, at most the last `SCROLLBACK_CAP` bytes.
    pub output: String,
}

/// Runs a script to completion in a PTY no pane attaches to, blocking the calling thread. Past
/// `timeout` its process group is interrupted as for a timed-out task script.
pub(crate) fn run_headless(
    spec: &LaunchSpec,
    session: &str,
    timeout: Option<Duration>,
) -> Result<HeadlessExit, String> {
    let (exit_tx, exit_rx) = std::sync::mpsc::channel();
    let on_exit = move |code| {
        let _ = exit_tx.send(code);
    };
    let mut started = spawn_script(spec, session, on_exit)?;
    let exited = match timeout {
        Some(timeout) => exit_rx.recv_timeout(timeout).ok(),
        None => exit_rx.recv().ok(),
    };
    let timed_out = exited.is_none() && timeout.is_some();
    let code = exited.unwrap_or_else(|| {
        started.interrupt_after(Duration::ZERO);
        exit_rx.recv().unwrap_or(None)
    });
    let output = started.scrollback.lock().unwrap().replay();
    started.terminate();
    Ok(HeadlessExit {
        code,
        timed_out,
        output,
    })
}

/// Repository scripts of a task run in parallel, so they get the app's `doppler` shim.
/// Without it they still run, only unserialized.
fn script_shims<R: Runtime>(app: &AppHandle<R>) -> Option<(String, String)> {
    let dir = app.path().app_data_dir().ok()?.join("shims");
    doppler::install_shim(&dir)
        .inspect_err(|error| log::warn!("Could not install the doppler shim: {error}"))
        .ok()?;
    Some((SHIM_DIR_ENV.to_string(), dir.to_string_lossy().into_owned()))
}

/// Stop a running script's processes while keeping its output attachable.
#[tauri::command]
pub fn script_cancel(registry: State<'_, TerminalRegistry>, task_id: String, session: String) {
    if let Some(running) = registry.0.lock().unwrap().get(&(task_id, session)) {
        running.interrupt_after(Duration::ZERO);
    }
}

/// Attach to an existing session without starting one, replaying its scrollback.
#[tauri::command]
pub fn terminal_attach(
    registry: State<'_, TerminalRegistry>,
    task_id: String,
    session: String,
    on_event: Channel<TermEvent>,
) -> Result<TerminalOpenResult, String> {
    let mut sessions = registry.0.lock().unwrap();
    let existing = sessions
        .get_mut(&(task_id, session))
        .ok_or("This script has no output in this app session.")?;
    let replay = existing.attach(on_event);
    Ok(TerminalOpenResult {
        created: false,
        status: existing.status(),
        replay,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_agents_keep_independent_terminals_and_close_together() {
        let registry = TerminalRegistry::default();
        let spec = LaunchSpec {
            program: "/bin/cat".to_string(),
            args: vec![],
            env: vec![],
            env_remove: vec![],
            cwd: "/tmp".to_string(),
        };
        for (task, agent) in [("task", "claude"), ("task", "codex"), ("other", "codex")] {
            let session = TerminalSession::spawn(&spec, agent, 80, 24, |_| {}).unwrap();
            registry
                .0
                .lock()
                .unwrap()
                .insert((task.into(), agent.into()), session);
        }
        {
            let mut sessions = registry.0.lock().unwrap();
            let codex = sessions.get_mut(&("task".into(), "codex".into())).unwrap();
            codex.write("codex-only\n").unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let sessions = registry.0.lock().unwrap();
            let codex = &sessions[&("task".into(), "codex".into())];
            if codex
                .scrollback
                .lock()
                .unwrap()
                .replay()
                .contains("codex-only")
            {
                let claude = &sessions[&("task".into(), "claude".into())];
                assert!(claude.scrollback.lock().unwrap().replay().is_empty());
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Codex terminal did not receive input"
            );
            drop(sessions);
            thread::sleep(Duration::from_millis(10));
        }
        let removed = registry.remove_task("task");
        assert_eq!(removed.len(), 2);
        for mut session in removed {
            session.terminate();
            assert!(matches!(session.status(), TermStatus::Exited { .. }));
        }
        assert_eq!(registry.0.lock().unwrap().len(), 1);
        assert_eq!(
            registry.0.lock().unwrap().values().next().unwrap().status(),
            TermStatus::Running
        );
        registry.shutdown_all();
    }

    fn cat_session() -> TerminalSession {
        let spec = LaunchSpec {
            program: "/bin/cat".to_string(),
            args: vec![],
            env: vec![],
            env_remove: vec![],
            cwd: "/tmp".to_string(),
        };
        TerminalSession::spawn(&spec, "gemini", 80, 24, |_| {}).unwrap()
    }

    fn sink_id(registry: &TerminalRegistry, key: &(String, String)) -> Option<u32> {
        let sessions = registry.0.lock().unwrap();
        let channel = sessions[key].channel.lock().unwrap();
        channel.as_ref().map(Channel::id)
    }

    fn mock_app() -> tauri::App<tauri::test::MockRuntime> {
        use tauri::test::{mock_builder, mock_context, noop_assets};
        mock_builder()
            .manage(TerminalRegistry::default())
            .build(mock_context(noop_assets()))
            .unwrap()
    }

    #[test]
    fn an_open_while_another_is_starting_attaches_to_that_session_instead_of_spawning() {
        let app = mock_app();
        let registry = app.state::<TerminalRegistry>();
        let key = ("task".to_string(), "gemini".to_string());
        let starting_open = registry.1.blocking_lock();
        let pane = Channel::new(|_| Ok(()));
        let attachment = pane.id();
        let handle = app.handle().clone();
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let opened = tauri::async_runtime::block_on(terminal_open(
                handle.clone(),
                handle.state(),
                "task".into(),
                "gemini".into(),
                vec!["/tmp".into()],
                None,
                80,
                24,
                pane,
            ));
            let _ = tx.send(opened);
        });
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        registry
            .0
            .lock()
            .unwrap()
            .insert(key.clone(), cat_session());
        drop(starting_open);
        let opened = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(!opened.created);
        assert_eq!(opened.status, TermStatus::Running);
        assert_eq!(sink_id(&registry, &key), Some(attachment));
        registry.shutdown_all();
    }

    #[test]
    fn an_open_for_an_unknown_agent_fails_before_spawning() {
        let app = mock_app();
        let opened = tauri::async_runtime::block_on(terminal_open(
            app.handle().clone(),
            app.state(),
            "task".into(),
            "gemini".into(),
            vec!["/tmp".into()],
            None,
            80,
            24,
            Channel::new(|_| Ok(())),
        ));
        assert_eq!(opened.err(), Some("Unknown agent: gemini".to_string()));
    }

    #[test]
    fn exit_notifications_name_the_task_agent_and_code() {
        use tauri::Listener;
        let app = mock_app();
        let (tx, rx) = std::sync::mpsc::channel();
        app.listen(EXIT_EVENT, move |event| {
            let _ = tx.send(event.payload().to_string());
        });
        exit_notifier(app.handle().clone(), "task".into(), "codex".into())(Some(0));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            r#"{"taskId":"task","agent":"codex","code":0}"#
        );
    }

    #[test]
    fn stop_and_close_wait_for_a_starting_open_so_its_session_is_not_left_running() {
        let app = mock_app();
        let registry = app.state::<TerminalRegistry>();
        for close_task in [false, true] {
            let starting_open = registry.1.blocking_lock();
            let handle = app.handle().clone();
            let (tx, rx) = std::sync::mpsc::channel();
            thread::spawn(move || {
                let stopped = tauri::async_runtime::block_on(async {
                    if close_task {
                        terminal_close(handle.clone(), handle.state(), "task".into()).await
                    } else {
                        terminal_stop(handle.state(), "task".into(), "gemini".into()).await
                    }
                });
                let _ = tx.send(stopped);
            });
            assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
            registry
                .0
                .lock()
                .unwrap()
                .insert(("task".into(), "gemini".into()), cat_session());
            drop(starting_open);
            rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
            assert!(registry.0.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn a_late_detach_from_an_unmounted_pane_keeps_the_newer_pane_attached() {
        let app = mock_app();
        let registry = app.state::<TerminalRegistry>();
        let key = ("task".to_string(), "gemini".to_string());
        let mut session = cat_session();
        let (unmounted, mounted) = (Channel::new(|_| Ok(())), Channel::new(|_| Ok(())));
        let (unmounted_id, mounted_id) = (unmounted.id(), mounted.id());
        session.attach(unmounted);
        session.attach(mounted);
        registry.0.lock().unwrap().insert(key.clone(), session);
        terminal_detach(app.state(), key.0.clone(), key.1.clone(), unmounted_id);
        assert_eq!(sink_id(&registry, &key), Some(mounted_id));
        terminal_detach(app.state(), key.0.clone(), key.1.clone(), mounted_id);
        assert_eq!(sink_id(&registry, &key), None);
        registry.shutdown_all();
    }

    #[test]
    fn scrollback_trims_to_cap_and_replays_from_escape_boundary() {
        let mut sb = Scrollback::new(10);
        sb.push(b"abcdefgh");
        assert_eq!(sb.replay(), "abcdefgh");
        sb.push(b"ij\x1b[1mK");
        assert_eq!(sb.buf.len(), 10);
        assert_eq!(sb.replay(), "\x1b[1mK");
    }

    #[test]
    fn scrollback_single_oversized_push_keeps_tail() {
        let mut sb = Scrollback::new(4);
        sb.push(b"0123456789");
        assert_eq!(sb.replay(), "6789");
    }

    #[test]
    fn split_utf8_tail_keeps_partial_sequence() {
        let bytes = "héllo".as_bytes();
        let (valid, tail) = split_utf8_tail(&bytes[..2]);
        assert_eq!(valid, b"h");
        assert_eq!(tail, &bytes[1..2]);
        let (valid, tail) = split_utf8_tail(bytes);
        assert_eq!(valid, bytes);
        assert!(tail.is_empty());
    }

    #[test]
    fn split_utf8_tail_passes_invalid_bytes_through() {
        let (valid, tail) = split_utf8_tail(&[0xff, b'a']);
        assert_eq!(valid, &[0xff, b'a']);
        assert!(tail.is_empty());
    }

    #[test]
    fn a_batch_joins_queued_reads_in_order_and_ends_with_the_reader() {
        let (reads, chunks) = mpsc::channel();
        for read in ["one ", "two ", "three"] {
            reads.send(read.as_bytes().to_vec()).unwrap();
        }
        drop(reads);
        let batch = next_batch(&chunks, Duration::from_secs(60)).unwrap();
        assert_eq!(batch, b"one two three");
        assert_eq!(next_batch(&chunks, Duration::from_secs(60)), None);
    }

    #[test]
    fn a_batch_closes_when_its_window_elapses_while_the_reader_waits() {
        let (reads, chunks) = mpsc::channel();
        reads.send(b"prompt".to_vec()).unwrap();
        let batch = next_batch(&chunks, Duration::from_millis(20)).unwrap();
        assert_eq!(batch, b"prompt");
        drop(reads);
    }

    fn recording_channel() -> (Channel<TermEvent>, Arc<Mutex<Vec<serde_json::Value>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let recorded = events.clone();
        let channel = Channel::new(move |body| {
            if let tauri::ipc::InvokeResponseBody::Json(json) = body {
                recorded
                    .lock()
                    .unwrap()
                    .push(serde_json::from_str(&json).unwrap());
            }
            Ok(())
        });
        (channel, events)
    }

    #[test]
    fn replay_and_batched_events_carry_every_byte_in_order_before_the_exit() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut session = TerminalSession::spawn_batching(
            &shell("seq 1 20000; exit 5"),
            "test",
            80,
            24,
            Duration::from_millis(50),
            move |code| {
                let _ = tx.send(code);
            },
        )
        .unwrap();
        let (channel, events) = recording_channel();
        let mut received = session.attach(channel);
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)).unwrap(), Some(5));
        let events = events.lock().unwrap();
        let (last, data) = events.split_last().unwrap();
        assert_eq!(last["type"], "exit");
        for event in data {
            assert_eq!(event["type"], "data");
            received.push_str(event["data"].as_str().unwrap());
        }
        let expected: String = (1..=20000).map(|n| format!("{n}\n")).collect();
        assert_eq!(received.replace('\r', ""), expected);
        session.terminate();
    }

    #[test]
    fn closing_a_session_keeps_output_still_waiting_in_its_batch() {
        let printed = std::env::temp_dir().join(format!("wtm-batch-close-{}", std::process::id()));
        let _ = std::fs::remove_file(&printed);
        let script = format!(
            "printf pending; touch '{}'; exec sleep 30",
            printed.display()
        );
        let mut session = TerminalSession::spawn_batching(
            &shell(&script),
            "test",
            80,
            24,
            Duration::from_secs(60),
            |_| {},
        )
        .unwrap();
        let (channel, events) = recording_channel();
        session.attach(channel);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !printed.exists() {
            assert!(Instant::now() < deadline, "script did not print");
            thread::sleep(Duration::from_millis(10));
        }
        session.terminate();
        let _ = std::fs::remove_file(&printed);
        let replay = session.scrollback.lock().unwrap().replay();
        assert!(replay.contains("pending"), "lost output: {replay:?}");
        assert!(events.lock().unwrap().is_empty());
    }

    #[test]
    fn script_sessions_are_recognized_by_prefix() {
        assert!(is_script_session("setup:api"));
        assert!(is_script_session("teardown:api"));
        assert!(!is_script_session("claude"));
    }

    #[test]
    fn repo_script_stops_at_first_failure_and_interrupt_stops_running_scripts() {
        let spec = LoginShell::repo_script("echo one\nfalse\necho never")
            .current_dir("/tmp")
            .terminal();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut session = TerminalSession::spawn(&spec, "setup:api", 80, 24, move |code| {
            let _ = tx.send(code);
        })
        .unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)).unwrap(), Some(1));
        let replay = session.scrollback.lock().unwrap().replay();
        assert!(replay.contains("one") && !replay.contains("never"));
        session.terminate();

        let spec = LaunchSpec {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "sleep 30".to_string()],
            env: vec![],
            env_remove: vec![],
            cwd: "/tmp".to_string(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let mut session = TerminalSession::spawn(&spec, "setup:api", 80, 24, move |code| {
            let _ = tx.send(code);
        })
        .unwrap();
        session.interrupt_after(Duration::ZERO);
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(session.status(), TermStatus::Exited { .. }));
        session.terminate();
    }

    #[test]
    fn interrupting_a_script_that_ignores_the_polite_signal_kills_it() {
        let spec = LaunchSpec {
            program: "/bin/sh".to_string(),
            args: vec![
                "-c".to_string(),
                "trap '' TERM; echo ready; while :; do sleep 1; done".to_string(),
            ],
            env: vec![],
            env_remove: vec![],
            cwd: "/tmp".to_string(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let mut session = TerminalSession::spawn(&spec, "setup:api", 80, 24, move |code| {
            let _ = tx.send(code);
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !session
            .scrollback
            .lock()
            .unwrap()
            .replay()
            .contains("ready")
        {
            assert!(Instant::now() < deadline, "script did not start");
            thread::sleep(Duration::from_millis(10));
        }
        session.interrupt_after(Duration::ZERO);
        rx.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(matches!(session.status(), TermStatus::Exited { .. }));
        session.terminate();
    }

    #[test]
    fn task_scripts_run_in_their_directory_with_the_task_environment() {
        use tauri::test::{mock_builder, mock_context, noop_assets};
        let dir = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = dir
            .join(format!("wtm-task-script-{}", std::process::id()))
            .to_string_lossy()
            .into_owned();
        let app = mock_builder()
            .manage(TerminalRegistry::default())
            .build(context)
            .unwrap();
        assert!(app.path().app_data_dir().unwrap().starts_with(&dir));
        let dir = dir.to_string_lossy().to_string();
        let code = tauri::async_runtime::block_on(run_task_script(
            app.handle().clone(),
            app.state(),
            "task".into(),
            "setup:api".into(),
            "[ \"$(pwd -P)\" = \"$EXPECTED_DIR\" ] && [ \"$TASK_VALUE\" = 'a b' ] && exit 4".into(),
            dir.clone(),
            vec![
                ("EXPECTED_DIR".into(), dir),
                ("TASK_VALUE".into(), "a b".into()),
            ],
            None,
        ))
        .unwrap();
        assert_eq!(code, Some(4));
        let _ = std::fs::remove_dir_all(app.path().app_data_dir().unwrap());
        for session in app
            .state::<TerminalRegistry>()
            .0
            .lock()
            .unwrap()
            .values_mut()
        {
            session.terminate();
        }
    }

    #[test]
    fn spawn_replays_output_and_reports_exit_code() {
        let spec = LaunchSpec {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "printf hi; exit 3".to_string()],
            env: vec![],
            env_remove: vec![],
            cwd: "/tmp".to_string(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let mut session = TerminalSession::spawn(&spec, "test", 80, 24, move |code| {
            let _ = tx.send(code);
        })
        .unwrap();
        let code = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(code, Some(3));
        assert_eq!(session.status(), TermStatus::Exited { code: Some(3) });
        assert!(session.scrollback.lock().unwrap().replay().contains("hi"));
        session.terminate();
    }

    fn shell(script: &str) -> LaunchSpec {
        LaunchSpec {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), script.to_string()],
            env: vec![],
            env_remove: vec![],
            cwd: "/tmp".to_string(),
        }
    }

    #[test]
    fn headless_scripts_return_their_output_and_exit_code() {
        let finished = run_headless(&shell("printf done; exit 2"), "command", None).unwrap();
        assert_eq!(finished.code, Some(2));
        assert!(!finished.timed_out);
        assert!(finished.output.contains("done"));

        let finished = run_headless(
            &shell("printf ok"),
            "command",
            Some(Duration::from_secs(20)),
        )
        .unwrap();
        assert_eq!((finished.code, finished.timed_out), (Some(0), false));
    }

    #[test]
    fn headless_scripts_are_interrupted_after_their_timeout() {
        let started = Instant::now();
        let finished = run_headless(
            &shell("printf started; sleep 30"),
            "command",
            Some(Duration::from_secs(1)),
        )
        .unwrap();
        assert!(finished.timed_out);
        assert!(finished.output.contains("started"));
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
