//! Commands the user runs from the composer with `!`. WTM runs them in the chat's folder through
//! the login shell, without the agent, and shows each as a row. Once one ends, its command and
//! output wait as context for the user's next message, which carries them to any agent; the
//! transcript keeps that context, so the rows come back with the conversation's history.

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

use serde::Serialize;
use tauri::{AppHandle, Runtime, State};

use super::idle::wake;
use super::model::{ChatEvent, ChatItem, DeltaField, ItemKind, ProviderOutput};
use super::{blocking, tabs, ChatRegistry, ChatSession, Shared};
use wtm_base::login_shell::LoginShell;
use wtm_base::process::OwnedProcess;

const CONTEXT_OPEN: &str = "<user_shell_command>\n";
const CONTEXT_CLOSE: &str = "\n</user_shell_command>";
const CONTEXT_INTRO: &str = "The user ran this command in the conversation's working directory, \
outside your tools, and shared its result as context for their next message.";
const CONTEXT_OUTPUT_LIMIT: usize = 16 * 1024;
const CLI_OUTPUT_LIMIT: usize = 512 * 1024;
const EXIT_POLL: std::time::Duration = std::time::Duration::from_millis(20);
const RUN_COMMAND: &str = "exec 2>&1\neval \"$1\"";
const RUNNING: &str = "inProgress";
const STOPPED: &str = "stopped";
const STOPPED_RESULT: &str = "stopped by the user";
const NO_EXIT_CODE_RESULT: &str = "ended without an exit code";

/// A command's row as `wtm task chat --shell` prints it.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellRun {
    pub id: String,
    pub command: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

impl From<ChatItem> for ShellRun {
    fn from(item: ChatItem) -> Self {
        Self {
            id: item.id,
            command: item.text,
            status: item.status.unwrap_or_default(),
            exit_code: item.exit_code,
            output: item.detail.map(|output| clip(&output, CLI_OUTPUT_LIMIT)),
        }
    }
}

fn status_of(stopped: bool, exit_code: Option<i32>) -> &'static str {
    match (stopped, exit_code) {
        (true, _) => STOPPED,
        (false, Some(0)) => "completed",
        _ => "failed",
    }
}

/// The output's last bytes, at most `limit`, starting on a character boundary.
fn tail(output: &str, limit: usize) -> &str {
    let mut start = output.len().saturating_sub(limit);
    while !output.is_char_boundary(start) {
        start += 1;
    }
    &output[start..]
}

/// The output's end within `limit` bytes, saying how much came before it.
fn clip(output: &str, limit: usize) -> String {
    let kept = tail(output, limit);
    if kept.len() == output.len() {
        return output.to_string();
    }
    format!(
        "[{} earlier bytes omitted]\n{kept}",
        output.len() - kept.len()
    )
}

/// What the agent reads of a finished command, ahead of the user's next message.
pub(super) fn context(row: &ChatItem) -> String {
    let output = clip(
        row.detail.as_deref().unwrap_or_default(),
        CONTEXT_OUTPUT_LIMIT,
    );
    let result = match (row.status.as_deref(), row.exit_code) {
        (Some(STOPPED), _) => STOPPED_RESULT.to_string(),
        (_, Some(code)) => format!("exit code {code}"),
        _ => NO_EXIT_CODE_RESULT.to_string(),
    };
    format!(
        "{CONTEXT_OPEN}{CONTEXT_INTRO}\n<command>\n{}\n</command>\n<result>{result}</result>\n<output>\n{}\n</output>{CONTEXT_CLOSE}",
        row.text,
        output.trim_end_matches('\n')
    )
}

pub(super) fn is_context(text: &str) -> bool {
    text.starts_with(CONTEXT_OPEN)
}

/// The row a command's context in a transcript stands for.
pub(super) fn from_context(id: String, text: &str) -> Option<ChatItem> {
    let body = text
        .strip_prefix(CONTEXT_OPEN)?
        .strip_suffix(CONTEXT_CLOSE)?;
    let (_, rest) = body.split_once("<command>\n")?;
    let (command, rest) = rest.split_once("\n</command>\n<result>")?;
    let (result, rest) = rest.split_once("</result>\n<output>\n")?;
    let output = rest.strip_suffix("\n</output>")?;
    let exit_code = result
        .strip_prefix("exit code ")
        .and_then(|code| code.parse().ok());
    let mut row = ChatItem::new(id, ItemKind::Shell, command)
        .with_detail(Some(output.to_string()))
        .with_status(status_of(result == STOPPED_RESULT, exit_code));
    row.exit_code = exit_code;
    Some(row)
}

