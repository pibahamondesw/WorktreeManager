//! Slack messages in followed channels, messages that mention the owner anywhere and the owner's
//! own reactions fire the automations whose `event` triggers match them. Slack is polled with the
//! owner's user token once a minute for each channel an enabled automation follows, for the
//! owner's mentions and for the owner's reactions when one listens to them, backing off after
//! failures as the other polled triggers do. Each automation keeps, per channel and for mentions,
//! the Slack timestamp after which messages are new, and the owner's latest reactions it has seen:
//! the first poll after it is enabled only records them, and pausing it drops them, so activity
//! meanwhile never fires it. A gap while the app was closed is caught up within a day.

mod api;
#[cfg(test)]
mod tests;
pub mod token;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use jiff::SignedDuration;
use serde_json::json;

use super::events::EventRun;
use super::fire::{fire_trigger, Fired, FiredRun};
use super::*;
use crate::commands::automations::definition::{SlackEventKind, SlackEventTrigger, SlackThread};
use crate::commands::automations::scheduler::pool_skip;
use crate::commands::automations::store::SlackCursor;
use crate::commands::automations::watchers::backoff_ms;
use api::{Channel, Mention, Message, Reaction, SlackAccount, SlackReader};
pub use api::{RestSlack, SlackApi, TokenReader};
pub use token::SlackToken;

const INTERVAL_MS: u64 = 60 * 1000;
const MAX_BACKOFF_MS: u64 = 15 * 60 * 1000;
/// How far back a poll catches up, and how old a thread can be for its new replies to fire.
const LOOKBACK_HOURS: i64 = 24;
/// The cursor trails each poll by this much, so a clock running ahead loses no messages; those
/// seen twice fire once, by their trigger key.
const CURSOR_LAG_MINUTES: i64 = 5;
/// Slack search indexes messages a few minutes late, so the mentions cursor trails further.
const SEARCH_LAG_MINUTES: i64 = 15;
/// How long whether a channel is shared with another organization is trusted.
const CHANNEL_CHECK_MINUTES: i64 = 60;
const MAX_TEXT_CHARS: usize = 4000;
const MAX_SEEN_REACTIONS: usize = 500;
const REACTIONS: &str = "reactions";
const MENTIONS: &str = "mentions";
/// Messages people and bots post; joins, edits and deletions are not.
const POSTED_SUBTYPES: [&str; 4] = [
    "bot_message",
    "thread_broadcast",
    "file_share",
    "me_message",
];

/// Polls Slack for the automations listening to it, one channel, or the reactions, at a time.
pub struct SlackTriggers {
    reader: SlackReader,
    polls: HashMap<String, Poll>,
    /// Each channel read and when.
    channels: HashMap<String, (Timestamp, Channel)>,
}

#[derive(Default)]
struct Poll {
    due_at_ms: i64,
    failures: u32,
}

/// An enabled automation with Slack event triggers and what it has seen.
struct Listener<'a> {
    definition: &'a AutomationDefinition,
    cursor: SlackCursor,
}

impl Listener<'_> {
    fn triggers(&self) -> impl Iterator<Item = &SlackEventTrigger> {
        self.definition.trigger.slack_events.iter()
    }

    fn follows(&self, channel: &str) -> bool {
        self.triggers().any(|trigger| {
            trigger.kind == SlackEventKind::MessagePosted
                && trigger.channel.as_deref() == Some(channel)
        })
    }

    fn reacts(&self) -> bool {
        self.listens_to(SlackEventKind::ReactionAdded)
    }

    fn mentioned(&self) -> bool {
        self.listens_to(SlackEventKind::MessageMentioned)
    }

    fn listens_to(&self, kind: SlackEventKind) -> bool {
        self.triggers().any(|trigger| trigger.kind == kind)
    }

    /// The reactions of `user` seen; `None` when none were recorded for that user.
    fn seen_reactions(&self, user: &str) -> Option<&Vec<String>> {
        self.cursor
            .reactions
            .as_ref()
            .filter(|_| self.cursor.reaction_user.as_deref() == Some(user))
    }

    fn save(&self, store: &RunStore) {
        save_cursor(store, self.definition, Some(self.cursor.clone()));
    }
}

