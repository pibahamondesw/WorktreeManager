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

## Editors and notes

For embedded Codex, install Codex CLI (`brew install --cask codex`), select **Codex**, and open a task. Sign in from the terminal if needed. It resumes the latest conversation in that worktree, or starts a new one when none exists. Claude and Codex keep separate sessions when you switch agents.

OpenCode chats in the composer too: install its CLI 1.18.0 or newer (`brew install opencode`), set up a provider with `opencode auth login`, and select **OpenCode**. Its conversations are the same ones `opencode` lists in the terminal.

Grok Build chats in the composer as well: install its CLI (`curl -fsSL https://x.ai/cli/unified/install.sh | bash`), select **Grok Build**, and sign in with `grok login` or the chat's **Sign in to Grok Build** button. It runs in the permission mode your Grok settings pick, and the chat treats task worktrees as trusted folders, so it reads the repository's instructions, skills and hooks. Its conversations are the same ones Grok lists in that folder. Automations do not offer it yet.

**VSCode** is the default editor. Click **Install editor** when opening your first task. Existing external VS Code preferences switch to the integrated version automatically, and the retired OpenCode web view switches to the OpenCode chat. Conversations of that web view stay in the app data folder, under `opencode/tasks/`. Editors and agent terminals keep running while you switch tasks. Close them explicitly, delete the task, or quit the app to end their sessions.

The embedded VSCode follows the app theme as a default: it recolors its built-in Dark Modern or Light Modern theme and never writes your editor settings. A theme you pick inside the editor wins over the app theme. To follow the app again, remove `workbench.colorTheme` from the editor's user settings.

Enable **Obsidian vault** from the sidebar to create task notes in `~/Documents/worktreemanager-vault`. Removing a task archives its notes; disabling the vault leaves files untouched. For agent setup and vault customization, see the [vault guide](vault-kit/README.md).

Agents can answer in the chat with a page instead of text: ask for a chart, rich table or mockup in a fenced code block whose info string is `html preview`. The chat shows it in an isolated frame with the app theme (its colors as `--color-*` CSS variables), and the expand button opens it full screen with zoom. The page runs from its own origin, without access to the app: on macOS and Linux it can run inline scripts and scripts from `https://cdn.jsdelivr.net`, but it makes no other network requests, opens no links and loads images and fonts only as `data:` URLs. On Windows the page runs no scripts. A plain `html` block stays code.

## Navigation

Use `↑` / `↓` or `j` / `k` to select tasks, `Enter` to open one, and `⌘[` to return. `⌘K` opens the command palette; `⌘F` searches the current workspace from the task list and the open conversation in a chat. In the embedded editor, use `⌘⌥P` for search. `L` opens the selected issue and `O` its notes.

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

The [built-in transcript](src-tauri/src/commands/agents/replay/transcript.jsonl) covers reasoning, tools, an edit approval, a question and long Markdown. To replay your own, start the app with `WTM_REPLAY_TRANSCRIPT=/path/to/transcript.jsonl`. Recorded `stream_event` lines are dropped and regenerated, so a `claude -p --output-format stream-json --verbose` capture works as is. Remove any personal or sensitive data before sharing one. Release builds don't include the agent.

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

The Linux and macOS CI jobs run Clippy with `--locked --all-targets -- -D warnings` and retain rustfmt checks. They pin Rust, Clippy and rustfmt to 1.93.1, matching the coverage toolchain, so new stable lints cannot unexpectedly block unrelated PRs. No blanket pedantic or restriction groups are enabled. Reproduce the gate with:

```bash
rustup toolchain install 1.93.1 --profile minimal --component clippy,rustfmt
cargo +1.93.1 clippy --locked --all-targets --manifest-path src-tauri/Cargo.toml -- -D warnings
cargo +1.93.1 fmt --all --manifest-path src-tauri/Cargo.toml -- --check
```

Review toolchain updates on each stable Rust release in a dedicated PR: update both lint jobs and the coverage pin together, review new warnings, apply focused fixes and run affected tests plus rustfmt on Linux and macOS. Release builds keep their existing stable policy.

Both jobs report Clippy wall/user/system seconds in the run summary, including failures. Before requiring the gates, verify a deliberate warning fails and its correction passes on both hosted runners, and compare cold and warm timings. Roll back enforcement by removing `-- -D warnings` from both Clippy commands; application data is unaffected.

### macOS Rust PR check

**Rust (macOS, clippy, native tests)** in the [CI workflow](.github/workflows/ci.yml) runs on standard `macos-15` runners for PRs and pushes to main when Rust sources/configuration, vault-kit files or the CI workflow change. Frontend-only and documentation-only changes skip it. It uses read-only permissions, no release credentials, no signing or publishing, and a separate `macos-pr` dependency cache saved on main.

Clippy compiles all macOS targets, including conditional native code; formatting is checked too. The focused unit selection covers login-shell launches, notification delegates, embedded session state and menu bindings. The separate native menu executable exercises WebKit key routing, editor focus and embedded lifecycle cleanup. Reproduce the tests on macOS with:

```bash
CARGO_TARGET_DIR="$HOME/.cache/worktreemanager-target" cargo test --locked --manifest-path src-tauri/Cargo.toml --lib -- commands::login_shell::tests:: commands::agent_notifications::tests:: commands::embedded:: menu::tests::
CARGO_TARGET_DIR="$HOME/.cache/worktreemanager-target" cargo test --locked --manifest-path src-tauri/Cargo.toml --test menu
```

