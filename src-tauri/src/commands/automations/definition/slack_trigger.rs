//! `trigger.event` entries with `source: slack`: a message posted in a followed channel, with the
//! author, thread position and text it must have, a message that mentions the owner, with its
//! channel, author and text, or a reaction added, with its emoji, who added it and channel.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::fields::{choice, string, Fields, Report};
use super::IssueKind;

/// The reacting user `me`: the owner of the Slack token.
pub const OWNER: &str = "me";
/// Any reacting user.
pub const ANYONE: &str = "any";

/// A Slack message or reaction that fires the automation when every condition matches.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlackEventTrigger {
    #[serde(rename = "type")]
    pub kind: SlackEventKind,
    /// A channel id such as `C0123456789`; required for posted messages, any channel otherwise.
    pub channel: Option<String>,
    /// Messages only: the user or bot id that posted it; `None` is anyone but the owner.
    pub author: Option<String>,
    /// Messages only; mentions match any position.
    pub thread: SlackThread,
    /// Messages only: text the message contains, case-insensitive.
    pub text: Option<String>,
    /// Reactions only: the emoji name, without colons or skin tone.
    pub emoji: Option<String>,
    /// Reactions only: who added it.
    pub user: Option<SlackReactor>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SlackEventKind {
    #[serde(rename = "message.posted")]
    MessagePosted,
    #[serde(rename = "message.mentioned")]
    MessageMentioned,
    #[serde(rename = "reaction.added")]
    ReactionAdded,
}

const SLACK_EVENT_KINDS: [(&str, SlackEventKind); 3] = [
    ("message.posted", SlackEventKind::MessagePosted),
    ("message.mentioned", SlackEventKind::MessageMentioned),
    ("reaction.added", SlackEventKind::ReactionAdded),
];

impl SlackEventKind {
    pub fn name(self) -> &'static str {
        SLACK_EVENT_KINDS
            .iter()
            .find(|(_, kind)| *kind == self)
            .map_or("", |(name, _)| name)
    }
}

/// Who added a reaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum SlackReactor {
    #[serde(rename = "me")]
    Owner,
    #[serde(rename = "any")]
    Anyone,
    /// A user id such as `U0123456789`.
    #[serde(untagged)]
    User(String),
}

/// Where in a thread a message must be.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SlackThread {
    /// Messages posted to the channel, thread replies also sent to it excluded.
    #[default]
    Top,
    Replies,
    Any,
}

const SLACK_THREADS: [(&str, SlackThread); 3] = [
    ("top", SlackThread::Top),
    ("replies", SlackThread::Replies),
    ("any", SlackThread::Any),
];

#[derive(Default)]
struct Conditions {
    channel: Option<String>,
    author: Option<String>,
    thread: SlackThread,
    text: Option<String>,
    emoji: Option<String>,
    user: Option<SlackReactor>,
}

pub(super) fn slack_event_trigger(
    report: &mut Report,
    value: &Value,
    field: &str,
) -> Option<SlackEventTrigger> {
    let mut fields = Fields::of(report, value, field)?;
    fields.get("source");
    let kind = fields.require(report, "type", |report, value, field| {
        choice(report, value, field, &SLACK_EVENT_KINDS)
    });
    let parse_where =
        |report: &mut Report, value: &Value, field: &str| conditions(report, kind?, value, field);
    let conditions = match kind {
        Some(SlackEventKind::MessageMentioned) => {
            fields.or(report, "where", mention_conditions_default(), parse_where)
        }
        Some(_) => fields.require(report, "where", parse_where),
        None => {
            fields.get("where");
            None
        }
    };
    fields.finish(report);
    let conditions = conditions?;
    Some(SlackEventTrigger {
        kind: kind?,
        channel: conditions.channel,
        author: conditions.author,
        thread: conditions.thread,
        text: conditions.text,
        emoji: conditions.emoji,
        user: conditions.user,
    })
}

