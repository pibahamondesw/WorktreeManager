//! Grok Build. The chat speaks ACP to `grok agent stdio`; Grok's own ACP extensions rename its
//! conversations and fork them at a message, over a short-lived `grok agent stdio` like listing
//! and history. Conversations live in the user's Grok history, shared with its terminal, and a
//! replay names each user message, so a resumed chat can rewind to any of them. Chats run in the
//! permission mode the user's Grok and Claude settings pick; unattended ones run in the mode their
//! policy names, with its rules.

use std::cell::RefCell;
use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use serde_json::{json, Value};

use super::alerts::AlertHooks;
use super::claude::tool_rules;
use super::permission::{PermissionMode, PermissionPolicy, UnattendedMode, UnattendedPolicy};
use super::{
    AgentAdapter, AgentCapabilities, ChatRequest, ConversationFork, ForkLaunch, ForkMethod,
    ForkRequest, LaunchContext, LaunchSpec,
};
use crate::agent_usage::{NoUsage, UsageSource};
use crate::chat::acp::{initialize_params, replayed_items, sign_in_error, AcpHooks, AcpProvider};
use crate::chat::{exchange, truncate, ChatItem, Launch, SessionList, SessionSummary, LIST_LIMIT};
use crate::token_usage::{grok::GrokTokenUsage, TokenUsageSource};
use wtm_base::login_shell::{cli_available, LoginShell};
use wtm_base::process::OwnedProcess;

const SIGN_IN_PATIENCE: Duration = Duration::from_secs(600);
const FOLDER_TRUST_ENV: &str = "GROK_FOLDER_TRUST";
const AUTO_MODE_ENV: &str = "GROK_AUTO_PERMISSION_MODE";
const EDITING_TOOLS: [&str; 1] = ["Edit"];
const NO_AUTO_UPDATE: &str = "--no-auto-update";
const SIGN_IN: &str = "Sign in with `grok login` in a terminal";
const MISSING_CLI: &str = "grok CLI not found on PATH (see Doctor)";

pub struct Grok {
    program: String,
    grok_home: Option<PathBuf>,
    sign_in_patience: Duration,
}

impl Grok {
    pub fn new(program: impl Into<String>, grok_home: Option<PathBuf>) -> Self {
        Self {
            program: program.into(),
            grok_home,
            sign_in_patience: SIGN_IN_PATIENCE,
        }
    }

    #[cfg(test)]
    fn with_sign_in_patience(mut self, patience: Duration) -> Self {
        self.sign_in_patience = patience;
        self
    }

    fn require_cli(&self) -> Result<(), String> {
        if self.installed() {
            Ok(())
        } else {
            Err(MISSING_CLI.into())
        }
    }

    fn command(&self, cwd: &str) -> Command {
        self.agent(cwd).command()
    }

    fn agent(&self, cwd: &str) -> LoginShell {
        LoginShell::program(&self.program, [NO_AUTO_UPDATE, "agent", "stdio"]).current_dir(cwd)
    }

    /// Task worktrees are new checkouts Grok has never been asked to trust, and without trust it
    /// skips the repository's instructions, skills and hooks, as no other chat agent does. Only
    /// the chat needs them; reading a conversation must not run the repository's hooks.
    fn chat_command(&self, cwd: &str, permission: &PermissionPolicy) -> Command {
        let PermissionPolicy::Unattended(policy) = permission else {
            return self.agent(cwd).env(FOLDER_TRUST_ENV, "0").command();
        };
        let mut shell = LoginShell::program(&self.program, unattended_args(policy))
            .current_dir(cwd)
            .env(FOLDER_TRUST_ENV, "0");
        if policy.mode == UnattendedMode::Strict {
            shell = shell.env(AUTO_MODE_ENV, "0");
        }
        shell.command()
    }

