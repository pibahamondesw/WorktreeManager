//! The CircleCI personal token CircleCI event triggers poll with, kept in Keychain with the app's
//! other credentials. The interface can save or remove it and ask whether one is saved, never read
//! it back.

use std::sync::Arc;

use tauri::State;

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

/// The CircleCI token in Keychain.
#[derive(Clone)]
pub struct CircleciToken(pub Arc<dyn SecretItem>);

impl CircleciToken {
    pub fn read(&self) -> Result<Option<String>, String> {
        Ok(present(self.0.read()?))
    }

    fn saved(&self) -> Result<bool, String> {
        Ok(present(self.0.retry()?).is_some())
    }

    /// A blank token removes the saved one.
    fn save(&self, token: Option<&str>) -> Result<(), String> {
        let token = token.map(str::trim).filter(|token| !token.is_empty());
        self.0.write(token)
    }
}

fn present(token: Option<String>) -> Option<String> {
    token.filter(|token| !token.trim().is_empty())
}

#[tauri::command(async)]
pub fn circleci_token_saved(token: State<'_, CircleciToken>) -> Result<bool, String> {
    token.saved()
}

#[tauri::command(async)]
pub fn circleci_token_save(
    token: State<'_, CircleciToken>,
    value: Option<String>,
) -> Result<(), String> {
    token.save(value.as_deref())
}
