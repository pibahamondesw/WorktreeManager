// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import App from "./App";
import { ZoomControls } from "./components/ui/ZoomControls";
import { DEFAULT_STATE, Task, Workspace } from "./types";
import type { useStore } from "./hooks/useStore";
import type { useCliBridge } from "./hooks/useCliBridge";
import type { AppBridge } from "./services/cliBridge";
import { useState } from "react";
import type { InboxItem } from "./services/automationInbox";
import { takeRequestedChatIntent } from "./embedded/chatIntents";
import type { AgentActivities } from "./services/agentActivity";
import type { TerminalStatus } from "./services/terminal";

vi.mock("./hooks/useTaskProjects", () => ({ useTaskProjects: vi.fn() }));

const mocks = vi.hoisted(() => ({
  selectWorkspace: vi.fn(),
  updateAlerts: vi.fn(),
  cliApp: undefined as AppBridge | undefined,
  historyBack: vi.fn(),
  historyForward: vi.fn(),
  visits: [] as unknown[],
  historyJumpTo: vi.fn(),
  historyToward: vi.fn<(direction: number) => { index: number; entry: unknown }[]>(),
  recordWorkspaceVisit: vi.fn(),
  recordTaskVisit: vi.fn(),
  historyParams: { onNavigate: (() => undefined) as (entry: unknown) => void },
  activities: {} as AgentActivities,
  sessions: {} as Record<string, TerminalStatus>,
  useStore:
    vi.fn<
      () => Partial<ReturnType<typeof useStore>> & Pick<ReturnType<typeof useStore>, "state">
    >(),
  useDoctor: vi.fn(),
  listen:
    vi.fn<(event: string, callback: (event: { payload: string }) => void) => Promise<() => void>>(),
  unlisten: vi.fn(),
  invoke: vi.fn(),
  inbox: {
    items: [] as InboxItem[],
    openEntry: (() => undefined) as (item: InboxItem) => void,
  },
}));

vi.mock("./hooks/useAutomationInbox", () => ({
  useAutomationInbox: (_: unknown, onOpenEntry: (item: InboxItem) => void) => {
    mocks.inbox.openEntry = onOpenEntry;
    const unread = mocks.inbox.items.filter((item) => !item.read).length;
    return {
      items: mocks.inbox.items,
      unread,
      badge: unread,
      setRead: vi.fn(),
      setArchived: vi.fn(),
    };
  },
}));

vi.mock("@tauri-apps/api/event", () => ({ listen: mocks.listen }));
vi.mock("@tauri-apps/api/core", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@tauri-apps/api/core")>()),
  invoke: mocks.invoke,
}));

vi.mock("./hooks/useStore", () => ({ useStore: mocks.useStore }));
vi.mock("./hooks/useCliBridge", () => ({
  useCliBridge: (...[, , , , app]: Parameters<typeof useCliBridge>) => {
    mocks.cliApp = app;
  },
}));
vi.mock("./hooks/useUpdater", () => ({ useUpdater: vi.fn() }));
vi.mock("./hooks/useNavigationHistory", () => ({
  useNavigationHistory: (params: { onNavigate: (entry: unknown) => void }) => ({
    ...(mocks.historyParams = params),
    entries: [],
    visits: mocks.visits,
    canGoBack: true,
    canGoForward: true,
    back: mocks.historyBack,
    forward: mocks.historyForward,
    jumpTo: mocks.historyJumpTo,
    toward: mocks.historyToward,
    recordWorkspaceVisit: mocks.recordWorkspaceVisit,
    recordTaskVisit: mocks.recordTaskVisit,
  }),
}));
vi.mock("./hooks/useWindowDrag", () => ({ useWindowDrag: vi.fn() }));
vi.mock("./hooks/useLinearOrgKeyBackfill", () => ({ useLinearOrgKeyBackfill: vi.fn() }));
vi.mock("./hooks/useAgentSessions", () => ({ useAgentSessions: () => mocks.sessions }));
vi.mock("./hooks/useAgentActivity", () => ({
  useAgentActivity: () => ({
    activities: mocks.activities,
    handleAgentEvent: vi.fn(),
    alerts: { sounds: {}, notifications: {} },
    updateAlerts: mocks.updateAlerts,
  }),
}));
// Shells out and calls Linear; keep it out of a render test.
vi.mock("./hooks/useDoctor", () => ({
  useDoctor: mocks.useDoctor,
}));
vi.mock("./components/setup/SetupWizard", () => ({ SetupWizard: () => null }));
vi.mock("./components/sidebar/WorkspaceList", () => ({
  WorkspaceList: ({
    workspaces,
    onSelect,
    onOpenSettings,
    onOpenAutomations,
  }: {
    workspaces: Workspace[];
    onSelect: (workspaceId: string) => void;
    onOpenSettings: () => void;
    onOpenAutomations: () => void;
  }) => (
    <>
      {workspaces.map((workspace) => (
        <button key={workspace.id} onClick={() => onSelect(workspace.id)}>
          Workspace {workspace.name}
        </button>
      ))}
      <button onClick={onOpenSettings}>Settings</button>
      <button onClick={onOpenAutomations}>Automations</button>
    </>
  ),
}));
vi.mock("./components/worktree/WorktreeList", () => ({
  WorktreeList: ({
    tasks,
    workspace,
    openedTask,
    onOpenTask,
    navigation,
  }: {
    tasks: Task[];
    workspace: Workspace;
    openedTask: { taskId: string } | null;
    onOpenTask: (task: Task) => Promise<boolean>;
    navigation: {
      locationsToward: (direction: -1) => { label: string; index: number; entry: unknown }[];
      goToLocation: (index: number, entry: unknown) => void;
    };
  }) => (
    <>
      {navigation.locationsToward(-1).map((location) => (
        <button
          key={location.label}
          onClick={() => navigation.goToLocation(location.index, location.entry)}
        >
          Previous: {location.label}
        </button>
      ))}
      <div>{openedTask ? "Task surface" : "Tasks"}</div>
      <div>Current workspace: {workspace.name}</div>
      {tasks[0] && <button onClick={() => void onOpenTask(tasks[0])}>Open task</button>}
    </>
  ),
}));
vi.mock("./components/search/QuickSearchModal", () => ({
  QuickSearchModal: ({
    open,
    onWorkspaceAction,
  }: {
    open: boolean;
    onWorkspaceAction: (action: { kind: "automations" }) => void;
  }) => (
    <>
      {open && <div role="dialog">Task search</div>}
      <button onClick={() => onWorkspaceAction({ kind: "automations" })}>
        Palette: Automations
      </button>
    </>
  ),
}));