/// A message posted, one that mentions the owner, or the owner's reaction to a message.
struct Event<'a> {
    kind: SlackEventKind,
    channel: &'a str,
    message: &'a Message,
    reaction: Option<&'a Reaction>,
}

impl SlackTriggers {
    pub fn new(api: Arc<dyn SlackApi>) -> Self {
        Self {
            reader: SlackReader::new(api),
            polls: HashMap::new(),
            channels: HashMap::new(),
        }
    }

    /// Polls the channels and reactions that are due and fires the automations their activity
    /// matches.
    pub fn poll(
        &mut self,
        store: &RunStore,
        executor: &dyn Executor,
        definitions: &[&AutomationDefinition],
        now: Timestamp,
    ) -> Vec<EventRun> {
        let now_ms = now.as_millisecond();
        let mut listeners = listening(store, definitions);
        let due: Vec<String> = resources(&listeners)
            .into_iter()
            .filter(|resource| now_ms >= self.polls.entry(resource.clone()).or_default().due_at_ms)
            .collect();
        if due.is_empty() {
            return Vec::new();
        }
        for resource in &due {
            self.polls.entry(resource.clone()).or_default().due_at_ms = now_ms + INTERVAL_MS as i64;
        }
        let account = match self.reader.account() {
            Ok(account) => account,
            Err(error) => {
                for resource in &due {
                    self.fail(resource, now_ms, &error);
                }
                return Vec::new();
            }
        };
        let mut runs = Vec::new();
        for resource in &due {
            let polled = match resource.as_str() {
                REACTIONS => self.poll_reactions(store, executor, &mut listeners, &account, now),
                MENTIONS => self.poll_mentions(store, executor, &mut listeners, &account, now),
                channel => {
                    self.poll_channel(store, executor, &mut listeners, channel, &account, now)
                }
            };
            match polled {
                Ok(fired) => {
                    self.polls.entry(resource.clone()).or_default().failures = 0;
                    runs.extend(fired);
                }
                Err(error) => self.fail(resource, now_ms, &error),
            }
        }
        runs
    }

    fn fail(&mut self, resource: &str, now_ms: i64, error: &str) {
        let poll = self.polls.entry(resource.to_string()).or_default();
        poll.failures += 1;
        poll.due_at_ms = now_ms + backoff_ms(INTERVAL_MS, poll.failures, MAX_BACKOFF_MS) as i64;
        let failed = format!("Polling Slack {resource} failed: {error}");
        log::warn!("{failed}");
    }

