// @vitest-environment jsdom
import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ResourceMonitor } from "./ResourceMonitor";
import { ResourceSnapshot, RESOURCE_SAMPLE_INTERVAL_MS } from "../../services/resources";
import { Task, Workspace } from "../../types";

const mocks = vi.hoisted(() => ({ invoke: vi.fn(), suppress: vi.fn(), restore: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));
vi.mock("../../services/codeEditor", () => ({
  editorPresentation: { suppress: mocks.suppress, covers: () => false },
}));

const GB = 1024 ** 3;
const MB = 1024 ** 2;

const workspaces: Workspace[] = [{ id: "ws", name: "Main workspace", repos: [] }];

function task(id: string, title: string): Task {
  return {
    id,
    workspaceId: "ws",
    branchName: `feature/${id}`,
    linearIssueTitle: title,
    members: [
      {
        repoId: "repo",
        repoName: "repo",
        localPath: "/repo",
        path: `/worktrees/${id}`,
        branchName: `feature/${id}`,
      },
    ],
    createdAt: "2026-12-01T00:00:00Z",
  };
}

const tasks = [task("light", "Light task"), task("heavy", "Heavy task"), task("idle", "Idle task")];

const snapshot: ResourceSnapshot = {
  usedMemoryBytes: 12 * GB,
  totalMemoryBytes: 16 * GB,
  tasks: [
    { taskId: "light", cpuPercent: 3.4, memoryBytes: 300 * MB, processes: 2 },
    { taskId: "heavy", cpuPercent: 142.6, memoryBytes: 2.5 * GB, processes: 9 },
    { taskId: "idle", cpuPercent: 0, memoryBytes: 0, processes: 0 },
  ],
};

const openMonitor = () => fireEvent.click(screen.getByRole("button", { name: "Resources" }));

beforeEach(() => {
  mocks.invoke.mockReset();
  mocks.suppress.mockReturnValue(mocks.restore);
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("ResourceMonitor", () => {
  it("does not sample while closed", () => {
    render(<ResourceMonitor tasks={tasks} workspaces={workspaces} onOpenTask={vi.fn()} />);

    expect(mocks.invoke).not.toHaveBeenCalled();
  });

  it("lists the tasks running processes, heaviest memory first", async () => {
    mocks.invoke.mockResolvedValue(snapshot);
    render(<ResourceMonitor tasks={tasks} workspaces={workspaces} onOpenTask={vi.fn()} />);

    openMonitor();

    const dialog = await screen.findByRole("dialog", { name: "Resources" });
    await within(dialog).findByText("Heavy task");
    expect(mocks.invoke).toHaveBeenCalledWith("resource_snapshot", {
      tasks: tasks.map((t) => ({ taskId: t.id, paths: [`/worktrees/${t.id}`] })),
    });
    expect(within(dialog).getByText("System memory 12.0 GB of 16.0 GB")).toBeVisible();
    const rows = within(dialog).getAllByRole("listitem");
    expect(rows.map((row) => row.textContent)).toEqual([
      "Heavy taskMain workspace143%2.5 GB",
      "Light taskMain workspace3%300 MB",
    ]);
  });

  it("says so when no task runs processes", async () => {
    mocks.invoke.mockResolvedValue({ ...snapshot, tasks: [] });
    render(<ResourceMonitor tasks={tasks} workspaces={workspaces} onOpenTask={vi.fn()} />);

    openMonitor();

    expect(await screen.findByText("No task is running processes.")).toBeVisible();
  });

  it("opens the clicked task and closes", async () => {
    mocks.invoke.mockResolvedValue(snapshot);
    const onOpenTask = vi.fn();
    render(<ResourceMonitor tasks={tasks} workspaces={workspaces} onOpenTask={onOpenTask} />);
    openMonitor();

    fireEvent.click(await screen.findByRole("button", { name: /Heavy task/ }));

    expect(onOpenTask).toHaveBeenCalledWith(tasks[1]);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shows a sampling error", async () => {
    mocks.invoke.mockRejectedValue("Could not read processes");
    render(<ResourceMonitor tasks={tasks} workspaces={workspaces} onOpenTask={vi.fn()} />);

    openMonitor();

    expect(await screen.findByRole("alert")).toHaveTextContent("Could not read processes");
  });

  it("samples again after the interval and stops once closed", async () => {
    vi.useFakeTimers();
    mocks.invoke.mockResolvedValue(snapshot);
    render(<ResourceMonitor tasks={tasks} workspaces={workspaces} onOpenTask={vi.fn()} />);
    openMonitor();
    await act(async () => {});
    expect(mocks.invoke).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(RESOURCE_SAMPLE_INTERVAL_MS);
    });
    expect(mocks.invoke).toHaveBeenCalledTimes(2);

    fireEvent.keyDown(document, { key: "Escape" });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(RESOURCE_SAMPLE_INTERVAL_MS * 3);
    });
    expect(mocks.invoke).toHaveBeenCalledTimes(2);
    expect(screen.getByRole("button", { name: "Resources" })).toHaveFocus();
  });

  it("closes from its close button and on outside clicks", async () => {
    mocks.invoke.mockResolvedValue(snapshot);
    render(<ResourceMonitor tasks={tasks} workspaces={workspaces} onOpenTask={vi.fn()} />);

    openMonitor();
    fireEvent.click(await screen.findByRole("button", { name: "Close resources" }));
    expect(screen.queryByRole("dialog")).toBeNull();

    openMonitor();
    await screen.findByRole("dialog");
    fireEvent.keyDown(document, { key: "Tab" });
    fireEvent.pointerDown(document.body);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });
});
