use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::super::circleci::SecretItem;
use super::{PreviousItem, SharedTokens};

const CIRCLECI: &str = "circleci-token";
const SLACK: &str = "slack-token";
const SLACK_APP: &str = "slack-app-token";
const LINEAR: &str = "linear-api-keys";
const DENIED_READ: &str = "Failed to read from keychain: denied";
const DENIED_WRITE: &str = "Failed to write to keychain: denied";

#[derive(Default)]
struct FakeItem {
    value: Mutex<Option<String>>,
    read_error: Mutex<Option<&'static str>>,
    write_error: Mutex<Option<&'static str>>,
    forgets_writes: bool,
    reads: AtomicUsize,
}

impl FakeItem {
    fn holding(value: &str) -> Arc<Self> {
        Arc::new(Self {
            value: Mutex::new(Some(value.into())),
            ..Self::default()
        })
    }

    fn empty() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn value(&self) -> Option<String> {
        self.value.lock().unwrap().clone()
    }

    fn deny_reads(&self, denied: bool) {
        *self.read_error.lock().unwrap() = denied.then_some(DENIED_READ);
    }

    fn deny_writes(&self, denied: bool) {
        *self.write_error.lock().unwrap() = denied.then_some(DENIED_WRITE);
    }

    /// How many times it was read since the last call.
    fn reads(&self) -> usize {
        self.reads.swap(0, Ordering::Relaxed)
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.value().unwrap()).unwrap()
    }
}

impl SecretItem for FakeItem {
    fn read(&self) -> Result<Option<String>, String> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        match *self.read_error.lock().unwrap() {
            Some(error) => Err(error.into()),
            None => Ok(self.value()),
        }
    }

    fn write(&self, value: Option<&str>) -> Result<(), String> {
        if let Some(error) = *self.write_error.lock().unwrap() {
            return Err(error.into());
        }
        if !self.forgets_writes {
            *self.value.lock().unwrap() = value.map(String::from);
        }
        Ok(())
    }
}

struct Fixture {
    shared: Arc<FakeItem>,
    circleci: Arc<FakeItem>,
    slack: Arc<FakeItem>,
    slack_app: Arc<FakeItem>,
    linear: Arc<FakeItem>,
}

impl Fixture {
    fn new(shared: Arc<FakeItem>) -> Self {
        Self {
            shared,
            circleci: FakeItem::empty(),
            slack: FakeItem::empty(),
            slack_app: FakeItem::empty(),
            linear: FakeItem::empty(),
        }
    }

    fn tokens(&self) -> Arc<SharedTokens> {
        let previous = [
            (CIRCLECI, &self.circleci),
            (SLACK, &self.slack),
            (SLACK_APP, &self.slack_app),
            (LINEAR, &self.linear),
        ]
        .into_iter()
        .map(|(key, item)| PreviousItem {
            key,
            item: item.clone(),
            kept: key == LINEAR,
        })
        .collect();
        SharedTokens::new(self.shared.clone(), previous)
    }
}

