# Working on WorktreeManager

WorktreeManager is a desktop app for macOS and Windows for managing Git worktrees and Linear issues. It groups repositories into workspaces, creates tasks spanning one or more repositories, and opens them in external editors or embedded editor and AI agent sessions. Built with Tauri 2, Rust, React and TypeScript.

Keep changes small and follow nearby patterns. Prioritize user data, consistent task lifecycles, then UI convenience.

## Where things belong

- A workspace groups peer repositories; a task has one worktree per participating repository. Preserve multi-repo behavior even when working on a single-repo flow.
- Every UI feature has a counterpart outside the UI, so agents and scripts can do the same: actions through the `wtm` CLI, settings through the app's settings mechanism (a `wtm` command or an editable settings file, whichever fits).
- UI components and hooks coordinate presentation; shared mutations go through [Operations](src/services/operations.ts) so the UI and CLI keep the same validation, serialization and persistence behavior. Native Git, filesystem and process work belongs in [Rust commands](src-tauri/src/commands/).
- Automations live in [their own crate](src-tauri/crates/automations/src/lib.rs), Tauri commands included. It depends on the base crate and never on the app, which injects what automations need from it: the agent catalog, sessions, operations, lease pools and secrets.
- Chat, the agent adapters and token usage live in [their own crate](src-tauri/crates/chat/src/lib.rs), Tauri commands included. It depends on the base crate and never on automations or the app; what joins it with automations stays in the app.
- What automations and chat share lives in the [base crate](src-tauri/crates/base/src/lib.rs), which depends on neither the app nor Tauri. The app re-exports the modules of the three crates under their `commands::` paths; the Tauri commands and managed state around the base crate stay in the app.
- Keep task presentation, generic terminal transport and agent launch/resume logic separate. Agent-specific behavior belongs in [agents](src-tauri/crates/chat/src/agents/).
- Every agent feature covers all supported agents (Claude Code, Codex, OpenCode and Grok). Check how each one can support it before designing, make its [adapter](src-tauri/crates/chat/src/agents/mod.rs) method required when every agent can, and when one can't, say so and why instead of leaving it out silently. Cover what the chat promises for all of them with a scenario in the [conformance tests](src-tauri/crates/chat/src/chat/conformance_tests.rs).

## Invariants to preserve

- Worktree operations can partially succeed. Persist created tasks before optional setup or opening editors; expose partial results for recovery. Failed disk deletion must retain the app record. Auxiliary cleanup must not turn a successful operation into a failure.
- Keep persisted-shape changes backward compatible and retry-safe. Update the [normalizers](src/utils.ts) alongside types: they whitelist fields and can silently drop additions. Linear credentials belong in Keychain; preserve the [store migration](src/services/store.ts) that verifies secrets before removing legacy copies. Never expose credentials through logs or CLI responses.
- Everything in the app's data folder is an [`AppData`](src-tauri/crates/base/src/app_data.rs) entry, and [task data](src-tauri/src/commands/task_data.rs) decides what deleting a task does with it. A failed cleanup never keeps the task.
- Notes and vault files are user-owned after creation: never overwrite existing content or discard it on task deletion. Archive the task folder with its attachments. Keep [note resolution](src/services/notes.ts) compatible with the [vault kit](vault-kit/README.md).
- [Claude config cleanup](src-tauri/src/commands/claude_config.rs) only removes owned worktree entries whose directories are gone. Preserve unrelated settings, skip malformed config and write atomically; never broaden cleanup to arbitrary missing projects.
- Switching tasks detaches or hides embedded sessions; it does not terminate them. Close/delete/quit owns teardown, except for idle agents: a user's chat unused for the `suspendIdleChatsAfterMinutes` preference is [suspended](src-tauri/crates/chat/src/chat/idle.rs), which stops its process and keeps the session, its conversation and its pane, and the next action that needs the agent wakes it on the same conversation, model, effort and permission mode. Never suspend an agent that works, waits for the user or holds something that dies with its process, nor an automation session; an agent that can go on between turns says so in `works_between_turns`. Preserve per-task editor isolation and stale-event guards; only the main webview receives [Tauri capabilities](src-tauri/capabilities/default.json).

## Automations

