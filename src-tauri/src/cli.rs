use crate::cli_bridge::{failure, read_message, socket_path, Request, MAX_MESSAGE, VERSION};
use crate::commands::agent_alerts;
use crate::commands::agents::Agents;
use crate::commands::doppler;
use crate::lease;
use crate::platform::UnixStream;
use serde_json::{json, Map, Value};
use std::{
    fs,
    io::{self, BufReader, IsTerminal, Read, Write},
    path::Path,
    time::Duration,
};

const HELP: &str = r#"wtm — control the running WorktreeManager app (JSON output)

Usage: wtm                         Open the app
       wtm [--local] <workspace|task> <operation> [id] [options]
       wtm [--local] linear <issue-create|issue-start> [issue] [options]
       wtm [--local] settings <list|get|set> [key] [value]
       wtm [--local] automation <operation> [name] [run_id] [options]
       wtm [--local] usage <task|issue|run> <id>
       wtm [--local] agent event <working|waiting|done> --agent <claude|codex>
       wtm [--local] lease <operation> [options] [-- <command>]
       worktree-manager --cli [--local] ...

workspace list
workspace get <id>
workspace create --input <file|->
workspace update <id> --input <file|->
workspace delete <id> [--keep-worktrees|--delete-worktrees] [--force] [--skip-teardown]
workspace select <id>                Shows the workspace's tasks in the app.
workspace reorder <id> --to <workspace_id>
                                     Moves it to that workspace's place in the sidebar.
task list [--workspace <id>]
task get <id> [--git]
task create --input <file|->
task link-issue <id> --issue <identifier>
task open <id>                       Shows the task in the app, or its card in the list
                                     when the task opens in an external editor.
task browse <id> <url>               Shows the task as open does and the page in its
                                     browser panel, or in the default browser when the
                                     task opens in an external editor.
task pin <id>                        Pins it last among its workspace's pinned tasks.
task unpin <id>
task reorder <id> --to <task_id>     Moves a pinned task to that pinned task's place.
task snooze <id> --until <when>      tomorrow, next-week, a local date (2030-01-31) or a
                                     date and time (2030-01-31T09:00, local unless it
                                     has an offset).
task unsnooze <id>
task move <id> <finished|active>     Moves it to Finished, or back to active. A snoozed
                                     task goes back to active with unsnooze.
task auto-finish <id> <on|off>       Whether it may move to Finished automatically.
task rename <id> --title <text>      Renames its Linear issue.
task pr-ready <id> --pr <url>        Marks a draft pull request of the task's Linear
                                     issue ready for review.
task note <id>                       Prints the path of the task note, creating the note
                                     when it is missing. Needs the vault enabled.
task setup <id>                      Setup steps per repository since the app started,
                                     and the repositories whose setup waits for review
                                     in the app; null when there are neither.
task setup-retry <id> [--repo <id>] [--detected]
                                     Runs a repository's setup again and waits for it;
                                     --detected uses the detected setup instead of its
                                     script. --repo may be omitted with one repository.
                                     Setup needing approval still waits for the app.
task setup-stop <id> [--repo <id>]   Stops a running setup script.
task start <id> [--repo <id>] [--variant <name>]
                                     Runs a repository's start script and leaves it
                                     running; prints waiting when the script still
                                     needs approval in the app.
task start-status <id>               The task's repositories with a start script, each
                                     with its status, or null before it is started.
task start-stop <id> [--repo <id>]   Stops the start script and its processes.
task chat <id> --agent <id> --message <text|@file> [--model <m>] [--effort <e>]
          [--name <name>] [--tab <tab>] [--with-template] [--schema <file> --wait] [--wait]
          [--subagent]
task chat <id> --shell <command> [--tab <tab>]
                                     Sends the message to the task's chat as you would
                                     type it: in a new conversation, named with --name
                                     (agents that cannot name one leave it unnamed), in
                                     the task's main tab while it has no conversation
                                     nor running chat, else in a new chat tab; or in
                                     the tab --tab names, continuing its chat if it is
                                     still running, else resuming its conversation, even
                                     after the tab was closed (which reopens it).
                                     --agent is claude, codex, opencode or grok.
                                     Sends only the message by default. --with-template
                                     prepends the first-prompt template when one is
                                     set; ignored with --tab.
                                     Prints the tab, session and conversation ids once
                                     the turn starts; --wait also waits for the reply,
                                     which --schema holds to a JSON schema (the chat
                                     then closes, so opening the tab resumes it
                                     without the schema).
                                     --subagent, run from a task's chat, shows the new
                                     conversation there as a subagent and links it
                                     back to that chat.
                                     --shell runs the command in the folder of the
                                     tab's open chat (the main tab by default) as
                                     typing !<command> in its composer does: the chat
                                     shows it and its agent reads the command and its
                                     output with the next message. Prints the exit
                                     code and output once it ends.
task tabs <id>                       The task's open chat tabs, in order: id, agent,
                                     conversation, the chat that launched it and the
                                     subagents it launched.
task attention [--next|--previous]   Tasks needing attention, in list order, each with
                                     the reason: error, limited, approval, input or
                                     unread. --next or --previous opens the one after
                                     or before the open task in the app and prints it,
                                     or null when no other task needs attention.
task tab-close <id> <tab>            Closes the chat tab and stops its agent; the
                                     conversation stays in the task's Conversations.
task conversation <id> <conversation> [--agent <id>]
                                     Prints the task's conversation as a digest: the
                                     user's messages, the agent's replies and a summary
                                     of the tools it used. --agent names the agent of a
                                     conversation no open tab of the task holds.
task conversations <id>              The conversations of every installed agent in the
                                     task's worktree, newest first, each with the tab
                                     holding it, if any.
task conversation-rename <id> <conversation> --title <text>
task conversation-archive <id> <conversation>
                                     Only for one that is not open, with agents that
                                     can archive (canArchive).
task messages <id> [--tab <tab>]     Your messages in a tab's open chat (the main tab
                                     by default), to go back to one with rewind.
task rewind <id> <message> <conversation|code|both> [--tab <tab>] [--confirm <token>]
                                     Goes back to before that message, in a fork of the
                                     conversation. code and both restore files, so they
                                     first print the files they change and the token to
                                     pass as --confirm. The agent must be idle.
task delete <id> <--keep-worktrees|--delete-worktrees> [--force] [--skip-teardown]
linear issue-create --input <file|->  Creates a Linear issue assigned to you and prints
                                     it with its branch name.
linear issue-start <issue> --workspace <id>
                                     Moves an issue not started yet to In Progress.
usage task <id>                      Tokens of the task's agents per model, what the cache
                                     saved and their cost in US dollars, the one the agent
                                     logged or an estimate at API list prices, not what a
                                     subscription bills. priced is false for models with
                                     requests of unknown cost, which the totals leave out.
usage issue <identifier>             The same for every task of a Linear issue, including
                                     deleted ones.
usage run <name> <run_id>            The same for an automation run's conversations while
                                     it ran. Runs it called count apart.
settings list                        Every setting: key, value and what it accepts.
settings get <key>
settings set <key> <value|@file> [--reassign]
                                     Objects are JSON and change only the fields given.
                                     --reassign lets a shortcut take keys in use.
                                     Credentials are only set in the app.
automation list
automation get <name>                Its definition, errors and warnings, and its state:
                                     whether it is enabled, why it is paused and its
                                     next run.
automation runs <name> [--before <run_id>] [--limit <n>]   Newest first, 20 per
                                     page (max 200); pass next_before as --before.
automation status <name> <run_id>
automation run <name> [--payload <json|@file>] [--test] [--task <id>]
                                     Starts a run now and prints its run_id without
                                     waiting; the payload is a JSON object (≤ 64 KiB).
                                     --test starts a Test run: publish effects are
                                     staged and the automation's state is unchanged.
                                     --task gives a target.task: existing automation
                                     without existing_task the task an event would.
automation fire <name> --key <trigger_key> [--payload <json|@file>]
                                     For external callers of automations with
                                     trigger.cli. Fires once per key: firing it again
                                     prints the existing run with deduped: true.
automation pause <name> [--reason <text>]
automation resume <name> [--reason <text>]
                                     Resuming skips the slots missed while paused.
                                     After a completion limit it counts from zero again;
                                     past a stop_after instant it is refused.
automation archive <name> [--force]  Pauses it and hides it from the list; its
                                     files stay and its runs stay readable. Refused
                                     while runs are active or items in progress or
                                     waiting; --force archives it even when other
                                     automations mention its name.
automation unarchive <name>          Lists it again, still paused.
automation migrate <name> [--apply | --undo]
                                     Campaigns are being retired: shows the routine
                                     one would become, or what has no translation.
                                     --apply changes the definition and keeps the
                                     campaign beside it; --undo goes back to it.
automation items <name>              Campaign items, the newest of each id.
automation next <name>               Campaigns: grant one more item and start a
                                     selection pass; pending items keep going.
automation continuous <name>         Campaigns: take new items as capacity allows.
automation limit <name> <max_active|max_open_prs|batch_size> <n|default>
                                     Campaigns: override a limit live, or go back
                                     to the definition's value.
automation variables <name>          What its definition lets you change without editing
                                     it: value, default, who set it and when.
automation set <name> <variable> (<value> | --value <value> | --default)
                                     Changes a variable for new runs, or goes back to
                                     its default; runs in progress keep theirs. --value takes
                                     one that starts with a dash.
automation decide <name> --text <text>
                                     Records a standing rule for the automation's
                                     agent steps: later steps follow it and turns in
                                     progress of agents that steer take it at once.
automation decisions <name>          The decisions in force, oldest first.
automation revoke <name> <decision_id>
                                     Later steps no longer follow the decision.
automation signal <run_id> <step> <payload> [--item <id>]
                                     Resolves a waiting signal step with the JSON
                                     object, or answers an approval step with
                                     {"decision":"approve|reject","comment":…,
                                     "params":{…}}. --item picks one of several
                                     items of a campaign run waiting on the step.
automation take-over <run_id> [--item <id>]
                                     Pauses an item running or blocked on an agent
                                     step (human_takeover) so you continue its
                                     conversation in the task's chat.
automation hand-back <run_id> [--item <id>] [--note <text>]
                                     Goes on from the step taken over, on the
                                     definition its run goes on with even if the
                                     file changed; the next agent step reads the
                                     note.
automation retry <run_id> [--item <id>] [--definition <current|original>] [--from <step>]
                                     Runs a failed, blocked or taken-over item
                                     again from the step it stopped at (or --from
                                     another step), on the current definition
                                     (default) or the one its run started with. An
                                     item blocked by an exhausted budget gets a
                                     fresh count of it.
                                     Publish effects already done are not repeated.