const workspaces = [
  { id: "first", name: "First", repos: [] },
  { id: "second", name: "Second", repos: [] },
];

beforeEach(() => {
  localStorage.clear();
  mocks.selectWorkspace.mockClear();
  mocks.historyBack.mockClear();
  mocks.historyForward.mockClear();
  mocks.recordWorkspaceVisit.mockClear();
  mocks.recordTaskVisit.mockClear();
  mocks.historyJumpTo.mockClear();
  mocks.historyToward.mockReset().mockReturnValue([]);
  mocks.visits = [];
  mocks.activities = {};
  mocks.sessions = {};
  mocks.listen.mockReset().mockResolvedValue(mocks.unlisten);
  mocks.unlisten.mockReset();
  mocks.invoke
    .mockReset()
    .mockImplementation((command: string) =>
      Promise.resolve(command.endsWith("_list") ? [] : undefined)
    );
  mocks.useDoctor.mockReturnValue({ report: null, running: false, recheck: vi.fn() });
  mocks.useStore.mockReturnValue({
    state: {
      ...DEFAULT_STATE,
      setup: { ...DEFAULT_STATE.setup, isComplete: true },
      workspaces,
      selectedWorkspaceId: "second",
    },
    selectedWorkspace: workspaces[1],
    selectedTasks: [],
    selectWorkspace: mocks.selectWorkspace,
    autoShelve: { inactiveDays: 30, since: null },
    autoDeleteFinished: { finishedDays: null, since: null },
  });
});
afterEach(() => {
  cleanup();
  delete (document as Partial<Document>).startViewTransition;
});

describe("unified settings", () => {
  it("opens with Cmd+S while the sidebar is collapsed and closes with Escape", () => {
    mocks.useStore.mockReturnValue({ ...mocks.useStore(), sidebarCollapsed: true });
    const view = render(<App />);
    fireEvent.keyDown(window, { key: "s", metaKey: true });
    expect(view.getByRole("dialog", { name: "Settings" })).toBeTruthy();
    expect(view.getByRole("tab", { name: "Theme" }).getAttribute("aria-selected")).toBe("true");
    fireEvent.keyDown(document, { key: "Escape" });
    expect(view.queryByRole("dialog", { name: "Settings" })).toBeNull();
  });

  it("opens the task search above Settings", async () => {
    const view = render(<App />);
    fireEvent.click(view.getByRole("button", { name: "Settings" }));
    await act(async () => latestNavigate()({ payload: "search" }));
    expect(view.getAllByRole("dialog").at(-1)!.textContent).toBe("Task search");
  });

  it("saves the agent alerts it changes", () => {
    const view = render(<App />);
    fireEvent.click(view.getByRole("button", { name: "Settings" }));
    fireEvent.click(view.getByRole("tab", { name: "Agent alerts" }));
    fireEvent.click(view.getAllByRole("switch")[0]);
    expect(mocks.updateAlerts).toHaveBeenCalledOnce();
  });

  it("keeps Cmd+S in text fields and terminals available to their own content", () => {
    const view = render(<App />);
    const terminal = document.createElement("div");
    terminal.className = "xterm";
    const input = document.createElement("textarea");
    terminal.appendChild(input);
    view.container.appendChild(terminal);
    fireEvent.keyDown(input, { key: "s", metaKey: true });
    expect(view.queryByRole("dialog", { name: "Settings" })).toBeNull();
  });
});