    /// The result of `method` sent to a short-lived agent in `cwd`, with the session updates it
    /// sent before answering.
    fn ask(&self, cwd: &str, method: &str, params: Value) -> Result<(Value, Vec<Value>), String> {
        let lines = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": initialize_params() }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": method, "params": params }),
        ];
        let updates = RefCell::new(Vec::new());
        let result = exchange(self.command(cwd), &lines, |message| {
            if message["method"] == "session/update" {
                updates
                    .borrow_mut()
                    .push(message["params"]["update"].clone());
                return None;
            }
            let answer = message["id"] == 2 && message.get("method").is_none();
            answer.then(|| match message.get("error") {
                Some(error) => Err(error_message(error)),
                None => Ok(message["result"].clone()),
            })
        })?;
        Ok((result, updates.into_inner()))
    }

    fn load(&self, cwd: &str, id: &str) -> Result<Vec<Value>, String> {
        let params = json!({ "sessionId": id, "cwd": cwd, "mcpServers": [] });
        self.ask(cwd, "session/load", params)
            .map(|(_, updates)| updates)
    }

    /// A new conversation holding `source`'s turns up to `last` (the prompt index of the last one
    /// kept), or an empty one when none is kept.
    fn fork(&self, cwd: &str, source: &str, last: Option<u64>) -> Result<String, String> {
        let (method, params, field) = match last {
            Some(index) => (
                "_x.ai/session/fork",
                json!({
                    "sourceSessionId": source, "sourceCwd": cwd, "newCwd": cwd,
                    "targetPromptIndex": index,
                }),
                "newSessionId",
            ),
            None => (
                "session/new",
                json!({ "cwd": cwd, "mcpServers": [] }),
                "sessionId",
            ),
        };
        let (result, _) = self.ask(cwd, method, params)?;
        result[field]
            .as_str()
            .map(String::from)
            .ok_or_else(|| "Grok Build did not name the fork".into())
    }
}

impl AgentAdapter for Grok {
    fn id(&self) -> &'static str {
        "grok"
    }

    fn label(&self) -> &'static str {
        "Grok Build"
    }

    fn installed(&self) -> bool {
        cli_available(&self.program)
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            fork: Some(ForkMethod::Relaunch),
            review: false,
            rename: true,
            archive: false,
            models: true,
            effort: true,
            permission_modes: &[PermissionMode::Interactive, PermissionMode::Unattended],
            interrupt: true,
            steer: true,
            compact: false,
            images: true,
            headless: true,
            tool_rules: true,
            classifier_approval: true,
            read_only: true,
            structured_output: true,
        }
    }

    fn chat_launch(&self, request: ChatRequest) -> Result<Launch, String> {
        self.require_cli()?;
        if let PermissionPolicy::Unattended(policy) = &request.permission {
            refuse_split_rules(policy)?;
        }
        let mut provider = AcpProvider::new(request.cwd.clone(), request.resume)
            .continuing(request.handoff)
            .held_to(request.output_schema.as_ref())?
            .with_hooks(Box::<GrokExtensions>::default());
        if request.pinned {
            provider = provider.pinned();
        }
        if let PermissionPolicy::Unattended(policy) = &request.permission {
            provider = provider
                .without_lasting_approvals()
                .opened_with(session_meta(policy));
        }
        Ok(Launch {
            command: self.chat_command(&request.cwd, &request.permission),
            provider: Box::new(provider),
            history: Vec::new(),
        })
    }

    fn fork_method(&self) -> ForkMethod {
        ForkMethod::Relaunch
    }

    /// Grok copies the turns before `item_id` into a conversation it names, keeping each
    /// message's id; the chat then resumes the copy.
    fn fork_launch(&self, request: ForkRequest) -> Result<ForkLaunch, String> {
        self.require_cli()?;
        let rewind = |error: String| format!("Cannot rewind the Grok Build conversation: {error}");
        let updates = self.load(request.cwd, request.source).map_err(rewind)?;
        let kept = messages_before(&updates, request.item_id)
            .ok_or_else(|| rewind("Grok Build has no id for this message yet".into()))?;
        let last = kept.last().map(|(_, index)| *index);
        let conversation = self
            .fork(request.cwd, request.source, last)
            .map_err(rewind)?;
        let handoff = request
            .handoff
            .filter(|_| kept.is_empty())
            .map(String::from);
        let launch = self.chat_launch(ChatRequest {
            cwd: request.cwd.to_string(),
            extra_dirs: request.extra_dirs.to_vec(),
            resume: Some(conversation.clone()),
            pinned: true,
            fork: None,
            handoff,
            permission: PermissionPolicy::Interactive,
            output_schema: None,
            name: None,
        })?;
        Ok(ForkLaunch {
            launch,
            source: request.source.to_string(),
            conversation,
            copied: kept.into_iter().map(|(id, _)| (id.clone(), id)).collect(),
        })
    }

    fn terminal_launch(&self, ctx: &LaunchContext) -> Result<LaunchSpec, String> {
        self.require_cli()?;
        Ok(LoginShell::program(&self.program, [] as [&str; 0])
            .current_dir(ctx.canonical_dir)
            .terminal())
    }

    fn sessions(&self, cwd: &str, current: Option<&str>) -> Result<SessionList, String> {
        self.require_cli()?;
        let (listed, _) = self
            .ask(cwd, "session/list", json!({ "cwd": cwd }))
            .map_err(|error| format!("Cannot list Grok Build conversations: {error}"))?;
        Ok(SessionList {
            sessions: summaries(&listed["sessions"], current),
            can_rename: true,
            can_archive: false,
        })
    }

    fn history(
        &self,
        cwd: &str,
        id: &str,
        _fork: Option<&ConversationFork>,
    ) -> Result<Vec<ChatItem>, String> {
        self.require_cli()?;
        Ok(replayed_items(&self.load(cwd, id)?))
    }

    fn rename_session(&self, cwd: &str, id: &str, title: &str) -> Result<(), String> {
        self.require_cli()?;
        let params = json!({ "sessionId": id, "title": title });
        self.ask(cwd, "_x.ai/session/rename", params)
            .map(drop)
            .map_err(|error| format!("Cannot rename the Grok Build conversation: {error}"))
    }

    /// `grok login` prints its sign-in page instead of opening it when it has no terminal, and
    /// exits once the user finishes there. ACP's `authenticate` waits without opening anything.
    fn sign_in(&self, cwd: &str, open: &dyn Fn(&str)) -> Result<(), String> {
        self.require_cli()?;
        let command = LoginShell::program(&self.program, [NO_AUTO_UPDATE, "login"])
            .current_dir(cwd)
            .command();
        log_in(command, open, self.sign_in_patience)
            .map_err(|error| format!("Cannot sign in to Grok Build: {error}"))
    }

    /// Grok keeps a conversation renamed from another process, so no rename needs the live one.
    fn live_session_renames_itself(&self) -> bool {
        false
    }

    fn alert_hooks(&self) -> AlertHooks {
        AlertHooks {
            agent: "grok",
            config: std::env::temp_dir().join("wtm-grok-agent-hooks.json"),
            specs: &[],
            async_handlers: false,
        }
    }

    fn usage_source(&self) -> Box<dyn UsageSource> {
        Box::new(NoUsage)
    }

    fn token_usage_source(&self) -> Box<dyn TokenUsageSource> {
        Box::new(GrokTokenUsage::new(self.grok_home.clone()))
    }
}

