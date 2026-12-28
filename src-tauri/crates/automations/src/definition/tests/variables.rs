use super::*;
use crate::definition::variables::VariableKind;

const DECLARED: &str = r#"variables:
  parallel: { type: integer, default: 2, max: 8, description: Runs at once }
  label: { type: string, default: bug, options: [bug, chore] }
  draft: { type: boolean, default: true }
"#;

fn declaring(extra: &str) -> String {
    routine(&format!("{DECLARED}{extra}"))
}

#[test]
fn variables_have_a_type_a_default_and_what_they_take() {
    let definition = valid(&declaring(""));

    let parallel = &definition.variables["parallel"];
    assert_eq!(parallel.kind, VariableKind::Integer);
    assert_eq!(parallel.default, json!(2));
    assert_eq!((parallel.min, parallel.max), (None, Some(8)));
    assert_eq!(parallel.description.as_deref(), Some("Runs at once"));
    assert_eq!(definition.variables["label"].options, ["bug", "chore"]);
    assert_eq!(definition.variables["draft"].default, json!(true));
    assert!(valid(&routine("")).variables.is_empty());
}

#[test]
fn invalid_declarations_are_reported_on_their_field() {
    let cases = [
        ("Bad: { type: string, default: a }", "variables.Bad"),
        ("a: { type: float, default: 1 }", "variables.a.type"),
        ("a: { type: integer }", "variables.a.default"),
        ("a: { type: integer, default: '1' }", "variables.a.default"),
        ("a: { type: string, default: 1 }", "variables.a.default"),
        ("a: { type: boolean, default: 1 }", "variables.a.default"),
        (
            "a: { type: integer, default: 1, min: 2 }",
            "variables.a.default",
        ),
        (
            "a: { type: string, default: x, options: [y] }",
            "variables.a.default",
        ),
        ("a: { type: string, default: x, max: 2 }", "variables.a.max"),
        (
            "a: { type: integer, default: 1, options: [y] }",
            "variables.a.options",
        ),
    ];
    for (declaration, field) in cases {
        let entry = load(&routine(&format!("variables:\n  {declaration}\n")));
        assert_eq!(entry.errors.len(), 1, "{:#?}", entry.errors);
        assert_eq!(entry.errors[0].field, field);
    }
}

#[test]
fn limits_take_integer_variables_and_hold_their_default() {
    let definition = valid(&declaring(
        "concurrency: { max_runs: \"{vars.parallel}\" }\npools: { active: \"{vars.parallel}\", open_prs: 4, heavy: \"{vars.parallel}\" }\n",
    ));

    assert_eq!(definition.concurrency.max_runs, 2);
    assert_eq!(definition.pools.active, 2);
    assert_eq!(definition.pools.leases["heavy"], 2);
    assert_eq!(definition.variables["parallel"].min, Some(1));
    let limits: Vec<_> = definition.limit_variables.keys().collect();
    assert_eq!(
        limits,
        ["concurrency.max_runs", "pools.active", "pools.heavy"]
    );
}

#[test]
fn a_limit_rejects_what_is_not_a_positive_integer_variable() {
    let max_runs = |value: &str| format!("concurrency: {{ max_runs: \"{value}\" }}\n");
    let problem = |frontmatter: &str| message(frontmatter, "concurrency.max_runs");
    assert_eq!(
        problem(&declaring(&max_runs("{vars.label}"))),
        "takes an integer variable, and label is not one"
    );
    assert_eq!(
        problem(&declaring(&max_runs("{vars.absent}"))),
        "uses {vars.absent}: variables declares no absent"
    );
    assert_eq!(
        problem(&declaring(&max_runs("{vars.parallel}0"))),
        "must be an integer of at least 1"
    );
    let zero = "variables:\n  parallel: { type: integer, default: 0 }\n";
    assert_eq!(
        problem(&routine(&format!("{zero}{}", max_runs("{vars.parallel}")))),
        "must be an integer of at least 1"
    );
}

#[test]
fn an_invalid_variable_is_reported_once_however_it_is_used() {
    let entry = load(&routine(
        "variables:\n  parallel: { type: float, default: 1 }\nconcurrency: { max_runs: \"{vars.parallel}\" }\nsteps:\n  - id: work\n    agent: { prompt: \"{vars.parallel}\" }\n",
    ));
    assert_eq!(
        issues(&entry),
        [("variables.parallel.type", IssueKind::Invalid)]
    );
}

#[test]
fn step_templates_and_prompts_use_declared_variables() {
    let steps = |name: &str| {
        declaring(&format!(
            "steps:\n  - id: check\n    command: [/bin/echo, \"{{vars.{name}}}\"]\n  - id: work\n    agent: {{ prompt: \"Fix {{vars.{name}}}; {{{{vars.other}}}} is literal\" }}\n"
        ))
    };
    assert_eq!(valid(&steps("label")).steps.len(), 2);
    let undeclared = "uses {vars.absent}: variables declares no absent";
    let entry = load(&steps("absent"));
    let command = "uses {vars.absent}: variables declares no absent";
    let messages: Vec<_> = entry.errors.iter().map(|error| &error.message).collect();
    assert_eq!(messages, [command, undeclared]);
}

#[test]
fn text_that_is_not_a_template_rejects_variables() {
    for (step, field) in [
        ("agent: { model: \"{vars.label}\" }", "steps[0].agent.model"),
        (
            "agent: { prompt: 'Answer {\"a\": {}} for {vars.label}' }",
            "steps[0].agent.prompt",
        ),
    ] {
        let frontmatter = declaring(&format!("steps:\n  - id: work\n    {step}\n"));
        assert_issue(&frontmatter, field, IssueKind::Invalid);
    }
    let body = load_with(&declaring(""), "Fix the {vars.label} issues.", |_| {});
    assert_eq!(issues(&body), [("instructions", IssueKind::Invalid)]);
}

#[test]
fn text_that_is_not_a_template_rejects_undeclared_names_but_not_doubled_braces() {
    let body = |text: &str, frontmatter: &str| load_with(frontmatter, text, |_| {}).errors;
    assert_eq!(
        body("Fix the {vars.lable} issues.", &declaring(""))[0].field,
        "instructions"
    );
    assert!(body("Write {{vars.label}} or {vars.a b}.", &declaring("")).is_empty());
    assert!(body("Fix the {vars.label} issues.", &routine("")).is_empty());
}

#[test]
fn values_named_like_a_literal_field_are_still_templates() {
    let steps = "steps:\n  - id: a\n    command: [make]\n    env: { label: \"{vars.label}\", prompt: \"{vars.label}\" }\n";
    assert_eq!(valid(&declaring(steps)).steps.len(), 1);
}

#[test]
fn a_value_of_the_type_the_variable_had_before_an_edit_is_a_problem() {
    let definition = valid(&declaring(""));
    let problem = |name: &str, value| definition.variables[name].problem(&value).unwrap();
    assert_eq!(problem("label", json!(1)), "must be a string");
    assert_eq!(
        problem("parallel", json!("1")),
        "must be an integer of at least 0"
    );
    assert_eq!(problem("draft", json!("true")), "must be true or false");
}