    /// Fires the listeners following `channel` once for each message after their cursor that
    /// their triggers match.
    fn poll_channel(
        &mut self,
        store: &RunStore,
        executor: &dyn Executor,
        listeners: &mut [Listener],
        channel: &str,
        account: &SlackAccount,
        now: Timestamp,
    ) -> Result<Vec<EventRun>, String> {
        let mut watched = Vec::new();
        for listener in listeners
            .iter_mut()
            .filter(|listener| listener.follows(channel))
        {
            match listener
                .cursor
                .channels
                .get(channel)
                .filter(|ts| micros(ts).is_some())
            {
                Some(cursor) => {
                    let cursor = cursor.clone();
                    watched.push((listener, cursor));
                }
                None => {
                    let started = format!(
                        "Slack triggers of {} start on {channel} after {}",
                        listener.definition.name,
                        ts_of(now)
                    );
                    log::info!("{started}");
                    listener.cursor.channels.insert(channel.into(), ts_of(now));
                    listener.save(store);
                }
            }
        }
        let floor = ts_of(now - SignedDuration::from_hours(LOOKBACK_HOURS));
        let Some(since) = watched
            .iter()
            .map(|(_, cursor)| later(cursor, &floor))
            .min_by_key(|ts| micros(ts))
        else {
            return Ok(Vec::new());
        };
        let info = self.channel(channel, now)?;
        let replies = watched.iter().any(|(listener, _)| {
            listener.triggers().any(|trigger| {
                trigger.channel.as_deref() == Some(channel) && trigger.thread != SlackThread::Top
            })
        });
        let messages = if info.external() {
            Vec::new()
        } else {
            self.messages(channel, &since, replies, &floor)?
        };
        let mut runs = Vec::new();
        let advanced = ts_of(now - SignedDuration::from_mins(CURSOR_LAG_MINUTES));
        for (listener, cursor) in watched {
            let after = later(&cursor, &floor);
            for message in messages
                .iter()
                .filter(|message| newer(&message.ts, &after) && posted(message, account))
            {
                let event = Event {
                    kind: SlackEventKind::MessagePosted,
                    channel,
                    message,
                    reaction: None,
                };
                runs.extend(fire_matching(
                    store, executor, listener, &event, &info, account, now,
                ));
            }
            if newer(&advanced, &cursor) {
                listener
                    .cursor
                    .channels
                    .insert(channel.into(), advanced.clone());
                listener.save(store);
            }
        }
        Ok(runs)
    }

    /// The messages of `channel` after `since`, oldest first, and when `replies` the thread
    /// replies after it to threads started after `floor`.
    fn messages(
        &self,
        channel: &str,
        since: &str,
        replies: bool,
        floor: &str,
    ) -> Result<Vec<Message>, String> {
        let oldest = if replies { floor } else { since };
        let mut messages = BTreeMap::new();
        for message in self.reader.history(channel, oldest)? {
            let open_thread = message.thread_ts.as_deref() == Some(message.ts.as_str())
                && message
                    .latest_reply
                    .as_deref()
                    .is_some_and(|latest| newer(latest, since));
            if replies && open_thread {
                for reply in self.reader.replies(channel, &message.ts, since)? {
                    if let Some(at) = micros(&reply.ts) {
                        messages.insert(at, reply);
                    }
                }
            }
            if let Some(at) = micros(&message.ts) {
                messages.insert(at, message);
            }
        }
        Ok(messages.into_values().collect())
    }

    /// Fires the listeners of mention triggers once for each message after their cursor that
    /// mentions the owner and that their triggers match.
    fn poll_mentions(
        &mut self,
        store: &RunStore,
        executor: &dyn Executor,
        listeners: &mut [Listener],
        account: &SlackAccount,
        now: Timestamp,
    ) -> Result<Vec<EventRun>, String> {
        let mut watched = Vec::new();
        for listener in listeners.iter_mut().filter(|listener| listener.mentioned()) {
            match listener
                .cursor
                .mentions
                .clone()
                .filter(|ts| micros(ts).is_some())
            {
                Some(cursor) => watched.push((listener, cursor)),
                None => {
                    let started = format!(
                        "Slack triggers of {} start on mentions after {}",
                        listener.definition.name,
                        ts_of(now)
                    );
                    log::info!("{started}");
                    listener.cursor.mentions = Some(ts_of(now));
                    listener.save(store);
                }
            }
        }
        let floor = ts_of(now - SignedDuration::from_hours(LOOKBACK_HOURS));
        let Some(since) = watched
            .iter()
            .map(|(_, cursor)| later(cursor, &floor))
            .min_by_key(|ts| micros(ts))
        else {
            return Ok(Vec::new());
        };
        let mut mentions = self.reader.mentions(&account.user_id, &since)?;
        mentions.reverse();
        let events = |after: &str| -> Vec<Event> {
            mentions
                .iter()
                .filter(|mention| {
                    newer(&mention.message.ts, after) && posted(&mention.message, account)
                })
                .map(mention_event)
                .collect()
        };
        let mut infos: HashMap<&str, Option<Channel>> = HashMap::new();
        for (listener, cursor) in &watched {
            for event in events(&later(cursor, &floor)) {
                if matching(listener, &event).is_some() && !infos.contains_key(event.channel) {
                    infos.insert(event.channel, self.readable_channel(event.channel, now));
                }
            }
        }
        let mut runs = Vec::new();
        let advanced = ts_of(now - SignedDuration::from_mins(SEARCH_LAG_MINUTES));
        for (listener, cursor) in watched {
            for event in events(&later(&cursor, &floor)) {
                if let Some(Some(info)) = infos.get(event.channel) {
                    runs.extend(fire_matching(
                        store, executor, listener, &event, info, account, now,
                    ));
                }
            }
            if newer(&advanced, &cursor) {
                listener.cursor.mentions = Some(advanced.clone());
                listener.save(store);
            }
        }
        Ok(runs)
    }