/// Each kind takes its own conditions; the others are unknown fields.
fn conditions(
    report: &mut Report,
    kind: SlackEventKind,
    value: &Value,
    field: &str,
) -> Option<Conditions> {
    let mut fields = Fields::of(report, value, field)?;
    let conditions = match kind {
        SlackEventKind::MessagePosted => message_conditions(report, &mut fields),
        SlackEventKind::MessageMentioned => mention_conditions(report, &mut fields),
        SlackEventKind::ReactionAdded => reaction_conditions(report, &mut fields),
    };
    fields.finish(report);
    conditions
}

fn message_conditions(report: &mut Report, fields: &mut Fields) -> Option<Conditions> {
    let channel = fields.require(report, "channel", channel);
    let author = fields.optional(report, "author", author);
    let thread = fields.or(
        report,
        "thread",
        SlackThread::Top,
        |report, value, field| choice(report, value, field, &SLACK_THREADS),
    );
    let text = fields.optional(report, "text", text);
    Some(Conditions {
        channel: Some(channel?),
        author: author?,
        thread: thread?,
        text: text?,
        ..Conditions::default()
    })
}

fn mention_conditions(report: &mut Report, fields: &mut Fields) -> Option<Conditions> {
    let channel = fields.optional(report, "channel", channel);
    let author = fields.optional(report, "author", author);
    let text = fields.optional(report, "text", text);
    Some(Conditions {
        channel: channel?,
        author: author?,
        text: text?,
        ..mention_conditions_default()
    })
}

fn mention_conditions_default() -> Conditions {
    Conditions {
        thread: SlackThread::Any,
        ..Conditions::default()
    }
}

fn reaction_conditions(report: &mut Report, fields: &mut Fields) -> Option<Conditions> {
    let emoji = fields.require(report, "emoji", emoji);
    let reactor = fields.or(report, "user", SlackReactor::Owner, reactor);
    let channel = fields.optional(report, "channel", channel);
    Some(Conditions {
        channel: channel?,
        emoji: Some(emoji?),
        user: Some(reactor?),
        ..Conditions::default()
    })
}

/// A Slack id: an uppercase letter from `kinds` and uppercase letters and digits.
fn slack_id(
    report: &mut Report,
    value: &Value,
    field: &str,
    kinds: &str,
    example: &str,
) -> Option<String> {
    let id = text(report, value, field)?;
    if !is_slack_id(&id, kinds) {
        report.error(
            IssueKind::Invalid,
            field,
            format!("must be a Slack id such as {example}"),
        );
        return None;
    }
    Some(id)
}

fn is_slack_id(id: &str, kinds: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|first| kinds.contains(first))
        && id.len() > 2
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

fn channel(report: &mut Report, value: &Value, field: &str) -> Option<String> {
    slack_id(report, value, field, "CGD", "C0123456789")
}

fn author(report: &mut Report, value: &Value, field: &str) -> Option<String> {
    slack_id(report, value, field, "UWB", "U0123456789")
}

/// `me`, `any` or a user id.
fn reactor(report: &mut Report, value: &Value, field: &str) -> Option<SlackReactor> {
    match string(report, value, field)?.trim() {
        OWNER => Some(SlackReactor::Owner),
        ANYONE => Some(SlackReactor::Anyone),
        id if is_slack_id(id, "UW") => Some(SlackReactor::User(id.to_string())),
        _ => {
            report.error(
                IssueKind::Invalid,
                field,
                "must be me, any or a user id such as U0123456789",
            );
            None
        }
    }
}

/// `robot_face` or `:robot_face:`; a skin tone is ignored.
fn emoji(report: &mut Report, value: &Value, field: &str) -> Option<String> {
    let name = text(report, value, field)?;
    let name = name.trim_matches(':');
    let name = name.split("::").next().unwrap_or_default();
    if name.is_empty() || name.contains(|c: char| c == ':' || c.is_whitespace()) {
        report.error(
            IssueKind::Invalid,
            field,
            "must be an emoji name such as robot_face",
        );
        return None;
    }
    Some(name.to_string())
}

fn text(report: &mut Report, value: &Value, field: &str) -> Option<String> {
    let text = string(report, value, field)?;
    if text.trim().is_empty() {
        report.error(IssueKind::Invalid, field, "must not be empty");
        return None;
    }
    Some(text.trim().to_string())
}