automation inbox [--archived]        The Inbox entries, newest first, each with its key;
                                     --archived lists the archived ones instead.
                                     unavailable names the automations whose runs could
                                     not be read.
automation inbox-read <key>          Also inbox-unread, inbox-archive, inbox-unarchive.
automation inbox-read-all            Marks every entry not archived as read.
automation cancel <run_id>           Stops a queued, starting, running or interrupted run:
                                     open items end canceled, agent turns in
                                     progress stop and runs it called are canceled.
                                     Tasks, PRs and issues stay; never counts
                                     toward the auto-pause.
agent event <state> --agent <name>   Agent hook: reads the hook JSON from stdin,
                                     prints nothing and always exits 0.
lease run --pool <name> [--holder <key>] [--values <v,…>] -- <command> [args]
                                     Waits its turn (FIFO), runs the command with the
                                     pool's environment and exits with its code. The
                                     lease is released when the command ends or wtm dies.
lease acquire --pool <name> [--holder <key>] [--pid <pid>] [--values <v,…>]
                                     Long-lived lease, kept until released or until
                                     --pid exits. Repeating it returns the same lease.
lease release <lease_id> | --pool <name> [--holder <key>]
lease status                         Pools, held leases and waiters.
                                     --holder defaults to the current directory;
                                     --values limits the lease to those pool values.
                                     Pools live in ~/.worktreemanager/pools.toml.

Workspace input: {"name":"Payments","repos":[{"localPath":"/repos/api"}]}
Repo fields: id (existing members only), name, localPath, worktreeBasePath.
Workspace update accepts name, repos (replacement list), linearOrgUrlKey (or null),
firstPromptTemplate (or null; replaces the global first-prompt template).
Task input: {"workspaceId":"...","branchName":"feature", "repoIds":["..."]}
Optional linearIssue: {"id":"uuid","identifier":"WOR-80","title":"Local CLI"}.
With it, an issue not started yet moves to In Progress, as in the app;
"startIssue":false leaves it as is.
Use Linear's exact branchName alongside linearIssue. Without it, branch names
are namespaced under the Git username and get a suffix on collision.
Omit repoIds to include all repositories. Creation waits for setup and does not
open editors. Warnings indicate setup steps needing attention.
Repositories declare setup and teardown scripts in .worktreemanager.toml (or
Conductor, Superset or Cursor config); without one the app detects Doppler, Node
and Python and installs without lifecycle scripts once its commands are approved.
A start script in .worktreemanager.toml, such as the development server, runs only
when asked, from the task or with task start.
Approvals happen in the app, once per repository and again when the commands
change; setup on a checkout not started from the default branch always waits.
Issue input: {"workspaceId":"...","id":"uuid","team":"WOR","title":"Local CLI"}
Optional description. The id is a new UUID the issue takes: after a failure or a
disconnect, repeat the command with the same id to get that issue, not a duplicate.

Examples:
  wtm
  wtm workspace list
  wtm task create --input task.json
  wtm task link-issue TASK_ID --issue WOR-123
  wtm task chat TASK_ID --agent claude --name "Review" --message @prompt.md
  wtm task get TASK_ID --git
  wtm task snooze TASK_ID --until 2030-01-31
  wtm task delete TASK_ID --delete-worktrees
  wtm automation runs babysitter --limit 5
  wtm settings set typography '{"code":{"size":13}}'

--local targets isolated development; default targets the installed/shared app.
--force only works with --delete-worktrees and discards uncommitted files.
Approved teardown scripts run before worktrees are removed; a failing one keeps
the task. --skip-teardown deletes without running them.
Deletion keeps Git branches and archives notes. Workspace deletion needs a mode
when tasks exist. JSON goes to stdout; progress goes to stderr. Exit 0 = success,
1 = operation/connection failure, 2 = invalid arguments. Never retry mutations
automatically after a disconnect: an accepted operation can still finish.
--help and --version work without the app.
"#;

struct Arguments {
    local: bool,
    method: String,
    params: Map<String, Value>,
    input: Option<String>,
}