it("checks the dependencies again when the CLI changes the vault", async () => {
  const recheck = vi.fn();
  mocks.useDoctor.mockReturnValue({ report: null, running: false, recheck });
  const store = mocks.useStore();
  const vault = { enabled: true, path: "/vault" };
  const updateVault = vi.fn().mockResolvedValue(undefined);
  mocks.useStore.mockReturnValue({
    ...store,
    updateVault,
    operations: { getState: () => ({ ...store.state, vault }) } as ReturnType<
      typeof useStore
    >["operations"],
  });
  render(<App />);
  await act(async () => mocks.cliApp?.settings?.updateVault(vault));
  expect(updateVault).toHaveBeenCalledWith(vault);
  expect(recheck).toHaveBeenCalledWith(
    expect.objectContaining({ vaultEnabled: true, vaultPath: "/vault" })
  );
});

describe("CLI navigation", () => {
  it("shows a task's card, whatever surface its agent last used", () => {
    const task: Task = {
      id: "t1",
      workspaceId: "second",
      branchName: "feature",
      createdAt: "2026-01-01T00:00:00.000Z",
      members: [],
    };
    mocks.activities = {
      t1: { state: "done", agent: "claude", surface: "external", unread: true, at: 1 },
    } as AgentActivities;
    render(<App />);
    mocks.invoke.mockClear();
    act(() => mocks.cliApp?.navigation?.openTask(task));
    expect(mocks.recordTaskVisit).toHaveBeenCalledWith(task);
    expect(mocks.invoke.mock.calls.filter(([command]) => /open/.test(String(command)))).toEqual([]);
  });

  it("shows a workspace over the settings that were open", () => {
    const view = render(<App />);
    fireEvent.click(view.getByRole("button", { name: "Settings" }));
    expect(view.getByRole("dialog")).toBeTruthy();
    act(() => mocks.cliApp?.navigation?.selectWorkspace("first"));
    expect(view.queryByRole("dialog")).toBeNull();
    expect(mocks.selectWorkspace).toHaveBeenCalledWith("first");
  });
});

describe("native editor navigation", () => {
  it("opens task search from the native editor event", async () => {
    const view = render(<App />);
    expect(mocks.listen).toHaveBeenCalledWith("editor-navigate", expect.any(Function));
    expect(view.queryByRole("dialog")).toBeNull();
    const notify = mocks.listen.mock.calls.find(([event]) => event === "editor-navigate")![1];
    await act(async () => notify({ payload: "search" }));
    expect(view.getByRole("dialog").textContent).toBe("Task search");
  });

  it("releases a native subscription that finishes registering after unmount", async () => {
    let registered!: (stop: () => void) => void;
    const stop = vi.fn();
    mocks.listen.mockImplementation((event) =>
      event === "editor-navigate"
        ? new Promise<() => void>((resolve) => {
            registered = resolve;
          })
        : Promise.resolve(mocks.unlisten)
    );
    const view = render(<App />);
    view.unmount();
    expect(stop).not.toHaveBeenCalled();
    await act(async () => registered(stop));
    expect(stop).toHaveBeenCalledOnce();
  });
});

describe("workspace keyboard navigation with zoom mounted", () => {
  it("maps Cmd+0 to the first workspace without changing zoom", () => {
    render(
      <>
        <App />
        <ZoomControls />
      </>
    );
    fireEvent.keyDown(window, { key: "+", code: "Equal", metaKey: true });
    expect(document.documentElement.style.getPropertyValue("--ui-zoom")).toBe("1.1");
    fireEvent.keyDown(window, { key: "0", code: "Digit0", metaKey: true });
    expect(mocks.selectWorkspace).toHaveBeenCalledExactlyOnceWith("first");
    expect(document.documentElement.style.getPropertyValue("--ui-zoom")).toBe("1.1");
  });

  it("uses the current sidebar order after workspaces are reordered", () => {
    const { rerender } = render(
      <>
        <App />
        <ZoomControls />
      </>
    );
    const store = mocks.useStore();
    mocks.useStore.mockReturnValue({
      ...store,
      state: {
        ...store.state,
        workspaces: [...workspaces].reverse(),
        selectedWorkspaceId: "first",
      },
    });
    rerender(
      <>
        <App />
        <ZoomControls />
      </>
    );
    fireEvent.keyDown(window, { key: "0", code: "Digit0", metaKey: true });
    expect(mocks.selectWorkspace).toHaveBeenCalledExactlyOnceWith("second");
  });

  it("ignores indices with no workspace", () => {
    render(
      <>
        <App />
        <ZoomControls />
      </>
    );
    fireEvent.keyDown(window, { key: "9", code: "Digit9", metaKey: true });
    expect(mocks.selectWorkspace).not.toHaveBeenCalled();
  });
});

