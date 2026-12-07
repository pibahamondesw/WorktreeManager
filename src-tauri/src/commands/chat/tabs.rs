//! The chat tabs open in each task, in order, and the agent each runs. Kept in app data, never in
//! a worktree. A tab's conversation is remembered under its slot in the conversation store; the
//! main tab keeps the legacy per-agent slot, so a task chatted in before tabs resumes it. A task
//! with no tabs recorded gets its main tab, running `main_agent`, the first time they are read;
//! from then on the record decides the main tab's agent, whatever agent the task later shows.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};

use super::model::SubagentLaunch;
use super::subagents::{subagent_store, ParentChat};
use super::{conversation_store, primary_folder, ChatRegistry};

pub const MAIN_TAB: &str = "main";
const SIDE_TAB_PREFIX: &str = "side-";
const TABS_EVENT: &str = "chat-tabs";

/// A tab other than the main one.
pub fn extra_tab(tab: Option<&str>) -> Option<&str> {
    tab.filter(|tab| !tab.is_empty() && *tab != MAIN_TAB)
}

/// A side chat's tab: never recorded among the task's tabs, and its conversation is not kept.
pub fn is_side_tab(tab: Option<&str>) -> bool {
    tab.is_some_and(|tab| tab.starts_with(SIDE_TAB_PREFIX))
}

