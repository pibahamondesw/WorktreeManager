//! Sessions of a program in a PTY, with the output they retain and who they send it to live.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde::Serialize;

use crate::login_shell::{test_home, LaunchSpec};

const SCROLLBACK_CAP: usize = 2 * 1024 * 1024;
const READ_BUF: usize = 32 * 1024;
const INPUT_CAP: usize = 4 * 1024 * 1024;
const KILL_GRACE: Duration = Duration::from_millis(500);
const BATCH_WINDOW: Duration = Duration::from_millis(8);
const SCRIPT_COLS: u16 = 120;
const SCRIPT_ROWS: u16 = 32;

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

#[derive(Default)]
struct PendingInput {
    bytes: Vec<u8>,
    closed: bool,
}

#[derive(Default)]
struct InputQueue {
    pending: Mutex<PendingInput>,
    changed: Condvar,
}

impl InputQueue {
    /// Everything queued so far, in order. `None` once closed and drained.
    fn next(&self) -> Option<Vec<u8>> {
        let mut pending = self
            .changed
            .wait_while(self.pending.lock().unwrap(), |pending| {
                pending.bytes.is_empty() && !pending.closed
            })
            .unwrap();
        let bytes = std::mem::take(&mut pending.bytes);
        (!bytes.is_empty()).then_some(bytes)
    }

    fn close(&self) {
        self.pending.lock().unwrap().closed = true;
        self.changed.notify_one();
    }
}

/// Input of a PTY, written on its own thread because a write blocks while the program doesn't read.
struct PtyInput(Arc<InputQueue>);

impl PtyInput {
    fn spawn(mut writer: Box<dyn Write + Send>) -> Self {
        let queue = Arc::new(InputQueue::default());
        let queued = queue.clone();
        thread::spawn(move || {
            while let Some(bytes) = queued.next() {
                if writer
                    .write_all(&bytes)
                    .and_then(|_| writer.flush())
                    .is_err()
                {
                    queued.close();
                    return;
                }
            }
        });
        Self(queue)
    }

    /// Queue all of `data` or none of it, so a paste never arrives cut.
    fn push(&self, data: &[u8]) -> Result<(), String> {
        let mut pending = self.0.pending.lock().unwrap();
        if pending.closed {
            return Err("terminal closed".into());
        }
        if pending.bytes.len() + data.len() > INPUT_CAP {
            return Err("Input not sent: a terminal can hold up to 4 MB of unread input".into());
        }
        pending.bytes.extend_from_slice(data);
        self.0.changed.notify_one();
        Ok(())
    }
}

impl Drop for PtyInput {
    fn drop(&mut self) {
        self.0.close();
    }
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

/// Who receives a session's live events. The id tells it from the one that replaces it.
pub struct EventSink {
    pub id: u32,
    pub send: Box<dyn Fn(TermEvent) + Send>,
}

pub struct TerminalSession {
    master: Option<Box<dyn MasterPty + Send>>,
    input: Option<PtyInput>,
    child: Arc<Mutex<Box<dyn Child + Send + Sync>>>,
    scrollback: Arc<Mutex<Scrollback>>,
    sink: Arc<Mutex<Option<EventSink>>>,
    status: Arc<Mutex<TermStatus>>,
    reader: Option<JoinHandle<()>>,
    pid: Option<u32>,
    pub agent: String,
    pub canonical_dir: String,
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
        cmd.env(
            "LANG",
            std::env::var_os("LANG").unwrap_or("en_US.UTF-8".into()),
        );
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
        let sink: Arc<Mutex<Option<EventSink>>> = Arc::new(Mutex::new(None));
        let status = Arc::new(Mutex::new(TermStatus::Running));

        let chunks = spawn_pty_reader(reader);
        let reader_handle = {
            let (child, scrollback, sink, status) = (
                child.clone(),
                scrollback.clone(),
                sink.clone(),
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
                        if let Some(sink) = sink.lock().unwrap().as_ref() {
                            (sink.send)(TermEvent::Data { data: text });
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
                if let Some(sink) = sink.lock().unwrap().as_ref() {
                    (sink.send)(TermEvent::Exit { code });
                }
                on_exit(code);
            })
        };

