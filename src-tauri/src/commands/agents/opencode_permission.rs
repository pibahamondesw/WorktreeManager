//! Unattended policies as OpenCode session rules. OpenCode checks a tool call against the agent's
//! rules and then the session's, and the last rule that matches decides, so session rules win over
//! any configuration and subagents inherit their denials. A session keeps its rules for good and
//! each change appends to them, so a conversation the owner reopens gets an `ask` rule after every
//! rule a step left: those calls ask again and the rest follow the owner's configuration.

use serde_json::{json, Value};

use super::super::permission::{Grant, UnattendedPolicy, ALWAYS_DENIED_COMMANDS};

const ALLOW: &str = "allow";
const DENY: &str = "deny";
const ASK: &str = "ask";

/// Read-only sessions deny every command except the step's allowed ones, and every edit.
pub(super) fn unattended_rules(policy: &UnattendedPolicy) -> Result<Vec<Value>, String> {
    let granted = |grant: &Grant| !policy.read_only && policy.grants.contains(grant);
    let (allowed, refused): (Vec<Grant>, Vec<Grant>) = Grant::ALL.into_iter().partition(granted);
    let mut rules = Vec::new();
    if policy.read_only {
        rules.push(rule("bash", "*", DENY));
    }
    for allow in &policy.allow {
        rules.push(parse(allow, ALLOW)?);
    }
    rules.extend(bash_rules(allowed, ALLOW));
    for deny in &policy.deny {
        rules.push(parse(deny, DENY)?);
    }
    rules.extend(bash_rules(refused, DENY));
    rules.extend(
        ALWAYS_DENIED_COMMANDS
            .iter()
            .map(|command| rule("bash", command, DENY)),
    );
    if policy.read_only {
        rules.push(rule("edit", "*", DENY));
    }
    Ok(rules)
}

/// An `ask` rule for each permission and pattern whose last stored rule decides on its own.
pub(super) fn reopened_rules(stored: &Value) -> Vec<Value> {
    let mut last: Vec<(&str, &str, &str)> = Vec::new();
    for stored in stored.as_array().into_iter().flatten() {
        let (Some(permission), Some(pattern), Some(action)) = (
            stored["permission"].as_str(),
            stored["pattern"].as_str(),
            stored["action"].as_str(),
        ) else {
            continue;
        };
        match last
            .iter_mut()
            .find(|(seen, matched, _)| (*seen, *matched) == (permission, pattern))
        {
            Some(entry) => entry.2 = action,
            None => last.push((permission, pattern, action)),
        }
    }
    last.into_iter()
        .filter(|(_, _, action)| *action != ASK)
        .map(|(permission, pattern, _)| rule(permission, pattern, ASK))
        .collect()
}

fn bash_rules(grants: Vec<Grant>, action: &'static str) -> impl Iterator<Item = Value> {
    grants
        .into_iter()
        .flat_map(Grant::commands)
        .map(move |command| rule("bash", command, action))
}

/// A definition's rule: `permission` or `permission(pattern)`, as `bash(git status*)`.
fn parse(text: &str, action: &str) -> Result<Value, String> {
    let (permission, pattern) = match text.split_once('(') {
        Some((permission, rest)) => (permission, rest.strip_suffix(')').unwrap_or_default()),
        None => (text, "*"),
    };
    let valid_name = !permission.is_empty()
        && permission
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_-*".contains(c));
    if !valid_name || pattern.is_empty() {
        return Err(format!(
            "OpenCode tool rules are `permission` or `permission(pattern)` in lowercase, such as `bash(git status*)`: {text}"
        ));
    }
    Ok(rule(permission, pattern, action))
}

fn rule(permission: &str, pattern: &str, action: &str) -> Value {
    json!({ "permission": permission, "pattern": pattern, "action": action })
}

#[cfg(test)]
#[path = "opencode_permission_tests.rs"]
mod tests;
