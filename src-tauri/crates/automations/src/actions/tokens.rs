//! The app's credentials, the Linear keys and the tokens automation triggers poll with, share one
//! Keychain item: macOS asks again for each item a new build reads. The item holds a JSON object
//! with one string per credential. It is read once per session and answered from memory after
//! that, failures included, so a denied prompt is not shown again until the user retries.
//!
//! An installation that kept a credential in its own item copies it on its first read. That item is
//! removed once the shared one reads back with the copy, or kept for older versions of the app;
//! either way the shared item wins from then on.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::circleci::SecretItem;

type Tokens = BTreeMap<String, String>;

/// The item a credential lived in before.
pub struct PreviousItem {
    pub key: &'static str,
    pub item: Arc<dyn SecretItem>,
    /// Older versions of the app still read it, so it is never changed.
    pub kept: bool,
}

/// What this session knows of the Keychain.
#[derive(Default)]
struct Session {
    tokens: Option<Result<Tokens, String>>,
    /// The previous items already read, by key, and why that failed.
    previous: BTreeMap<&'static str, Result<(), String>>,
}

/// The Keychain item holding every credential, and the items each one lived in before.
pub struct SharedTokens {
    item: Arc<dyn SecretItem>,
    previous: Vec<PreviousItem>,
    session: Mutex<Session>,
}

impl SharedTokens {
    pub fn new(item: Arc<dyn SecretItem>, previous: Vec<PreviousItem>) -> Arc<Self> {
        Arc::new(Self {
            item,
            previous,
            session: Mutex::default(),
        })
    }

    /// The token saved under `key`, as an item of its own.
    pub fn token(self: &Arc<Self>, key: &'static str) -> Arc<dyn SecretItem> {
        Arc::new(SharedToken {
            tokens: self.clone(),
            key,
        })
    }

    /// Reads the Keychain again instead of answering from memory. A failure keeps the credentials
    /// already in memory.
    pub fn read_fresh(&self, key: &'static str) -> Result<Option<String>, String> {
        let mut session = self.session();
        let saved = self.saved();
        if saved.is_ok() || !matches!(session.tokens, Some(Ok(_))) {
            session.tokens = Some(saved.clone());
            session.previous.clear();
        }
        saved?;
        self.read_in(&mut session, key)
    }

    fn read(&self, key: &'static str) -> Result<Option<String>, String> {
        self.read_in(&mut self.session(), key)
    }

    /// Tries the previous item of `key` again when it could not be read.
    fn retry(&self, key: &'static str) -> Result<Option<String>, String> {
        let mut session = self.session();
        if matches!(session.previous.get(key), Some(Err(_))) {
            session.previous.remove(key);
        }
        self.read_in(&mut session, key)
    }

    fn read_in(&self, session: &mut Session, key: &'static str) -> Result<Option<String>, String> {
        let tokens = self.tokens(session)?;
        if let Some(token) = tokens.get(key) {
            return Ok(Some(token.clone()));
        }
        if let Some(read) = session.previous.get(key) {
            return read.clone().map(|()| None);
        }
        let Some(previous) = self.previous(key) else {
            return Ok(None);
        };
        let read = previous.item.read();
        let outcome = read.as_ref().map(|_| ()).map_err(Clone::clone);
        session.previous.insert(key, outcome);
        let token = read?;
        if let Some(token) = &token {
            session.tokens = Some(Ok(self.copy(previous, token, tokens)));
        }
        Ok(token)
    }

    /// Removing a token removes its previous item first, so it never comes back from it.
    fn write(&self, key: &'static str, value: Option<&str>) -> Result<(), String> {
        let mut session = self.session();
        if matches!(session.tokens, Some(Err(_))) {
            session.tokens = None;
        }
        let mut tokens = self.tokens(&mut session)?;
        let previous = self.previous(key).filter(|previous| !previous.kept);
        match value {
            Some(value) => {
                tokens.insert(key.into(), value.into());
            }
            None => {
                previous.map_or(Ok(()), |previous| previous.item.write(None))?;
                tokens.remove(key);
            }
        }
        self.item.write(Some(&serialize(&tokens)))?;
        session.tokens = Some(Ok(tokens));
        session.previous.insert(key, Ok(()));
        if let Some(previous) = previous.filter(|_| value.is_some()) {
            remove(previous);
        }
        Ok(())
    }

    fn session(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tokens(&self, session: &mut Session) -> Result<Tokens, String> {
        session.tokens.get_or_insert_with(|| self.saved()).clone()
    }

    fn saved(&self) -> Result<Tokens, String> {
        self.item
            .read()?
            .map_or_else(|| Ok(Tokens::new()), |saved| parse(&saved))
    }

    fn previous(&self, key: &str) -> Option<&PreviousItem> {
        self.previous.iter().find(|previous| previous.key == key)
    }

    /// Copies `token` into the shared item. When that fails the previous item stays, to try again
    /// next session, and this one uses the token from memory.
    fn copy(&self, previous: &PreviousItem, token: &str, mut tokens: Tokens) -> Tokens {
        let key = previous.key;
        tokens.insert(key.into(), token.into());
        if let Err(error) = self.item.write(Some(&serialize(&tokens))) {
            log::warn!("Could not copy the {key} to the shared Keychain item: {error}");
        } else if !previous.kept && self.saved().as_ref() == Ok(&tokens) {
            remove(previous);
        }
        tokens
    }
}

fn remove(previous: &PreviousItem) {
    let key = previous.key;
    if let Err(error) = previous.item.write(None) {
        log::warn!("Could not remove the previous Keychain item of the {key}: {error}");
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

    fn retry(&self) -> Result<Option<String>, String> {
        self.tokens.retry(self.key)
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
