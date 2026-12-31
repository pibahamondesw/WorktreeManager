import { beforeEach, describe, expect, it, vi } from "vitest";
import { DEFAULT_STATE, AppState, Task } from "../types";
import { Operations } from "./operations";
import { AppBridge, dispatchCliBridge } from "./cliBridge";
import { ensureTaskNote } from "./notes";
import { beginSetupRun, clearTaskSetup, updateSetupStep } from "./taskSetup";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: unknown) => Promise<unknown>>(),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/path", () => ({ homeDir: vi.fn().mockResolvedValue("/home/test/") }));
vi.mock("./store", () => ({ persist: vi.fn().mockResolvedValue(undefined) }));
vi.mock("./notes", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./notes")>()),
  ensureTaskNote: vi.fn(),
}));

const member = (repoId: string) => ({
  repoId,
  repoName: repoId,
  localPath: `/repos/${repoId}`,
  path: `/wt/${repoId}/t`,
  branchName: "t",
});
const task = (id: string, repoIds = ["r1"]): Task => ({
  id,
  workspaceId: "w1",
  branchName: id,
  members: repoIds.map(member),
  createdAt: "2026-01-01T00:00:00.000Z",
});

let operations: Operations;
let state: AppState;
beforeEach(() => {
  vi.clearAllMocks();
  invoke.mockResolvedValue(undefined);
  ["t1", "t2"].forEach(clearTaskSetup);
  state = {
    ...DEFAULT_STATE,
    workspaces: ["w1", "w2", "w3"].map((id) => ({
      id,
      name: id,
      linearApiKey: "secret",
      repos: [{ id: "r1", name: "r1", localPath: "/repos/r1", worktreeBasePath: "/wt/r1" }],
    })),
    tasks: [task("t1"), task("t2", ["r1", "r2"])],
  };
  operations = new Operations(
    () => state,
    (next) => {
      state = next;
    },
    () => "cursor"
  );
});

const call = (method: string, params: Record<string, unknown> = {}, app?: AppBridge) =>
  dispatchCliBridge(
    operations,
    { id: "request1", version: 1, method, params },
    undefined,
    undefined,
    false,
    undefined,
    app
  );
const failure = (code: string) => ({ ok: false, error: { code } });

describe("task list actions", () => {
  it("pins, reorders and unpins tasks", async () => {
    await call("task.pin", { id: "t1" });
    expect(await call("task.pin", { id: "t2" })).toMatchObject({ ok: true, data: { pinOrder: 1 } });
    expect(await call("task.reorder", { id: "t2", to: "t1" })).toMatchObject({
      ok: true,
      data: { id: "t2", pinOrder: 0 },
    });
    await call("task.unpin", { id: "t2" });
    expect(operations.task("t2").pinOrder).toBeUndefined();
    expect(await call("task.reorder", { id: "t2", to: "t1" })).toMatchObject(
      failure("invalid_params")
    );
  });

  it("snoozes a task until a future date and unsnoozes it", async () => {
    const until = new Date(Date.now() + 60_000).toISOString();
    expect(await call("task.snooze", { id: "t1", until })).toMatchObject({
      ok: true,
      data: { snoozedUntil: until },
    });
    await call("task.unsnooze", { id: "t1" });
    expect(operations.task("t1").snoozedUntil).toBeUndefined();
    expect(await call("task.snooze", { id: "t1", until: "2020-01-01" })).toMatchObject(
      failure("invalid_params")
    );
  });

  it("moves a task to Finished and back", async () => {
    expect(await call("task.move", { id: "t1", section: "finished" })).toMatchObject({
      ok: true,
      data: { id: "t1" },
    });
    expect(operations.task("t1").shelvedAt).toBeDefined();
    await call("task.move", { id: "t1", section: "active" });
    expect(operations.task("t1").shelvedAt).toBeUndefined();
    expect(await call("task.move", { id: "t1", section: "snoozed" })).toMatchObject(
      failure("invalid_params")
    );
  });

  it("turns the automatic move to Finished off and on", async () => {
    await call("task.auto-finish", { id: "t1", state: "off" });
    expect(operations.task("t1").autoShelve).toBe(false);
    await call("task.auto-finish", { id: "t1", state: "on" });
    expect(operations.task("t1").autoShelve).toBeUndefined();
  });

  it("renames a task and marks its pull request ready through the shared operations", async () => {
    const rename = vi.spyOn(operations, "renameTask").mockResolvedValue(task("t1"));
    const ready = vi.spyOn(operations, "markPrReadyByUrl").mockResolvedValue({
      url: "https://github.com/org/repo/pull/1",
      title: "One",
      state: "open",
      number: 1,
      repoSlug: "org/repo",
    });
    await call("task.rename", { id: "t1", title: " New title " });
    expect(rename).toHaveBeenCalledWith("t1", "New title");
    const url = "https://github.com/org/repo/pull/1";
    expect(await call("task.pr-ready", { id: "t1", pr: url })).toMatchObject({ data: { url } });
    expect(ready).toHaveBeenCalledWith("t1", url);
  });
});