/// Drops terminal escape sequences and what a carriage return overwrote on the same line.
pub(super) fn plain_line(line: &str) -> String {
    let (body, newline) = match line.strip_suffix('\n') {
        Some(body) => (body.strip_suffix('\r').unwrap_or(body), "\n"),
        None => (line, ""),
    };
    let visible = body.rsplit('\r').next().unwrap_or_default();
    let mut plain = String::with_capacity(visible.len() + 1);
    let mut chars = visible.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            plain.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    plain.push_str(newline);
    plain
}

impl Shared {
    /// Hands the commands the user ran to the agent with this message. A slash command runs as
    /// sent, so they wait for the next prompt.
    pub(super) fn hand_shell_context(&mut self, text: &str) {
        if text.starts_with('/') {
            return;
        }
        for context in self.shell_context.drain(..) {
            self.provider.add_context(context);
        }
    }
}

/// The user's command runs through the login shell, which reads it as an argument.
fn login_launch(command: &str, folder: &str) -> Command {
    LoginShell::script(RUN_COMMAND)
        .args([command])
        .current_dir(folder)
        .command()
}

type Started = (String, mpsc::Receiver<ChatItem>);

impl ChatSession {
    /// Starts `command` in the chat's folder and returns its row's id; the receiver gets the row
    /// once the command ends.
    fn start_shell(
        &self,
        command: &str,
        launch: impl FnOnce(&str, &str) -> Command,
    ) -> Result<Started, String> {
        let command = command.trim();
        if command.is_empty() {
            return Err("Type a command after !".into());
        }
        let mut state = self.shared.lock().unwrap();
        if state.history_busy || !state.snapshot.status.is_live() {
            return Err("The chat is unavailable during a conversation action".into());
        }
        let folder = state
            .turns
            .folders()
            .first()
            .cloned()
            .ok_or("This chat has no folder to run the command in")?;
        let mut launch = launch(command, &folder);
        launch
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut process = OwnedProcess::spawn(&mut launch)?;
        let output = process
            .child_mut()
            .stdout
            .take()
            .ok_or("The command's output is unavailable")?;
        let id = format!("shell-{}", uuid::Uuid::new_v4());
        state.shells.insert(id.clone(), process);
        let mut out = ProviderOutput::default();
        out.upsert(ChatItem::new(&id, ItemKind::Shell, command).with_status(RUNNING));
        state.commit(out, &*self.remember, &self.notify);
        drop(state);
        let (sender, done) = mpsc::channel();
        let (session, row_id) = (self.clone(), id.clone());
        thread::spawn(move || {
            let row = session.follow_shell(&row_id, output);
            let _ = sender.send(row);
        });
        Ok((id, done))
    }

    fn follow_shell(&self, id: &str, output: impl Read) -> ChatItem {
        let mut reader = BufReader::new(output);
        let mut line = Vec::new();
        while reader
            .read_until(b'\n', &mut line)
            .is_ok_and(|read| read > 0)
        {
            let delta = plain_line(&String::from_utf8_lossy(&line));
            line.clear();
            let mut out = ProviderOutput::default();
            out.event(ChatEvent::Delta {
                id: id.to_string(),
                field: DeltaField::Detail,
                delta,
            });
            self.shared
                .lock()
                .unwrap()
                .commit(out, &*self.remember, &self.notify);
        }
        let ended = self.wait_shell(id);
        let (stopped, exit_code) = (ended.is_none(), ended.flatten());
        let status = status_of(stopped, exit_code);
        let mut state = self.shared.lock().unwrap();
        let Some(mut row) = state.snapshot.item(id).cloned() else {
            return ChatItem::new(id, ItemKind::Shell, "").with_status(status);
        };
        row.status = Some(status.into());
        row.exit_code = exit_code;
        if state.snapshot.status.is_live() {
            let context = context(&row);
            state.shell_context.push(context);
        }
        let mut out = ProviderOutput::default();
        out.upsert(row.clone());
        state.commit(out, &*self.remember, &self.notify);
        row
    }

    /// Waits for the command to exit while it can still be stopped: `None` once it was, else its
    /// exit code, if any.
    fn wait_shell(&self, id: &str) -> Option<Option<i32>> {
        loop {
            let mut state = self.shared.lock().unwrap();
            match state.shells.get_mut(id)?.poll() {
                Ok(None) => {}
                ended => {
                    let process = state.shells.remove(id);
                    drop(state);
                    drop(process);
                    return Some(ended.ok().flatten().flatten());
                }
            }
            drop(state);
            thread::sleep(EXIT_POLL);
        }
    }