/// Grok enforces `--allow` and `--deny` rules given before `agent stdio` in every session of the
/// process, above the user's own rules; deny wins over any allow. It runs a separate process, not
/// the shared leader those flags cannot reach.
fn unattended_args(policy: &UnattendedPolicy) -> Vec<String> {
    let (allow, deny) = tool_rules(policy, &EDITING_TOOLS);
    let rules = allow
        .into_iter()
        .flat_map(|rule| ["--allow".to_string(), rule])
        .chain(
            deny.into_iter()
                .flat_map(|rule| ["--deny".to_string(), rule]),
        );
    std::iter::once(NO_AUTO_UPDATE.to_string())
        .chain(rules)
        .chain(["agent", "--no-leader", "stdio"].map(String::from))
        .collect()
}

/// Grok reads a comma, or a space after a closing parenthesis, as the start of another rule, and
/// stops the launch on the malformed halves; refusing those rules says why.
fn refuse_split_rules(policy: &UnattendedPolicy) -> Result<(), String> {
    match policy
        .allow
        .iter()
        .chain(&policy.deny)
        .find(|rule| rule.contains(',') || rule.contains(") "))
    {
        Some(rule) => Err(format!(
            "Grok Build splits tool rules at a comma or at a space after `)`; rewrite the rule without them: {rule}"
        )),
        None => Ok(()),
    }
}

/// Grok ignores `--permission-mode` here and seeds a session's mode from the user's Grok and
/// Claude settings. `auto` asks for its classifier in the session's `_meta`; `strict` turns Auto
/// mode off for the process, so the session asks. Either way a call no rule decides reaches the
/// app as a request, which the pending timeout resolves; always-approve is never turned on.
fn session_meta(policy: &UnattendedPolicy) -> Value {
    json!({ "autoMode": policy.mode == UnattendedMode::Auto, "yoloMode": false })
}

