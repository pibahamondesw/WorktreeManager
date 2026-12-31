// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, onTestFinished, vi } from "vitest";
import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
} from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { WorktreeList, TaskActions } from "./WorktreeList";
import type { ReactNode } from "react";
import { InlineConfirmation } from "../ui/InlineConfirmation";
import { Menu, MenuItem } from "../ui/Menu";
import { Task } from "../../types";
import { startOfLocalDay } from "../../utils";
import type { TaskCardActions } from "./WorktreeCard";
import { useWorktreeListKeyboardShortcuts } from "../../hooks/useWorktreeListKeyboardShortcuts";
import { useShortcutActions } from "../../shortcuts/runtime";
import type { OpenedTask } from "../../hooks/useOpenTask";
import type { SetupControls } from "../task/TaskSetupProgress";
import {
  clearTaskSetup,
  initializeTaskSetup,
  planRepoSetup,
  updateSetupStep,
} from "../../services/taskSetup";
import { loadShowAutomationTasks, persist } from "../../services/store";
import type { AgentActivities } from "../../services/agentActivity";
import type { TerminalStatus } from "../../services/terminal";
import type { AutoDeleteSettings } from "../../services/finishedCleanup";

vi.mock("../../services/store", () => ({
  loadShowAutomationTasks: vi.fn(),
  persist: vi.fn(),
}));

vi.mock("../../hooks/useWorktreeData", () => ({
  useWorktreeData: () => ({
    linearInfo: {},
    gitStatuses: {},
    refreshing: false,
    handleRefresh: vi.fn(),
  }),
}));
vi.mock("../../hooks/useWorktreeListKeyboardShortcuts", () => ({
  useWorktreeListKeyboardShortcuts: vi.fn(),
}));
vi.mock("./WorktreeListHeader", () => ({
  WorktreeListHeader: ({ projectFilter }: { projectFilter?: ReactNode }) => projectFilter,
}));
vi.mock("./NewWorktreeModal", () => ({ NewWorktreeModal: () => null }));
vi.mock("../task/TaskView", () => ({
  TaskView: ({
    onBack,
    onSnooze,
    onReviewSetup,
  }: {
    onBack: () => void;
    onReviewSetup: () => void;
    onSnooze: (until: string) => Promise<void>;
  }) => (
    <>
      <button onClick={onBack}>Back</button>
      <button onClick={onReviewSetup}>Review from header</button>
      <button onClick={() => void onSnooze(LATER)}>Snooze from chat</button>
    </>
  ),
}));
vi.mock("./WorktreeCard", () => ({
  WorktreeCard: ({
    task,
    actions,
    selected,
    recede,
  }: {
    task: Task;
    actions: TaskCardActions;
    selected: boolean;
    recede?: boolean;
  }) => (
    <>
      <button
        data-selected={selected ? "true" : undefined}
        data-recede={recede ? "" : undefined}
        onClick={() => actions.togglePin?.(task)}
      >
        {task.id}
      </button>
      <button
        data-genie-target
        onClick={() =>
          void actions
            .delete(task.id, { deleteWorktrees: true, force: true })
            .catch(() => undefined)
        }
      >
        delete {task.id}
      </button>
      <button onClick={() => actions.toggleShelved?.(task)}>shelve {task.id}</button>
      <button onClick={() => actions.snooze?.(task, LATER)}>snooze {task.id}</button>
      <button onClick={() => actions.snooze?.(task, null)}>unsnooze {task.id}</button>
      <button onClick={() => actions.pickSnoozeDate?.(task)}>pick snooze {task.id}</button>
      <button onClick={() => actions.reviewSetup?.(task.id)}>review {task.id}</button>
      <button onClick={() => actions.toggleAutoShelve?.(task)}>auto shelve {task.id}</button>
      {task.branchName === ASKING && (
        <InlineConfirmation
          label="Delete task"
          confirmLabel="Delete"
          onConfirm={vi.fn()}
          onCancel={vi.fn()}
        >
          Delete it?
        </InlineConfirmation>
      )}
    </>
  ),
}));

const listenToShortcutsLikeTheApp = () => renderHook(() => useShortcutActions({}));

const ASKING = "asks-before-deleting";
const LATER = "2099-01-01T00:00:00.000Z";

beforeEach(() => {
  vi.mocked(loadShowAutomationTasks).mockReset().mockResolvedValue(true);
  vi.mocked(persist).mockReset().mockResolvedValue(undefined);
  listenToShortcutsLikeTheApp();
});

afterEach(cleanup);

const TASKS: Task[] = [
  { id: "first", pinOrder: 0 },
  { id: "second", pinOrder: 1 },
  { id: "unpinned" },
].map((item) => ({
  ...item,
  workspaceId: "w1",
  branchName: item.id,
  createdAt: "2026-01-01",
  members: [],
}));