    /// Fires the listeners of reaction triggers once for each reaction of the owner they have
    /// not seen that their triggers match.
    fn poll_reactions(
        &mut self,
        store: &RunStore,
        executor: &dyn Executor,
        listeners: &mut [Listener],
        account: &SlackAccount,
        now: Timestamp,
    ) -> Result<Vec<EventRun>, String> {
        let mut reacting: Vec<&mut Listener> = listeners
            .iter_mut()
            .filter(|listener| listener.reacts())
            .collect();
        let me = account.user_id.as_str();
        let seen_sets: Vec<HashSet<String>> = reacting
            .iter()
            .filter_map(|listener| listener.seen_reactions(me))
            .map(|seen| seen.iter().cloned().collect())
            .collect();
        let known = |seen: &str| seen_sets.iter().all(|set| set.contains(seen));
        let items = self.reader.reactions(me, known)?;
        let read: Vec<(String, Event)> = items
            .iter()
            .flat_map(|item| {
                item.reactions_of(me).map(|(seen, message, reaction)| {
                    let event = Event {
                        kind: SlackEventKind::ReactionAdded,
                        channel: &item.channel,
                        message,
                        reaction: Some(reaction),
                    };
                    (seen, event)
                })
            })
            .collect();
        let mut infos: HashMap<&str, Option<Channel>> = HashMap::new();
        for listener in reacting.iter() {
            let Some(seen) = listener.seen_reactions(me) else {
                continue;
            };
            for (_, event) in read.iter().filter(|(key, _)| !seen.contains(key)) {
                if matching(listener, event).is_some() && !infos.contains_key(event.channel) {
                    infos.insert(event.channel, self.readable_channel(event.channel, now));
                }
            }
        }
        let mut runs = Vec::new();
        for listener in reacting.iter_mut() {
            let seen = listener.seen_reactions(me).cloned();
            if let Some(seen) = &seen {
                for (_, event) in read.iter().filter(|(key, _)| !seen.contains(key)) {
                    if let Some(Some(info)) = infos.get(event.channel) {
                        runs.extend(fire_matching(
                            store, executor, listener, event, info, account, now,
                        ));
                    }
                }
            } else {
                let started = format!(
                    "Slack triggers of {} start on the reactions of {me}",
                    listener.definition.name
                );
                log::info!("{started}");
            }
            let keys = read.iter().map(|(key, _)| key.clone());
            let remembered = remember(keys, seen.unwrap_or_default());
            if listener.seen_reactions(me) != Some(&remembered) {
                listener.cursor.reactions = Some(remembered);
                listener.cursor.reaction_user = Some(me.to_string());
                listener.save(store);
            }
        }
        Ok(runs)
    }

    /// `id`, or `None` when Slack cannot tell: a mention or reaction there is skipped rather than
    /// holding back every other one.
    fn readable_channel(&mut self, id: &str, now: Timestamp) -> Option<Channel> {
        self.channel(id, now)
            .map_err(|error| {
                let skipped = format!("Slack triggers skip an event in {id}: {error}");
                log::warn!("{skipped}");
            })
            .ok()
    }

