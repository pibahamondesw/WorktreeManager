use super::*;

fn select_step(step: &str) -> String {
    routine(&format!("steps:\n  - id: take\n    {step}\n"))
}

#[test]
fn a_select_step_takes_the_item_of_the_steps_after_it() {
    let definition = valid(&routine(
        "steps:
  - id: take
    select: { github: { search: \"is:pr\" }, exclusive_on: [files] }
  - id: work
    command: [/bin/echo, \"{item.id}\", \"{steps.take.result.version}\"]
",
    ));

    let take = &definition.steps[0];
    assert!(take.defines_item);
    assert_eq!(
        (take.task, take.on_noop, take.timeout_secs),
        (StepTask::None, OnNoop::Complete, Some(300))
    );
    assert_eq!(
        kind(take),
        json!({ "select": {
            "source": { "kind": "github", "search": "is:pr", "version": "head", "limit": 50 },
            "exclusiveOn": ["files"],
        } })
    );
    assert_eq!(definition.steps[1].task, StepTask::Item);
    assert!(!definition.refills_from_queue());
}

#[test]
fn a_select_step_may_go_on_without_an_item_and_take_as_long_as_its_agent_needs() {
    let definition = valid(&select_step(
        "select: { agent: { prompt: Pick. } }\n    on_noop: continue",
    ));

    let take = &definition.steps[0];
    assert_eq!(
        (take.on_noop, take.timeout_secs),
        (OnNoop::Continue, Some(900))
    );
    let timed = valid(&select_step(
        "select: { agent: { prompt: Pick. } }\n    timeout: 20m",
    ));
    assert_eq!(timed.steps[0].timeout_secs, Some(1200));
}

#[test]
fn a_select_step_rejects_what_it_cannot_do() {
    let cases = [
        (
            "select: { github: { search: \"is:pr\" }, linear: { filter: {} } }",
            "steps[0].select.run",
            "set exactly one of run, github, linear, file or agent",
        ),
        (
            "select: { linear: { filter: {} } }\n    timeout: 5m",
            "steps[0].timeout",
            "applies only to run and agent",
        ),
        (
            "select: { linear: { filter: {} } }\n    task: item",
            "steps[0].task",
            "must be none: a select step runs before its item has a task",
        ),
    ];
    for (step, field, problem) in cases {
        assert_eq!(message(&select_step(step), field), problem);
    }
}

#[test]
fn only_one_step_of_a_routine_selects() {
    let twice = "  - id: take\n    select: { linear: { filter: {} } }\n  - id: again\n    select: { linear: { filter: {} } }\n";
    assert_eq!(
        message(&routine(&format!("steps:\n{twice}")), "steps[1].select"),
        "only one step may define the item, and step take does"
    );
    let campaign = select_step("select: { linear: { filter: {} } }");
    let campaign = format!("{campaign}selector: {{ linear: {{ filter: {{}} }} }}\n");
    assert_eq!(
        message(&campaign, "steps[0].select"),
        "only routines define their item; a campaign's selector gives each item"
    );
}

#[test]
fn the_prompt_of_a_select_step_is_not_a_template() {
    let prompt = "select: { agent: { prompt: \"Pick {vars.team}\" } }";
    let definition = format!(
        "{}variables: {{ team: {{ type: string, default: a }} }}\n",
        select_step(prompt)
    );
    assert_eq!(
        message(&definition, "steps[0].select.agent.prompt"),
        "uses {vars.team}, and it is not a template; use it in a step's prompt"
    );
}