function fixture({
  tasks = TASKS,
  revealTaskId = null,
  openedTask = null,
  onTaskDeleted = vi.fn<TaskActions["delete"]>(),
  agentActivities = {},
  agentSessions = {},
  autoDeleteFinished = { finishedDays: null, since: null },
  setupControls,
}: {
  setupControls?: SetupControls;
  tasks?: Task[];
  revealTaskId?: string | null;
  openedTask?: OpenedTask | null;
  onTaskDeleted?: TaskActions["delete"];
  agentActivities?: AgentActivities;
  agentSessions?: Record<string, TerminalStatus>;
  autoDeleteFinished?: AutoDeleteSettings;
} = {}) {
  const onTaskPinned = vi.fn().mockResolvedValue(undefined);
  const onTaskShelved = vi.fn().mockResolvedValue(undefined);
  const onTaskSnoozed = vi.fn().mockResolvedValue(undefined);
  const onTaskAutoShelveChanged = vi.fn().mockResolvedValue(undefined);
  const onShelveTasks = vi.fn().mockResolvedValue(undefined);
  const onPinnedTasksReordered = vi.fn().mockResolvedValue(undefined);
  const onShowShortcuts = vi.fn();
  const listProps = (tasks: Task[], workspaceId = "w1", dialogDismissals = 0) => (
    <WorktreeList
      tasks={tasks}
      workspace={{ id: workspaceId, name: "Workspace", repos: [] }}
      vault={{ enabled: false, path: null }}
      taskActions={{
        create: vi.fn(),
        delete: onTaskDeleted,
        createIssue: vi.fn(),
        linkIssue: vi.fn(),
        rename: vi.fn(),
        setPinned: onTaskPinned,
        setShelved: onTaskShelved,
        snooze: onTaskSnoozed,
        setAutoShelve: onTaskAutoShelveChanged,
        shelveTasks: onShelveTasks,
        reorderPinned: onPinnedTasksReordered,
      }}
      setupControls={setupControls}
      editorApp="cursor"
      onEditorChange={vi.fn()}
      workspaceSwitching={false}
      onWorkspaceReady={vi.fn()}
      navigation={{
        canGoBack: false,
        canGoForward: false,
        goBack: vi.fn(),
        goForward: vi.fn(),
        locationsToward: () => [],
        goToLocation: vi.fn(),
        openRecentlyViewed: vi.fn(),
        sidebarCollapsed: false,
        expandSidebar: vi.fn(),
        openSearch: vi.fn(),
      }}
      searchOpen={false}
      revealTaskId={revealTaskId}
      onRevealHandled={vi.fn()}
      openedTask={openedTask}
      onOpenTask={vi.fn()}
      onCloseTask={vi.fn()}
      onSwitchSurface={vi.fn()}
      autoShelve={{ inactiveDays: null, since: null }}
      autoDeleteFinished={autoDeleteFinished}
      agentActivities={agentActivities}
      agentSessions={agentSessions}
      dialogDismissals={dialogDismissals}
      onShowShortcuts={onShowShortcuts}
    />
  );
  const view = render(listProps(tasks));
  const setTasks = (tasks: Task[]) => view.rerender(listProps(tasks));
  const switchWorkspace = (workspaceId: string, tasks: Task[]) =>
    view.rerender(listProps(tasks, workspaceId));
  const dismissDialogs = () => view.rerender(listProps(tasks, "w1", 1));
  return {
    onTaskPinned,
    onTaskShelved,
    onTaskSnoozed,
    onTaskAutoShelveChanged,
    onPinnedTasksReordered,
    setTasks,
    switchWorkspace,
    dismissDialogs,
    onShowShortcuts,
  };
}

it("routes pin toggles and only allows pinned tasks to be dragged", async () => {
  const { onTaskPinned } = fixture();
  fireEvent.click(screen.getByText("unpinned"));
  fireEvent.click(screen.getByText("first"));
  await waitFor(() =>
    expect(onTaskPinned.mock.calls).toEqual([
      ["unpinned", true],
      ["first", false],
    ])
  );
  expect(screen.getByText("unpinned").parentElement).not.toHaveAttribute("data-reorder-key");
  expect(screen.getByText("first").parentElement).toHaveAttribute("data-reorder-key", "first");
});

it("saves a snooze for the open task and confirms it in the chat view", async () => {
  const { onTaskSnoozed } = fixture({
    openedTask: { taskId: "second", surface: { kind: "chat", agent: "codex" } },
  });
  fireEvent.click(screen.getByRole("button", { name: "Snooze from chat" }));

  expect(onTaskSnoozed).toHaveBeenCalledExactlyOnceWith("second", LATER);
  expect(await screen.findByText(/^Snoozed until /)).toBeVisible();
  expect(screen.getByRole("button", { name: "Back" })).toBeVisible();
});

const setupControls = (restore: SetupControls["restore"]) => ({
  rerun: vi.fn().mockResolvedValue(undefined),
  cancel: vi.fn(),
  restore,
});