describe("workspace task-surface navigation", () => {
  const task: Task = {
    id: "task",
    workspaceId: "second",
    branchName: "feature/task",
    members: [],
    createdAt: "2026-09-24T00:00:00Z",
  };

  it.each(["click", "keyboard command", "history"])(
    "opens another workspace without a return-to-task animation on %s",
    async (source) => {
      const store = mocks.useStore();
      mocks.useStore.mockImplementation(function useTestStore() {
        const [selectedWorkspaceId, setSelectedWorkspaceId] = useState("second");
        return {
          ...store,
          state: { ...store.state, selectedWorkspaceId, tasks: [task] },
          selectedWorkspace: workspaces.find((workspace) => workspace.id === selectedWorkspaceId),
          selectedTasks: selectedWorkspaceId === task.workspaceId ? [task] : [],
          editorApp: "vscode-web",
          selectWorkspace: (workspaceId) => {
            mocks.selectWorkspace(workspaceId);
            void Promise.resolve().then(() => setSelectedWorkspaceId(workspaceId));
          },
        };
      });
      const view = render(<App />);
      fireEvent.click(view.getByRole("button", { name: "Open task" }));
      expect(await view.findByText("Task surface")).toBeTruthy();
      const startViewTransition = vi.fn(() => ({ finished: Promise.resolve() }) as ViewTransition);
      document.startViewTransition = startViewTransition;
      mocks.recordWorkspaceVisit.mockClear();

      if (source === "click") {
        fireEvent.click(view.getByRole("button", { name: "Workspace First" }));
      } else if (source === "keyboard command") {
        fireEvent.keyDown(window, { key: "0", code: "Digit0", metaKey: true });
      } else {
        act(() =>
          mocks.historyParams.onNavigate({ kind: "workspace", workspaceId: "first", at: "" })
        );
      }

      expect(startViewTransition).not.toHaveBeenCalled();
      expect(await view.findByText("Current workspace: First")).toBeTruthy();
      expect(view.getByText("Tasks")).toBeTruthy();
      expect(mocks.selectWorkspace).toHaveBeenCalledExactlyOnceWith("first");
      if (source === "history") expect(mocks.recordWorkspaceVisit).not.toHaveBeenCalled();
      else expect(mocks.recordWorkspaceVisit).toHaveBeenCalledExactlyOnceWith("first");
      expect(mocks.invoke).not.toHaveBeenCalledWith("vscode_close", expect.anything());
    }
  );

  it.each(["click", "keyboard command"])(
    "returns to tasks and records history on current-workspace %s",
    async (source) => {
      const store = mocks.useStore();
      mocks.useStore.mockReturnValue({
        ...store,
        state: { ...store.state, tasks: [task] },
        selectedTasks: [task],
        editorApp: "vscode-web",
      });
      const view = render(<App />);
      fireEvent.click(view.getByRole("button", { name: "Open task" }));
      expect(await view.findByText("Task surface")).toBeTruthy();
      mocks.recordWorkspaceVisit.mockClear();

      if (source === "click") {
        fireEvent.click(view.getByRole("button", { name: "Workspace Second" }));
      } else {
        fireEvent.keyDown(window, { key: "1", code: "Digit1", metaKey: true });
      }

      expect(view.getByText("Tasks")).toBeTruthy();
      expect(mocks.selectWorkspace).not.toHaveBeenCalled();
      expect(mocks.recordWorkspaceVisit).toHaveBeenCalledExactlyOnceWith("second");
    }
  );
});

