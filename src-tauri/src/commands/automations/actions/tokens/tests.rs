use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::super::circleci::SecretItem;
use super::SharedTokens;

const CIRCLECI: &str = "circleci-token";
const SLACK: &str = "slack-token";
const SLACK_APP: &str = "slack-app-token";

#[derive(Default)]
struct FakeItem {
    value: Mutex<Option<String>>,
    read_error: Option<&'static str>,
    write_error: Option<&'static str>,
    forgets_writes: bool,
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

    fn json(&self) -> Value {
        serde_json::from_str(&self.value().unwrap()).unwrap()
    }
}

impl SecretItem for FakeItem {
    fn read(&self) -> Result<Option<String>, String> {
        match self.read_error {
            Some(error) => Err(error.into()),
            None => Ok(self.value()),
        }
    }

    fn write(&self, value: Option<&str>) -> Result<(), String> {
        if let Some(error) = self.write_error {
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
}

impl Fixture {
    fn new(shared: Arc<FakeItem>) -> Self {
        Self {
            shared,
            circleci: FakeItem::empty(),
            slack: FakeItem::empty(),
            slack_app: FakeItem::empty(),
        }
    }

    fn tokens(&self) -> Arc<SharedTokens> {
        let previous: Vec<(&'static str, Arc<dyn SecretItem>)> = vec![
            (CIRCLECI, self.circleci.clone()),
            (SLACK, self.slack.clone()),
            (SLACK_APP, self.slack_app.clone()),
        ];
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
        read_error: Some("Failed to read from keychain: denied"),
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
fn a_denied_write_of_the_shared_item_keeps_the_previous_item() {
    let mut fixture = Fixture::new(Arc::new(FakeItem {
        write_error: Some("Failed to write to keychain: denied"),
        ..FakeItem::default()
    }));
    fixture.slack_app = FakeItem::holding("xapp-secret");
    let tokens = fixture.tokens();

    assert_eq!(
        tokens.token(SLACK_APP).read().unwrap_err(),
        "Failed to write to keychain: denied"
    );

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
        tokens.token(SLACK_APP).read().unwrap_err(),
        "The Keychain did not keep the moved token"
    );

    assert_eq!(fixture.slack_app.value().as_deref(), Some("xapp-secret"));
}

#[test]
fn a_previous_item_that_cannot_be_removed_still_moves_its_token() {
    let mut fixture = Fixture::new(FakeItem::empty());
    fixture.circleci = Arc::new(FakeItem {
        value: Mutex::new(Some("circle-secret".into())),
        write_error: Some("Failed to write to keychain: denied"),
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
        write_error: Some("Failed to write to keychain: denied"),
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