        Ok(Self {
            master: Some(pair.master),
            input: Some(PtyInput::spawn(writer)),
            child,
            scrollback,
            sink,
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

    pub fn replay(&self) -> String {
        self.scrollback.lock().unwrap().replay()
    }

    /// The id of the attached sink.
    pub fn attachment(&self) -> Option<u32> {
        self.sink.lock().unwrap().as_ref().map(|sink| sink.id)
    }

    /// Install the sink and return the retained scrollback. Both happen under the
    /// scrollback lock the reader thread takes to emit, so no live chunk can slip between them.
    pub fn attach(&mut self, sink: EventSink) -> String {
        let sb = self.scrollback.lock().unwrap();
        *self.sink.lock().unwrap() = Some(sink);
        sb.replay()
    }

    fn detach(&self) {
        *self.sink.lock().unwrap() = None;
    }

    /// Detach only while `attachment` is still the sink, so a pane unmounting late cannot blank
    /// the pane that attached after it.
    pub fn detach_attachment(&self, attachment: u32) {
        let mut attached = self.sink.lock().unwrap();
        if attached.as_ref().is_some_and(|sink| sink.id == attachment) {
            *attached = None;
        }
    }

    /// Signal the whole process group (the PTY child leads its own session) after `delay`, so
    /// commands a script started stop too, while the scrollback stays available for review.
    pub fn interrupt_after(&self, delay: Duration) {
        let Some(pid) = self.pid else { return };
        let status = self.status.clone();
        let running = move || *status.lock().unwrap() == TermStatus::Running;
        thread::spawn(move || {
            for (wait, force) in [(delay, false), (KILL_GRACE * 4, true)] {
                thread::sleep(wait);
                if running() {
                    let _ = crate::platform::signal_tree(pid, force);
                }
            }
        });
    }

    /// Queue input for the program without waiting for it to read.
    pub fn write(&self, data: &str) -> Result<(), String> {
        let input = self.input.as_ref().ok_or("terminal closed")?;
        input.push(data.as_bytes())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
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

    /// Like [`Self::terminate`] for a script, whose servers may ignore the hangup: signals its whole
    /// process group first, by force after a grace period.
    pub fn terminate_tree(&mut self) {
        self.interrupt_after(Duration::ZERO);
        let deadline = Instant::now() + KILL_GRACE * 5;
        while self.status() == TermStatus::Running && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(25));
        }
        self.terminate();
    }

    /// Close the controlling tty (SIGHUP), give the child a moment to flush, then kill it.
    pub fn terminate(&mut self) {
        self.detach();
        self.input.take();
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

pub fn spawn_script(
    spec: &LaunchSpec,
    session: &str,
    on_exit: impl FnOnce(Option<i32>) + Send + 'static,
) -> Result<TerminalSession, String> {
    TerminalSession::spawn(spec, session, SCRIPT_COLS, SCRIPT_ROWS, on_exit)
}

pub struct HeadlessExit {
    /// `None` when the exit status could not be read.
    pub code: Option<i32>,
    pub timed_out: bool,
    /// The retained scrollback, at most the last `SCROLLBACK_CAP` bytes.
    pub output: String,
}

/// Runs a script to completion in a PTY no pane attaches to, blocking the calling thread. Past
/// `timeout` its process group is interrupted as for a timed-out task script.
pub fn run_headless(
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
    let output = started.replay();
    started.terminate();
    Ok(HeadlessExit {
        code,
        timed_out,
        output,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::login_shell::LoginShell;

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

    fn recording_sink() -> (EventSink, Arc<Mutex<Vec<serde_json::Value>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let recorded = events.clone();
        let sink = EventSink {
            id: 1,
            send: Box::new(move |event| {
                recorded
                    .lock()
                    .unwrap()
                    .push(serde_json::to_value(event).unwrap());
            }),
        };
        (sink, events)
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
        let (sink, events) = recording_sink();
        let mut received = session.attach(sink);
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
        let (sink, events) = recording_sink();
        session.attach(sink);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !printed.exists() {
            assert!(Instant::now() < deadline, "script did not print");
            thread::sleep(Duration::from_millis(10));
        }
        session.terminate();
        let _ = std::fs::remove_file(&printed);
        let replay = session.replay();
        assert!(replay.contains("pending"), "lost output: {replay:?}");
        assert!(events.lock().unwrap().is_empty());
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
        let replay = session.replay();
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
    fn terminating_a_script_tree_stops_children_that_ignore_polite_signals() {
        let spec = LaunchSpec {
            program: "/bin/sh".to_string(),
            args: vec![
                "-c".to_string(),
                "trap '' TERM HUP; sleep 60 & echo ready; wait".to_string(),
            ],
            env: vec![],
            env_remove: vec![],
            cwd: "/tmp".to_string(),
        };
        let mut session = TerminalSession::spawn(&spec, "start:api", 80, 24, |_| {}).unwrap();
        let wait_until = |done: &dyn Fn() -> bool, message: &str| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !done() {
                assert!(Instant::now() < deadline, "{message}");
                thread::sleep(Duration::from_millis(10));
            }
        };
        wait_until(
            &|| session.replay().contains("ready"),
            "script did not start",
        );
        let pid = session.pid.unwrap();
        session.terminate_tree();
        wait_until(
            &|| !crate::platform::tree_alive(pid),
            "script left processes running",
        );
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
        while !session.replay().contains("ready") {
            assert!(Instant::now() < deadline, "script did not start");
            thread::sleep(Duration::from_millis(10));
        }
        session.interrupt_after(Duration::ZERO);
        rx.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(matches!(session.status(), TermStatus::Exited { .. }));
        session.terminate();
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
        assert!(session.replay().contains("hi"));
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
    fn a_session_takes_input_size_and_environment_and_only_detaches_its_own_sink() {
        let mut spec = shell("read -r line; stty size; echo \"$line $GREETING\"");
        spec.env = vec![("GREETING".into(), "hello".into())];
        let (tx, rx) = std::sync::mpsc::channel();
        let mut session = TerminalSession::spawn(&spec, "test", 80, 24, move |code| {
            let _ = tx.send(code);
        })
        .unwrap();
        session.attach(recording_sink().0);
        session.detach_attachment(2);
        assert_eq!(session.attachment(), Some(1));
        session.detach_attachment(1);
        assert_eq!(session.attachment(), None);
        session.resize(100, 30).unwrap();
        session.write("typed\n").unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), Some(0));
        let replay = session.replay();
        assert!(replay.contains("30 100"), "{replay:?}");
        assert!(replay.contains("typed hello"), "{replay:?}");
        session.terminate();
        assert!(session.write("late").is_err());
        assert!(session.resize(80, 24).is_err());
    }

    #[test]
    fn typing_into_a_program_that_never_reads_neither_blocks_nor_delays_closing() {
        let mut session =
            TerminalSession::spawn(&shell("exec sleep 60"), "test", 80, 24, |_| {}).unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let written = session.write(&"pasted line\n".repeat(20_000));
            session.terminate();
            let _ = tx.send(written);
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok(Ok(())));
    }

    #[test]
    fn input_typed_while_the_program_is_busy_arrives_complete_and_in_order() {
        let (tx, rx) = mpsc::channel();
        let mut session = TerminalSession::spawn(
            &shell("stty -echo; echo ready; sleep 1; head -n 20000 | cksum"),
            "test",
            80,
            24,
            move |code| {
                let _ = tx.send(code);
            },
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !session.replay().contains("ready") {
            assert!(Instant::now() < deadline, "script did not start");
            thread::sleep(Duration::from_millis(10));
        }
        let lines: Vec<String> = (1..=20_000).map(|n| format!("{n}\n")).collect();
        for paste in lines.chunks(500) {
            session.write(&paste.concat()).unwrap();
        }
        assert_eq!(rx.recv_timeout(Duration::from_secs(30)).unwrap(), Some(0));
        let replay = session.replay();
        assert!(replay.contains("3231941463 108894"), "{replay:?}");
        session.terminate();
    }

    struct BlockedWriter {
        writing: mpsc::Sender<()>,
        release: Receiver<()>,
    }

    impl Write for BlockedWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let _ = self.writing.send(());
            let _ = self.release.recv();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }

    #[test]
    fn unread_input_is_bounded_and_a_failed_write_closes_it() {
        let (writing, started) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let input = PtyInput::spawn(Box::new(BlockedWriter {
            writing,
            release: released,
        }));
        input.push(b"first").unwrap();
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        input.push(&vec![b'x'; INPUT_CAP]).unwrap();
        assert!(input.push(b"y").unwrap_err().contains("unread input"));
        assert_eq!(input.0.pending.lock().unwrap().bytes.len(), INPUT_CAP);

        drop(release);
        let deadline = Instant::now() + Duration::from_secs(10);
        while input.push(b"y") != Err("terminal closed".into()) {
            assert!(Instant::now() < deadline, "input stayed open");
            thread::sleep(Duration::from_millis(10));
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
