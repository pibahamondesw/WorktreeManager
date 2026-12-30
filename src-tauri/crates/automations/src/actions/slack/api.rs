//! What Slack event triggers read through Slack's Web API with the owner's user token: who the
//! token belongs to, a channel's name and whether it is shared with another organization, a
//! channel's messages and thread replies, the messages that mention the owner, and the owner's
//! reactions, and a single message someone reacted to. The token is asked for on each
//! request and never leaves the `Authorization` header.

use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wtm_base::service::{send_for_json, RateLimits, Service, ServiceError, ServiceFailure};

pub(super) const API: &str = "https://slack.com/api";
const TIMEOUT: Duration = Duration::from_secs(30);
const PAGE_SIZE: &str = "200";
const MAX_PAGES: usize = 5;
const REACTION_PAGE_SIZE: &str = "100";
const MAX_REACTION_PAGES: usize = 3;
const SEARCH_PAGE_SIZE: &str = "100";
const REJECTED_TOKEN_ERRORS: [&str; 5] = [
    "invalid_auth",
    "not_authed",
    "account_inactive",
    "token_revoked",
    "token_expired",
];
const NO_ACCESS_ERRORS: [&str; 6] = [
    "missing_scope",
    "not_in_channel",
    "channel_not_found",
    "access_denied",
    "no_permission",
    "not_allowed_token_type",
];
const SERVER_ERRORS: [&str; 4] = [
    "internal_error",
    "fatal_error",
    "service_unavailable",
    "request_timeout",
];

/// Reads the Slack user token from Keychain.
pub type TokenReader = Arc<dyn Fn() -> Result<Option<String>, String> + Send + Sync>;

/// Slack's Web API as Slack event triggers reach it.
pub trait SlackApi: Send + Sync {
    /// Slack's answer to `method` with `query`, when it is `ok`.
    fn call(&self, method: &str, query: &[(&str, String)]) -> Result<Value, ServiceError>;
    /// The token calls are made with, to tell when it changes; `None` without a readable one.
    fn token(&self) -> Option<String>;
}

/// The workspace and user a token belongs to.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SlackAccount {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub team: String,
    #[serde(default)]
    pub user: String,
    #[serde(default, alias = "user_id")]
    pub user_id: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Channel {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub is_ext_shared: bool,
    #[serde(default)]
    pub is_pending_ext_shared: bool,
    #[serde(default)]
    pub is_im: bool,
    #[serde(default)]
    pub is_mpim: bool,
}

impl Channel {
    /// A direct message, with one person or several: the socket brings its messages.
    pub fn direct(&self) -> bool {
        self.is_im || self.is_mpim
    }