    /// `id`, read again once the last read is a while old; why it fires nothing is logged then.
    fn channel(&mut self, id: &str, now: Timestamp) -> Result<Channel, String> {
        if let Some((read_at, channel)) = self.channels.get(id) {
            if now - SignedDuration::from_mins(CHANNEL_CHECK_MINUTES) < *read_at {
                return Ok(channel.clone());
            }
        }
        let channel = self.reader.channel(id)?;
        if channel.external() {
            let ignored =
                format!("Slack triggers ignore {id}: it is shared with another organization");
            log::warn!("{ignored}");
        }
        self.channels.insert(id.into(), (now, channel.clone()));
        Ok(channel)
    }
}

/// The enabled automations with Slack event triggers, with what they have seen of the channels
/// and reactions they still listen to. Paused ones drop their cursor.
fn listening<'a>(store: &RunStore, definitions: &[&'a AutomationDefinition]) -> Vec<Listener<'a>> {
    let mut listeners = Vec::new();
    for definition in definitions {
        if definition.trigger.slack_events.is_empty() {
            continue;
        }
        let state = match store.state(&definition.name) {
            Ok(state) => state,
            Err(error) => {
                let unreadable = format!("Slack triggers of {}: {error}", definition.name);
                log::warn!("{unreadable}");
                continue;
            }
        };
        if !state.enabled {
            if state.slack_cursor.is_some() {
                save_cursor(store, definition, None);
            }
            continue;
        }
        let mut listener = Listener {
            definition,
            cursor: state.slack_cursor.clone().unwrap_or_default(),
        };
        let unfollowed: Vec<String> = listener
            .cursor
            .channels
            .keys()
            .filter(|channel| !listener.follows(channel))
            .cloned()
            .collect();
        for channel in &unfollowed {
            listener.cursor.channels.remove(channel);
        }
        if !listener.reacts() {
            listener.cursor.reactions = None;
            listener.cursor.reaction_user = None;
        }
        if !listener.mentioned() {
            listener.cursor.mentions = None;
        }
        if state
            .slack_cursor
            .is_some_and(|saved| saved != listener.cursor)
        {
            listener.save(store);
        }
        listeners.push(listener);
    }
    listeners
}

/// The channels the listeners follow, and the owner's mentions and reactions when one listens to
/// them.
fn resources(listeners: &[Listener]) -> BTreeSet<String> {
    let mut resources: BTreeSet<String> = listeners
        .iter()
        .flat_map(|listener| listener.triggers())
        .filter_map(|trigger| match trigger.kind {
            SlackEventKind::MessagePosted => trigger.channel.clone(),
            SlackEventKind::MessageMentioned | SlackEventKind::ReactionAdded => None,
        })
        .collect();
    if listeners.iter().any(Listener::reacts) {
        resources.insert(REACTIONS.into());
    }
    if listeners.iter().any(Listener::mentioned) {
        resources.insert(MENTIONS.into());
    }
    resources
}

/// Posted by someone other than the owner: the owner's own messages never fire, since agents
/// post as the owner.
fn posted(message: &Message, account: &SlackAccount) -> bool {
    let subtype_posts = message
        .subtype
        .as_deref()
        .map_or(true, |subtype| POSTED_SUBTYPES.contains(&subtype));
    subtype_posts && message.user.as_deref() != Some(account.user_id.as_str())
}

/// The first of `listener`'s triggers `event` matches.
fn matching<'a>(listener: &'a Listener, event: &Event) -> Option<&'a SlackEventTrigger> {
    listener.triggers().find(|trigger| matches(trigger, event))
}

