// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { invoke } from "@tauri-apps/api/core";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { AutomationDetail } from "./AutomationDetail";
import { AutomationRun, AutomationSummary } from "../../services/automations";
import { openEditorForWorktree } from "../../services/openEditor";
import { EditorApp, Task } from "../../types";
import { AutomationTasksContext } from "./automationTasks";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));
vi.mock("@tauri-apps/plugin-opener", () => ({ revealItemInDir: vi.fn() }));
vi.mock("../../services/openEditor", () => ({ openEditorForWorktree: vi.fn() }));

const PATH = "/home/.worktreemanager/automations/pr-babysitter/AUTOMATION.md";
const summary: AutomationSummary = {
  entry: {
    name: "pr-babysitter",
    path: PATH,
    definition: {
      name: "pr-babysitter",
      description: "Keeps PRs green",
      trigger: { manual: true, schedule: { cron: "0 * * * *", tz: "UTC", catchUp: "latest" } },
      steps: [],
    },
    errors: [],
    warnings: [
      { path: PATH, field: "budgets.active_time", kind: "invalid", message: "is unusually long" },
    ],
  },
  state: {
    enabled: false,
    pause_reason: "new",
    next_run_at: "2026-10-30T12:00:00Z",
    consecutive_failures: 0,
  },
  stateError: null,
  latestRun: null,
};
const run = (id: string, overrides: Partial<AutomationRun> = {}): AutomationRun => ({
  id,
  trigger: { source: "schedule", scheduled_for: null, test: false },
  status: "completed",
  skip_reason: null,
  failure_reason: null,
  outcome: "reported",
  claimed_at_ms: 1_000,
  ended_at_ms: 6_000,
  items: [],
  ...overrides,
});

afterEach(cleanup);
beforeEach(() => {
  vi.mocked(invoke).mockReset();
  onChanged.mockReset();
  vi.mocked(revealItemInDir).mockReset().mockResolvedValue(undefined);
  vi.mocked(openEditorForWorktree).mockReset().mockResolvedValue(null);
});

const onChanged = vi.fn();

function renderView(view: AutomationSummary = summary, editorApp: EditorApp = "cursor") {
  render(<AutomationDetail summary={view} editorApp={editorApp} onChanged={onChanged} />);
}