    pub(super) fn stop_shell(&self, id: &str) -> Result<(), String> {
        let process = self.shared.lock().unwrap().shells.remove(id);
        process
            .map(drop)
            .ok_or_else(|| "That command is no longer running".into())
    }
}

#[tauri::command]
pub async fn chat_shell<R: Runtime>(
    app: AppHandle<R>,
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    command: String,
    tab: Option<String>,
    wait: Option<bool>,
) -> Result<ShellRun, String> {
    let slot = tabs::slot(&agent, tab.as_deref());
    wake(app, task_id.clone(), slot.clone()).await?;
    run_in(
        &registry,
        &task_id,
        &slot,
        &command,
        wait == Some(true),
        login_launch,
    )
    .await
}

/// Runs the command in the slot's chat; with `wait`, answers once it ends.
async fn run_in(
    registry: &ChatRegistry,
    task_id: &str,
    slot: &str,
    command: &str,
    wait: bool,
    launch: impl FnOnce(&str, &str) -> Command,
) -> Result<ShellRun, String> {
    let (id, done) = registry.with_session(task_id, slot, |session| {
        session.start_shell(command, launch)
    })?;
    if !wait {
        return Ok(ShellRun {
            id,
            command: command.trim().to_string(),
            status: RUNNING.into(),
            exit_code: None,
            output: None,
        });
    }
    blocking(move || {
        done.recv()
            .map(ShellRun::from)
            .map_err(|error| error.to_string())
    })
    .await
}