fn matches(trigger: &SlackEventTrigger, event: &Event) -> bool {
    let message = event.message;
    let same = |wanted: &Option<String>, value: Option<&str>| {
        wanted
            .as_deref()
            .map_or(true, |wanted| value == Some(wanted))
    };
    trigger.kind == event.kind
        && same(&trigger.channel, Some(event.channel))
        && match event.reaction {
            Some(reaction) => trigger.emoji.as_deref() == reaction.name.split("::").next(),
            None => {
                let in_thread = match trigger.thread {
                    SlackThread::Top => !is_reply(message),
                    SlackThread::Replies => is_reply(message),
                    SlackThread::Any => true,
                };
                in_thread
                    && trigger.author.as_deref().map_or(true, |author| {
                        message.user.as_deref() == Some(author)
                            || message.bot_id.as_deref() == Some(author)
                    })
                    && trigger.text.as_deref().map_or(true, |text| {
                        message.text.to_lowercase().contains(&text.to_lowercase())
                    })
            }
        }
}

fn mention_event(mention: &Mention) -> Event<'_> {
    Event {
        kind: SlackEventKind::MessageMentioned,
        channel: &mention.channel.id,
        message: &mention.message,
        reaction: None,
    }
}

fn is_reply(message: &Message) -> bool {
    message
        .thread_ts
        .as_deref()
        .is_some_and(|thread| thread != message.ts)
}

/// Fires `listener` on `event` when one of its triggers matches, unless the channel is shared
/// with another organization.
fn fire_matching(
    store: &RunStore,
    executor: &dyn Executor,
    listener: &Listener,
    event: &Event,
    channel: &Channel,
    account: &SlackAccount,
    now: Timestamp,
) -> Option<EventRun> {
    if channel.external() {
        return None;
    }
    matching(listener, event)?;
    let definition = listener.definition;
    match fire(store, executor, definition, event, channel, account, now) {
        Ok(fired) => Some(EventRun {
            automation: definition.name.clone(),
            fired,
        }),
        Err(error) => {
            let key = trigger_key(event, account);
            let not_fired = format!("{} could not fire on {key}: {error}", definition.name);
            log::warn!("{not_fired}");
            None
        }
    }
}

fn fire(
    store: &RunStore,
    executor: &dyn Executor,
    definition: &AutomationDefinition,
    event: &Event,
    channel: &Channel,
    account: &SlackAccount,
    now: Timestamp,
) -> Result<FiredRun, String> {
    let payload = payload(event, channel, account);
    check_payload(Some(&payload))?;
    let trigger = RunTrigger {
        source: RunSource::Event,
        trigger_key: trigger_key(event, account),
        scheduled_for: None,
        definition_hash: Some(definition.hash.clone()),
        test: false,
        task_id: None,
    };
    let fired = Fired {
        trigger,
        payload: Some(payload),
        now,
    };
    let thread = concurrency_key(event);
    fire_trigger(store, executor, definition, fired, |active| {
        thread_capacity_skip(store, definition, active, &thread)
    })
}

/// `concurrency.max_runs` counts the active runs for the same thread, as their payloads tell;
/// the `active` pool counts every run.
fn thread_capacity_skip(
    store: &RunStore,
    definition: &AutomationDefinition,
    active: &[RunState],
    thread: &str,
) -> Option<SkipReason> {
    let automation = Automation::of(definition);
    let same_thread = active
        .iter()
        .filter_map(|run| store.payload(&definition.name, &run.id).ok().flatten())
        .filter(|payload| payload["concurrencyKey"] == thread)
        .count() as u64;
    if same_thread >= automation.max_runs {
        Some(SkipReason::AlreadyRunning)
    } else {
        pool_skip(&automation, active)
    }
}

/// `slack:<channel>:<ts>:message`, or `slack:<channel>:<ts>:reaction:<emoji>:<user>`.
fn trigger_key(event: &Event, account: &SlackAccount) -> String {
    let message = format!("slack:{}:{}", event.channel, event.message.ts);
    match event.reaction {
        Some(reaction) => format!("{message}:reaction:{}:{}", reaction.name, account.user_id),
        None => format!("{message}:message"),
    }
}

