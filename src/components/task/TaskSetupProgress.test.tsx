// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { TaskSetupProgress } from "./TaskSetupProgress";
import {
  clearTaskSetup,
  initializeTaskSetup,
  getTaskSetup,
  planRepoSetup,
  updateSetupStep,
  updateTaskSetup,
} from "../../services/taskSetup";

vi.mock("./ScriptOutput", () => ({ ScriptOutput: () => null }));
import { Task } from "../../types";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  clearTaskSetup("progress-test");
});

it("keeps applicable setup progress across navigation and hides skipped steps", () => {
  const view = render(<TaskSetupProgress taskId="progress-test" />);
  expect(screen.queryByRole("status")).not.toBeInTheDocument();
  act(() =>
    initializeTaskSetup(
      { id: "progress-test", members: [{ repoId: "api", repoName: "API" }] } as Task,
      []
    )
  );
  expect(screen.getByRole("status")).toHaveTextContent("Setup running");
  act(() => {
    updateTaskSetup("progress-test", { ...getTaskSetup("progress-test")!, opened: true });
    updateSetupStep("progress-test", "api", "python", "skipped", []);
    updateSetupStep("progress-test", "api", "node", "running", []);
  });
  expect(screen.getByRole("status")).toHaveTextContent("Workspace opened · Setup running");
  expect(screen.queryByText(/API · Installing Python dependencies/)).not.toBeInTheDocument();
  expect(screen.getByText("API · Installing Node dependencies · running")).toBeInTheDocument();
  expect(screen.queryByText(/pending/)).not.toBeInTheDocument();
  view.unmount();
  render(<TaskSetupProgress taskId="progress-test" />);
  expect(screen.getByRole("status")).toHaveTextContent("Setup running");
  act(() =>
    updateTaskSetup("progress-test", {
      ...getTaskSetup("progress-test")!,
      active: false,
      warnings: [{ repoId: "api", stage: "config", message: "Configuration could not be copied." }],
    })
  );
  expect(screen.getByRole("status")).toHaveTextContent("Setup completed with warnings");
  expect(screen.getByText("API · Configuration could not be copied.")).toBeInTheDocument();
});

it("shows errors immediately and retains their details after setup and navigation", () => {
  initializeTaskSetup(
    { id: "progress-test", members: [{ repoId: "api", repoName: "API" }] } as Task,
    []
  );
  const view = render(<TaskSetupProgress taskId="progress-test" />);
  act(() => {
    updateSetupStep(
      "progress-test",
      "api",
      "node",
      "error",
      [],
      "pnpm install failed: registry unavailable"
    );
    updateSetupStep("progress-test", "api", "python", "running", []);
  });
  expect(screen.getByRole("status")).toHaveTextContent("Setup running · Errors detected");
  expect(screen.getByRole("status")).toHaveClass("text-danger");
  expect(screen.getByText("pnpm install failed: registry unavailable")).toBeInTheDocument();
  act(() => {
    updateTaskSetup("progress-test", { ...getTaskSetup("progress-test")!, active: false });
  });
  view.unmount();
  render(<TaskSetupProgress taskId="progress-test" />);
  expect(screen.getByRole("status")).toHaveTextContent("Setup completed with errors");
  expect(screen.getByText("pnpm install failed: registry unavailable")).toBeInTheDocument();
});

it.each([true, false])(
  "dismisses progress while active=%s without losing setup state or resurfacing on navigation",
  (active) => {
    initializeTaskSetup(
      { id: "progress-test", members: [{ repoId: "api", repoName: "API" }] } as Task,
      []
    );
    updateTaskSetup("progress-test", { ...getTaskSetup("progress-test")!, active });
    const view = render(<TaskSetupProgress taskId="progress-test" />);
    fireEvent.click(screen.getByRole("button", { name: "Dismiss setup progress" }));
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
    expect(getTaskSetup("progress-test")).toMatchObject({ active, dismissed: true });
    act(() => {
      updateSetupStep("progress-test", "api", "node", "completed", []);
      updateTaskSetup("progress-test", { ...getTaskSetup("progress-test")!, active: false });
    });
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
    expect(getTaskSetup("progress-test")?.repos[0].steps).toContainEqual({
      stage: "node",
      status: "completed",
    });
    view.unmount();
    render(<TaskSetupProgress taskId="progress-test" />);
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  }
);