it("reviews and approves the waiting setup of a task from its card", async () => {
  onTestFinished(() => clearTaskSetup("first"));
  const controls = setupControls(
    vi.fn(async (taskId: string) => {
      initializeTaskSetup(
        { id: taskId, members: [{ repoId: "api", repoName: "API" }] } as Task,
        []
      );
      planRepoSetup(taskId, "api", ["script"], "worktreemanager");
      updateSetupStep(taskId, "api", "script", "waiting", [], "make setup", "reviewed");
    })
  );
  fixture({ setupControls: controls });
  const review = screen.getByText("review first");
  review.focus();
  fireEvent.click(review);
  expect(screen.getByRole("dialog")).toContainElement(document.activeElement as HTMLElement);
  expect(controls.restore).toHaveBeenCalledExactlyOnceWith("first");
  expect(await screen.findByText("make setup")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Approve and run" }));
  expect(controls.rerun).toHaveBeenCalledExactlyOnceWith("first", "api", "approve");
  fireEvent.click(screen.getByRole("button", { name: "Close Review setup" }));
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(review).toHaveFocus();
});

it.each([new Error("The worktree no longer exists."), "The worktree no longer exists."])(
  "shows in the review why the setup of the open task could not be read",
  async (reason) => {
    const { dismissDialogs } = fixture({
      openedTask: { taskId: "second", surface: { kind: "chat", agent: "codex" } },
      setupControls: setupControls(vi.fn().mockRejectedValue(reason)),
    });
    fireEvent.click(screen.getByRole("button", { name: "Review from header" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The worktree no longer exists.");
    dismissDialogs();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  }
);

function drag(source: Element, target: Element) {
  fireEvent.mouseDown(source, { button: 0, clientX: 0, clientY: 0 });
  fireEvent.mouseMove(target, { clientX: 0, clientY: 40 });
  fireEvent.mouseUp(target);
}

it("reorders by task ID and ignores clicks, short moves and unpinned targets", async () => {
  const { onPinnedTasksReordered } = fixture();
  const first = screen.getByText("first").parentElement!;
  const second = screen.getByText("second").parentElement!;
  const unpinned = screen.getByText("unpinned").parentElement!;
  fireEvent.mouseDown(first, { button: 0, clientX: 0, clientY: 0 });
  fireEvent.mouseMove(second, { clientX: 0, clientY: 2 });
  fireEvent.mouseUp(second);
  expect(onPinnedTasksReordered).not.toHaveBeenCalled();
  drag(first, second);
  await waitFor(() => expect(onPinnedTasksReordered).toHaveBeenCalledWith("first", "second"));
  drag(second, unpinned);
  expect(onPinnedTasksReordered).toHaveBeenCalledOnce();
});

it("shows persistence errors from reordering", async () => {
  const { onPinnedTasksReordered } = fixture();
  onPinnedTasksReordered.mockRejectedValue(new Error("Could not save changes"));
  drag(screen.getByText("first").parentElement!, screen.getByText("second").parentElement!);
  expect(await screen.findByText("Error: Could not save changes")).toBeInTheDocument();
});

function revealRingOwner() {
  return screen.getByTestId("reveal-ring").nextElementSibling!.textContent;
}

it("rings the card revealed from search or history", () => {
  fixture({ revealTaskId: "second" });
  expect(revealRingOwner()).toBe("second");
  const ring = screen.getByTestId("reveal-ring");
  fireEvent(ring, new Event("webkitAnimationEnd", { bubbles: true }));
  expect(screen.queryByTestId("reveal-ring")).not.toBeInTheDocument();
});

it("recedes the cards that need no action only while another one does", () => {
  const recedes = (id: string) => screen.getByText(id).hasAttribute("data-recede");
  fixture({
    agentActivities: {
      first: { state: "working", agent: "claude", surface: "chat", unread: false, at: 1 },
      second: {
        state: "waiting",
        agent: "claude",
        surface: "chat",
        unread: false,
        at: 1,
        approval: true,
      },
    },
  });
  expect(recedes("first")).toBe(true);
  expect(recedes("second")).toBe(false);
  expect(recedes("unpinned")).toBe(true);
  cleanup();

  fixture({
    agentActivities: {
      first: { state: "working", agent: "claude", surface: "chat", unread: false, at: 1 },
    },
  });
  expect(document.querySelector("[data-recede]")).toBeNull();
  cleanup();

  fixture({ agentSessions: { first: { kind: "exited", code: 1 } } });
  expect(document.querySelector("[data-recede]")).toBeNull();
});

it("rings the card jumped to by number", () => {
  fixture();
  expect(screen.queryByTestId("reveal-ring")).not.toBeInTheDocument();
  const { jumpToIndex } = vi.mocked(useWorktreeListKeyboardShortcuts).mock.lastCall![0];
  act(() => jumpToIndex(2));
  expect(revealRingOwner()).toBe("unpinned");
});

it("renders every card of a long list and focuses a revealed one past the first rows", async () => {
  const tasks = Array.from({ length: 40 }, (_, index) => ({
    ...TASKS[2],
    id: `task-${index}`,
    branchName: `task-${index}`,
  }));
  fixture({ tasks, revealTaskId: "task-39" });
  expect(screen.getByText("task-0")).toBeInTheDocument();
  expect(screen.getByText("task-39")).toBeInTheDocument();
  await waitFor(() => expect(screen.getByText("task-39")).toHaveFocus());
});

it("leaves the focus in an open menu when the tasks refresh behind it", async () => {
  const { setTasks } = fixture({ revealTaskId: "unpinned" });
  await waitFor(() => expect(screen.getByText("unpinned")).toHaveFocus());
  const onClose = vi.fn();
  render(
    <Menu aria-label="Actions" anchor={{ top: 0, left: 0 }} onClose={onClose}>
      <MenuItem onPick={vi.fn()}>Copy</MenuItem>
    </Menu>
  );
  vi.useFakeTimers();
  onTestFinished(() => void vi.useRealTimers());
  setTasks([...TASKS]);
  act(() => void vi.runOnlyPendingTimers());
  expect(screen.getByRole("menuitem", { name: "Copy" })).toHaveFocus();
  expect(onClose).not.toHaveBeenCalled();
});

it("leaves the focus in a confirmation when the tasks refresh, not when another is selected", async () => {
  const { setTasks } = fixture();
  const select = (index: number) =>
    act(() => vi.mocked(useWorktreeListKeyboardShortcuts).mock.lastCall![0].jumpToIndex(index));
  select(0);
  await waitFor(() => expect(screen.getByText("first")).toHaveFocus());
  vi.useFakeTimers();
  onTestFinished(() => void vi.useRealTimers());
  setTasks([{ ...TASKS[0], branchName: ASKING }, ...TASKS.slice(1)]);
  act(() => void vi.runOnlyPendingTimers());
  expect(screen.getByRole("button", { name: "Cancel" })).toHaveFocus();

  select(1);
  act(() => void vi.runOnlyPendingTimers());
  expect(screen.getByText("second")).toHaveFocus();
});

it("scrolls a revealed card back into view when rows above it change height", async () => {
  const rects = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect");
  onTestFinished(() => rects.mockRestore());
  rects.mockImplementation(function (this: HTMLElement) {
    const scrollTop = this.closest(".overflow-y-auto")?.scrollTop ?? 0;
    const rowsAboveGrowth = scrollTop > 0 ? 300 : 0;
    const top = this.dataset.selected ? 1000 + rowsAboveGrowth - scrollTop : 0;
    return { top, bottom: top + (this.dataset.selected ? 100 : 400) } as DOMRect;
  });
  fixture({ revealTaskId: "unpinned" });
  const container = screen.getByText("unpinned").closest<HTMLElement>(".overflow-y-auto")!;
  await waitFor(() => expect(container.scrollTop).toBe(1276));
  expect(screen.getByText("unpinned")).toHaveFocus();
});

function deferredDeletion() {
  const deferred = {} as {
    resolve: (value: { data: { id: string }; warnings: [] }) => void;
    reject: (error: Error) => void;
  };
  const onTaskDeleted = vi.fn<TaskActions["delete"]>(
    () => new Promise((resolve, reject) => Object.assign(deferred, { resolve, reject }))
  );
  return { deferred, onTaskDeleted };
}

it("dims a deleting card and restores it without a toast when deletion fails", async () => {
  const { deferred, onTaskDeleted } = deferredDeletion();
  fixture({ onTaskDeleted });
  const card = screen.getByText("second").parentElement!;
  fireEvent.click(screen.getByText("delete second"));
  expect(onTaskDeleted).toHaveBeenCalledWith("second", { deleteWorktrees: true, force: true });
  expect(card).toHaveClass("opacity-50");
  expect(card).toHaveAttribute("inert");
  expect(screen.getByText("first").parentElement).not.toHaveAttribute("inert");
  await act(async () => deferred.reject(new Error("git worktree remove failed")));
  expect(card).not.toHaveClass("opacity-50");
  expect(card).not.toHaveAttribute("inert");
  expect(screen.queryByText("git worktree remove failed")).not.toBeInTheDocument();
});

it("keeps a deleting card in its own workspace and reports its failure from another", async () => {
  const { deferred, onTaskDeleted } = deferredDeletion();
  const { switchWorkspace } = fixture({ onTaskDeleted });
  fireEvent.click(screen.getByText("delete second"));
  switchWorkspace("w2", []);
  expect(screen.queryByText("second")).not.toBeInTheDocument();
  expect(screen.getByText("No active tasks")).toBeInTheDocument();
  await act(async () => deferred.reject(new Error("git worktree remove failed")));
  expect(
    screen.getByText('Could not delete "second". Open its workspace to review.')
  ).toBeInTheDocument();
  switchWorkspace("w1", TASKS);
  expect(screen.getByText("second").parentElement).not.toHaveAttribute("inert");
});

it("removes a deleted card once its exit animation finishes", async () => {
  const { deferred, onTaskDeleted } = deferredDeletion();
  const { setTasks } = fixture({ onTaskDeleted });
  fireEvent.click(screen.getByText("delete second"));
  setTasks(TASKS.filter((task) => task.id !== "second"));
  await act(async () => deferred.resolve({ data: { id: "second" }, warnings: [] }));
  expect(screen.queryByText("second")).not.toBeInTheDocument();
});

it("does not animate tasks removed by something other than a card deletion", () => {
  const { setTasks } = fixture();
  setTasks(TASKS.filter((task) => task.id !== "second"));
  expect(screen.queryByText("second")).not.toBeInTheDocument();
});

it("plays the exit even when deletion settles before the task list updates", async () => {
  const animate = vi.fn(() => ({ cancel: vi.fn(), onfinish: null }) as unknown as Animation);
  Element.prototype.animate = animate;
  try {
    const { deferred, onTaskDeleted } = deferredDeletion();
    const { setTasks } = fixture({ onTaskDeleted });
    fireEvent.click(screen.getByText("delete second"));
    await act(async () => deferred.resolve({ data: { id: "second" }, warnings: [] }));
    setTasks(TASKS.filter((task) => task.id !== "second"));
    expect(screen.getByText("second").closest("[inert]")).not.toBeNull();
    expect(screen.getAllByText(/^(first|second|unpinned)$/).map((el) => el.textContent)).toEqual([
      "first",
      "second",
      "unpinned",
    ]);
  } finally {
    delete (Element.prototype as Partial<Element>).animate;
  }
});

it("keeps the grid for the last card's exit instead of jumping to the empty state", async () => {
  Element.prototype.animate = vi.fn(
    () => ({ cancel: vi.fn(), onfinish: null }) as unknown as Animation
  );
  try {
    const { deferred, onTaskDeleted } = deferredDeletion();
    const { setTasks } = fixture({ onTaskDeleted });
    setTasks(TASKS.slice(0, 1));
    fireEvent.click(screen.getByText("delete first"));
    setTasks([]);
    await act(async () => deferred.resolve({ data: { id: "first" }, warnings: [] }));
    expect(screen.getByText("first").closest("[inert]")).not.toBeNull();
  } finally {
    delete (Element.prototype as Partial<Element>).animate;
  }
});

it("filters cards and keyboard targets by project and restores all tasks", () => {
  const { setTasks } = fixture();
  setTasks(
    TASKS.map((task, index) =>
      index === 1 ? { ...task, linearProjectId: "p1", linearProjectName: "API" } : task
    )
  );
  const filter = screen.getByRole("combobox", { name: "Linear project" });
  fireEvent.change(filter, { target: { value: "p1" } });
  expect(screen.queryByText("first")).not.toBeInTheDocument();
  expect(screen.getByText("second")).toBeInTheDocument();
  expect(
    vi.mocked(useWorktreeListKeyboardShortcuts).mock.lastCall?.[0].tasks.map((task) => task.id)
  ).toEqual(["second"]);
  fireEvent.change(filter, { target: { value: "__no_project__" } });
  expect(screen.queryByText("second")).not.toBeInTheDocument();
  expect(screen.getByText("first")).toBeInTheDocument();
  fireEvent.change(filter, { target: { value: "" } });
  expect(screen.getByText("second")).toBeInTheDocument();
});

it("keeps shortcut help visible when the workspace has no tasks", () => {
  const { setTasks, onShowShortcuts } = fixture();
  setTasks([]);
  expect(screen.getByText("No active tasks")).toBeInTheDocument();
  expect(screen.getByText(/palette/)).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "All shortcuts" }));
  expect(onShowShortcuts).toHaveBeenCalledOnce();
});

it("offers to undo moving a task to Finished", async () => {
  const { onTaskShelved, onTaskSnoozed, onTaskAutoShelveChanged } = fixture();
  fireEvent.click(screen.getByText("shelve first"));
  expect(await screen.findByText("Moved to Finished")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Undo" }));

  await waitFor(() => expect(onTaskAutoShelveChanged).toHaveBeenCalledWith("first", true));
  expect(onTaskShelved.mock.calls).toEqual([
    ["first", true],
    ["first", false],
  ]);
  expect(onTaskSnoozed).toHaveBeenCalledWith("first", null);
  expect(screen.queryByText("Moved to Finished")).not.toBeInTheDocument();
});

const pressUndo = (target: Element | Window = window) =>
  fireEvent.keyDown(target, { key: "z", metaKey: true });

it("undoes the last list change with the shortcut only once", async () => {
  const { onTaskPinned, onPinnedTasksReordered } = fixture();
  fireEvent.click(screen.getByText("first"));
  expect(await screen.findByText("Unpinned")).toBeVisible();
  pressUndo();
  await waitFor(() => expect(onPinnedTasksReordered).toHaveBeenCalledWith("first", "second"));
  expect(onTaskPinned.mock.calls).toEqual([
    ["first", false],
    ["first", true],
  ]);
  pressUndo();
  expect(onTaskPinned).toHaveBeenCalledTimes(2);
});

it("undoes reordering pinned tasks", async () => {
  const { onPinnedTasksReordered } = fixture();
  drag(screen.getByText("first").parentElement!, screen.getByText("second").parentElement!);
  expect(await screen.findByText("Pinned tasks reordered")).toBeVisible();
  pressUndo();
  await waitFor(() => expect(onPinnedTasksReordered).toHaveBeenCalledTimes(2));
  expect(onPinnedTasksReordered).toHaveBeenLastCalledWith("first", "second");
});

it("undoes with the shortcut while a task is open", async () => {
  const { onTaskSnoozed } = fixture({
    openedTask: { taskId: "second", surface: { kind: "chat", agent: "codex" } },
  });
  fireEvent.click(screen.getByRole("button", { name: "Snooze from chat" }));
  await screen.findByText(/^Snoozed until /);
  pressUndo();
  await waitFor(() => expect(onTaskSnoozed).toHaveBeenLastCalledWith("second", null));
});

it("leaves the undo shortcut to a focused text field", async () => {
  const { onTaskPinned } = fixture();
  fireEvent.click(screen.getByText("unpinned"));
  expect(await screen.findByText("Pinned")).toBeVisible();
  const field = document.body.appendChild(document.createElement("textarea"));
  onTestFinished(() => field.remove());
  expect(pressUndo(field)).toBe(true);
  expect(onTaskPinned).toHaveBeenCalledOnce();
  pressUndo();
  await waitFor(() => expect(onTaskPinned).toHaveBeenLastCalledWith("unpinned", false));
});

it("undoes bringing a task back from Finished", async () => {
  const { onTaskShelved } = fixture({ tasks: [{ ...TASKS[0], shelvedAt: "2026-02-01" }] });
  fireEvent.click(screen.getByRole("button", { name: /Finished/ }));
  fireEvent.click(screen.getByText("shelve first"));
  expect(await screen.findByText("Moved to active")).toBeVisible();
  pressUndo();
  await waitFor(() => expect(onTaskShelved).toHaveBeenLastCalledWith("first", true));
});

it("undoes unsnoozing a task", async () => {
  const { onTaskSnoozed } = fixture({ tasks: [{ ...TASKS[0], snoozedUntil: LATER }] });
  fireEvent.click(screen.getByRole("button", { name: /Snoozed/ }));
  fireEvent.click(screen.getByText("unsnooze first"));
  expect(await screen.findByText("Unsnoozed")).toBeVisible();
  pressUndo();
  await waitFor(() => expect(onTaskSnoozed).toHaveBeenLastCalledWith("first", LATER));
});

it("reports an undo that fails", async () => {
  const { onTaskSnoozed } = fixture();
  fireEvent.click(screen.getByText("snooze first"));
  onTaskSnoozed.mockRejectedValueOnce("Could not save");
  fireEvent.click(await screen.findByRole("button", { name: "Undo" }));
  expect(await screen.findByText("Could not save")).toBeVisible();
});

it("offers to show automation tasks when they are all the workspace has", async () => {
  vi.mocked(loadShowAutomationTasks).mockResolvedValue(false);
  fixture({ tasks: [{ ...TASKS[0], automationId: "pr-babysitter" }] });
  fireEvent.click(await screen.findByRole("button", { name: "Show automation tasks" }));
  expect(screen.getByText("first")).toBeInTheDocument();
});

const AUTOMATION_TASKS = TASKS.map((task, index) =>
  index === 0 ? { ...task, automationId: "pr-babysitter" } : task
);
const listedTaskIds = () =>
  vi.mocked(useWorktreeListKeyboardShortcuts).mock.lastCall?.[0].tasks.map((task) => task.id);
const automationToggle = () => screen.getByRole("checkbox", { name: "Automation tasks (1)" });

it("shows automation tasks when no preference was saved", async () => {
  fixture({ tasks: AUTOMATION_TASKS });
  await waitFor(() => expect(loadShowAutomationTasks).toHaveBeenCalled());
  expect(screen.getByText("first")).toBeInTheDocument();
  expect(listedTaskIds()).toEqual(["first", "second", "unpinned"]);
  expect(automationToggle()).toBeChecked();
});

it("hides automation tasks when the saved preference hides them", async () => {
  vi.mocked(loadShowAutomationTasks).mockResolvedValue(false);
  fixture({ tasks: AUTOMATION_TASKS });
  await waitFor(() => expect(screen.queryByText("first")).not.toBeInTheDocument());
  expect(listedTaskIds()).toEqual(["second", "unpinned"]);
  expect(automationToggle()).not.toBeChecked();
});

it("remembers the toggle choice", () => {
  fixture({ tasks: AUTOMATION_TASKS });
  fireEvent.click(automationToggle());
  expect(screen.queryByText("first")).not.toBeInTheDocument();
  fireEvent.click(automationToggle());
  expect(screen.getByText("first")).toBeInTheDocument();
  expect(vi.mocked(persist).mock.calls).toEqual([
    [[["showAutomationTasks", false]]],
    [[["showAutomationTasks", true]]],
  ]);
});

it("keeps a choice made before the saved preference loads", async () => {
  let resolveSaved: (show: boolean) => void = () => undefined;
  vi.mocked(loadShowAutomationTasks).mockReturnValue(new Promise((r) => (resolveSaved = r)));
  fixture({ tasks: AUTOMATION_TASKS });
  fireEvent.click(automationToggle());
  await act(async () => resolveSaved(true));
  expect(screen.queryByText("first")).not.toBeInTheDocument();
});

it("keeps showing automation tasks when the preference cannot be read", async () => {
  vi.mocked(loadShowAutomationTasks).mockRejectedValue(new Error("store unavailable"));
  fixture({ tasks: AUTOMATION_TASKS });
  await waitFor(() => expect(loadShowAutomationTasks).toHaveBeenCalled());
  expect(screen.getByText("first")).toBeInTheDocument();
});

it("keeps the choice for the session when it cannot be saved", async () => {
  vi.mocked(persist).mockRejectedValue(new Error("disk full"));
  fixture({ tasks: AUTOMATION_TASKS });
  fireEvent.click(automationToggle());
  await waitFor(() => expect(persist).toHaveBeenCalled());
  expect(screen.queryByText("first")).not.toBeInTheDocument();
});

it("reveals a hidden automation task without changing the saved preference", async () => {
  let resolveSaved: (show: boolean) => void = () => undefined;
  vi.mocked(loadShowAutomationTasks).mockReturnValue(new Promise((r) => (resolveSaved = r)));
  const { setTasks } = fixture({ revealTaskId: "first" });
  await act(async () => resolveSaved(false));
  setTasks(AUTOMATION_TASKS);
  expect(screen.getByText("first")).toBeInTheDocument();
  expect(automationToggle()).toBeChecked();
  expect(persist).not.toHaveBeenCalled();
});

it("shows a hidden automation task when returning from it to the list", async () => {
  vi.mocked(loadShowAutomationTasks).mockResolvedValue(false);
  fixture({
    tasks: AUTOMATION_TASKS,
    openedTask: { taskId: "first", surface: { kind: "external" } },
  });
  await waitFor(() => expect(screen.queryByText("first")).not.toBeInTheDocument());
  fireEvent.click(screen.getByRole("button", { name: "Back" }));
  expect(screen.getByText("first")).toBeInTheDocument();
  expect(persist).not.toHaveBeenCalled();
});

const SHELVED_AT = "2026-02-01T00:00:00.000Z";

function withFinished(...ids: string[]) {
  return TASKS.map((task) => (ids.includes(task.id) ? { ...task, shelvedAt: SHELVED_AT } : task));
}

function finishedSection({ hidden = false } = {}) {
  return screen.getByRole("button", { name: /Finished/, hidden });
}

function keyboardTaskIds() {
  return vi
    .mocked(useWorktreeListKeyboardShortcuts)
    .mock.lastCall?.[0].tasks.map((task) => task.id);
}

it("keeps finished tasks in a collapsed section out of keyboard navigation", () => {
  fixture({ tasks: withFinished("second") });
  expect(finishedSection()).toHaveAttribute("aria-expanded", "false");
  expect(finishedSection()).toHaveTextContent("1");
  expect(screen.queryByText("second")).not.toBeInTheDocument();
  expect(keyboardTaskIds()).toEqual(["first", "unpinned"]);
});

it("lists finished tasks after the active ones once the section is expanded", () => {
  fixture({ tasks: withFinished("first") });
  fireEvent.click(finishedSection());
  expect(screen.getByText("first")).toBeInTheDocument();
  expect(screen.getByText("first").parentElement).not.toHaveAttribute("data-reorder-key");
  expect(keyboardTaskIds()).toEqual(["second", "unpinned", "first"]);
});

it("shows the Finished section when every task is finished", () => {
  fixture({ tasks: withFinished("first", "second", "unpinned") });
  expect(screen.queryByText("No tasks to show")).not.toBeInTheDocument();
  expect(finishedSection()).toHaveTextContent("3");
});

it("expands the Finished section to reveal a finished task", () => {
  fixture({ tasks: withFinished("second"), revealTaskId: "second" });
  expect(finishedSection()).toHaveAttribute("aria-expanded", "true");
  expect(screen.getByText("second")).toHaveAttribute("data-selected", "true");
});

it("expands the Finished section when returning from a finished task", () => {
  fixture({
    tasks: withFinished("second"),
    openedTask: { taskId: "second", surface: { kind: "external" } },
  });
  fireEvent.click(screen.getByRole("button", { name: "Back" }));
  expect(finishedSection({ hidden: true })).toHaveAttribute("aria-expanded", "true");
  expect(screen.getByText("second")).toBeInTheDocument();
});

it("moves tasks to Finished and back", async () => {
  const { onTaskShelved } = fixture({ tasks: withFinished("second") });
  fireEvent.click(screen.getByText("shelve first"));
  fireEvent.click(finishedSection());
  fireEvent.click(screen.getByText("shelve second"));
  await waitFor(() =>
    expect(onTaskShelved.mock.calls).toEqual([
      ["first", true],
      ["second", false],
    ])
  );
});

it("shows persistence errors from moving a task to Finished", async () => {
  const { onTaskShelved } = fixture();
  onTaskShelved.mockRejectedValue(new Error("Could not save changes"));
  fireEvent.click(screen.getByText("shelve first"));
  expect(await screen.findByText("Error: Could not save changes")).toBeInTheDocument();
});

it("keeps the Finished section for the last finished card's exit", async () => {
  Element.prototype.animate = vi.fn(
    () => ({ cancel: vi.fn(), onfinish: null }) as unknown as Animation
  );
  try {
    const { deferred, onTaskDeleted } = deferredDeletion();
    const { setTasks } = fixture({ tasks: withFinished("first").slice(0, 1), onTaskDeleted });
    fireEvent.click(finishedSection());
    fireEvent.click(screen.getByText("delete first"));
    setTasks([]);
    await act(async () => deferred.resolve({ data: { id: "first" }, warnings: [] }));
    expect(screen.getByText("first").closest("[inert]")).not.toBeNull();
  } finally {
    delete (Element.prototype as Partial<Element>).animate;
  }
});

function withSnoozed(until: string, ...ids: string[]) {
  return TASKS.map((task) => (ids.includes(task.id) ? { ...task, snoozedUntil: until } : task));
}

function section(name: "Snoozed" | "Finished") {
  return screen.getByRole("button", { name: new RegExp(name) });
}

it("keeps snoozed tasks in their own collapsed section until the snooze ends", () => {
  fixture({ tasks: withSnoozed(LATER, "first") });
  expect(section("Snoozed")).toHaveAttribute("aria-expanded", "false");
  expect(screen.queryByText("first")).not.toBeInTheDocument();
  expect(keyboardTaskIds()).toEqual(["second", "unpinned"]);
});

it("lists a task whose snooze ended among the active ones", () => {
  fixture({ tasks: withSnoozed("2000-01-01T00:00:00.000Z", "first") });
  expect(screen.queryByRole("button", { name: /Snoozed/ })).not.toBeInTheDocument();
  expect(keyboardTaskIds()).toEqual(["first", "second", "unpinned"]);
});

it("walks active, snoozed and finished tasks in that order once expanded", () => {
  fixture({
    tasks: withSnoozed(LATER, "first").map((task) =>
      task.id === "second" ? { ...task, shelvedAt: SHELVED_AT } : task
    ),
  });
  fireEvent.click(section("Finished"));
  fireEvent.click(section("Snoozed"));
  expect(keyboardTaskIds()).toEqual(["unpinned", "first", "second"]);
});

it("expands the Snoozed section to reveal a snoozed task", () => {
  fixture({ tasks: withSnoozed(LATER, "second"), revealTaskId: "second" });
  expect(section("Snoozed")).toHaveAttribute("aria-expanded", "true");
  expect(screen.getByText("second")).toHaveAttribute("data-selected", "true");
});

it("snoozes a task from its card", async () => {
  const { onTaskSnoozed } = fixture();
  fireEvent.click(screen.getByText("snooze first"));
  await waitFor(() => expect(onTaskSnoozed).toHaveBeenCalledWith("first", LATER));
});

it("shows persistence errors from snoozing a task", async () => {
  const { onTaskSnoozed } = fixture();
  onTaskSnoozed.mockRejectedValue(new Error("Could not save changes"));
  fireEvent.click(screen.getByText("snooze first"));
  expect(await screen.findByText("Error: Could not save changes")).toBeInTheDocument();
});

it("snoozes a task until the date picked in the dialog", async () => {
  const { onTaskSnoozed } = fixture();
  fireEvent.click(screen.getByText("pick snooze first"));
  fireEvent.click(screen.getByRole("button", { name: "Next week" }));
  fireEvent.click(screen.getByRole("button", { name: "Snooze" }));
  await waitFor(() =>
    expect(onTaskSnoozed).toHaveBeenCalledWith(
      "first",
      startOfLocalDay(Date.now(), 7).toISOString()
    )
  );
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
});

it("turns the automatic moves to Finished off and back on for a task", async () => {
  const { onTaskAutoShelveChanged, setTasks } = fixture();
  fireEvent.click(screen.getByText("auto shelve first"));
  setTasks(TASKS.map((task) => (task.id === "second" ? { ...task, autoShelve: false } : task)));
  fireEvent.click(screen.getByText("auto shelve second"));
  await waitFor(() =>
    expect(onTaskAutoShelveChanged.mock.calls).toEqual([
      ["first", false],
      ["second", true],
    ])
  );
});

it("shows persistence errors from changing the automatic moves", async () => {
  const { onTaskAutoShelveChanged } = fixture();
  onTaskAutoShelveChanged.mockRejectedValue(new Error("Could not save changes"));
  fireEvent.click(screen.getByText("auto shelve first"));
  expect(await screen.findByText("Error: Could not save changes")).toBeInTheDocument();
});

function keyboardShortcuts() {
  return vi.mocked(useWorktreeListKeyboardShortcuts).mock.lastCall![0];
}

it("keeps the selection on the chosen task when another task leaves the list", () => {
  const { setTasks } = fixture();
  act(() => keyboardShortcuts().jumpToIndex(1));
  setTasks(TASKS.filter((task) => task.id !== "first"));
  expect(screen.getByText("second")).toHaveAttribute("data-selected", "true");
  expect(keyboardShortcuts().selectedTask?.id).toBe("second");
});

it("moves the selection from the chosen task after the list reorders", () => {
  const { setTasks } = fixture();
  act(() => keyboardShortcuts().jumpToIndex(0));
  setTasks([{ ...TASKS[2], pinOrder: -1 }, TASKS[0], TASKS[1]]);
  act(() => keyboardShortcuts().setSelectedIndex((index) => index + 1));
  expect(keyboardShortcuts().selectedTask?.id).toBe("second");
});

it("clears the selection when the chosen task leaves the list", () => {
  const { setTasks } = fixture();
  act(() => keyboardShortcuts().jumpToIndex(1));
  setTasks(TASKS.filter((task) => task.id !== "second"));
  setTasks(TASKS);
  expect(screen.getByText("second")).not.toHaveAttribute("data-selected");
  expect(keyboardShortcuts().selectedTask).toBeNull();
});

it("deletes tasks long in Finished without forcing their worktrees", async () => {
  const onTaskDeleted = vi
    .fn<TaskActions["delete"]>()
    .mockResolvedValue({ data: { id: "unpinned" }, warnings: [] });
  fixture({
    tasks: [{ ...TASKS[2], shelvedAt: "2026-01-01T00:00:00.000Z" }],
    onTaskDeleted,
    autoDeleteFinished: { finishedDays: 1, since: "2026-01-01T00:00:00.000Z" },
  });
  await waitFor(() =>
    expect(onTaskDeleted).toHaveBeenCalledWith("unpinned", { deleteWorktrees: true, force: false })
  );
});

it("closes its dialogs when a rotation opens another task over them", () => {
  const { dismissDialogs } = fixture();
  const shortcuts = () => vi.mocked(useWorktreeListKeyboardShortcuts).mock.lastCall![0];
  act(() => {
    shortcuts().setShowNew(true);
    shortcuts().setDeleteRequested(true);
  });
  expect(shortcuts().showNew).toBe(true);
  dismissDialogs();
  expect(shortcuts().showNew).toBe(false);
});