describe("navigation", () => {
  it("shows tasks and workspaces through the app", async () => {
    const navigation = { openTask: vi.fn(), browse: vi.fn(), selectWorkspace: vi.fn() };
    expect(await call("task.open", { id: "t1" }, { navigation })).toMatchObject({
      data: { id: "t1" },
    });
    expect(navigation.openTask).toHaveBeenCalledWith(state.tasks[0]);
    const selected = await call("workspace.select", { id: "w2" }, { navigation });
    expect(navigation.selectWorkspace).toHaveBeenCalledWith("w2");
    expect(JSON.stringify(selected)).not.toContain("secret");
    expect(await call("task.open", { id: "missing" }, { navigation })).toMatchObject(
      failure("not_found")
    );
    expect(await call("task.open", { id: "t1" })).toMatchObject(failure("app_not_ready"));
  });

  it("shows a web page in a task's browser", async () => {
    const navigation = { openTask: vi.fn(), browse: vi.fn(), selectWorkspace: vi.fn() };
    const url = "http://localhost:3000/";
    expect(await call("task.browse", { id: "t1", url }, { navigation })).toMatchObject({
      data: { id: "t1" },
    });
    expect(navigation.browse).toHaveBeenCalledWith(state.tasks[0], url);
    expect(
      await call("task.browse", { id: "t1", url: "file:///etc/passwd" }, { navigation })
    ).toMatchObject(failure("invalid_params"));
    expect(navigation.browse).toHaveBeenCalledOnce();
  });

  it("moves a workspace to another one's place", async () => {
    const ids = () => state.workspaces.map((workspace) => workspace.id);
    const moved = await call("workspace.reorder", { id: "w1", to: "w3" });
    expect(ids()).toEqual(["w2", "w3", "w1"]);
    expect(JSON.stringify(moved)).not.toContain("secret");
    await call("workspace.reorder", { id: "w1", to: "w2" });
    await call("workspace.reorder", { id: "w1", to: "w1" });
    expect(ids()).toEqual(["w1", "w2", "w3"]);
    expect(await call("workspace.reorder", { id: "w1", to: "nope" })).toMatchObject(
      failure("not_found")
    );
  });
});

describe("task note", () => {
  it("prints the note's path and explains why there is none", async () => {
    expect(await call("task.note", { id: "t1" })).toMatchObject(failure("vault_disabled"));
    state = { ...state, vault: { enabled: true, path: "/vault" } };
    vi.mocked(ensureTaskNote).mockResolvedValueOnce("/vault/note.md").mockResolvedValueOnce(null);
    expect(await call("task.note", { id: "t1" })).toMatchObject({
      data: { path: "/vault/note.md" },
    });
    expect(await call("task.note", { id: "t1" })).toMatchObject(failure("note_failed"));
  });
});