function startSetup() {
  vi.useFakeTimers();
  initializeTaskSetup(
    { id: "progress-test", members: [{ repoId: "api", repoName: "API" }] } as Task,
    []
  );
  return render(<TaskSetupProgress taskId="progress-test" />);
}

function completeSetup() {
  act(() => {
    updateTaskSetup("progress-test", { ...getTaskSetup("progress-test")!, active: false });
  });
}

it("starts the countdown only after success and stays dismissed across navigation", () => {
  const view = startSetup();
  void act(() => vi.advanceTimersByTime(10000));
  expect(screen.getByRole("status")).toHaveTextContent("Setup running");
  expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
  completeSetup();
  expect(screen.getByRole("status")).toHaveTextContent("Setup completed");
  expect(screen.getByRole("status").querySelector("svg")).toBeInTheDocument();
  expect(screen.getByRole("progressbar")).toHaveClass("bg-accent");
  void act(() => vi.advanceTimersByTime(4999));
  expect(screen.getByRole("status")).toBeInTheDocument();
  void act(() => vi.advanceTimersByTime(1));
  expect(screen.queryByRole("status")).not.toBeInTheDocument();
  view.unmount();
  render(<TaskSetupProgress taskId="progress-test" />);
  expect(screen.queryByRole("status")).not.toBeInTheDocument();
});

