//! The CircleCI personal token CircleCI event triggers poll with, kept in Keychain with the app's
//! other credentials. The interface can save one once CircleCI accepts it, remove it and ask
//! whether one is saved, never read it back.

use std::sync::Arc;

use tauri::State;

use super::super::blocking;
use super::api::{CircleciReader, RestCircleci, API};
use wtm_base::service::ServiceError;

/// One secret in Keychain.
pub trait SecretItem: Send + Sync {
    fn read(&self) -> Result<Option<String>, String>;
    /// Reads it for the user, trying again a failure that was only of this secret.
    fn retry(&self) -> Result<Option<String>, String> {
        self.read()
    }
    /// Removes the item when `value` is `None`.
    fn write(&self, value: Option<&str>) -> Result<(), String>;
}

/// The CircleCI token in Keychain, and the API that checks it.
#[derive(Clone)]
pub struct CircleciToken {
    item: Arc<dyn SecretItem>,
    root: String,
}

impl CircleciToken {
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

    /// Whether CircleCI accepts the saved token now.
    pub fn check(&self) -> Result<(), ServiceError> {
        self.accepted(self.read()?)
    }

    fn saved(&self) -> Result<bool, String> {
        Ok(present(self.item.retry()?).is_some())
    }

    /// Saves `token` once CircleCI accepts it. A blank one removes the saved one.
    fn save(&self, token: Option<&str>) -> Result<(), String> {
        let token = token.map(str::trim).filter(|token| !token.is_empty());
        if let Some(token) = token {
            self.accepted(Some(token.to_string()))?;
        }
        self.item.write(token)
    }

    fn accepted(&self, token: Option<String>) -> Result<(), ServiceError> {
        let api = RestCircleci::at(Arc::new(move || Ok(token.clone())), &self.root);
        CircleciReader::new(Arc::new(api)).me().map(drop)
    }
}

fn present(token: Option<String>) -> Option<String> {
    token.filter(|token| !token.trim().is_empty())
}

#[tauri::command(async)]
pub fn circleci_token_saved(token: State<'_, CircleciToken>) -> Result<bool, String> {
    token.saved()
}

#[tauri::command]
pub async fn circleci_token_save(
    token: State<'_, CircleciToken>,
    value: Option<String>,
) -> Result<(), String> {
    let token = token.inner().clone();
    blocking(move || token.save(value.as_deref())).await
}