describe("automations overlay", () => {
  it("opens over the open task and closes with Escape while focus stays outside it", async () => {
    const task: Task = {
      id: "task",
      workspaceId: "second",
      branchName: "feature/task",
      members: [],
      createdAt: "2026-09-24T00:00:00Z",
    };
    const store = mocks.useStore();
    mocks.useStore.mockReturnValue({
      ...store,
      state: { ...store.state, tasks: [task] },
      selectedTasks: [task],
      editorApp: "vscode-web",
    });
    const view = render(<App />);
    fireEvent.click(view.getByRole("button", { name: "Open task" }));
    expect(await view.findByText("Task surface")).toBeTruthy();

    fireEvent.click(view.getByRole("button", { name: "Automations" }));
    expect(view.getByRole("dialog", { name: "Automations" })).toBeTruthy();
    expect(view.getByText("Task surface")).toBeTruthy();
    view.getByRole("button", { name: "Automations" }).focus();
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(view.queryByRole("dialog", { name: "Automations" })).toBeNull();
    expect(view.getByText("Task surface")).toBeTruthy();
    expect(mocks.invoke).not.toHaveBeenCalledWith("vscode_close", expect.anything());
  });

  it("opens from the command palette", () => {
    const view = render(<App />);
    fireEvent.click(view.getByRole("button", { name: "Palette: Automations" }));
    expect(view.getByRole("dialog", { name: "Automations" })).toBeTruthy();
  });

  const inboxEntry = (target: InboxItem["target"]): InboxItem => ({
    key: "run:demo:1",
    automation: "demo",
    runId: "1",
    kind: "findings",
    title: "Findings to review",
    detail: null,
    at: 0,
    test: false,
    target,
    autoArchived: false,
    notify: true,
    read: false,
    archived: false,
  });

  it("closes over an Inbox entry and resumes its conversation in the task's chat", async () => {
    const task: Task = {
      id: "task",
      workspaceId: "second",
      branchName: "feature/task",
      members: [],
      createdAt: "2026-09-24T00:00:00Z",
    };
    const store = mocks.useStore();
    mocks.useStore.mockReturnValue({ ...store, state: { ...store.state, tasks: [task] } });
    mocks.inbox.items = [inboxEntry({ taskId: "task", agent: "claude", conversationId: "c1" })];
    const view = render(<App />);
    fireEvent.click(view.getByRole("button", { name: "Automations" }));
    fireEvent.click(view.getByRole("button", { name: "Unread: Findings to review" }));

    expect(view.queryByRole("dialog", { name: "Automations" })).toBeNull();
    expect(await view.findByText("Task surface")).toBeTruthy();
    expect(takeRequestedChatIntent("task")).toEqual({
      agent: "claude",
      mode: "restart",
      conversation: "c1",
    });
    mocks.inbox.items = [];
  });

  describe("with unsaved steps", () => {
    const task: Task = {
      id: "task",
      workspaceId: "second",
      branchName: "feature/task",
      members: [],
      createdAt: "2026-09-24T00:00:00Z",
    };
    const entry = {
      name: "demo",
      path: "/automations/demo/AUTOMATION.md",
      definition: {
        name: "demo",
        description: null,
        trigger: { manual: true, schedule: null },
        steps: [],
      },
      errors: [],
      warnings: [],
    };

    async function editSteps() {
      const store = mocks.useStore();
      mocks.useStore.mockReturnValue({ ...store, state: { ...store.state, tasks: [task] } });
      mocks.sessions = { task: { kind: "exited", code: 1 } };
      mocks.invoke.mockImplementation((command: string) => {
        if (command === "automations_list") return Promise.resolve([entry]);
        if (command === "automation_steps_source")
          return Promise.resolve({ hash: "h1", steps: [{ id: "verify", command: ["verify"] }] });
        if (command === "automation_runs_list")
          return Promise.resolve({ runs: [], next_before: null });
        return Promise.resolve(command.endsWith("_list") ? [] : undefined);
      });
      const view = render(<App />);
      fireEvent.click(view.getByRole("button", { name: "Automations" }));
      fireEvent.click(await view.findByRole("tab", { name: /demo/ }));
      fireEvent.click(view.getByRole("tab", { name: "Pipeline" }));
      fireEvent.click(await view.findByRole("button", { name: "Edit steps" }));
      fireEvent.change(await view.findByLabelText("Label"), { target: { value: "Check" } });
      return view;
    }

    it.each<[string, () => void, () => void]>([
      [
        "wtm opens a task",
        () => mocks.cliApp?.navigation?.openTask(task),
        () => expect(mocks.recordTaskVisit).toHaveBeenCalledWith(task),
      ],
      [
        "wtm selects a workspace",
        () => mocks.cliApp?.navigation?.selectWorkspace("first"),
        () => expect(mocks.selectWorkspace).toHaveBeenCalledWith("first"),
      ],
      [
        "a task shortcut",
        () => latestNavigate()({ payload: "attention-next" }),
        () => expect(mocks.recordTaskVisit).toHaveBeenCalledWith(task),
      ],
    ])("asks before %s", async (_, navigate, expectNavigated) => {
      const view = await editSteps();
      mocks.recordTaskVisit.mockClear();
      act(navigate);
      fireEvent.click(view.getByRole("button", { name: "Keep editing" }));
      expect((view.getByLabelText("Label") as HTMLInputElement).value).toBe("Check");
      expect(mocks.recordTaskVisit).not.toHaveBeenCalled();
      expect(mocks.selectWorkspace).not.toHaveBeenCalled();

      act(navigate);
      fireEvent.click(
        within(view.getByRole("alertdialog")).getByRole("button", { name: "Discard" })
      );
      expect(view.queryByRole("dialog", { name: "Automations" })).toBeNull();
      await waitFor(expectNavigated);
    });

    it("asks before a notification shows its Inbox entry", async () => {
      const view = await editSteps();
      const entry = inboxEntry({ taskId: "gone", agent: "claude", conversationId: null });
      act(() => mocks.inbox.openEntry(entry));
      expect(view.getByLabelText("Label")).toBeTruthy();
      fireEvent.click(
        within(view.getByRole("alertdialog")).getByRole("button", { name: "Discard" })
      );
      expect(view.getByRole("tabpanel", { name: "Inbox" })).toBeTruthy();
      expect(view.queryByRole("alertdialog")).toBeNull();
    });
  });

  it("opens an approval's notification on its Inbox entry, not its task", async () => {
    const task: Task = {
      id: "task",
      workspaceId: "second",
      branchName: "feature/task",
      members: [],
      createdAt: "2026-09-24T00:00:00Z",
    };
    const store = mocks.useStore();
    mocks.useStore.mockReturnValue({ ...store, state: { ...store.state, tasks: [task] } });
    const approval: InboxItem = {
      ...inboxEntry({ taskId: "task", agent: null, conversationId: null }),
      key: "approval:demo:routine:ship:1:1",
      kind: "approval",
      title: "Ship it?",
    };
    mocks.inbox.items = [approval];
    const view = render(<App />);
    act(() => mocks.inbox.openEntry(approval));

    expect(view.getByRole("tabpanel", { name: "Inbox" })).toBeTruthy();
    expect(view.queryByText("Task surface")).toBeNull();
    await waitFor(() =>
      expect(view.getByRole("button", { name: "Unread: Ship it?" })).toBe(document.activeElement)
    );
    mocks.inbox.items = [];
  });

  it("opens the Inbox for a clicked notification whose task is gone", () => {
    mocks.inbox.items = [inboxEntry({ taskId: "gone", agent: "claude", conversationId: null })];
    const view = render(<App />);
    act(() => mocks.inbox.openEntry(mocks.inbox.items[0]));
    expect(view.getByRole("dialog", { name: "Automations" })).toBeTruthy();
    expect(view.getByRole("tabpanel", { name: "Inbox" })).toBeTruthy();
    mocks.inbox.items = [];
  });
});

