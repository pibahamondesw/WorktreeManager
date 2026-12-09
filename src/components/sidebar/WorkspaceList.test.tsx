// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import "@testing-library/jest-dom/vitest";
import { WorkspaceList } from "./WorkspaceList";
import { Task, Workspace } from "../../types";

vi.mock("./AddWorkspaceModal", () => ({ AddWorkspaceModal: () => null }));
vi.mock("./VaultSettingsModal", () => ({ VaultSettingsModal: () => null }));
vi.mock("./EditWorkspaceModal", () => ({
  EditWorkspaceModal: ({ workspace }: { workspace: Workspace }) => (
    <div data-testid="edit-workspace">{workspace.name}</div>
  ),
}));

const workspaces: Workspace[] = [
  { id: "ws-active", name: "Active workspace", repos: [] },
  { id: "ws-idle", name: "Idle workspace", repos: [] },
];

const task: Task = {
  id: "task-active",
  workspaceId: "ws-active",
  branchName: "feature/active",
  members: [],
  createdAt: "2026-09-21T00:00:00Z",
};

afterEach(cleanup);

const baseProps = {
  workspaces,
  selectedWorkspaceId: "ws-idle",
  onSelect: vi.fn(),
  onAdd: vi.fn(),
  onUpdate: vi.fn(),
  onRemove: vi.fn(),
  onReorder: vi.fn(),
  vault: { enabled: false, path: null },
  onCollapse: vi.fn(),
  doctorSeverity: null,
  onOpenSettings: vi.fn(),
  onOpenAutomations: vi.fn(),
  onOpenTask: vi.fn(),
  automationsNeedAttention: false,
};

const rowOf = (name: string) => screen.getByText(name).closest("[data-reorder-key]") as HTMLElement;

describe("WorkspaceList task dots", () => {
  it("shows a dot per task only in its own workspace", () => {
    render(
      <WorkspaceList
        {...baseProps}
        tasks={[task]}
        agentSessions={{ "task-active": { kind: "running" } }}
      />
    );

    expect(within(rowOf("Active workspace")).getByTitle("Agent session active")).toBeVisible();
    expect(within(rowOf("Idle workspace")).queryByTitle("Agent session active")).toBeNull();
  });

  it("gives each task its own state", () => {
    render(
      <WorkspaceList
        {...baseProps}
        tasks={[task, { ...task, id: "waiting" }, { ...task, id: "working" }]}
        agentSessions={{ "task-active": { kind: "running", hasError: true } }}
        agentActivities={{
          waiting: { state: "waiting", agent: "claude", surface: "chat", unread: true, at: 1 },
          working: { state: "working", agent: "codex", surface: "chat", unread: false, at: 1 },
        }}
      />
    );

    const row = within(rowOf("Active workspace"));
    expect(row.getByTitle("Agent error requires attention")).toHaveClass("bg-danger");
    expect(row.getByTitle("Agent needs your input")).toHaveClass("bg-warning");
    expect(row.getByTitle("Agent working")).toHaveClass("bg-success");
  });

  it("puts the most urgent dots first so a narrow sidebar never hides them", () => {
    render(
      <WorkspaceList
        {...baseProps}
        tasks={[task, { ...task, id: "waiting" }, { ...task, id: "failing" }]}
        agentSessions={{
          "task-active": { kind: "running" },
          failing: { kind: "running", hasError: true },
        }}
        agentActivities={{
          waiting: { state: "waiting", agent: "claude", surface: "chat", unread: true, at: 1 },
        }}
      />
    );

    expect(
      within(rowOf("Active workspace"))
        .getAllByTitle(/^Agent/)
        .map((dot) => dot.title)
    ).toEqual(["Agent error requires attention", "Agent needs your input", "Agent session active"]);
  });

  it("leaves out tasks without a live agent session", () => {
    render(
      <WorkspaceList
        {...baseProps}
        tasks={[task, { ...task, id: "ended" }]}
        agentSessions={{ ended: { kind: "exited", code: 0 } }}
      />
    );

    expect(within(rowOf("Active workspace")).queryByTitle("Agent session ended")).toBeNull();
  });

  it("keeps a live agent visible in a snoozed task", () => {
    render(
      <WorkspaceList
        {...baseProps}
        tasks={[
          { ...task, id: "snoozed", snoozedUntil: "2099-01-01T00:00:00Z" },
          { ...task, id: "snoozed-idle", snoozedUntil: "2099-01-01T00:00:00Z" },
        ]}
        agentActivities={{
          snoozed: { state: "waiting", agent: "claude", surface: "chat", unread: true, at: 1 },
        }}
      />
    );

    const row = within(rowOf("Active workspace"));
    expect(row.getAllByTitle(/^Agent/)).toHaveLength(1);
    expect(row.getByTitle("Agent needs your input")).toBeVisible();
  });
});

