//! The values of a definition's variables: the default, or the one the owner set from the app or
//! the CLI, kept in the automation's state with who set it and when. Limits read them as they are
//! now; a run keeps those it was claimed with.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Runtime};

use super::actions::{blocking, operator, valid_definition};
use super::definition::variables::{Variable, PREFIX};
use super::definition::{self, AutomationDefinition, SelectStep, StepKind};
use super::outputs::output_text;
use super::store::{Actor, AutomationState, Override, RunStore};

/// Values by variable name.
pub type Values = BTreeMap<String, Value>;

/// A variable as the app and the CLI show it.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VariableView {
    pub name: String,
    #[serde(flatten)]
    pub variable: Variable,
    /// The value new runs work with.
    pub value: Value,
    /// What the owner set; it is not `value` when the definition no longer takes it.
    pub changed: Option<Override<Value>>,
    /// The limits that take the variable, such as `concurrency.max_runs`.
    pub limits: Vec<String>,
}

impl AutomationDefinition {
    /// The variable's value in `changed`, or its default when it has none the definition takes,
    /// as after an edit of the file.
    fn variable_value<'a>(&'a self, name: &str, changed: &'a Values) -> Option<&'a Value> {
        let variable = self.variables.get(name)?;
        let set = changed.get(name);
        set.filter(|value| variable.problem(value).is_none())
            .or(Some(&variable.default))
    }

    /// The `{vars.<name>}` template variables.
    pub fn template_variables(&self, changed: &Values) -> Vec<(String, String)> {
        self.variables
            .keys()
            .filter_map(|name| {
                let value = self.variable_value(name, changed)?;
                Some((format!("{PREFIX}{name}"), output_text(value)))
            })
            .collect()
    }

    pub fn max_runs(&self, changed: &Values) -> u64 {
        self.limit("concurrency.max_runs", self.concurrency.max_runs, changed)
    }

    pub fn active_pool(&self, changed: &Values) -> u64 {
        self.limit("pools.active", self.pools.active, changed)
    }

    /// The step that takes the routine's item from a queue.
    pub fn select_step(&self) -> Option<&SelectStep> {
        self.steps.iter().find_map(|step| match &step.kind {
            StepKind::Select(select) => Some(select),
            _ => None,
        })
    }

    /// A routine that fills its free slots with the items a `select` step takes.
    pub fn refills_from_queue(&self) -> bool {
        self.trigger.capacity && self.select_step().is_some()
    }

    pub fn open_prs_pool(&self, changed: &Values) -> u64 {
        self.limit("pools.open_prs", self.pools.open_prs, changed)
    }

    /// The most leases of each global pool the automation holds at once.
    pub fn lease_limits(&self, changed: &Values) -> BTreeMap<String, u64> {
        let leases = self.pools.leases.iter();
        leases
            .map(|(pool, limit)| {
                let limit = self.limit(&format!("pools.{pool}"), *limit, changed);
                (pool.clone(), limit)
            })
            .collect()
    }

    fn limit(&self, field: &str, written: u64, changed: &Values) -> u64 {
        self.limit_variables
            .get(field)
            .and_then(|name| self.variable_value(name, changed)?.as_u64())
            .unwrap_or(written)
    }
}

pub fn views(definition: &AutomationDefinition, state: &AutomationState) -> Vec<VariableView> {
    let changed = state.changed_variables();
    let limits = |name: &str| {
        let taken = definition.limit_variables.iter();
        taken
            .filter(|(_, variable)| *variable == name)
            .map(|(field, _)| field.clone())
            .collect()
    };
    definition
        .variables
        .iter()
        .map(|(name, variable)| VariableView {
            name: name.clone(),
            variable: variable.clone(),
            value: definition
                .variable_value(name, &changed)
                .unwrap_or(&variable.default)
                .clone(),
            changed: state.variables.get(name).cloned(),
            limits: limits(name),
        })
        .collect()
}

/// Sets the variable to `text`, read in its type, or back to its default with `None`. Runs already
/// claimed keep the value they have.
pub fn set(
    store: &RunStore,
    definition: &AutomationDefinition,
    by: Actor,
    name: &str,
    text: Option<&str>,
) -> Result<AutomationState, String> {
    let automation = &definition.name;
    let variable = definition
        .variables
        .get(name)
        .ok_or_else(|| format!("{automation} has no variable {name}"))?;
    let value = text
        .map(|text| variable.read(text))
        .transpose()
        .map_err(|problem| format!("{name} {problem}"))?;
    let writer = store.writer(automation)?;
    let mut state = store.state(automation)?;
    match value {
        Some(value) => state
            .variables
            .insert(name.to_string(), Override::now(value, by)),
        None => state.variables.remove(name),
    };
    writer.save_state(&state)?;
    Ok(state)
}

#[tauri::command]
pub async fn automation_variables<R: Runtime>(
    app: AppHandle<R>,
    name: String,
) -> Result<Vec<VariableView>, String> {
    blocking(move || {
        let definition = definition::load_current_named(&app, &name)?
            .definition
            .ok_or_else(|| format!("{name} has definition errors; fix them first"))?;
        Ok(views(&definition, &RunStore::of(&app)?.state(&name)?))
    })
    .await
}

#[tauri::command]
pub async fn automation_set_variable<R: Runtime>(
    app: AppHandle<R>,
    name: String,
    by: Actor,
    variable: String,
    value: Option<String>,
) -> Result<Vec<VariableView>, String> {
    let by = operator(by)?;
    blocking(move || {
        let definition = valid_definition(&app, &name)?;
        let store = RunStore::of(&app)?;
        let state = set(&store, &definition, by, &variable, value.as_deref())?;
        Ok(views(&definition, &state))
    })
    .await
}
