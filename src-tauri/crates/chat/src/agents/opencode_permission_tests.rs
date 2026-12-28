use super::*;

/// What OpenCode 1.18 decides for a call from the session rules alone: the last matching rule,
/// or `None` when the owner's configuration decides. `*` matches anything and a trailing ` *`
/// also matches the bare command, as in OpenCode's wildcard.
fn decide<'a>(rules: &'a [Value], permission: &str, input: &str) -> Option<&'a str> {
    rules
        .iter()
        .rev()
        .find(|rule| {
            wildcard(rule["permission"].as_str().unwrap(), permission)
                && wildcard(rule["pattern"].as_str().unwrap(), input)
        })
        .map(|rule| rule["action"].as_str().unwrap())
}

fn wildcard(pattern: &str, input: &str) -> bool {
    let bare = pattern.strip_suffix(" *");
    glob(pattern.as_bytes(), input.as_bytes())
        || bare.is_some_and(|bare| glob(bare.as_bytes(), input.as_bytes()))
}

fn glob(pattern: &[u8], input: &[u8]) -> bool {
    match pattern.split_first() {
        None => input.is_empty(),
        Some((b'*', rest)) => (0..=input.len()).any(|skip| glob(rest, &input[skip..])),
        Some((c, rest)) => input.first() == Some(c) && glob(rest, &input[1..]),
    }
}

fn policy(change: impl FnOnce(&mut UnattendedPolicy)) -> UnattendedPolicy {
    let mut policy = UnattendedPolicy::default();
    change(&mut policy);
    policy
}

#[test]
fn a_read_only_session_cannot_edit_or_run_commands_but_its_allowed_ones() {
    let rules = unattended_rules(&policy(|policy| {
        policy.read_only = true;
        policy.grants = Grant::ALL.to_vec();
        policy.allow = vec!["bash(git diff*)".into(), "edit".into()];
    }))
    .unwrap();
    assert_eq!(decide(&rules, "edit", "src/main.rs"), Some("deny"));
    assert_eq!(decide(&rules, "bash", "rm -rf src"), Some("deny"));
    assert_eq!(decide(&rules, "bash", "git commit -m x"), Some("deny"));
    assert_eq!(decide(&rules, "bash", "git diff --stat"), Some("allow"));
    assert_eq!(decide(&rules, "read", "src/main.rs"), None);
}

#[test]
fn granted_verbs_run_and_the_rest_are_denied() {
    let rules = unattended_rules(&policy(|policy| policy.grants = vec![Grant::Push])).unwrap();
    assert_eq!(
        decide(&rules, "bash", "git push origin topic"),
        Some("allow")
    );
    assert_eq!(decide(&rules, "bash", "git commit -m x"), Some("deny"));
    assert_eq!(decide(&rules, "bash", "gh pr ready 7"), Some("deny"));
    assert_eq!(decide(&rules, "bash", "cargo test"), None);
    assert_eq!(decide(&rules, "edit", "src/main.rs"), None);
}

#[test]
fn merging_skipping_hooks_and_force_pushing_stay_denied_whatever_is_allowed() {
    let rules = unattended_rules(&policy(|policy| {
        policy.grants = Grant::ALL.to_vec();
        policy.allow = vec!["bash(git *)".into(), "bash(gh *)".into()];
    }))
    .unwrap();
    for command in [
        "gh pr merge 7",
        "git commit --no-verify -m x",
        "git push --force origin topic",
        "git push origin topic --force-with-lease",
        "git push -f",
        "git push origin +topic",
    ] {
        assert_eq!(decide(&rules, "bash", command), Some("deny"), "{command}");
    }
}

#[test]
fn a_steps_deny_rules_win_over_its_allow_rules() {
    let rules = unattended_rules(&policy(|policy| {
        policy.allow = vec!["webfetch".into()];
        policy.deny = vec!["webfetch(https://internal.example/*)".into()];
    }))
    .unwrap();
    assert_eq!(
        decide(&rules, "webfetch", "https://docs.example/page"),
        Some("allow")
    );
    assert_eq!(
        decide(&rules, "webfetch", "https://internal.example/page"),
        Some("deny")
    );
}

#[test]
fn rules_outside_the_opencode_form_are_refused() {
    for rule in ["Bash(git status *)", "bash()", "", "(git status)"] {
        let error =
            unattended_rules(&policy(|policy| policy.deny = vec![rule.into()])).unwrap_err();
        assert!(error.ends_with(&format!(": {rule}")), "{error}");
    }
}

#[test]
fn a_reopened_conversation_asks_again_for_what_a_step_decided_and_nothing_else() {
    let mut stored = unattended_rules(&policy(|policy| {
        policy.read_only = true;
        policy.allow = vec!["bash(git diff*)".into()];
    }))
    .unwrap();
    stored.extend(reopened_rules(&Value::Array(stored.clone())));
    assert_eq!(decide(&stored, "edit", "src/main.rs"), Some("ask"));
    assert_eq!(
        decide(&stored, "bash", "git push origin topic"),
        Some("ask")
    );
    assert_eq!(decide(&stored, "bash", "git diff"), Some("ask"));
    assert_eq!(decide(&stored, "read", "src/main.rs"), None);
}

#[test]
fn a_conversation_reopened_twice_adds_nothing_the_second_time() {
    let mut stored = unattended_rules(&UnattendedPolicy::default()).unwrap();
    stored.extend(reopened_rules(&Value::Array(stored.clone())));
    assert_eq!(reopened_rules(&Value::Array(stored)), Vec::<Value>::new());
}

#[test]
fn a_later_step_decides_again_after_a_reopening() {
    let mut stored = unattended_rules(&UnattendedPolicy::default()).unwrap();
    stored.extend(reopened_rules(&Value::Array(stored.clone())));
    stored.extend(unattended_rules(&UnattendedPolicy::default()).unwrap());
    assert_eq!(
        decide(&stored, "bash", "git push origin topic"),
        Some("deny")
    );
    assert_eq!(
        reopened_rules(&Value::Array(stored)).len(),
        unattended_rules(&UnattendedPolicy::default())
            .unwrap()
            .len()
    );
}

#[test]
fn a_conversation_without_rules_or_with_malformed_ones_adds_nothing() {
    assert_eq!(reopened_rules(&Value::Null), Vec::<Value>::new());
    assert_eq!(
        reopened_rules(&json!([{ "permission": "bash" }, "deny"])),
        Vec::<Value>::new()
    );
}
