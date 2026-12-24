import { beforeEach, describe, expect, it, vi } from "vitest";
import { AppState, DEFAULT_STATE, Task } from "../types";
import { dispatchCliBridge } from "./cliBridge";
import { MemoryWorktreeLifecycle } from "./memoryWorktreeLifecycle";
import { Operations } from "./operations";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke, Channel: class {} }));
vi.mock("./store", () => ({ persist: vi.fn().mockResolvedValue(undefined) }));

const task = (id: string, linearIssueIdentifier?: string): Task => ({
  id,
  workspaceId: "w1",
  branchName: id,
  linearIssueIdentifier,
  createdAt: "2026-01-01T00:00:00.000Z",
  members: [
    { repoId: "r1", repoName: "r1", localPath: "/repos/r1", path: `/wt/${id}`, branchName: id },
  ],
});
const usageTask = (id: string, issue: string | null) => ({
  id,
  issue,
  folders: [`/wt/${id}`],
  createdAt: "2026-01-01T00:00:00.000Z",
});

let state: AppState;
let lifecycle: MemoryWorktreeLifecycle;
let operations: Operations;

beforeEach(() => {
  invoke.mockReset().mockResolvedValue({ totals: {} });
  state = { ...DEFAULT_STATE, tasks: [task("t1", "WOR-1"), task("t2", "WOR-1"), task("t3")] };
  lifecycle = new MemoryWorktreeLifecycle().seed(state.tasks);
  operations = new Operations(
    () => state,
    (next) => {
      state = next;
    },
    () => "cursor",
    vi.fn().mockResolvedValue(undefined),
    lifecycle
  );
});

const call = (method: string, params: Record<string, unknown>) =>
  dispatchCliBridge(operations, { version: 1, id: "1", method, params });

describe("wtm usage", () => {
  it("reads a task's usage", async () => {
    expect(await call("usage.task", { id: "t3" })).toMatchObject({ ok: true });
    expect(invoke).toHaveBeenCalledWith("token_usage_task", { task: usageTask("t3", null) });
  });

  it("adds up every task of an issue", async () => {
    await call("usage.issue", { issue: "wor-1" });
    expect(invoke).toHaveBeenCalledWith("token_usage_issue", {
      issue: "WOR-1",
      tasks: [usageTask("t1", "WOR-1"), usageTask("t2", "WOR-1")],
    });
  });

  it("reads a run's usage and reports a failure", async () => {
    invoke.mockRejectedValue("No run r9");
    expect(await call("usage.run", { name: "babysitter", runId: "r9" })).toMatchObject({
      ok: false,
      error: { code: "token_usage_failed", message: "No run r9" },
    });
    expect(invoke).toHaveBeenCalledWith("token_usage_run", { name: "babysitter", runId: "r9" });
  });
});

describe("deleting a task", () => {
  it("records its usage first", async () => {
    await operations.deleteTask("t1", { deleteWorktrees: true });
    expect(lifecycle.recordedTokenUsage.map(({ id }) => id)).toEqual(["t1"]);
  });

  it("goes on when its usage cannot be recorded", async () => {
    lifecycle.fail("recordTokenUsage");
    const { warnings } = await operations.deleteTask("t1", { deleteWorktrees: true });
    expect(warnings).toContainEqual(expect.objectContaining({ stage: "record_token_usage" }));
    expect(state.tasks.map(({ id }) => id)).toEqual(["t2", "t3"]);
  });
});
