// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { act, cleanup, renderHook } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import { LinearService } from "../services/linear";
import { IssueLinearInfo, Task, Workspace } from "../types";
import { resetGithubCache } from "../services/github";
import { taskLinearStore } from "../services/taskLinear";
import { onWorktreeGitStatusChanged, watchWorktreeGitStatus } from "../services/gitStatusWatch";
import { mergeGitStatuses, useWorktreeData } from "./useWorktreeData";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("../services/gitStatusWatch", () => ({
  watchWorktreeGitStatus: vi.fn(),
  onWorktreeGitStatusChanged: vi.fn(() => () => undefined),
}));
const pr = {
  repoSlug: "org/repo",
  number: 1,
  state: "open",
  title: "One",
  url: "https://github.com/org/repo/pull/1",
};
const task: Task = {
  id: "t1",
  workspaceId: "w1",
  linearIssueId: "i1",
  members: [],
  branchName: "feat",
  createdAt: "2026-10-07",
};
const tasks = [task];
const workspace: Workspace = { id: "w1", name: "One", repos: [], linearApiKey: "key" };
let fetchInfo: ReturnType<typeof vi.fn<LinearService["fetchIssueLinearInfoBatch"]>>;

beforeEach(() => {
  resetGithubCache();
  taskLinearStore.reset();
  vi.useFakeTimers();
  vi.setSystemTime(new Date("2026-10-07"));
  vi.mocked(invoke).mockReset().mockResolvedValue({});
  fetchInfo = vi
    .spyOn(LinearService.prototype, "fetchIssueLinearInfoBatch")
    .mockResolvedValue({ i1: { status: null, prs: [pr] } });
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

async function settle() {
  await act(async () => {
    await Promise.resolve();
  });
}

it("refreshes open PRs every minute while retaining the fifteen-minute Linear interval", async () => {
  vi.mocked(invoke).mockResolvedValue({
    "org/repo#1": { state: "open", isDraft: false, ci: "running", review: "pending" },
  });
  const { result } = renderHook(() => useWorktreeData(tasks, workspace));
  await settle();
  expect(invoke).toHaveBeenCalledOnce();
  await act(() => vi.advanceTimersByTimeAsync(4 * 60 * 1000));
  expect(invoke).toHaveBeenCalledTimes(5);
  expect(fetchInfo).toHaveBeenCalledOnce();
  await act(() => result.current.handleRefresh());
  expect(invoke).toHaveBeenCalledTimes(6);
  expect(fetchInfo).toHaveBeenCalledTimes(2);
});

it("pauses while hidden and refreshes on visibility when due", async () => {
  renderHook(() => useWorktreeData(tasks, workspace));
  await settle();
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
  await act(() => vi.advanceTimersByTimeAsync(6 * 60 * 1000));
  expect(invoke).toHaveBeenCalledOnce();
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
  await act(async () => {
    document.dispatchEvent(new Event("visibilitychange"));
  });
  expect(invoke).toHaveBeenCalledTimes(2);
});

it("keeps delayed results in their workspace cache after switching", async () => {
  let resolve!: (info: Record<string, IssueLinearInfo>) => void;
  fetchInfo.mockImplementationOnce(
    () =>
      new Promise((done) => {
        resolve = done;
      })
  );
  const otherTask = { ...task, id: "t2", workspaceId: "w2", linearIssueId: "i2" };
  const otherTasks = [otherTask];
  const otherWorkspace = { ...workspace, id: "w2" };
  fetchInfo.mockResolvedValue({ i2: { status: null, prs: [{ ...pr, repoSlug: "other/repo" }] } });
  const { rerender } = renderHook(
    ({ currentTasks, currentWorkspace }) => useWorktreeData(currentTasks, currentWorkspace),
    { initialProps: { currentTasks: tasks, currentWorkspace: workspace } }
  );
  await settle();
  rerender({ currentTasks: otherTasks, currentWorkspace: otherWorkspace });
  await settle();
  await act(async () => {
    resolve({ i1: { status: null, prs: [pr] } });
  });
  await act(() => vi.advanceTimersByTimeAsync(5 * 60 * 1000));
  expect(invoke).toHaveBeenCalledTimes(3);
  expect(invoke).toHaveBeenLastCalledWith("github_pr_status_batch", {
    prs: [{ repoSlug: "other/repo", number: 1 }],
  });
});

it("notifies workspace readiness even if Linear fails", async () => {
  fetchInfo.mockRejectedValue(new Error("offline"));
  const onReady = vi.fn();
  renderHook(() => useWorktreeData(tasks, workspace, onReady));
  await settle();
  expect(onReady).toHaveBeenCalledWith("w1");
  expect(invoke).not.toHaveBeenCalled();
});

it("refreshes known PRs manually even when Linear is unavailable", async () => {
  const { result } = renderHook(() => useWorktreeData(tasks, workspace));
  await settle();
  fetchInfo.mockRejectedValue(new Error("offline"));
  await act(() => result.current.handleRefresh());
  expect(invoke).toHaveBeenCalledTimes(2);
  expect(invoke).toHaveBeenLastCalledWith("github_pr_status_batch", {
    prs: [{ repoSlug: "org/repo", number: 1 }],
  });
});

it("notifies workspace readiness while an optional GitHub refresh is still pending", async () => {
  let resolve!: (statuses: Record<string, never>) => void;
  const pending = new Promise<Record<string, never>>((done) => {
    resolve = done;
  });
  vi.mocked(invoke).mockReturnValueOnce(pending);
  const onReady = vi.fn();
  renderHook(() => useWorktreeData(tasks, workspace, onReady));
  await settle();
  try {
    expect(invoke).toHaveBeenCalledWith("github_pr_status_batch", {
      prs: [{ repoSlug: "org/repo", number: 1 }],
    });
    expect(onReady).toHaveBeenCalledWith("w1");
  } finally {
    resolve({});
    await settle();
  }
});

it("keeps unchanged git status objects across refreshes", async () => {
  const member = {
    repoId: "r1",
    repoName: "repo",
    localPath: "/repo",
    path: "/wt/a",
    branchName: "feat",
  };
  const gitTasks = [
    { ...task, linearIssueId: undefined, members: [member, { ...member, path: "/wt/b" }] },
  ];
  const clean = { ahead: 0, behind: 0, dirty: false, last_commit_epoch: 1 };
  let dirtyB = false;
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === "git_worktree_status_batch"
      ? { "/wt/a": { ...clean }, "/wt/b": { ...clean, dirty: dirtyB } }
      : {}
  );
  const { result } = renderHook(() => useWorktreeData(gitTasks, workspace));
  await settle();
  const initial = result.current.gitStatuses;
  await act(() => result.current.handleRefresh());
  expect(result.current.gitStatuses).toBe(initial);
  dirtyB = true;
  await act(() => result.current.handleRefresh());
  expect(result.current.gitStatuses["/wt/a"]).toBe(initial["/wt/a"]);
  expect(result.current.gitStatuses["/wt/b"]).toEqual({ ...clean, dirty: true });
});

it("adds newly fetched git statuses without dropping previous ones", () => {
  const status = { ahead: 1, behind: 0, dirty: false, last_commit_epoch: 1 };
  const prev = { "/wt/a": status };
  const merged = mergeGitStatuses(prev, { "/wt/b": { ...status } });
  expect(merged["/wt/a"]).toBe(status);
  expect(merged["/wt/b"]).toEqual(status);
});

it("watches member worktrees and refreshes only the ones that changed", async () => {
  const member = {
    repoId: "r1",
    repoName: "repo",
    localPath: "/repo",
    path: "/wt/b",
    branchName: "feat",
  };
  const gitTasks = [
    { ...task, linearIssueId: undefined, members: [member, { ...member, path: "/wt/a" }] },
  ];
  vi.mocked(invoke).mockResolvedValue({});
  const { unmount } = renderHook(() => useWorktreeData(gitTasks, workspace));
  await settle();
  expect(watchWorktreeGitStatus).toHaveBeenLastCalledWith(["/wt/a", "/wt/b"]);
  const handler = vi.mocked(onWorktreeGitStatusChanged).mock.lastCall![0];
  vi.mocked(invoke).mockClear();
  await act(async () => handler(new Set(["/wt/a", "/elsewhere"])));
  expect(invoke).toHaveBeenCalledExactlyOnceWith("git_worktree_status_batch", {
    worktreePaths: ["/wt/a"],
    repoPath: "/repo",
  });
  unmount();
  expect(watchWorktreeGitStatus).toHaveBeenLastCalledWith([]);
});

it("does not let an older full refresh overwrite a newer event-driven status", async () => {
  const member = {
    repoId: "r1",
    repoName: "repo",
    localPath: "/repo",
    path: "/wt/a",
    branchName: "feat",
  };
  const gitTasks = [{ ...task, linearIssueId: undefined, members: [member] }];
  const before = { ahead: 0, behind: 0, dirty: false, last_commit_epoch: 1 };
  const after = { ...before, ahead: 1, last_commit_epoch: 2 };
  let finishFullRefresh!: (statuses: Record<string, typeof before>) => void;
  vi.mocked(invoke).mockResolvedValue({});
  const { result } = renderHook(() => useWorktreeData(gitTasks, workspace));
  await settle();
  vi.mocked(invoke).mockImplementation((command) =>
    command === "git_worktree_status_batch"
      ? new Promise((done) => {
          finishFullRefresh = done;
        })
      : Promise.resolve({})
  );
  let fullRefresh!: Promise<void>;
  act(() => {
    fullRefresh = result.current.handleRefresh();
  });
  const staleFinish = finishFullRefresh;
  const handler = vi.mocked(onWorktreeGitStatusChanged).mock.lastCall![0];
  vi.mocked(invoke).mockResolvedValue({ "/wt/a": after });
  await act(async () => handler(new Set(["/wt/a"])));
  expect(result.current.gitStatuses["/wt/a"]).toEqual(after);
  await act(async () => {
    staleFinish({ "/wt/a": before });
    await fullRefresh;
  });
  expect(result.current.gitStatuses["/wt/a"]).toEqual(after);
});

it("fetches only new worktrees when the tasks change, and all of them periodically", async () => {
  const member = {
    repoId: "r1",
    repoName: "repo",
    localPath: "/repo",
    path: "/wt/a",
    branchName: "feat",
  };
  const first = { ...task, linearIssueId: undefined, members: [member] };
  const second = { ...first, id: "t2", members: [{ ...member, path: "/wt/b" }] };
  const requested = () =>
    vi
      .mocked(invoke)
      .mock.calls.filter(([command]) => command === "git_worktree_status_batch")
      .map(([, args]) => (args as { worktreePaths: string[] }).worktreePaths);
  const { rerender } = renderHook(({ current }) => useWorktreeData(current, workspace), {
    initialProps: { current: [first] },
  });
  await settle();
  await act(() => vi.advanceTimersByTimeAsync(10 * 60 * 1000));
  rerender({ current: [{ ...first, pinOrder: 0 }] });
  await settle();
  expect(requested()).toEqual([["/wt/a"]]);
  rerender({ current: [first, second] });
  await settle();
  expect(requested()).toEqual([["/wt/a"], ["/wt/b"]]);
  await act(() => vi.advanceTimersByTimeAsync(6 * 60 * 1000));
  expect(requested()).toEqual([["/wt/a"], ["/wt/b"], ["/wt/a", "/wt/b"]]);
});

it("is not ready until the first load ends, even if the tasks change meanwhile", async () => {
  const member = {
    repoId: "r1",
    repoName: "repo",
    localPath: "/repo",
    path: "/wt/a",
    branchName: "feat",
  };
  const first = { ...task, linearIssueId: undefined, members: [member] };
  let finish!: (statuses: Record<string, never>) => void;
  vi.mocked(invoke).mockImplementation((command) =>
    command === "git_worktree_status_batch"
      ? new Promise((done) => {
          finish = done;
        })
      : Promise.resolve({})
  );
  const onReady = vi.fn();
  const { rerender } = renderHook(({ current }) => useWorktreeData(current, workspace, onReady), {
    initialProps: { current: [first] },
  });
  await settle();
  rerender({ current: [{ ...first, pinOrder: 0 }] });
  await settle();
  expect(onReady).not.toHaveBeenCalled();
  await act(async () => finish({}));
  await settle();
  expect(onReady).toHaveBeenCalledWith("w1");
});
