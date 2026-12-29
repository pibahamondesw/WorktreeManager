//! `variables`: values the owner changes from the app or the CLI without editing the file. A
//! template names one as `{vars.<name>}`, and a limit takes the value of an integer one.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use super::fields::{
    boolean, choice, each_entry, index, integer, is_step_id, join, string, string_list, Fields,
    Report,
};
use super::IssueKind;
use crate::outputs::placeholders;

pub const PREFIX: &str = "vars.";
const VARIABLES: &str = "variables";
const STEPS: &str = "steps";
const MAX_TEXT_CHARS: usize = 2_000;
/// Fields of a step that are read as written, so a placeholder would reach the agent as text.
const LITERAL_STEP_FIELDS: [&str; 5] = [
    "label",
    "agent.model",
    "agent.effort",
    "agent.skill",
    "select.agent.prompt",
];
const STEP_PROMPT: &str = "agent.prompt";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VariableKind {
    Integer,
    String,
    Boolean,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Variable {
    #[serde(rename = "type")]
    pub kind: VariableKind,
    pub default: Value,
    pub description: Option<String>,
    /// Integers only; at least 1 when a limit takes the variable.
    pub min: Option<u64>,
    /// Integers only.
    pub max: Option<u64>,
    /// Strings only: the values it takes; empty takes any.
    pub options: Vec<String>,
}

impl Variable {
    /// Why the variable does not take `value`.
    pub fn problem(&self, value: &Value) -> Option<String> {
        match self.kind {
            VariableKind::Integer => self.integer_problem(value),
            VariableKind::String => self.text_problem(value),
            VariableKind::Boolean => (!value.is_boolean()).then(|| "must be true or false".into()),
        }
    }

    /// `text`, as the app and the CLI send a value, in the variable's type.
    pub fn read(&self, text: &str) -> Result<Value, String> {
        let value = match self.kind {
            VariableKind::String => Value::from(text),
            _ => serde_json::from_str(text.trim()).unwrap_or(Value::Null),
        };
        self.problem(&value).map_or(Ok(value), Err)
    }

    fn integer_problem(&self, value: &Value) -> Option<String> {
        let Some(number) = value.as_u64() else {
            return Some("must be an integer of at least 0".into());
        };
        if let Some(min) = self.min.filter(|min| number < *min) {
            return Some(format!("must be at least {min}"));
        }
        let max = self.max.filter(|max| number > *max)?;
        Some(format!("must be at most {max}"))
    }

    fn text_problem(&self, value: &Value) -> Option<String> {
        let Some(text) = value.as_str() else {
            return Some("must be a string".into());
        };
        if text.chars().count() > MAX_TEXT_CHARS {
            return Some(format!("must be at most {MAX_TEXT_CHARS} characters"));
        }
        let known = self.options.is_empty() || self.options.iter().any(|option| option == text);
        (!known).then(|| format!("must be one of {}", self.options.join(", ")))
    }
}

/// The names the file declares, valid or not, so a reference to an invalid variable adds no
/// error of its own.
pub(super) fn declared_names(frontmatter: &Value) -> Vec<String> {
    let declared = frontmatter.get(VARIABLES).and_then(Value::as_object);
    declared
        .into_iter()
        .flat_map(|map| map.keys().cloned())
        .collect()
}

pub(super) fn variables(
    report: &mut Report,
    value: &Value,
    field: &str,
) -> Option<BTreeMap<String, Variable>> {
    let entries = each_entry(report, value, field, |report, name, value, field| {
        if !is_step_id(name) {
            report.error(
                IssueKind::Invalid,
                field,
                "variable names must be lowercase letters, digits and underscores, starting with a letter",
            );
            return None;
        }
        Some((name.to_string(), variable(report, value, field)?))
    })?;
    Some(entries.into_iter().collect())
}

fn variable(report: &mut Report, value: &Value, field: &str) -> Option<Variable> {
    let mut fields = Fields::of(report, value, field)?;
    let kind = fields.require(report, "type", |report, value, field| {
        choice(
            report,
            value,
            field,
            &[
                ("integer", VariableKind::Integer),
                ("string", VariableKind::String),
                ("boolean", VariableKind::Boolean),
            ],
        )
    })?;
    let default = fields.require(report, "default", |report, value, field| match kind {
        VariableKind::Integer => integer(report, value, field, 0).map(Value::from),
        VariableKind::String => string(report, value, field).map(Value::from),
        VariableKind::Boolean => boolean(report, value, field).map(Value::from),
    });
    let description = fields.optional(report, "description", string);
    let any_integer =
        |report: &mut Report, value: &Value, field: &str| integer(report, value, field, 0);
    let (min, max) = match kind {
        VariableKind::Integer => (
            fields.optional(report, "min", any_integer),
            fields.optional(report, "max", any_integer),
        ),
        _ => (Some(None), Some(None)),
    };
    let options = match kind {
        VariableKind::String => fields.or(report, "options", Vec::new(), string_list),
        _ => Some(Vec::new()),
    };
    let default_field = fields.path("default");
    fields.finish(report);
    let variable = Variable {
        kind,
        default: default?,
        description: description?,
        min: min?,
        max: max?,
        options: options?,
    };
    if let Some(problem) = variable.problem(&variable.default) {
        report.error(IssueKind::Invalid, &default_field, problem);
        return None;
    }
    Some(variable)
}

/// `frontmatter` with each limit written as `{vars.<name>}` replaced by the variable's default,
/// and the variable each of those limits takes, by field. Such a variable is at least 1.
pub(super) fn resolve_limits(
    report: &mut Report,
    frontmatter: &Value,
    variables: &mut BTreeMap<String, Variable>,
) -> (Value, BTreeMap<String, String>) {
    let mut resolved = frontmatter.clone();
    let mut limits = BTreeMap::new();
    let mut written: Vec<(String, &mut Value)> = Vec::new();
    for (section, fields) in resolved.as_object_mut().into_iter().flatten() {
        for (key, value) in fields.as_object_mut().into_iter().flatten() {
            if section == "pools" || (section == "concurrency" && key == "max_runs") {
                written.push((join(section, key), value));
            }
        }
    }
    for (field, value) in written {
        let Some(name) = value.as_str().and_then(limit_variable).map(String::from) else {
            continue;
        };
        *value = Value::from(1);
        match variables.get_mut(&name) {
            Some(variable) if variable.kind == VariableKind::Integer => {
                variable.min = Some(variable.min.unwrap_or(1).max(1));
                *value = variable.default.clone();
                limits.insert(field, name);
            }
            Some(_) => report.error(
                IssueKind::Invalid,
                &field,
                format!("takes an integer variable, and {name} is not one"),
            ),
            None if report.declares_variable(&name) => {}
            None => report.error(IssueKind::Invalid, &field, undeclared(&name)),
        }
    }
    (resolved, limits)
}

/// The variable of a limit written as one placeholder and nothing else.
fn limit_variable(text: &str) -> Option<&str> {
    text.strip_prefix('{')?
        .strip_suffix('}')?
        .strip_prefix(PREFIX)
}

pub(super) fn undeclared(name: &str) -> String {
    format!("uses {{{PREFIX}{name}}}: variables declares no {name}")
}

/// Rejects the references templates do not check: those of agent prompts, and those in text that
/// is used as written.
pub(super) fn check_variable_references(
    report: &mut Report,
    frontmatter: &Value,
    instructions: &str,
) {
    for (field, text) in strings_in(&frontmatter[STEPS], STEPS) {
        let step_field = field.split_once("].").map_or("", |(_, rest)| rest);
        if step_field == STEP_PROMPT {
            check_prompt(report, &field, text);
        } else if LITERAL_STEP_FIELDS.contains(&step_field) {
            check_literal(report, &field, text);
        }
    }
    let selector_prompt = &frontmatter["selector"]["agent"]["prompt"];
    check_literal(
        report,
        "selector.agent.prompt",
        selector_prompt.as_str().unwrap_or_default(),
    );
    check_literal(report, "instructions", instructions);
}

fn check_prompt(report: &mut Report, field: &str, text: &str) {
    let found: Vec<&str> = placeholders(text)
        .into_iter()
        .filter_map(|(_, name)| name.strip_prefix(PREFIX))
        .collect();
    for name in &found {
        if !report.declares_variable(name) {
            report.error(IssueKind::Invalid, field, undeclared(name));
        }
    }
    let written = text.matches("{vars.").count() - text.matches("{{vars.").count();
    if written > found.len() {
        report.error(
            IssueKind::Invalid,
            field,
            "uses a variable after an unbalanced brace, where placeholders are not replaced; move it before the brace",
        );
    }
}

/// Only while the file declares variables: otherwise `{vars.<name>}` is any other text.
fn check_literal(report: &mut Report, field: &str, text: &str) {
    if report.variables.is_empty() {
        return;
    }
    if let Some(name) = literal_reference(text) {
        report.error(
            IssueKind::Invalid,
            field,
            format!("uses {{{PREFIX}{name}}}, and it is not a template; use it in a step's prompt"),
        );
    }
}

/// The first variable `text` names, unless its braces are doubled.
fn literal_reference(text: &str) -> Option<&str> {
    text.match_indices("{vars.").find_map(|(start, opening)| {
        let (name, _) = text[start + opening.len()..].split_once('}')?;
        (is_step_id(name) && !text[..start].ends_with('{')).then_some(name)
    })
}

fn strings_in<'a>(value: &'a Value, field: &str) -> Vec<(String, &'a str)> {
    match value {
        Value::String(text) => vec![(field.to_string(), text)],
        Value::Array(items) => items
            .iter()
            .enumerate()
            .flat_map(|(position, item)| strings_in(item, &index(field, position)))
            .collect(),
        Value::Object(map) => map
            .iter()
            .filter(|(key, _)| !key.starts_with("x-"))
            .flat_map(|(key, item)| strings_in(item, &join(field, key)))
            .collect(),
        _ => Vec::new(),
    }
}