it("shows the trigger, pause reason and runs, and pages older runs", async () => {
  vi.mocked(invoke)
    .mockResolvedValueOnce({
      runs: [
        run("1761800000002-aaaaaaaa", {
          status: "skipped",
          skip_reason: "paused",
          trigger: { source: "schedule", scheduled_for: null, test: true },
        }),
      ],
      next_before: "1761800000002-aaaaaaaa",
    })
    .mockResolvedValueOnce({ runs: [run("1761800000001-bbbbbbbb")], next_before: null });
  renderView();

  expect(screen.getByText("Schedule 0 * * * * (UTC) · manual")).toBeInTheDocument();
  expect(screen.getByText("Never enabled")).toBeInTheDocument();
  expect(screen.getByText("Not scheduled")).toBeInTheDocument();
  expect(await screen.findByText("Skipped: paused")).toBeInTheDocument();
  expect(screen.getByText("schedule · test")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("automation_runs_list", {
    name: "pr-babysitter",
    before: null,
    limit: 50,
  });

  fireEvent.click(screen.getByRole("button", { name: "Load older runs" }));
  expect(await screen.findByText("Completed: reported")).toBeInTheDocument();
  expect(screen.getByText("Skipped: paused")).toBeInTheDocument();
  expect(screen.getAllByText("5s")).toHaveLength(2);
  expect(screen.getAllByRole("row")).toHaveLength(3);
  expect(invoke).toHaveBeenLastCalledWith("automation_runs_list", {
    name: "pr-babysitter",
    before: "1761800000002-aaaaaaaa",
    limit: 50,
  });
  expect(screen.queryByRole("button", { name: "Load older runs" })).not.toBeInTheDocument();
});

it("reloads runs when the window regains focus and shows load errors", async () => {
  vi.mocked(invoke)
    .mockResolvedValueOnce({ runs: [], next_before: null })
    .mockRejectedValueOnce("runs: permission denied");
  renderView();
  expect(await screen.findByText("No runs yet")).toBeInTheDocument();
  act(() => void window.dispatchEvent(new Event("focus")));
  expect(await screen.findByText("runs: permission denied")).toHaveClass("select-text");
});

it("opens the definition in an external editor or reveals it in Finder", async () => {
  vi.mocked(invoke).mockResolvedValue({ runs: [], next_before: null });
  renderView();
  const runsTab = screen.getByRole("tab", { name: "Runs" });
  runsTab.focus();
  fireEvent.keyDown(runsTab, { key: "ArrowLeft" });
  const definitionTab = screen.getByRole("tab", { name: "Definition" });
  expect(definitionTab).toHaveAttribute("aria-selected", "true");
  expect(definitionTab).toHaveFocus();

  expect(screen.getByText(PATH)).toHaveClass("select-text");
  expect(screen.getByText("is unusually long")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Open in Cursor" }));
  const [editor, files, id, legacy, handlers] = vi.mocked(openEditorForWorktree).mock.calls[0];
  expect([editor, files, id, legacy]).toEqual(["cursor", [PATH], "automation-pr-babysitter", null]);
  act(() => handlers?.onError?.("Cursor is not installed"));
  expect(screen.getByText("Cursor is not installed")).toHaveClass("select-text");

  vi.mocked(revealItemInDir).mockRejectedValueOnce(new Error("denied"));
  fireEvent.click(screen.getByRole("button", { name: "Reveal in Finder" }));
  expect(revealItemInDir).toHaveBeenCalledWith(PATH);
  expect(await screen.findByText("Could not reveal the file in Finder")).toBeInTheDocument();
});

it("opens invalid automations on their errors and only reveals with embedded editors", () => {
  vi.mocked(invoke).mockResolvedValue({ runs: [], next_before: null });
  const issue = { path: PATH, field: "steps[0].agent", kind: "unknown_agent", message: "unknown" };
  renderView(
    {
      ...summary,
      entry: { ...summary.entry, definition: null, errors: [issue], warnings: [] },
      state: null,
      stateError: "state.json: expected value",
    },
    "vscode-web"
  );
  expect(screen.getByRole("tab", { name: "Definition" })).toHaveAttribute("aria-selected", "true");
  expect(screen.getByText("Invalid")).toBeInTheDocument();
  expect(screen.getByText("Unknown until the definition is valid")).toBeInTheDocument();
  expect(screen.getByText("state.json: expected value")).toBeInTheDocument();
  expect(screen.getByText("steps[0].agent:")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /Open in/ })).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Reveal in Finder" })).toBeInTheDocument();
});

const runsPage = { runs: [], next_before: null };

function answer(responses: Record<string, unknown>) {
  vi.mocked(invoke).mockImplementation((command: string) =>
    command in responses
      ? responses[command] instanceof Error
        ? Promise.reject((responses[command] as Error).message)
        : Promise.resolve(responses[command])
      : Promise.resolve(runsPage)
  );
}