fn parse(args: &[String]) -> Result<Arguments, String> {
    let mut words = Vec::new();
    let mut params = Map::new();
    let mut local = false;
    let mut input = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--local" if !local => local = true,
            "--input" if input.is_none() => {
                input = Some(args.next().ok_or("--input requires a file or -")?.clone())
            }
            "--workspace" if !params.contains_key("workspaceId") => {
                params.insert(
                    "workspaceId".into(),
                    json!(args.next().ok_or("--workspace requires an ID")?),
                );
            }
            "--issue" if !params.contains_key("issue") => {
                params.insert(
                    "issue".into(),
                    json!(args.next().ok_or("--issue requires an identifier")?),
                );
            }
            "--agent" if !params.contains_key("agent") => {
                params.insert(
                    "agent".into(),
                    json!(args.next().ok_or("--agent requires claude or codex")?),
                );
            }
            "--model" | "--effort" | "--name" | "--title" | "--until" | "--to" | "--repo"
            | "--variant" | "--pr" | "--confirm"
                if !params.contains_key(&arg[2..]) =>
            {
                let value = args.next().ok_or(format!("{arg} requires a value"))?;
                params.insert(arg[2..].into(), json!(value));
            }
            "--message" if !params.contains_key("message") => {
                params.insert("message".into(), message(args.next())?);
            }
            "--schema" if !params.contains_key("schema") => {
                params.insert("schema".into(), schema(args.next())?);
            }
            "--with-template" if !params.contains_key("withTemplate") => {
                params.insert("withTemplate".into(), json!(true));
            }
            "--wait" if !params.contains_key("wait") => {
                params.insert("wait".into(), json!(true));
            }
            "--subagent" if !params.contains_key("subagent") => {
                params.insert("subagent".into(), json!(true));
            }
            "--before" if !params.contains_key("before") => {
                params.insert(
                    "before".into(),
                    json!(args.next().ok_or("--before requires a run ID")?),
                );
            }
            "--limit" if !params.contains_key("limit") => {
                params.insert("limit".into(), json!(page_limit(args.next())?));
            }
            "--key" if !params.contains_key("key") => {
                params.insert(
                    "key".into(),
                    json!(args.next().ok_or("--key requires a trigger key")?),
                );
            }
            "--payload" if !params.contains_key("payload") => {
                params.insert("payload".into(), payload(args.next())?);
            }
            "--reason" if !params.contains_key("reason") => {
                params.insert(
                    "reason".into(),
                    json!(args.next().ok_or("--reason requires a text")?),
                );
            }
            "--note" if !params.contains_key("note") => {
                params.insert(
                    "note".into(),
                    json!(args.next().ok_or("--note requires a text")?),
                );
            }
            "--definition" if !params.contains_key("definition") => {
                params.insert(
                    "definition".into(),
                    json!(args
                        .next()
                        .ok_or("--definition requires current or original")?),
                );
            }
            "--from" if !params.contains_key("from") => {
                params.insert(
                    "from".into(),
                    json!(args.next().ok_or("--from requires a step ID")?),
                );
            }
            "--text" if !params.contains_key("text") => {
                params.insert(
                    "text".into(),
                    json!(args.next().ok_or("--text requires a text")?),
                );
            }
            "--value" if !params.contains_key("value") => {
                params.insert(
                    "value".into(),
                    json!(args.next().ok_or("--value requires a value")?),
                );
            }
            "--tab" if !params.contains_key("tab") => {
                params.insert(
                    "tab".into(),
                    json!(args.next().ok_or("--tab requires a tab ID")?),
                );
            }
            "--shell" if !params.contains_key("shell") => {
                params.insert(
                    "shell".into(),
                    json!(args.next().ok_or("--shell requires a shell command")?),
                );
            }
            "--item" if !params.contains_key("item") => {
                params.insert(
                    "item".into(),
                    json!(args.next().ok_or("--item requires an item ID")?),
                );
            }
            "--task" if !params.contains_key("task") => {
                params.insert(
                    "task".into(),
                    json!(args.next().ok_or("--task requires a task ID")?),
                );
            }
            "--test" if !params.contains_key("test") => {
                params.insert("test".into(), json!(true));
            }
            "--detected" | "--archived" | "--reassign" | "--apply" | "--undo"
                if !params.contains_key(&arg[2..]) =>
            {
                params.insert(arg[2..].into(), json!(true));
            }
            "--git" if !params.contains_key("git") => {
                params.insert("git".into(), json!(true));
            }
            "--force" if !params.contains_key("force") => {
                params.insert("force".into(), json!(true));
            }
            "--skip-teardown" if !params.contains_key("skipTeardown") => {
                params.insert("skipTeardown".into(), json!(true));
            }
            "--default" if !params.contains_key("default") => {
                params.insert("default".into(), json!(true));
            }
            "--next" | "--previous" if !params.contains_key("direction") => {
                params.insert("direction".into(), json!(arg.trim_start_matches("--")));
            }
            "--keep-worktrees" | "--delete-worktrees"
                if !params.contains_key("deleteWorktrees") =>
            {
                params.insert("deleteWorktrees".into(), json!(arg == "--delete-worktrees"));
            }
            flag if flag.starts_with('-') => {
                return Err("Unknown, duplicated or conflicting option; see --help".into())
            }
            _ => words.push(arg.as_str()),
        }
    }
    if words.len() < 2 {
        return Err("Provide a resource and operation; see --help".into());
    }
    let method = format!("{}.{}", words[0], words[1]);
    let resets_variable = method == "automation.set" && params.contains_key("default");
    let (positional, needs_input, allowed): (&[&str], bool, &[&str]) = match method.as_str() {
        "automation.set" if resets_variable => (&["name", "variable"], false, &["default"]),
        "automation.set" if params.contains_key("value") => {
            (&["name", "variable"], false, &["value"])
        }
        "automation.set" => (&["name", "variable", "value"], false, &[]),
        "workspace.list" | "automation.list" | "automation.inbox-read-all" | "settings.list" => {
            (&[], false, &[])
        }
        "workspace.get" => (&["id"], false, &[]),
        "workspace.create" | "task.create" | "linear.issue-create" => (&[], true, &[]),
        "workspace.update" => (&["id"], true, &[]),
        "workspace.delete" | "task.delete" => (
            &["id"],
            false,
            &["deleteWorktrees", "force", "skipTeardown"],
        ),
        "task.list" => (&[], false, &["workspaceId"]),
        "task.link-issue" => (&["id"], false, &["issue"]),
        "linear.issue-start" => (&["issue"], false, &["workspaceId"]),
        "task.get" => (&["id"], false, &["git"]),
        "task.chat" => (
            &["id"],
            false,
            &[
                "agent",
                "model",
                "effort",
                "name",
                "message",
                "schema",
                "wait",
                "tab",
                "withTemplate",
                "subagent",
                "parent",
                "shell",
            ],
        ),
        "workspace.select" | "task.open" | "task.pin" | "task.unpin" | "task.unsnooze"
        | "task.note" | "task.setup" | "task.start-status" | "task.tabs" | "task.conversations" => {
            (&["id"], false, &[])
        }
        "workspace.reorder" | "task.reorder" => (&["id"], false, &["to"]),
        "task.browse" => (&["id", "url"], false, &[]),
        "task.snooze" => (&["id"], false, &["until"]),
        "task.move" => (&["id", "section"], false, &[]),
        "task.auto-finish" => (&["id", "state"], false, &[]),
        "task.rename" => (&["id"], false, &["title"]),
        "task.pr-ready" => (&["id"], false, &["pr"]),
        "task.setup-retry" => (&["id"], false, &["repo", "detected"]),
        "task.start" => (&["id"], false, &["repo", "variant"]),
        "task.setup-stop" | "task.start-stop" => (&["id"], false, &["repo"]),
        "task.attention" => (&[], false, &["direction"]),
        "task.tab-close" => (&["id", "tab"], false, &[]),
        "task.conversation" => (&["id", "conversation"], false, &["agent"]),
        "task.conversation-rename" => (&["id", "conversation"], false, &["title"]),
        "task.conversation-archive" => (&["id", "conversation"], false, &[]),
        "task.messages" => (&["id"], false, &["tab"]),
        "task.rewind" => (&["id", "message", "action"], false, &["tab", "confirm"]),
        "usage.task" => (&["id"], false, &[]),
        "usage.issue" => (&["issue"], false, &[]),
        "usage.run" => (&["name", "runId"], false, &[]),
        "settings.get" => (&["key"], false, &[]),
        "settings.set" => (&["key", "value"], false, &["reassign"]),
        "automation.inbox" => (&[], false, &["archived"]),
        "automation.inbox-read"
        | "automation.inbox-unread"
        | "automation.inbox-archive"
        | "automation.inbox-unarchive" => (&["key"], false, &[]),
        "agent.event" => (&["state"], false, &["agent"]),
        "automation.get" => (&["name"], false, &[]),
        "automation.runs" => (&["name"], false, &["before", "limit"]),
        "automation.status" => (&["name", "runId"], false, &[]),
        "automation.run" => (&["name"], false, &["payload", "test", "task"]),
        "automation.fire" => (&["name"], false, &["key", "payload"]),
        "automation.pause" | "automation.resume" => (&["name"], false, &["reason"]),
        "automation.archive" => (&["name"], false, &["force"]),
        "automation.unarchive" => (&["name"], false, &[]),
        "automation.migrate" => (&["name"], false, &["apply", "undo"]),
        "automation.items"
        | "automation.next"
        | "automation.continuous"
        | "automation.variables"
        | "automation.decisions" => (&["name"], false, &[]),
        "automation.decide" => (&["name"], false, &["text"]),
        "automation.revoke" => (&["name", "id"], false, &[]),
        "automation.limit" => (&["name", "limit", "value"], false, &[]),
        "automation.signal" => (&["runId", "step", "payload"], false, &["item"]),
        "automation.take-over" => (&["runId"], false, &["item"]),
        "automation.hand-back" => (&["runId"], false, &["item", "note"]),
        "automation.retry" => (&["runId"], false, &["item", "definition", "from"]),
        "automation.cancel" => (&["runId"], false, &[]),
        _ => return Err("Unknown operation; see --help".into()),
    };
    if words.len() != 2 + positional.len()
        || needs_input != input.is_some()
        || params.keys().any(|key| !allowed.contains(&key.as_str()))
    {
        return Err("Invalid arguments for this operation; see --help".into());
    }
    for (key, word) in positional.iter().zip(&words[2..]) {
        params.insert((*key).into(), json!(word));
    }
    if method == "agent.event" {
        let state = &params["state"];
        if !["working", "waiting", "done"].contains(&state.as_str().unwrap_or_default())
            || !["claude", "codex"].contains(
                &params
                    .get("agent")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )
        {
            return Err("Provide working, waiting or done and --agent claude or codex".into());
        }
    }
    if resets_variable {
        params.remove("default");
        params.insert("value".into(), Value::Null);
    }
    if method == "automation.limit" {
        let value = limit_value(&params["limit"], &params["value"])?;
        params.insert("value".into(), value);
    }
    if method == "automation.migrate" && params.contains_key("apply") && params.contains_key("undo")
    {
        return Err("Provide --apply or --undo, not both".into());
    }
    if method == "automation.decide" && !params.contains_key("text") {
        return Err("Provide --text with the decision".into());
    }
    if method == "automation.fire" && !params.contains_key("key") {
        return Err("Provide --key with the trigger key".into());
    }
    if method == "automation.signal" {
        let word = params["payload"].as_str().unwrap_or_default().to_string();
        let signal =
            payload(Some(&word)).map_err(|_| "The signal payload must be a JSON object")?;
        params.insert("payload".into(), signal);
    }
    if method == "automation.retry" {
        let definition = params.get("definition").and_then(Value::as_str);
        if !["current", "original"].contains(&definition.unwrap_or("current")) {
            return Err("--definition takes current or original".into());
        }
    }
    if method == "task.chat" && params.contains_key("shell") {
        if params
            .keys()
            .any(|key| !["id", "shell", "tab"].contains(&key.as_str()))
        {
            return Err("--shell takes only --tab".into());
        }
    } else if method == "task.chat" {
        if !params.contains_key("agent") || !params.contains_key("message") {
            return Err("Provide --agent and --message".into());
        }
        if params.contains_key("schema") && !params.contains_key("wait") {
            return Err("--schema requires --wait".into());
        }
    }
    if let Some((key, error)) = required_option(&method) {
        if !params.contains_key(key) {
            return Err(error.into());
        }
    }
    if method == "settings.set" {
        if let Some(path) = word(&params, "value").strip_prefix('@') {
            let value = json!(payload_file(path)?);
            params.insert("value".into(), value);
        }
    }
    if method == "task.rewind"
        && !["conversation", "code", "both"].contains(&word(&params, "action"))
    {
        return Err("Provide conversation, code or both".into());
    }
    if method == "task.move" && !["finished", "active"].contains(&word(&params, "section")) {
        return Err("Provide finished or active".into());
    }
    if method == "task.auto-finish" && !["on", "off"].contains(&word(&params, "state")) {
        return Err("Provide on or off".into());
    }
    if method == "task.link-issue" && !params.contains_key("issue") {
        return Err("Provide --issue with a Linear issue identifier".into());
    }
    if method == "task.delete" && !params.contains_key("deleteWorktrees") {
        return Err("Choose --keep-worktrees or --delete-worktrees".into());
    }
    for flag in ["force", "skipTeardown"] {
        if method.ends_with(".delete")
            && params.contains_key(flag)
            && params.get("deleteWorktrees") != Some(&json!(true))
        {
            return Err("--force and --skip-teardown require --delete-worktrees".into());
        }
    }
    Ok(Arguments {
        local,
        method,
        params,
        input,
    })
}

fn word<'a>(params: &'a Map<String, Value>, key: &str) -> &'a str {
    params.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn required_option(method: &str) -> Option<(&'static str, &'static str)> {
    match method {
        "workspace.reorder" => Some(("to", "Provide --to with the workspace whose place it takes")),
        "task.reorder" => Some((
            "to",
            "Provide --to with the pinned task whose place it takes",
        )),
        "task.snooze" => Some((
            "until",
            "Provide --until with tomorrow, next-week or a date",
        )),
        "task.rename" | "task.conversation-rename" => {
            Some(("title", "Provide --title with the new title"))
        }
        "linear.issue-start" => Some(("workspaceId", "Provide --workspace with the workspace ID")),
        "task.pr-ready" => Some(("pr", "Provide --pr with the pull request URL")),
        _ => None,
    }
}

fn payload(value: Option<&String>) -> Result<Value, String> {
    let value = value.ok_or("--payload requires a JSON object or @file")?;
    let text = match value.strip_prefix('@') {
        Some(path) => payload_file(path)?,
        None => value.clone(),
    };
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| "--payload requires a JSON object".into())
}

fn message(value: Option<&String>) -> Result<Value, String> {
    let value = value.ok_or("--message requires a text or @file")?;
    let text = match value.strip_prefix('@') {
        Some(path) => payload_file(path)?,
        None => value.clone(),
    };
    if text.trim().is_empty() {
        return Err("--message requires a text or @file".into());
    }
    Ok(json!(text))
}

fn schema(path: Option<&String>) -> Result<Value, String> {
    let path = path.ok_or("--schema requires a JSON schema file")?;
    serde_json::from_str::<Value>(&payload_file(path)?)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| "--schema requires a file with a JSON object".into())
}

/// `default` goes back to the definition's value.
fn limit_value(limit: &Value, value: &Value) -> Result<Value, String> {
    if !["max_active", "max_open_prs", "batch_size"].contains(&limit.as_str().unwrap_or_default()) {
        return Err("Provide max_active, max_open_prs or batch_size".into());
    }
    match value.as_str().unwrap_or_default() {
        "default" => Ok(Value::Null),
        number => number
            .parse::<u64>()
            .ok()
            .filter(|number| *number > 0)
            .map(|number| json!(number))
            .ok_or_else(|| "A limit is a positive number or default".into()),
    }
}

fn payload_file(path: &str) -> Result<String, String> {
    let mut text = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_MESSAGE + 1).read_to_string(&mut text))
        .map_err(|_| format!("Cannot read {path}"))?;
    Ok(text)
}

fn page_limit(value: Option<&String>) -> Result<u64, String> {
    value
        .and_then(|value| value.parse().ok())
        .filter(|limit| *limit > 0)
        .ok_or_else(|| "--limit requires a positive number".into())
}

