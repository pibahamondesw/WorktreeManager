//! OpenCode. The chat speaks ACP to `opencode acp`; the HTTP API of the same process, on a port
//! the app picks and behind a password it generates, gives what ACP lacks: the id of a live user
//! message. Conversations live in the user's own OpenCode database, shared with its terminal, and
//! are listed over HTTP because ACP lists archived ones too. Its chat stays out of the composer
//! (`headless: false`) until it supports every chat feature.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde_json::{json, Value};

use super::permission::PermissionMode;
use super::{
    AgentAdapter, AgentCapabilities, ChatRequest, ConversationFork, ForkMethod, LaunchContext,
    LaunchSpec,
};
use crate::commands::agent_alerts::AlertHooks;
use crate::commands::agent_usage::{NoUsage, UsageSource};
use crate::commands::chat::acp::{initialize_params, replayed_items, AcpHooks, AcpProvider};
use crate::commands::chat::{
    exchange, truncate, ChatItem, Launch, SessionList, SessionSummary, LIST_LIMIT,
};
use crate::commands::code_server::runtime::random_id;
use crate::commands::embedded::{loopback_client, poll_until_ready, ServerProcess};
use crate::commands::login_shell::{cli_available, LoginShell};
use crate::commands::opencode::server::{task_config, USERNAME};

const MINIMUM_VERSION: [u64; 3] = [1, 18, 0];
const PASSWORD_ENV: &str = "OPENCODE_SERVER_PASSWORD";
const USERNAME_ENV: &str = "OPENCODE_SERVER_USERNAME";
const CONFIG_ENV: &str = "OPENCODE_CONFIG_CONTENT";
const QUESTION_TOOL_ENV: &str = "OPENCODE_ENABLE_QUESTION_TOOL";
const HOSTNAME: &str = "127.0.0.1";
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// How far back the user message of a turn is looked for: each step of a turn is a message.
const RECENT_MESSAGES: &str = "100";

/// Programs whose version was found supported, so the catalog does not probe it again.
static SUPPORTED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

pub struct OpenCode {
    program: String,
}

impl OpenCode {
    pub(crate) fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
        }
    }

    fn require_cli(&self) -> Result<(), String> {
        if self.installed() {
            Ok(())
        } else {
            Err(format!(
                "opencode CLI {} or newer not found on PATH (see Doctor)",
                MINIMUM_VERSION.map(|part| part.to_string()).join(".")
            ))
        }
    }

    fn supported_version(&self) -> bool {
        let cached = || SUPPORTED.lock().unwrap_or_else(PoisonError::into_inner);
        if cached().contains(&self.program) {
            return true;
        }
        let output = LoginShell::program(&self.program, ["--version"])
            .command()
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        let found = output.is_ok_and(|output| {
            output.status.success()
                && parse_version(&String::from_utf8_lossy(&output.stdout))
                    .is_some_and(|version| version >= MINIMUM_VERSION)
        });
        if found {
            cached().insert(self.program.clone());
        }
        found
    }

    /// `opencode <args>` in `cwd`, its HTTP API behind `api`'s password and the task's other
    /// worktrees allowed as external directories.
    fn command(&self, args: &[&str], cwd: &str, extra_dirs: &[String], api: &Api) -> Command {
        let peers: Vec<PathBuf> = extra_dirs.iter().map(PathBuf::from).collect();
        let port = api.port.to_string();
        let mut command = LoginShell::program(
            &self.program,
            args.iter()
                .copied()
                .chain(["--hostname", HOSTNAME, "--port", &port]),
        )
        .current_dir(cwd)
        .env(PASSWORD_ENV, &api.password)
        .env(QUESTION_TOOL_ENV, "1")
        .env(CONFIG_ENV, task_config(&peers).to_string())
        .command();
        command.env_remove(USERNAME_ENV);
        command
    }

    /// Runs `read` against a short-lived `opencode serve` in `cwd`, stopped when it returns.
    fn with_server<T>(
        &self,
        cwd: &str,
        read: impl FnOnce(&Api) -> Result<T, String>,
    ) -> Result<T, String> {
        let api = Api::new()?;
        let server = ServerProcess::default();
        let mut command = self.command(&["serve"], cwd, &[], &api);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        server.spawn(&mut command)?;
        poll_until_ready(&server, || Ok(api.healthy().then_some(())))?
            .ok_or("OpenCode did not start")?;
        read(&api)
    }
}