- A new automation capability is complete when it covers: definition validation, [the spec](docs/automations.md) and the [vault-kit reference](vault-kit/skills/wtm-automation/reference.md), the `wtm` CLI and run detail, the Pipeline graph and step editor (which keep what they don't edit), Test runs (effects staged), app restart and resume, retries without repeating done effects, and adoption of an edited definition by waiting items.
- Templates use `{var}`; validate references when the definition loads, since a missing variable at render time otherwise fails silently.
- Run logs outlive app versions: prefer optional fields on existing events over new event types, and keep older runs loading.
- Agent steps must work with every agent adapter. Result schemas stay valid in strict mode (no free-form objects); agent-only features, like naming a conversation, degrade to a no-op elsewhere.
- Automation sessions never replace the task owner's chat. An item's shared conversation is kept in the main tab only while it has no conversation with messages, else in the tab an ended item of its automation left if the owner never wrote there, else in a new tab; an explicit hand-over (`wtm.chat_open`, `wtm task chat`) takes the main tab only while it has no conversation at all. `fresh_session` conversations stay apart from the tabs.

## Platform and UI conventions

- Operating-system differences live in [platform.rs](src-tauri/crates/base/src/platform.rs) and [platform.ts](src/platform.ts); other code calls their helpers instead of `libc` or `std::os::unix`. Windows runs the login-shell scripts with Git Bash, and its CI job only checks that the app builds and boots, so keep Unix-only code behind `cfg(unix)`.
- GUI launches have a minimal environment. Use macOS `open -a` for GUI editors and the shared [login-shell launcher](src-tauri/crates/base/src/login_shell.rs) for CLI launches and probes. Pass dynamic values as launcher arguments, never as script text.
- A Tauri command that waits on disk, network or a process is `async` or `#[tauri::command(async)]`, since a plain one freezes the window while it runs. [A test](src-tauri/src/commands/mod.rs) lists the few that stay on the main thread. Off it, calls can overlap, so give shared writes a lock or turns.
- Use nested raw GraphQL queries for bulk Linear reads; SDK relation traversal creates N+1 requests.
- Reuse UI primitives and theme tokens; keep chrome minimal and keyboard navigation usable. Errors, paths and branch names must remain selectable. Use `data-drag-region` with [useWindowDrag](src/hooks/useWindowDrag.ts), not Tauri's built-in drag handler or CSS app regions: native drags lose mouseup events and break subsequent clicks. Keep interactive controls out of drag handling and app shortcuts out of text/terminal input.
- When adding a reversible user action, consider offering undo: a toast with "Undo" and ⌘Z while it shows, as the [task list](src/components/worktree/WorktreeListToast.tsx) does. Leave ⌘Z to text fields, terminals and the embedded editor, and never offer undo for what can't be restored, such as deleting worktrees.
- Name each action once: its visible label, tooltip, menu entry, shortcut name and accessible name describe the same action on the same object, in sentence case, and promise only what it does. Tooltips may add the shortcut; reuse the existing name when adding another entry point.

## Development and verification

- Default to `pnpm run tauri:dev:local`; shared development uses the installed app's state and credentials. See [development setup](README.md#development).
- Verify behavior changes with focused tests, including relevant failure paths. Run only affected files/modules and direct neighbours, never the full suite. Frontend example: `pnpm exec vitest run src/services/operations.test.ts`. Rust example: `CARGO_TARGET_DIR="$HOME/.cache/worktreemanager-target" cargo test --manifest-path src-tauri/Cargo.toml --lib commands::notes::tests`; for automations, `-p wtm-automations --lib scheduler::tests`; for chat, `-p wtm-chat --lib chat::resume::tests`.
- Tests wait on conditions, not durations: poll with a generous deadline, since success paths return as soon as the condition holds. Only tests that assert a timeout use a short one, injected rather than inherited from production defaults.
- Keep tests independent of the machine and of each other: fake agents and CLIs by absolute path or injected adapters (e.g. `Agents::missing()`), never through real login-shell detection. Write the ones a test runs with [write_executable](src-tauri/crates/base/src/test_support.rs), or Linux may answer "Text file busy". Split independent cases into separate tests so they run in parallel instead of looping over expensive fixtures.
- CI requires full coverage of new lines on Linux and macOS. Hoist `log::*` arguments into variables so the macro line itself is covered, and cover failure branches or remove unreachable ones.
- The repository is public: code, tests, docs, commits and PRs use generic examples, never company, internal repository or campaign names.
- Parallel branches meet in [the spec](docs/automations.md), definition validation and the routine engine; keep edits there small and localized. The shared Rust target directory grows fast, so check free disk space before heavy builds.
- Run relevant type, lint and formatting checks from [package scripts](package.json). Native drag, focus and embedded webview changes also need a macOS smoke check; report when it was not possible.
- Leave commits, pull requests and releases to the user unless explicitly requested. The release script commits and tags as well as bumping versions.
