// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AutomationsModal } from "./AutomationsModal";
import { AutomationSummary } from "../../services/automations";
import { Task } from "../../types";
import { InboxItem } from "../../services/automationInbox";
import { useEditorOcclusion } from "../../hooks/useEditorOcclusion";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("../../hooks/useEditorOcclusion", () => ({ useEditorOcclusion: vi.fn() }));
vi.mock("../../hooks/useSlackEventsOff", () => ({ useSlackEventsOff: () => true }));

const summary = (name: string): AutomationSummary => ({
  entry: {
    name,
    path: `/automations/${name}/AUTOMATION.md`,
    definition: { name, description: null, trigger: { manual: true, schedule: null }, steps: [] },
    errors: [],
    warnings: [],
  },
  state: { enabled: true, pause_reason: null, next_run_at: null, consecutive_failures: 0 },
  stateError: null,
  latestRun: null,
});
const AUTOMATIONS = [summary("babysitter"), summary("nightly")];

afterEach(cleanup);
beforeEach(() => {
  vi.mocked(invoke).mockReset().mockResolvedValue({ runs: [], next_before: null });
});

const ENTRY: InboxItem = {
  key: "run:babysitter:1",
  automation: "babysitter",
  runId: "1",
  kind: "findings",
  title: "Findings to review",
  detail: "2 findings: PR #12 is red",
  at: 0,
  test: false,
  target: { taskId: "t1", agent: "claude", conversationId: "c1" },
  autoArchived: false,
  notify: true,
  read: false,
  archived: false,
};

const TASKS = [{ id: "t1" } as Task];

const openConversation = vi.fn(() => true);
const setRead = vi.fn();

function Harness({
  automations = AUTOMATIONS,
  error = null as string | null,
  items = [] as InboxItem[],
}) {
  const [open, setOpen] = useState(false);
  const [selected, setSelected] = useState<string | null>(null);
  const [inboxSelected, setInboxSelected] = useState(false);
  return (
    <>
      <button onClick={() => setOpen(true)}>Open automations</button>
      <AutomationsModal
        open={open}
        onClose={() => setOpen(false)}
        automations={automations}
        error={error}
        onChanged={() => {}}
        selectedName={selected}
        onSelect={(name) => {
          setSelected(name);
          setInboxSelected(false);
        }}
        editorApp="cursor"
        tasks={TASKS}
        inbox={{ items, unread: items.length, setRead, setArchived: vi.fn() }}
        inboxSelected={inboxSelected}
        onSelectInbox={() => setInboxSelected(true)}
        onOpenConversation={openConversation}
      />
    </>
  );
}

it("closes with Escape when focus is not inside the dialog", () => {
  render(<Harness />);
  const opener = screen.getByRole("button", { name: "Open automations" });
  opener.focus();
  fireEvent.click(opener);
  expect(screen.getByRole("dialog", { name: "Automations" })).toBeInTheDocument();
  expect(useEditorOcclusion).toHaveBeenLastCalledWith(true);
  document.body.focus();
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(screen.queryByRole("dialog", { name: "Automations" })).not.toBeInTheDocument();
  expect(opener).toHaveFocus();
});

it("closes from its close button", () => {
  render(<Harness />);
  fireEvent.click(screen.getByRole("button", { name: "Open automations" }));
  fireEvent.click(screen.getByRole("button", { name: "Close Automations" }));
  expect(screen.queryByRole("dialog", { name: "Automations" })).not.toBeInTheDocument();
});

it("shows the first automation's detail, focused, and switches with the list", () => {
  render(<Harness />);
  fireEvent.click(screen.getByRole("button", { name: "Open automations" }));
  const first = screen.getByRole("tab", { name: /babysitter/ });
  expect(first).toHaveFocus();
  expect(screen.getByRole("heading", { name: "babysitter" })).toBeInTheDocument();
  fireEvent.keyDown(first, { key: "ArrowDown" });
  expect(screen.getByRole("heading", { name: "nightly" })).toBeInTheDocument();
  expect(screen.getByRole("tabpanel", { name: /nightly/ })).toBeInTheDocument();
});

