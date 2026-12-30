use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Runtime};
use tauri_plugin_store::{Store, StoreExt};
use wtm_base::app_data::AppData;

use super::model::{ChatControls, ChatSetting};

static SAVE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Default, Deserialize, Serialize)]
pub struct ModelSelection {
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl ModelSelection {
    pub fn is_empty(&self) -> bool {
        self.model.is_none() && self.effort.is_none()
    }
}

#[derive(Clone, Copy)]
pub(super) enum StartKind {
    Model,
    Effort,
}

pub(super) struct StartSetting {
    pub kind: StartKind,
    pub value: String,
    /// The session fails when the agent refuses it, instead of going on without it.
    pub required: bool,
}

/// The model and effort still to apply before a session takes its first message, the model first
/// since the efforts an agent offers depend on it.
#[derive(Default)]
pub(super) struct StartSelection {
    model: Option<StartSetting>,
    effort: Option<StartSetting>,
}

impl StartSelection {
    pub fn restore(&mut self, selection: ModelSelection) {
        self.add(selection, false);
    }

    /// Replaces what was restored, except for what `selection` leaves out.
    pub fn require(&mut self, selection: ModelSelection) {
        self.add(selection, true);
    }

    fn add(&mut self, selection: ModelSelection, required: bool) {
        let start = |kind, value| StartSetting {
            kind,
            value,
            required,
        };
        if let Some(model) = selection.model {
            self.model = Some(start(StartKind::Model, model));
        }
        if let Some(effort) = selection.effort {
            self.effort = Some(start(StartKind::Effort, effort));
        }
    }

    pub fn keep_required(&mut self) {
        self.model = self.model.take().filter(|model| model.required);
        self.effort = self.effort.take().filter(|effort| effort.required);
    }

    pub fn take_next(&mut self) -> Option<StartSetting> {
        self.model.take().or_else(|| self.effort.take())
    }

    pub fn is_empty(&self) -> bool {
        self.model.is_none() && self.effort.is_none()
    }
}

impl StartSetting {
    pub fn setting(&self) -> ChatSetting {
        match self.kind {
            StartKind::Model => ChatSetting::Model(self.value.clone()),
            StartKind::Effort => ChatSetting::Effort(self.value.clone()),
        }
    }

    /// Why the session fails when the agent refuses the setting.
    pub fn refusal(&self, reason: &str) -> String {
        let kind = match self.kind {
            StartKind::Model => "model",
            StartKind::Effort => "effort",
        };
        format!(
            "The agent could not start with the {kind} {}: {reason}",
            self.value
        )
    }
}

fn store<R: Runtime>(app: &AppHandle<R>) -> Result<Arc<Store<R>>, String> {
    app.store_builder(AppData::ChatPreferences.name())
        .disable_auto_save()
        .build()
        .map_err(|e| e.to_string())
}

pub(super) fn load<R: Runtime>(
    app: &AppHandle<R>,
    agent: &str,
) -> Result<Option<ModelSelection>, String> {
    let store = store(app)?;
    Ok(store
        .get(agent)
        .and_then(|value| serde_json::from_value::<ModelSelection>(value).ok())
        .filter(|selection| {
            selection
                .model
                .as_ref()
                .is_some_and(|model| !model.trim().is_empty())
        }))
}

pub(super) fn save<R: Runtime>(
    app: &AppHandle<R>,
    agent: &str,
    controls: &ChatControls,
) -> Result<(), String> {
    let _saving = SAVE_LOCK.lock().unwrap();
    let store = store(app)?;
    let selection = ModelSelection {
        model: controls.model.clone(),
        effort: controls.effort.clone(),
    };
    let previous = store.get(agent);
    store.set(
        agent,
        serde_json::to_value(selection).map_err(|e| e.to_string())?,
    );
    if let Err(error) = store.save() {
        if let Some(previous) = previous {
            store.set(agent, previous);
        } else {
            store.delete(agent);
        }
        return Err(error.to_string());
    }
    Ok(())
}