#[test]
fn a_previous_item_moves_into_the_shared_item_on_its_first_read_and_is_removed() {
    let mut fixture = Fixture::new(FakeItem::holding(r#"{"circleci-token":"circle-secret"}"#));
    fixture.slack = FakeItem::holding("xoxp-secret");
    let tokens = fixture.tokens();

    assert_eq!(
        tokens.token(SLACK).read().unwrap().as_deref(),
        Some("xoxp-secret")
    );

    assert_eq!(
        fixture.shared.json(),
        json!({ CIRCLECI: "circle-secret", SLACK: "xoxp-secret" })
    );
    assert_eq!(fixture.slack.value(), None);
    assert_eq!(
        tokens.token(SLACK).read().unwrap().as_deref(),
        Some("xoxp-secret")
    );
}

#[test]
fn without_previous_items_nothing_is_written() {
    let fixture = Fixture::new(FakeItem::empty());
    let tokens = fixture.tokens();

    assert_eq!(tokens.token(CIRCLECI).read().unwrap(), None);
    assert_eq!(tokens.token("other-token").read().unwrap(), None);

    assert_eq!(fixture.shared.value(), None);
}

#[test]
fn the_shared_item_wins_over_previous_items() {
    let mut fixture = Fixture::new(FakeItem::holding(r#"{"slack-token":"xoxp-new"}"#));
    fixture.slack = FakeItem::holding("xoxp-old");
    let tokens = fixture.tokens();

    assert_eq!(
        tokens.token(SLACK).read().unwrap().as_deref(),
        Some("xoxp-new")
    );

    assert_eq!(fixture.slack.value().as_deref(), Some("xoxp-old"));
}

#[test]
fn a_denied_read_of_a_previous_item_keeps_it_and_spares_the_other_tokens() {
    let mut fixture = Fixture::new(FakeItem::empty());
    fixture.circleci = FakeItem::holding("circle-secret");
    fixture.slack = Arc::new(FakeItem {
        value: Mutex::new(Some("xoxp-secret".into())),
        read_error: Mutex::new(Some(DENIED_READ)),
        ..FakeItem::default()
    });
    let tokens = fixture.tokens();

    assert_eq!(
        tokens.token(SLACK).read().unwrap_err(),
        "Failed to read from keychain: denied"
    );
    assert_eq!(
        tokens.token(CIRCLECI).read().unwrap().as_deref(),
        Some("circle-secret")
    );

    assert_eq!(fixture.shared.json(), json!({ CIRCLECI: "circle-secret" }));
    assert_eq!(fixture.slack.value().as_deref(), Some("xoxp-secret"));
}

#[test]
fn a_denied_copy_to_the_shared_item_keeps_the_previous_item_and_uses_its_token() {
    let mut fixture = Fixture::new(Arc::new(FakeItem {
        write_error: Mutex::new(Some(DENIED_WRITE)),
        ..FakeItem::default()
    }));
    fixture.slack_app = FakeItem::holding("xapp-secret");
    let tokens = fixture.tokens();

    for _ in 0..2 {
        assert_eq!(
            tokens.token(SLACK_APP).read().unwrap().as_deref(),
            Some("xapp-secret")
        );
    }
    assert_eq!(fixture.slack_app.reads(), 1);

    assert_eq!(fixture.slack_app.value().as_deref(), Some("xapp-secret"));
}

#[test]
fn a_shared_item_that_does_not_keep_the_copy_keeps_the_previous_item() {
    let mut fixture = Fixture::new(Arc::new(FakeItem {
        forgets_writes: true,
        ..FakeItem::default()
    }));
    fixture.slack_app = FakeItem::holding("xapp-secret");
    let tokens = fixture.tokens();

    assert_eq!(
        tokens.token(SLACK_APP).read().unwrap().as_deref(),
        Some("xapp-secret")
    );

    assert_eq!(fixture.slack_app.value().as_deref(), Some("xapp-secret"));
}

#[test]
fn a_previous_item_that_cannot_be_removed_still_moves_its_token() {
    let mut fixture = Fixture::new(FakeItem::empty());
    fixture.circleci = Arc::new(FakeItem {
        value: Mutex::new(Some("circle-secret".into())),
        write_error: Mutex::new(Some(DENIED_WRITE)),
        ..FakeItem::default()
    });
    let tokens = fixture.tokens();

    assert_eq!(
        tokens.token(CIRCLECI).read().unwrap().as_deref(),
        Some("circle-secret")
    );

    assert_eq!(fixture.shared.json(), json!({ CIRCLECI: "circle-secret" }));
}

#[test]
fn saving_or_removing_a_token_keeps_the_others() {
    let fixture = Fixture::new(FakeItem::holding(
        r#"{"circleci-token":"circle-secret","slack-token":"xoxp-secret"}"#,
    ));
    let tokens = fixture.tokens();

    tokens.token(SLACK_APP).write(Some("xapp-secret")).unwrap();
    tokens.token(SLACK).write(None).unwrap();

    assert_eq!(
        fixture.shared.json(),
        json!({ CIRCLECI: "circle-secret", SLACK_APP: "xapp-secret" })
    );
}

#[test]
fn a_removed_token_never_comes_back_from_its_previous_item() {
    let mut fixture = Fixture::new(FakeItem::holding(r#"{"slack-token":"xoxp-new"}"#));
    fixture.slack = FakeItem::holding("xoxp-old");
    let tokens = fixture.tokens();

    tokens.token(SLACK).write(None).unwrap();

    assert_eq!(fixture.slack.value(), None);
    assert_eq!(tokens.token(SLACK).read().unwrap(), None);
}

#[test]
fn a_previous_item_that_cannot_be_removed_keeps_the_token_saved() {
    let mut fixture = Fixture::new(FakeItem::holding(r#"{"slack-token":"xoxp-new"}"#));
    fixture.slack = Arc::new(FakeItem {
        value: Mutex::new(Some("xoxp-old".into())),
        write_error: Mutex::new(Some(DENIED_WRITE)),
        ..FakeItem::default()
    });
    let tokens = fixture.tokens();

    assert_eq!(
        tokens.token(SLACK).write(None).unwrap_err(),
        "Failed to write to keychain: denied"
    );

    assert_eq!(fixture.shared.json(), json!({ SLACK: "xoxp-new" }));
}

#[test]
fn an_unreadable_shared_item_is_never_overwritten_nor_echoed() {
    let fixture = Fixture::new(FakeItem::holding("\"xoxp-secret\""));
    let tokens = fixture.tokens();

    let read = tokens.token(SLACK).read().unwrap_err();
    let written = tokens.token(SLACK).write(Some("xoxp-other")).unwrap_err();

    assert_eq!(read, "The tokens saved in the Keychain are unreadable");
    assert_eq!(written, read);
    assert_eq!(fixture.shared.value().as_deref(), Some("\"xoxp-secret\""));
}

#[test]
fn a_token_without_a_previous_item_is_saved() {
    let fixture = Fixture::new(FakeItem::empty());
    let tokens = fixture.tokens();

    tokens
        .token("other-token")
        .write(Some("other-secret"))
        .unwrap();

    assert_eq!(
        fixture.shared.json(),
        json!({ "other-token": "other-secret" })
    );
}

#[test]
fn every_credential_is_answered_from_one_read_of_the_shared_item() {
    let fixture = Fixture::new(FakeItem::holding(
        r#"{"circleci-token":"circle-secret","linear-api-keys":"{}"}"#,
    ));
    let tokens = fixture.tokens();

    for _ in 0..3 {
        assert!(tokens.token(CIRCLECI).read().unwrap().is_some());
        assert_eq!(tokens.token(LINEAR).read().unwrap().as_deref(), Some("{}"));
        assert_eq!(tokens.token(SLACK_APP).read().unwrap(), None);
    }

    assert_eq!(fixture.shared.reads(), 1);
    assert_eq!(fixture.slack_app.reads(), 1);
    assert_eq!(fixture.circleci.reads(), 0);
    assert_eq!(fixture.linear.reads(), 0);
}

#[test]
fn a_saved_or_removed_token_is_answered_at_once_without_reading_again() {
    let fixture = Fixture::new(FakeItem::empty());
    let tokens = fixture.tokens();
    let slack = tokens.token(SLACK);
    assert_eq!(slack.read().unwrap(), None);
    fixture.shared.reads();

    slack.write(Some("xoxp-new")).unwrap();
    assert_eq!(slack.read().unwrap().as_deref(), Some("xoxp-new"));
    slack.write(None).unwrap();
    assert_eq!(slack.read().unwrap(), None);

    assert_eq!(fixture.shared.reads(), 0);
}

#[test]
fn a_failed_write_keeps_answering_what_the_keychain_holds() {
    let fixture = Fixture::new(FakeItem::holding(r#"{"slack-token":"xoxp-old"}"#));
    let tokens = fixture.tokens();
    let slack = tokens.token(SLACK);
    fixture.shared.deny_writes(true);

    assert_eq!(slack.write(Some("xoxp-new")).unwrap_err(), DENIED_WRITE);
    assert_eq!(slack.write(None).unwrap_err(), DENIED_WRITE);

    assert_eq!(slack.read().unwrap().as_deref(), Some("xoxp-old"));
}

#[test]
fn the_kept_item_is_copied_once_and_left_as_it_was() {
    let mut fixture = Fixture::new(FakeItem::holding(r#"{"slack-token":"xoxp-secret"}"#));
    fixture.linear = FakeItem::holding("lin-old");
    let read = || fixture.tokens().token(LINEAR).read().unwrap();

    assert_eq!(read().as_deref(), Some("lin-old"));
    assert_eq!(read().as_deref(), Some("lin-old"));

    assert_eq!(
        fixture.shared.json(),
        json!({ LINEAR: "lin-old", SLACK: "xoxp-secret" })
    );
    assert_eq!(fixture.linear.value().as_deref(), Some("lin-old"));
    assert_eq!(fixture.linear.reads(), 1);
}

#[test]
fn what_is_saved_over_the_kept_item_never_goes_back_to_it() {
    let mut fixture = Fixture::new(FakeItem::empty());
    fixture.linear = FakeItem::holding("lin-old");

    fixture.tokens().token(LINEAR).write(Some("{}")).unwrap();

    let next_session = fixture.tokens().token(LINEAR).read().unwrap();
    assert_eq!(next_session.as_deref(), Some("{}"));
    assert_eq!(fixture.linear.value().as_deref(), Some("lin-old"));
}

#[test]
fn a_failed_copy_is_tried_again_next_session() {
    let mut fixture = Fixture::new(FakeItem::empty());
    fixture.linear = FakeItem::holding("lin-old");
    fixture.shared.deny_writes(true);
    let read = || fixture.tokens().token(LINEAR).read().unwrap();

    assert_eq!(read().as_deref(), Some("lin-old"));
    assert_eq!(fixture.shared.value(), None);

    fixture.shared.deny_writes(false);
    assert_eq!(read().as_deref(), Some("lin-old"));
    assert_eq!(fixture.shared.json(), json!({ LINEAR: "lin-old" }));
}

#[test]
fn a_denied_read_is_not_repeated_until_a_fresh_one() {
    let fixture = Fixture::new(FakeItem::holding(r#"{"linear-api-keys":"lin"}"#));
    let tokens = fixture.tokens();
    fixture.shared.deny_reads(true);

    for key in [LINEAR, SLACK, CIRCLECI] {
        assert_eq!(tokens.token(key).read().unwrap_err(), DENIED_READ);
        assert_eq!(tokens.token(key).retry().unwrap_err(), DENIED_READ);
    }
    assert_eq!(fixture.shared.reads(), 1);
    assert_eq!(tokens.read_fresh(LINEAR).unwrap_err(), DENIED_READ);
    assert_eq!(tokens.token(LINEAR).read().unwrap_err(), DENIED_READ);
    assert_eq!(fixture.shared.reads(), 1);

    fixture.shared.deny_reads(false);
    assert_eq!(tokens.read_fresh(LINEAR).unwrap().as_deref(), Some("lin"));
    assert_eq!(tokens.token(SLACK).read().unwrap(), None);
    assert_eq!(fixture.shared.reads(), 1);
}

#[test]
fn a_denied_fresh_read_keeps_the_credentials_in_memory() {
    let fixture = Fixture::new(FakeItem::holding(r#"{"linear-api-keys":"lin"}"#));
    let tokens = fixture.tokens();
    tokens.token(LINEAR).read().unwrap();
    fixture.shared.deny_reads(true);

    assert_eq!(tokens.read_fresh(LINEAR).unwrap_err(), DENIED_READ);

    assert_eq!(tokens.token(LINEAR).read().unwrap().as_deref(), Some("lin"));
}

#[test]
fn a_fresh_read_finds_again_a_token_that_could_not_be_copied() {
    let mut fixture = Fixture::new(FakeItem::empty());
    fixture.linear = FakeItem::holding("lin-old");
    fixture.shared.deny_writes(true);
    let tokens = fixture.tokens();
    tokens.token(LINEAR).read().unwrap();

    assert_eq!(
        tokens.read_fresh(LINEAR).unwrap().as_deref(),
        Some("lin-old")
    );
}

#[test]
fn saving_a_token_reads_again_what_was_denied_and_never_overwrites_it_unread() {
    let fixture = Fixture::new(FakeItem::holding(r#"{"linear-api-keys":"lin"}"#));
    let tokens = fixture.tokens();
    let slack = tokens.token(SLACK);
    fixture.shared.deny_reads(true);
    slack.read().unwrap_err();

    assert_eq!(slack.write(Some("xoxp-new")).unwrap_err(), DENIED_READ);
    assert_eq!(fixture.shared.json(), json!({ LINEAR: "lin" }));

    fixture.shared.deny_reads(false);
    slack.write(Some("xoxp-new")).unwrap();
    assert_eq!(
        fixture.shared.json(),
        json!({ LINEAR: "lin", SLACK: "xoxp-new" })
    );
}

#[test]
fn a_denied_previous_item_is_read_again_only_when_the_user_retries() {
    let mut fixture = Fixture::new(FakeItem::empty());
    fixture.slack = FakeItem::holding("xoxp-secret");
    fixture.slack.deny_reads(true);
    let tokens = fixture.tokens();
    let slack = tokens.token(SLACK);

    assert_eq!(slack.read().unwrap_err(), DENIED_READ);
    assert_eq!(slack.read().unwrap_err(), DENIED_READ);
    assert_eq!(fixture.slack.reads(), 1);

    fixture.slack.deny_reads(false);
    assert_eq!(slack.retry().unwrap().as_deref(), Some("xoxp-secret"));
    assert_eq!(slack.retry().unwrap().as_deref(), Some("xoxp-secret"));
    assert_eq!(fixture.slack.reads(), 1);
}
