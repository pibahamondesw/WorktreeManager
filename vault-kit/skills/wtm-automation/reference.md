# Automation reference

A condensed v1 summary for authors. The contract, with every rule and default, is [docs/automations.md](https://github.com/pibahamondesw/WorktreeManager/blob/main/docs/automations.md); when they disagree, the spec wins.

## Files

```
~/.worktreemanager/automations/   # the automations directory (an app preference)
  <name>/
    AUTOMATION.md                 # YAML frontmatter + Markdown instructions
    scripts/                      # queue scripts, verifiers, helpers
    schemas/                      # JSON schemas for structured agent results
```

- The folder name equals `name`. Paths in the definition are relative to the folder and may not leave it.
- The body is trusted instructions included in every agent step (≤ 15,000 characters). It may be empty only if every agent step has a `prompt` or `skill`.
- Keys are `snake_case`; unknown keys are errors except `x-…`. Durations: `90s`, `45m`, `2h`, `7d`.
- Templates (`{var}`, only in fields marked templated): `{automation}`, `{run.id}`, `{run.short_id}`, `{run.scheduled_for}`, `{item.id}`, `{item.version}`, `{item.title}`, `{item.data.<key>}`, `{tracker.issue}`, `{task.id}`, `{task.branch}`, `{pr.number}`, `{pr.url}`, `{vars.<name>}`, and in steps `{steps.<id>.result…}`.
- Machine state (enabled, runs, cursors, decisions) lives in app data, never in the file. A new automation starts paused.
- Archive a finished automation with `wtm automation archive <name>` (`--force` when other automations mention it) and restore it with `unarchive`. Its folder stays in place and its runs stay readable; it is refused while runs are active or items are in progress, waiting or taken over, and no trigger, run or `call` reaches it while archived.

## Top-level fields

| Field           | Default                                                  | Notes                                                                          |
| --------------- | -------------------------------------------------------- | ------------------------------------------------------------------------------ |
| `schema`        | required                                                 | `1`.                                                                           |
| `name`          | required                                                 | `^[a-z0-9][a-z0-9-]{0,62}$`, equals the folder name.                           |
| `description`   | none                                                     | ≤ 500 characters.                                                              |
| `trigger`       | `{manual: true}`                                         | See below.                                                                     |
| `concurrency`   | `{max_runs: 1}`                                          | `max_runs` counts active runs per `key`; extra firings skip `already_running`, except events, which queue. Default key: the task with `task: existing`, else what an event is about (task, PR, thread), else the automation. `key` takes only `{automation}`, `{vars.*}` and, with `task: existing`, `{task.id}`. |
| `target`        | required                                                 | `workspace`, `repos`, `base`, `task`, `existing_task`, `branch`.               |
| `agent`         | required with agent steps                                | Default agent for agent steps.                                                 |
| `steps`         | one agent step `main`                                    | The pipeline every run goes through.                                           |
| `selector`      | none                                                     | Being retired, see [Campaigns](#campaigns-being-retired). Use a `select` step. |
| `tracker`       | none                                                     | `linear: {team, project, assignee, labels, milestone, title, marker, states}`. |
| `pools`         | `{active: 1, open_prs: 3}`                               | Built-in caps plus global lease pools from `~/.worktreemanager/pools.toml`.    |
| `budgets`       | see below                                                | Per-item limits.                                                               |
| `authorization` | `{allow: [], deny: []}`                                  | Verbs; `caps` per verb (default 20 over the item's whole life).                |
| `report`        | `{inbox: on_findings, archive_noop: true, notify: true}` | When runs reach the Inbox.                                                     |
| `completion`    | none                                                     | `selector_empty`, `stop_after`, `max_runs`: pauses once one is reached. Resuming starts the count over; a `stop_after` instant that passed must change first. |
| `variables`     | none                                                     | Values the owner changes without editing the file. See below.                  |
| `inputs`        | none                                                     | Present ⇒ callable: `{<name>: {required, description}}`.                       |
| `output`        | the step that completed it                               | The step whose output a call gets.                                             |

## Variables

`variables: {<name>: {type: integer | string | boolean, default, description, min, max, options}}` declares what the owner may change without editing the file (`min`/`max` for integers, `options` for strings). Use it for a queue's parallelism or a text they tune often.

- `{vars.<name>}` works in templated fields and in step prompts, but not in the body, `select.agent.prompt` or a step's `model`, `effort`, `skill` and `label`.
- `concurrency.max_runs`, `pools.active`, `pools.open_prs` and integer lease pools take exactly `"{vars.<name>}"` with an integer variable.
- The owner changes it in the Variables tab or with `wtm automation set <name> <variable> <value>` (`--default` goes back); `wtm automation variables <name>` lists them. New runs take the change, while runs in progress keep their values. Raising a limit starts nothing by itself: the slots fill as triggers fire or with Run now.

## One unit or a queue

- **One unit**: each run has one implicit item. `target.task`: `per-run` (new task, branch `wtm/{automation}/{run.short_id}`) or `existing` (with `existing_task`, or the event's task; a Test run gets it from the app's task picker or `wtm automation run <name> --test --task <id>`).
- **Queue**: a `select` step takes one item per run, never one that is done or that another run holds, so runs may choose at once. Pair it with `trigger.capacity: true`, a high `concurrency.max_runs` (`pools.active` bounds the items at work and waiting ones release their slot), a `budgets.run_deadline` above the longest wait and, for a task per item, `target.task: none` and a `wtm.task_create` after it. It sets exactly one of:
  - `github`: `search` as on github.com, `version: head | updated`, `limit` ≤ 100. The id is `<repo>-pr-<n>` or `<repo>-issue-<n>`, and `data` has `kind`, `repo`, `number`, `url`, `labels`, and `branch`/`head_sha` for pull requests.
  - `linear`: `filter` (a Linear `IssueFilter` map), `limit` ≤ 250. The id is the issue identifier, the version its `updatedAt`, and `data` has `identifier`, `url`, `branch`, `state`, `labels`.
  - `file`: `path` to a `.json`/`.yaml` file in `repo`'s main checkout, `list` key, `id`/`version`/`title` keys. `data` is the entry, and without `version` editing an entry makes it new work.
  - `run`: an argv run in the automation folder. It reads `{free, active, busy_files, cursor, run}` on stdin (`free` is always 1), each `active` item with its `status` (`queued`/`active` hold a slot, `waiting` on a step that released it, `paused`/`blocked`/`deferred` resting) and `phase` (its step). It prints `{"items": [{"id", "version", "title"?, "data"?}], "cursor"?}`, the most important first, or `{"run": false, "reason"?}`.
  - `agent`: `id`/`model`/`effort`/`permission`, `skill`, `prompt`, `readonly` (`true` by default). It chooses in one headless turn outside any task, reads the same input as `run` in its prompt, and its structured result is `{"items": [{"id", "version", "title", "data": "<JSON object text>"}], "cursor": "<text>" | null}`.

  Prefer `github`, `linear` or `file` when they can list the items, since they need no script; they keep no cursor and dedupe by `id` + `version`. `exclusive_on` lists the `item.data` keys that may not overlap between items in progress. With `run` or `agent`, `timeout` goes on the step.
- **Queue of your own**: one `command` step (or `agent` step with a `result` schema) sets `defines_item: true`: its result `{"id", "version"?, "title"?, "data"?}` becomes the item. Unlike `select`, it has to leave out by itself what other runs hold or finished.

From the step that defines the item on, `{item.*}`, `WTM_ITEM_*`, prompts, tracker and branches use it. Steps up to it cannot use `{item.*}` or write the tracker issue.

### Campaigns (being retired)

A definition with a top-level `selector` is a campaign: one run takes several items, each in its own task with `target.task: per-item`. Campaigns still work, with a warning in `wtm automation get`, but a later version will reject `selector`. Never write a new one.

- **Migrate**: `wtm automation migrate <name>` shows the routine a campaign becomes, or what has no translation; `--apply` writes it and keeps the campaign as `AUTOMATION.campaign.md`, and `--undo` goes back to it once no run of the routine is open. Items in progress go on and those already taken are not taken again. Migrate only when the owner asks, after showing them the change. By hand, replace `selector` with a step that sets `defines_item: true`, and keep the ids and kinds of the steps items wait on. Waiting items go on with the routine and blocked ones can be retried from a step after the defining one, each in its task. Unless it is a `select` step, that step must leave out the units the campaign has in progress or finished (`wtm automation runs <name>` lists them).

## Triggers

Present triggers are OR-ed; at least one must allow firing.

- `manual` (default `true`): Run now and `wtm automation run`. Test runs are always available.
- `schedule`: a cron string or `{cron, tz (default America/Santiago), catch_up: latest | skip}`; slots closer than 15 minutes are an error.
- `cli: true`: `wtm automation fire <name> --key <key> [--payload <json|@file>]`, once per key.
- Events that fire without a free slot (`concurrency.max_runs`, `pools.active`) stay `queued` and start oldest first once one frees, on the current definition, also after a pause; they expire after 7 days. A newer `agent.*`, app `pr.*` or `pr.updated` event replaces the queued one about the same subject. The payload may be stale by then, so have the first step check the current state.
- `capacity: true` (routines only, not a trigger on its own): a run that ends and frees a `concurrency` slot starts another (run source `capacity`) while the routine is enabled and the slot is free. A run started this way that ends `noop` starts none. Pair it with a `select` step, or with a first step that picks one queue entry and `on_noop: complete`. With `select`, a run also starts as soon as the last one took its item and whenever an item waits, while `pools.active` has a free slot.
- `event`: a list of `{source, type, where}`:
  - `app`: `task.created`, `task.deleted`, `agent.done`, `agent.waiting`, `pr.merged`, `pr.closed`, `pr.reopened`, `pr.ready`, `pr.checks_passed`, `pr.checks_failed`, `pr.approved`, `pr.changes_requested`; `where: {workspace, agent}`.
  - `linear`: `issue.created`, `issue.label_added`, `issue.state_changed`; `where: {team, label, assignee, state}`.
  - `github`: `pr.opened`, `pr.updated`, `pr.ci_failed`, `pr.review_received`, `pr.mentioned`, `pr.review_requested`, `pr.assigned`, `pr.labeled`; `where: {repo, author, branch, label}`, plus `reviewer` for `pr.review_requested` and `assignee` for `pr.assigned` (default `me`). After the app was closed, activity since the last poll still fires, up to 500 pull requests and 500 failed runs per repository; past that, the Inbox says some may have been missed.
  - `circleci`: `workflow.failed`, `workflow.finished`, `job.failed`, `job.finished`; `where: {project, branch, author}`.
  - `slack` (user token in Settings > Integrations > Slack; the optional app-level token adds Socket Mode, firing within seconds): `message.posted` with `where: {channel (required, an id such as C0123456789), author (a user or bot id; default anyone but the owner), thread: top | replies | any (default top), text}`, never the owner's own messages; `message.mentioned` with optional `where: {channel, author (a user id; bots by their bot user U…), text (never matches bot mentions with empty text)}`, mentions of the owner in any channel they see, sharing `message.posted`'s trigger key; `reaction.added` with `where: {emoji (required, Slack's name such as `+1`, not an alias), user: me (default) | any | a user id, channel}`, an agent's reactions as the owner included; other people's reactions need the app-level token (Socket Mode) and never fire for those added while the app was closed. The socket brings reactions and direct messages; channel messages and mentions are polled every minute. Channels shared with other organizations never fire.

Use `where` to narrow polling. WTM combines all enabled listeners. Linear filters by team, label and assignee before the 500-issue limit, then checks state transitions locally. GitHub requests reviews, comments and timeline entries according to the event types on each repo. With `reviewer: me`, it also searches for pull requests waiting for the owner's review, so requests made while the app was closed are not lost in busy repos; with any other `reviewer`, `any` included, they can be. CircleCI checks project, branch and author before fetching workflows. Slack reads replies only for channels with a listener asking for them.

Payloads from events and the CLI are untrusted data.

## Agent

`id` (from the agent catalog, such as `claude`, `codex`, `opencode` or `grok`), `model` (`default`), `effort`, `permission` (`auto` | `strict`, or `{mode, allow, deny, pending_timeout: 10m, pending_default: deny, unenforced_rules: refuse}`; rules are agent-native: `Bash(git status *)` for Claude and Grok Build, `bash(git status*)` or `webfetch` for OpenCode). Steps override any field. Features need agent capabilities: `readonly` needs `read_only`, `result` needs `structured_output`, rules and granted verbs need `tool_rules` unless `unenforced_rules: ignore` accepts running without them (Codex: only the instructions forbid merge, force push and `--no-verify`; its sandbox has no network and cannot commit in a worktree, so commit in a `command` step and publish with `publish` steps). OpenCode has no classifier, and its `result` is a soft guarantee: the schema goes in the prompt and a reply that does not match it is sent back at most twice. Its `strict` refuses only what its rules deny, and other calls follow the owner's OpenCode configuration; its rules stay in the conversation, and the owner's chat asks again for what they decided. Grok Build's `result` is soft the same way; under `strict`, or when its classifier escalates under `auto`, a call no rule decides waits for `pending_timeout`, and a refused one ends the turn and fails the attempt, so `deny` what the step should be told no.

## Steps

Each step has an `id` (`^[a-z][a-z0-9_]{0,40}$`) and exactly one kind key. Common fields: `label` (board column), `next`, `on_fail` (default `fail`), `on_noop` (`continue` | `complete`, agent, command and `select` steps only), `timeout`, `uses` (lease pools), `capacity` (`hold` | `release`), `defines_item` (routines).

Transitions (`on_fail`, `on_reject`): `fail`, `block`, `defer`, `continue` or `{goto: <step>, max: <n or budget name>}`. Cycles need a `max`.

| Kind       | Fields                                                                                                                                                            | Default timeout |
| ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------- |
| `agent`    | `skill`, `prompt` (only `{steps.…}` filled in), agent overrides, `fresh_session`, `readonly` (needs `fresh_session: true`), `result: verdict` or `schemas/….json`, `on_reject` | `60m`           |
| `command`  | argv list of templates (`scripts/…`, absolute path or `PATH` name), `repo`, `env`, `bind: git_fingerprint`, `after`                                               | `30m`           |
| `wait`     | exactly one of `time`, `signal` or `event: {watcher: pr_checks \| pr_integrated \| command, …}`                                                                   | none            |
| `approval` | `title` (template), `detail`, `params`, `default: approve \| reject` (required with the step's `timeout`), `on_reject`                                            | none            |
| `publish`  | one effect or a list, each `name` or `{name: {params}}`                                                                                                           | `30m`           |
| `call`     | `automation` (a routine that declares `inputs`), `inputs` (map of templates)                                                                                      | none            |
| `select`   | routines only: exactly one of `run`, `github`, `linear`, `file` or `agent`, as in [a queue](#one-unit-or-a-queue), and `exclusive_on`; defines the item, and ends `noop` (`on_noop: complete` by default) when there is nothing to take | `5m`, `15m` with `agent` |

- Agent steps of an item share one session unless `fresh_session: true`. The task keeps the shared conversation in its main chat tab while that tab is unused, else in the tab an ended item of the same automation left while the owner has not written there, else in a new tab, so the owner finds it there after the run; a `fresh_session` conversation stays apart from the tabs. A step that continues it is sent its prompt and only what is new, so the instructions are not repeated, and a step prompt starting with `/` runs as a command. The `verdict` result is `{verdict: pass | reject | blocked | defer | noop, summary, findings}`: `reject` takes `on_reject`, `blocked`/`defer` rest the item, `noop` succeeds silently. Without `result`, a final message `NOOP` is a noop. A command is a noop when it exits 0 after writing `{"verdict": "noop"}` to `WTM_STEP_RESULT`. A noop goes to `next` unless the step sets `on_noop: complete`, which completes the item as `noop` (the run ends `noop`, archived under `report.archive_noop`, not a failure): use it on a first step that finds no work.
- Commands get `WTM_AUTOMATION`, `WTM_RUN_ID`, `WTM_ITEM_ID`, `WTM_ITEM_VERSION`, `WTM_ITEM_DATA` (a JSON file), `WTM_STEP_OUTPUTS` (a JSON file of earlier steps' outputs), `WTM_STEP_RESULT` (where to write this step's JSON result), `WTM_TASK_ID`, `WTM_WORKTREE` and lease variables. Exit 0 succeeds.
- An agent signed out or past its usage limit holds its steps in `waiting` (cause `agent_signed_out` or `agent_usage_limit`) without spending retries, `active_time` or `run_deadline`, with one Inbox entry for all of them. They go on by themselves once the agent works again, so do not retry or cancel them, and do not add retries for it to the definition. Publish steps wait the same way while GitHub is signed out, rate limited or unreachable (cause `github_signed_out`, `github_usage_limit` or `github_unreachable`), `wtm.task_create` with `from_remote` included, and while Linear is (cause `linear_signed_out`, `linear_usage_limit` or `linear_unreachable`), `wtm.task_create` with `linear_issue` included. A service that is unreachable or rate limited while a `select` step reads its queue leaves the run with nothing to take, and does not count toward the pause.
- Triggers of GitHub, Linear, CircleCI and Slack, and waits on `pr_checks` and `pr_integrated`, keep trying when their service cannot be read. If the service itself is out (a missing or refused credential, or 3 failures in a row), `wtm automation inbox` shows an `agent_out` entry with how to fix it and what it affects, until the service answers. Check it when an automation does not fire.
- Later steps reference a step's output (agent structured result, command result, wait/approval answer, publish effects) as `{steps.<id>.result}` or `{steps.<id>.result.<key>}` in templated fields and agent prompts; only earlier steps can be referenced.
- Watchers: `pr_checks` (`required`, `ignore`, `expect`, `bot_lgtm`, `unresolved_threads`, `request_review_comment`) waits for green CI on the pushed HEAD; `pr_integrated` waits for the PR to land; `command` polls a script that prints `{"status": "pending" | "success" | "fail"}`.
- Answer signals and approvals with `wtm automation signal <run_id> <step> <json>`.
- Read the Inbox with `wtm automation inbox [--archived]` and mark its entries with `inbox-read|inbox-unread|inbox-archive|inbox-unarchive <key>` or `inbox-read-all`.
- Cancel a queued run or one in progress with `wtm automation cancel <run_id>`: open items end `canceled`, agent turns stop and called runs are canceled; tasks and PRs stay.
- A `call` runs another routine in the item's task with its inputs as item data, waits for it and takes its output; its failures follow `on_fail`. Calls may not form a cycle and nest at most 5 deep; a caller that stops waiting cancels its call.

### Publish effects

| Effect                  | Verb           | Params                                                                 |
| ----------------------- | -------------- | ---------------------------------------------------------------------- |
| `git.push`              | `push`         | `repo`, `force_with_lease` (also needs `force_push`)                   |
| `github.pr_create`      | `pr_create`    | `repo`, `draft` (`true`), `title`, `body_template`, `lang`, `assignee` |
| `github.pr_update`      | `pr_update`    | `repo`, `title`, `body_template`, `lang`, `draft`                      |
| `github.pr_comment`     | `pr_comment`   | `repo`, `body`                                                         |
| `github.pr_ready`       | `pr_ready`     | `repo`                                                                 |
| `linear.upsert`         | `linear_write` | overrides of `tracker.linear` fields                                   |
| `linear.state`          | `linear_write` | `state` (moves `{tracker.issue}`, else finds the issue by the marker of the item's last upsert) |
| `wtm.task_create`       | `task_create`  | `workspace`, `repos`, `branch`, `from_remote`, `linear_issue`          |
| `wtm.task_log`          | `task_log`     | `entry`                                                                |
| `wtm.task_delete_clean` | `task_delete`  | none                                                                   |
| `wtm.chat_open`         | `chat_open`    | `agent`, `message`, `model`, `effort`, `name`, `with_template`     |

Effects are idempotent (reconciled before retries) and staged in Test runs.

`wtm.chat_open` sends only the rendered `message` by default, for example `/review-pr {steps.triage.result.url}`. Set `with_template: true` to prepend the first-prompt template of the task's workspace (or the global one); the template can use the step's template variables, such as `{automation}`, `{run.id}`, `{item.title}` and `{item.data.<key>}`. Migrate effects that relied on the previous default by adding `with_template: true`, or include the context in `message`. Remove the unreleased `skip_first_prompt: true`; replace `skip_first_prompt: false` with `with_template: true`. Manual UI chats still prefill the composer, and chat tab selection is unchanged.

`wtm.task_create` params are templates, usually step outputs: `repos` and `from_remote` take names or a JSON array of them, `branch` is used exactly as rendered (without it or an item's task, the branch Linear suggests for `linear_issue`; a Test run shows `<issue branch>`), `from_remote` repositories check out `origin/<branch>` (it must exist), and `linear_issue` is an identifier. A task already on the branch is reused. The item's later effects and steps work in the resolved task; its output adds `branch` and `worktrees`. With `target.task: none` it gives the item its task mid-run (it then needs `repos`, and `branch` or `linear_issue`): steps before it have no task, steps after it work in the task.

## Authorization

Verbs: `commit`, `push`, `force_push`, `pr_create`, `pr_update`, `pr_comment`, `pr_reply`, `pr_ready`, `linear_write`, `task_create`, `task_delete`, `task_log`, `chat_open`. `deny` wins over `allow`; `merge` and `no_verify` are never allowed. Every publish effect needs its verb. Allowed verbs also become agent tool rules (for example `commit` allows `git add` and `git commit`); everything else is denied and surfaces in the Inbox.

## Budgets

| Field           | Default | Meaning                                                       |
| --------------- | ------- | ------------------------------------------------------------- |
| `active_time`   | `60m`   | Per item, excluding waits, approvals and pauses.              |
| `repair_rounds` | `3`     | Named budget for `goto` transitions.                          |
| `wait_per_head` | `60m`   | Default timeout for `pr_checks` and `command` waits per HEAD; it expires only after a later poll is answered. |
| `run_deadline`  | `2h`    | Routines: deadline of a run, excluding agent/GitHub/Linear outages.  |
| `cost_usd`      | none    | Estimated US dollars of the item's agent steps.               |

Exhausting a budget blocks the item with `budget:<name>`.

`cost_usd` stops the agent's turn within a minute of being spent and asks in the Inbox whether to continue; continuing, or `wtm automation retry <run_id>`, goes on in the same conversation with another budget of the same size. The cost is the one the agent logged or an estimate at API list prices. Models without a known price count as free, and Grok turns are only counted once they end, so keep `active_time` as the other bound.

## Examples

### Routine: weekly dependency report

`scripts/outdated.sh` prints the repository's outdated dependencies; the agent reads its log from the step context and only reports.

```markdown
---
schema: 1
name: dependency-report
description: Weekly report of outdated dependencies in api.
trigger:
  schedule: { cron: "0 8 * * 1", tz: America/Santiago }
target:
  workspace: Acme
  repos: [api]
  task: per-run
agent: { id: claude, effort: medium }
steps:
  - id: collect
    command: [scripts/outdated.sh]
    timeout: 10m
  - id: summarize
    agent:
      readonly: true
      fresh_session: true
      result: verdict
budgets: { run_deadline: 30m }
report: { inbox: on_findings }
---

Read the log of the `collect` step. Return verdict `noop` when nothing is outdated. Otherwise return `pass` with one finding per outdated dependency that has a major update or a security advisory: name, current and latest version, and why it matters. Do not change files.
```

### Routine: a queue of broken links

Each run takes one page and `trigger.capacity` starts the next, with at most two pages at work. `scripts/broken-links.sh` follows the `select.run` contract: one item per docs page with broken links, `data.files` the page, `version` a hash of its broken links. `scripts/check-links.sh` exits non-zero while the page still has broken links.

```markdown
---
schema: 1
name: docs-links
description: Fix broken links in api's docs, one draft PR per page.
trigger:
  manual: true
  capacity: true
concurrency: { max_runs: 1000 }
target:
  workspace: Acme
  repos: [api]
  task: none
agent: { id: claude, effort: high }
pools: { active: 2, open_prs: 2 }
budgets: { active_time: 30m, repair_rounds: 2, run_deadline: 365d }
authorization:
  allow: [task_create, commit, push, pr_create, task_delete]
steps:
  - id: take
    select:
      run: [scripts/broken-links.sh]
      exclusive_on: [files]
  - id: create_task
    publish:
      wtm.task_create: { repos: [api], branch: "docs-links/{item.branch}" }
  - id: fix
    agent: { prompt: "Fix only the links listed in the item data. Commit; do not push." }
  - id: verify
    command: [scripts/check-links.sh, "{item.id}"]
    bind: git_fingerprint
    on_fail: { goto: fix, max: repair_rounds }
  - id: approve
    timeout: 2d
    approval:
      title: "Publish link fixes for {item.title}?"
      default: reject
      on_reject: block
  - id: publish
    publish:
      - git.push
      - github.pr_create: { draft: true, title: "docs: fix links in {item.title}" }
  - id: merged
    label: awaiting_review
    wait: { event: { watcher: pr_integrated } }
  - id: cleanup
    publish: wtm.task_delete_clean
completion: { selector_empty: true }
---

Each item is one docs page. Replace or remove its broken links, keeping the surrounding text. Never touch other pages.
```
