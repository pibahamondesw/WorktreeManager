//! The Slack user token Slack event triggers poll with. It lives in its own Keychain item; the
//! interface can save it once Slack accepts it, remove it and ask whose it is, never read it back.

use std::sync::Arc;

use tauri::State;

use super::super::blocking;
use super::super::circleci::SecretItem;
use super::api::{RestSlack, SlackAccount, SlackReader, API};

const USER_TOKEN_PREFIX: &str = "xoxp-";

/// The Keychain item holding the Slack token, and the API that checks it.
#[derive(Clone)]
pub struct SlackToken {
    item: Arc<dyn SecretItem>,
    pub(super) root: String,
}

impl SlackToken {
    pub fn new(item: Arc<dyn SecretItem>) -> Self {
        Self::at(item, API)
    }

    pub(super) fn at(item: Arc<dyn SecretItem>, root: &str) -> Self {
        Self {
            item,
            root: root.into(),
        }
    }

    pub fn read(&self) -> Result<Option<String>, String> {
        Ok(self.item.read()?.filter(|token| !token.trim().is_empty()))
    }

    /// Whose the saved token is, as Slack tells; `None` without one.
    fn account(&self) -> Result<Option<SlackAccount>, String> {
        match self.read()? {
            Some(token) => self.check(token).map(Some),
            None => Ok(None),
        }
    }

    /// Saves `token` once Slack accepts it as a user token.
    fn save(&self, token: &str) -> Result<SlackAccount, String> {
        let token = token.trim();
        if !token.starts_with(USER_TOKEN_PREFIX) {
            return Err("Paste the User OAuth Token, which starts with xoxp-".into());
        }
        let account = self.check(token.to_string())?;
        self.item.write(Some(token))?;
        Ok(account)
    }

    fn remove(&self) -> Result<(), String> {
        self.item.write(None)
    }

    fn check(&self, token: String) -> Result<SlackAccount, String> {
        let api = RestSlack::at(Arc::new(move || Ok(Some(token.clone()))), &self.root);
        SlackReader::new(Arc::new(api)).account()
    }
}

#[tauri::command]
pub async fn slack_account(token: State<'_, SlackToken>) -> Result<Option<SlackAccount>, String> {
    let token = token.inner().clone();
    blocking(move || token.account()).await
}

#[tauri::command]
pub async fn slack_token_save(
    token: State<'_, SlackToken>,
    value: String,
) -> Result<SlackAccount, String> {
    let token = token.inner().clone();
    blocking(move || token.save(&value)).await
}

#[tauri::command]
pub fn slack_token_remove(token: State<'_, SlackToken>) -> Result<(), String> {
    token.remove()
}
