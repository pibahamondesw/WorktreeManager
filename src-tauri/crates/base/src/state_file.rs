//! JSON files where the app keeps its own state, shared by every task.
use std::fs;
use std::io::ErrorKind;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::user_file::UserFile;

/// A missing file reads as `T::default()`. One whose contents can't be parsed is set aside under
/// another name, so nothing overwrites it. One that can't be read at all may be intact, so it
/// stays in place and updates fail.
#[derive(Clone)]
pub struct StateFile<T> {
    path: PathBuf,
    lock: &'static Mutex<()>,
    state: PhantomData<fn() -> T>,
}

struct Loaded<T> {
    stored: Value,
    state: T,
}

impl<T: Default + Serialize + DeserializeOwned> StateFile<T> {
    /// Every instance for the same file must share `lock`.
    pub fn new(path: PathBuf, lock: &'static Mutex<()>) -> Self {
        Self {
            path,
            lock,
            state: PhantomData,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read(&self) -> T {
        let _guard = self.lock.lock().unwrap();
        self.load()
            .map(|loaded| loaded.state)
            .unwrap_or_else(|error| {
                log::warn!("{error}");
                T::default()
            })
    }

    /// Saves what `change` leaves, unless it fails or changes nothing. Fields this version doesn't
    /// know survive in the records it keeps, so a newer version finds them again.
    pub fn update<R>(&self, change: impl FnOnce(&mut T) -> Result<R, String>) -> Result<R, String> {
        let _guard = self.lock.lock().unwrap();
        let Loaded { stored, mut state } = self.load()?;
        let before = to_value(&state);
        let result = change(&mut state)?;
        let after = to_value(&state);
        if after != before {
            self.save(&merge_state(stored, &before, after))?;
        }
        Ok(result)
    }

    fn load(&self) -> Result<Loaded<T>, String> {
        let contents = match fs::read(&self.path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Loaded::default()),
            Err(error) => return Err(format!("Cannot read {}: {error}", self.path.display())),
        };
        match parse(&contents) {
            Ok(loaded) => Ok(loaded),
            Err(error) => {
                self.set_aside(&error)?;
                Ok(Loaded::default())
            }
        }
    }

    fn set_aside(&self, reason: &serde_json::Error) -> Result<(), String> {
        let display = self.path.display();
        let mut aside = self.path.clone().into_os_string();
        aside.push(format!(".{}.unreadable", uuid::Uuid::new_v4().simple()));
        let aside = PathBuf::from(aside);
        fs::rename(&self.path, &aside)
            .map_err(|e| format!("Cannot set aside the unreadable {display}: {e}"))?;
        let kept = aside.display();
        log::error!("{display} is unreadable ({reason}); kept as {kept}");
        Ok(())
    }

    fn save(&self, state: &Value) -> Result<(), String> {
        let dir = self.path.parent().unwrap_or(&self.path);
        fs::create_dir_all(dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
        UserFile::new(&self.path).replace(format!("{state:#}"))
    }
}

impl<T: Default + Serialize> Default for Loaded<T> {
    fn default() -> Self {
        let state = T::default();
        Self {
            stored: to_value(&state),
            state,
        }
    }
}

fn parse<T: DeserializeOwned>(contents: &[u8]) -> Result<Loaded<T>, serde_json::Error> {
    let stored: Value = serde_json::from_slice(contents)?;
    let state = T::deserialize(&stored)?;
    Ok(Loaded { stored, state })
}

fn to_value(state: &impl Serialize) -> Value {
    serde_json::to_value(state).expect("app state serializes")
}

fn merge_state(stored: Value, before: &Value, after: Value) -> Value {
    match (stored, before, after) {
        (Value::Object(stored), Value::Object(before), Value::Object(after)) => {
            Value::Object(merge_fields(stored, before, after))
        }
        (stored, before, after) => merge_value(stored, before, after),
    }
}

fn merge_fields(
    stored: Map<String, Value>,
    before: &Map<String, Value>,
    mut after: Map<String, Value>,
) -> Map<String, Value> {
    for (key, stored) in stored {
        match (before.get(&key), after.remove(&key)) {
            (Some(before), Some(value)) => {
                after.insert(key, merge_value(stored, before, value));
            }
            (None, value) => {
                after.insert(key, value.unwrap_or(stored));
            }
            (Some(_), None) => {}
        }
    }
    after
}

/// An object that changed is the same record only when its `id` says so. Otherwise it was
/// replaced, and the unknown fields described the earlier one.
fn merge_value(stored: Value, before: &Value, after: Value) -> Value {
    if *before == after {
        return stored;
    }
    let same_record = same_id(before, &after);
    match (stored, before, after) {
        (Value::Array(stored), Value::Array(before), Value::Array(after)) => {
            Value::Array(merge_items(stored, before, after))
        }
        (Value::Object(stored), Value::Object(before), Value::Object(after)) if same_record => {
            Value::Object(merge_fields(stored, before, after))
        }
        (_, _, after) => after,
    }
}

fn merge_items(stored: Vec<Value>, before: &[Value], after: Vec<Value>) -> Vec<Value> {
    let mut earlier: Vec<(Value, &Value)> = stored.into_iter().zip(before).collect();
    let merge = |item: Value| {
        let kept = earlier
            .iter()
            .position(|(_, before)| **before == item || same_id(before, &item));
        match kept {
            Some(index) => {
                let (stored, before) = earlier.remove(index);
                merge_value(stored, before, item)
            }
            None => item,
        }
    };
    after.into_iter().map(merge).collect()
}

fn same_id(before: &Value, after: &Value) -> bool {
    before
        .get("id")
        .is_some_and(|id| after.get("id") == Some(id))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;

    use serde::Deserialize;
    use serde_json::json;

    use super::*;

    static LOCK: Mutex<()> = Mutex::new(());

    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    struct Tab {
        id: String,
        agent: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<String>,
    }

    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    struct Link {
        conversation: String,
    }

    type Tabs = HashMap<String, Vec<Tab>>;
    type Links = HashMap<String, Link>;

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("wm-state-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn file<T: Default + Serialize + DeserializeOwned>(&self) -> StateFile<T> {
            StateFile::new(self.0.join("state.json"), &LOCK)
        }

        fn entries(&self) -> Vec<PathBuf> {
            let entries = fs::read_dir(&self.0).unwrap();
            entries.map(|entry| entry.unwrap().path()).collect()
        }

        fn set_mode(&self, mode: u32) {
            fs::set_permissions(&self.0, fs::Permissions::from_mode(mode)).unwrap();
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn link(conversation: &str) -> Link {
        Link {
            conversation: conversation.into(),
        }
    }

    fn add_link(file: &StateFile<Links>, key: &str, conversation: &str) -> Result<(), String> {
        file.update(|links| {
            links.insert(key.into(), link(conversation));
            Ok(())
        })
    }

    fn stored(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn a_missing_file_reads_as_empty_and_is_created_with_its_directory() {
        let directory = TestDirectory::new();
        let path = directory.0.join("nested/state.json");
        let file: StateFile<Links> = StateFile::new(path.clone(), &LOCK);
        assert!(file.read().is_empty());
        assert!(!path.exists());

        add_link(&file, "t1", "c1").unwrap();
        assert_eq!(file.read()["t1"], link("c1"));
    }

    #[test]
    fn unparseable_contents_are_set_aside_intact() {
        for contents in ["{not json", "", r#"{"t1":{"conversation":7}}"#] {
            let directory = TestDirectory::new();
            let file = directory.file::<Links>();
            fs::write(file.path(), contents).unwrap();

            assert!(file.read().is_empty());
            add_link(&file, "t2", "c2").unwrap();

            assert_eq!(file.read(), HashMap::from([("t2".into(), link("c2"))]));
            let aside: Vec<PathBuf> = directory
                .entries()
                .into_iter()
                .filter(|path| path != file.path())
                .collect();
            assert_eq!(aside.len(), 1);
            assert!(aside[0].to_string_lossy().ends_with(".unreadable"));
            assert_eq!(fs::read_to_string(&aside[0]).unwrap(), contents);
        }
    }

    #[test]
    fn a_damaged_file_that_cannot_be_set_aside_is_not_overwritten() {
        let directory = TestDirectory::new();
        let file = directory.file::<Links>();
        fs::write(file.path(), "{not json").unwrap();
        directory.set_mode(0o500);
        let saved = add_link(&file, "t1", "c1");
        directory.set_mode(0o700);

        assert!(saved.unwrap_err().starts_with("Cannot set aside"));
        assert_eq!(fs::read_to_string(file.path()).unwrap(), "{not json");
    }

    #[test]
    fn a_file_that_cannot_be_read_stays_in_place_and_fails_updates() {
        let directory = TestDirectory::new();
        let file = directory.file::<Links>();
        add_link(&file, "t1", "c1").unwrap();
        let set_mode =
            |mode| fs::set_permissions(file.path(), fs::Permissions::from_mode(mode)).unwrap();
        set_mode(0o000);
        assert!(file.read().is_empty());
        let saved = add_link(&file, "t2", "c2");
        set_mode(0o600);

        assert!(saved.unwrap_err().starts_with("Cannot read"));
        assert_eq!(file.read(), HashMap::from([("t1".into(), link("c1"))]));
        assert_eq!(directory.entries().len(), 1);
    }

    #[test]
    fn a_directory_that_cannot_be_created_fails_the_update() {
        let directory = TestDirectory::new();
        directory.set_mode(0o500);
        let file: StateFile<Links> = StateFile::new(directory.0.join("nested/state.json"), &LOCK);
        let saved = add_link(&file, "t1", "c1");
        directory.set_mode(0o700);
        assert!(saved.unwrap_err().starts_with("Cannot create"));
    }

    #[test]
    fn nothing_is_written_when_the_change_fails_or_changes_nothing() {
        let directory = TestDirectory::new();
        let file = directory.file::<Links>();
        file.update(|_| Ok(())).unwrap();
        let failed: Result<(), String> = file.update(|links| {
            links.insert("t1".into(), link("c1"));
            Err("refused".into())
        });
        assert_eq!(failed, Err("refused".into()));
        assert!(directory.entries().is_empty());
    }

    #[test]
    fn unknown_fields_survive_in_kept_and_edited_records() {
        let directory = TestDirectory::new();
        let file = directory.file::<Tabs>();
        let tabs = json!({
            "t1": [
                { "id": "main", "agent": "claude", "item": "i1", "title": "Fix" },
                { "id": "a1", "agent": "codex", "title": "Closed" },
                { "id": "b2", "agent": "codex", "title": "Review" },
            ],
            "t2": [{ "id": "main", "agent": "grok", "pinned": true }],
            "t3": [{ "id": "main", "agent": "grok" }],
        });
        fs::write(file.path(), tabs.to_string()).unwrap();

        file.update(|tabs| {
            tabs.remove("t3");
            let tabs = tabs.get_mut("t1").unwrap();
            tabs[0].agent = "opencode".into();
            tabs[0].item = None;
            tabs.remove(1);
            tabs.push(Tab {
                id: "c3".into(),
                agent: "claude".into(),
                item: None,
            });
            Ok(())
        })
        .unwrap();

        assert_eq!(
            stored(file.path()),
            json!({
                "t1": [
                    { "id": "main", "agent": "opencode", "title": "Fix" },
                    { "id": "b2", "agent": "codex", "title": "Review" },
                    { "id": "c3", "agent": "claude" },
                ],
                "t2": [{ "id": "main", "agent": "grok", "pinned": true }],
            })
        );
    }

    #[test]
    fn a_replaced_record_does_not_inherit_unknown_fields() {
        let directory = TestDirectory::new();
        let file = directory.file::<Links>();
        let links = json!({
            "t1": { "conversation": "c1", "fork": "parent" },
            "t2": { "conversation": "c2", "fork": "other" },
        });
        fs::write(file.path(), links.to_string()).unwrap();

        add_link(&file, "t1", "c3").unwrap();

        assert_eq!(
            stored(file.path()),
            json!({
                "t1": { "conversation": "c3" },
                "t2": { "conversation": "c2", "fork": "other" },
            })
        );
    }

    #[test]
    fn a_list_keeps_the_unknown_fields_of_the_entries_left() {
        let directory = TestDirectory::new();
        let file = directory.file::<Vec<Link>>();
        let links = json!([{ "conversation": "c1" }, { "conversation": "c2", "name": "Two" }]);
        fs::write(file.path(), links.to_string()).unwrap();

        file.update(|links| {
            links.remove(0);
            links.push(link("c3"));
            Ok(())
        })
        .unwrap();

        assert_eq!(
            stored(file.path()),
            json!([{ "conversation": "c2", "name": "Two" }, { "conversation": "c3" }])
        );
    }

    #[test]
    fn a_field_only_known_when_set_takes_the_new_value() {
        let directory = TestDirectory::new();
        let file = directory.file::<Tabs>();
        let tabs = json!({ "t1": [{ "id": "main", "agent": "claude", "item": null }] });
        fs::write(file.path(), tabs.to_string()).unwrap();
        file.update(|tabs| {
            tabs.get_mut("t1").unwrap()[0].item = Some("i1".into());
            Ok(())
        })
        .unwrap();
        assert_eq!(file.read()["t1"][0].item.as_deref(), Some("i1"));
    }
}