/// Grok names the user message of a turn in its `session/prompt` result, and tells when the
/// commands and subagents it runs in the background start and end.
#[derive(Default)]
struct GrokExtensions {
    background: HashSet<String>,
}

impl AcpHooks for GrokExtensions {
    fn last_user_message_id(&self, _session_id: &str) -> Option<String> {
        None
    }

    fn prompt_message_id(&self, result: &Value) -> Option<String> {
        result["_meta"]["promptId"].as_str().map(String::from)
    }

    fn sign_in_hint(&self) -> Option<&'static str> {
        Some(SIGN_IN)
    }

    fn notified(&mut self, params: &Value) {
        let update = &params["update"];
        let (id, started) = match update["sessionUpdate"].as_str() {
            Some("task_backgrounded") => (&update["task_id"], true),
            Some("task_completed") => (&update["task_snapshot"]["task_id"], false),
            Some("subagent_spawned") => (&update["subagent_id"], true),
            Some("subagent_finished") => (&update["subagent_id"], false),
            _ => return,
        };
        let id = id.as_str().unwrap_or_default();
        if started {
            self.background.insert(id.to_string());
        } else {
            self.background.remove(id);
        }
    }

    fn works_between_turns(&self) -> bool {
        !self.background.is_empty()
    }
}

/// Runs `command`, handing `open` each page it prints, until it exits or prints nothing for
/// `patience`.
fn log_in(mut command: Command, open: &dyn Fn(&str), patience: Duration) -> Result<(), String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut process = OwnedProcess::spawn(&mut command)?;
    let output = process
        .child_mut()
        .stderr
        .take()
        .ok_or("no sign-in output")?;
    let (lines, received) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            let _ = lines.send(line);
        }
    });
    let mut last = String::from("grok login failed");
    loop {
        match received.recv_timeout(patience) {
            Ok(line) => {
                let line = line.trim();
                if line.starts_with("https://") {
                    open(line);
                } else if !line.is_empty() {
                    last = line.to_string();
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => return Err("it was not finished in time".into()),
        }
    }
    match process.child_mut().wait() {
        Ok(status) if status.success() => Ok(()),
        _ => Err(last),
    }
}

fn error_message(error: &Value) -> String {
    if let Some(hinted) = sign_in_error(error, SIGN_IN) {
        return hinted;
    }
    let message = error["message"].as_str().unwrap_or("Grok Build failed");
    match error["data"].as_str() {
        Some(detail) => format!("{message}: {detail}"),
        None => message.to_string(),
    }
}

/// The user messages a replay sent before `item_id`, with their prompt indexes; `None` when the
/// replay never named `item_id`.
fn messages_before(updates: &[Value], item_id: &str) -> Option<Vec<(String, u64)>> {
    let mut messages: Vec<(String, u64)> = Vec::new();
    for update in updates {
        if update["sessionUpdate"] != "user_message_chunk" {
            continue;
        }
        let meta = &update["_meta"];
        let (Some(id), Some(index)) = (meta["messageId"].as_str(), meta["promptIndex"].as_u64())
        else {
            continue;
        };
        if id == item_id {
            return Some(messages);
        }
        if messages.last().map(|(last, _)| last.as_str()) != Some(id) {
            messages.push((id.to_string(), index));
        }
    }
    None
}

/// The folder's conversations, newest first.
fn summaries(sessions: &Value, current: Option<&str>) -> Vec<SessionSummary> {
    let mut summaries: Vec<SessionSummary> = sessions
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|session| {
            let id = session["sessionId"].as_str()?;
            Some(SessionSummary {
                current: current == Some(id),
                id: id.to_string(),
                title: truncate(session["title"].as_str().unwrap_or_default()),
                updated_at: seconds(session["updatedAt"].as_str().unwrap_or_default()),
            })
        })
        .collect();
    summaries.sort_by_key(|summary| std::cmp::Reverse(summary.updated_at));
    summaries.truncate(LIST_LIMIT);
    summaries
}

fn seconds(timestamp: &str) -> u64 {
    timestamp
        .parse::<jiff::Timestamp>()
        .map_or(0, |time| time.as_second().max(0) as u64)
}

#[cfg(test)]
#[path = "grok_tests.rs"]
mod tests;
