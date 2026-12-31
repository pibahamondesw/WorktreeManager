# WorktreeManager

![WorktreeManager logo](assets/logo.png)

A macOS app for managing Git worktrees and Linear issues, built with Tauri, React, and TypeScript.

- Group local repositories into workspaces; create a task with one worktree per repository.
- Create branches from Linear issues and track Git status and linked PRs.
- Snooze tasks until a date, and move finished ones (issue done, PRs merged or closed, or inactive) to a collapsed Finished section; optionally delete tasks left there for a set number of days.
- Open tasks in Cursor or Zed, or use VSCode, Claude Code, Codex and OpenCode inside the app.
- Use an independent VSCode editor inside the app per task (macOS 14+).
- Keep optional Obsidian task notes, archived when tasks are removed.
- Manage workspaces and tasks from the UI or the local `wtm` CLI.

## Installation

```bash
brew install pibahamondesw/tap/worktreemanager
wtm
```

You can also launch from Spotlight. The app offers updates automatically; `brew upgrade` works too. If Homebrew asks you to trust the tap, run `brew trust pibahamondesw/tap`.

The app is not notarized. Homebrew handles download quarantine; for a direct download, right-click the app and choose **Open** on first launch.

On first launch, configure Linear with a [personal API key](https://linear.app/settings/api), then add a workspace with your local repositories. Each repository has a configurable worktree directory, defaulting to `~/Documents/.worktreemanager/worktrees/<repo-name-slug>`.

## Local CLI

Homebrew installs `wtm` alongside the app. Run `wtm` to open it and `wtm --help` for commands, JSON inputs, and examples. Commands operate on the running app after it finishes loading. Manage Linear credentials in the UI; the CLI never accepts or returns them.

Task setup copies configured editor/environment files from the source repository and runs its dependency setup; it can require network access. It does not transfer another task's code or sessions. If creation or deletion fails, inspect the reported partial results before retrying.

Python setup runs `uv sync --locked` when the repository root contains both `pyproject.toml` and `uv.lock`. Otherwise, a standalone `requirements.txt` uses `python3 -m venv .venv` and installs into that environment with pip. Setup preserves existing `.venv` paths and skips other Python managers or ambiguous configurations. It requires uv or Python 3 to be installed; failures produce a warning without removing the task. This applies to newly created tasks; existing worktrees need their repository's setup run manually.

A repository can declare a `start` script, such as its development server, under `[scripts]` in `.worktreemanager.toml`. An open task then shows a Start button for that repository, and `wtm task start` does the same. The script runs in the task's worktree after you approve its content once, and stops when you stop it, close or delete the task, or quit the app.

If the task started from an existing branch or its origin is unknown, approval applies only to that checkout for the current app session.

For several launch options, replace the single `start` string with a table. The arrow selects a variant and Start runs it. Only one variant per repository can run in a task at a time. The CLI uses the default unless you pass `--variant Snapshot`. Use `wtm task start-status <id>` to list variants, default first.

```toml
[scripts.start]
default = "Local"
Local = "pnpm run tauri:dev:local"
Snapshot = "pnpm run tauri:dev:snapshot"
```

```toml
[scripts]
setup = "pnpm install"
start = "pnpm dev"
```

Web links in a task's chat, and those a program marks as links in its terminal, open in a browser panel beside it, where one click opens the page in your default browser. `wtm task browse <id> <url>` opens a page there too. Pages keep their own sign-ins, separate from your browser's.

## Editors and notes

For embedded Codex, install Codex CLI (`brew install --cask codex`), select **Codex**, and open a task. Sign in from the terminal if needed. It resumes the latest conversation in that worktree, or starts a new one when none exists. Claude and Codex keep separate sessions when you switch agents.

OpenCode chats in the composer too: install its CLI 1.18.0 or newer (`brew install opencode`), set up a provider with `opencode auth login`, and select **OpenCode**. Its conversations are the same ones `opencode` lists in the terminal.

Grok Build chats in the composer as well: install its CLI (`curl -fsSL https://x.ai/cli/unified/install.sh | bash`), select **Grok Build**, and sign in with `grok login` or the chat's **Sign in to Grok Build** button. It runs in the permission mode your Grok settings pick, and the chat treats task worktrees as trusted folders, so it reads the repository's instructions, skills and hooks. Its conversations are the same ones Grok lists in that folder. Automations do not offer it yet.

**VSCode** is the default editor. Click **Install editor** when opening your first task. Existing external VS Code preferences switch to the integrated version automatically, and the retired OpenCode web view switches to the OpenCode chat. Conversations of that web view stay in the app data folder, under `opencode/tasks/`. Editors and agent terminals keep running while you switch tasks. Close them explicitly, delete the task, or quit the app to end their sessions.

The embedded VSCode follows the app theme as a default: it recolors its built-in Dark Modern or Light Modern theme and never writes your editor settings. A theme you pick inside the editor wins over the app theme. To follow the app again, remove `workbench.colorTheme` from the editor's user settings.

Enable **Obsidian vault** from the sidebar to create task notes in `~/Documents/worktreemanager-vault`. Removing a task archives its notes; disabling the vault leaves files untouched. For agent setup and vault customization, see the [vault guide](vault-kit/README.md).

Agents can answer in the chat with a page instead of text: ask for a chart, rich table or mockup in a fenced code block whose info string is `html preview`. The chat shows it in an isolated frame with the app theme (its colors as `--color-*` CSS variables), and the expand button opens it full screen with zoom. The page runs from its own origin, without access to the app: it can run inline scripts and scripts from `https://cdn.jsdelivr.net`, but it makes no other network requests, opens no links and loads images and fonts only as `data:` URLs. A plain `html` block stays code.

## Navigation

Use `↑` / `↓` or `j` / `k` to select tasks, `Enter` to open one, and `⌘[` to return. `⌘K` opens the command palette; `⌘F` searches the current workspace from the task list and the open conversation in a chat. In the embedded editor, use `⌘⌥P` for search. `L` opens the selected issue and `O` its notes.

## Logs

The app writes `WorktreeManager.log` to `~/Library/Logs/com.worktreemanager.dev` on macOS and to `%LOCALAPPDATA%\com.worktreemanager.dev\logs` on Windows. A file rotates at 2 MB and the last four are kept beside it with their date, about 10 MB in total. Tokens and other credentials are redacted. Isolated development builds use the same folder with their own identifier, such as `com.worktreemanager.dev.local`.

## Development

Requires Rust, Node.js 22+, the pnpm version pinned in [package.json](package.json), and Xcode Command Line Tools (`xcode-select --install`).

```bash
git clone https://github.com/pibahamondesw/WorktreeManager.git
cd WorktreeManager
pnpm install
pnpm run tauri:dev:local
```

Development starts Vite on `localhost:5173` and opens the native app with hot reload. See [AGENTS.md](AGENTS.md) for contribution conventions; track features and planned work in Linear.

| Command                       | Data and credentials                                                          | Signing                                           |
| ----------------------------- | ----------------------------------------------------------------------------- | ------------------------------------------------- |
| `pnpm run tauri:dev:local`    | Isolated; configure Linear again                                              | Default development signature                     |
| `pnpm run tauri:dev:shared`   | Shares the installed app's state                                              | Stable certificate; setup below                   |
| `pnpm run tauri:dev:snapshot` | Fresh copy of the installed app's state and Linear credentials on each launch | Stable certificate; setup below                   |
| `pnpm run tauri dev`          | Shares the installed app's state                                              | Default, unless `WTM_DEV_SIGNING_IDENTITY` is set |

Close the installed app before running shared development: only one instance can own that state. Snapshot development runs alongside it; its changes never reach the installed app.

To use the development CLI:

```bash
alias wtm="$HOME/.cache/worktreemanager-target/debug/worktree-manager --cli"
wtm --local workspace list
```

Omit `--local` for the installed/shared profile. Bare `wtm` with this alias launches the development binary and requires its Vite server to be running.

#### Replay agent

Development builds add a **Replay** chat agent that costs nothing and runs no model: it replays a recorded Claude Code `stream-json` transcript through the same adapter and chat UI as Claude. Pick it in the composer's agent picker; each message you send plays the next turn (a turn ends at a `result` line, and the transcript loops), streaming text word by word. A recorded `control_request` shows its approval or question and waits for your answer, though answers never change what is replayed.

The [built-in transcript](src-tauri/crates/chat/src/agents/replay/transcript.jsonl) covers reasoning, tools, an edit approval, a question and long Markdown. To replay your own, start the app with `WTM_REPLAY_TRANSCRIPT=/path/to/transcript.jsonl`. Recorded `stream_event` lines are dropped and regenerated, so a `claude -p --output-format stream-json --verbose` capture works as is. Remove any personal or sensitive data before sharing one. Release builds don't include the agent.

### Windows

The app builds and runs from source on Windows 10 (1803+) and 11; there is no Windows installer or in-app update yet. The embedded VS Code is not available there: choosing it opens desktop VS Code instead. Requires [Git for Windows](https://git-scm.com/downloads/win) (its Git Bash runs the app's commands and tools), Rust with the MSVC toolchain and the Visual Studio C++ Build Tools, Node.js 22.13+, and the pinned pnpm. WebView2 ships with Windows 11.

The package scripts use Unix shell syntax, so start development from PowerShell directly:

```powershell
pnpm install
$env:CARGO_TARGET_DIR = "$env:USERPROFILE\.cache\worktreemanager-target"
pnpm exec tauri dev --config src-tauri/tauri.dev.conf.json
```

To use the development CLI:

```powershell
function wtm { & "$env:USERPROFILE\.cache\worktreemanager-target\debug\worktree-manager.exe" --cli @args }
wtm --local workspace list
```

### Shared development signing

A stable signing identity avoids changing signatures on every Rust rebuild. Create it once:

1. In **Keychain Access → Certificate Assistant → Create a Certificate**, use name **WorktreeManager Development**, identity **Self Signed Root**, and type **Code Signing**.
2. Open the certificate's **Trust** settings and set **Code Signing → Always Trust**. Keep its associated private key.
3. Verify it appears in `security find-identity -v -p codesigning`, then run `pnpm run tauri:dev:shared`.

Set `WTM_DEV_SIGNING_IDENTITY` to another certificate's name or SHA-1 hash to override the default. macOS may still ask to authorize signing or access to existing Linear credentials. For Keychain errors, use **Dependencies → Re-check** after authorizing access; certificate trust and credential access are separate permissions.

### Typed linting

Run `pnpm run lint:ts` to check the frontend, Node scripts and Vite/Vitest configuration. Type-aware rules catch unhandled promises, misused async callbacks and unsafe `any` usage.

### Build and verify

```bash
pnpm run tauri build
pnpm run typecheck
pnpm exec vitest run src/services/operations.test.ts
CARGO_TARGET_DIR="$HOME/.cache/worktreemanager-target" cargo test --manifest-path src-tauri/Cargo.toml --lib cli::tests
```

Builds default to `~/.cache/worktreemanager-target`; the app bundle is under `release/bundle/macos/`. Override `CARGO_TARGET_DIR` when needed. Run the specific test files relevant to your changes.

### Rust lint policy

The Linux and macOS CI jobs run Clippy with `--locked --all-targets -- -D warnings`. The Linux job also checks rustfmt. They pin Rust, Clippy and rustfmt to 1.93.1, matching the coverage toolchain, so new stable lints cannot unexpectedly block unrelated PRs. No blanket pedantic or restriction groups are enabled. Reproduce the gate with:

```bash
rustup toolchain install 1.93.1 --profile minimal --component clippy,rustfmt
cargo +1.93.1 clippy --locked --all-targets --manifest-path src-tauri/Cargo.toml -- -D warnings
cargo +1.93.1 fmt --all --manifest-path src-tauri/Cargo.toml -- --check
```

Review toolchain updates on each stable Rust release in a dedicated PR: update both lint jobs and the coverage pin together, review new warnings, apply focused fixes and run affected tests on Linux and macOS plus rustfmt. Release builds keep their existing stable policy.

The Linux job reports Clippy wall/user/system seconds in the run summary, including failures. Before requiring the gates, verify a deliberate warning fails and its correction passes on both hosted runners, and compare cold and warm timings. Roll back enforcement by removing `-- -D warnings` from both Clippy commands; application data is unaffected.

### What CI runs

[ci-changes.py](scripts/ci-changes.py) picks the jobs of the [CI](.github/workflows/ci.yml) and [macOS](.github/workflows/macos.yml) workflows from the changed files:

| Job                    | Runs on                                                                                                   |
| ---------------------- | --------------------------------------------------------------------------------------------------------- |
| Frontend               | Any change except documentation, Rust and assets outside `src`. Unknown files run it.                     |
| Rust                   | `src-tauri`, `vault-kit`, the automations spec, or the scripts and workflow these jobs use.               |
| Rust dependency policy | The same changes as Rust. Security advisories are checked only on release PRs.                            |
| macOS                  | PRs with macOS code, as [macos-changes.py](scripts/macos-changes.py) detects it, and every night on main. |
| Windows                | PRs that touch `src-tauri` or [platform code](src/platform.ts), and every push to main.                   |

In a PR, the Frontend tests are those that import a changed file, directly or not, as `vitest related` traces them. Changing `scripts/` runs all its tests. A deleted module or a change outside `src` and `scripts`, such as dependencies or configuration, runs every test, and so do release PRs and main. The required check **Frontend (lint, typecheck, test)** passes only when the lint, build and test jobs pass.

A release PR, one that changes the version in [tauri.conf.json](src-tauri/tauri.conf.json), runs every job. Its push to main skips them when the content is identical to the PR's. The [release cache](.github/workflows/release-cache.yml) ignores changes that only bump the version.

### macOS check

**Rust (macOS on GitHub)** runs Clippy on every macOS target, the instrumented unit tests and the native menu test, which exercises WebKit key routing, editor focus and embedded lifecycle cleanup. Only main saves its cache, so the nightly run also keeps it alive.

The required check, **Rust (macOS, clippy, coverage)**, passes when that job passes. GitHub has few macOS runners, so when a PR's job waits 5 minutes for one, the [macOS fallback](.github/workflows/macos-fallback.yml) adds the `run-ci` label, which runs the same checks on [CircleCI](.circleci/config.yml):

- The required check also accepts CircleCI passing on the same commit while GitHub's job has no runner. The fallback then removes GitHub's run, which would otherwise end as cancelled and show the PR as failed. CircleCI's result stays in the PR as `ci/circleci: rust-macos`.
- Once GitHub's runner starts, the check waits for its result, unless it had already passed with CircleCI's. A CircleCI failure decides only after GitHub gives up on a runner three times.
- Fork PRs don't use the fallback. Adding the label by hand runs CircleCI on any PR.
- After a failure that wasn't the code's, rerun where it happened first, then the required check in CI. On GitHub, rerun the macOS workflow; on CircleCI, remove and re-add the label.

Reproduce the native tests on macOS with:

```bash
CARGO_TARGET_DIR="$HOME/.cache/worktreemanager-target" cargo test --locked --manifest-path src-tauri/Cargo.toml --lib -- login_shell::tests:: commands::agent_notifications::tests:: commands::embedded:: menu::tests::
CARGO_TARGET_DIR="$HOME/.cache/worktreemanager-target" cargo test --locked --manifest-path src-tauri/Cargo.toml --test menu
```

The menu test also rebuilds the development binary with test isolation: it ignores your Git config and shell profiles. Start shared or local development again before using the [development CLI](#development).

Manual macOS smoke checks remain necessary for title-bar dragging and subsequent clicks, actual keyboard/focus behavior across task switches, interactive embedded editor/terminal sessions, external GUI editor launches and real notification permission/click flows. The automated WebKit regression does not cover the complete app UI.

### Rust tests and coverage

```bash
rustup toolchain install 1.93.1 --profile minimal --component llvm-tools-preview
rustup run 1.93.1 cargo install cargo-llvm-cov --version 0.9.1 --locked
python3 -m pip install -r scripts/coverage-requirements.txt
pnpm run test:coverage:rust
```

Runs every Rust test, including the native WebKit menu regression on macOS, and exports LCOV, JSON and timings under `coverage/rust/macos/` or `coverage/rust/linux/`. Includes inline test code; excludes dependencies, generated code and build scripts. Branch coverage is not measured.

Builds the instrumented test executables once and runs them directly, without a separate uninstrumented baseline. CI caches only the instrumented dependencies, keyed by the compiler flags and pinned coverage tool version.

Requires 100% coverage of new or modified Rust lines recorded in LCOV, using diff-cover against `origin/main` locally or the PR base in CI. Override `COVERAGE_BASE` for another base. No changed executable lines means the check does not apply.

The gate uses a combined diff from the base to the current working tree, including new source files, so local edits do not shift committed line numbers incorrectly. Raw LLVM reports remain available. The gate's LCOV copy excludes zero-count, single-character compiler regions mapped to standalone Tauri command attributes; executable command bodies remain subject to the 100% requirement.

On Linux this is the only CI job that runs the Rust tests. The required check **Rust (clippy, fmt, test)** passes only when it and **Rust lint (clippy, fmt)** pass.

When the requirement is not met, each GitHub job annotates the uncovered ranges in the PR, named by platform, and lists them all in its summary. GitHub keeps ten errors per step, so the last annotation lists the ranges that don't fit. Read them without the log, using the job id from `gh pr checks`:

```bash
gh api "repos/{owner}/{repo}/check-runs/<job-id>/annotations" --jq '.[].message'
```

CircleCI has no annotations: its macOS job lists the uncovered lines at the end of the coverage step.

CI publishes the `rust-coverage-macos` artifact for seven days and fails when the requirement is not met. Disable it by removing the coverage step of the `rust-macos` job from the [macOS workflow](.github/workflows/macos.yml).

## Releasing

```bash
pnpm run release [version]
```

The release script opens a `Release v<version>` PR that bumps the version files, defaulting to the next minor version, and enables auto-merge. Once CI passes and it merges, the [release workflow](.github/workflows/release.yml) tags `v<version>` on main, builds the universal macOS app, publishes updater artifacts, and updates the Homebrew cask. Pushing a `v*` tag by hand also publishes it. See the [Homebrew guide](homebrew/README.md) for tap setup.