    /// Shared, or being shared, with another organization.
    pub fn external(&self) -> bool {
        self.is_ext_shared || self.is_pending_ext_shared
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Message {
    pub ts: String,
    #[serde(default)]
    pub thread_ts: Option<String>,
    #[serde(default)]
    pub subtype: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub bot_id: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub bot_profile: Option<BotProfile>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub latest_reply: Option<String>,
    #[serde(default)]
    pub reactions: Vec<Reaction>,
    #[serde(default)]
    pub permalink: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct BotProfile {
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Reaction {
    pub name: String,
    #[serde(default)]
    pub users: Vec<String>,
}

/// A message found by searching for mentions of the owner.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Mention {
    #[serde(default)]
    pub channel: MentionChannel,
    #[serde(flatten)]
    pub message: Message,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct MentionChannel {
    #[serde(default)]
    pub id: String,
}

/// A message the owner reacted to.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ReactedItem {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub message: Option<Message>,
}

impl ReactedItem {
    /// `<channel>:<ts>:<emoji>` of each reaction of `user` to this message.
    pub fn reactions_of<'a>(
        &'a self,
        user: &'a str,
    ) -> impl Iterator<Item = (String, &'a Message, &'a Reaction)> {
        self.message
            .iter()
            .filter(|_| self.kind == "message")
            .flat_map(move |message| {
                message
                    .reactions
                    .iter()
                    .filter(move |reaction| reaction.users.iter().any(|id| id == user))
                    .map(move |reaction| {
                        let seen = format!("{}:{}:{}", self.channel, message.ts, reaction.name);
                        (seen, message, reaction)
                    })
            })
    }
}

/// Parsed, paginated reads over a [`SlackApi`].
pub struct SlackReader {
    api: Arc<dyn SlackApi>,
}

impl SlackReader {
    pub fn new(api: Arc<dyn SlackApi>) -> Self {
        Self { api }
    }

    pub fn account(&self) -> Result<SlackAccount, ServiceError> {
        let answer = self.api.call("auth.test", &[])?;
        let account: SlackAccount = parse(answer)?;
        if account.user_id.is_empty() {
            return Err(String::from("Slack answered auth.test without a user").into());
        }
        Ok(account)
    }

    pub fn channel(&self, id: &str) -> Result<Channel, ServiceError> {
        let answer = self
            .api
            .call("conversations.info", &[("channel", id.to_string())])?;
        parse(answer["channel"].clone())
    }

    /// The messages of `channel` posted after `oldest`, newest first, as far as a few pages go.
    pub fn history(&self, channel: &str, oldest: &str) -> Result<Vec<Message>, ServiceError> {
        let query = [
            ("channel", channel.to_string()),
            ("oldest", oldest.to_string()),
        ];
        self.messages("conversations.history", &query)
    }

    /// The thread of `thread_ts`: its first message and the replies posted after `oldest`.
    pub fn replies(
        &self,
        channel: &str,
        thread_ts: &str,
        oldest: &str,
    ) -> Result<Vec<Message>, ServiceError> {
        let query = [
            ("channel", channel.to_string()),
            ("ts", thread_ts.to_string()),
            ("oldest", oldest.to_string()),
        ];
        self.messages("conversations.replies", &query)
    }

    /// The message `ts` of `channel`, at the top of the channel or in a thread.
    pub fn message(&self, channel: &str, ts: &str) -> Result<Message, ServiceError> {
        let query = [
            ("channel", channel.to_string()),
            ("latest", ts.to_string()),
            ("oldest", ts.to_string()),
            ("inclusive", "true".to_string()),
        ];
        let top = self.messages("conversations.history", &query)?;
        let found = |messages: Vec<Message>| messages.into_iter().find(|message| message.ts == ts);
        if let Some(message) = found(top) {
            return Ok(message);
        }
        let query = [
            ("channel", channel.to_string()),
            ("ts", ts.to_string()),
            ("oldest", ts.to_string()),
            ("inclusive", "true".to_string()),
        ];
        found(self.messages("conversations.replies", &query)?)
            .ok_or_else(|| format!("Slack has no message {ts} in {channel}").into())
    }

    /// The messages that mention `user`, newest first, until one is not after `since` or a few
    /// pages were read. A bot's mention may only be in its blocks or attachments, so the text is
    /// not checked again.
    pub fn mentions(&self, user: &str, since: &str) -> Result<Vec<Mention>, ServiceError> {
        let mut mentions = Vec::new();
        for page in 1..=MAX_PAGES {
            let query = [
                ("query", format!("<@{user}>")),
                ("sort", "timestamp".to_string()),
                ("sort_dir", "desc".to_string()),
                ("count", SEARCH_PAGE_SIZE.to_string()),
                ("page", page.to_string()),
            ];
            let answer = self.api.call("search.messages", &query)?;
            let found = &answer["messages"];
            let matches: Vec<Mention> = parse(
                found
                    .get("matches")
                    .cloned()
                    .unwrap_or(Value::Array(Vec::new())),
            )?;
            let reached = matches
                .iter()
                .any(|mention| !super::newer(&mention.message.ts, since));
            let last = found["paging"]["pages"]
                .as_u64()
                .map_or(true, |pages| page as u64 >= pages);
            mentions.extend(matches.into_iter().map(normalized));
            if reached || last {
                return Ok(mentions);
            }
        }
        let truncated =
            format!("Slack has more than {MAX_PAGES} pages of mentions; the oldest are skipped");
        log::warn!("{truncated}");
        Ok(mentions)
    }

    /// The messages `user` reacted to, until a page brings no reaction that is not `known` or a
    /// few pages were read.
    pub fn reactions(
        &self,
        user: &str,
        known: impl Fn(&str) -> bool,
    ) -> Result<Vec<ReactedItem>, ServiceError> {
        let query = [
            ("user", user.to_string()),
            ("full", "true".to_string()),
            ("limit", REACTION_PAGE_SIZE.to_string()),
        ];
        let mut items = Vec::new();
        let mut cursor = None;
        for _ in 0..MAX_REACTION_PAGES {
            let (page, next): (Vec<ReactedItem>, _) =
                self.page("reactions.list", &query, "items", cursor)?;
            let nothing_new = page
                .iter()
                .flat_map(|item| item.reactions_of(user))
                .all(|(seen, _, _)| known(&seen));
            items.extend(page);
            cursor = next;
            if nothing_new || cursor.is_none() {
                break;
            }
        }
        Ok(items)
    }

    fn messages(
        &self,
        method: &str,
        query: &[(&str, String)],
    ) -> Result<Vec<Message>, ServiceError> {
        let mut query = query.to_vec();
        query.push(("limit", PAGE_SIZE.to_string()));
        let mut messages = Vec::new();
        let mut cursor = None;
        for _ in 0..MAX_PAGES {
            let (page, next): (Vec<Message>, _) = self.page(method, &query, "messages", cursor)?;
            messages.extend(page);
            cursor = next;
            if cursor.is_none() {
                return Ok(messages);
            }
        }
        let truncated =
            format!("Slack has more than {MAX_PAGES} pages of {method}; the oldest are skipped");
        log::warn!("{truncated}");
        Ok(messages)
    }

    fn page<T: DeserializeOwned>(
        &self,
        method: &str,
        query: &[(&str, String)],
        field: &str,
        cursor: Option<String>,
    ) -> Result<(Vec<T>, Option<String>), ServiceError> {
        let mut query = query.to_vec();
        if let Some(cursor) = cursor {
            query.push(("cursor", cursor));
        }
        let answer = self.api.call(method, &query)?;
        let next = answer["response_metadata"]["next_cursor"]
            .as_str()
            .filter(|next| !next.is_empty())
            .map(String::from);
        let items = parse(
            answer
                .get(field)
                .cloned()
                .unwrap_or(Value::Array(Vec::new())),
        )?;
        Ok((items, next))
    }
}

/// A match read as a channel's history reads it: search does not say which thread a match belongs
/// to, though its permalink does, and it names people as it names bots.
fn normalized(mut mention: Mention) -> Mention {
    let message = &mut mention.message;
    message.user = message.user.take().filter(|user| !user.is_empty());
    if message.user.is_some() && message.bot_id.is_none() {
        message.username = None;
    }
    if message.thread_ts.is_none() {
        message.thread_ts = message
            .permalink
            .as_deref()
            .and_then(|link| reqwest::Url::parse(link).ok())
            .and_then(|url| {
                url.query_pairs()
                    .find(|(name, _)| name == "thread_ts")
                    .map(|(_, thread)| thread.into_owned())
            });
    }
    mention
}

fn failed(failure: ServiceFailure, message: String) -> ServiceError {
    ServiceError::new(Service::Slack, failure, message)
}

fn parse<T: DeserializeOwned>(value: Value) -> Result<T, ServiceError> {
    serde_json::from_value(value).map_err(|error| {
        failed(
            ServiceFailure::Other,
            format!("Unexpected Slack answer: {error}"),
        )
    })
}

/// Slack's Web API over HTTPS, outside the webview so it works with the window hidden.
pub struct RestSlack {
    token: TokenReader,
    pub(super) root: String,
    client: reqwest::blocking::Client,
    /// The tokens Slack is rate limiting, each for a method.
    limits: RateLimits<(String, String)>,
}

impl RestSlack {
    pub fn new(token: TokenReader) -> Self {
        Self::at(token, API)
    }

    pub fn at(token: TokenReader, root: &str) -> Self {
        Self {
            token,
            root: root.into(),
            client: reqwest::blocking::Client::builder()
                .timeout(TIMEOUT)
                .build()
                .unwrap_or_default(),
            limits: RateLimits::default(),
        }
    }

    fn saved_token(&self) -> Result<String, ServiceError> {
        (self.token)()?
            .filter(|token| !token.trim().is_empty())
            .ok_or_else(|| {
                let missing = "No Slack token is saved; add one in Settings > Integrations > Slack";
                failed(ServiceFailure::Unauthenticated, missing.into())
            })
    }

    fn fetch(
        &self,
        method: &str,
        query: &[(&str, String)],
        token: &str,
    ) -> Result<Value, ServiceError> {
        let url = reqwest::Url::parse_with_params(&format!("{}/{method}", self.root), query)
            .map_err(|error| {
                let message = format!("Slack could not be reached: {error}");
                failed(ServiceFailure::Other, message)
            })?;
        self.answer(method, self.client.get(url).bearer_auth(token))
    }

    /// Slack's answer to POSTing `method` without parameters, as `apps.connections.open` wants.
    pub fn post(&self, method: &str) -> Result<Value, ServiceError> {
        let token = self.saved_token()?;
        let request = self
            .client
            .post(format!("{}/{method}", self.root))
            .bearer_auth(&token);
        self.answer(method, request)
            .map_err(|error| error.redacting(&token))
    }

    fn answer(
        &self,
        method: &str,
        request: reqwest::blocking::RequestBuilder,
    ) -> Result<Value, ServiceError> {
        let answer = send_for_json(Service::Slack, request)?;
        let status = answer.status;
        let failure = ServiceFailure::of_status(status);
        if failure == ServiceFailure::RateLimited {
            return Err(rate_limited(method, answer.retry_after));
        }
        let body = answer.body;
        if !status.is_success() || body.is_null() {
            return Err(failed(
                failure,
                format!("Slack answered {method} with {status}"),
            ));
        }
        if body["ok"] != true {
            let error = body["error"].as_str().unwrap_or("no details");
            let needed = body["needed"]
                .as_str()
                .map(|scope| format!(" (needs {scope})"))
                .unwrap_or_default();
            let message = format!("Slack answered {method}: {error}{needed}");
            return Err(failed(failure_of(error), message));
        }
        Ok(body)
    }
}

fn rate_limited(method: &str, retry_after: Option<Duration>) -> ServiceError {
    ServiceError::rate_limited(Service::Slack, method, retry_after)
}

fn failure_of(error: &str) -> ServiceFailure {
    if REJECTED_TOKEN_ERRORS.contains(&error) {
        ServiceFailure::Unauthenticated
    } else if NO_ACCESS_ERRORS.contains(&error) {
        ServiceFailure::NoAccess
    } else if SERVER_ERRORS.contains(&error) {
        ServiceFailure::Transient
    } else {
        ServiceFailure::Other
    }
}

impl SlackApi for RestSlack {
    fn call(&self, method: &str, query: &[(&str, String)]) -> Result<Value, ServiceError> {
        let token = self.saved_token()?;
        let limited = (token.clone(), method.to_string());
        if let Some(wait) = self.limits.remaining(&limited) {
            return Err(rate_limited(method, Some(wait)));
        }
        self.fetch(method, query, &token).map_err(|error| {
            self.limits.remember(limited, &error);
            error.redacting(&token)
        })
    }

    fn token(&self) -> Option<String> {
        self.saved_token().ok()
    }
}
