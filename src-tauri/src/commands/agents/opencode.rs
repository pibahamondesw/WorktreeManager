//! OpenCode. The chat speaks ACP to `opencode acp`; the HTTP API of the same process, on a port
//! the app picks and behind a password it generates, gives what ACP lacks: the id of a live user
//! message, renaming, the summaries a compaction left, its subagents' permissions and its
//! question tool. Conversations live in the user's own
//! OpenCode database, shared with its terminal, so names and archived ones match there. They are
//! listed, archived, renamed while closed and forked over the HTTP API of a short-lived
//! `opencode serve`, because ACP lists archived ones too and has no rename, archive or fork at a
//! message.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::permission::{PermissionMode, PermissionPolicy};
use super::{
    AgentAdapter, AgentCapabilities, ChatRequest, ConversationFork, ForkLaunch, ForkMethod,
    ForkRequest, LaunchContext, LaunchSpec,
};
use crate::commands::agent_alerts::AlertHooks;
use crate::commands::agent_usage::{NoUsage, UsageSource};
use crate::commands::chat::acp::{
    compactions, initialize_params, replayed_items, AcpHooks, AcpProvider, HookAnswer, HookRequest,
    Wake,
};
use crate::commands::chat::{
    exchange, truncate, ChatItem, Launch, SessionList, SessionSummary, LIST_LIMIT,
};
use crate::commands::code_server::runtime::random_id;
use crate::commands::embedded::{loopback_client, poll_until_ready, ServerProcess};
use crate::commands::login_shell::{cli_available, LoginShell};
use crate::commands::token_usage::{opencode::OpenCodeTokenUsage, TokenUsageSource};

#[path = "opencode_requests.rs"]
mod requests;
#[path = "opencode_permission.rs"]
mod session_rules;
use requests::HttpRequests;

const MINIMUM_VERSION: [u64; 3] = [1, 18, 0];
const USERNAME: &str = "opencode";
const PASSWORD_ENV: &str = "OPENCODE_SERVER_PASSWORD";
const USERNAME_ENV: &str = "OPENCODE_SERVER_USERNAME";
const CONFIG_ENV: &str = "OPENCODE_CONFIG_CONTENT";
const QUESTION_TOOL_ENV: &str = "OPENCODE_ENABLE_QUESTION_TOOL";
const HOSTNAME: &str = "127.0.0.1";
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// How far back the user message of a turn is looked for: each step of a turn is a message.
const RECENT_MESSAGES: &str = "100";
const COMPACT_COMMAND: &str = "/compact";

/// Programs whose version was found supported, so the catalog does not probe it again.
static SUPPORTED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

pub struct OpenCode {
    program: String,
    data_home: Option<PathBuf>,
}