/// `slack:<channel>:<thread ts>`, the message's own ts outside a thread.
fn concurrency_key(event: &Event) -> String {
    let message = event.message;
    let thread = message.thread_ts.as_deref().unwrap_or(&message.ts);
    format!("slack:{}:{thread}", event.channel)
}

/// Untrusted: everything here comes from Slack.
fn payload(event: &Event, channel: &Channel, account: &SlackAccount) -> Value {
    let message = event.message;
    let bot_name = message.username.clone().or_else(|| {
        message
            .bot_profile
            .as_ref()
            .and_then(|bot| bot.name.clone())
    });
    json!({
        "source": "slack",
        "type": event.kind.name(),
        "concurrencyKey": concurrency_key(event),
        "team": account.team,
        "channel": { "id": event.channel, "name": channel.name },
        "message": {
            "ts": message.ts,
            "threadTs": message.thread_ts,
            "text": message.text.chars().take(MAX_TEXT_CHARS).collect::<String>(),
            "author": { "user": message.user, "botId": message.bot_id, "botName": bot_name },
            "permalink": permalink(event, account),
        },
        "reaction": event.reaction.map(|reaction| json!({
            "emoji": reaction.name,
            "user": account.user_id,
        })),
    })
}

/// Slack's own permalink when it gave one, else the workspace's address of the message.
fn permalink(event: &Event, account: &SlackAccount) -> Option<String> {
    let message = event.message;
    if message.permalink.is_some() {
        return message.permalink.clone();
    }
    if account.url.is_empty() {
        return None;
    }
    let root = account.url.trim_end_matches('/');
    let link = format!(
        "{root}/archives/{}/p{}",
        event.channel,
        message.ts.replace('.', "")
    );
    Some(
        match message.thread_ts.as_deref().filter(|_| is_reply(message)) {
            Some(thread) => format!("{link}?thread_ts={thread}&cid={}", event.channel),
            None => link,
        },
    )
}

/// The reactions just read, latest first, then those seen before, up to a bound.
fn remember(read: impl Iterator<Item = String>, seen: Vec<String>) -> Vec<String> {
    let mut remembered = Vec::new();
    let mut kept = HashSet::new();
    for key in read.chain(seen) {
        if remembered.len() == MAX_SEEN_REACTIONS {
            break;
        }
        if kept.insert(key.clone()) {
            remembered.push(key);
        }
    }
    remembered
}

fn save_cursor(store: &RunStore, definition: &AutomationDefinition, cursor: Option<SlackCursor>) {
    let saved = store.writer(&definition.name).and_then(|writer| {
        let mut state = store.state(&definition.name)?;
        state.slack_cursor = cursor;
        writer.save_state(&state)
    });
    if let Err(error) = saved {
        let unsaved = format!("Slack cursor of {} not saved: {error}", definition.name);
        log::warn!("{unsaved}");
    }
}

/// Microseconds since the epoch of a Slack timestamp such as `1700000000.000100`.
fn micros(ts: &str) -> Option<i64> {
    let (seconds, fraction) = ts.split_once('.').unwrap_or((ts, ""));
    if fraction.len() > 6 || !fraction.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let seconds: i64 = seconds.parse().ok()?;
    let fraction: i64 = format!("{fraction:0<6}").parse().ok()?;
    Some(seconds * 1_000_000 + fraction)
}

/// `instant` as a Slack timestamp.
fn ts_of(instant: Timestamp) -> String {
    let micros = instant.as_microsecond();
    format!(
        "{}.{:06}",
        micros.div_euclid(1_000_000),
        micros.rem_euclid(1_000_000)
    )
}

fn newer(ts: &str, than: &str) -> bool {
    matches!((micros(ts), micros(than)), (Some(ts), Some(than)) if ts > than)
}

fn later(ts: &str, other: &str) -> String {
    if newer(other, ts) { other } else { ts }.to_string()
}