impl AgentAdapter for OpenCode {
    fn id(&self) -> &'static str {
        "opencode"
    }

    fn label(&self) -> &'static str {
        "OpenCode"
    }

    fn installed(&self) -> bool {
        cli_available(&self.program) && self.supported_version()
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            fork: None,
            review: false,
            rename: false,
            archive: false,
            models: true,
            effort: true,
            permission_modes: &[PermissionMode::Interactive],
            interrupt: true,
            steer: false,
            compact: false,
            images: true,
            headless: false,
            tool_rules: false,
            classifier_approval: false,
            read_only: false,
            structured_output: false,
        }
    }

    fn chat_launch(&self, request: ChatRequest) -> Result<Launch, String> {
        self.require_cli()?;
        let api = Api::new()?;
        let command = self.command(&["acp"], &request.cwd, &request.extra_dirs, &api);
        let mut provider = AcpProvider::new(request.cwd, request.resume)
            .continuing(request.handoff)
            .with_hooks(Box::new(UserMessageIds(api)));
        if request.pinned {
            provider = provider.pinned();
        }
        Ok(Launch {
            command,
            provider: Box::new(provider),
            history: Vec::new(),
        })
    }

    fn fork_method(&self) -> ForkMethod {
        ForkMethod::Relaunch
    }

    fn terminal_launch(&self, ctx: &LaunchContext) -> Result<LaunchSpec, String> {
        self.require_cli()?;
        let peers: Vec<PathBuf> = ctx.extra_dirs.iter().map(PathBuf::from).collect();
        Ok(LoginShell::program(&self.program, [ctx.canonical_dir])
            .current_dir(ctx.canonical_dir)
            .env(CONFIG_ENV, task_config(&peers).to_string())
            .terminal())
    }

    fn sessions(&self, cwd: &str, current: Option<&str>) -> Result<SessionList, String> {
        self.require_cli()?;
        let sessions = self.with_server(cwd, |api| {
            api.get("/session", &[("directory", cwd)])
                .map_err(|error| format!("Cannot list OpenCode sessions: {error}"))
        })?;
        Ok(SessionList {
            sessions: summaries(&sessions, current),
            can_rename: false,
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
        let lines = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": initialize_params() }),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "session/load",
                "params": { "sessionId": id, "cwd": cwd, "mcpServers": [] },
            }),
        ];
        let updates = RefCell::new(Vec::new());
        exchange(
            self.command(&["acp"], cwd, &[], &Api::new()?),
            &lines,
            |message| {
                if message["method"] == "session/update" {
                    updates
                        .borrow_mut()
                        .push(message["params"]["update"].clone());
                    return None;
                }
                (message["id"] == 2).then(|| match message.get("error") {
                    Some(error) => Err(error["message"]
                        .as_str()
                        .unwrap_or("OpenCode error")
                        .to_string()),
                    None => Ok(Value::Null),
                })
            },
        )?;
        Ok(replayed_items(&updates.into_inner()))
    }

    fn rename_session(&self, _cwd: &str, _id: &str, _title: &str) -> Result<(), String> {
        Err("OpenCode conversations cannot be renamed yet".into())
    }

    fn live_session_renames_itself(&self) -> bool {
        false
    }

    fn alert_hooks(&self) -> AlertHooks {
        AlertHooks {
            agent: "opencode",
            config: std::env::temp_dir().join("wtm-opencode-agent-hooks.json"),
            specs: &[],
            async_handlers: false,
        }
    }

    fn usage_source(&self) -> Box<dyn UsageSource> {
        Box::new(NoUsage)
    }
}

/// The HTTP API of an OpenCode process the app started.
struct Api {
    port: u16,
    password: String,
}

impl Api {
    fn new() -> Result<Self, String> {
        Ok(Self {
            port: free_port()?,
            password: random_id()?,
        })
    }

    fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value, String> {
        let url = reqwest::Url::parse_with_params(
            &format!("http://{HOSTNAME}:{}{path}", self.port),
            query,
        )
        .map_err(|error| error.to_string())?;
        loopback_client(Some(HTTP_TIMEOUT))
            .get(url)
            .basic_auth(USERNAME, Some(&self.password))
            .send()
            .and_then(|response| response.error_for_status())
            .and_then(|response| response.json())
            .map_err(|error| error.without_url().to_string())
    }

    fn healthy(&self) -> bool {
        self.get("/global/health", &[]).is_ok()
    }
}

struct UserMessageIds(Api);

impl AcpHooks for UserMessageIds {
    fn last_user_message_id(&self, session_id: &str) -> Option<String> {
        let path = format!("/session/{session_id}/message");
        let messages = self.0.get(&path, &[("limit", RECENT_MESSAGES)]).ok()?;
        last_user_message(&messages)
    }
}

fn free_port() -> Result<u16, String> {
    TcpListener::bind((HOSTNAME, 0))
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .map_err(|error| format!("No free port for OpenCode: {error}"))
}

/// The version `opencode --version` printed last, as `[major, minor, patch]`.
fn parse_version(output: &str) -> Option<[u64; 3]> {
    let line = output.lines().rev().find(|line| !line.trim().is_empty())?;
    let token = line.split_whitespace().last()?.trim_start_matches('v');
    let core = token.split(['-', '+']).next()?;
    let parts: Vec<u64> = core
        .split('.')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    parts.try_into().ok()
}

/// The newest message the user wrote. A compaction stores a user message with no content, and
/// one that compacts mid-turn adds, after its summary, a user message that resumes the turn.
fn last_user_message(messages: &Value) -> Option<String> {
    let messages = messages.as_array()?;
    let follows_summary =
        |index: usize| index > 0 && messages[index - 1]["info"]["summary"] == true;
    messages
        .iter()
        .enumerate()
        .rev()
        .filter(|(index, message)| message["info"]["role"] == "user" && !follows_summary(*index))
        .find(|(_, message)| {
            message["parts"]
                .as_array()
                .is_some_and(|parts| parts.iter().any(|part| part["type"] != "compaction"))
        })
        .and_then(|(_, message)| message["info"]["id"].as_str())
        .map(String::from)
}

/// The conversations started in the folder, newest first; subagent and archived ones are left out.
fn summaries(sessions: &Value, current: Option<&str>) -> Vec<SessionSummary> {
    let mut summaries: Vec<SessionSummary> = sessions
        .as_array()
        .into_iter()
        .flatten()
        .filter(|session| session["parentID"].is_null() && session["time"]["archived"].is_null())
        .filter_map(|session| {
            let id = session["id"].as_str()?;
            Some(SessionSummary {
                current: current == Some(id),
                id: id.to_string(),
                title: truncate(session["title"].as_str().unwrap_or_default()),
                updated_at: session["time"]["updated"].as_u64().unwrap_or_default() / 1000,
            })
        })
        .collect();
    summaries.sort_by_key(|summary| std::cmp::Reverse(summary.updated_at));
    summaries.truncate(LIST_LIMIT);
    summaries
}

#[cfg(test)]
#[path = "opencode_tests.rs"]
mod tests;