impl OpenCode {
    pub(crate) fn new(program: impl Into<String>, data_home: Option<PathBuf>) -> Self {
        Self {
            program: program.into(),
            data_home,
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

    /// The chat of `resume`, or of a new conversation, with the HTTP API of its own process. ACP
    /// prompts cannot carry a JSON schema, so the provider holds replies to `output_schema`.
    fn launch(&self, request: ChatRequest) -> Result<Launch, String> {
        let unattended = matches!(request.permission, PermissionPolicy::Unattended(_));
        let opening = match &request.permission {
            PermissionPolicy::Interactive => Opening::Reopen,
            PermissionPolicy::Unattended(policy) => {
                Opening::Restrict(session_rules::unattended_rules(policy)?)
            }
        };
        let api = Api::new()?;
        let command = self.command(&["acp"], &request.cwd, &request.extra_dirs, &api);
        let mut provider = AcpProvider::new(request.cwd, request.resume)
            .continuing(request.handoff)
            .held_to(request.output_schema.as_ref())?
            .with_hooks(Box::new(SessionApi::new(api, opening)));
        if request.pinned {
            provider = provider.pinned();
        }
        if unattended {
            provider = provider.without_lasting_approvals();
        }
        Ok(Launch {
            command,
            provider: Box::new(provider),
            history: Vec::new(),
        })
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
            fork: Some(ForkMethod::Relaunch),
            review: false,
            rename: true,
            archive: true,
            models: true,
            effort: true,
            permission_modes: &[PermissionMode::Interactive, PermissionMode::Unattended],
            interrupt: true,
            steer: true,
            compact: true,
            images: true,
            headless: true,
            tool_rules: true,
            classifier_approval: false,
            read_only: true,
            structured_output: true,
        }
    }

    fn chat_launch(&self, request: ChatRequest) -> Result<Launch, String> {
        self.require_cli()?;
        self.launch(request)
    }

    fn fork_method(&self) -> ForkMethod {
        ForkMethod::Relaunch
    }

    /// OpenCode copies the messages before `item_id` into a conversation it names, giving each
    /// copy a new id; the chat then resumes the copy.
    fn fork_launch(&self, request: ForkRequest) -> Result<ForkLaunch, String> {
        self.require_cli()?;
        let (fork, copied) = self
            .with_server(request.cwd, |api| {
                fork(api, request.source, request.item_id)
            })
            .map_err(|error| format!("Cannot rewind the OpenCode conversation: {error}"))?;
        let handoff = request
            .handoff
            .filter(|_| copied.is_empty())
            .map(String::from);
        let launch = self.launch(ChatRequest {
            cwd: request.cwd.to_string(),
            extra_dirs: request.extra_dirs.to_vec(),
            resume: Some(fork.clone()),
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
            conversation: fork,
            copied,
        })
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
            can_rename: true,
            can_archive: true,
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
        let api = Api::new()?;
        let updates = RefCell::new(Vec::new());
        let summaries = RefCell::new(HashSet::new());
        exchange(self.command(&["acp"], cwd, &[], &api), &lines, |message| {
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
                None => {
                    summaries.replace(summary_ids(&api, id));
                    Ok(Value::Null)
                }
            })
        })?;
        Ok(compactions(
            replayed_items(&updates.into_inner()),
            &summaries.into_inner(),
        ))
    }

    fn rename_session(&self, cwd: &str, id: &str, title: &str) -> Result<(), String> {
        self.require_cli()?;
        self.with_server(cwd, |api| api.rename(id, title))
    }

    fn archive_session(&self, cwd: &str, id: &str) -> Result<(), String> {
        self.require_cli()?;
        self.with_server(cwd, |api| api.archive(id))
    }

    fn live_session_renames_itself(&self) -> bool {
        true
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

    fn token_usage_source(&self) -> Box<dyn TokenUsageSource> {
        Box::new(OpenCodeTokenUsage::new(self.data_home.clone()))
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

    /// Errors name the request's status, never its address or password.
    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> Result<Value, String> {
        let url = reqwest::Url::parse_with_params(
            &format!("http://{HOSTNAME}:{}{path}", self.port),
            query,
        )
        .map_err(|error| error.to_string())?;
        let mut request = loopback_client(Some(HTTP_TIMEOUT))
            .request(method, url)
            .basic_auth(USERNAME, Some(&self.password));
        if let Some(body) = body {
            request = request.json(&body);
        }
        request
            .send()
            .and_then(|response| response.error_for_status())
            .and_then(|response| response.json())
            .map_err(|error| error.without_url().to_string())
    }

    fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value, String> {
        self.request(reqwest::Method::GET, path, query, None)
    }

    /// Fails unless the conversation's rules now end with `rules`: an OpenCode that accepts the
    /// change but does not keep them would otherwise run the session without them.
    fn add_permissions(&self, session_id: &str, rules: Vec<Value>) -> Result<(), String> {
        let path = format!("/session/{session_id}");
        let change = json!({ "permission": &rules });
        let session = self.request(reqwest::Method::PATCH, &path, &[], Some(change))?;
        let stored = session["permission"].as_array().map(Vec::as_slice);
        if stored.is_some_and(|stored| stored.ends_with(&rules)) {
            Ok(())
        } else {
            Err("OpenCode did not keep them".into())
        }
    }

    fn messages(&self, session_id: &str) -> Result<Value, String> {
        self.get(&format!("/session/{session_id}/message"), &[])
    }

    fn update_session(&self, session_id: &str, change: Value) -> Result<(), String> {
        let path = format!("/session/{session_id}");
        self.request(reqwest::Method::PATCH, &path, &[], Some(change))
            .map(|_| ())
    }

    fn rename(&self, session_id: &str, title: &str) -> Result<(), String> {
        self.update_session(session_id, json!({ "title": title }))
            .map_err(|error| format!("Cannot rename the OpenCode conversation: {error}"))
    }

    fn archive(&self, session_id: &str) -> Result<(), String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64);
        self.update_session(session_id, json!({ "time": { "archived": now } }))
            .map_err(|error| format!("Cannot archive the OpenCode conversation: {error}"))
    }

    fn post(&self, path: &str, body: &Value) -> Result<(), String> {
        self.request(reqwest::Method::POST, path, &[], Some(body.clone()))
            .map(drop)
    }

    /// A response that stays open, such as the event stream.
    fn open(&self, path: &str) -> Result<reqwest::blocking::Response, String> {
        loopback_client(None)
            .get(format!("http://{HOSTNAME}:{}{path}", self.port))
            .basic_auth(USERNAME, Some(&self.password))
            .send()
            .and_then(|response| response.error_for_status())
            .map_err(|error| error.without_url().to_string())
    }

    fn healthy(&self) -> bool {
        self.get("/global/health", &[]).is_ok()
    }
}

/// What a chat does to the permissions of the conversation it opens.
enum Opening {
    /// An unattended session adds its step's rules, so they hold before its first message.
    Restrict(Vec<Value>),
    /// The owner's chat asks again for what earlier steps decided.
    Reopen,
}

/// The HTTP API of the process that holds a chat.
struct SessionApi {
    api: Arc<Api>,
    requests: HttpRequests,
    opening: Opening,
}

impl SessionApi {
    fn new(api: Api, opening: Opening) -> Self {
        let api = Arc::new(api);
        Self {
            requests: HttpRequests::new(api.clone()),
            api,
            opening,
        }
    }