it("runs now, test runs and enables the automation, then reloads it", async () => {
  answer({
    automation_run: { run_id: "1761800000009-abcdef12", status: "starting", skip_reason: null },
    automation_resume: {},
  });
  renderView();

  fireEvent.click(screen.getByRole("button", { name: "Run now" }));
  expect(await screen.findByText("Run 1761800000009-abcdef12 started")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("automation_run", {
    name: "pr-babysitter",
    test: false,
    payload: null,
    taskId: null,
  });
  expect(onChanged).toHaveBeenCalledTimes(1);

  answer({
    automation_run: {
      run_id: "1761800000010-abcdef12",
      status: "skipped",
      skip_reason: "already_running",
    },
  });
  fireEvent.click(screen.getByRole("button", { name: "Test run" }));
  expect(await screen.findByText("Test run skipped: already running")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("automation_run", {
    name: "pr-babysitter",
    test: true,
    payload: null,
    taskId: null,
  });

  answer({ automation_resume: new Error("pr-babysitter has definition errors; fix them first") });
  fireEvent.click(screen.getByRole("button", { name: "Enable" }));
  expect(
    await screen.findByText("pr-babysitter has definition errors; fix them first")
  ).toHaveClass("select-text");
  expect(invoke).toHaveBeenCalledWith("automation_resume", {
    name: "pr-babysitter",
    by: "user",
    reason: null,
  });
  expect(onChanged).toHaveBeenCalledTimes(2);
});

it("test runs an automation that works in the event's task in a task picked from its workspace", async () => {
  answer({
    automation_run: { run_id: "1761800000011-abcdef12", status: "starting", skip_reason: null },
  });
  const task = (id: string, workspaceId: string): Task => ({
    id,
    workspaceId,
    branchName: `feature/${id}`,
    members: [],
    createdAt: "2026-10-30T12:00:00Z",
  });
  const definition = {
    ...summary.entry.definition!,
    trigger: { manual: false, schedule: null },
    target: { workspaceId: "w1", repos: [], task: "existing" as const, existingTask: null },
  };
  render(
    <AutomationTasksContext.Provider value={[task("t1", "w1"), task("t2", "w2")]}>
      <AutomationDetail
        summary={{ ...summary, entry: { ...summary.entry, definition } }}
        editorApp="cursor"
        onChanged={onChanged}
      />
    </AutomationTasksContext.Provider>
  );
  const testRun = screen.getByRole("button", { name: "Test run" });
  expect(testRun).toBeDisabled();
  const picker = screen.getByRole("combobox", { name: "Task to test in" });
  expect(within(picker).queryByText("feature/t2")).not.toBeInTheDocument();

  fireEvent.change(picker, { target: { value: "t1" } });
  fireEvent.click(testRun);

  expect(await screen.findByText("Test run 1761800000011-abcdef12 started")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("automation_run", {
    name: "pr-babysitter",
    test: true,
    payload: null,
    taskId: "t1",
  });
});

it("pauses an enabled automation and says who last changed it", async () => {
  answer({ automation_pause: {} });
  renderView({
    ...summary,
    entry: {
      ...summary.entry,
      definition: { ...summary.entry.definition!, trigger: { manual: false, schedule: null } },
    },
    state: {
      enabled: true,
      pause_reason: null,
      next_run_at: null,
      consecutive_failures: 0,
      last_toggle: { enabled: true, by: "cli", reason: "back", at: "2026-10-30T12:00:00Z" },
    },
  });
  expect(screen.queryByRole("button", { name: "Run now" })).not.toBeInTheDocument();
  expect(screen.getByText(/^Resumed by the CLI on .*: back$/)).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Pause" }));
  await vi.waitFor(() => expect(onChanged).toHaveBeenCalled());
  expect(invoke).toHaveBeenCalledWith("automation_pause", {
    name: "pr-babysitter",
    by: "user",
    reason: null,
  });
});

it("resumes an automation paused by WTM and keeps invalid ones from running", () => {
  vi.mocked(invoke).mockResolvedValue(runsPage);
  renderView({
    ...summary,
    state: {
      ...summary.state!,
      pause_reason: "auto",
      last_toggle: { enabled: false, by: "auto", reason: null, at: "2026-10-30T12:00:00Z" },
    },
  });
  expect(screen.getByRole("button", { name: "Resume" })).toBeEnabled();
  expect(screen.getByText(/^Paused by WTM on /)).toBeInTheDocument();
  cleanup();

  renderView({ ...summary, entry: { ...summary.entry, definition: null }, state: null });
  expect(screen.getByRole("button", { name: "Test run" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Enable" })).toBeDisabled();
});

it("records decisions, says whether live turns took them and revokes them", async () => {
  const decision = {
    id: "1a2b3c4d",
    text: "Never use define_method",
    by: "cli" as const,
    at: "2026-11-01T10:00:00Z",
  };
  vi.mocked(invoke).mockImplementation((command) =>
    Promise.resolve(
      command === "automation_decide"
        ? { state: summary.state, decision, steered: 2 }
        : command === "automation_revoke_decision"
          ? Promise.reject("demo has no decision 1a2b3c4d")
          : { runs: [], next_before: null }
    )
  );
  renderView({ ...summary, state: { ...summary.state!, decisions: [decision] } });
  fireEvent.click(screen.getByRole("tab", { name: "Decisions" }));
  expect(screen.getByText("Never use define_method")).toHaveClass("whitespace-pre-wrap");
  expect(screen.getByText(/^Recorded by /)).toBeInTheDocument();

  const record = screen.getByRole("button", { name: "Record decision" });
  expect(record).toBeDisabled();
  const field = screen.getByRole("textbox", { name: "New decision" });
  fireEvent.change(field, { target: { value: "  At most 10 open PRs " } });
  fireEvent.keyDown(field, { key: "Enter" });
  expect(invoke).not.toHaveBeenCalledWith("automation_decide", expect.anything());
  fireEvent.keyDown(field, { key: "Enter", metaKey: true });
  expect(await screen.findByText("Recorded; 2 turns in progress took it")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("automation_decide", {
    name: "pr-babysitter",
    text: "At most 10 open PRs",
    by: "user",
  });
  expect(field).toHaveValue("");
  expect(onChanged).toHaveBeenCalledTimes(1);

  fireEvent.click(screen.getByRole("button", { name: "Revoke" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("demo has no decision 1a2b3c4d");
  expect(invoke).toHaveBeenCalledWith("automation_revoke_decision", {
    name: "pr-babysitter",
    id: "1a2b3c4d",
  });
});

it("records a decision no live turn took and shows when there are none", async () => {
  vi.mocked(invoke).mockImplementation((command) =>
    Promise.resolve(
      command === "automation_decide"
        ? { state: summary.state, decision: {}, steered: 0 }
        : command === "automation_revoke_decision"
          ? summary.state
          : { runs: [], next_before: null }
    )
  );
  renderView();
  fireEvent.click(screen.getByRole("tab", { name: "Decisions" }));
  expect(screen.getByText("No decisions yet")).toBeInTheDocument();
  fireEvent.change(screen.getByRole("textbox", { name: "New decision" }), {
    target: { value: "Rebase" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Record decision" }));
  expect(await screen.findByText("Recorded; the next agent steps follow it")).toBeInTheDocument();
});

const campaign: AutomationSummary = {
  ...summary,
  entry: {
    ...summary.entry,
    definition: { ...summary.entry.definition!, selector: { maxNewItems: null } },
  },
};
const retirementNotice = () => screen.queryByRole("note", { name: "Campaign retirement" });

it("tells a campaign's owner it will be retired and shows its migration from there", async () => {
  answer({
    automation_items_list: [],
    automation_migration_preview: {
      status: "ready",
      hash: "h1",
      before: "selector: {}\n",
      after: "steps: []\n",
      notes: [],
    },
  });
  renderView(campaign);
  expect(retirementNotice()).toHaveTextContent("This one still works");
  expect(invoke).not.toHaveBeenCalledWith("automation_migration_preview", expect.anything());

  fireEvent.click(within(retirementNotice()!).getByRole("button", { name: "Migrate to routine" }));

  expect(screen.getByRole("tab", { name: "Definition" })).toHaveAttribute("aria-selected", "true");
  expect(await screen.findByText("-selector: {}")).toBeInTheDocument();
  expect(retirementNotice()).not.toBeInTheDocument();
  expect(invoke).not.toHaveBeenCalledWith("automation_migration_apply", expect.anything());

  fireEvent.click(screen.getByRole("tab", { name: "Runs" }));
  expect(retirementNotice()).toBeInTheDocument();
  fireEvent.click(screen.getByRole("tab", { name: "Definition" }));
  expect(screen.getByRole("button", { name: "Migrate to routine" })).toBeEnabled();
  expect(screen.queryByText("-selector: {}")).not.toBeInTheDocument();
});

it("shows no retirement notice on routines, migrated ones included, nor on archived campaigns", () => {
  vi.mocked(invoke).mockResolvedValue(runsPage);
  const archived = { by: "user" as const, at: "2026-10-30T12:00:00Z" };
  for (const entry of [
    summary.entry,
    { ...summary.entry, wasCampaign: true },
    { ...campaign.entry, archived },
  ]) {
    renderView({ ...summary, entry });
    expect(retirementNotice()).not.toBeInTheDocument();
    cleanup();
  }
});

it("archives after naming the automations that mention it, and explains a refusal", async () => {
  answer({
    automation_references: [{ automation: "release", files: ["scripts/next.sh", "AUTOMATION.md"] }],
    automation_archive: {},
  });
  renderView();

  const archive = screen.getByRole("button", { name: "Archive" });
  archive.focus();
  fireEvent.click(archive);
  expect(
    await screen.findByText("release mentions it in scripts/next.sh, AUTOMATION.md")
  ).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("automation_references", { name: "pr-babysitter" });
  fireEvent.click(screen.getByRole("button", { name: "Keep" }));
  expect(screen.queryByText(/release mentions it/)).not.toBeInTheDocument();
  expect(archive).toHaveFocus();
  expect(invoke).not.toHaveBeenCalledWith("automation_archive", expect.anything());

  fireEvent.click(screen.getByRole("button", { name: "Archive" }));
  const confirm = await screen.findByLabelText("Confirm archive");
  fireEvent.click(within(confirm).getByRole("button", { name: "Archive" }));
  await vi.waitFor(() => expect(onChanged).toHaveBeenCalledTimes(1));
  expect(invoke).toHaveBeenCalledWith("automation_archive", {
    name: "pr-babysitter",
    by: "user",
    force: true,
  });

  const refusal = "pr-babysitter has 1 active run; let them end or cancel them before archiving";
  answer({ automation_references: [], automation_archive: new Error(refusal) });
  fireEvent.click(screen.getByRole("button", { name: "Archive" }));
  const empty = await screen.findByLabelText("Confirm archive");
  expect(within(empty).queryByRole("listitem")).not.toBeInTheDocument();
  fireEvent.click(within(empty).getByRole("button", { name: "Archive" }));
  expect(await screen.findByText(refusal)).toHaveClass("select-text");
  expect(onChanged).toHaveBeenCalledTimes(1);
});

it("shows a reference lookup that failed on the archive button", async () => {
  answer({ automation_references: new Error("No automation named pr-babysitter") });
  renderView();
  fireEvent.click(screen.getByRole("button", { name: "Archive" }));
  expect(await screen.findByText("No automation named pr-babysitter")).toHaveClass("select-text");
  expect(screen.getByRole("button", { name: "Archive" })).toBeEnabled();
});

it("offers only unarchiving an archived automation and says who archived it", async () => {
  answer({ automation_unarchive: {} });
  renderView({
    ...summary,
    entry: { ...summary.entry, archived: { by: "cli", at: "2026-10-30T12:00:00Z" } },
  });
  expect(screen.getAllByText("Archived").length).toBeGreaterThan(0);
  expect(screen.getByText(/^by the CLI on /)).toBeInTheDocument();
  for (const name of ["Run now", "Test run", "Enable", "Archive"])
    expect(screen.queryByRole("button", { name })).not.toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: "Unarchive" }));
  await vi.waitFor(() => expect(onChanged).toHaveBeenCalled());
  expect(invoke).toHaveBeenCalledWith("automation_unarchive", {
    name: "pr-babysitter",
    by: "user",
  });

  answer({ automation_unarchive: new Error("No automation named pr-babysitter") });
  fireEvent.click(screen.getByRole("button", { name: "Unarchive" }));
  expect(await screen.findByText("No automation named pr-babysitter")).toBeInTheDocument();
});