fn execute(mut arguments: Arguments) -> Result<Value, String> {
    if let Some(path) = arguments.input {
        let reader: Box<dyn Read> = if path == "-" {
            Box::new(io::stdin())
        } else {
            Box::new(fs::File::open(path).map_err(|_| "Cannot read input file")?)
        };
        let mut bytes = Vec::new();
        reader
            .take(MAX_MESSAGE + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "Cannot read input")?;
        if bytes.len() as u64 > MAX_MESSAGE {
            return Err("Input exceeds 1 MiB".into());
        }
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|_| "Input must be valid JSON")?;
        if !value.is_object() {
            return Err("Input must be a JSON object".into());
        }
        arguments.params.insert("input".into(), value);
    }
    let profile = if arguments.local {
        "com.worktreemanager.dev.local"
    } else {
        "com.worktreemanager.dev"
    };
    let mut stream = UnixStream::connect(socket_path(profile))
        .map_err(|_| "WorktreeManager is not running for this profile. Open the app first.")?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|_| "Cannot configure connection")?;
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .map_err(|_| "Cannot configure connection")?;
    let id = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let request = Request {
        id: id.clone(),
        version: VERSION,
        method: arguments.method,
        params: Value::Object(arguments.params),
    };
    let bytes = serde_json::to_vec(&request).map_err(|_| "Cannot encode request")?;
    if bytes.len() as u64 >= MAX_MESSAGE {
        return Err("Request exceeds 1 MiB".into());
    }
    stream
        .write_all(&bytes)
        .and_then(|_| stream.write_all(b"\n"))
        .map_err(|_| "Cannot send request")?;
    let mut reader = BufReader::new(stream);
    loop {
        let response = read_message(&mut reader)?;
        if response["id"] != id || response["version"] != VERSION {
            return Err("Unexpected response ID or protocol version".into());
        }
        if let Some(message) = response["progress"].as_str() {
            eprintln!("{message}");
        } else {
            return Ok(response);
        }
    }
}

fn application_command(executable: &Path) -> std::process::Command {
    #[cfg(target_os = "macos")]
    if let Some(contents) = executable.parent().and_then(Path::parent) {
        if contents.file_name().is_some_and(|name| name == "Contents") {
            if let Some(bundle) = contents
                .parent()
                .filter(|path| path.extension().is_some_and(|extension| extension == "app"))
            {
                let mut command = std::process::Command::new("/usr/bin/open");
                command.arg("-a").arg(bundle);
                return command;
            }
        }
    }
    std::process::Command::new(executable)
}

fn open_application() -> Result<(), String> {
    let executable = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|_| "Cannot locate WorktreeManager.")?;
    let mut command = application_command(&executable);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if command.get_program() == "/usr/bin/open" {
        let status = command
            .status()
            .map_err(|_| "Could not open WorktreeManager.")?;
        if !status.success() {
            return Err("Could not open WorktreeManager.".into());
        }
    } else {
        command
            .spawn()
            .map_err(|_| "Could not start WorktreeManager.")?;
    }
    Ok(())
}

fn run_cli(
    executable: &str,
    mut args: Vec<String>,
    open: impl FnOnce() -> Result<(), String>,
) -> Option<i32> {
    if let shim @ Some(_) = doppler::run_shim_if_invoked(executable, &args) {
        return shim;
    }
    #[cfg(debug_assertions)]
    if let replay @ Some(_) =
        crate::commands::agents::replay::run_if_invoked(&args, std::io::stdin, std::io::stdout)
    {
        return replay;
    }
    // `file_stem` so `wtm.exe` counts on Windows.
    let cli = Path::new(executable)
        .file_stem()
        .is_some_and(|name| name == "wtm");
    if args.first().is_some_and(|arg| arg == "--cli") {
        args.remove(0);
    } else if !cli {
        return None;
    }
    if args.is_empty() {
        return Some(match open() {
            Ok(()) => 0,
            Err(error) => {
                println!("{}", failure("launch_failed", &error));
                1
            }
        });
    }
    if let Some(code) = lease::client::run_if_requested(&args, |local| {
        UnixStream::connect(socket_path(if local {
            "com.worktreemanager.dev.local"
        } else {
            "com.worktreemanager.dev"
        }))
    }) {
        return Some(code);
    }
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{HELP}");
        return Some(0);
    }
    if args == ["--version"] {
        println!("wtm {} (protocol {VERSION})", env!("CARGO_PKG_VERSION"));
        return Some(0);
    }
    let arguments = match parse(&args) {
        Ok(arguments) => with_parent_chat(arguments, |key| std::env::var(key).ok()),
        Err(error) => {
            println!("{}", failure("invalid_args", &error));
            return Some(2);
        }
    };
    if arguments.method == "agent.event" {
        report_agent_event(arguments, read_hook_payload(), &Agents::default(), execute);
        return Some(0);
    }
    match execute(arguments) {
        Ok(response) => {
            let success = response["ok"] == true;
            println!("{response}");
            Some(if success { 0 } else { 1 })
        }
        Err(error) => {
            println!("{}", failure("client_error", &error));
            Some(1)
        }
    }
}

