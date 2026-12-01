use super::*;

#[test]
fn slack_message_triggers_need_a_channel_and_default_to_top_level_messages() {
    let definition = valid(&routine(
        "trigger:\n  manual: false\n  event:\n    - { source: slack, type: message.posted, where: { channel: C0123ABC, author: U0456DEF, thread: any, text: \" deploy \" } }\n    - { source: slack, type: message.posted, where: { channel: G0123ABC } }\n    - { source: app, type: task.created }\n",
    ));
    assert_eq!(
        serde_json::to_value(&definition.trigger.slack_events).unwrap(),
        json!([
            { "type": "message.posted", "channel": "C0123ABC", "author": "U0456DEF", "thread": "any", "text": "deploy", "emoji": null, "user": null },
            { "type": "message.posted", "channel": "G0123ABC", "author": null, "thread": "top", "text": null, "emoji": null, "user": null }
        ])
    );
    assert_eq!(definition.trigger.events.len(), 1);
    assert_eq!(SlackEventKind::MessagePosted.name(), "message.posted");
}

#[test]
fn slack_reaction_triggers_need_an_emoji_and_listen_to_the_owner_by_default() {
    let definition = valid(&routine(
        "trigger:\n  manual: false\n  event:\n    - { source: slack, type: reaction.added, where: { emoji: \":robot_face:\", user: me, channel: D0123ABC } }\n    - { source: slack, type: reaction.added, where: { emoji: \"+1::skin-tone-2\" } }\n    - { source: slack, type: reaction.added, where: { emoji: eyes, user: any } }\n    - { source: slack, type: reaction.added, where: { emoji: eyes, user: U0456DEF } }\n",
    ));
    assert_eq!(
        serde_json::to_value(&definition.trigger.slack_events).unwrap(),
        json!([
            { "type": "reaction.added", "channel": "D0123ABC", "author": null, "thread": "top", "text": null, "emoji": "robot_face", "user": "me" },
            { "type": "reaction.added", "channel": null, "author": null, "thread": "top", "text": null, "emoji": "+1", "user": "me" },
            { "type": "reaction.added", "channel": null, "author": null, "thread": "top", "text": null, "emoji": "eyes", "user": "any" },
            { "type": "reaction.added", "channel": null, "author": null, "thread": "top", "text": null, "emoji": "eyes", "user": "U0456DEF" }
        ])
    );
    assert_eq!(SlackEventKind::ReactionAdded.name(), "reaction.added");
}

#[test]
fn slack_mention_triggers_match_any_channel_and_thread_by_default() {
    let definition = valid(&routine(
        "trigger:\n  manual: false\n  event:\n    - { source: slack, type: message.mentioned }\n    - { source: slack, type: message.mentioned, where: { channel: C0123ABC, author: U0456DEF, text: deploy } }\n",
    ));
    assert_eq!(
        serde_json::to_value(&definition.trigger.slack_events).unwrap(),
        json!([
            { "type": "message.mentioned", "channel": null, "author": null, "thread": "any", "text": null, "emoji": null, "user": null },
            { "type": "message.mentioned", "channel": "C0123ABC", "author": "U0456DEF", "thread": "any", "text": "deploy", "emoji": null, "user": null }
        ])
    );
    assert_eq!(SlackEventKind::MessageMentioned.name(), "message.mentioned");
}

fn slack_event(entry: &str) -> String {
    routine(&format!("trigger:\n  event: [{entry}]\n"))
}

#[test]
fn slack_triggers_reject_unknown_kinds_and_missing_conditions() {
    for (entry, field, kind) in [
        (
            "{ source: slack, type: pr.opened }",
            "trigger.event[0].type",
            IssueKind::Invalid,
        ),
        (
            "{ source: slack, type: pr.opened, where: { emoji: x } }",
            "trigger.event[0].type",
            IssueKind::Invalid,
        ),
        (
            "{ source: slack }",
            "trigger.event[0].type",
            IssueKind::Missing,
        ),
        (
            "{ source: slack, type: message.posted }",
            "trigger.event[0].where",
            IssueKind::Missing,
        ),
        (
            "{ source: slack, type: message.posted, where: {} }",
            "trigger.event[0].where.channel",
            IssueKind::Missing,
        ),
        (
            "{ source: slack, type: reaction.added, where: {} }",
            "trigger.event[0].where.emoji",
            IssueKind::Missing,
        ),
        (
            "{ source: slack, type: reaction.added, where: [] }",
            "trigger.event[0].where",
            IssueKind::Invalid,
        ),
    ] {
        assert_issue(&slack_event(entry), field, kind);
    }
}