describe("doctor alerts", () => {
  it.each([true, false])(
    "rechecks Codex vault setup after repair (success: %s)",
    async (success) => {
      const repairVaultAgents = success
        ? vi.fn().mockResolvedValue(undefined)
        : vi.fn().mockRejectedValue(new Error("Permission denied"));
      const recheck = vi.fn().mockResolvedValue(undefined);
      const store = mocks.useStore();
      mocks.useStore.mockReturnValue({ ...store, repairVaultAgents });
      mocks.useDoctor.mockReturnValue({
        report: {
          errors: 0,
          warnings: 1,
          checks: [
            {
              id: "codex-vault",
              label: "Codex Obsidian setup",
              scope: "app",
              status: "missing",
              severity: "warning",
              reason: "Loads vault instructions",
              detail: "No global block",
              repair: "codex",
            },
          ],
        },
        running: false,
        recheck,
      });
      const view = render(<App />);
      fireEvent.click(view.getByRole("button", { name: "Settings" }));
      fireEvent.click(view.getByRole("tab", { name: /Dependencies/ }));
      fireEvent.click(view.getByRole("button", { name: "Repair Codex setup" }));
      await waitFor(() => expect(recheck).toHaveBeenCalledOnce());
      expect(repairVaultAgents).toHaveBeenCalledOnce();
      if (!success) expect(await view.findByText("Permission denied")).toBeTruthy();
    }
  );

  const git = {
    id: "cli:git",
    label: "git",
    scope: "app",
    status: "missing",
    severity: "error",
    reason: "Creates worktrees.",
    detail: null,
  };
  const pnpm = {
    id: "cli:pnpm",
    label: "pnpm",
    scope: "repository",
    status: "missing",
    severity: "warning",
    reason: "Installs repository dependencies.",
    detail: null,
  };

  it("keeps repo suggestions in the modal without showing a startup alert", () => {
    mocks.useDoctor.mockReturnValue({
      report: { checks: [pnpm], errors: 0, warnings: 0 },
      running: false,
      recheck: vi.fn(),
    });
    const view = render(<App />);
    expect(view.queryByRole("status")).toBeNull();
    expect(view.queryByText("pnpm")).toBeNull();
    fireEvent.click(view.getByRole("button", { name: "Settings" }));
    fireEvent.click(view.getByRole("tab", { name: /Dependencies/ }));
    expect(view.getByText("pnpm")).toBeTruthy();
    expect(view.queryByText("Optional for repos")).toBeNull();
    expect(
      view.getByText("Optional for repositories. Installs repository dependencies.")
    ).toBeTruthy();
    expect(view.getByText("1 optional repo suggestion. Nothing here blocks the app.")).toBeTruthy();
  });

  it("retries Keychain access before validating restored Linear keys", async () => {
    const recheck = vi.fn();
    const store = mocks.useStore();
    const restored = {
      ...store.state,
      workspaces: [{ ...workspaces[0], linearApiKey: "lin_recovered" }],
    };
    const retryKeychain = vi.fn().mockResolvedValue(restored);
    mocks.useStore.mockReturnValue({ ...store, keychainError: "Access denied", retryKeychain });
    mocks.useDoctor.mockReturnValue({
      report: {
        checks: [{ ...git, id: "keychain-access", label: "Keychain access" }],
        errors: 1,
        warnings: 0,
      },
      running: false,
      recheck,
    });
    const view = render(<App />);
    fireEvent.click(view.getByRole("button", { name: "Review" }));
    fireEvent.click(view.getByRole("button", { name: "Re-check" }));
    await waitFor(() =>
      expect(recheck).toHaveBeenCalledWith(
        expect.objectContaining({
          keychainError: null,
          linearKeys: [{ label: "First", key: "lin_recovered" }],
        })
      )
    );
    expect(retryKeychain).toHaveBeenCalledOnce();
  });

  it("keeps the Keychain failure visible when retry is denied", async () => {
    const recheck = vi.fn();
    const store = mocks.useStore();
    mocks.useStore.mockReturnValue({
      ...store,
      keychainError: "Access denied",
      retryKeychain: vi.fn().mockRejectedValue(new Error("Still denied")),
    });
    mocks.useDoctor.mockReturnValue({
      report: {
        checks: [{ ...git, id: "keychain-access", label: "Keychain access" }],
        errors: 1,
        warnings: 0,
      },
      running: false,
      recheck,
    });
    const view = render(<App />);
    fireEvent.click(view.getByRole("button", { name: "Review" }));
    fireEvent.click(view.getByRole("button", { name: "Re-check" }));
    await waitFor(() =>
      expect(recheck).toHaveBeenCalledWith(
        expect.objectContaining({
          keychainError: "Error: Still denied",
        })
      )
    );
  });

  it("only names app dependencies in the alert and allows reviewing and dismissing it", () => {
    mocks.useDoctor.mockReturnValue({
      report: { checks: [git, pnpm], errors: 1, warnings: 0 },
      running: false,
      recheck: vi.fn(),
    });
    const view = render(<App />);
    expect(view.getByRole("status").textContent).toContain("WorktreeManager needs attention: git");
    expect(view.getByRole("status").textContent).not.toContain("pnpm");
    fireEvent.click(view.getByRole("button", { name: "Review" }));
    expect(view.getByText("Creates worktrees.")).toBeTruthy();
    fireEvent.keyDown(document, { key: "Escape" });
    fireEvent.click(view.getByRole("button", { name: "Dismiss" }));
    expect(view.queryByRole("status")).toBeNull();
    expect(view.getByRole("button", { name: "Settings" })).toBeTruthy();
  });
});

