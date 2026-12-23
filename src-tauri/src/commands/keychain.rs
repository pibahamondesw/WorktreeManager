//! The Linear keys, stored with the app's other credentials in [`SharedTokens`]. Callers treat them
//! as one opaque string; its shape is the frontend's concern.

use std::sync::Arc;

use tauri::State;

use super::automations::actions::{linear::SecretReader, tokens::SharedTokens};

#[cfg(test)]
mod tests;

/// The key of the Linear keys in the shared item, and the item they had to themselves before.
pub const LINEAR_KEYS_ACCOUNT: &str = "linear-api-keys";

pub struct LinearKeys(pub Arc<SharedTokens>);

impl LinearKeys {
    /// Reads the keys for automations, from memory once this session read them.
    pub fn reader(&self) -> SecretReader {
        let keys = self.0.token(LINEAR_KEYS_ACCOUNT);
        Arc::new(move || keys.read())
    }
}

/// Read the stored secret, or `None` when nothing has been stored yet. `fresh` reads the keychain
/// again, to retry a failure or check a write, instead of answering what this session knows.
///
/// The empty case is deliberately not an error: a denied authorization prompt fails
/// instead, so a caller about to drop its own on-disk copy can tell "nothing here" from
/// "could not look" and keep the copy in the second case.
#[tauri::command(async)]
pub fn keychain_get(keys: State<'_, LinearKeys>, fresh: bool) -> Result<Option<String>, String> {
    if fresh {
        keys.0.read_fresh(LINEAR_KEYS_ACCOUNT)
    } else {
        keys.0.token(LINEAR_KEYS_ACCOUNT).read()
    }
}

#[tauri::command(async)]
pub fn keychain_set(keys: State<'_, LinearKeys>, value: String) -> Result<(), String> {
    keys.0.token(LINEAR_KEYS_ACCOUNT).write(Some(&value))
}