    /// Leaves the step's rules in place when they cannot be read or changed: the calls they
    /// decided keep failing instead of running unasked.
    fn reopen(&self, session_id: &str) {
        let Ok(session) = self.api.get(&format!("/session/{session_id}"), &[]) else {
            return;
        };
        let rules = session_rules::reopened_rules(&session["permission"]);
        if !rules.is_empty() {
            let _ = self.api.add_permissions(session_id, rules);
        }
    }
}

impl AcpHooks for SessionApi {
    fn last_user_message_id(&self, session_id: &str) -> Option<String> {
        let path = format!("/session/{session_id}/message");
        let messages = self.api.get(&path, &[("limit", RECENT_MESSAGES)]).ok()?;
        last_user_message(&messages)
    }

    fn compact_command(&self) -> Option<&'static str> {
        Some(COMPACT_COMMAND)
    }

    fn summaries(&self, session_id: &str) -> HashSet<String> {
        summary_ids(&self.api, session_id)
    }

    fn rename(&self, session_id: &str, title: &str) -> Result<(), String> {
        self.api.rename(session_id, title)
    }

    fn session_opened(&mut self, session_id: &str) -> Result<(), String> {
        match &self.opening {
            Opening::Restrict(rules) => self
                .api
                .add_permissions(session_id, rules.clone())
                .map_err(|error| {
                    format!(
                        "Cannot apply the step's permissions to the OpenCode conversation: {error}"
                    )
                }),
            Opening::Reopen => {
                self.reopen(session_id);
                Ok(())
            }
        }
    }

    fn watch(&mut self, session_id: &str, wake: Wake) {
        self.requests.watch(session_id, wake);
    }

    fn requests(&mut self) -> Vec<HookRequest> {
        self.requests.take()
    }

    fn answer(&mut self, id: &str, answer: HookAnswer) {
        self.requests.answer(id, answer);
    }
}

/// Forks `source` before its message `item_id`: the fork's id and each copied message's id paired
/// with its copy's. A fork that cannot be read is archived, so it does not linger in the list.
fn fork(api: &Api, source: &str, item_id: &str) -> Result<(String, Vec<(String, String)>), String> {
    let messages = api.messages(source)?;
    if !message_ids(&messages).any(|id| id == item_id) {
        return Err("OpenCode has no id for this message yet".into());
    }
    let forked = api.request(
        reqwest::Method::POST,
        &format!("/session/{source}/fork"),
        &[],
        Some(json!({ "messageID": item_id })),
    )?;
    let fork = forked["id"]
        .as_str()
        .ok_or("OpenCode did not name the fork")?
        .to_string();
    let copies = api.messages(&fork).inspect_err(|_| {
        let _ = api.archive(&fork);
    })?;
    let copied = message_ids(&messages)
        .zip(message_ids(&copies))
        .map(|(from, to)| (from.to_string(), to.to_string()))
        .collect();
    Ok((fork, copied))
}

fn message_ids(messages: &Value) -> impl Iterator<Item = &str> {
    messages
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message["info"]["id"].as_str())
}

/// The assistant messages of `session_id` that summarize the conversation before them, with the
/// reasoning parts a replay names on their own; none when OpenCode cannot be read.
fn summary_ids(api: &Api, session_id: &str) -> HashSet<String> {
    let messages = api.messages(session_id).unwrap_or_default();
    messages
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["info"]["summary"] == true)
        .flat_map(|message| {
            let reasoning = message["parts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|part| part["type"] == "reasoning")
                .filter_map(|part| part["id"].as_str());
            message["info"]["id"].as_str().into_iter().chain(reasoning)
        })
        .map(String::from)
        .collect()
}

/// Peer worktrees of the task are readable and writable without a prompt; OpenCode has no
/// multi-root workspaces, so they are allowed as external directories.
fn task_config(peers: &[PathBuf]) -> Value {
    let rules: serde_json::Map<String, Value> = peers
        .iter()
        .map(|peer| (format!("{}/**", peer.display()), json!("allow")))
        .collect();
    json!({ "permission": { "external_directory": rules } })
}

/// Below the ports the system assigns on its own, so no other connection takes the port while
/// OpenCode starts.
const PORTS: std::ops::Range<u32> = 20_000..32_768;

/// Each call starts after the previous one, so two launches never get the same port. The process
/// id keeps two running apps apart.
fn free_port() -> Result<u16, String> {
    static LAUNCHES: AtomicU32 = AtomicU32::new(0);
    let count = PORTS.end - PORTS.start;
    first_free((0..count).map(|_| {
        let offset = std::process::id().wrapping_add(LAUNCHES.fetch_add(1, Ordering::Relaxed));
        (PORTS.start + offset % count) as u16
    }))
}

fn first_free(mut ports: impl Iterator<Item = u16>) -> Result<u16, String> {
    ports
        .find(|port| TcpListener::bind((HOSTNAME, *port)).is_ok())
        .ok_or("No free port for OpenCode".to_string())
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
