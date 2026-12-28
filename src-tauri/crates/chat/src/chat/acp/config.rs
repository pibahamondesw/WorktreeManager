//! The session configuration an ACP agent publishes (`configOptions`, or the older `modes`) as
//! the composer's models, efforts and modes, and the requests that change them.

use serde_json::{json, Value};

use super::super::model::{ChatControls, ChatSetting, ModeOption, ModelOption};

const MODEL: &str = "model";
const EFFORT: &str = "thought_level";
const MODE: &str = "mode";

#[derive(Default)]
pub(super) struct AgentConfig {
    options: Vec<Value>,
    legacy_modes: Option<Value>,
}

/// What changing a setting asks of the agent.
pub(super) struct ConfigChange {
    pub method: &'static str,
    pub params: Value,
    /// The mode `session/set_mode` selects, which its empty response doesn't repeat.
    pub mode: Option<String>,
}

impl AgentConfig {
    /// Adopts what a session response or update publishes, keeping what it leaves out.
    pub fn adopt(&mut self, result: &Value) {
        if let Some(options) = result["configOptions"].as_array() {
            self.options = options.clone();
        }
        if result["modes"].is_object() {
            self.legacy_modes = Some(result["modes"].clone());
        }
    }

    pub fn adopt_mode(&mut self, mode: &str) {
        if let Some(modes) = &mut self.legacy_modes {
            modes["currentModeId"] = json!(mode);
        }
    }

    pub fn apply(&self, controls: &mut ChatControls, images: bool) {
        let model = self.option(MODEL);
        let effort = self.option(EFFORT);
        controls.model = model.and_then(current);
        controls.effort = effort.and_then(current);
        let efforts: Vec<String> = effort
            .map(choices)
            .unwrap_or_default()
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        controls.models = model
            .map(choices)
            .unwrap_or_default()
            .into_iter()
            .map(|(id, label, description)| ModelOption {
                efforts: if Some(&id) == controls.model.as_ref() {
                    efforts.clone()
                } else {
                    Vec::new()
                },
                id,
                label,
                description,
                images,
            })
            .collect();
        let (modes, mode) = match self.option(MODE) {
            Some(option) => (choices(option), current(option)),
            None => self.legacy_mode_choices(),
        };
        controls.modes = modes
            .into_iter()
            .map(|(id, label, description)| {
                ModeOption::new(&id, &label, &description.unwrap_or_default())
            })
            .collect();
        controls.mode = mode;
    }

    pub fn change(&self, session_id: &str, setting: &ChatSetting) -> Result<ConfigChange, String> {
        let (category, value) = match setting {
            ChatSetting::Model(value) => (MODEL, value),
            ChatSetting::Effort(value) => (EFFORT, value),
            ChatSetting::Mode(value) => (MODE, value),
            _ => return Err("This agent has no such setting".into()),
        };
        if let Some(option) = self.option(category) {
            ensure_offered(choices(option), value)?;
            return Ok(ConfigChange {
                method: "session/set_config_option",
                params: json!({ "sessionId": session_id, "configId": option["id"], "value": value }),
                mode: None,
            });
        }
        if category == MODE && self.legacy_modes.is_some() {
            ensure_offered(self.legacy_mode_choices().0, value)?;
            return Ok(ConfigChange {
                method: "session/set_mode",
                params: json!({ "sessionId": session_id, "modeId": value }),
                mode: Some(value.clone()),
            });
        }
        Err("This agent offers no such setting".into())
    }

    pub fn offers(&self, setting: &ChatSetting) -> bool {
        self.change("", setting).is_ok()
    }

    fn option(&self, category: &str) -> Option<&Value> {
        self.options
            .iter()
            .find(|option| option["category"] == category && option["type"] == "select")
    }

    fn legacy_mode_choices(&self) -> (Vec<Choice>, Option<String>) {
        let Some(modes) = &self.legacy_modes else {
            return (Vec::new(), None);
        };
        let choices = modes["availableModes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|mode| choice(mode, "id"))
            .collect();
        (choices, modes["currentModeId"].as_str().map(String::from))
    }
}

type Choice = (String, String, Option<String>);

fn ensure_offered(choices: Vec<Choice>, value: &str) -> Result<(), String> {
    if choices.iter().any(|(id, _, _)| id == value) {
        Ok(())
    } else {
        Err(format!("The agent does not offer {value}"))
    }
}

fn current(option: &Value) -> Option<String> {
    option["currentValue"].as_str().map(String::from)
}

/// The values of a select option, flattening grouped ones.
fn choices(option: &Value) -> Vec<Choice> {
    option["options"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| match entry["options"].as_array() {
            Some(group) => group
                .iter()
                .filter_map(|value| choice(value, "value"))
                .collect(),
            None => choice(entry, "value").into_iter().collect::<Vec<_>>(),
        })
        .collect()
}

fn choice(value: &Value, key: &str) -> Option<Choice> {
    let id = value[key].as_str()?.to_string();
    let label = value["name"].as_str().unwrap_or(&id).to_string();
    let description = value["description"].as_str().map(String::from);
    Some((id, label, description))
}