it("shows the first listed automation, or the first archived one when none is listed", () => {
  const archived = summary("archived-campaign");
  archived.entry.archived = { by: "user", at: "2026-10-30T12:00:00Z" };
  render(<Harness automations={[archived, ...AUTOMATIONS]} />);
  fireEvent.click(screen.getByRole("button", { name: "Open automations" }));
  expect(screen.getByRole("heading", { name: "babysitter" })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Archived automations (1)" })).toBeInTheDocument();
  cleanup();

  render(<Harness automations={[archived]} />);
  fireEvent.click(screen.getByRole("button", { name: "Open automations" }));
  expect(screen.getByRole("heading", { name: "archived-campaign" })).toBeInTheDocument();
});

it("opens an Inbox entry's conversation from the Inbox tab", () => {
  render(<Harness items={[ENTRY]} />);
  fireEvent.click(screen.getByRole("button", { name: "Open automations" }));
  const inbox = screen.getByRole("tab", { name: /Inbox/ });
  expect(inbox).toHaveTextContent("1 unread");
  fireEvent.keyDown(screen.getByRole("tab", { name: /babysitter/ }), { key: "ArrowUp" });
  expect(inbox).toHaveFocus();
  expect(screen.getByRole("tabpanel", { name: "Inbox" })).toBeInTheDocument();
  expect(screen.getByRole("alert")).toHaveTextContent("Slack turned off your Slack app's events");

  fireEvent.click(screen.getByRole("button", { name: "Unread: Findings to review" }));

  expect(setRead).toHaveBeenCalledWith([ENTRY.key], true);
  expect(openConversation).toHaveBeenCalledWith(ENTRY.target);
});

it("shows the run of an Inbox entry without a task, until the window closes", async () => {
  const run = (id: string, outcome: string) => ({
    id,
    trigger: null,
    status: "completed",
    outcome,
    claimed_at_ms: Number(id),
    items: [{ id: "routine", title: null, status: "completed", phase: null, steps: [] }],
  });
  vi.mocked(invoke).mockResolvedValue({
    runs: [run("2", "noop"), run("1", "reported")],
    next_before: null,
  });
  render(<Harness items={[{ ...ENTRY, automation: "nightly", target: null }]} />);
  fireEvent.click(screen.getByRole("button", { name: "Open automations" }));
  fireEvent.click(screen.getByRole("tab", { name: /Inbox/ }));

  fireEvent.click(screen.getByRole("button", { name: "Unread: Findings to review" }));

  expect(screen.getByRole("heading", { name: "nightly" })).toBeInTheDocument();
  expect(screen.getByRole("tab", { name: "Pipeline" })).toHaveAttribute("aria-selected", "true");
  expect(await screen.findByRole("combobox", { name: "Run" })).toHaveValue("1");

  fireEvent.click(screen.getByRole("button", { name: "Close Automations" }));
  fireEvent.click(screen.getByRole("button", { name: "Open automations" }));
  expect(screen.getByRole("heading", { name: "nightly" })).toBeInTheDocument();
  expect(screen.getByRole("tab", { name: "Runs" })).toHaveAttribute("aria-selected", "true");
});

it("shows the empty state and selectable load errors", () => {
  const { rerender } = render(<Harness automations={[]} />);
  fireEvent.click(screen.getByRole("button", { name: "Open automations" }));
  expect(screen.getByText("No automations yet")).toBeInTheDocument();
  rerender(<Harness automations={[]} error="Could not read /automations: denied" />);
  expect(screen.getByText("Could not read /automations: denied")).toHaveClass("select-text");
  expect(screen.queryByText("No automations yet")).not.toBeInTheDocument();
});

it("answers an approval from the Inbox as the owner", async () => {
  const approval: InboxItem = {
    ...ENTRY,
    key: "approval:babysitter:routine:ship:7:1",
    kind: "approval",
    title: "Ship it?",
    approval: {
      runId: "7",
      item: "routine",
      step: "ship",
      attempt: 1,
      params: {},
      timeoutAt: null,
      default: null,
      answer: null,
    },
  };
  render(<Harness items={[approval]} />);
  fireEvent.click(screen.getByRole("button", { name: "Open automations" }));
  fireEvent.keyDown(screen.getByRole("tab", { name: /babysitter/ }), { key: "ArrowUp" });

  fireEvent.click(screen.getByRole("button", { name: "Approve" }));

  expect(invoke).toHaveBeenCalledWith("automation_signal", {
    signal: {
      name: "babysitter",
      runId: "7",
      step: "ship",
      item: "routine",
      payload: { decision: "approve" },
      by: "user",
    },
  });
  await screen.findByRole("button", { name: "Approve" });
});

it("continues an item past its cost limit from the Inbox as the owner", async () => {
  const stopped: InboxItem = {
    ...ENTRY,
    key: "cost_limit:babysitter:7:routine:0",
    kind: "cost_limit",
    title: "Reached its cost limit at fix",
    runId: "7",
    costLimit: { item: "routine", limit: 5 },
  };
  render(<Harness items={[stopped]} />);
  fireEvent.click(screen.getByRole("button", { name: "Open automations" }));
  fireEvent.keyDown(screen.getByRole("tab", { name: /babysitter/ }), { key: "ArrowUp" });

  fireEvent.click(screen.getByRole("button", { name: "Continue with another $5.00" }));

  expect(invoke).toHaveBeenCalledWith("automation_retry", {
    target: { name: "babysitter", runId: "7", item: "routine", by: "user" },
    definition: "current",
  });
  await screen.findByRole("button", { name: "Continue with another $5.00" });
});

async function editSteps() {
  const { definition } = summary("babysitter").entry;
  const editable = (name: string): AutomationSummary => ({
    ...summary(name),
    entry: { ...summary(name).entry, definition: { ...definition!, name } },
  });
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === "agents_catalog") return [];
    if (command === "automation_steps_source")
      return { hash: "h1", steps: [{ id: "verify", command: ["scripts/verify"] }] };
    if (command === "automation_steps_save") return { status: "saved", entry: {} };
    if (command === "automation_run_start") return { run_id: "9", status: "running" };
    return { runs: [], next_before: null };
  });
  render(<Harness automations={[editable("babysitter"), editable("nightly")]} />);
  fireEvent.click(screen.getByRole("button", { name: "Open automations" }));
  fireEvent.click(screen.getByRole("tab", { name: "Pipeline" }));
  fireEvent.click(await screen.findByRole("button", { name: "Edit steps" }));
  await screen.findByLabelText("Label");
}

