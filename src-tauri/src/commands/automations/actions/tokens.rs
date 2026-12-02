//! The tokens automation triggers poll with share one Keychain item, apart from the Linear keys
//! the frontend rewrites whole: macOS asks again for each item a new build reads. The item holds
//! a JSON object with one key per token. An installation that kept each token in its own item
//! moves each one on its first read, and removes its item once the shared one reads back with it.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use super::circleci::SecretItem;

type Tokens = BTreeMap<String, String>;

/// The Keychain item holding every token, and the items each one lived in before.
pub struct SharedTokens {
    item: Arc<dyn SecretItem>,
    previous: Vec<(&'static str, Arc<dyn SecretItem>)>,
    lock: Mutex<()>,
}

impl SharedTokens {
    pub fn new(
        item: Arc<dyn SecretItem>,
        previous: Vec<(&'static str, Arc<dyn SecretItem>)>,
    ) -> Arc<Self> {
        Arc::new(Self {
            item,
            previous,
            lock: Mutex::default(),
        })
    }

    /// The token saved under `key`, as an item of its own.
    pub fn token(self: &Arc<Self>, key: &'static str) -> Arc<dyn SecretItem> {
        Arc::new(SharedToken {
            tokens: self.clone(),
            key,
        })
    }

    fn read(&self, key: &str) -> Result<Option<String>, String> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let tokens = self.saved()?;
        match tokens.get(key) {
            Some(token) => Ok(Some(token.clone())),
            None => self.move_previous(key, tokens),
        }
    }

    /// Removes the previous item of `key` first, so a removed token never comes back from it.
    fn write(&self, key: &str, value: Option<&str>) -> Result<(), String> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(previous) = self.previous(key) {
            previous.write(None)?;
        }
        let mut tokens = self.saved()?;
        match value {
            Some(value) => tokens.insert(key.into(), value.into()),
            None => tokens.remove(key),
        };
        self.item.write(Some(&serialize(&tokens)))
    }

    fn saved(&self) -> Result<Tokens, String> {
        self.item
            .read()?
            .map_or_else(|| Ok(Tokens::new()), |saved| parse(&saved))
    }

    fn previous(&self, key: &str) -> Option<&Arc<dyn SecretItem>> {
        self.previous
            .iter()
            .find(|(previous_key, _)| *previous_key == key)
            .map(|(_, item)| item)
    }

    /// Copies the token of the previous item of `key` into the shared one. Any failure leaves it
    /// where it was, to try again on the next read.
    fn move_previous(&self, key: &str, mut tokens: Tokens) -> Result<Option<String>, String> {
        let Some(previous) = self.previous(key) else {
            return Ok(None);
        };
        let Some(token) = previous.read()? else {
            return Ok(None);
        };
        tokens.insert(key.into(), token.clone());
        self.item.write(Some(&serialize(&tokens)))?;
        if self.saved()? != tokens {
            return Err("The Keychain did not keep the moved token".into());
        }
        if let Err(error) = previous.write(None) {
            log::warn!("Could not remove the previous Keychain item of the {key}: {error}");
        }
        Ok(Some(token))
    }
}

/// One token of the shared item.
struct SharedToken {
    tokens: Arc<SharedTokens>,
    key: &'static str,
}

impl SecretItem for SharedToken {
    fn read(&self) -> Result<Option<String>, String> {
        self.tokens.read(self.key)
    }

    fn write(&self, value: Option<&str>) -> Result<(), String> {
        self.tokens.write(self.key, value)
    }
}

fn parse(saved: &str) -> Result<Tokens, String> {
    serde_json::from_str(saved)
        .map_err(|_| "The tokens saved in the Keychain are unreadable".into())
}

fn serialize(tokens: &Tokens) -> String {
    serde_json::to_string(tokens).expect("a map of strings serializes")
}