describe("task setup", () => {
  it("prints the setup steps without what identifies a reviewed script", async () => {
    expect(await call("task.setup", { id: "t1" })).toMatchObject({ ok: true, data: null });
    beginSetupRun(state.tasks[0]);
    updateSetupStep("t1", "r1", "script", "waiting", [], "make setup", "reviewed-hash");
    updateSetupStep("t1", "r1", "config", "completed", []);
    expect(await call("task.setup", { id: "t1" })).toMatchObject({
      data: {
        active: true,
        repos: [
          {
            repoId: "r1",
            source: null,
            steps: [
              { stage: "script", status: "waiting", message: "make setup" },
              { stage: "config", status: "completed" },
            ],
          },
        ],
        warnings: [],
      },
    });
    expect(JSON.stringify(await call("task.setup", { id: "t1" }))).not.toContain("reviewed-hash");
  });

  it("reports the repositories whose setup still waits for review until it runs", async () => {
    state = { ...state, tasks: [{ ...state.tasks[0], setupWaiting: ["r1"] }] };
    expect(await call("task.setup", { id: "t1" })).toMatchObject({
      ok: true,
      data: { active: false, waiting: ["r1"], repos: [], warnings: [] },
    });
    beginSetupRun(state.tasks[0]);
    updateSetupStep("t1", "r1", "script", "running", []);
    expect(await call("task.setup", { id: "t1" })).toMatchObject({
      data: { active: true, waiting: [] },
    });
  });

  it("retries a repository's setup without ever approving it", async () => {
    const rerun = vi
      .spyOn(operations, "rerunRepoSetup")
      .mockResolvedValue({ data: { repoId: "r1", steps: [] }, warnings: [] });
    expect(await call("task.setup-retry", { id: "t1" })).toMatchObject({
      ok: true,
      data: { repoId: "r1" },
      warnings: [],
    });
    expect(rerun).toHaveBeenLastCalledWith("t1", "r1", "retry");
    await call("task.setup-retry", { id: "t2", repo: "r2", detected: true });
    expect(rerun).toHaveBeenLastCalledWith("t2", "r2", "detected");
    expect(await call("task.setup-retry", { id: "t2" })).toMatchObject(failure("invalid_params"));
    expect(await call("task.setup-retry", { id: "t2", repo: "r9" })).toMatchObject(
      failure("not_found")
    );
    expect(await call("task.setup-retry", { id: "t1", detected: "approve" })).toMatchObject(
      failure("invalid_params")
    );
    expect(rerun).toHaveBeenCalledTimes(2);
  });

  it("starts, reports and stops a repository's start script without approving it", async () => {
    const start = vi
      .spyOn(operations, "startRepo")
      .mockResolvedValue({ repoId: "r1", repoName: "r1", status: "waiting", run: 0 });
    const stop = vi.spyOn(operations, "stopRepoStart").mockResolvedValue(undefined);
    const listed = [{ repoId: "r1", repoName: "r1", status: null }];
    vi.spyOn(operations, "listRepoStarts").mockResolvedValue(listed);
    expect(await call("task.start", { id: "t1", variant: "Web" })).toMatchObject({
      ok: true,
      data: { taskId: "t1", repoId: "r1", status: "waiting" },
    });
    expect(start).toHaveBeenCalledExactlyOnceWith("t1", "r1", { variant: "Web" });
    expect(await call("task.start-status", { id: "t1" })).toMatchObject({ data: listed });
    expect(await call("task.start-stop", { id: "t2", repo: "r2" })).toMatchObject({
      data: { taskId: "t2", repoId: "r2", stopping: true },
    });
    expect(stop).toHaveBeenCalledExactlyOnceWith("t2", "r2");
    expect(await call("task.start", { id: "t2" })).toMatchObject(failure("invalid_params"));
  });

  it("stops only a running setup script", async () => {
    expect(await call("task.setup-stop", { id: "t1" })).toMatchObject(failure("setup_inactive"));
    beginSetupRun(state.tasks[0]);
    updateSetupStep("t1", "r1", "script", "running", []);
    expect(await call("task.setup-stop", { id: "t1" })).toMatchObject({
      ok: true,
      data: { repoId: "r1", stopping: true },
    });
    expect(invoke).toHaveBeenCalledWith("script_cancel", { taskId: "t1", session: "setup:r1" });
  });
});