describe("WorkspaceList context menu", () => {
  it("edits a workspace from its right-click menu", () => {
    render(<WorkspaceList {...baseProps} tasks={[]} />);

    fireEvent.contextMenu(rowOf("Idle workspace"), { clientX: 10, clientY: 10 });
    fireEvent.click(screen.getByRole("menuitem", { name: "Edit workspace" }));

    expect(screen.queryByRole("menu")).toBeNull();
    expect(screen.getByTestId("edit-workspace")).toHaveTextContent("Idle workspace");
  });

  it("keeps removal out of the right-click menu", () => {
    render(<WorkspaceList {...baseProps} tasks={[]} />);

    fireEvent.contextMenu(rowOf("Active workspace"), { clientX: 10, clientY: 10 });

    expect(screen.getAllByRole("menuitem")).toHaveLength(1);
  });
});

describe("WorkspaceList resizing", () => {
  afterEach(() => localStorage.clear());

  it("restores the stored width within bounds", () => {
    localStorage.setItem("worktreemanager.sidebarWidth", "9999");
    render(<WorkspaceList {...baseProps} tasks={[]} />);

    expect(screen.getByRole("complementary")).toHaveStyle({ width: "480px" });
  });

  it("resizes from the keyboard and remembers the width", () => {
    render(<WorkspaceList {...baseProps} tasks={[]} />);

    const handle = screen.getByRole("separator", { name: "Resize sidebar" });
    fireEvent.keyDown(handle, { key: "ArrowRight" });

    expect(screen.getByRole("complementary")).toHaveStyle({ width: "256px" });
    expect(localStorage.getItem("worktreemanager.sidebarWidth")).toBe("256");
  });

  it("drags the edge without going below the minimum", () => {
    render(<WorkspaceList {...baseProps} tasks={[]} />);

    const handle = screen.getByRole("separator", { name: "Resize sidebar" });
    handle.setPointerCapture = vi.fn();
    fireEvent.pointerDown(handle, { button: 0, clientX: 240, pointerId: 1 });
    fireEvent.pointerMove(handle, { clientX: 300 });
    expect(screen.getByRole("complementary")).toHaveStyle({ width: "300px" });

    fireEvent.pointerMove(handle, { clientX: 0 });
    fireEvent.pointerUp(handle);

    expect(screen.getByRole("complementary")).toHaveStyle({ width: "180px" });
    expect(localStorage.getItem("worktreemanager.sidebarWidth")).toBe("180");
  });
});

describe("WorkspaceList automations entry point", () => {
  const renderList = (automationsNeedAttention: boolean, onOpenAutomations = vi.fn()) =>
    render(
      <WorkspaceList
        workspaces={workspaces}
        tasks={[]}
        selectedWorkspaceId="ws-idle"
        onSelect={vi.fn()}
        onAdd={vi.fn()}
        onUpdate={vi.fn()}
        onRemove={vi.fn()}
        onReorder={vi.fn()}
        vault={{ enabled: false, path: null }}
        onCollapse={vi.fn()}
        doctorSeverity={null}
        onOpenSettings={vi.fn()}
        onOpenAutomations={onOpenAutomations}
        onOpenTask={vi.fn()}
        automationsNeedAttention={automationsNeedAttention}
      />
    );

  it("opens automations from the footer and flags them only when they need attention", () => {
    const onOpenAutomations = vi.fn();
    renderList(false, onOpenAutomations);
    expect(screen.queryByText("Automations", { selector: "h2" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Automations" }));
    expect(onOpenAutomations).toHaveBeenCalledOnce();

    cleanup();
    renderList(true);
    expect(screen.getByRole("button", { name: "Automations (needs attention)" })).toContainElement(
      document.querySelector(".bg-warning") as HTMLElement
    );
  });
});

it("counts only active tasks per workspace", () => {
  render(
    <WorkspaceList
      workspaces={workspaces}
      tasks={[
        task,
        { ...task, id: "finished", shelvedAt: "2026-09-22T00:00:00Z" },
        { ...task, id: "snoozed", snoozedUntil: "2099-01-01T00:00:00Z" },
      ]}
      selectedWorkspaceId="ws-active"
      onSelect={vi.fn()}
      onAdd={vi.fn()}
      onUpdate={vi.fn()}
      onRemove={vi.fn()}
      onReorder={vi.fn()}
      vault={{ enabled: false, path: null }}
      onCollapse={vi.fn()}
      doctorSeverity={null}
      onOpenSettings={vi.fn()}
      onOpenAutomations={vi.fn()}
      onOpenTask={vi.fn()}
      automationsNeedAttention={false}
    />
  );
  expect(screen.getByText("1 task")).toBeInTheDocument();
});