const editLabel = () =>
  fireEvent.change(screen.getByLabelText("Label"), { target: { value: "Check" } });
const confirmation = () => screen.queryByRole("alertdialog", { name: "Unsaved changes" });
const automationsDialog = () => screen.queryByRole("dialog", { name: "Automations" });

it.each<[string, () => void]>([
  ["Escape", () => fireEvent.keyDown(document.body, { key: "Escape" })],
  ["a click outside", () => fireEvent.click(automationsDialog()!.parentElement!)],
  ["the close button", () => fireEvent.click(screen.getByLabelText("Close Automations"))],
  ["another automation", () => fireEvent.click(screen.getByRole("tab", { name: /nightly/ }))],
  ["the Inbox", () => fireEvent.click(screen.getByRole("tab", { name: /Inbox/ }))],
  ["another tab", () => fireEvent.click(screen.getByRole("tab", { name: "Runs" }))],
])("asks before losing unsaved steps with %s", async (_, exit) => {
  await editSteps();
  editLabel();

  exit();
  expect(confirmation()).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Keep editing" })).toHaveFocus();
  fireEvent.click(screen.getByRole("button", { name: "Keep editing" }));
  expect(confirmation()).not.toBeInTheDocument();
  expect(screen.getByLabelText("Label")).toHaveValue("Check");

  exit();
  fireEvent.click(within(confirmation()!).getByRole("button", { name: "Discard" }));
  expect(confirmation()).not.toBeInTheDocument();
  expect(screen.queryByLabelText("Label")).not.toBeInTheDocument();
});

it("closes without asking when the steps have no changes", async () => {
  await editSteps();
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(automationsDialog()).not.toBeInTheDocument();
});

it("asks before losing a step id that is still being typed", async () => {
  await editSteps();
  fireEvent.change(screen.getByLabelText("Id"), { target: { value: "check" } });
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(confirmation()).toBeInTheDocument();
});

it("stops asking once the steps are saved", async () => {
  await editSteps();
  editLabel();
  fireEvent.keyDown(document.body, { key: "Escape" });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await screen.findByRole("button", { name: "Edit steps" });
  await waitFor(() => expect(confirmation()).not.toBeInTheDocument());
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(automationsDialog()).not.toBeInTheDocument();
});

it("keeps unsaved steps when the automation is run or its own tab is chosen again", async () => {
  await editSteps();
  editLabel();
  fireEvent.click(screen.getByRole("button", { name: "Test run" }));
  await screen.findByText(/^Test run .* started$/);
  fireEvent.click(screen.getByRole("tab", { name: /babysitter/ }));
  fireEvent.click(screen.getByRole("tab", { name: "Pipeline" }));
  expect(confirmation()).not.toBeInTheDocument();
  expect(screen.getByLabelText("Label")).toHaveValue("Check");
});

it("keeps editing with Escape while it asks", async () => {
  await editSteps();
  editLabel();
  fireEvent.click(screen.getByRole("tab", { name: "Runs" }));
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(confirmation()).not.toBeInTheDocument();
  expect(screen.getByLabelText("Label")).toHaveValue("Check");
});

it.each([
  ["the detail tabs", "Pipeline", "ArrowRight", "Decisions"],
  ["the automation list", /babysitter/, "ArrowDown", /nightly/],
])("moves the focus in %s only when the steps are discarded", async (_, from, key, to) => {
  await editSteps();
  editLabel();
  const current = screen.getByRole("tab", { name: from });
  const next = screen.getByRole("tab", { name: to });
  current.focus();

  fireEvent.keyDown(current, { key });
  fireEvent.click(screen.getByRole("button", { name: "Keep editing" }));
  await waitFor(() => expect(current).toHaveFocus());

  fireEvent.keyDown(current, { key });
  fireEvent.click(within(confirmation()!).getByRole("button", { name: "Discard" }));
  await waitFor(() => expect(confirmation()).not.toBeInTheDocument());
  expect(next).toHaveFocus();
  expect(next).toHaveAttribute("aria-selected", "true");
});