describe("recently viewed", () => {
  const task: Task = {
    id: "recent",
    workspaceId: "first",
    branchName: "feature/recent",
    linearIssueIdentifier: "ABC-1",
    linearIssueTitle: "Recent work",
    members: [],
    createdAt: "2026-09-24T00:00:00Z",
  };

  beforeEach(() => {
    const store = mocks.useStore();
    mocks.useStore.mockReturnValue({ ...store, state: { ...store.state, tasks: [task] } });
    mocks.visits = [{ kind: "task", taskId: task.id, workspaceId: "first", at: "" }];
  });

  it("opens with Cmd+Y and visits the chosen task in its workspace", async () => {
    const view = render(<App />);
    fireEvent.keyDown(window, { key: "y", metaKey: true });
    const dialog = view.getByRole("dialog", { name: "Recently viewed" });
    expect(dialog.textContent).toContain("Recent work");

    fireEvent.keyDown(document.body, { key: "0" });

    expect(view.queryByRole("dialog", { name: "Recently viewed" })).toBeNull();
    expect(mocks.recordTaskVisit).toHaveBeenCalledExactlyOnceWith(task);
    await waitFor(() => expect(mocks.selectWorkspace).toHaveBeenCalledWith("first"));
  });

  it("opens from the native menu event", async () => {
    const view = render(<App />);
    const notify = mocks.listen.mock.calls.find(([event]) => event === "editor-navigate")![1];
    await act(async () => notify({ payload: "history-recent" }));
    expect(view.getByRole("dialog", { name: "Recently viewed" })).toBeTruthy();
  });
});