/// Where a tab's agent session and conversation are kept: the agent for the main tab,
/// `agent@tab` for the others.
pub fn slot(agent: &str, tab: Option<&str>) -> String {
    match extra_tab(tab) {
        Some(tab) => format!("{agent}@{tab}"),
        None => agent.to_string(),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatTab {
    pub id: String,
    pub agent: String,
    /// The automation item whose conversation an automation left in the tab, until the owner
    /// writes there; a later item of the same automation may take the tab over once it ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_item: Option<AutomationItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationItem {
    pub automation: String,
    pub run_id: String,
    pub item: String,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatTabInfo {
    #[serde(flatten)]
    tab: ChatTab,
    conversation_id: Option<String>,
    /// The chat that started the tab's conversation with `wtm task chat --subagent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    launched_by: Option<ParentChat>,
    /// The conversations the tab's conversation launched with `wtm task chat --subagent`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    subagents: Vec<SubagentLaunch>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TabsChanged {
    task_id: String,
}

pub struct TabStore {
    dir: PathBuf,
    path: PathBuf,
}

static STORE_LOCK: Mutex<()> = Mutex::new(());

fn main_tab(agent: &str) -> ChatTab {
    ChatTab {
        id: MAIN_TAB.into(),
        agent: agent.into(),
        automation_item: None,
    }
}

fn new_tab_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

impl TabStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            path: dir.join("chat-tabs.json"),
        }
    }

    fn read(&self) -> HashMap<String, Vec<ChatTab>> {
        fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn write(&self, map: &HashMap<String, Vec<ChatTab>>) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|e| format!("create {}: {e}", self.dir.display()))?;
        let text = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, text).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &self.path).map_err(|e| format!("save {}: {e}", self.path.display()))
    }

    fn change<T>(
        &self,
        task_id: &str,
        main_agent: &str,
        edit: impl FnOnce(&mut Vec<ChatTab>) -> Result<T, String>,
    ) -> Result<T, String> {
        let _guard = STORE_LOCK.lock().unwrap();
        let mut map = self.read();
        let tabs = map
            .entry(task_id.to_string())
            .or_insert_with(|| vec![main_tab(main_agent)]);
        let result = edit(tabs)?;
        self.write(&map)?;
        Ok(result)
    }

    /// The task's tabs. A task without a record gets its main tab running `main_agent`, kept so
    /// the main tab's agent no longer follows the caller's; without `main_agent` it has none.
    pub fn list(&self, task_id: &str, main_agent: Option<&str>) -> Result<Vec<ChatTab>, String> {
        let _guard = STORE_LOCK.lock().unwrap();
        let mut map = self.read();
        if let Some(tabs) = map.get(task_id) {
            return Ok(tabs.clone());
        }
        let Some(agent) = main_agent else {
            return Ok(Vec::new());
        };
        let tabs = vec![main_tab(agent)];
        map.insert(task_id.to_string(), tabs.clone());
        self.write(&map)?;
        Ok(tabs)
    }

    pub fn open(&self, task_id: &str, main_agent: &str, agent: &str) -> Result<ChatTab, String> {
        self.open_tab(task_id, main_agent, agent, None)
    }

    /// Opens a tab keeping the conversation of an automation item.
    pub fn open_for_automation(
        &self,
        task_id: &str,
        agent: &str,
        item: &AutomationItem,
    ) -> Result<ChatTab, String> {
        self.open_tab(task_id, agent, agent, Some(item.clone()))
    }

    fn open_tab(
        &self,
        task_id: &str,
        main_agent: &str,
        agent: &str,
        automation_item: Option<AutomationItem>,
    ) -> Result<ChatTab, String> {
        self.change(task_id, main_agent, |tabs| {
            let tab = ChatTab {
                id: new_tab_id(),
                agent: agent.into(),
                automation_item,
            };
            tabs.push(tab.clone());
            Ok(tab)
        })
    }

    /// The tab keeps `next`'s conversation, unless the owner took it since `left` left it.
    pub fn hand_to_next_item(
        &self,
        task_id: &str,
        tab: &str,
        left: &AutomationItem,
        next: &AutomationItem,
    ) -> Result<(), String> {
        self.edit_automation_item(task_id, tab, |item| {
            if item.as_ref() == Some(left) {
                *item = Some(next.clone());
            }
        })
    }

    /// The tab's conversation is the owner's from now on.
    pub fn release_to_owner(&self, task_id: &str, tab: &str) -> Result<(), String> {
        self.edit_automation_item(task_id, tab, |item| *item = None)
    }

    /// Writes only when `edit` changes the tab's item; a task or tab no longer recorded is left
    /// alone.
    fn edit_automation_item(
        &self,
        task_id: &str,
        tab: &str,
        edit: impl FnOnce(&mut Option<AutomationItem>),
    ) -> Result<(), String> {
        let _guard = STORE_LOCK.lock().unwrap();
        let mut map = self.read();
        let Some(entry) = map
            .get_mut(task_id)
            .and_then(|tabs| tabs.iter_mut().find(|entry| entry.id == tab))
        else {
            return Ok(());
        };
        let before = entry.automation_item.clone();
        edit(&mut entry.automation_item);
        if entry.automation_item == before {
            return Ok(());
        }
        self.write(&map)
    }

    /// Puts a closed tab back last, under its id, so its slot finds the conversation it kept, and
    /// whether it was closed: a concurrent reopen may have put it back already.
    pub fn reopen(&self, task_id: &str, main_agent: &str, tab: ChatTab) -> Result<bool, String> {
        self.change(task_id, main_agent, |tabs| {
            let closed = !tabs.iter().any(|entry| entry.id == tab.id);
            if closed {
                tabs.push(tab);
            }
            Ok(closed)
        })
    }

    pub fn set_agent(
        &self,
        task_id: &str,
        main_agent: &str,
        tab: &str,
        agent: &str,
    ) -> Result<(), String> {
        self.change(task_id, main_agent, |tabs| {
            let entry = tabs
                .iter_mut()
                .find(|entry| entry.id == tab)
                .ok_or("No such chat tab in this task")?;
            entry.agent = agent.into();
            Ok(())
        })
    }

    /// Removes the tab and returns it, or nothing when the task has no such tab.
    pub fn close(
        &self,
        task_id: &str,
        main_agent: &str,
        tab: &str,
    ) -> Result<Option<ChatTab>, String> {
        self.change(task_id, main_agent, |tabs| {
            let index = tabs.iter().position(|entry| entry.id == tab);
            Ok(index.map(|index| tabs.remove(index)))
        })
    }

    pub fn forget_task(&self, task_id: &str) -> Result<(), String> {
        let _guard = STORE_LOCK.lock().unwrap();
        let mut map = self.read();
        if map.remove(task_id).is_none() {
            return Ok(());
        }
        self.write(&map)
    }
}