#[tauri::command(async)]
pub fn chat_shell_stop(
    registry: State<'_, ChatRegistry>,
    task_id: String,
    agent: String,
    item_id: String,
    tab: Option<String>,
) -> Result<(), String> {
    registry.with_session(&task_id, &tabs::slot(&agent, tab.as_deref()), |session| {
        session.stop_shell(&item_id)
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::chat::checkpoints::Checkpoints;
    use crate::chat::model::ChatStatus;
    use crate::chat::turns::TurnTracker;

    const DEADLINE: Duration = Duration::from_secs(60);

    fn row(output: &str, status: &str, exit_code: Option<i32>) -> ChatItem {
        let mut row = ChatItem::new("shell-1", ItemKind::Shell, "make test")
            .with_detail(Some(output.into()))
            .with_status(status);
        row.exit_code = exit_code;
        row
    }

    fn read_back(row: &ChatItem) -> ChatItem {
        from_context("shell-1".into(), &context(row)).unwrap()
    }

    #[test]
    fn a_finished_command_reads_back_from_its_context() {
        let finished = row("ok\n</output>\nall passed\n", "completed", Some(0));
        let block = context(&finished);
        assert!(is_context(&block));
        assert!(block.contains("<result>exit code 0</result>"));
        assert_eq!(
            read_back(&finished),
            row("ok\n</output>\nall passed", "completed", Some(0))
        );
    }

    #[test]
    fn failed_stopped_and_signalled_commands_keep_their_result() {
        assert_eq!(
            read_back(&row("boom", "failed", Some(2))).status.as_deref(),
            Some("failed")
        );
        assert_eq!(
            read_back(&row("boom", "failed", Some(2))).exit_code,
            Some(2)
        );
        let stopped = read_back(&row("partial", STOPPED, None));
        assert_eq!(stopped.status.as_deref(), Some(STOPPED));
        assert_eq!(stopped.exit_code, None);
        let signalled = read_back(&row("", "failed", None));
        assert_eq!(signalled.status.as_deref(), Some("failed"));
        assert_eq!(signalled.detail, None);
    }

    #[test]
    fn only_the_end_of_a_long_output_reaches_the_agent() {
        let output = format!("é{}", "x".repeat(CONTEXT_OUTPUT_LIMIT - 1));
        let detail = read_back(&row(&output, "completed", Some(0)))
            .detail
            .unwrap();
        assert_eq!(
            detail,
            format!(
                "[2 earlier bytes omitted]\n{}",
                "x".repeat(CONTEXT_OUTPUT_LIMIT - 1)
            )
        );
    }

    #[test]
    fn other_hidden_blocks_are_not_commands() {
        assert!(!is_context("<steer>go on</steer>"));
        assert!(from_context("x".into(), "<steer>go on</steer>").is_none());
        let truncated = context(&row("ok", "completed", Some(0))).replace("</result>", "");
        assert!(from_context("x".into(), &truncated).is_none());
    }

    #[test]
    fn plain_lines_drop_escape_sequences_and_overwritten_text() {
        assert_eq!(plain_line("\u{1b}[1;31mred\u{1b}[0m\r\n"), "red\n");
        assert_eq!(plain_line("10%\r50%\r100%\n"), "100%\n");
        assert_eq!(
            plain_line("\u{1b}]8;;https://x\u{7}link\u{1b}]8;;\u{1b}\\ end"),
            "link end"
        );
        assert_eq!(plain_line("\u{1b}=plain"), "plain");
        assert_eq!(plain_line("no newline"), "no newline");
    }

    #[test]
    fn the_command_reaches_the_login_shell_as_an_argument() {
        let launch = login_launch("echo $(pwd); exit 3", "/tmp");
        let args: Vec<_> = launch
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args.last().map(String::as_str), Some("echo $(pwd); exit 3"));
        assert!(!args[1].contains("exit 3"));
        assert_eq!(launch.get_current_dir(), Some(std::path::Path::new("/tmp")));
    }

    fn session_in(folders: Vec<String>) -> ChatSession {
        let session = crate::chat::tests::spawn("sleep 60", Arc::default(), Arc::default());
        let dir = std::env::temp_dir().join(format!("wtm-shell-{}", uuid::Uuid::new_v4()));
        session.shared.lock().unwrap().turns =
            TurnTracker::new(Checkpoints::new(&dir), folders, None);
        session
    }

    fn sh(script: &'static str) -> impl FnOnce(&str, &str) -> Command {
        move |_, folder| {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script]).current_dir(folder);
            command
        }
    }

    fn folder() -> String {
        let dir = std::env::temp_dir().join(format!("wtm-shell-folder-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(dir)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    #[cfg(unix)]
    #[test]
    fn a_command_runs_in_the_chat_folder_and_waits_for_the_next_message() {
        let folder = folder();
        let session = session_in(vec![folder.clone(), "/elsewhere".into()]);
        let script = "printf 'out\\n'; printf '\\033[32merr\\033[0m\\n' >&2; pwd -P; exit 3";
        let launch = move |_: &str, folder: &str| {
            let mut command = Command::new("/bin/sh");
            command
                .args(["-c", &format!("exec 2>&1\n{script}")])
                .current_dir(folder);
            command
        };
        let (id, done) = session.start_shell("  make test ", launch).unwrap();
        let row = done.recv_timeout(DEADLINE).unwrap();
        assert_eq!(row.id, id);
        assert_eq!(row.text, "make test");
        assert_eq!(
            row.detail.as_deref(),
            Some(format!("out\nerr\n{folder}\n").as_str())
        );
        assert_eq!(row.status.as_deref(), Some("failed"));
        assert_eq!(row.exit_code, Some(3));
        let state = session.shared.lock().unwrap();
        assert_eq!(state.snapshot.item(&id), Some(&row));
        assert_eq!(state.shell_context, vec![context(&row)]);
        drop(state);

        session.send("/compact", &[]).unwrap();
        assert_eq!(session.shared.lock().unwrap().shell_context.len(), 1);
        session.send("why did it fail?", &[]).unwrap();
        assert!(session.shared.lock().unwrap().shell_context.is_empty());
        session.stop();
    }

    #[cfg(unix)]
    #[test]
    fn stopping_a_command_ends_its_row_as_stopped() {
        let session = session_in(vec![folder()]);
        let (id, done) = session
            .start_shell("sleep", sh("echo started; sleep 60"))
            .unwrap();
        session.stop_shell(&id).unwrap();
        let row = done.recv_timeout(DEADLINE).unwrap();
        assert_eq!(row.status.as_deref(), Some(STOPPED));
        assert_eq!(row.exit_code, None);
        assert!(session.stop_shell(&id).is_err());
        assert!(context(&row).contains(STOPPED_RESULT));
        session.stop();
    }

    #[cfg(unix)]
    #[test]
    fn a_closed_chat_stops_its_commands_and_keeps_no_context() {
        let session = session_in(vec![folder()]);
        let (_, done) = session.start_shell("sleep", sh("sleep 60")).unwrap();
        session.stop();
        let row = done.recv_timeout(DEADLINE).unwrap();
        assert_eq!(row.status.as_deref(), Some(STOPPED));
        assert!(session.shared.lock().unwrap().shell_context.is_empty());
        assert!(session.start_shell("true", sh("true")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_command_whose_row_left_the_conversation_leaves_no_context() {
        let session = session_in(vec![folder()]);
        let (id, done) = session.start_shell("sleep", sh("sleep 60")).unwrap();
        session.shared.lock().unwrap().snapshot.items.clear();
        session.stop_shell(&id).unwrap();
        let row = done.recv_timeout(DEADLINE).unwrap();
        assert_eq!(row.status.as_deref(), Some(STOPPED));
        let state = session.shared.lock().unwrap();
        assert!(state.snapshot.items.is_empty() && state.shell_context.is_empty());
        drop(state);
        session.stop();
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_closes_its_output_is_waited_for_until_it_exits() {
        let session = session_in(vec![folder()]);
        let (_, done) = session
            .start_shell("detach", sh("exec >/dev/null; sleep 0.2; exit 4"))
            .unwrap();
        let row = done.recv_timeout(DEADLINE).unwrap();
        assert_eq!(
            (row.status.as_deref(), row.exit_code),
            (Some("failed"), Some(4))
        );
        session.stop();
    }

    #[test]
    fn a_command_needs_text_and_a_folder() {
        let session = session_in(Vec::new());
        assert!(session.start_shell("  ", sh("true")).is_err());
        assert!(session.start_shell("true", sh("true")).is_err());
        session.shared.lock().unwrap().snapshot.status = ChatStatus::Exited { code: None };
        assert!(session.start_shell("true", sh("true")).is_err());
    }

    fn app_with_tab_chat(folder: String) -> tauri::App<tauri::test::MockRuntime> {
        use tauri::Manager;
        let app = tauri::test::mock_builder()
            .manage(ChatRegistry::default())
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let registry = app.state::<ChatRegistry>();
        crate::chat::test_support::insert_live_tab_session(
            &registry,
            "t1",
            "claude",
            Some("t2"),
            None,
        );
        registry
            .with_session("t1", "claude@t2", |session| {
                let dir = std::env::temp_dir().join(format!("wtm-shell-{}", uuid::Uuid::new_v4()));
                session.shared.lock().unwrap().turns =
                    TurnTracker::new(Checkpoints::new(&dir), vec![folder], None);
                Ok(())
            })
            .unwrap();
        app
    }

    #[cfg(unix)]
    #[test]
    fn a_tab_chat_runs_a_command_and_answers_once_it_ends_when_asked() {
        use tauri::Manager;
        let app = app_with_tab_chat(folder());
        let registry = app.state::<ChatRegistry>();
        let run = |wait, script| {
            tauri::async_runtime::block_on(run_in(
                &registry,
                "t1",
                "claude@t2",
                " ls ",
                wait,
                sh(script),
            ))
        };
        let finished = run(true, "echo hi").unwrap();
        assert_eq!(
            (
                finished.command.as_str(),
                finished.status.as_str(),
                finished.exit_code
            ),
            ("ls", "completed", Some(0))
        );
        assert_eq!(finished.output.as_deref(), Some("hi\n"));
        let started = run(false, "sleep 60").unwrap();
        assert_eq!(
            (started.command.as_str(), started.status.as_str()),
            ("ls", RUNNING)
        );
        let stop = |id: &str| {
            chat_shell_stop(
                app.state(),
                "t1".into(),
                "claude".into(),
                id.into(),
                Some("t2".into()),
            )
        };
        stop(&started.id).unwrap();
        assert!(stop(&started.id).is_err());
        let missing = chat_shell(
            app.handle().clone(),
            app.state(),
            "t9".into(),
            "claude".into(),
            "ls".into(),
            None,
            None,
        );
        assert!(tauri::async_runtime::block_on(missing).is_err());
    }

    #[test]
    fn a_finished_row_reads_as_its_run() {
        let long = ShellRun::from(row(&"x".repeat(CLI_OUTPUT_LIMIT + 1), "completed", Some(0)));
        assert!(long
            .output
            .unwrap()
            .starts_with("[1 earlier bytes omitted]\n"));
        let run = ShellRun::from(row("ok", "completed", Some(0)));
        assert_eq!(
            serde_json::to_value(run).unwrap(),
            serde_json::json!({
                "id": "shell-1",
                "command": "make test",
                "status": "completed",
                "exitCode": 0,
                "output": "ok",
            })
        );
    }
}
