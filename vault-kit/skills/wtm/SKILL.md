---
name: wtm
description: Use WorktreeManager (the `wtm` CLI) for every worktree, branch-per-task and parallel-work need instead of git worktree add, EnterWorktree or hand-made folders. Use when about to create a worktree or branch, switch branches in a main checkout, work on something in parallel, or when the user mentions WorktreeManager, WTM, tasks or workspaces.
---

# WorktreeManager

WorktreeManager (WTM) owns worktrees. A **workspace** groups peer repositories; a **task** is one branch with one worktree per participating repository, optionally linked to a Linear issue, with a task log in the user's vault. The app only knows what goes through it, so worktrees made elsewhere are invisible to it and leak on deletion.

## Prefer WTM over ad hoc worktrees

| Instead of | Do |
| --- | --- |
| `git worktree add`, `EnterWorktree`, sibling clones | Propose a task and create it with `wtm task create` once the user agrees (see `wtm-start-task`). |
| `git checkout -b` in the main checkout to start new work | Same: a task keeps the main checkout untouched. |
| `git worktree remove`, `rm -rf` on a worktree | `wtm task delete` (see `wtm-finish-task`). |
| Guessing paths of other repositories' worktrees | Read `members[].path` from `wtm task get <id>`. |

Never create, move or delete worktrees behind the app's back. If `wtm` is missing or the app is closed, ask the user to open WorktreeManager or create the task in the app.

## CLI

`wtm --help` is the reference and works without the app. Every other command needs the app running and prints JSON on stdout (`{"ok":true,"data":…,"warnings":[]}`), progress on stderr. Exit 0 = success, 1 = operation or connection failure, 2 = invalid arguments.

```bash
wtm workspace list                       # workspaces with their repositories and IDs
wtm task list [--workspace <id>]         # tasks with branch, issue, member paths and shelvedAt/snoozedUntil when set
wtm task get <id> --git                  # plus ahead/behind/dirty per member repository
wtm task create --input task.json        # or --input - for stdin
wtm linear issue-create --input issue.json   # {"workspaceId","id","team","title","description"?}; id is a new UUID, and repeating it after a failure returns the same issue
wtm linear issue-start WOR-123 --workspace <id>   # move it to In Progress if it has not started
wtm task link-issue <id> --issue WOR-123
wtm task open <id>                       # show the task in the app
wtm task browse <id> <url>               # show the task with a web page, such as its dev server, in its browser panel (the default browser if it opens in an external editor)
wtm task pin|unpin <id>
wtm task reorder <id> --to <task_id>     # move a pinned task to another pinned task's place
wtm task snooze <id> --until tomorrow|next-week|<date>   # wtm task unsnooze <id> undoes it
wtm task move <id> finished|active       # move to Finished or back; keeps the worktrees
wtm task auto-finish <id> on|off         # whether it may move to Finished automatically
wtm task rename <id> --title <text>      # renames its Linear issue
wtm task pr-ready <id> --pr <url>        # mark a draft PR of its Linear issue ready for review
wtm task note <id>                       # path of the task note, created if missing
wtm task setup <id>                      # setup steps per repository and those waiting for review in the app
wtm task setup-retry <id> [--repo <id>] [--detected]   # wtm task setup-stop <id> stops a running script
wtm task start <id> [--repo <id>] [--variant <name>]        # run the repository's start script (dev server); start-status <id> lists them, start-stop <id> stops one
wtm task conversations <id>              # its agents' conversations: id, agent, title, open tab
wtm task conversation-rename <id> <conversation> --title <text>
wtm task conversation-archive <id> <conversation>        # only one that is not open
wtm task messages <id> [--tab <tab>]     # the user's messages in a tab's open chat
wtm task rewind <id> <message> conversation|code|both [--tab <tab>] [--confirm <token>]   # code and both print the files and the token first
wtm usage task <id>                      # tokens per model, cache savings and estimated API cost; also usage issue <WOR-123>, usage run <automation> <run_id>
wtm settings list                        # every setting: key, value, what it accepts
wtm settings set <key> <value|@file>     # objects are JSON and change only the fields given; wtm settings get <key>
wtm workspace select <id>                # show its tasks in the app
wtm workspace reorder <id> --to <workspace_id>
wtm task chat <id> --agent claude --message @prompt.md [--name <n>] [--tab <tab>] [--with-template] [--wait] [--subagent]   # main tab if unused, else a new tab, or continue --tab (resumes its conversation, reopening it if closed)
wtm task tabs <id>                       # open chat tabs: id, agent, conversation, launchedBy
wtm task chat <id> --shell <cmd> [--tab <tab>]   # run a command in the tab's open chat (main by default) as !<cmd> in its composer; its agent reads the output with the next message
wtm task tab-close <id> <tab>            # close a tab; its conversation stays in Conversations
wtm task conversation <id> <conversation> [--agent <agent>]   # read a task's conversation as a digest; wtm://conversation/<id>/<conversation> links in a message name one
wtm task attention [--next|--previous]  # tasks needing attention with their reason; --next/--previous opens one in the app
wtm task delete <id> --keep-worktrees|--delete-worktrees [--force] [--skip-teardown]
wtm automation list                      # automations with their definition, errors and warnings
wtm automation get <name>                # the same for one, with its state and why it is paused
wtm automation runs <name> [--before <run_id>] [--limit <n>]   # newest first; page with next_before
wtm automation status <name> <run_id>    # one run: status, items and step attempts
```

Task input: `{"workspaceId":"…","branchName":"…","repoIds":["…"],"linearIssue":{"id":"<uuid>","identifier":"WOR-80","title":"…"}}`. Omit `repoIds` to include every repository. With `linearIssue`, pass Linear's exact `branchName`; an issue not started yet moves to In Progress as in the app, unless you add `"startIssue":false`.

`wtm task chat` sends `--message` without a prefix by default. Include the context the agent needs in the message, or pass `--with-template` to prepend the user's configured first-prompt template. Add that flag to callers that relied on the previous default. With `--tab`, the template is never prepended, even with `--with-template`. Manual UI chats still prefill the composer.

Pass `--subagent` when you launch the chat from a task's chat to work for you, such as an orchestrator starting one session per task: your chat shows each launched chat as a subagent, however the command ran (chained, in the background or with its output redirected), with its live status and a way to open it, and the new conversation links back to your chat. Continuing a tab with `--tab` links nothing new.

## Find the current task

Match `git rev-parse --show-toplevel` against `members[].path` in `wtm task list`. No match means the session is outside a WTM task.

## Safety rules

- Create, change, link and delete only when the user asked for it or agreed to a proposal. Reads are always fine.
- Never retry a mutation automatically after a disconnect or timeout: an accepted operation can still finish. Re-read `wtm task list` first.
- `--force` discards uncommitted files; use it only when the user explicitly wants to lose local changes.
- Deleting keeps Git branches and archives notes. Report `warnings` to the user; they are not failures.
- The CLI never accepts or returns Linear credentials; never ask for them.