pub(super) fn tab_store<R: Runtime>(app: &AppHandle<R>) -> Result<TabStore, String> {
    app.path()
        .app_data_dir()
        .map(|dir| TabStore::new(&dir))
        .map_err(|e| format!("app data dir: {e}"))
}

/// Drops a deleted task's tabs; failing to only leaves a stale record behind.
pub(super) fn forget_task(store: Result<TabStore, String>, task_id: &str) {
    if let Err(error) = store.and_then(|store| store.forget_task(task_id)) {
        log::warn!("could not forget chat tabs: {error}");
    }
}

/// Removes the tab and stops its session; its conversation stays in the agent's history.
pub(super) async fn close_tab<R: Runtime>(
    app: &AppHandle<R>,
    registry: &ChatRegistry,
    task_id: &str,
    main_agent: &str,
    tab: &str,
) -> Result<(), String> {
    let Some(closed) = tab_store(app)?.close(task_id, main_agent, tab)? else {
        return Ok(());
    };
    announce(app, task_id);
    let Some(session) = registry.remove(task_id, &slot(&closed.agent, Some(&closed.id))) else {
        return Ok(());
    };
    super::blocking(move || {
        session.stop();
        Ok(())
    })
    .await
}

/// The owner writes in the tab: its conversation is theirs from now on, so no automation takes the
/// tab over. Failing to record it is only logged, since the message is already sent.
pub(super) fn owner_writes(store: Result<TabStore, String>, task_id: &str, tab: Option<&str>) {
    let Some(tab) = extra_tab(tab) else {
        return;
    };
    let released = store.and_then(|store| store.release_to_owner(task_id, tab));
    if let Err(error) = released {
        log::warn!("could not hand chat tab {tab} to its owner: {error}");
    }
}

/// Tells the app a task's tabs changed, e.g. `wtm task chat` opened one.
pub(super) fn announce<R: Runtime>(app: &AppHandle<R>, task_id: &str) {
    let changed = TabsChanged {
        task_id: task_id.to_string(),
    };
    let _ = app.emit(TABS_EVENT, changed);
}

#[tauri::command]
pub async fn chat_tabs<R: Runtime>(
    app: AppHandle<R>,
    task_id: String,
    main_agent: Option<String>,
    folders: Vec<String>,
) -> Result<Vec<ChatTabInfo>, String> {
    let cwd = primary_folder(&folders)?;
    let (tabs, conversations) = (tab_store(&app)?, conversation_store(&app)?);
    let subagents = subagent_store(&app)?;
    super::blocking(move || {
        Ok(tabs
            .list(&task_id, main_agent.as_deref())?
            .into_iter()
            .map(|tab| {
                let conversation_id =
                    conversations.get(&task_id, &slot(&tab.agent, Some(&tab.id)), &cwd);
                let launched_by = conversation_id.as_ref().and_then(|conversation| {
                    subagents.parent_of(&task_id, &tab.agent, conversation)
                });
                let launched = conversation_id.as_ref().map(|conversation| {
                    subagents.launched_from(&task_id, &tab.agent, conversation)
                });
                ChatTabInfo {
                    conversation_id,
                    launched_by,
                    subagents: launched.unwrap_or_default(),
                    tab,
                }
            })
            .collect())
    })
    .await
}

/// Whether the tab's chat or remembered conversation has messages, so a task opening on an empty
/// tab can show an automation working apart from its tabs instead.
#[tauri::command]
pub async fn chat_tab_has_messages<R: Runtime>(
    app: AppHandle<R>,
    task_id: String,
    agent: String,
    folders: Vec<String>,
    tab: Option<String>,
) -> Result<bool, String> {
    let cwd = primary_folder(&folders)?;
    let conversations = conversation_store(&app)?;
    let slot = slot(&agent, tab.as_deref());
    super::blocking(move || {
        let registry = app.state::<ChatRegistry>();
        Ok(registry.has_messages(&app, &conversations, &task_id, &agent, &slot, &cwd))
    })
    .await
}