The run summary records wall/user/system seconds for Clippy, unit tests and the native regression, including failed phases. GitHub's job duration also includes runner setup and cache restore. Compare cold and warm runs before changing the 30-minute timeout. Before making this check required, confirm hosted path activation/skips and a deliberate macOS-only compilation failure followed by a corrected run.

Manual macOS smoke checks remain necessary for title-bar dragging and subsequent clicks, actual keyboard/focus behavior across task switches, interactive embedded editor/terminal sessions, external GUI editor launches and real notification permission/click flows. The automated WebKit regression does not cover the complete app UI. Roll back by removing only the `rust-macos` job; no application data changes are involved.

### Frontend coverage pilot

```bash
pnpm run test:coverage
```

Runs only the store, utils and operations test files with Vitest V8. [Coverage configuration](vitest.config.ts) includes all TypeScript/TSX sources, even files these tests never import, and excludes tests and declaration files. Zeros elsewhere describe this focused pilot, not the coverage of the full test suite.

Reports are written to the ignored coverage directory: [HTML with uncovered lines and branches](coverage/index.html), [LCOV](coverage/lcov.info) and [JSON summary](coverage/coverage-summary.json), plus the console table. Coverage is opt-in; normal test runs do not collect it. Upgrade Vitest and its coverage provider together; their versions must match.

CI runs the same pilot in **Frontend coverage (pilot report)** when the existing frontend change filter matches, including fork PRs, with read-only permissions and no secrets or external coverage service. Download the **frontend-coverage** artifact from that workflow run; retention is seven days. Reports are also uploaded after test failures when available. A skipped job has no artifact and means **not measured**, not 0%; failed/cancelled runs without reports also have no measurement. Do not substitute artifacts from older runs.

Baseline on 2026-10-02, Node 22.23.2 / Vitest 4.1.11, 114 tests:

| Source                                   | Lines            | Branches         | Proposed minimum lines | Proposed minimum branches |
| ---------------------------------------- | ---------------- | ---------------- | ---------------------- | ------------------------- |
| [store](src/services/store.ts)           | 90% (117/130)    | 77.77% (56/72)   | 90%                    | 77%                       |
| [utils](src/utils.ts)                    | 97.36% (74/76)   | 88.8% (111/125)  | 97%                    | 88%                       |
| [operations](src/services/operations.ts) | 90.56% (240/265) | 82.84% (140/169) | 90%                    | 82%                       |

Start with reporting only. The proposed ratchet uses per-file lines/branches floors rounded down from this baseline, raised as tests improve. Validate them on Linux CI before enabling `coverage.thresholds` for these three exact paths; the pilot's global percentage is not a suitable gate. Keep the test selection fixed when comparing results.

To preview the utils floor locally:

```bash
pnpm exec vitest run src/services/store.test.ts src/utils.test.ts src/services/operations.test.ts --coverage --coverage.include=src/utils.ts --coverage.thresholds.lines=97 --coverage.thresholds.branches=88 --coverage.reportsDirectory=coverage/ratchet-preview
```

Adding `-t timeAgo` to that preview failed the same thresholds; restoring the full pilot selection passed. Utils reaches this baseline through the combined pilot: its own test file alone measures 93.42% lines / 83.2% branches. Four pilot runs produced identical JSON coverage metrics. On macOS arm64, three alternating timed pairs had median wall times of 1.31 s without coverage and 1.86 s with coverage (+0.55 s, about 42%). This excludes CI provisioning, dependency installation and artifact upload; hosted runner cost remains to be measured.

To roll back the CI integration, remove the `frontend-coverage` job from the [CI workflow](.github/workflows/ci.yml); ordinary tests remain available.

### Rust coverage pilot

```bash
rustup toolchain install 1.93.1 --profile minimal --component llvm-tools-preview
rustup run 1.93.1 cargo install cargo-llvm-cov --version 0.9.1 --locked
python3 -m pip install -r scripts/coverage-requirements.txt
pnpm run test:coverage:rust
```

Runs focused Claude config cleanup, GitHub, editor view, agent chat and menu tests, including the native WebKit menu regression on macOS, and exports LCOV, JSON and timings under `coverage/rust/macos/`. Includes inline test code; excludes dependencies, generated code and build scripts. Branch coverage is not measured.

Builds the instrumented test executables once and runs them directly, without a separate uninstrumented baseline. CI caches only the instrumented dependencies, keyed by the compiler flags and pinned coverage tool version.

Requires 100% coverage of new or modified Rust lines recorded in LCOV, using diff-cover against `origin/main` locally or the PR base in CI. Override `COVERAGE_BASE` for another base. Extend the focused test selection when changing other Rust modules. No changed executable lines means the check does not apply.

The gate uses a combined diff from the base to the current working tree, including new source files, so local edits do not shift committed line numbers incorrectly. Raw LLVM reports remain available. The gate's LCOV copy excludes zero-count, single-character compiler regions mapped to standalone Tauri command attributes; executable command bodies remain subject to the 100% requirement.

CI publishes the `rust-coverage-macos` artifact for seven days and fails when the requirement is not met. Disable it by removing the `rust-coverage` job from the [CI workflow](.github/workflows/ci.yml).

## Releasing

```bash
pnpm run release [version]
```

The release script opens a `Release v<version>` PR that bumps the version files, defaulting to the next minor version, and enables auto-merge. Once CI passes and it merges, the [release workflow](.github/workflows/release.yml) tags `v<version>` on main, builds the universal macOS app, publishes updater artifacts, and updates the Homebrew cask. Pushing a `v*` tag by hand also publishes it. See the [Homebrew guide](homebrew/README.md) for tap setup.