#[test]
fn slack_triggers_reject_conditions_of_the_other_kind() {
    for (entry, field) in [
        (
            "{ source: slack, type: message.posted, where: { channel: C1AB, emoji: x } }",
            "trigger.event[0].where.emoji",
        ),
        (
            "{ source: slack, type: message.posted, where: { channel: C1AB, user: me } }",
            "trigger.event[0].where.user",
        ),
        (
            "{ source: slack, type: reaction.added, where: { emoji: x, thread: top } }",
            "trigger.event[0].where.thread",
        ),
        (
            "{ source: slack, type: reaction.added, where: { emoji: x, text: y } }",
            "trigger.event[0].where.text",
        ),
        (
            "{ source: slack, type: reaction.added, where: { emoji: x, author: U1AB } }",
            "trigger.event[0].where.author",
        ),
        (
            "{ source: slack, type: message.mentioned, where: { thread: top } }",
            "trigger.event[0].where.thread",
        ),
    ] {
        assert_issue(&slack_event(entry), field, IssueKind::UnknownField);
    }
}

#[test]
fn slack_trigger_conditions_must_be_well_formed() {
    for (entry, field) in [
        (
            "{ source: slack, type: message.posted, where: { channel: general } }",
            "trigger.event[0].where.channel",
        ),
        (
            "{ source: slack, type: message.posted, where: { channel: \"#general\" } }",
            "trigger.event[0].where.channel",
        ),
        (
            "{ source: slack, type: message.posted, where: { channel: C1 } }",
            "trigger.event[0].where.channel",
        ),
        (
            "{ source: slack, type: message.posted, where: { channel: C1AB, author: C1AB } }",
            "trigger.event[0].where.author",
        ),
        (
            "{ source: slack, type: message.posted, where: { channel: C1AB, author: U1ab } }",
            "trigger.event[0].where.author",
        ),
        (
            "{ source: slack, type: message.posted, where: { channel: C1AB, thread: all } }",
            "trigger.event[0].where.thread",
        ),
        (
            "{ source: slack, type: message.posted, where: { channel: C1AB, text: \" \" } }",
            "trigger.event[0].where.text",
        ),
        (
            "{ source: slack, type: message.posted, where: { channel: [C1AB] } }",
            "trigger.event[0].where.channel",
        ),
        (
            "{ source: slack, type: reaction.added, where: { emoji: \"::\" } }",
            "trigger.event[0].where.emoji",
        ),
        (
            "{ source: slack, type: reaction.added, where: { emoji: \"robot face\" } }",
            "trigger.event[0].where.emoji",
        ),
        (
            "{ source: slack, type: reaction.added, where: { emoji: x, user: C1AB } }",
            "trigger.event[0].where.user",
        ),
        (
            "{ source: slack, type: reaction.added, where: { emoji: x, user: everyone } }",
            "trigger.event[0].where.user",
        ),
        (
            "{ source: slack, type: reaction.added, where: { emoji: x, user: 7 } }",
            "trigger.event[0].where.user",
        ),
        (
            "{ source: slack, type: reaction.added, where: { emoji: x, channel: x } }",
            "trigger.event[0].where.channel",
        ),
        (
            "{ source: slack, type: message.mentioned, where: { channel: x } }",
            "trigger.event[0].where.channel",
        ),
        (
            "{ source: slack, type: message.mentioned, where: { author: x } }",
            "trigger.event[0].where.author",
        ),
        (
            "{ source: slack, type: message.mentioned, where: { text: \" \" } }",
            "trigger.event[0].where.text",
        ),
        (
            "{ source: slack, type: message.mentioned, where: [] }",
            "trigger.event[0].where",
        ),
    ] {
        assert_issue(&slack_event(entry), field, IssueKind::Invalid);
    }
}