describe("navigation history shortcuts", () => {
  it.each([
    ["ArrowLeft", "historyBack"],
    ["ArrowRight", "historyForward"],
  ] as const)("maps Cmd+%s to %s", (key, handler) => {
    render(<App />);
    fireEvent.keyDown(window, { key, metaKey: true });
    expect(mocks[handler]).toHaveBeenCalledOnce();
  });

  it("names the previous locations and jumps to the picked one", () => {
    const entry = { kind: "workspace", workspaceId: "first", at: "" };
    mocks.historyToward.mockImplementation((direction) =>
      direction === -1 ? [{ index: 4, entry }] : []
    );
    const view = render(<App />);
    fireEvent.click(view.getByRole("button", { name: "Previous: First" }));
    expect(mocks.historyJumpTo).toHaveBeenCalledExactlyOnceWith(4, entry);
  });

  it("switches workspace when history navigation lands on another one", () => {
    render(<App />);
    act(() => mocks.historyParams.onNavigate({ kind: "workspace", workspaceId: "first", at: "" }));
    expect(mocks.selectWorkspace).toHaveBeenCalledExactlyOnceWith("first");
  });

  it("leaves Cmd+Arrow alone while typing in a text field", () => {
    render(<App />);
    const input = document.createElement("input");
    document.body.appendChild(input);
    fireEvent.keyDown(input, { key: "ArrowLeft", metaKey: true });
    expect(mocks.historyBack).not.toHaveBeenCalled();
  });
});

it("keeps agent usage out of the main app chrome", () => {
  const view = render(<App />);
  expect(view.queryByRole("button", { name: "Claude Code usage and limits" })).toBeNull();
  expect(view.queryByRole("button", { name: "Codex usage and limits" })).toBeNull();
  expect(mocks.invoke).not.toHaveBeenCalledWith("agent_cached_usage", expect.anything());
});

it.each([
  ["history-back", "historyBack"],
  ["history-forward", "historyForward"],
] as const)("handles native %s navigation", (payload, handler) => {
  render(<App />);
  const notify = mocks.listen.mock.calls.find(([event]) => event === "editor-navigate")![1];
  act(() => notify({ payload }));
  expect(mocks[handler]).toHaveBeenCalledOnce();
});

const latestNavigate = () => {
  const calls = mocks.listen.mock.calls.filter(([event]) => event === "editor-navigate");
  return calls[calls.length - 1][1];
};

describe("tasks needing attention", () => {
  const task: Task = {
    id: "failing",
    workspaceId: "first",
    branchName: "feature/failing",
    members: [],
    createdAt: "2026-09-24T00:00:00Z",
  };

  beforeEach(() => {
    const store = mocks.useStore();
    mocks.useStore.mockReturnValue({ ...store, state: { ...store.state, tasks: [task] } });
  });

  it("visits a failed session from the native menu", () => {
    mocks.sessions = { failing: { kind: "exited", code: 1 } };
    render(<App />);
    const notify = mocks.listen.mock.calls.find(([event]) => event === "editor-navigate")![1];
    act(() => notify({ payload: "attention-next" }));
    expect(mocks.recordTaskVisit).toHaveBeenCalledExactlyOnceWith(task);
  });

  it("opens the surface an agent waits on with Cmd+Shift+,", async () => {
    mocks.activities = {
      failing: { state: "waiting", agent: "claude", surface: "terminal", unread: true, at: 1 },
    };
    render(<App />);
    fireEvent.keyDown(window, { key: ",", metaKey: true, shiftKey: true });
    await waitFor(() => expect(mocks.recordTaskVisit).toHaveBeenCalledWith(task));
  });

  it("rotates again from the list after going back from the task it opened", async () => {
    mocks.activities = {
      failing: { state: "waiting", agent: "claude", surface: "external", unread: false, at: 1 },
    };
    const view = render(<App />);
    const notify = latestNavigate();
    await act(async () => notify({ payload: "attention-next" }));
    await waitFor(() => expect(mocks.recordTaskVisit).toHaveBeenCalledTimes(1));
    const back = latestNavigate();
    await act(async () => back({ payload: "back" }));
    const again = latestNavigate();
    await act(async () => again({ payload: "attention-next" }));
    await waitFor(() => expect(mocks.recordTaskVisit).toHaveBeenCalledTimes(2));
    view.unmount();
  });

  it("closes the open dialog when it rotates from it", async () => {
    mocks.sessions = { failing: { kind: "exited", code: 1 } };
    const view = render(<App />);
    const opener = document.createElement("button");
    view.container.appendChild(opener);
    opener.focus();
    fireEvent.keyDown(window, { key: "s", metaKey: true });
    const settings = view.getByRole("dialog", { name: "Settings" });
    fireEvent.keyDown(settings, { key: "l", metaKey: true, altKey: true });
    await waitFor(() => expect(view.queryByRole("dialog", { name: "Settings" })).toBeNull());
    expect(mocks.recordTaskVisit).toHaveBeenCalledExactlyOnceWith(task);
    await waitFor(() => expect(document.activeElement).toBe(document.body));
  });

  it("does nothing when no task needs attention", () => {
    render(<App />);
    const notify = mocks.listen.mock.calls.find(([event]) => event === "editor-navigate")![1];
    act(() => notify({ payload: "attention-previous" }));
    expect(mocks.recordTaskVisit).not.toHaveBeenCalled();
  });
});
