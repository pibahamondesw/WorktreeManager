//! What Slack event triggers read through Slack's Web API with the owner's user token: who the
//! token belongs to, a channel's name and whether it is shared with another organization, a
//! channel's messages and thread replies, the messages that mention the owner, and the owner's
//! reactions, and a single message someone reacted to. The token is asked for on each
//! request and never leaves the `Authorization` header.

use std::collections::HashMap;
use std::fmt::{Display, Formatter};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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

/// Reads the Slack user token from Keychain.
pub type TokenReader = Arc<dyn Fn() -> Result<Option<String>, String> + Send + Sync>;

/// Why Slack did not answer.
#[derive(Clone, Debug, PartialEq)]
pub enum SlackError {
    /// Slack wants no more calls to `method` for `retry_after`.
    RateLimited {
        method: String,
        retry_after: Duration,
    },
    /// Slack no longer accepts the token.
    TokenRejected(String),
    Failed(String),
}

impl Display for SlackError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RateLimited {
                method,
                retry_after,
            } => {
                let seconds = retry_after.as_secs_f64().ceil();
                write!(f, "Slack is rate limiting {method} for {seconds} s")
            }
            Self::TokenRejected(error) | Self::Failed(error) => f.write_str(error),
        }
    }
}

impl From<String> for SlackError {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

impl From<SlackError> for String {
    fn from(error: SlackError) -> Self {
        error.to_string()
    }
}

/// Slack's Web API as Slack event triggers reach it.
pub trait SlackApi: Send + Sync {
    /// Slack's answer to `method` with `query`, when it is `ok`.
    fn call(&self, method: &str, query: &[(&str, String)]) -> Result<Value, SlackError>;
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

    pub fn account(&self) -> Result<SlackAccount, SlackError> {
        let answer = self.api.call("auth.test", &[])?;
        let account: SlackAccount = parse(answer)?;
        if account.user_id.is_empty() {
            return Err(String::from("Slack answered auth.test without a user").into());
        }
        Ok(account)
    }

    pub fn channel(&self, id: &str) -> Result<Channel, SlackError> {
        let answer = self
            .api
            .call("conversations.info", &[("channel", id.to_string())])?;
        parse(answer["channel"].clone())
    }

    /// The messages of `channel` posted after `oldest`, newest first, as far as a few pages go.
    pub fn history(&self, channel: &str, oldest: &str) -> Result<Vec<Message>, SlackError> {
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
    ) -> Result<Vec<Message>, SlackError> {
        let query = [
            ("channel", channel.to_string()),
            ("ts", thread_ts.to_string()),
            ("oldest", oldest.to_string()),
        ];
        self.messages("conversations.replies", &query)
    }

    /// The message `ts` of `channel`, at the top of the channel or in a thread.
    pub fn message(&self, channel: &str, ts: &str) -> Result<Message, SlackError> {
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
    pub fn mentions(&self, user: &str, since: &str) -> Result<Vec<Mention>, SlackError> {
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
    ) -> Result<Vec<ReactedItem>, SlackError> {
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

    fn messages(&self, method: &str, query: &[(&str, String)]) -> Result<Vec<Message>, SlackError> {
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
    ) -> Result<(Vec<T>, Option<String>), SlackError> {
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

fn parse<T: DeserializeOwned>(value: Value) -> Result<T, SlackError> {
    serde_json::from_value(value)
        .map_err(|error| format!("Unexpected Slack answer: {error}").into())
}

/// Slack's Web API over HTTPS, outside the webview so it works with the window hidden.
pub struct RestSlack {
    token: TokenReader,
    pub(super) root: String,
    client: reqwest::blocking::Client,
    /// The methods Slack is rate limiting, for which token and until when.
    limits: Mutex<HashMap<String, (String, Instant)>>,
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
            limits: Mutex::default(),
        }
    }

    fn saved_token(&self) -> Result<String, String> {
        (self.token)()?
            .filter(|token| !token.trim().is_empty())
            .ok_or_else(|| {
                "No Slack token is saved; add one in Settings > Integrations > Slack".into()
            })
    }

    fn fetch(
        &self,
        method: &str,
        query: &[(&str, String)],
        token: &str,
    ) -> Result<Value, SlackError> {
        let url = reqwest::Url::parse_with_params(&format!("{}/{method}", self.root), query)
            .map_err(|error| format!("Slack could not be reached: {error}"))?;
        self.answer(method, self.client.get(url).bearer_auth(token))
    }

    /// Slack's answer to POSTing `method` without parameters, as `apps.connections.open` wants.
    pub fn post(&self, method: &str) -> Result<Value, SlackError> {
        let token = self.saved_token()?;
        let request = self
            .client
            .post(format!("{}/{method}", self.root))
            .bearer_auth(&token);
        self.answer(method, request)
            .map_err(|error| redact(error, &token))
    }

    /// Fails without calling Slack while it is rate limiting `method` for `token`.
    fn check_limit(&self, method: &str, token: &str) -> Result<(), SlackError> {
        let limits = self.limits.lock().unwrap_or_else(PoisonError::into_inner);
        let retry_after = limits
            .get(method)
            .filter(|(limited, _)| limited == token)
            .map(|(_, until)| until.saturating_duration_since(Instant::now()))
            .filter(|wait| !wait.is_zero());
        match retry_after {
            Some(retry_after) => Err(SlackError::RateLimited {
                method: method.into(),
                retry_after,
            }),
            None => Ok(()),
        }
    }

    fn remember_limit(&self, token: &str, error: &SlackError) {
        if let SlackError::RateLimited {
            method,
            retry_after,
        } = error
        {
            self.limits
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(
                    method.clone(),
                    (token.into(), Instant::now() + *retry_after),
                );
        }
    }

    fn answer(
        &self,
        method: &str,
        request: reqwest::blocking::RequestBuilder,
    ) -> Result<Value, SlackError> {
        let response = request
            .send()
            .map_err(|error| format!("Slack could not be reached: {error}"))?;
        let status = response.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(match retry_after(response.headers()) {
                Some(retry_after) => SlackError::RateLimited {
                    method: method.into(),
                    retry_after,
                },
                None => format!("Slack is rate limiting {method}").into(),
            });
        }
        let answer: Value =
            serde_json::from_str(&response.text().unwrap_or_default()).unwrap_or(Value::Null);
        if !status.is_success() || answer.is_null() {
            return Err(format!("Slack answered {method} with {status}").into());
        }
        if answer["ok"] != true {
            let error = answer["error"].as_str().unwrap_or("no details");
            let needed = answer["needed"]
                .as_str()
                .map(|scope| format!(" (needs {scope})"))
                .unwrap_or_default();
            let message = format!("Slack answered {method}: {error}{needed}");
            return Err(if REJECTED_TOKEN_ERRORS.contains(&error) {
                SlackError::TokenRejected(message)
            } else {
                message.into()
            });
        }
        Ok(answer)
    }
}

fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let seconds: u32 = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(seconds.into()))
}

fn redact(error: SlackError, token: &str) -> SlackError {
    match error {
        SlackError::Failed(message) => SlackError::Failed(message.replace(token, "<redacted>")),
        known => known,
    }
}

impl SlackApi for RestSlack {
    fn call(&self, method: &str, query: &[(&str, String)]) -> Result<Value, SlackError> {
        let token = self.saved_token()?;
        self.check_limit(method, &token)?;
        self.fetch(method, query, &token).map_err(|error| {
            self.remember_limit(&token, &error);
            redact(error, &token)
        })
    }

    fn token(&self) -> Option<String> {
        self.saved_token().ok()
    }
}