it.each(["before", "during"])(
  "opening details %s the countdown requires manual dismissal",
  (when) => {
    const view = startSetup();
    if (when === "during") {
      completeSetup();
      void act(() => vi.advanceTimersByTime(2000));
    }
    const summary = screen.getByRole("status").closest("summary")!;
    fireEvent.click(summary);
    fireEvent.click(summary);
    if (when === "before") completeSetup();
    expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
    void act(() => vi.advanceTimersByTime(10000));
    expect(screen.getByRole("status")).toBeInTheDocument();
    view.unmount();
    render(<TaskSetupProgress taskId="progress-test" />);
    void act(() => vi.advanceTimersByTime(10000));
    expect(screen.getByRole("status")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Dismiss setup progress" }));
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  }
);

it.each(["error", "warning"])("keeps logs with a setup %s visible", (failure) => {
  startSetup();
  act(() => {
    if (failure === "error") {
      updateSetupStep("progress-test", "api", "node", "error", [], "Install failed");
    } else {
      updateTaskSetup("progress-test", {
        ...getTaskSetup("progress-test")!,
        warnings: [{ stage: "config", message: "Configuration could not be copied." }],
      });
    }
  });
  completeSetup();
  void act(() => vi.advanceTimersByTime(10000));
  expect(screen.getByRole("status")).toBeInTheDocument();
  expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
});

function finishSetupScript(status: "completed" | "error") {
  act(() => {
    planRepoSetup("progress-test", "api", ["script"], "worktreemanager");
    updateSetupStep("progress-test", "api", "script", "running", []);
  });
  act(() => {
    updateSetupStep("progress-test", "api", "script", status, []);
    updateTaskSetup("progress-test", { ...getTaskSetup("progress-test")!, active: false });
  });
}

it("auto-dismisses after a setup script completes", () => {
  startSetup();
  finishSetupScript("completed");
  expect(screen.getByRole("status")).toHaveTextContent("Setup completed");
  expect(screen.getByRole("progressbar")).toBeInTheDocument();
  void act(() => vi.advanceTimersByTime(5000));
  expect(screen.queryByRole("status")).not.toBeInTheDocument();
});

it("keeps a failed setup script visible", () => {
  startSetup();
  finishSetupScript("error");
  void act(() => vi.advanceTimersByTime(10000));
  expect(screen.getByRole("status")).toHaveTextContent("Setup completed with errors");
  expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
});

it("opening a setup script's output during the countdown requires manual dismissal", () => {
  startSetup();
  finishSetupScript("completed");
  void act(() => vi.advanceTimersByTime(2000));
  fireEvent.click(screen.getByRole("status").closest("summary")!);
  fireEvent.click(screen.getByRole("button", { name: /output/i }));
  expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
  void act(() => vi.advanceTimersByTime(10000));
  expect(screen.getByRole("status")).toBeInTheDocument();
});

it("cancels an active countdown if an error arrives", () => {
  startSetup();
  completeSetup();
  void act(() => vi.advanceTimersByTime(2000));
  act(() => {
    updateSetupStep("progress-test", "api", "node", "error", [], "Install failed");
  });
  void act(() => vi.advanceTimersByTime(10000));
  expect(screen.getByRole("status")).toHaveTextContent("Setup completed with errors");
  expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
});

it("offers retry and detected setup after a repository script finishes", () => {
  const rerun = vi.fn().mockResolvedValue(undefined);
  render(
    <TaskSetupProgress
      taskId="progress-test"
      controls={{ rerun, cancel: vi.fn(), restore: vi.fn() }}
    />
  );
  act(() => {
    initializeTaskSetup(
      { id: "progress-test", members: [{ repoId: "api", repoName: "API" }] } as Task,
      []
    );
    planRepoSetup("progress-test", "api", ["script"], "conductor");
    updateSetupStep("progress-test", "api", "script", "completed", []);
    updateTaskSetup("progress-test", { ...getTaskSetup("progress-test")!, active: false });
  });
  expect(screen.getByRole("status")).toHaveTextContent("Setup completed");
  expect(screen.queryByRole("button", { name: "Approve and run" })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Use detected setup" }));
  expect(rerun).toHaveBeenCalledWith("progress-test", "api", "detected");
  fireEvent.click(screen.getByRole("button", { name: "Run again" }));
  expect(rerun).toHaveBeenLastCalledWith("progress-test", "api", "retry");
});

it("offers stopping a running setup script and keeps finished script results visible", () => {
  const cancel = vi.fn().mockResolvedValue(undefined);
  const rerun = vi.fn().mockResolvedValue(undefined);
  render(
    <TaskSetupProgress taskId="progress-test" controls={{ rerun, cancel, restore: vi.fn() }} />
  );
  act(() => {
    initializeTaskSetup(
      { id: "progress-test", members: [{ repoId: "api", repoName: "API" }] } as Task,
      []
    );
    planRepoSetup("progress-test", "api", ["script"], "worktreemanager");
    updateSetupStep("progress-test", "api", "script", "running", []);
  });
  expect(
    screen.getByText(/API · Running setup script from \.worktreemanager\.toml · running/)
  ).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Stop" }));
  expect(cancel).toHaveBeenCalledWith("progress-test", "api");
  act(() => {
    updateSetupStep("progress-test", "api", "script", "completed", []);
    updateTaskSetup("progress-test", { ...getTaskSetup("progress-test")!, active: false });
  });
  fireEvent.click(screen.getByRole("button", { name: "Run again" }));
  expect(rerun).toHaveBeenCalledWith("progress-test", "api", "retry");
});

function waitForApproval(stage: "script" | "detected", message?: string) {
  initializeTaskSetup(
    { id: "progress-test", members: [{ repoId: "api", repoName: "API" }] } as Task,
    []
  );
  planRepoSetup(
    "progress-test",
    "api",
    [stage],
    stage === "script" ? "worktreemanager" : undefined
  );
  const warnings = [{ repoId: "api", stage, message: "Review before it runs." }];
  updateSetupStep("progress-test", "api", stage, "waiting", warnings, message);
  updateTaskSetup("progress-test", { ...getTaskSetup("progress-test")!, active: false });
}

it("shows a repository script waiting for approval and approves it on request", () => {
  waitForApproval("script", "make setup");
  const rerun = vi.fn().mockResolvedValue(undefined);
  render(
    <TaskSetupProgress
      taskId="progress-test"
      controls={{ rerun, cancel: vi.fn(), restore: vi.fn() }}
    />
  );
  expect(screen.getByRole("status")).toHaveTextContent("Setup waiting for review");
  expect(screen.getByText("make setup")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Run again" })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Approve and run" }));
  expect(rerun).toHaveBeenCalledWith("progress-test", "api", "approve");
});

it("confirms detected setup on request and shows why it failed", async () => {
  waitForApproval("detected");
  const rerun = vi.fn().mockRejectedValue(new Error("This repository's setup is still running."));
  render(
    <TaskSetupProgress
      taskId="progress-test"
      controls={{ rerun, cancel: vi.fn(), restore: vi.fn() }}
    />
  );
  expect(screen.getByText("API · Preparing detected setup · waiting")).toBeInTheDocument();
  await act(async () => fireEvent.click(screen.getByRole("button", { name: "Approve and run" })));
  expect(rerun).toHaveBeenCalledWith("progress-test", "api", "approve-detected");
  expect(screen.getByText("This repository's setup is still running.")).toBeInTheDocument();
});