#[tauri::command]
pub async fn chat_tab_open<R: Runtime>(
    app: AppHandle<R>,
    task_id: String,
    main_agent: String,
    agent: String,
) -> Result<ChatTab, String> {
    let tab = tab_store(&app)?.open(&task_id, &main_agent, &agent)?;
    announce(&app, &task_id);
    Ok(tab)
}

/// The tab hands its chat to another agent; the caller stops the previous agent's session.
#[tauri::command]
pub async fn chat_tab_set_agent<R: Runtime>(
    app: AppHandle<R>,
    task_id: String,
    main_agent: String,
    tab: String,
    agent: String,
) -> Result<(), String> {
    tab_store(&app)?.set_agent(&task_id, &main_agent, &tab, &agent)?;
    announce(&app, &task_id);
    Ok(())
}

#[tauri::command]
pub async fn chat_tab_close<R: Runtime>(
    app: AppHandle<R>,
    registry: State<'_, ChatRegistry>,
    task_id: String,
    main_agent: String,
    tab: String,
) -> Result<(), String> {
    close_tab(&app, &registry, &task_id, &main_agent, &tab).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(tag: &str) -> TabStore {
        let dir = std::env::temp_dir().join(format!("wm-chat-tabs-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        TabStore::new(&dir)
    }

    #[test]
    fn only_side_tabs_are_side_chats() {
        assert!(is_side_tab(Some("side-1a2b")));
        assert!(!is_side_tab(Some("a1b2")));
        assert!(!is_side_tab(Some(MAIN_TAB)));
        assert!(!is_side_tab(None));
    }

    #[test]
    fn the_main_tab_keeps_the_agent_slot_and_other_tabs_get_their_own() {
        assert_eq!(slot("claude", None), "claude");
        assert_eq!(slot("claude", Some(MAIN_TAB)), "claude");
        assert_eq!(slot("claude", Some("")), "claude");
        assert_eq!(slot("codex", Some("a1b2")), "codex@a1b2");
    }

    #[test]
    fn a_task_without_tabs_keeps_the_main_tab_it_was_first_shown_with() {
        let store = store("default");
        assert_eq!(store.list("t1", None), Ok(Vec::new()));
        assert!(!store.path.exists());
        assert_eq!(store.list("t1", Some("codex")), Ok(vec![main_tab("codex")]));
        assert_eq!(
            store.list("t1", Some("claude")),
            Ok(vec![main_tab("codex")])
        );
        assert_eq!(store.list("t1", None), Ok(vec![main_tab("codex")]));
    }

    #[test]
    fn a_store_that_cannot_be_written_fails_to_record_tabs() {
        let store = store("unwritable");
        fs::create_dir_all(store.dir.parent().unwrap()).unwrap();
        fs::write(&store.dir, "not a directory").unwrap();
        assert!(store
            .list("t1", Some("codex"))
            .unwrap_err()
            .starts_with("create "));
        forget_task(Ok(store), "t1");
        forget_task(Err("no app data".into()), "t1");
    }

    #[test]
    fn opened_tabs_follow_the_main_tab_and_are_kept_per_task() {
        let store = store("open");
        let tab = store.open("t1", "claude", "codex").unwrap();
        assert_eq!(tab.agent, "codex");
        assert_ne!(tab.id, MAIN_TAB);
        let reloaded = TabStore::new(store.path.parent().unwrap());
        assert_eq!(
            reloaded.list("t1", Some("other")),
            Ok(vec![main_tab("claude"), tab.clone()])
        );
        assert_eq!(
            reloaded.list("t2", Some("codex")),
            Ok(vec![main_tab("codex")])
        );
        assert!(!store.path.with_extension("json.tmp").exists());
    }

    #[test]
    fn a_tab_changes_agent_in_place() {
        let store = store("agent");
        let tab = store.open("t1", "claude", "claude").unwrap();
        store.set_agent("t1", "claude", &tab.id, "codex").unwrap();
        assert_eq!(store.list("t1", None).unwrap()[1].agent, "codex");
        assert_eq!(
            store.set_agent("t1", "claude", "missing", "codex"),
            Err("No such chat tab in this task".into())
        );
    }

    #[test]
    fn closing_every_tab_leaves_the_task_with_none() {
        let store = store("close");
        let tab = store.open("t1", "claude", "codex").unwrap();
        assert_eq!(store.close("t1", "claude", &tab.id).unwrap(), Some(tab));
        assert_eq!(
            store.close("t1", "claude", MAIN_TAB).unwrap(),
            Some(main_tab("claude"))
        );
        assert_eq!(store.close("t1", "claude", MAIN_TAB).unwrap(), None);
        assert_eq!(store.list("t1", Some("claude")), Ok(Vec::new()));
    }

    #[test]
    fn forgetting_a_task_drops_only_its_tabs() {
        let store = store("forget");
        store.open("t1", "claude", "codex").unwrap();
        let kept = store.open("t2", "claude", "codex").unwrap();
        store.forget_task("t1").unwrap();
        store.forget_task("missing").unwrap();
        assert_eq!(store.list("t1", None), Ok(Vec::new()));
        assert_eq!(store.list("t2", None), Ok(vec![main_tab("claude"), kept]));
    }

    fn nightly(item: &str) -> AutomationItem {
        AutomationItem {
            automation: "nightly".into(),
            run_id: "r1".into(),
            item: item.into(),
        }
    }

    #[test]
    fn tabs_recorded_before_automation_items_still_load() {
        let store = store("legacy");
        fs::create_dir_all(&store.dir).unwrap();
        fs::write(&store.path, r#"{"t1":[{"id":"main","agent":"claude"}]}"#).unwrap();
        assert_eq!(store.list("t1", None), Ok(vec![main_tab("claude")]));
    }

    #[test]
    fn a_tab_keeps_the_automation_item_it_was_opened_for_until_the_owner_writes() {
        let store = store("automation-item");
        let tab = store
            .open_for_automation("t1", "claude", &nightly("a"))
            .unwrap();
        let reloaded = TabStore::new(&store.dir);
        assert_eq!(reloaded.list("t1", None).unwrap()[1], tab);
        store
            .hand_to_next_item("t1", &tab.id, &nightly("a"), &nightly("b"))
            .unwrap();
        assert_eq!(
            store.list("t1", None).unwrap()[1].automation_item,
            Some(nightly("b"))
        );

        owner_writes(Ok(TabStore::new(&store.dir)), "t1", Some(&tab.id));
        assert_eq!(store.list("t1", None).unwrap()[1].automation_item, None);
        store
            .hand_to_next_item("t1", &tab.id, &nightly("b"), &nightly("c"))
            .unwrap();
        assert_eq!(store.list("t1", None).unwrap()[1].automation_item, None);
    }

    #[test]
    fn an_unchanged_automation_item_is_not_written() {
        use std::os::unix::fs::PermissionsExt;
        let store = store("unchanged");
        store.release_to_owner("t1", "a1").unwrap();
        assert!(!store.path.exists());
        let tab = store
            .open_for_automation("t1", "claude", &nightly("a"))
            .unwrap();
        let read_only = |mode| fs::set_permissions(&store.dir, fs::Permissions::from_mode(mode));
        read_only(0o555).unwrap();

        let unchanged = store.hand_to_next_item("t1", &tab.id, &nightly("b"), &nightly("c"));
        let missing = store.release_to_owner("t1", "missing");
        let changed = store.release_to_owner("t1", &tab.id);
        owner_writes(Ok(TabStore::new(&store.dir)), "t1", Some(&tab.id));
        owner_writes(Ok(TabStore::new(&store.dir)), "t1", Some(MAIN_TAB));
        owner_writes(Err("no app data".into()), "t1", Some(&tab.id));
        read_only(0o755).unwrap();

        assert_eq!((unchanged, missing), (Ok(()), Ok(())));
        assert!(changed.is_err());
        assert_eq!(store.list("t1", None).unwrap()[1], tab);
    }
}
