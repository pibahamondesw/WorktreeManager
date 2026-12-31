//! The Slack user token Slack event triggers poll with, and the app-level token their socket opens
//! with, kept in Keychain with the app's other credentials. The interface can save one once Slack
//! accepts it, remove it and ask whether it is saved, or whose it is, never read it back.

use std::sync::Arc;

use tauri::State;

use super::super::blocking;
use super::super::circleci::SecretItem;
use super::api::{RestSlack, SlackAccount, SlackReader, API};
use super::socket::{socket_url, SocketState};
use wtm_base::service::ServiceError;

const USER_TOKEN_PREFIX: &str = "xoxp-";
const APP_TOKEN_PREFIX: &str = "xapp-";

fn present(token: Option<String>) -> Option<String> {
    token.filter(|token| !token.trim().is_empty())
}

/// The Slack token in Keychain, and the API that checks it.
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
        Ok(present(self.item.read()?))
    }

    /// Whether Slack accepts the saved token now.
    pub fn check(&self) -> Result<(), ServiceError> {
        self.account_of(self.read()?).map(drop)
    }

    /// Whose the saved token is, as Slack tells; `None` without one.
    fn account(&self) -> Result<Option<SlackAccount>, String> {
        match present(self.item.retry()?) {
            Some(token) => Ok(Some(self.account_of(Some(token))?)),
            None => Ok(None),
        }
    }

    /// Saves `token` once Slack accepts it as a user token.
    fn save(&self, token: &str) -> Result<SlackAccount, String> {
        let token = token.trim();
        if !token.starts_with(USER_TOKEN_PREFIX) {
            return Err("Paste the User OAuth Token, which starts with xoxp-".into());
        }
        let account = self.account_of(Some(token.to_string()))?;
        self.item.write(Some(token))?;
        Ok(account)
    }

    fn remove(&self) -> Result<(), String> {
        self.item.write(None)
    }

    fn account_of(&self, token: Option<String>) -> Result<SlackAccount, ServiceError> {
        let api = RestSlack::at(Arc::new(move || Ok(token.clone())), &self.root);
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

#[tauri::command(async)]
pub fn slack_token_remove(token: State<'_, SlackToken>) -> Result<(), String> {
    token.remove()
}

/// The Slack app-level token in Keychain, which opens the socket.
#[derive(Clone)]
pub struct SlackAppToken {
    item: Arc<dyn SecretItem>,
    pub(super) root: String,
    state: Arc<SocketState>,
}

impl SlackAppToken {
    pub fn new(item: Arc<dyn SecretItem>, state: Arc<SocketState>) -> Self {
        Self::at(item, state, API)
    }

    pub(super) fn at(item: Arc<dyn SecretItem>, state: Arc<SocketState>, root: &str) -> Self {
        Self {
            item,
            root: root.into(),
            state,
        }
    }

    pub fn read(&self) -> Result<Option<String>, String> {
        Ok(present(self.item.read()?))
    }

    /// What the socket opened with this token and the Slack triggers tell each other.
    pub fn state(&self) -> Arc<SocketState> {
        self.state.clone()
    }

    /// Saves `token` once Slack opens a socket address with it.
    fn save(&self, token: &str) -> Result<(), String> {
        let token = token.trim();
        if !token.starts_with(APP_TOKEN_PREFIX) {
            return Err("Paste the App-Level Token, which starts with xapp-".into());
        }
        socket_url(token.to_string(), &self.root)?;
        self.item.write(Some(token))?;
        self.state.token_changed();
        Ok(())
    }

    fn remove(&self) -> Result<(), String> {
        self.item.write(None)?;
        self.state.token_changed();
        Ok(())
    }
}

#[tauri::command(async)]
pub fn slack_app_token_saved(token: State<'_, SlackAppToken>) -> Result<bool, String> {
    Ok(present(token.item.retry()?).is_some())
}

#[tauri::command]
pub async fn slack_app_token_save(
    token: State<'_, SlackAppToken>,
    value: String,
) -> Result<(), String> {
    let token = token.inner().clone();
    blocking(move || token.save(&value)).await
}

/// Whether Slack turned off the app's events, so the socket brings nothing.
#[tauri::command]
pub fn slack_events_off(token: State<'_, SlackAppToken>) -> bool {
    token.state.events_off()
}

#[tauri::command(async)]
pub fn slack_app_token_remove(token: State<'_, SlackAppToken>) -> Result<(), String> {
    token.remove()
}