fn read_hook_payload() -> Value {
    if io::stdin().is_terminal() {
        return Value::Null;
    }
    let mut bytes = Vec::new();
    let _ = io::stdin().take(MAX_MESSAGE).read_to_end(&mut bytes);
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

fn agent_event_cwd(payload: &Value) -> Option<String> {
    if payload["stop_hook_active"] == true
        || payload["agent_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
        || matches!(
            payload["hook_event_name"].as_str(),
            Some("SubagentStart" | "SubagentStop")
        )
    {
        return None;
    }
    payload["cwd"].as_str().map(str::to_owned).or_else(|| {
        std::env::current_dir()
            .ok()
            .map(|dir| dir.to_string_lossy().into_owned())
    })
}

/// Which hook fired, where it matters: a submitted prompt answers any pending question, a
/// permission request waits for an approval rather than an answer, Codex's
/// `request_user_input_async` asks without blocking, so its turn still ends with `Stop`, a turn
/// can stop on the usage limit, or leave background work that may wake the agent later.
fn agent_event_kind(payload: &Value) -> Map<String, Value> {
    let mut kind = Map::new();
    match payload["hook_event_name"].as_str() {
        Some("Stop") if !subagent_running(payload) && background_pending(payload) => {
            kind.insert("background".into(), json!(true));
        }
        Some("StopFailure") if payload["error"] == "rate_limit" => {
            kind.insert("limited".into(), json!(true));
        }
        Some("UserPromptSubmit") => {
            kind.insert("prompt".into(), json!(true));
        }
        Some("PermissionRequest") => {
            kind.insert("approval".into(), json!(true));
        }
        Some("Notification") if payload["notification_type"] == "permission_prompt" => {
            kind.insert("approval".into(), json!(true));
        }
        Some("PreToolUse")
            if payload["tool_name"]
                .as_str()
                .is_some_and(|tool| tool.ends_with("request_user_input_async")) =>
        {
            kind.insert("asyncQuestion".into(), json!(true));
        }
        _ => {}
    }
    kind
}

fn background_tasks(payload: &Value) -> impl Iterator<Item = &Value> {
    payload["background_tasks"].as_array().into_iter().flatten()
}

fn subagent_running(payload: &Value) -> bool {
    background_tasks(payload).any(|task| task["type"] == "subagent" && task["status"] == "running")
}

/// Background commands, monitors or scheduled wakeups may wake the agent later, or never, as a
/// server does; either way the turn's work is not finished.
fn background_pending(payload: &Value) -> bool {
    let scheduled = payload["session_crons"]
        .as_array()
        .is_some_and(|crons| !crons.is_empty());
    scheduled
        || background_tasks(payload).any(|task| {
            task["type"] != "subagent"
                && matches!(task["status"].as_str(), Some("running" | "pending"))
        })
}

/// Claude fires `Stop` while background work still runs, and again once subagents report back or
/// a command wakes it, so the turn only counts as done when nothing is left in flight.
fn agent_event_state(requested: &str, payload: &Value) -> String {
    if requested == "done" && (subagent_running(payload) || background_pending(payload)) {
        "working".into()
    } else {
        requested.into()
    }
}

/// A subagent launched from the owner's chat names that chat's tab, which its chat exports;
/// terminals keep the surface they report as, so a tab inherited from elsewhere is ignored.
fn with_parent_chat(mut arguments: Arguments, env: impl Fn(&str) -> Option<String>) -> Arguments {
    if arguments.method != "task.chat" || arguments.params.get("subagent") != Some(&json!(true)) {
        return arguments;
    }
    let exported = |key| env(key).filter(|value| !value.is_empty());
    if exported(agent_alerts::SURFACE_ENV).as_deref() != Some("chat") {
        return arguments;
    }
    let parent = (
        exported(agent_alerts::TASK_ENV),
        exported(agent_alerts::CHAT_AGENT_ENV),
        exported(agent_alerts::CHAT_TAB_ENV),
    );
    if let (Some(task_id), Some(agent), Some(tab)) = parent {
        let parent = json!({ "taskId": task_id, "agent": agent, "tab": tab });
        arguments.params.insert("parent".into(), parent);
    }
    arguments
}

/// Embedded sessions export their task and surface; external ones are matched by cwd. `at`
/// orders events, since asynchronous hooks can be delivered out of order.
fn agent_event_origin(env: impl Fn(&str) -> Option<String>) -> Map<String, Value> {
    let mut origin = Map::new();
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    origin.insert("at".into(), json!(at));
    let task = env(agent_alerts::TASK_ENV).filter(|value| !value.is_empty());
    let surface = env(agent_alerts::SURFACE_ENV)
        .filter(|value| ["chat", "terminal", "editor"].contains(&value.as_str()));
    if let (Some(task), Some(surface)) = (task, surface) {
        origin.insert("taskId".into(), json!(task));
        origin.insert("surface".into(), json!(surface));
    }
    origin
}

fn report_agent_event(
    mut arguments: Arguments,
    payload: Value,
    agents: &Agents,
    deliver: impl FnOnce(Arguments) -> Result<Value, String>,
) {
    let origin = agent_event_origin(|key| std::env::var(key).ok());
    let Some(cwd) = agent_event_cwd(&payload) else {
        return;
    };
    let agent = arguments.params["agent"].as_str().unwrap_or_default();
    if agents
        .get(agent)
        .is_ok_and(|adapter| adapter.unattended_hook(&payload, Path::new(&cwd)))
    {
        return;
    }
    let state = agent_event_state(
        arguments.params["state"].as_str().unwrap_or_default(),
        &payload,
    );
    arguments.params.insert("state".into(), json!(state));
    arguments.params.insert("cwd".into(), json!(cwd));
    arguments.params.extend(origin);
    arguments.params.extend(agent_event_kind(&payload));
    let _ = deliver(arguments);
}

pub fn run_if_requested() -> Option<i32> {
    let mut args = std::env::args();
    let executable = args.next().unwrap_or_default();
    run_cli(&executable, args.collect(), open_application)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::agents::{claude::Claude, codex::Codex};

    fn unconfigured_agents() -> Agents {
        Agents::new(Claude::new("claude", None), Codex::new("codex", None, None))
    }

    fn args(input: &str) -> Vec<String> {
        input.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn doppler_named_launches_run_as_the_doppler_shim() {
        let code = run_cli("/shims/doppler", args("--version"), || Err("opened".into()));
        assert!(matches!(code, Some(0 | 127)));
    }

    #[cfg(debug_assertions)]
    #[test]
    fn replay_agent_launches_run_the_replay_before_the_cli() {
        let opened = || Err("opened".into());
        let code = run_cli(
            "/build/worktree-manager",
            args("--replay-agent /x.jsonl"),
            opened,
        );
        assert_eq!(code, Some(1));
    }

    #[test]
    fn bare_wtm_and_development_alias_open_the_app() {
        let mut launches = 0;
        assert_eq!(
            run_cli("/opt/homebrew/bin/wtm", vec![], || {
                launches += 1;
                Ok(())
            }),
            Some(0)
        );
        assert_eq!(
            run_cli("/build/worktree-manager", args("--cli"), || {
                launches += 1;
                Ok(())
            }),
            Some(0)
        );
        assert_eq!(launches, 2);
        assert_eq!(
            run_cli("wtm", vec![], || Err("launch failed".into())),
            Some(1)
        );
    }

    #[test]
    fn lease_commands_connect_to_the_selected_profile() {
        let code = |input| run_cli("wtm", args(input), || panic!("unexpected launch"));
        for input in ["lease status", "--local lease status"] {
            assert!(matches!(code(input), Some(0 | 1)), "{input}");
        }
        assert_eq!(code("lease run -- --help"), Some(2));
    }

    #[test]
    fn help_and_normal_app_start_do_not_launch_another_process() {
        assert_eq!(
            run_cli("wtm", args("--help"), || panic!("unexpected launch")),
            Some(0)
        );
        assert_eq!(
            run_cli("wtm", args("--version"), || panic!("unexpected launch")),
            Some(0)
        );
        assert_eq!(
            run_cli("/build/worktree-manager", vec![], || panic!(
                "unexpected launch"
            )),
            None
        );
        assert_eq!(
            run_cli("wtm", args("--local"), || panic!("unexpected launch")),
            Some(2)
        );
    }

    #[test]
    fn development_launch_uses_the_same_binary_without_cli_arguments() {
        let command = application_command(Path::new("/build/worktree-manager"));
        assert_eq!(command.get_program(), "/build/worktree-manager");
        assert_eq!(command.get_args().count(), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bundled_launch_uses_launch_services_to_open_or_activate_the_exact_app() {
        let command = application_command(Path::new(
            "/Custom Apps/WorktreeManager.app/Contents/MacOS/worktree-manager",
        ));
        assert_eq!(command.get_program(), "/usr/bin/open");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["-a", "/Custom Apps/WorktreeManager.app"]
        );
    }
    #[test]
    fn parses_link_issue_and_requires_the_issue() {
        let parsed = parse(&args("--local task link-issue t1 --issue WOR-123")).unwrap();
        assert!(parsed.local);
        assert_eq!(parsed.method, "task.link-issue");
        assert_eq!(parsed.params["id"], "t1");
        assert_eq!(parsed.params["issue"], "WOR-123");
        for invalid in [
            "task link-issue t1",
            "task link-issue --issue WOR-123",
            "task link-issue t1 --issue",
            "task get t1 --issue WOR-123",
            "task link-issue t1 --issue A --issue B",
            "task link-issue t1 --issue A --input -",
        ] {
            assert!(parse(&args(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn parses_linear_issue_operations() {
        let created = parse(&args("linear issue-create --input -")).unwrap();
        assert_eq!(created.method, "linear.issue-create");
        assert_eq!(created.input.as_deref(), Some("-"));
        let started = parse(&args("linear issue-start WOR-1 --workspace w1")).unwrap();
        assert_eq!(started.method, "linear.issue-start");
        assert_eq!(
            Value::Object(started.params),
            json!({ "issue": "WOR-1", "workspaceId": "w1" })
        );
        for invalid in [
            "linear issue-create",
            "linear issue-start WOR-1",
            "linear issue-start --workspace w1",
            "linear issue-state WOR-1",
        ] {
            assert!(parse(&args(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn skip_teardown_requires_deleting_worktrees() {
        let parsed = parse(&args("task delete t1 --delete-worktrees --skip-teardown")).unwrap();
        assert_eq!(parsed.params["skipTeardown"], true);
        for invalid in [
            "task delete t1 --keep-worktrees --skip-teardown",
            "workspace delete w1 --skip-teardown",
            "task list --skip-teardown",
        ] {
            assert!(parse(&args(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn parses_agent_events_and_rejects_unknown_states() {
        let parsed = parse(&args("--local agent event done --agent codex")).unwrap();
        assert_eq!(parsed.method, "agent.event");
        assert_eq!(parsed.params["state"], "done");
        assert_eq!(parsed.params["agent"], "codex");
        assert!(!parsed.params.contains_key("id"));
        for invalid in [
            "agent event done",
            "agent event idle --agent claude",
            "agent event done --agent cursor",
            "agent event --agent claude",
        ] {
            assert!(parse(&args(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn agent_event_origin_needs_both_task_and_a_known_surface() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| value.to_string())
            }
        };
        let origin = agent_event_origin(env(&[("WTM_TASK_ID", "t1"), ("WTM_SURFACE", "editor")]));
        assert_eq!(origin["taskId"], "t1");
        assert_eq!(origin["surface"], "editor");
        assert!(origin["at"].as_u64().unwrap() > 0);
        for pairs in [
            &[("WTM_TASK_ID", "t1")][..],
            &[("WTM_TASK_ID", "t1"), ("WTM_SURFACE", "cursor")][..],
            &[("WTM_TASK_ID", ""), ("WTM_SURFACE", "chat")][..],
        ] {
            let origin = agent_event_origin(env(pairs));
            assert!(!origin.contains_key("taskId") && !origin.contains_key("surface"));
        }
    }

    #[test]
    fn agent_event_kind_flags_prompts_approvals_and_async_questions() {
        assert_eq!(
            agent_event_kind(&json!({ "hook_event_name": "UserPromptSubmit" }))["prompt"],
            true
        );
        assert_eq!(
            agent_event_kind(&json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "request_user_input_async"
            }))["asyncQuestion"],
            true
        );
        for payload in [
            json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash" }),
            json!({ "hook_event_name": "Notification", "notification_type": "permission_prompt" }),
        ] {
            assert_eq!(agent_event_kind(&payload)["approval"], true, "{payload}");
        }
        for payload in [
            json!({ "hook_event_name": "Notification", "notification_type": "elicitation_dialog" }),
            json!({ "hook_event_name": "PreToolUse", "tool_name": "request_user_input" }),
            json!({ "hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion" }),
            json!({ "hook_event_name": "Stop" }),
            json!({ "hook_event_name": "StopFailure", "error": "billing_error" }),
            Value::Null,
        ] {
            assert!(agent_event_kind(&payload).is_empty(), "{payload}");
        }
    }

    #[test]
    fn a_stop_on_the_usage_limit_is_limited() {
        let payload = json!({ "hook_event_name": "StopFailure", "error": "rate_limit" });
        assert_eq!(agent_event_kind(&payload)["limited"], true);
        assert_eq!(agent_event_state("done", &payload), "done");
    }

    #[test]
    fn stop_with_background_work_keeps_the_agent_working_in_the_background() {
        let shell = json!({ "hook_event_name": "Stop", "background_tasks": [
            { "id": "b1", "type": "shell", "status": "running" }
        ] });
        let scheduled = json!({ "hook_event_name": "Stop", "session_crons": [{ "id": "c1" }] });
        for payload in [&shell, &scheduled] {
            assert_eq!(agent_event_state("done", payload), "working", "{payload}");
            assert_eq!(agent_event_kind(payload)["background"], true, "{payload}");
        }
        let with_subagent = json!({ "hook_event_name": "Stop", "background_tasks": [
            { "id": "b1", "type": "shell", "status": "running" },
            { "id": "a1", "type": "subagent", "status": "running" }
        ] });
        assert!(agent_event_kind(&with_subagent).is_empty());
        let finished = json!({ "hook_event_name": "Stop", "session_crons": [], "background_tasks": [
            { "id": "b1", "type": "shell", "status": "completed" }
        ] });
        assert_eq!(agent_event_state("done", &finished), "done");
        assert!(agent_event_kind(&finished).is_empty());
    }

    #[test]
    fn stop_with_running_subagents_keeps_the_agent_working() {
        let running = json!({ "background_tasks": [
            { "id": "a1", "type": "subagent", "status": "running" }
        ] });
        assert_eq!(agent_event_state("done", &running), "working");
        assert_eq!(agent_event_state("waiting", &running), "waiting");
        for payload in [
            json!({ "background_tasks": [] }),
            json!({ "background_tasks": [{ "type": "subagent", "status": "completed" }] }),
            json!({ "background_tasks": [{ "type": "shell", "status": "completed" }] }),
            Value::Null,
        ] {
            assert_eq!(agent_event_state("done", &payload), "done", "{payload}");
        }
    }

    #[test]
    fn agent_event_cwd_comes_from_the_hook_payload() {
        assert_eq!(
            agent_event_cwd(&json!({ "cwd": "/wt/repo/task" })).as_deref(),
            Some("/wt/repo/task")
        );
        assert!(agent_event_cwd(&json!({ "cwd": "/wt", "stop_hook_active": true })).is_none());
        assert!(agent_event_cwd(&Value::Null).is_some());
    }

    #[test]
    fn subagent_hooks_never_reach_the_app() {
        for agent in ["codex", "claude"] {
            for (event, state) in [
                ("UserPromptSubmit", "working"),
                ("PostToolUse", "working"),
                ("PreToolUse", "waiting"),
                ("PermissionRequest", "waiting"),
                ("Stop", "done"),
                ("SubagentStart", "working"),
                ("SubagentStop", "done"),
            ] {
                let arguments =
                    parse(&args(&format!("agent event {state} --agent {agent}"))).unwrap();
                let payload = json!({
                    "cwd": "/wt/shared",
                    "session_id": "parent-session",
                    "agent_id": "child-agent",
                    "hook_event_name": event,
                    "tool_name": "request_user_input_async"
                });
                let forwarded = |_| panic!("forwarded {agent} {event}");
                report_agent_event(arguments, payload, &unconfigured_agents(), forwarded);
            }
        }
        for event in ["SubagentStart", "SubagentStop"] {
            let arguments = parse(&args("agent event done --agent codex")).unwrap();
            let payload = json!({ "hook_event_name": event });
            let forwarded = |_| panic!("forwarded {event}");
            report_agent_event(arguments, payload, &unconfigured_agents(), forwarded);
        }
    }

    #[test]
    fn agent_hook_cli_reads_stdin_and_ignores_subagents() {
        if std::env::var_os("WTM_TEST_AGENT_HOOK").is_some() {
            assert_eq!(
                run_cli(
                    "wtm",
                    args("agent event working --agent codex"),
                    open_application
                ),
                Some(0)
            );
            return;
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::tests::agent_hook_cli_reads_stdin_and_ignores_subagents",
            ])
            .env("WTM_TEST_AGENT_HOOK", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(
            br#"{"cwd":"/tmp/wtm-ignored-subagent","agent_id":"child","hook_event_name":"PostToolUse"}"#
        ).unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(0));
    }

    #[test]
    fn auto_reviewed_codex_permission_requests_never_reach_the_app() {
        let home = std::env::temp_dir().join(format!("wtm-cli-codex-{}", std::process::id()));
        fs::create_dir_all(&home).unwrap();
        fs::write(
            home.join("config.toml"),
            "approvals_reviewer = \"auto_review\"\n",
        )
        .unwrap();
        let agents = Agents::new(
            Claude::new("claude", None),
            Codex::new("codex", None, Some(home.clone())),
        );
        let payload = |event: &str| json!({ "cwd": "/wt/shared", "hook_event_name": event });

        let arguments = parse(&args("agent event waiting --agent codex")).unwrap();
        let forwarded = |_| panic!("forwarded an auto-reviewed permission request");
        report_agent_event(arguments, payload("PermissionRequest"), &agents, forwarded);
        for (agent, event, state) in [
            ("codex", "Stop", "done"),
            ("claude", "PermissionRequest", "waiting"),
        ] {
            let arguments = parse(&args(&format!("agent event {state} --agent {agent}"))).unwrap();
            let mut delivered = false;
            report_agent_event(arguments, payload(event), &agents, |_| {
                delivered = true;
                Ok(Value::Null)
            });
            assert!(delivered, "{agent} {event}");
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn main_thread_hooks_preserve_questions_and_survive_delivery_failures() {
        for agent in ["codex", "claude"] {
            for (event, state, tool) in [
                ("UserPromptSubmit", "working", ""),
                ("PostToolUse", "working", "Bash"),
                ("PreToolUse", "waiting", "request_user_input_async"),
                ("PermissionRequest", "waiting", "Bash"),
                ("Stop", "done", ""),
            ] {
                let arguments =
                    parse(&args(&format!("agent event {state} --agent {agent}"))).unwrap();
                let payload = json!({
                    "cwd": "/wt/shared",
                    "session_id": "parent-session",
                    "agent_id": null,
                    "hook_event_name": event,
                    "tool_name": tool
                });
                let mut delivered = false;
                report_agent_event(arguments, payload, &unconfigured_agents(), |arguments| {
                    delivered = true;
                    assert_eq!(arguments.params["cwd"], "/wt/shared");
                    assert_eq!(arguments.params["state"], state);
                    assert_eq!(arguments.params["agent"], agent);
                    assert_eq!(
                        arguments.params.contains_key("prompt"),
                        event == "UserPromptSubmit"
                    );
                    assert_eq!(
                        arguments.params.contains_key("asyncQuestion"),
                        tool == "request_user_input_async"
                    );
                    Err("App unavailable".into())
                });
                assert!(delivered);
            }
        }
    }

    #[test]
    fn parses_automation_reads_with_positional_names_and_paging() {
        let list = parse(&args("--local automation list")).unwrap();
        assert!(list.local);
        assert_eq!(list.method, "automation.list");
        assert!(list.params.is_empty());
        assert_eq!(
            parse(&args("automation get babysitter")).unwrap().params,
            *json!({ "name": "babysitter" }).as_object().unwrap()
        );
        assert_eq!(
            parse(&args(
                "automation runs babysitter --before 1700000000000-abcdef12 --limit 5"
            ))
            .unwrap()
            .params,
            *json!({ "name": "babysitter", "before": "1700000000000-abcdef12", "limit": 5 })
                .as_object()
                .unwrap()
        );
        let status = parse(&args("automation status babysitter 1700000000000-abcdef12")).unwrap();
        assert_eq!(status.method, "automation.status");
        assert_eq!(
            status.params,
            *json!({ "name": "babysitter", "runId": "1700000000000-abcdef12" })
                .as_object()
                .unwrap()
        );
        for invalid in [
            "automation list babysitter",
            "automation get",
            "automation get babysitter --limit 5",
            "automation runs",
            "automation runs babysitter --limit",
            "automation runs babysitter --limit 0",
            "automation runs babysitter --limit -3",
            "automation runs babysitter --limit many",
            "automation runs babysitter --before",
            "automation runs babysitter --before a --before b",
            "automation status babysitter",
            "automation status babysitter r1 extra",
            "automation status babysitter r1 --before r0",
            "automation run",
            "automation run babysitter --payload",
            "automation run babysitter --payload [1]",
            "automation run babysitter --payload {",
            "automation run babysitter --reason x",
            "automation run babysitter --payload @/missing-wtm-payload.json",
            "automation fire babysitter",
            "automation fire babysitter --key",
            "automation fire babysitter --key a --key b",
            "automation fire --key a",
            "automation fire babysitter --key a --reason x",
            "automation pause babysitter --payload {}",
            "automation resume babysitter --reason",
            "automation resume",
            "automation list --input -",
        ] {
            assert!(parse(&args(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn parses_automation_item_takeovers_and_retries() {
        let canceled = parse(&args("automation cancel r1")).unwrap();
        assert_eq!(canceled.method, "automation.cancel");
        assert_eq!(
            canceled.params,
            *json!({ "runId": "r1" }).as_object().unwrap()
        );
        let taken = parse(&args("automation take-over r1 --item unit-1")).unwrap();
        assert_eq!(taken.method, "automation.take-over");
        assert_eq!(
            taken.params,
            *json!({ "runId": "r1", "item": "unit-1" })
                .as_object()
                .unwrap()
        );
        let words = [
            "automation",
            "hand-back",
            "r1",
            "--note",
            "Use the API client",
        ];
        let handed = parse(&words.map(String::from)).unwrap();
        assert_eq!(
            handed.params,
            *json!({ "runId": "r1", "note": "Use the API client" })
                .as_object()
                .unwrap()
        );
        let retried = parse(&args(
            "automation retry r1 --definition original --from implement",
        ))
        .unwrap();
        assert_eq!(
            retried.params,
            *json!({ "runId": "r1", "definition": "original", "from": "implement" })
                .as_object()
                .unwrap()
        );
        assert_eq!(
            parse(&args("automation retry r1")).unwrap().params,
            *json!({ "runId": "r1" }).as_object().unwrap()
        );
        for invalid in [
            "automation take-over",
            "automation take-over r1 --note x",
            "automation hand-back r1 --note",
            "automation hand-back r1 --definition current",
            "automation retry r1 --definition",
            "automation retry r1 --from",
            "automation retry r1 r2",
            "automation cancel",
            "automation cancel r1 --item a",
        ] {
            assert!(parse(&args(invalid)).is_err(), "{invalid}");
        }
        assert_eq!(
            parse(&args("automation retry r1 --definition latest"))
                .err()
                .as_deref(),
            Some("--definition takes current or original")
        );
    }

    #[test]
    fn parses_automation_signals_with_a_json_payload() {
        let words = [
            "automation",
            "signal",
            "r1",
            "approve",
            r#"{"decision":"approve"}"#,
        ];
        let signal = parse(&words.map(String::from)).unwrap();
        assert_eq!(signal.method, "automation.signal");
        assert_eq!(
            signal.params,
            *json!({ "runId": "r1", "step": "approve", "payload": { "decision": "approve" } })
                .as_object()
                .unwrap()
        );
        let picked = parse(&args("automation signal r1 go {} --item unit-1")).unwrap();
        assert_eq!(picked.params["item"], "unit-1");
        for invalid in [
            "automation signal r1 go [1]",
            "automation signal r1 go",
            "automation signal r1 go {} --item",
            "automation signal r1 go {} --reason x",
        ] {
            assert!(parse(&args(invalid)).is_err(), "{invalid}");
        }
        assert_eq!(
            parse(&args("automation signal r1 go nope"))
                .err()
                .as_deref(),
            Some("The signal payload must be a JSON object")
        );
    }

    #[test]
    fn parses_automation_actions() {
        let run = parse(&args(r#"automation run babysitter --payload {"pr":7}"#)).unwrap();
        assert_eq!(run.method, "automation.run");
        assert_eq!(
            run.params,
            *json!({ "name": "babysitter", "payload": { "pr": 7 } })
                .as_object()
                .unwrap()
        );
        assert_eq!(
            parse(&args("automation run babysitter")).unwrap().params,
            *json!({ "name": "babysitter" }).as_object().unwrap()
        );
        assert_eq!(
            parse(&args("automation run babysitter --test"))
                .unwrap()
                .params,
            *json!({ "name": "babysitter", "test": true })
                .as_object()
                .unwrap()
        );
        assert_eq!(
            parse(&args("automation run babysitter --test --task t1"))
                .unwrap()
                .params,
            *json!({ "name": "babysitter", "test": true, "task": "t1" })
                .as_object()
                .unwrap()
        );
        assert_eq!(
            parse(&args("automation run babysitter --task")).err(),
            Some("--task requires a task ID".into())
        );
        assert!(parse(&args("automation get babysitter --test")).is_err());
        let reasoned = [
            "automation",
            "pause",
            "babysitter",
            "--reason",
            "on vacation",
        ];
        let pause = parse(&reasoned.map(String::from)).unwrap();
        assert_eq!(pause.method, "automation.pause");
        assert_eq!(pause.params["reason"], "on vacation");
        let fire = parse(&args(
            r#"automation fire babysitter --key pr:7 --payload {"pr":7}"#,
        ))
        .unwrap();
        assert_eq!(fire.method, "automation.fire");
        assert_eq!(
            fire.params,
            *json!({ "name": "babysitter", "key": "pr:7", "payload": { "pr": 7 } })
                .as_object()
                .unwrap()
        );
        let resume = parse(&args("automation resume babysitter")).unwrap();
        assert_eq!(resume.method, "automation.resume");
        assert_eq!(
            resume.params,
            *json!({ "name": "babysitter" }).as_object().unwrap()
        );
    }

    #[test]
    fn parses_automation_archiving() {
        let archive = parse(&args("automation archive lint-sweep")).unwrap();
        assert_eq!(archive.method, "automation.archive");
        assert_eq!(
            archive.params,
            *json!({ "name": "lint-sweep" }).as_object().unwrap()
        );
        let forced = parse(&args("automation archive lint-sweep --force")).unwrap();
        assert_eq!(forced.params["force"], true);
        let unarchive = parse(&args("automation unarchive lint-sweep")).unwrap();
        assert_eq!(unarchive.method, "automation.unarchive");
        assert!(parse(&args("automation unarchive lint-sweep --force")).is_err());
        assert!(parse(&args("automation archive")).is_err());
    }

    #[test]
    fn parses_automation_migrations() {
        let preview = parse(&args("automation migrate lint-sweep")).unwrap();
        assert_eq!(preview.method, "automation.migrate");
        assert_eq!(
            preview.params,
            *json!({ "name": "lint-sweep" }).as_object().unwrap()
        );
        let apply = parse(&args("automation migrate lint-sweep --apply")).unwrap();
        assert_eq!(apply.params["apply"], true);
        let undo = parse(&args("automation migrate lint-sweep --undo")).unwrap();
        assert_eq!(undo.params["undo"], true);
        assert!(parse(&args("automation migrate")).is_err());
        assert!(parse(&args("automation migrate lint-sweep --apply --undo")).is_err());
    }

    #[test]
    fn parses_campaign_operator_verbs_and_live_limits() {
        for verb in ["items", "next", "continuous"] {
            let parsed = parse(&args(&format!("automation {verb} lint-sweep"))).unwrap();
            assert_eq!(parsed.method, format!("automation.{verb}"));
            assert_eq!(parsed.params["name"], "lint-sweep");
        }
        let limit = parse(&args("automation limit lint-sweep max_active 3")).unwrap();
        assert_eq!(limit.method, "automation.limit");
        assert_eq!(
            limit.params,
            *json!({ "name": "lint-sweep", "limit": "max_active", "value": 3 })
                .as_object()
                .unwrap()
        );
        let reset = parse(&args("automation limit lint-sweep batch_size default")).unwrap();
        assert_eq!(reset.params["value"], Value::Null);
        for invalid in [
            "automation limit lint-sweep max_active 0",
            "automation limit lint-sweep max_active many",
            "automation limit lint-sweep pools 2",
            "automation limit lint-sweep max_active",
            "automation next",
        ] {
            assert!(parse(&args(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn parses_variables_their_values_and_their_reset() {
        let listed = parse(&args("automation variables queue")).unwrap();
        assert_eq!(listed.method, "automation.variables");
        for (line, value) in [
            ("automation set queue parallel 3", json!("3")),
            ("automation set queue parallel default", json!("default")),
            ("automation set queue parallel --default", Value::Null),
            (
                "automation set queue parallel --value --default",
                json!("--default"),
            ),
        ] {
            let set = parse(&args(line)).unwrap();
            assert_eq!(set.method, "automation.set");
            let expected = json!({ "name": "queue", "variable": "parallel", "value": value });
            assert_eq!(set.params, *expected.as_object().unwrap());
        }
        for invalid in [
            "automation variables",
            "automation set queue parallel",
            "automation set queue parallel 3 --default",
            "automation set queue parallel 3 --value 4",
            "automation set queue parallel --value 3 --default",
            "automation set queue parallel --value",
            "automation variables queue --default",
        ] {
            assert!(parse(&args(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn parses_decisions_with_their_text_and_revokes_them_by_id() {
        let decide = [
            "automation",
            "decide",
            "lint-sweep",
            "--text",
            "Never use define_method",
        ];
        let decided = parse(&decide.map(String::from)).unwrap();
        assert_eq!(decided.method, "automation.decide");
        assert_eq!(
            decided.params,
            *json!({ "name": "lint-sweep", "text": "Never use define_method" })
                .as_object()
                .unwrap()
        );
        let listed = parse(&args("automation decisions lint-sweep")).unwrap();
        assert_eq!(listed.method, "automation.decisions");
        let revoked = parse(&args("automation revoke lint-sweep 1a2b3c4d")).unwrap();
        assert_eq!(
            revoked.params,
            *json!({ "name": "lint-sweep", "id": "1a2b3c4d" })
                .as_object()
                .unwrap()
        );
        assert_eq!(
            parse(&args("automation decide lint-sweep")).err(),
            Some("Provide --text with the decision".into())
        );
        for invalid in [
            "automation decide lint-sweep --text",
            "automation decisions lint-sweep --text x",
            "automation revoke lint-sweep",
        ] {
            assert!(parse(&args(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn parses_supported_commands_and_rejects_ambiguous_deletion() {
        assert_eq!(
            parse(&args("--local task list --workspace w1"))
                .unwrap()
                .params["workspaceId"],
            "w1"
        );
        assert!(parse(&args("task update t1 --input -")).is_err());
        assert!(parse(&args("task delete t1")).is_err());
        assert!(parse(&args("task delete t1 --keep-worktrees --delete-worktrees")).is_err());
        assert!(parse(&args("task delete t1 --keep-worktrees --force")).is_err());
        assert!(parse(&args("workspace list --input -")).is_err());
        assert!(parse(&args("task get t1 --git")).is_ok());
        assert!(parse(&args("workspace update w1 --input -")).is_ok());
    }

    #[test]
    fn reads_payloads_from_files_named_with_at() {
        let path = std::env::temp_dir().join(format!("wtm-payload-{}.json", std::process::id()));
        fs::write(&path, r#"{"pr":7}"#).unwrap();
        let at_path = format!("@{}", path.display());
        let fire = [
            "automation",
            "fire",
            "babysitter",
            "--key",
            "k",
            "--payload",
            at_path.as_str(),
        ];
        let parsed = parse(&fire.map(String::from)).unwrap();
        assert_eq!(parsed.params["payload"], json!({ "pr": 7 }));
        fs::write(&path, "[7]").unwrap();
        assert_eq!(
            parse(&fire.map(String::from)).err().as_deref(),
            Some("--payload requires a JSON object")
        );
        fs::remove_file(&path).unwrap();
        assert_eq!(
            parse(&fire.map(String::from)).err(),
            Some(format!("Cannot read {}", path.display()))
        );
    }

    #[test]
    fn task_chat_template_is_opt_in() {
        let plain = "task chat t1 --agent claude --message /review-pr";
        assert_eq!(
            Value::Object(parse(&args(plain)).unwrap().params),
            json!({ "id": "t1", "agent": "claude", "message": "/review-pr" })
        );
        assert_eq!(
            Value::Object(
                parse(&args(&format!("{plain} --with-template")))
                    .unwrap()
                    .params
            ),
            json!({ "id": "t1", "agent": "claude", "message": "/review-pr", "withTemplate": true })
        );
        assert!(parse(&args(&format!("{plain} --with-template --with-template"))).is_err());
        assert!(parse(&args("task get t1 --with-template")).is_err());
    }

    #[test]
    fn task_chat_marks_a_subagent_only_when_asked() {
        let plain = "task chat t1 --agent claude --message hi";
        assert!(!parse(&args(plain)).unwrap().params.contains_key("subagent"));
        assert_eq!(
            Value::Object(parse(&args(&format!("{plain} --subagent"))).unwrap().params),
            json!({ "id": "t1", "agent": "claude", "message": "hi", "subagent": true })
        );
        assert!(parse(&args(&format!("{plain} --subagent --subagent"))).is_err());
        assert!(parse(&args("task get t1 --subagent")).is_err());
    }

    #[test]
    fn task_chat_runs_a_shell_command_with_only_a_tab() {
        assert_eq!(
            Value::Object(
                parse(&args("task chat t1 --shell pwd --tab t2"))
                    .unwrap()
                    .params
            ),
            json!({ "id": "t1", "shell": "pwd", "tab": "t2" })
        );
        assert!(parse(&args("task chat t1 --shell pwd")).is_ok());
        assert!(parse(&args("task chat t1 --shell pwd --agent claude")).is_err());
        assert!(parse(&args("task chat t1 --shell pwd --message hi")).is_err());
        assert!(parse(&args("task chat t1 --shell")).is_err());
    }

    #[test]
    fn a_subagent_names_the_chat_tab_launching_it() {
        let chat = [
            ("WTM_TASK_ID", "orchestrator"),
            ("WTM_CHAT_AGENT", "codex"),
            ("WTM_CHAT_TAB", "main"),
            ("WTM_SURFACE", "chat"),
        ];
        let parent = |line: &str, pairs: &[(&str, &str)]| {
            let env = |key: &str| {
                let found = pairs.iter().find(|(name, _)| *name == key);
                found.map(|(_, value)| value.to_string())
            };
            let arguments = with_parent_chat(parse(&args(line)).unwrap(), env);
            arguments.params.get("parent").cloned()
        };
        let subagent = "task chat t1 --agent claude --message hi --subagent";
        assert_eq!(
            parent(subagent, &chat),
            Some(json!({ "taskId": "orchestrator", "agent": "codex", "tab": "main" }))
        );
        assert_eq!(
            parent("task chat t1 --agent claude --message hi", &chat),
            None
        );
        assert_eq!(parent("task get t1", &chat), None);
        assert_eq!(parent(subagent, &[chat[0], chat[1], chat[3]]), None);
        let blank_task = [("WTM_TASK_ID", ""), chat[1], chat[2], chat[3]];
        assert_eq!(parent(subagent, &blank_task), None);
        let terminal = [chat[0], chat[1], chat[2], ("WTM_SURFACE", "terminal")];
        assert_eq!(parent(subagent, &terminal), None);
        assert_eq!(parent(subagent, &chat[..3]), None);
    }

    #[test]
    fn parses_task_chats_with_message_and_schema_files() {
        let dir = std::env::temp_dir().join(format!("wtm-cli-chat-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (prompt, schema) = (dir.join("prompt.md"), dir.join("schema.json"));
        fs::write(&prompt, "Review the PR\nand reply").unwrap();
        fs::write(&schema, r#"{"type":"object"}"#).unwrap();
        let chat = |rest: &[&str]| {
            let mut words = vec!["task", "chat", "t1", "--agent", "claude"];
            words.extend(rest);
            parse(
                &words
                    .iter()
                    .map(|word| word.to_string())
                    .collect::<Vec<_>>(),
            )
        };
        let parsed = chat(&["--message", "Look at this", "--name", "Review #12"]).unwrap();
        assert_eq!(parsed.method, "task.chat");
        assert_eq!(
            Value::Object(parsed.params),
            json!({ "id": "t1", "agent": "claude", "message": "Look at this", "name": "Review #12" })
        );
        assert_eq!(
            Value::Object(chat(&["--message", "Go on", "--tab", "a1"]).unwrap().params),
            json!({ "id": "t1", "agent": "claude", "message": "Go on", "tab": "a1" })
        );
        let (at_prompt, at_schema) = (
            format!("@{}", prompt.display()),
            schema.display().to_string(),
        );
        let options = [
            "--message",
            &at_prompt,
            "--model",
            "opus",
            "--effort",
            "high",
            "--schema",
            &at_schema,
            "--wait",
        ];
        assert_eq!(
            Value::Object(chat(&options).unwrap().params),
            json!({
                "id": "t1", "agent": "claude", "message": "Review the PR\nand reply",
                "model": "opus", "effort": "high", "schema": { "type": "object" }, "wait": true,
            })
        );
        let failures = [
            (vec!["--message"], "--message requires a text or @file"),
            (vec!["--message", " "], "--message requires a text or @file"),
            (vec!["--name"], "--name requires a value"),
            (vec!["--message", "hi", "--tab"], "--tab requires a tab ID"),
            (
                vec!["--message", "hi", "--schema"],
                "--schema requires a JSON schema file",
            ),
            (
                vec!["--message", "hi", "--schema", &at_prompt[1..]],
                "--schema requires a file with a JSON object",
            ),
            (
                vec!["--message", "hi", "--schema", &at_schema],
                "--schema requires --wait",
            ),
            (vec!["--wait"], "Provide --agent and --message"),
            (
                vec!["--message", "hi", "--name", "a", "--name", "b"],
                "Unknown, duplicated or conflicting option; see --help",
            ),
        ];
        for (rest, error) in failures {
            assert_eq!(chat(&rest).err().as_deref(), Some(error), "{rest:?}");
        }
        assert_eq!(
            parse(&args("task chat t1 --message hi")).err().as_deref(),
            Some("Provide --agent and --message")
        );
        assert!(parse(&args("task get t1 --message hi")).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_task_tab_listing_and_closing() {
        let tabs = parse(&args("task tabs t1")).unwrap();
        assert_eq!(tabs.method, "task.tabs");
        assert_eq!(Value::Object(tabs.params), json!({ "id": "t1" }));
        let close = parse(&args("task tab-close t1 a1")).unwrap();
        assert_eq!(close.method, "task.tab-close");
        assert_eq!(
            Value::Object(close.params),
            json!({ "id": "t1", "tab": "a1" })
        );
        assert!(parse(&args("task tab-close t1")).is_err());
        assert!(parse(&args("task tabs t1 --tab a1")).is_err());
    }

    #[test]
    fn parses_task_conversation_reading_with_its_agent() {
        let read = parse(&args("task conversation t1 c1 --agent codex")).unwrap();
        assert_eq!(read.method, "task.conversation");
        assert_eq!(
            Value::Object(read.params),
            json!({ "id": "t1", "conversation": "c1", "agent": "codex" })
        );
        assert_eq!(
            Value::Object(parse(&args("task conversation t1 c1")).unwrap().params),
            json!({ "id": "t1", "conversation": "c1" })
        );
        assert!(parse(&args("task conversation t1 --agent codex")).is_err());
    }

    #[test]
    fn parses_task_attention_listing_and_rotation() {
        let list = parse(&args("task attention")).unwrap();
        assert_eq!(list.method, "task.attention");
        assert_eq!(Value::Object(list.params), json!({}));
        for (flag, direction) in [("--next", "next"), ("--previous", "previous")] {
            let rotate = parse(&args(&format!("task attention {flag}"))).unwrap();
            assert_eq!(
                Value::Object(rotate.params),
                json!({ "direction": direction })
            );
        }
        assert!(parse(&args("task attention --next --previous")).is_err());
        assert!(parse(&args("task attention t1")).is_err());
        assert!(parse(&args("task get t1 --next")).is_err());
    }

    #[test]
    fn parses_task_and_workspace_list_actions() {
        for (command, method, params) in [
            (
                "workspace select w1",
                "workspace.select",
                json!({ "id": "w1" }),
            ),
            (
                "workspace reorder w1 --to w2",
                "workspace.reorder",
                json!({ "id": "w1", "to": "w2" }),
            ),
            ("task open t1", "task.open", json!({ "id": "t1" })),
            (
                "task browse t1 http://localhost:3000/",
                "task.browse",
                json!({ "id": "t1", "url": "http://localhost:3000/" }),
            ),
            ("task pin t1", "task.pin", json!({ "id": "t1" })),
            ("task unpin t1", "task.unpin", json!({ "id": "t1" })),
            (
                "task reorder t1 --to t2",
                "task.reorder",
                json!({ "id": "t1", "to": "t2" }),
            ),
            (
                "task snooze t1 --until tomorrow",
                "task.snooze",
                json!({ "id": "t1", "until": "tomorrow" }),
            ),
            ("task unsnooze t1", "task.unsnooze", json!({ "id": "t1" })),
            (
                "task move t1 finished",
                "task.move",
                json!({ "id": "t1", "section": "finished" }),
            ),
            (
                "task auto-finish t1 off",
                "task.auto-finish",
                json!({ "id": "t1", "state": "off" }),
            ),
            (
                "task rename t1 --title Title",
                "task.rename",
                json!({ "id": "t1", "title": "Title" }),
            ),
            (
                "task pr-ready t1 --pr https://github.com/org/repo/pull/1",
                "task.pr-ready",
                json!({ "id": "t1", "pr": "https://github.com/org/repo/pull/1" }),
            ),
            ("task note t1", "task.note", json!({ "id": "t1" })),
            ("task setup t1", "task.setup", json!({ "id": "t1" })),
            (
                "task setup-retry t1 --repo r1 --detected",
                "task.setup-retry",
                json!({ "id": "t1", "repo": "r1", "detected": true }),
            ),
            (
                "task setup-stop t1",
                "task.setup-stop",
                json!({ "id": "t1" }),
            ),
            (
                "task start t1 --repo r1 --variant Web",
                "task.start",
                json!({ "id": "t1", "repo": "r1", "variant": "Web" }),
            ),
            (
                "task start-status t1",
                "task.start-status",
                json!({ "id": "t1" }),
            ),
            (
                "task start-stop t1",
                "task.start-stop",
                json!({ "id": "t1" }),
            ),
        ] {
            let parsed = parse(&args(command)).unwrap();
            assert_eq!(parsed.method, method);
            assert_eq!(Value::Object(parsed.params), params, "{command}");
        }
    }

    #[test]
    fn rejects_incomplete_task_and_workspace_list_actions() {
        for invalid in [
            "workspace reorder w1",
            "task pin",
            "task pin t1 --to t2",
            "task reorder t1",
            "task snooze t1",
            "task snooze t1 --until",
            "task move t1",
            "task move t1 snoozed",
            "task auto-finish t1 maybe",
            "task rename t1",
            "task pr-ready t1",
            "task setup t1 --detected",
        ] {
            assert!(parse(&args(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn parses_conversation_inbox_and_settings_actions() {
        for (command, method, params) in [
            (
                "task conversations t1",
                "task.conversations",
                json!({ "id": "t1" }),
            ),
            (
                "task conversation-rename t1 c1 --title Title",
                "task.conversation-rename",
                json!({ "id": "t1", "conversation": "c1", "title": "Title" }),
            ),
            (
                "task conversation-archive t1 c1",
                "task.conversation-archive",
                json!({ "id": "t1", "conversation": "c1" }),
            ),
            (
                "task messages t1 --tab tab-2",
                "task.messages",
                json!({ "id": "t1", "tab": "tab-2" }),
            ),
            (
                "task rewind t1 m1 both --confirm token",
                "task.rewind",
                json!({ "id": "t1", "message": "m1", "action": "both", "confirm": "token" }),
            ),
            ("usage task t1", "usage.task", json!({ "id": "t1" })),
            (
                "usage issue WOR-1",
                "usage.issue",
                json!({ "issue": "WOR-1" }),
            ),
            (
                "usage run babysitter r1",
                "usage.run",
                json!({ "name": "babysitter", "runId": "r1" }),
            ),
            (
                "automation inbox --archived",
                "automation.inbox",
                json!({ "archived": true }),
            ),
            (
                "automation inbox-read k1",
                "automation.inbox-read",
                json!({ "key": "k1" }),
            ),
            (
                "automation inbox-unarchive k1",
                "automation.inbox-unarchive",
                json!({ "key": "k1" }),
            ),
            (
                "automation inbox-read-all",
                "automation.inbox-read-all",
                json!({}),
            ),
            ("settings list", "settings.list", json!({})),
            (
                "settings get theme",
                "settings.get",
                json!({ "key": "theme" }),
            ),
            (
                "settings set shortcuts null --reassign",
                "settings.set",
                json!({ "key": "shortcuts", "value": "null", "reassign": true }),
            ),
        ] {
            let parsed = parse(&args(command)).unwrap();
            assert_eq!(parsed.method, method);
            assert_eq!(Value::Object(parsed.params), params, "{command}");
        }
    }

    #[test]
    fn rejects_incomplete_conversation_inbox_and_settings_actions() {
        for invalid in [
            "task conversation-rename t1 c1",
            "task conversation-archive t1",
            "task rewind t1 m1",
            "task rewind t1 m1 files",
            "automation inbox-read",
            "automation inbox-read-all k1",
            "settings get",
            "settings set theme",
            "settings set theme @/missing/file",
            "settings get theme --reassign",
        ] {
            assert!(parse(&args(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn a_setting_value_can_come_from_a_file() {
        let path = std::env::temp_dir().join(format!("wtm-cli-setting-{}.txt", std::process::id()));
        fs::write(&path, "Work on {issue.identifier}").unwrap();
        let value = format!("@{}", path.display());
        let command = ["settings", "set", "firstPromptTemplate", &value].map(String::from);
        let parsed = parse(&command);
        fs::remove_file(&path).unwrap();
        assert_eq!(
            parsed.unwrap().params["value"],
            "Work on {issue.identifier}"
        );
    }
}
