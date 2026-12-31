import { taskLinearStore } from "./taskLinear";
import { githubPrStatus, refreshGithubPrs, resetGithubCache } from "./github";
import { beforeEach, describe, expect, it, onTestFinished, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { DEFAULT_STATE, AppState, EditorApp, Task, Workspace } from "../types";
import { Operations, CreateTaskInput } from "./operations";
import { openEditorForWorktree } from "./openEditor";
import { archiveTaskNote, ensureTaskNote } from "./notes";
import { LinearService } from "./linear";
import { UnreachableError } from "./linearFailure";
import { restorePinnedPlace, restoreTaskPin } from "./taskPins";
import { compareTaskPins, normalizeTasks } from "../utils";
import { taskNoteFileName } from "./notes";
import { clearRepoStarts, getRepoStart, getRepoStarts } from "./repoStart";
import { closeTaskSessions } from "./taskSessions";
import {
  beginSetupRun,
  initializeTaskSetup,
  endSetupRun,
  clearTaskSetup,
  DetectedStep,
  dismissTaskSetup,
  getTaskSetup,
} from "./taskSetup";
import { ResolvedScripts, resetScriptApprovalsCache } from "./repoScripts";
import { loadScriptApprovals, persist } from "./store";
import { MemoryWorktreeLifecycle } from "./memoryWorktreeLifecycle";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
  Channel: class {
    onmessage?: (message: unknown) => void;
  },
}));
vi.mock("./store", () => ({
  persist: vi.fn(),
  loadScriptApprovals: vi.fn().mockResolvedValue({}),
}));
vi.mock("./notes", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./notes")>()),
  ensureTaskNote: vi.fn().mockResolvedValue("/note"),
  archiveTaskNote: vi.fn().mockResolvedValue(undefined),
}));
vi.mock("./taskSessions", () => ({ closeTaskSessions: vi.fn().mockResolvedValue(undefined) }));

const workspace: Workspace = {
  id: "w1",
  name: "Payments",
  repos: ["api", "web"].map((name) => ({
    id: name,
    name,
    localPath: `/repos/${name}`,
    worktreeBasePath: `/wt/${name}`,
  })),
};
const input: CreateTaskInput = {
  workspaceId: "w1",
  branchName: "pedro/wor-80",
  linearIssue: { id: "issue-id", identifier: "WOR-80", title: "Local CLI" },
};
const task: Task = {
  id: "t1",
  workspaceId: "w1",
  branchName: "feature",
  createdAt: "2026-09-11",
  members: workspace.repos.map((repo) => ({
    repoId: repo.id,
    repoName: repo.name,
    localPath: repo.localPath,
    path: `${repo.worktreeBasePath}/feature`,
    branchName: "feature",
  })),
};
const apiPath = "/wt/api/pedro/wor-80";
const webPath = "/wt/web/pedro/wor-80";

const detectedOutcomes: DetectedStep[] = [
  { stage: "doppler", status: "skipped" },
  { stage: "node", status: "completed" },
  { stage: "python", status: "skipped" },
];

function fixture(tasks: Task[] = [], editor: EditorApp = "cursor") {
  let state: AppState = {
    ...DEFAULT_STATE,
    workspaces: [workspace],
    tasks,
    selectedWorkspaceId: workspace.id,
  };
  const save = vi.fn().mockResolvedValue(undefined);
  const publish = vi.fn((next: AppState) => {
    state = next;
  });
  const lifecycle = new MemoryWorktreeLifecycle().seed(tasks);
  lifecycle.detectedSteps = () => detectedOutcomes;
  const operations = new Operations(
    () => state,
    publish,
    () => editor,
    save,
    lifecycle
  );
  return { operations, save, publish, lifecycle };
}

const noScripts: ResolvedScripts = {
  present: true,
  source: null,
  setup: null,
  setupHash: null,
  teardown: null,
  teardownHash: null,
  starts: [],
};

beforeEach(() => {
  taskLinearStore.reset();
  vi.clearAllMocks();
  resetScriptApprovalsCache();
  vi.mocked(loadScriptApprovals).mockResolvedValue({});
  vi.mocked(invoke).mockResolvedValue(undefined);
  vi.mocked(closeTaskSessions).mockResolvedValue(undefined);
});

describe("shared operations", () => {
  it("saves an enabled vault before installing Codex instructions", async () => {
    const { operations, save } = fixture();
    const vault = { enabled: true, path: "/custom/vault" };
    vi.mocked(invoke).mockImplementation((async (command: string) => {
      if (command === "sync_vault_agent") {
        expect(save).toHaveBeenCalledWith([["vault", vault]]);
        expect(operations.getState().vault).toEqual(vault);
      }
    }) as typeof invoke);
    await operations.updateVault(vault);
    expect(invoke).toHaveBeenCalledWith("sync_vault_agent", {
      agent: "codex",
      vaultPath: vault.path,
      repair: false,
    });
    expect(invoke).toHaveBeenCalledWith("sync_vault_agent", {
      agent: "claude",
      vaultPath: vault.path,
      repair: false,
    });
  });

  it("retains the vault on Codex setup failure and repairs without rewriting state", async () => {
    const { operations, save } = fixture();
    const vault = { enabled: true, path: "/vault" };
    vi.mocked(invoke).mockRejectedValueOnce("Permission denied");
    await expect(operations.updateVault(vault)).rejects.toThrow(
      "Vault settings were saved, but agent setup failed: Codex: Permission denied"
    );
    expect(operations.getState().vault).toEqual(vault);
    expect(invoke).toHaveBeenCalledWith("sync_vault_agent", {
      agent: "claude",
      vaultPath: "/vault",
      repair: false,
    });
    await operations.repairVaultAgents("codex");
    expect(invoke).toHaveBeenLastCalledWith("sync_vault_agent", {
      agent: "codex",
      vaultPath: "/vault",
      repair: true,
    });
    expect(save).toHaveBeenCalledTimes(1);
  });

  it("reports failures for both agents without rolling back the enabled vault", async () => {
    const { operations } = fixture();
    const vault = { enabled: true, path: "/vault" };
    vi.mocked(invoke).mockRejectedValueOnce("Codex denied").mockRejectedValueOnce("Claude denied");
    await expect(operations.updateVault(vault)).rejects.toThrow(
      "Codex: Codex denied; Claude Code: Claude denied"
    );
    expect(operations.getState().vault).toEqual(vault);
    await operations.repairVaultAgents();
    expect(invoke).toHaveBeenCalledWith("sync_vault_agent", {
      agent: "codex",
      vaultPath: "/vault",
      repair: true,
    });
    expect(invoke).toHaveBeenLastCalledWith("sync_vault_agent", {
      agent: "claude",
      vaultPath: "/vault",
      repair: true,
    });
  });

  it("keeps successful Codex setup when Claude fails and repairs only Claude on request", async () => {
    const { operations, save } = fixture();
    vi.mocked(invoke)
      .mockResolvedValueOnce(undefined)
      .mockRejectedValueOnce("Claude permission denied");
    await expect(operations.updateVault({ enabled: true, path: "/vault" })).rejects.toThrow(
      "agent setup failed: Claude Code: Claude permission denied"
    );
    vi.mocked(invoke).mockClear();
    await operations.repairVaultAgents("claude");
    expect(invoke).toHaveBeenCalledExactlyOnceWith("sync_vault_agent", {
      agent: "claude",
      vaultPath: "/vault",
      repair: true,
    });
    expect(save).toHaveBeenCalledOnce();
  });

  it("does not touch Codex instructions if vault persistence fails", async () => {
    const { operations, save } = fixture();
    save.mockRejectedValueOnce(new Error("Disk full"));
    await expect(operations.updateVault({ enabled: true, path: "/vault" })).rejects.toMatchObject({
      code: "persist_failed",
    });
    expect(invoke).not.toHaveBeenCalled();
    expect(operations.getState().vault).toEqual(DEFAULT_STATE.vault);
  });

  it("disables the vault and can retry cleanup without discarding the path", async () => {
    const { operations } = fixture();
    const vault = { enabled: false, path: "/vault" };
    vi.mocked(invoke).mockRejectedValueOnce("Permission denied");
    await expect(operations.updateVault(vault)).rejects.toThrow("agent cleanup failed: Codex:");
    expect(operations.getState().vault).toEqual(vault);
    expect(invoke).toHaveBeenCalledWith("sync_vault_agent", {
      agent: "claude",
      vaultPath: null,
      repair: false,
    });
    await operations.repairVaultAgents("codex");
    expect(invoke).toHaveBeenLastCalledWith("sync_vault_agent", {
      agent: "codex",
      vaultPath: null,
      repair: true,
    });
  });

  it("validates every destination before creating and waits for setup", async () => {
    const { operations, lifecycle } = fixture();
    const releaseSetup = lifecycle.hold("runDetectedSetup");
    let complete = false;
    const creating = operations.createTask(input).then((result) => {
      complete = true;
      return result;
    });
    await vi.waitFor(() =>
      expect(lifecycle.targets("runDetectedSetup")).toEqual([apiPath, webPath])
    );
    expect(complete).toBe(false);
    expect(operations.getState().tasks).toHaveLength(1);
    releaseSetup();
    const result = await creating;
    expect(result.data.members).toHaveLength(2);
    expect(result.data.linearIssueId).toBe("issue-id");
    expect(result.data.workspaceFilePath).toBeNull();
    expect([...lifecycle.worktrees.keys()]).toEqual([apiPath, webPath]);
    expect(result.setup).toHaveLength(2);
    for (const member of result.data.members)
      expect(result.setup?.find((entry) => entry.repoId === member.repoId)?.steps).toContainEqual({
        stage: "python",
        status: "skipped",
      });
    expect(result.warnings).toEqual([]);
    const steps = lifecycle.calls.map((call) => call.step);
    expect(steps.indexOf("validateWorktrees")).toBeLessThan(steps.indexOf("addWorktree"));
    expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).toEqual([
      "automation_app_event",
    ]);
  });

  it("marks the tasks an automation creates", async () => {
    const { operations } = fixture();
    const { data: manual } = await operations.createTask(input);
    expect(manual.automationId).toBeUndefined();
    const { data: created } = await operations.createTask({
      ...input,
      branchName: "wtm/pr-babysitter/1a2b3c4d",
      linearIssue: undefined,
      automationId: "pr-babysitter",
    });
    expect(operations.task(created.id).automationId).toBe("pr-babysitter");
  });

  it("reports created and deleted tasks to the automation engine", async () => {
    const { operations } = fixture([task]);
    const appEvents = () =>
      vi
        .mocked(invoke)
        .mock.calls.filter(([command]) => command === "automation_app_event")
        .map(([, args]) => (args as { event: { type: string; task: { id: string } } }).event);
    const { data: created } = await operations.createTask({ ...input, automationId: "reviewer" });
    await operations.deleteTask(created.id, { deleteWorktrees: false });
    await operations.deleteWorkspace("w1", { deleteWorktrees: false });
    await vi.waitFor(() => expect(appEvents()).toHaveLength(3));
    expect(appEvents()[0]).toEqual({
      type: "task.created",
      task: {
        id: created.id,
        workspaceId: "w1",
        branch: "pedro/wor-80",
        automationId: "reviewer",
        linearIssue: "WOR-80",
      },
    });
    expect(appEvents().map(({ type, task }) => [type, task.id])).toEqual([
      ["task.created", created.id],
      ["task.deleted", created.id],
      ["task.deleted", "t1"],
    ]);
  });

  it("starts each repository's branch from the base the caller asks for", async () => {
    const { operations, lifecycle } = fixture();
    const { data: created } = await operations.createTask({
      ...input,
      baseRefs: { [workspace.repos[0].id]: "origin/develop" },
    });
    const [first, second] = created.members;
    expect(lifecycle.bases.get(first.path)).toBe("origin/develop");
    expect(lifecycle.bases.has(second.path)).toBe(false);
  });

  it("keeps an exact branch as given, without the owner's prefix", async () => {
    const { operations, lifecycle } = fixture();
    const { data: created } = await operations.createTask({
      ...input,
      branchName: "feature/review",
      linearIssue: undefined,
      exactBranch: true,
    });
    expect(created.branchName).toBe("feature/review");
    expect(created.members.map((member) => member.path)).toEqual([
      "/wt/api/feature/review",
      "/wt/web/feature/review",
    ]);
    expect(lifecycle.targets("resolveManualWorktree")).toEqual([]);
  });

  it("creates with another editor, renames the workspace, opens Cursor and cleans by task ID", async () => {
    const { operations, lifecycle } = fixture([], "codex");
    const { data: created } = await operations.createTask(input);
    expect(lifecycle.copiedConfigs.get(apiPath)).toEqual([
      ".codex",
      ".agents",
      ".env",
      ".env.local",
      ".env.development",
      ".env.development.local",
    ]);
    await operations.updateWorkspace(workspace.id, { name: "Renamed payments" });
    const opened = {
      message: "Cursor opened",
      workspaceFile: `/workspaces/${created.id}.code-workspace`,
    };
    vi.mocked(invoke).mockResolvedValueOnce(opened);
    await expect(
      openEditorForWorktree(
        "cursor",
        created.members.map((member) => member.path),
        created.id,
        created.workspaceFilePath
      )
    ).resolves.toEqual(opened);
    expect(invoke).toHaveBeenCalledWith("open_editor", {
      editor: "cursor",
      folders: created.members.map((member) => member.path),
      taskId: created.id,
      legacyWorkspaceFilePath: null,
    });
    await operations.deleteTask(created.id, { deleteWorktrees: true });
    expect(lifecycle.removedTaskWorkspaces).toEqual([created]);
    expect(lifecycle.worktrees.size).toBe(0);
    expect(lifecycle.cleanedTasks).toEqual([created]);
    expect(operations.getState().tasks).toEqual([]);
  });

  it("starts every worktree before waiting and reports failures only after all settle", async () => {
    const { operations, lifecycle } = fixture();
    lifecycle.fail("addWorktree", (path) => path === apiPath);
    const releaseWeb = lifecycle.hold("addWorktree", (path) => path === webPath);
    let finished = false;
    const creating = operations.createTask(input).catch((error: unknown) => {
      finished = true;
      return error;
    });
    await vi.waitFor(() => expect(lifecycle.targets("addWorktree")).toHaveLength(2));
    expect(finished).toBe(false);
    expect(operations.getState().tasks).toEqual([]);
    releaseWeb();
    expect(await creating).toMatchObject({
      code: "create_failed",
      details: {
        completedMembers: [expect.objectContaining({ repoId: "web" })],
        failedMembers: [expect.objectContaining({ repoId: "api" })],
      },
    });
    expect([...lifecycle.worktrees.keys()]).toEqual([webPath]);
  });

  it("opens after basic preparation, runs repo setups concurrently and releases the mutation queue", async () => {
    const { operations, lifecycle } = fixture();
    const releaseSetup = lifecycle.hold("runDetectedSetup");
    let releaseOpening!: () => void;
    const opening = new Promise<void>((resolve) => {
      releaseOpening = resolve;
    });
    const ready = vi.fn(async (created: Task) => {
      expect(operations.task(created.id)).toEqual(created);
      expect(created.workspaceFilePath).toBeNull();
      expect(lifecycle.copiedConfigs.size).toBe(2);
      await opening;
      return true;
    });
    const creating = operations.createTask(input, undefined, ready);
    await vi.waitFor(() => expect(ready).toHaveBeenCalledOnce());
    expect(lifecycle.targets("runDetectedSetup")).toEqual([]);
    releaseOpening();
    await vi.waitFor(() => expect(lifecycle.targets("runDetectedSetup")).toHaveLength(2));
    const created = operations.getState().tasks[0];
    expect(getTaskSetup(created.id)).toMatchObject({ active: true, opened: true });
    dismissTaskSetup(created.id);
    await operations.change(() => ({ selectedWorkspaceId: null }));
    await expect(
      operations.deleteTask(created.id, { deleteWorktrees: true })
    ).rejects.toMatchObject({ code: "setup_active" });
    await expect(
      operations.deleteWorkspace("w1", { deleteWorktrees: false })
    ).rejects.toMatchObject({ code: "setup_active" });
    expect(closeTaskSessions).not.toHaveBeenCalled();
    releaseSetup();
    await creating;
    expect(getTaskSetup(created.id)?.active).toBe(false);
    await operations.deleteTask(created.id, { deleteWorktrees: false });
    expect(getTaskSetup(created.id)).toBeUndefined();
    expect(lifecycle.worktrees.size).toBe(2);
  });

  it("waits for configuration and note creation before announcing readiness", async () => {
    const { operations, lifecycle } = fixture();
    await operations.change(() => ({ vault: { enabled: true, path: "/vault" } }));
    const releaseCopy = lifecycle.hold("copyLocalConfigs");
    let releaseNote!: () => void;
    const note = new Promise<void>((resolve) => {
      releaseNote = resolve;
    });
    vi.mocked(ensureTaskNote).mockImplementationOnce(async () => {
      await note;
      return "/note";
    });
    const ready = vi.fn().mockResolvedValue(true);
    const creating = operations.createTask(input, undefined, ready);
    await vi.waitFor(() => expect(ensureTaskNote).toHaveBeenCalled());
    expect(ready).not.toHaveBeenCalled();
    releaseCopy();
    await vi.waitFor(() =>
      expect(
        getTaskSetup(operations.getState().tasks[0].id)?.repos.every(
          (repo) => repo.steps[0].status === "completed"
        )
      ).toBe(true)
    );
    expect(ready).not.toHaveBeenCalled();
    releaseNote();
    await creating;
    expect(ready).toHaveBeenCalledOnce();
  });

  it.each([false, true])(
    "waits for detected preparation before opening (failure: %s)",
    async (fails) => {
      const { operations, lifecycle } = fixture();
      const releasePreparation = lifecycle.hold("prepareDetectedSetup");
      if (fails) lifecycle.fail("prepareDetectedSetup");
      const ready = vi.fn().mockResolvedValue(true);
      const creating = operations.createTask(input, undefined, ready);
      await vi.waitFor(() => expect(lifecycle.targets("prepareDetectedSetup")).toHaveLength(2));
      expect(ready).not.toHaveBeenCalled();
      releasePreparation();
      const result = await creating;
      expect(ready).toHaveBeenCalledOnce();
      expect(result.warnings).toHaveLength(fails ? 2 : 0);
      expect(lifecycle.targets("runDetectedSetup")).toHaveLength(fails ? 0 : 2);
      expect(operations.getState().tasks).toHaveLength(1);
      expect(JSON.stringify(result)).not.toContain("fake");
      expect(getTaskSetup(result.data.id)?.active).toBe(false);
    }
  );

  it("continues setup when opening fails and reports warnings instead of success", async () => {
    const { operations } = fixture();
    const progress = vi.fn();
    const result = await operations.createTask(input, progress, async () => {
      throw new Error("private");
    });
    expect(result.warnings).toContainEqual(expect.objectContaining({ stage: "open" }));
    expect(result.setup?.every((repo) => repo.steps.some((step) => step.stage === "python"))).toBe(
      true
    );
    expect(progress).toHaveBeenLastCalledWith("Setup completed with warnings");
    expect(getTaskSetup(result.data.id)).toMatchObject({ active: false, opened: false });
    expect(JSON.stringify(result)).not.toContain("private");
  });

  it("rejects duplicate retries while detected setup is being prepared", async () => {
    const { operations, lifecycle } = fixture([task]);
    const releasePreparation = lifecycle.hold("prepareDetectedSetup");
    const retrying = operations.rerunRepoSetup(task.id, "api");
    await vi.waitFor(() =>
      expect(lifecycle.targets("prepareDetectedSetup")).toEqual([task.members[0].path])
    );
    await expect(operations.rerunRepoSetup(task.id, "api")).rejects.toMatchObject({
      code: "setup_active",
    });
    releasePreparation();
    await retrying;
    expect(getTaskSetup(task.id)?.active).toBe(false);
    expect(lifecycle.targets("prepareDetectedSetup")).toHaveLength(1);
  });

  it.each([false, true])(
    "reports typed setup errors and continues other repositories (transport failure: %s)",
    async (rejected) => {
      const { operations, lifecycle } = fixture();
      const message = "pnpm CLI not found on PATH";
      const failing = detectedOutcomes.map((step) =>
        step.stage === "node" ? { ...step, status: "error" as const, message } : step
      );
      lifecycle.detectedSteps = (path) => (path === apiPath ? failing : detectedOutcomes);
      if (rejected) lifecycle.fail("runDetectedSetup", (path) => path === apiPath);
      const releaseWeb = lifecycle.hold("runDetectedSetup", (path) => path === webPath);
      const creating = operations.createTask(input);
      await vi.waitFor(() => {
        const created = operations.getState().tasks[0];
        expect(created).toBeDefined();
        expect(getTaskSetup(created.id)).toMatchObject({
          active: true,
          repos: [
            {
              steps: expect.arrayContaining([
                expect.objectContaining({ stage: "node", status: "error" }),
              ]) as unknown,
            },
            {
              steps: expect.arrayContaining([
                expect.objectContaining({ stage: "node", status: "pending" }),
              ]) as unknown,
            },
          ],
        });
      });
      releaseWeb();
      const result = await creating;
      const setup = getTaskSetup(result.data.id)!;
      expect(setup.active).toBe(false);
      expect(setup.repos[0].steps.find((step) => step.stage === "node")?.message).toBe(
        rejected ? undefined : message
      );
      expect(setup.warnings).toContainEqual(
        expect.objectContaining({ repoId: "api", stage: "node" })
      );
      expect(result.warnings.filter((warning) => warning.stage === "node")).toHaveLength(1);
      expect(result.setup?.[1].steps).toContainEqual({ stage: "node", status: "completed" });
      expect(JSON.stringify(result)).not.toContain(message);
      expect(JSON.stringify(setup)).not.toContain("fake");
      expect(result.data).toEqual(operations.getState().tasks[0]);
    }
  );

  it("selects repositories and preserves manual branch resolution", async () => {
    const { operations, lifecycle } = fixture();
    const result = await operations.createTask({
      workspaceId: "w1",
      branchName: "feature",
      repoIds: ["web"],
    });
    expect(result.data.members).toEqual([
      {
        repoId: "web",
        repoName: "web",
        localPath: "/repos/web",
        path: "/wt/web/user/feature",
        branchName: "user/feature",
      },
    ]);
    expect([...lifecycle.worktrees.keys()]).toEqual(["/wt/web/user/feature"]);
  });

  it("says why a repository cannot be used before any worktree is created", async () => {
    const { operations, lifecycle } = fixture();
    lifecycle.fail("validateRepos");
    await expect(operations.createTask(input)).rejects.toMatchObject({
      code: "invalid_repositories",
      message: expect.stringContaining("\nfake validateRepos failure") as string,
    });
    expect(lifecycle.worktrees.size).toBe(0);
  });

  it("rejects invalid destinations before any worktree is created", async () => {
    const { operations, lifecycle } = fixture();
    lifecycle.fail("validateWorktrees");
    await expect(operations.createTask(input)).rejects.toMatchObject({
      code: "invalid_worktrees",
      message: expect.stringContaining(`· ${webPath}\nfake validateWorktrees failure`) as string,
      details: {
        failedMembers: [
          { repoId: "api", reason: "fake validateWorktrees failure" },
          { repoId: "web", reason: "fake validateWorktrees failure" },
        ],
      },
    });
    expect(lifecycle.worktrees.size).toBe(0);
    expect(operations.getState().tasks).toEqual([]);
  });

  it("rejects worktrees another task owns as a conflict", async () => {
    const owner = {
      ...task,
      members: task.members.map((member) => ({
        ...member,
        path: `/wt/${member.repoId}/pedro/wor-80`,
      })),
    };
    const { operations, lifecycle } = fixture([owner]);
    await expect(operations.createTask(input)).rejects.toMatchObject({ code: "conflict" });
    expect(lifecycle.targets("addWorktree")).toEqual([]);
    expect(operations.getState().tasks).toEqual([owner]);
  });

  it("reports partial creation without deleting anything or claiming success", async () => {
    const { operations, lifecycle } = fixture();
    lifecycle.fail("addWorktree", (path) => path === webPath);
    await expect(operations.createTask(input)).rejects.toMatchObject({
      code: "create_failed",
      message: expect.stringContaining(`· ${webPath}\nfake addWorktree failure`) as string,
      details: {
        completedMembers: [expect.objectContaining({ repoId: "api" })],
        failedMembers: [{ repoId: "web", reason: "fake addWorktree failure" }],
        attemptedMember: { repoId: "web" },
      },
    });
    expect(operations.getState().tasks).toEqual([]);
    expect([...lifecycle.worktrees.keys()]).toEqual([apiPath]);
  });

  it.each(["doppler", "node", "python"] as const)(
    "retains a task when %s fails and reports the affected repos",
    async (stage) => {
      const { operations, lifecycle } = fixture();
      lifecycle.detectedSteps = () =>
        detectedOutcomes.map((step) =>
          step.stage === stage ? { ...step, status: "error", message: "secret-token" } : step
        );
      const result = await operations.createTask(input);
      expect(result.warnings.map((warning) => warning.repoId)).toEqual(["api", "web"]);
      expect(JSON.stringify(result)).not.toContain("secret-token");
      expect(operations.getState().tasks).toHaveLength(1);
    }
  );

  it("keeps the task when local configuration cannot be copied", async () => {
    const { operations, lifecycle } = fixture();
    lifecycle.fail("copyLocalConfigs", (path) => path === apiPath);
    const result = await operations.createTask(input);
    expect(result.warnings).toEqual([expect.objectContaining({ stage: "config", repoId: "api" })]);
    expect(result.setup?.[0].steps[0]).toEqual({ stage: "config", status: "error" });
    expect(result.setup?.[0].steps).toContainEqual({ stage: "node", status: "completed" });
    expect(operations.getState().tasks).toHaveLength(1);
  });

  it("includes the copy error in the local configuration warning", async () => {
    const { operations, lifecycle } = fixture();
    lifecycle.fail("copyLocalConfigs", (path) => path === apiPath);
    const result = await operations.createTask(input);
    expect(result.warnings[0].message).toBe(
      "config did not complete: fake copyLocalConfigs failure; retry this setup or cleanup step manually."
    );
  });

  it("keeps the generic warning when an optional step fails without a message", async () => {
    const { operations, lifecycle } = fixture();
    vi.spyOn(lifecycle, "copyLocalConfigs").mockRejectedValue(undefined);
    const result = await operations.createTask(input);
    expect(result.warnings[0].message).toBe(
      "config did not complete; retry this setup or cleanup step manually."
    );
  });

  it("reports created resources when persistence fails without publishing the task", async () => {
    const { operations, save, publish, lifecycle } = fixture();
    save.mockRejectedValueOnce(new Error("disk full"));
    await expect(operations.createTask(input)).rejects.toMatchObject({
      code: "persist_failed",
      details: { task: { members: expect.any(Array) as unknown } },
    });
    expect(publish).not.toHaveBeenCalled();
    expect(lifecycle.worktrees.size).toBe(2);
    expect(lifecycle.targets("copyLocalConfigs")).toEqual([]);
  });

  it("serializes UI and CLI mutations, publishes after save, and recovers after failure", async () => {
    const { operations, save, publish } = fixture();
    let releaseSave!: () => void;
    save.mockImplementationOnce(
      () =>
        new Promise<void>((resolve) => {
          releaseSave = resolve;
        })
    );
    const first = operations.updateWorkspace("w1", { name: "Renamed" });
    const second = operations.change((state) => ({ selectedWorkspaceId: state.workspaces[0].id }));
    await vi.waitFor(() => expect(save).toHaveBeenCalledOnce());
    expect(publish).not.toHaveBeenCalled();
    releaseSave();
    await Promise.all([first, second]);
    expect(operations.workspace("w1").name).toBe("Renamed");
    save.mockRejectedValueOnce(new Error("disk full"));
    await expect(operations.updateWorkspace("w1", { name: "Lost" })).rejects.toMatchObject({
      code: "persist_failed",
    });
    await operations.updateWorkspace("w1", { name: "Recovered" });
    expect(operations.workspace("w1").name).toBe("Recovered");
  });

  it("retains all records after partial workspace deletion and supports explicit retry", async () => {
    const { operations, lifecycle } = fixture([task]);
    lifecycle.fail("removeWorktree", (path) => path.startsWith("/wt/web"));
    await expect(operations.deleteWorkspace("w1", { deleteWorktrees: true })).rejects.toMatchObject(
      {
        code: "delete_failed",
        message: expect.stringContaining(
          "· /wt/web/feature\nfake removeWorktree failure"
        ) as string,
        details: {
          removed: [task.members[0]],
          failed: [{ ...task.members[1], reason: "fake removeWorktree failure" }],
        },
      }
    );
    expect(operations.getState().tasks).toEqual([task]);
    expect(operations.getState().workspaces).toEqual([workspace]);
    expect(archiveTaskNote).not.toHaveBeenCalled();
    expect(lifecycle.removedTaskWorkspaces).toEqual([]);
    expect(lifecycle.cleanedTasks).toEqual([]);
    expect(lifecycle.forgottenTasks).toEqual([]);
    lifecycle.succeed("removeWorktree");
    await operations.deleteWorkspace("w1", { deleteWorktrees: true, force: true });
    expect(lifecycle.worktrees.size).toBe(0);
    expect(operations.getState().workspaces).toEqual([]);
    expect(operations.getState().tasks).toEqual([]);
    expect(archiveTaskNote).toHaveBeenCalledWith(DEFAULT_STATE.vault, task, true);
    expect(lifecycle.forgottenTasks).toEqual([task]);
  });

  it("keeps worktrees and local configs when forgetting a task", async () => {
    const { operations, lifecycle } = fixture([task]);
    await operations.deleteTask("t1", { deleteWorktrees: false });
    expect(closeTaskSessions).toHaveBeenCalledWith("t1");
    expect(lifecycle.worktrees.size).toBe(2);
    expect(lifecycle.removedTaskWorkspaces).toEqual([task]);
    expect(lifecycle.cleanedTasks).toEqual([]);
    expect(lifecycle.forgottenTasks).toEqual([task]);
    expect(archiveTaskNote).toHaveBeenCalled();
  });

  it.each([false, true])(
    "deletes the task when its stored data cannot be removed (delete worktrees: %s)",
    async (deleteWorktrees) => {
      const { operations, lifecycle } = fixture([task]);
      lifecycle.fail("forgetTaskData");
      const result = await operations.deleteTask(task.id, { deleteWorktrees });
      expect(result.warnings).toEqual([expect.objectContaining({ stage: "forget_task_data" })]);
      expect(operations.getState().tasks).toEqual([]);
    }
  );

  it.each([false, true])(
    "cleans stable and legacy workspace paths (delete worktrees: %s)",
    async (deleteWorktrees) => {
      const legacy = { ...task, workspaceFilePath: "/workspaces/payments/feature.code-workspace" };
      const { operations, lifecycle } = fixture([legacy]);
      await operations.deleteTask(legacy.id, { deleteWorktrees });
      expect(lifecycle.removedTaskWorkspaces).toEqual([legacy]);
      expect(operations.getState().tasks).toEqual([]);
    }
  );

  it("reports workspace cleanup failures without retaining a deleted task", async () => {
    const { operations, lifecycle } = fixture([task]);
    lifecycle.fail("removeTaskWorkspace");
    const result = await operations.deleteTask(task.id, { deleteWorktrees: false });
    expect(result.warnings).toEqual([expect.objectContaining({ stage: "workspace_file" })]);
    expect(operations.getState().tasks).toEqual([]);
  });

  it("reports failed post-removal cleanups as warnings after deleting the task", async () => {
    const { operations, lifecycle } = fixture([task]);
    lifecycle.failingCleanups.push("doppler_cleanup");
    const result = await operations.deleteTask(task.id, { deleteWorktrees: true });
    expect(result.warnings).toEqual([expect.objectContaining({ stage: "doppler_cleanup" })]);
    expect(lifecycle.worktrees.size).toBe(0);
    expect(operations.getState().tasks).toEqual([]);
    expect(archiveTaskNote).toHaveBeenCalled();
  });

  it("does not delete resources if sessions cannot be closed", async () => {
    const { operations, lifecycle } = fixture([task]);
    vi.mocked(closeTaskSessions).mockRejectedValueOnce(new Error("busy"));
    await expect(operations.deleteTask("t1", { deleteWorktrees: true })).rejects.toMatchObject({
      code: "sessions_active",
    });
    expect(lifecycle.calls.filter((call) => call.step !== "readScripts")).toEqual([]);
    expect(operations.task("t1")).toBe(task);
  });

  it("releases the mutation queue while removing worktrees and rejects edits to the task", async () => {
    const { operations, lifecycle } = fixture([task]);
    const releaseRemoval = lifecycle.hold("removeWorktree");
    const deleting = operations.deleteTask("t1", { deleteWorktrees: true });
    await vi.waitFor(() => expect(lifecycle.targets("removeWorktree")).not.toHaveLength(0));
    await operations.change(() => ({ selectedWorkspaceId: null }));
    expect(operations.getState().selectedWorkspaceId).toBeNull();
    expect(operations.task("t1")).toBe(task);
    for (const attempt of [
      operations.deleteTask("t1", { deleteWorktrees: true }),
      operations.setTaskAgent("t1", "codex"),
      operations.setTaskShelved("t1", true),
      operations.snoozeTask("t1", null),
      operations.setTaskAutoShelve("t1", false),
      operations.deleteWorkspace("w1", { deleteWorktrees: false }),
    ])
      await expect(attempt).rejects.toMatchObject({ code: "task_deleting" });
    await operations.shelveTasks(["t1"]);
    expect(operations.task("t1").shelvedAt).toBeUndefined();
    const tasksBefore = operations.getState().tasks;
    await operations.recordTaskActivity({ t1: "2026-03-01T00:00:00.000Z" });
    expect(operations.getState().tasks).toBe(tasksBefore);
    releaseRemoval();
    await deleting;
    expect(operations.getState().tasks).toEqual([]);
  });

  it("keeps the queue free while creating worktrees and never hands them out twice", async () => {
    const { operations, lifecycle } = fixture();
    const releaseWorktrees = lifecycle.hold("addWorktree");
    const creating = operations.createTask(input);
    await vi.waitFor(() => expect(lifecycle.targets("addWorktree")).toHaveLength(2));
    await operations.change(() => ({ selectedWorkspaceId: null }));
    expect(operations.getState().selectedWorkspaceId).toBeNull();
    await expect(operations.createTask(input)).rejects.toMatchObject({ code: "conflict" });
    await expect(
      operations.deleteWorkspace("w1", { deleteWorktrees: false })
    ).rejects.toMatchObject({ code: "task_creating" });
    expect(lifecycle.targets("addWorktree")).toHaveLength(2);
    releaseWorktrees();
    await creating;
    expect(operations.getState().tasks).toHaveLength(1);
    await operations.deleteWorkspace("w1", { deleteWorktrees: false });
    expect(operations.getState().workspaces).toEqual([]);
  });

  it("never creates the same branch of a shared repository from two workspaces at once", async () => {
    const { operations, lifecycle } = fixture();
    const sharedRepo = { ...workspace.repos[0], worktreeBasePath: "/other/api" };
    await operations.change((state) => ({
      workspaces: [...state.workspaces, { id: "w2", name: "Shared", repos: [sharedRepo] }],
    }));
    const releaseWorktrees = lifecycle.hold("addWorktree");
    const creating = operations.createTask(input);
    await vi.waitFor(() => expect(lifecycle.targets("addWorktree")).toHaveLength(2));
    await expect(operations.createTask({ ...input, workspaceId: "w2" })).rejects.toMatchObject({
      code: "conflict",
    });
    expect(lifecycle.targets("addWorktree")).toEqual([apiPath, webPath]);
    releaseWorktrees();
    await creating;
  });

  it("frees the worktrees of a failed creation for a retry", async () => {
    const { operations, lifecycle } = fixture();
    lifecycle.fail("addWorktree", (path) => path === webPath);
    await expect(operations.createTask(input)).rejects.toMatchObject({ code: "create_failed" });
    lifecycle.succeed("addWorktree");
    await operations.createTask(input);
    expect(operations.getState().tasks).toHaveLength(1);
  });

  it("keeps the queue free while deleting a workspace and rejects changes inside it", async () => {
    const { operations, lifecycle } = fixture([task]);
    const releaseRemoval = lifecycle.hold("removeWorktree");
    const deleting = operations.deleteWorkspace("w1", { deleteWorktrees: true });
    await vi.waitFor(() => expect(lifecycle.targets("removeWorktree")).toHaveLength(2));
    await operations.change(() => ({ firstPromptTemplate: "" }));
    for (const attempt of [
      operations.createTask(input),
      operations.deleteWorkspace("w1", { deleteWorktrees: true }),
    ])
      await expect(attempt).rejects.toMatchObject({ code: "workspace_deleting" });
    await expect(operations.setTaskAgent("t1", "codex")).rejects.toMatchObject({
      code: "task_deleting",
    });
    releaseRemoval();
    await deleting;
    expect(operations.getState().workspaces).toEqual([]);
    expect(operations.getState().tasks).toEqual([]);
  });

  it("removes different repositories in parallel and one repository's worktrees in turns", async () => {
    const other = {
      ...task,
      id: "t2",
      members: task.members.map((member) => ({ ...member, path: `${member.path}-2` })),
    };
    const { operations, lifecycle } = fixture([task, other]);
    const releaseRemoval = lifecycle.hold("removeWorktree");
    const deleting = operations.deleteWorkspace("w1", { deleteWorktrees: true });
    await vi.waitFor(() => expect(lifecycle.targets("removeWorktree")).toHaveLength(2));
    await operations.change(() => ({ firstPromptTemplate: "" }));
    expect(lifecycle.targets("removeWorktree")).toEqual(["/wt/api/feature", "/wt/web/feature"]);
    releaseRemoval();
    await deleting;
    expect(lifecycle.worktrees.size).toBe(0);
  });

  it("allows editing a task again after a failed deletion", async () => {
    const { operations, lifecycle } = fixture([task]);
    lifecycle.fail("removeWorktree");
    await expect(operations.deleteTask("t1", { deleteWorktrees: true })).rejects.toMatchObject({
      code: "delete_failed",
    });
    await operations.setTaskAgent("t1", "codex");
    expect(operations.task("t1").agent).toBe("codex");
  });

  it("requires an explicit workspace deletion mode only when tasks exist", async () => {
    await expect(fixture([task]).operations.deleteWorkspace("w1")).rejects.toMatchObject({
      code: "invalid_params",
    });
    await expect(fixture().operations.deleteWorkspace("w1")).resolves.toMatchObject({
      data: { id: "w1" },
    });
  });
});

const waitingStep = (taskId: string) =>
  getTaskSetup(taskId)?.repos[0].steps.find((step) => step.status === "waiting");

describe("repository scripts", () => {
  const declared = (overrides: Partial<ResolvedScripts>): ResolvedScripts => ({
    ...noScripts,
    source: "worktreemanager",
    ...overrides,
  });

  function scripted(resolved: ResolvedScripts, tasks: Task[] = [], exitCode: number | null = 0) {
    const result = fixture(tasks);
    result.lifecycle.scripts.set("/repos/api", resolved);
    result.lifecycle.exitCode = () => exitCode;
    return result;
  }

  it("runs approved repository setup instead of detected steps and passes context as env", async () => {
    vi.mocked(loadScriptApprovals).mockResolvedValue({ "/repos/api": ["setup-hash"] });
    const { operations, lifecycle } = scripted(
      declared({ setup: "pnpm install", setupHash: "setup-hash" })
    );
    const result = await operations.createTask(input);
    const created = result.data;
    const [run] = lifecycle.scriptRuns;
    expect(run).toMatchObject({
      taskId: created.id,
      session: "setup:api",
      script: "pnpm install",
      cwd: created.members[0].path,
    });
    expect(Object.fromEntries(run.env)).toMatchObject({
      WTM_ROOT_PATH: "/repos/api",
      WTM_WORKTREE_PATH: created.members[0].path,
      WTM_ISSUE_ID: "WOR-80",
      CONDUCTOR_ROOT_PATH: "/repos/api",
    });
    expect(lifecycle.targets("prepareDetectedSetup")).toEqual([created.members[1].path]);
    expect(result.setup?.[0].steps).toEqual([
      { stage: "config", status: "completed" },
      { stage: "script", status: "completed" },
    ]);
    expect(getTaskSetup(created.id)?.repos[0].source).toBe("worktreemanager");
    expect(result.warnings).toEqual([]);
  });

  it("copies .worktreeinclude matches instead of the default env files", async () => {
    const { operations, lifecycle } = fixture();
    lifecycle.includes.set("/repos/api", ["config/master.key"]);
    await operations.createTask(input);
    expect(lifecycle.copiedConfigs.get(apiPath)).toContain("config/master.key");
    expect(lifecycle.copiedConfigs.get(apiPath)).not.toContain(".env");
    expect(lifecycle.copiedConfigs.get(webPath)).toContain(".env");
  });

  it.each(["worktreemanager", "conductor", "superset", "cursor"] as const)(
    "waits for approval of new and changed %s setup scripts",
    async (source) => {
      const { operations, lifecycle } = scripted(
        declared({ source, setup: "make setup", setupHash: "setup-hash" })
      );
      const result = await operations.createTask(input);
      const taskId = result.data.id;
      expect(lifecycle.scriptRuns).toEqual([]);
      expect(lifecycle.targets("runDetectedSetup")).toEqual([webPath]);
      expect(result.setup?.[0].steps).toContainEqual({ stage: "script", status: "waiting" });
      expect(result.warnings).toEqual([
        expect.objectContaining({ stage: "script", repoId: "api" }),
      ]);
      const repoSetup = getTaskSetup(taskId)?.repos[0];
      expect(repoSetup?.source).toBe(source);
      expect(waitingStep(taskId)).toMatchObject({ stage: "script", message: "make setup" });

      const retried = await operations.rerunRepoSetup(taskId, "api");
      expect(retried.data.steps).toEqual([{ stage: "script", status: "waiting" }]);
      expect(lifecycle.scriptRuns).toEqual([]);

      const approved = await operations.rerunRepoSetup(taskId, "api", "approve");
      expect(persist).toHaveBeenCalledWith([["scriptApprovals", { "/repos/api": ["setup-hash"] }]]);
      expect(approved.data.steps).toEqual([{ stage: "script", status: "completed" }]);
      expect(getTaskSetup(taskId)).toMatchObject({ active: false, warnings: [] });

      lifecycle.scripts.set(
        "/repos/api",
        declared({ source, setup: "make new-setup", setupHash: "changed-hash" })
      );
      const changed = await operations.rerunRepoSetup(taskId, "api");
      expect(changed.data.steps).toEqual([{ stage: "script", status: "waiting" }]);
      expect(lifecycle.scriptRuns.map((run) => run.script)).toEqual(["make setup"]);
    }
  );

  it("waits for confirmation before detected setup on checkouts not started from the default branch", async () => {
    const { operations, lifecycle } = fixture();
    lifecycle.detectedApprovalHash = "detected-hash";
    lifecycle.existingBranches.add(input.branchName);
    const result = await operations.createTask(input);
    expect(lifecycle.targets("prepareDetectedSetup")).toEqual([apiPath, webPath]);
    expect(lifecycle.targets("runDetectedSetup")).toEqual([]);
    expect(
      getTaskSetup(result.data.id)?.repos[0].steps.find((step) => step.stage === "detected")
    ).toMatchObject({ status: "waiting", message: "# Installing Node dependencies\ninstall node" });
    expect(result.setup?.map((repo) => repo.steps.at(-1))).toEqual([
      { stage: "detected", status: "waiting" },
      { stage: "detected", status: "waiting" },
    ]);
    expect(result.warnings.map((warning) => warning.stage)).toEqual(["detected", "detected"]);

    const retried = await operations.rerunRepoSetup(result.data.id, "api");
    expect(retried.data.steps).toEqual([{ stage: "detected", status: "waiting" }]);
    const confirmed = await operations.rerunRepoSetup(result.data.id, "api", "approve-detected");
    expect(lifecycle.targets("runDetectedSetup")).toEqual([apiPath]);
    expect(confirmed.data.steps.map((step) => step.stage)).toEqual(["doppler", "node", "python"]);
  });

  it("runs setup that would run nothing without review on any checkout", async () => {
    const { operations, lifecycle } = fixture();
    lifecycle.detectedApprovalHash = null;
    lifecycle.existingBranches.add(input.branchName);
    const result = await operations.createTask(input);
    expect(lifecycle.targets("runDetectedSetup")).toEqual([apiPath, webPath]);
    expect(result.warnings).toEqual([]);
  });

  it("keeps detected setup waiting when chosen instead of a script on another branch", async () => {
    vi.mocked(loadScriptApprovals).mockResolvedValue({ "/repos/api": ["detected-hash"] });
    const { operations, lifecycle } = scripted(
      declared({ setup: "make setup", setupHash: "setup-hash" })
    );
    lifecycle.detectedApprovalHash = "detected-hash";
    lifecycle.existingBranches.add(input.branchName);
    const result = await operations.createTask(input);
    const detected = await operations.rerunRepoSetup(result.data.id, "api", "detected");
    expect(detected.data.steps).toEqual([{ stage: "detected", status: "waiting" }]);
    expect(lifecycle.targets("runDetectedSetup")).toEqual([]);
  });

  it("approves only the content its waiting step showed", async () => {
    const { operations, lifecycle } = scripted(
      declared({ setup: "make setup", setupHash: "setup-hash" })
    );
    const result = await operations.createTask(input);
    lifecycle.scripts.set("/repos/api", declared({ setup: "make other", setupHash: "other-hash" }));
    const stale = await operations.rerunRepoSetup(result.data.id, "api", "approve");
    expect(stale.data.steps).toEqual([{ stage: "script", status: "waiting" }]);
    expect(waitingStep(result.data.id)).toMatchObject({ message: "make other" });
    expect(persist).not.toHaveBeenCalled();

    await operations.rerunRepoSetup(result.data.id, "api", "approve");
    expect(lifecycle.scriptRuns.map((run) => run.script)).toEqual(["make other"]);
  });

  it("rejects a second approval while the first one is starting", async () => {
    const { operations } = scripted(declared({ setup: "make setup", setupHash: "setup-hash" }));
    const result = await operations.createTask(input);
    const first = operations.rerunRepoSetup(result.data.id, "api", "approve");
    await expect(operations.rerunRepoSetup(result.data.id, "api", "approve")).rejects.toMatchObject(
      { code: "setup_active" }
    );
    await first;
  });

  it("waits for review of an approved setup script on a checkout not started from the default branch", async () => {
    vi.mocked(loadScriptApprovals).mockResolvedValue({ "/repos/api": ["setup-hash"] });
    const { operations, lifecycle } = scripted(
      declared({ setup: "make setup", setupHash: "setup-hash" })
    );
    lifecycle.existingBranches.add(input.branchName);
    const result = await operations.createTask(input);
    expect(lifecycle.scriptRuns).toEqual([]);
    expect(waitingStep(result.data.id)).toMatchObject({ stage: "script", message: "make setup" });

    const approved = await operations.rerunRepoSetup(result.data.id, "api", "approve");
    expect(approved.data.steps).toEqual([{ stage: "script", status: "completed" }]);
    expect(lifecycle.scriptRuns.map((run) => run.script)).toEqual(["make setup"]);
  });

  it("asks once per repository to approve the commands of detected setup", async () => {
    const { operations, lifecycle } = fixture();
    lifecycle.detectedApprovalHash = "detected-hash";
    const first = await operations.createTask(input);
    expect(lifecycle.targets("runDetectedSetup")).toEqual([]);
    expect(first.warnings.map((warning) => warning.stage)).toEqual(["detected", "detected"]);
    expect(
      getTaskSetup(first.data.id)?.repos[0].steps.find((step) => step.stage === "detected")
    ).toMatchObject({ status: "waiting", message: "# Installing Node dependencies\ninstall node" });

    const retried = await operations.rerunRepoSetup(first.data.id, "api");
    expect(retried.data.steps).toEqual([{ stage: "detected", status: "waiting" }]);
    const approved = await operations.rerunRepoSetup(first.data.id, "api", "approve-detected");
    expect(persist).toHaveBeenCalledWith([
      ["scriptApprovals", { "/repos/api": ["detected-hash"] }],
    ]);
    expect(approved.data.steps.map((step) => step.stage)).toEqual(["doppler", "node", "python"]);

    const second = await operations.createTask({ ...input, branchName: "pedro/wor-81" });
    expect(lifecycle.targets("runDetectedSetup")).toEqual([apiPath, "/wt/api/pedro/wor-81"]);
    expect(second.setup?.[1].steps.at(-1)).toEqual({ stage: "detected", status: "waiting" });
  });

  it("waits for confirmation before detected setup on a new branch from an explicit base", async () => {
    const { operations, lifecycle } = fixture();
    lifecycle.detectedApprovalHash = "detected-hash";
    vi.mocked(loadScriptApprovals).mockResolvedValue({ "/repos/web": ["detected-hash"] });
    const result = await operations.createTask({ ...input, baseRefs: { api: "origin/feature" } });
    expect(lifecycle.targets("runDetectedSetup")).toEqual([webPath]);
    expect(result.setup?.[0].steps.at(-1)).toEqual({ stage: "detected", status: "waiting" });
  });

  it("restores a waiting setup after a restart and runs it only once approved", async () => {
    const { operations, lifecycle } = scripted(
      declared({ setup: "make setup", setupHash: "setup-hash" })
    );
    const { data } = await operations.createTask(input);
    expect(data.setupWaiting).toEqual(["api"]);

    clearTaskSetup(data.id);
    await operations.restoreWaitingSetup(data.id);
    expect(lifecycle.scriptRuns).toEqual([]);
    expect(waitingStep(data.id)).toMatchObject({ stage: "script", message: "make setup" });
    expect(getTaskSetup(data.id)?.warnings.map((warning) => warning.message)).toEqual([
      "Review the setup script from .worktreemanager.toml before it runs.",
    ]);

    await operations.rerunRepoSetup(data.id, "api", "approve");
    expect(lifecycle.scriptRuns.map((run) => run.script)).toEqual(["make setup"]);
    expect(operations.task(data.id).setupWaiting).toBeUndefined();
  });

  it("never runs an approved script while restoring its waiting setup", async () => {
    vi.mocked(loadScriptApprovals).mockResolvedValue({ "/repos/api": ["setup-hash"] });
    const { operations, lifecycle } = scripted(
      declared({ setup: "make setup", setupHash: "setup-hash" }),
      [{ ...task, setupWaiting: ["api"] }]
    );
    clearTaskSetup(task.id);
    await operations.restoreWaitingSetup(task.id);
    expect(lifecycle.scriptRuns).toEqual([]);
    expect(operations.task(task.id).setupWaiting).toEqual(["api"]);
    clearTaskSetup(task.id);
  });

  it.each([
    {
      failure: "the repository config is invalid",
      fail: (lifecycle: MemoryWorktreeLifecycle) =>
        lifecycle.scripts.set("/repos/api", "Invalid config"),
    },
    {
      failure: "detection fails",
      fail: (lifecycle: MemoryWorktreeLifecycle) => lifecycle.fail("prepareDetectedSetup"),
    },
    {
      failure: "a required tool is missing",
      fail: (lifecycle: MemoryWorktreeLifecycle) => {
        const steps: DetectedStep[] = [
          { stage: "python", status: "error", message: "uv is not installed" },
        ];
        lifecycle.detectedSteps = () => steps;
        vi.spyOn(lifecycle, "prepareDetectedSetup").mockResolvedValue({
          worktreePath: task.members[0].path,
          steps,
          approvalHash: null,
        });
      },
    },
  ])("keeps a setup waiting when $failure while restoring it", async ({ fail }) => {
    onTestFinished(() => clearTaskSetup(task.id));
    const { operations, lifecycle } = fixture([{ ...task, setupWaiting: ["api"] }]);
    fail(lifecycle);
    await operations.restoreWaitingSetup(task.id);
    expect(getTaskSetup(task.id)?.repos[0].steps.at(-1)?.status).toBe("error");
    expect(operations.task(task.id).setupWaiting).toEqual(["api"]);
  });

  it("warns when the worktree of a waiting setup no longer exists", async () => {
    onTestFinished(() => clearTaskSetup(task.id));
    const { operations, lifecycle } = fixture([{ ...task, setupWaiting: ["api"] }]);
    vi.spyOn(lifecycle, "readScripts").mockResolvedValue({ ...noScripts, present: false });
    await expect(operations.restoreWaitingSetup(task.id)).rejects.toMatchObject({
      code: "not_found",
    });
    expect(getTaskSetup(task.id)?.warnings).toEqual([
      { stage: "setup", repoId: "api", message: "The worktree no longer exists." },
    ]);
  });

  it("keeps the steps of a dismissed setup when it is reviewed again", async () => {
    const { operations } = scripted(declared({ setup: "make setup", setupHash: "setup-hash" }));
    const { data } = await operations.createTask(input);
    dismissTaskSetup(data.id);
    const shown = getTaskSetup(data.id);
    await operations.restoreWaitingSetup(data.id);
    expect(getTaskSetup(data.id)).toBe(shown);
  });

  it("tracks each repository's waiting setup on its own", async () => {
    const { operations, lifecycle } = fixture();
    lifecycle.detectedApprovalHash = "detected-hash";
    const { data } = await operations.createTask(input);
    expect(data.setupWaiting).toEqual(expect.arrayContaining(["api", "web"]));
    await operations.rerunRepoSetup(data.id, "api", "approve-detected");
    expect(operations.task(data.id).setupWaiting).toEqual(["web"]);
  });

  it("creates the task with a warning when its waiting setup cannot be saved", async () => {
    const { operations, save } = scripted(
      declared({ setup: "make setup", setupHash: "setup-hash" })
    );
    save.mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error("disk full"));
    const result = await operations.createTask(input);
    expect(result.warnings).toContainEqual({
      stage: "setup",
      repoId: "api",
      message: "Could not save whether this setup waits for review.",
    });
    expect(waitingStep(result.data.id)).toMatchObject({ stage: "script" });
  });

  it("prefers the app override over repository setup", async () => {
    const { operations, lifecycle } = scripted(
      declared({ setup: "make setup", setupHash: "setup-hash" })
    );
    await operations.updateWorkspace("w1", {
      repos: workspace.repos.map((repo) =>
        repo.id === "api" ? { ...repo, scripts: { setup: "make local-setup" } } : repo
      ),
    });
    const result = await operations.createTask(input);
    expect(lifecycle.scriptRuns.map((run) => run.script)).toEqual(["make local-setup"]);
    expect(getTaskSetup(result.data.id)?.repos[0].source).toBe("local");
    expect(result.warnings).toEqual([]);
  });

  it("can fall back to detected setup instead of a repository script", async () => {
    const { operations, lifecycle } = scripted(
      declared({ setup: "make setup", setupHash: "setup-hash" })
    );
    const created = (await operations.createTask(input)).data;
    const rerun = await operations.rerunRepoSetup(created.id, "api", "detected");
    expect(lifecycle.scriptRuns).toEqual([]);
    expect(rerun.data.steps.map((step) => step.stage)).toEqual(["doppler", "node", "python"]);
  });

  it("trusts app overrides and reports failing or stopped scripts as warnings", async () => {
    const { operations, lifecycle } = fixture();
    await operations.updateWorkspace("w1", {
      repos: workspace.repos.map((repo) =>
        repo.id === "web" ? { ...repo, scripts: { setup: "exit 3" } } : repo
      ),
    });
    lifecycle.exitCode = () => 3;
    const result = await operations.createTask(input);
    expect(lifecycle.scriptRuns).toHaveLength(1);
    expect(result.setup?.[1].steps).toContainEqual({ stage: "script", status: "error" });
    expect(getTaskSetup(result.data.id)?.repos[1]).toMatchObject({
      source: "local",
    });
    expect(getTaskSetup(result.data.id)?.repos[1].steps).toContainEqual({
      stage: "script",
      status: "error",
      message: "Setup script exited with code 3.",
      run: 1,
    });
    expect(result.warnings).toEqual([expect.objectContaining({ stage: "script", repoId: "web" })]);

    lifecycle.exitCode = () => null;
    const stopped = await operations.rerunRepoSetup(result.data.id, "web");
    expect(stopped.data.steps).toEqual([{ stage: "script", status: "cancelled" }]);
  });

  it("reports an invalid repository config without running detected setup", async () => {
    const { operations, lifecycle } = fixture();
    lifecycle.scripts.set("/repos/api", "Invalid .worktreemanager.toml: expected a table");
    const result = await operations.createTask(input);
    expect(result.setup?.[0].steps).toContainEqual({ stage: "script", status: "error" });
    expect(lifecycle.targets("runDetectedSetup")).toEqual([webPath]);
    expect(result.warnings).toContainEqual({
      stage: "script",
      repoId: "api",
      message: "Invalid .worktreemanager.toml: expected a table",
    });
  });

  it("requires approval for repository teardown and retains the task until it is given", async () => {
    const { operations, lifecycle } = scripted(
      declared({ teardown: "make stop", teardownHash: "teardown-hash" }),
      [task]
    );
    await expect(operations.deleteTask("t1", { deleteWorktrees: true })).rejects.toMatchObject({
      code: "teardown_needs_approval",
      details: { scripts: [{ repoName: "api", source: "worktreemanager", script: "make stop" }] },
    });
    expect(lifecycle.worktrees.size).toBe(2);
    expect(operations.task("t1")).toBe(task);
    expect(closeTaskSessions).not.toHaveBeenCalled();

    await operations.deleteTask("t1", { deleteWorktrees: true, approveTeardown: true });
    expect(persist).toHaveBeenCalledWith([
      ["scriptApprovals", { "/repos/api": ["teardown-hash"] }],
    ]);
    const steps = lifecycle.calls.map((call) => call.step);
    expect(steps.indexOf("runScript")).toBeLessThan(steps.indexOf("removeWorktree"));
    expect(lifecycle.scriptRuns[0]).toMatchObject({
      session: "teardown:api",
      script: "make stop",
      cwd: "/wt/api/feature",
      timeoutSecs: 300,
    });
    expect(lifecycle.worktrees.size).toBe(0);
    expect(operations.getState().tasks).toEqual([]);
  });

  it("retains the task when teardown fails and can delete without it", async () => {
    vi.mocked(loadScriptApprovals).mockResolvedValue({ "/repos/api": ["teardown-hash"] });
    const { operations, lifecycle } = scripted(
      declared({ teardown: "make stop", teardownHash: "teardown-hash" }),
      [task],
      2
    );
    await expect(operations.deleteTask("t1", { deleteWorktrees: true })).rejects.toMatchObject({
      code: "teardown_failed",
      details: { repoNames: ["api"] },
    });
    expect(lifecycle.worktrees.size).toBe(2);
    expect(operations.task("t1")).toBe(task);
    expect(getTaskSetup("t1")?.active).toBe(false);

    await operations.deleteTask("t1", { deleteWorktrees: true, skipTeardown: true });
    expect(lifecycle.scriptRuns).toHaveLength(1);
    expect(lifecycle.worktrees.size).toBe(0);
    expect(operations.getState().tasks).toEqual([]);
  });

  it("skips teardown for worktrees that no longer exist", async () => {
    const { operations, lifecycle } = scripted(
      declared({ teardown: "make stop", teardownHash: "h" }),
      [task]
    );
    lifecycle.worktrees.clear();
    await operations.deleteTask("t1", { deleteWorktrees: true });
    expect(lifecycle.scriptRuns).toEqual([]);
    expect(operations.getState().tasks).toEqual([]);
  });
});

describe("start scripts", () => {
  const startable: ResolvedScripts = {
    ...noScripts,
    starts: [{ name: null, script: "pnpm dev", hash: "start-hash" }],
  };
  const approved = { "/repos/api": ["start-hash"] };

  function startFixture(scripts: ResolvedScripts | string = startable) {
    const result = fixture([task]);
    result.lifecycle.scripts.set("/repos/api", scripts);
    return result;
  }
  const settled = (status: string) =>
    vi.waitFor(() => expect(getRepoStart("t1", "api")?.status).toBe(status));

  beforeEach(() => {
    clearRepoStarts("t1");
    clearTaskSetup("t1");
    initializeTaskSetup(task, [], new Set(["api"]));
    endSetupRun(task.id);
  });

  it("defaults to the first variant and approves only the selected script", async () => {
    const { operations, lifecycle } = startFixture({
      ...noScripts,
      starts: [
        { name: "Local", script: "make local", hash: "local" },
        { name: "Snapshot", script: "make snapshot", hash: "snapshot" },
      ],
    });
    expect(await operations.listRepoStarts("t1")).toMatchObject([
      { variants: ["Local", "Snapshot"] },
    ]);
    expect(await operations.startRepo("t1", "api")).toMatchObject({
      variant: "Local",
      status: "waiting",
    });
    await expect(operations.startRepo("t1", "api", { variant: "missing" })).rejects.toMatchObject({
      code: "not_found",
    });
    expect(
      await operations.startRepo("t1", "api", { variant: "Snapshot", reviewed: "local" })
    ).toMatchObject({ script: "make snapshot", status: "waiting" });
    await operations.startRepo("t1", "api", { variant: "Snapshot", reviewed: "snapshot" });
    await settled("finished");
    expect(lifecycle.scriptRuns).toMatchObject([{ script: "make snapshot" }]);
  });

  it("runs only the script the user reviewed, asking again when it changes", async () => {
    const { operations, lifecycle } = startFixture();
    expect(await operations.startRepo("t1", "api")).toMatchObject({
      status: "waiting",
      script: "pnpm dev",
      reviewed: "start-hash",
    });
    lifecycle.scripts.set("/repos/api", {
      ...startable,
      starts: [{ name: null, script: "other", hash: "other-hash" }],
    });
    expect(await operations.startRepo("t1", "api", { reviewed: "start-hash" })).toMatchObject({
      status: "waiting",
      script: "other",
    });
    expect(lifecycle.scriptRuns).toEqual([]);

    const release = lifecycle.hold("runScript");
    expect(await operations.startRepo("t1", "api", { reviewed: "other-hash" })).toMatchObject({
      status: "running",
      run: 1,
    });
    release();
    await settled("finished");
    expect(lifecycle.scriptRuns).toMatchObject([
      { session: "start:api", script: "other", cwd: "/wt/api/feature" },
    ]);
  });

  it("reports an invalid variant only for start", async () => {
    const { operations } = startFixture({ ...noScripts, startError: "Missing default" });
    expect(await operations.listRepoStarts("t1")).toMatchObject([
      { status: "error", message: "Missing default" },
    ]);
    await expect(operations.startRepo("t1", "api")).rejects.toThrow("Missing default");
  });

  it.each(["foreign", "unknown"])("requires checkout approval for %s origins", async (origin) => {
    vi.mocked(loadScriptApprovals).mockResolvedValue(approved);
    const { operations, lifecycle } = startFixture();
    clearTaskSetup(task.id);
    if (origin === "foreign") {
      initializeTaskSetup(task, []);
      endSetupRun(task.id);
    }
    expect(await operations.startRepo("t1", "api")).toMatchObject({ status: "waiting" });
    expect(lifecycle.scriptRuns).toEqual([]);
    await operations.startRepo("t1", "api", { reviewed: "start-hash" });
    await settled("finished");
    expect(await operations.startRepo("t1", "api")).toMatchObject({ status: "running" });
    await settled("finished");
  });

  it("cancels a pending start when the editor closes", async () => {
    vi.mocked(loadScriptApprovals).mockResolvedValue(approved);
    const { operations, lifecycle } = startFixture();
    const release = lifecycle.hold("readScripts");
    const starting = operations.startRepo("t1", "api");
    await operations.stopTaskStarts("t1");
    release();
    await expect(starting).rejects.toMatchObject({ code: "start_cancelled" });
    expect(lifecycle.scriptRuns).toEqual([]);
  });

  it("waits for native registration before sending Stop", async () => {
    vi.mocked(loadScriptApprovals).mockResolvedValue(approved);
    const { operations, lifecycle } = startFixture();
    let registered: (() => void) | undefined;
    let exit!: () => void;
    vi.spyOn(lifecycle, "runScript").mockImplementation((_run, onStarted) => {
      registered = onStarted;
      return new Promise((resolve) => {
        exit = () => resolve(null);
      });
    });
    const starting = operations.startRepo("t1", "api");
    await vi.waitFor(() => expect(lifecycle.runScript).toHaveBeenCalled());
    const closing = operations.stopTaskStarts("t1");
    expect(invoke).not.toHaveBeenCalledWith("script_cancel", expect.anything());
    registered?.();
    await Promise.all([starting, closing]);
    expect(invoke).toHaveBeenCalledWith("script_cancel", { taskId: "t1", session: "start:api" });
    exit();
    await settled("stopped");
  });

  it("stops a running script and keeps a second start from replacing it", async () => {
    vi.mocked(loadScriptApprovals).mockResolvedValue(approved);
    const { operations, lifecycle } = startFixture();
    lifecycle.exitCode = () => 143;
    const release = lifecycle.hold("runScript");
    await operations.startRepo("t1", "api");
    await expect(operations.startRepo("t1", "api")).rejects.toMatchObject({ code: "start_active" });
    await operations.stopTaskStarts("t1");
    expect(invoke).toHaveBeenCalledWith("script_cancel", { taskId: "t1", session: "start:api" });
    expect(getRepoStart("t1", "api")?.status).toBe("stopping");
    release();
    await settled("stopped");
    await expect(operations.stopRepoStart("t1", "api")).rejects.toMatchObject({
      code: "start_inactive",
    });
  });

  it("reports a script that fails and one that cannot start", async () => {
    vi.mocked(loadScriptApprovals).mockResolvedValue(approved);
    const { operations, lifecycle } = startFixture();
    lifecycle.exitCode = () => 3;
    await operations.startRepo("t1", "api");
    await settled("error");
    expect(await operations.listRepoStarts("t1")).toEqual([
      {
        repoId: "api",
        repoName: "api",
        status: "error",
        message: "Start script exited with code 3.",
      },
    ]);
    lifecycle.fail("runScript");
    await operations.startRepo("t1", "api");
    await vi.waitFor(() =>
      expect(getRepoStart("t1", "api")).toMatchObject({
        run: 2,
        message: "Start script could not start.",
      })
    );
  });

  it("lists only the repositories that declare a start script or have an invalid config", async () => {
    const { operations, lifecycle } = startFixture();
    expect(await operations.listRepoStarts("t1")).toEqual([
      { repoId: "api", repoName: "api", status: null },
    ]);
    lifecycle.scripts.set("/repos/api", "Invalid .worktreemanager.toml");
    expect(await operations.listRepoStarts("t1")).toEqual([
      {
        repoId: "api",
        repoName: "api",
        status: "error",
        message: "Invalid .worktreemanager.toml",
      },
    ]);
    await expect(operations.startRepo("t1", "api")).rejects.toMatchObject({ code: "start_failed" });
  });

  it("rejects repositories without a start script, unknown ones and an active setup", async () => {
    vi.mocked(loadScriptApprovals).mockResolvedValue(approved);
    const { operations, lifecycle } = startFixture();
    await expect(operations.startRepo("t1", "web")).rejects.toMatchObject({ code: "not_found" });
    await expect(operations.startRepo("t1", "gone")).rejects.toMatchObject({ code: "not_found" });
    beginSetupRun(task);
    await expect(operations.startRepo("t1", "api")).rejects.toMatchObject({ code: "setup_active" });
    expect(lifecycle.scriptRuns).toEqual([]);
  });

  it("forgets a deleted task's running script", async () => {
    vi.mocked(loadScriptApprovals).mockResolvedValue(approved);
    const { operations, lifecycle } = startFixture();
    const release = lifecycle.hold("runScript");
    await operations.startRepo("t1", "api");
    await operations.deleteTask("t1", { deleteWorktrees: true });
    expect(closeTaskSessions).toHaveBeenCalledWith("t1");
    release();
    await vi.waitFor(() => expect(lifecycle.scriptRuns).toHaveLength(1));
    expect(getRepoStarts("t1")).toEqual([]);
  });
});

async function configured(tasks = [task]) {
  const result = fixture(tasks);
  await result.operations.change((state) => ({
    workspaces: state.workspaces.map((workspace) => ({
      ...workspace,
      linearApiKey: "workspace-key",
    })),
  }));
  result.save.mockClear();
  result.publish.mockClear();
  return result;
}

describe("openTaskChat", () => {
  const started = { sessionId: "s1", conversationId: "c1", tab: "a1", continued: false };

  it("opens a new tab for the conversation and records the task's chat agent", async () => {
    const { operations, save } = fixture([task]);
    vi.mocked(invoke).mockResolvedValueOnce(started);
    const chat = await operations.openTaskChat("t1", {
      agent: "claude",
      message: "Review the PR",
      name: "Review #12",
    });
    expect(chat).toEqual({ taskId: "t1", agent: "claude", ...started });
    expect(invoke).toHaveBeenCalledExactlyOnceWith("chat_hand_over", {
      request: {
        taskId: "t1",
        agent: "claude",
        folders: ["/wt/api/feature", "/wt/web/feature"],
        model: null,
        effort: null,
        name: "Review #12",
        message: "Review the PR",
        schema: null,
        tab: null,
        mainAgent: "claude",
        parent: null,
      },
    });
    expect(operations.task("t1").agent).toBe("claude");
    expect(save).toHaveBeenCalledOnce();
  });

  it("launches a subagent linked back to the parent chat tab, and says so", async () => {
    const { operations } = fixture([task]);
    vi.mocked(invoke).mockResolvedValue(started);
    const parent = { taskId: "t0", agent: "claude" as const, tab: "main" };
    const chat = await operations.openTaskChat("t1", {
      agent: "codex",
      message: "Implement",
      name: "WOR-1",
      subagent: true,
      parent,
    });
    expect(chat).toEqual({
      taskId: "t1",
      agent: "codex",
      ...started,
      subagent: true,
      name: "WOR-1",
    });
    expect(vi.mocked(invoke).mock.calls[0][1]).toMatchObject({
      request: { agent: "codex", parent },
    });
    await operations.openTaskChat("t1", { agent: "codex", message: "Implement", parent });
    expect(vi.mocked(invoke).mock.calls[1][1]).toMatchObject({ request: { parent: null } });
  });

  it("continues a named tab, its main tab running the task's chat agent", async () => {
    const { operations } = fixture([{ ...task, agent: "codex" }]);
    vi.mocked(invoke).mockResolvedValueOnce({ ...started, continued: true });
    await operations.openTaskChat("t1", { agent: "claude", message: "Go on", tab: "a1" });
    expect(vi.mocked(invoke).mock.calls[0][1]).toMatchObject({
      request: { agent: "claude", tab: "a1", mainAgent: "codex" },
    });
  });

  it("waits for the reply, structured when held to a schema", async () => {
    const { operations } = fixture([task]);
    vi.mocked(invoke).mockResolvedValueOnce(started).mockResolvedValueOnce({ approved: true });
    const schema = { type: "object" };
    const chat = await operations.openTaskChat("t1", {
      agent: "codex",
      message: "Review",
      model: "gpt-5",
      effort: "high",
      schema,
      wait: true,
    });
    expect(chat.reply).toEqual({ approved: true });
    expect(invoke).toHaveBeenLastCalledWith("chat_await_reply", {
      sessionId: "s1",
      structured: true,
    });
    expect(vi.mocked(invoke).mock.calls[0][1]).toMatchObject({
      request: { model: "gpt-5", effort: "high", schema },
    });
    expect(operations.task("t1").agent).toBe("codex");
  });

  it("keeps the task's agent when the chat cannot start and reports a failed wait", async () => {
    const { operations } = fixture([task]);
    vi.mocked(invoke).mockRejectedValueOnce("Claude Code lacks the effort capability");
    await expect(
      operations.openTaskChat("t1", { agent: "claude", message: "Hi", effort: "max" })
    ).rejects.toMatchObject({
      code: "chat_failed",
      message: "Claude Code lacks the effort capability",
    });
    expect(operations.task("t1").agent).toBeUndefined();
    vi.mocked(invoke)
      .mockResolvedValueOnce(started)
      .mockRejectedValueOnce("The agent exited before replying");
    await expect(
      operations.openTaskChat("t1", { agent: "claude", message: "Hi", wait: true })
    ).rejects.toMatchObject({ code: "chat_failed" });
    expect(operations.task("t1").agent).toBe("claude");
    await expect(
      operations.openTaskChat("missing", { agent: "claude", message: "Hi" })
    ).rejects.toMatchObject({ code: "not_found" });
  });
});

describe("first prompt", () => {
  const started = { sessionId: "s1", conversationId: "c1", tab: "a1", continued: false };
  const linked: Task = {
    ...task,
    linearIssueId: "issue-id",
    linearIssueIdentifier: "ENG-7",
    linearIssueTitle: "Fix login",
    linearProjectName: "Auth",
  };
  const sentMessage = () =>
    (vi.mocked(invoke).mock.calls[0][1] as { request: { message: string } }).request.message;

  it("is null until a template is set", async () => {
    const { operations } = fixture([linked]);
    expect(await operations.firstPrompt("t1")).toBeNull();
  });

  it("fills the task, its issue and its repositories into the global template", async () => {
    const { operations } = fixture([linked]);
    await operations.updateFirstPromptTemplate(
      "{issue.identifier} {issue.title} ({issue.project})\n{issue.url}\n{task.branch} in {workspace.name}\n{repos}\nLog: {note.path}"
    );
    expect(await operations.firstPrompt("t1")).toBe(
      [
        "ENG-7 Fix login (Auth)",
        "https://linear.app/issue/ENG-7",
        "feature in Payments",
        "- api: /wt/api/feature\n- web: /wt/web/feature",
      ].join("\n")
    );
  });

  it("prefers the workspace template and fetches the description only when it is used", async () => {
    const { operations } = fixture([linked]);
    const getIssue = vi.spyOn(LinearService.prototype, "getIssue").mockResolvedValue({
      id: "issue-id",
      identifier: "ENG-7",
      title: "Fix login",
      branchName: "eng-7",
      description: "Users cannot sign in.",
    });
    await operations.updateFirstPromptTemplate("Global {task.branch}");
    expect(await operations.firstPrompt("t1")).toBe("Global feature");
    expect(getIssue).not.toHaveBeenCalled();
    await operations.updateWorkspace("w1", {
      linearApiKey: "key",
      firstPromptTemplate: "{issue.identifier}\n{issue.description}",
    });
    expect(await operations.firstPrompt("t1")).toBe("ENG-7\nUsers cannot sign in.");
    expect(getIssue).toHaveBeenCalledWith("issue-id");
  });

  it("starts without the description when Linear cannot provide it", async () => {
    const { operations } = fixture([linked]);
    vi.spyOn(LinearService.prototype, "getIssue").mockRejectedValue(new Error("offline"));
    await operations.updateWorkspace("w1", {
      linearApiKey: "key",
      firstPromptTemplate: "{issue.identifier}\n{issue.description}",
    });
    expect(await operations.firstPrompt("t1")).toBe("ENG-7");
  });

  it("fills what the caller adds, such as an automation's variables", async () => {
    const { operations } = fixture([task]);
    await operations.updateFirstPromptTemplate("Run {run.id}\nIssue {issue.identifier}");
    expect(await operations.firstPrompt("t1", { "run.id": "r-1" })).toBe("Run r-1");
  });

  it("rejects a template with an unknown variable", async () => {
    const { operations, save } = fixture([task]);
    await expect(operations.updateFirstPromptTemplate("{nope}")).rejects.toMatchObject({
      code: "invalid_params",
    });
    await expect(
      operations.updateWorkspace("w1", { firstPromptTemplate: "{task.branch" })
    ).rejects.toMatchObject({ code: "invalid_params" });
    expect(save).not.toHaveBeenCalled();
  });

  it.each([undefined, false])(
    "sends only the message with withTemplate=%s",
    async (withTemplate) => {
      const { operations } = fixture([linked]);
      await operations.updateFirstPromptTemplate("Global {task.branch}");
      await operations.updateWorkspace("w1", {
        firstPromptTemplate: "Implement {issue.description}",
      });
      const firstPrompt = vi.spyOn(operations, "firstPrompt");
      vi.mocked(invoke).mockClear().mockResolvedValueOnce(started);
      const message = "/review-pr https://github.com/acme/api/pull/12\n";
      await operations.openTaskChat("t1", { agent: "claude", message, withTemplate });
      expect(sentMessage()).toBe(message);
      expect(firstPrompt).not.toHaveBeenCalled();
    }
  );

  it("opts into the global template and its variables for a new conversation", async () => {
    const { operations } = fixture([task]);
    await operations.updateFirstPromptTemplate("Branch {task.branch}\nItem {item.id}");
    vi.mocked(invoke).mockClear().mockResolvedValueOnce(started);
    await operations.openTaskChat("t1", {
      agent: "claude",
      message: "Review",
      variables: { "item.id": "ENG-9" },
      withTemplate: true,
    });
    expect(sentMessage()).toBe("Branch feature\nItem ENG-9\n\nReview");
  });

  it("opts into the workspace template before the global one", async () => {
    const { operations } = fixture([task]);
    await operations.updateFirstPromptTemplate("Global {task.branch}");
    await operations.updateWorkspace("w1", { firstPromptTemplate: "Workspace {task.branch}" });
    vi.mocked(invoke).mockClear().mockResolvedValueOnce(started);
    await operations.openTaskChat("t1", { agent: "claude", message: "Review", withTemplate: true });
    expect(sentMessage()).toBe("Workspace feature\n\nReview");
  });

  it("sends only the message when opting in without a configured template", async () => {
    const { operations } = fixture([task]);
    vi.mocked(invoke).mockClear().mockResolvedValueOnce(started);
    await operations.openTaskChat("t1", { agent: "claude", message: "Review", withTemplate: true });
    expect(sentMessage()).toBe("Review");
  });

  it("leaves a message to an existing tab as written", async () => {
    const { operations } = fixture([task]);
    await operations.updateFirstPromptTemplate("Branch {task.branch}");
    vi.mocked(invoke).mockClear().mockResolvedValueOnce(started);
    await operations.openTaskChat("t1", {
      agent: "claude",
      message: "Go on",
      tab: "a1",
      withTemplate: true,
    });
    expect(sentMessage()).toBe("Go on");
  });
});

describe("chat tabs", () => {
  const tabs = [
    { id: "main", agent: "claude", conversationId: "c1" },
    { id: "a1", agent: "codex", conversationId: null },
  ];

  it("lists a task's tabs, with its chat agent when it chose one", async () => {
    const { operations } = fixture([task, { ...task, id: "t2", agent: "claude" }]);
    vi.mocked(invoke).mockResolvedValueOnce([]);
    expect(await operations.listTaskChatTabs("t1")).toEqual([]);
    expect(invoke).toHaveBeenCalledWith("chat_tabs", expect.objectContaining({ mainAgent: null }));
    vi.mocked(invoke).mockResolvedValueOnce(tabs);
    expect(await operations.listTaskChatTabs("t2")).toEqual(tabs);
    expect(invoke).toHaveBeenCalledWith("chat_tabs", {
      taskId: "t2",
      mainAgent: "claude",
      folders: ["/wt/api/feature", "/wt/web/feature"],
    });
  });

  it("reads a conversation with the agent of its tab, else the task's, else asks for one", async () => {
    const { operations } = fixture([task, { ...task, id: "t2", agent: "claude" }]);
    vi.mocked(invoke).mockResolvedValueOnce(tabs).mockResolvedValueOnce("digest");
    expect(await operations.readTaskConversation("t2", "c1")).toMatchObject({ agent: "claude" });
    vi.mocked(invoke).mockResolvedValueOnce([]).mockResolvedValueOnce("digest");
    expect(await operations.readTaskConversation("t2", "gone")).toMatchObject({ agent: "claude" });
    vi.mocked(invoke).mockResolvedValueOnce([]);
    await expect(operations.readTaskConversation("t1", "gone")).rejects.toMatchObject({
      code: "invalid_params",
    });
  });

  it("closes an open tab and refuses one that is not open", async () => {
    const { operations } = fixture([task, { ...task, id: "t2", agent: "claude" }]);
    vi.mocked(invoke).mockResolvedValueOnce(tabs).mockResolvedValueOnce(undefined);
    expect(await operations.closeTaskChatTab("t2", "a1")).toEqual({
      taskId: "t2",
      tab: "a1",
      closed: true,
    });
    expect(invoke).toHaveBeenLastCalledWith("chat_tab_close", {
      taskId: "t2",
      mainAgent: "codex",
      tab: "a1",
    });
    vi.mocked(invoke).mockResolvedValueOnce(tabs);
    await expect(operations.closeTaskChatTab("t2", "b2")).rejects.toMatchObject({
      code: "not_found",
    });
    vi.mocked(invoke).mockResolvedValueOnce([]);
    await expect(operations.closeTaskChatTab("t1", "main")).rejects.toMatchObject({
      code: "not_found",
    });
  });
});

describe("runTaskChatShell", () => {
  const tabs = [
    { id: "main", agent: "claude", conversationId: "c1" },
    { id: "a1", agent: "codex", conversationId: null },
  ];

  it("runs the command in an open tab's chat and answers once it ends", async () => {
    const { operations } = fixture([task]);
    const run = { id: "s1", command: "ls", status: "completed", exitCode: 0, output: "a" };
    vi.mocked(invoke).mockResolvedValueOnce(tabs).mockResolvedValueOnce(run);
    expect(await operations.runTaskChatShell("t1", "ls", "a1")).toEqual({
      taskId: "t1",
      tab: "a1",
      ...run,
    });
    expect(invoke).toHaveBeenLastCalledWith("chat_shell", {
      taskId: "t1",
      agent: "codex",
      command: "ls",
      tab: "a1",
      wait: true,
    });
    vi.mocked(invoke).mockResolvedValueOnce(tabs).mockResolvedValueOnce(run);
    await operations.runTaskChatShell("t1", "ls");
    expect(invoke).toHaveBeenLastCalledWith("chat_shell", expect.objectContaining({ tab: "main" }));
  });

  it("refuses a tab that is not open and reports a chat that cannot run it", async () => {
    const { operations } = fixture([task]);
    vi.mocked(invoke).mockResolvedValueOnce(tabs);
    await expect(operations.runTaskChatShell("t1", "ls", "b2")).rejects.toMatchObject({
      code: "not_found",
    });
    vi.mocked(invoke).mockResolvedValueOnce(tabs).mockRejectedValueOnce("No chat session");
    await expect(operations.runTaskChatShell("t1", "ls")).rejects.toMatchObject({
      code: "chat_failed",
      message: "No chat session",
    });
  });
});

describe("linkTaskIssue", () => {
  beforeEach(() => {
    vi.spyOn(LinearService.prototype, "getIssue").mockResolvedValue({
      ...input.linearIssue!,
      branchName: "me/wor-80-local-cli",
    });
  });

  it("persists the association and preserves all repositories and the note filename after reload", async () => {
    const { operations, save } = await configured();
    const updated = await operations.linkTaskIssue("t1", " WOR-80 ");
    expect(LinearService.prototype.getIssue).toHaveBeenCalledWith("WOR-80");
    expect(updated).toEqual({
      ...task,
      noteFileName: "feature.md",
      linearIssueId: "issue-id",
      linearIssueIdentifier: "WOR-80",
      linearIssueTitle: "Local CLI",
    });
    expect(save).toHaveBeenCalledOnce();
    expect(taskNoteFileName(normalizeTasks([updated])[0])).toBe("feature.md");
    expect(invoke).not.toHaveBeenCalled();
  });

  it("retries the same link without writing and rejects a different issue", async () => {
    const { operations, save } = await configured();
    await operations.linkTaskIssue("t1", "WOR-80");
    await operations.linkTaskIssue("t1", "wor-80");
    await operations.linkTaskIssue("t1", "issue-id");
    await expect(operations.linkTaskIssue("t1", "WOR-99")).rejects.toMatchObject({
      code: "conflict",
    });
    expect(save).toHaveBeenCalledOnce();
  });

  it("rejects missing tasks, empty identifiers, and missing credentials", async () => {
    const { operations } = fixture([task]);
    await expect(operations.linkTaskIssue("missing", "WOR-80")).rejects.toMatchObject({
      code: "not_found",
    });
    await expect(operations.linkTaskIssue("t1", " ")).rejects.toMatchObject({
      code: "invalid_params",
    });
    await expect(operations.linkTaskIssue("t1", "WOR-80")).rejects.toMatchObject({
      code: "linear_not_configured",
    });
    expect(LinearService.prototype.getIssue).not.toHaveBeenCalled();
  });

  it("retains the original task on lookup or persistence failure without exposing credentials", async () => {
    const { operations, save, publish } = await configured();
    vi.mocked(LinearService.prototype.getIssue).mockRejectedValueOnce(new Error("workspace-key"));
    await expect(operations.linkTaskIssue("t1", "WOR-80")).rejects.toMatchObject({
      code: "linear_issue_unavailable",
      message: expect.not.stringContaining("workspace-key") as unknown,
    });
    expect(save).not.toHaveBeenCalled();
    save.mockRejectedValueOnce(new Error("disk full"));
    await expect(operations.linkTaskIssue("t1", "WOR-80")).rejects.toMatchObject({
      code: "persist_failed",
    });
    expect(operations.task("t1")).toBe(task);
    expect(publish).not.toHaveBeenCalled();
  });

  it("keeps why Linear failed for the automations", async () => {
    const { operations } = await configured();
    vi.mocked(LinearService.prototype.getIssue).mockRejectedValueOnce(new UnreachableError("down"));
    await expect(operations.linkTaskIssue("t1", "WOR-80")).rejects.toMatchObject({
      code: "linear_issue_unavailable",
      details: { service: "linear", failure: "transient" },
    });
  });

  it("serializes competing links so only the first succeeds", async () => {
    const { operations } = await configured();
    const results = await Promise.allSettled([
      operations.linkTaskIssue("t1", "WOR-80"),
      operations.linkTaskIssue("t1", "WOR-99"),
    ]);
    expect(results.map((result) => result.status)).toEqual(["fulfilled", "rejected"]);
    expect(LinearService.prototype.getIssue).toHaveBeenCalledOnce();
  });
});

describe("createIssue", () => {
  const issue = { team: "WOR", title: "Local CLI" };

  it("creates it with the workspace credential and reports why Linear failed", async () => {
    const create = vi.spyOn(LinearService.prototype, "createIssue").mockResolvedValue({} as never);
    const { operations } = await configured();
    const attempt = { ...issue, id: "3f0c5b0e-6f0e-4a53-9d8b-2f7a4c1e9b10" };
    await operations.createIssue("w1", attempt);
    expect(create).toHaveBeenLastCalledWith(attempt);
    create.mockRejectedValueOnce(new Error("Linear did not answer within 60s"));
    await expect(operations.createIssue("w1", attempt)).rejects.toMatchObject({
      code: "linear_failed",
      message: "Linear did not answer within 60s",
      details: undefined,
    });
    create.mockRejectedValueOnce(new UnreachableError("Linear could not be reached: offline"));
    await expect(operations.createIssue("w1", attempt)).rejects.toMatchObject({
      code: "linear_failed",
      details: { service: "linear", failure: "transient" },
    });
  });

  it("rejects an identifier as id, which would return an unrelated issue", async () => {
    const create = vi.spyOn(LinearService.prototype, "createIssue").mockResolvedValue({} as never);
    create.mockClear();
    const { operations } = await configured();
    await expect(operations.createIssue("w1", { ...issue, id: "WOR-80" })).rejects.toMatchObject({
      code: "invalid_params",
    });
    expect(create).not.toHaveBeenCalled();
  });
});

describe("starting the issue of a new task", () => {
  it("moves the linked issue unless told not to", async () => {
    const start = vi.spyOn(LinearService.prototype, "startIssue").mockResolvedValue(true);
    start.mockClear();
    const { operations } = await configured([]);
    await operations.createTask({ ...input, startIssue: false });
    await operations.createTask({ ...input, branchName: "unlinked", linearIssue: undefined });
    expect(start).not.toHaveBeenCalled();
    await operations.createTask({ ...input, branchName: "other" });
    expect(start).toHaveBeenCalledExactlyOnceWith("issue-id");
  });

  it("creates the task without warnings when the workspace has no Linear", async () => {
    const { operations } = fixture([]);
    expect((await operations.createTask(input)).warnings).toEqual([]);
  });

  it("keeps the task and warns when Linear fails", async () => {
    vi.spyOn(LinearService.prototype, "startIssue").mockRejectedValue(new Error("offline"));
    const { operations } = await configured([]);
    const { data, warnings } = await operations.createTask(input);
    expect(operations.task(data.id)).toMatchObject({ linearIssueIdentifier: "WOR-80" });
    expect(warnings).toContainEqual({
      stage: "linear",
      message: "Could not move WOR-80 to In Progress: offline",
    });
  });

  it("needs a linked issue", async () => {
    const { operations } = await configured([]);
    await expect(
      operations.createTask({ ...input, linearIssue: undefined, startIssue: true })
    ).rejects.toMatchObject({ code: "invalid_params" });
    expect(operations.getState().tasks).toEqual([]);
  });
});

describe("Linear requests of a task", () => {
  function heldRequest() {
    let release!: () => void;
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    return { held, release };
  }

  it("keep the queue free and keep what changed while linking an issue", async () => {
    const { held, release } = heldRequest();
    const getIssue = vi.spyOn(LinearService.prototype, "getIssue").mockImplementation(async () => {
      await held;
      return { ...input.linearIssue!, branchName: "b" };
    });
    const { operations } = await configured();
    const linking = operations.linkTaskIssue("t1", "WOR-80");
    await vi.waitFor(() => expect(getIssue).toHaveBeenCalled());
    await operations.setTaskAgent("t1", "codex");
    release();
    await linking;
    expect(operations.task("t1")).toMatchObject({ agent: "codex", linearIssueId: "issue-id" });
  });

  it("keep the queue free and keep what changed while renaming", async () => {
    const { held, release } = heldRequest();
    const update = vi
      .spyOn(LinearService.prototype, "updateIssueTitle")
      .mockImplementation(() => held);
    const { operations } = await configured([{ ...task, linearIssueId: "issue-id" }]);
    const renaming = operations.renameTask("t1", "New title");
    await vi.waitFor(() => expect(update).toHaveBeenCalled());
    await operations.setTaskAgent("t1", "codex");
    release();
    await renaming;
    expect(operations.task("t1")).toMatchObject({ agent: "codex", linearIssueTitle: "New title" });
  });
});

describe("renameTask", () => {
  const linked = { ...task, linearIssueId: "issue-id", linearIssueTitle: "Old title" };

  beforeEach(() => {
    vi.spyOn(LinearService.prototype, "updateIssueTitle").mockResolvedValue();
  });

  it("updates Linear before persisting the trimmed title", async () => {
    const { operations, save } = await configured([linked]);
    const updated = await operations.renameTask("t1", "  New title ");
    expect(LinearService.prototype.updateIssueTitle).toHaveBeenCalledWith("issue-id", "New title");
    expect(updated).toEqual({ ...linked, linearIssueTitle: "New title" });
    expect(save).toHaveBeenCalledOnce();
  });

  it("skips Linear and the write when the title is unchanged", async () => {
    const { operations, save } = await configured([linked]);
    await expect(operations.renameTask("t1", " Old title ")).resolves.toBe(linked);
    expect(LinearService.prototype.updateIssueTitle).not.toHaveBeenCalled();
    expect(save).not.toHaveBeenCalled();
  });

  it("rejects empty titles, unlinked tasks, and missing credentials", async () => {
    const { operations } = fixture([linked, { ...task, id: "t2" }]);
    await expect(operations.renameTask("t1", " ")).rejects.toMatchObject({
      code: "invalid_params",
    });
    await expect(operations.renameTask("t2", "Title")).rejects.toMatchObject({
      code: "invalid_params",
    });
    await expect(operations.renameTask("t1", "Title")).rejects.toMatchObject({
      code: "linear_not_configured",
    });
    expect(LinearService.prototype.updateIssueTitle).not.toHaveBeenCalled();
  });

  it("retains the local title when Linear rejects the update, without exposing credentials", async () => {
    const { operations, save, publish } = await configured([linked]);
    vi.mocked(LinearService.prototype.updateIssueTitle).mockRejectedValueOnce(
      new Error("workspace-key")
    );
    await expect(operations.renameTask("t1", "New title")).rejects.toMatchObject({
      code: "linear_update_failed",
      message: expect.not.stringContaining("workspace-key") as unknown,
    });
    expect(save).not.toHaveBeenCalled();
    expect(publish).not.toHaveBeenCalled();
    expect(operations.task("t1").linearIssueTitle).toBe("Old title");
  });
});

describe("pinned tasks", () => {
  it("persists pins, reorders within a workspace, and restores the original unpinned order", async () => {
    const other = { ...task, id: "other", workspaceId: "w2", pinOrder: 0 };
    const { operations, save } = fixture([task, { ...task, id: "t2" }, other]);
    await Promise.all([operations.setTaskPinned("t2", true), operations.setTaskPinned("t1", true)]);
    expect(operations.task("t2").pinOrder).toBe(0);
    expect(operations.task("t1").pinOrder).toBe(1);
    await operations.setTaskPinned("t1", true);
    expect(operations.task("t1").pinOrder).toBe(1);
    await operations.reorderPinnedTasks("t1", "t2");
    const restored = normalizeTasks(operations.getState().tasks);
    expect(restored.map((item) => item.pinOrder)).toEqual([0, 1, 0]);
    expect(operations.task("other")).toBe(other);
    await operations.setTaskPinned("t1", false);
    await operations.setTaskPinned("t2", false);
    expect(operations.getState().tasks.map((item) => item.id)).toEqual(["t1", "t2", "other"]);
    expect(operations.task("t1").pinOrder).toBeUndefined();
    expect(save).toHaveBeenCalled();
  });

  describe("undoing", () => {
    const pinned = () => {
      const { operations } = fixture(
        ["a", "b", "c"].map((id, pinOrder) => ({ ...task, id, pinOrder }))
      );
      return {
        operations,
        actions: {
          setPinned: operations.setTaskPinned.bind(operations),
          reorderPinned: operations.reorderPinnedTasks.bind(operations),
        },
        order: () =>
          operations
            .getState()
            .tasks.filter((item) => item.pinOrder !== undefined)
            .sort(compareTaskPins)
            .map((item) => item.id),
      };
    };

    it.each(["a", "b", "c"])("pins %s back in its place", async (id) => {
      const { operations, actions, order } = pinned();
      const before = operations.getState().tasks;
      await operations.setTaskPinned(id, false);
      await restoreTaskPin(before.find((item) => item.id === id)!, before, actions);
      expect(order()).toEqual(["a", "b", "c"]);
    });

    it.each([
      ["a", "b"],
      ["a", "c"],
      ["b", "a"],
      ["c", "a"],
    ])("moves %s back after dropping it on %s", async (id, targetId) => {
      const { operations, actions, order } = pinned();
      const before = operations.getState().tasks;
      await operations.reorderPinnedTasks(id, targetId);
      expect(order()).not.toEqual(["a", "b", "c"]);
      await restorePinnedPlace(id, targetId, before, actions);
      expect(order()).toEqual(["a", "b", "c"]);
    });
  });

  it("snoozes a task until an instant and unsnoozes it keeping its pin", async () => {
    const { operations } = fixture([{ ...task, pinOrder: 0 }]);
    await operations.snoozeTask("t1", "2026-02-02T15:30:00.000Z");
    expect(normalizeTasks(operations.getState().tasks)[0]).toMatchObject({
      snoozedUntil: "2026-02-02T15:30:00.000Z",
      pinOrder: 0,
    });
    await operations.snoozeTask("t1", null);
    expect(operations.task("t1")).toMatchObject({ snoozedUntil: undefined, pinOrder: 0 });
  });

  it("returns a finished task to the active ones when its snooze ends", async () => {
    const { operations } = fixture([{ ...task, shelvedAt: "2026-02-01T00:00:00.000Z" }]);
    await operations.snoozeTask("t1", "2026-02-02T00:00:00.000Z");
    expect(operations.task("t1")).toMatchObject({
      shelvedAt: undefined,
      snoozedUntil: "2026-02-02T00:00:00.000Z",
    });
  });

  it("ends the snooze of a task moved to Finished", async () => {
    const { operations } = fixture([{ ...task, snoozedUntil: "2099-01-01T00:00:00.000Z" }]);
    await operations.setTaskShelved("t1", true);
    expect(operations.task("t1").snoozedUntil).toBeUndefined();
    expect(operations.task("t1").shelvedAt).toBeDefined();
  });

  it("rejects snoozing until an invalid date without saving", async () => {
    const { operations, save } = fixture([task]);
    await expect(operations.snoozeTask("t1", "someday")).rejects.toMatchObject({
      code: "invalid_params",
    });
    expect(save).not.toHaveBeenCalled();
  });

  it("moves only the picked tasks that still qualify to Finished", async () => {
    const { operations } = fixture([
      task,
      { ...task, id: "pinned", pinOrder: 0 },
      { ...task, id: "never", autoShelve: false },
      { ...task, id: "snoozed", snoozedUntil: "2099-01-01T00:00:00.000Z" },
      { ...task, id: "finished", shelvedAt: "2026-01-01T00:00:00.000Z" },
      { ...task, id: "unpicked" },
    ]);
    await operations.shelveTasks(["t1", "pinned", "never", "snoozed", "finished", "missing"]);
    const shelvedAt = new Map(
      normalizeTasks(operations.getState().tasks).map((item) => [item.id, item.shelvedAt])
    );
    expect(Date.parse(shelvedAt.get("t1")!)).not.toBeNaN();
    for (const id of ["pinned", "never", "snoozed", "unpicked"])
      expect(shelvedAt.get(id)).toBeUndefined();
    expect(shelvedAt.get("finished")).toBe("2026-01-01T00:00:00.000Z");
  });

  it("keeps a task the user brings back from Finished out of the automatic moves", async () => {
    const finished = { ...task, shelvedAt: "2026-01-01T00:00:00.000Z" };
    const { operations } = fixture([finished, { ...finished, id: "t2" }]);
    await operations.setTaskShelved("t1", false);
    await operations.snoozeTask("t2", "2099-01-01T00:00:00.000Z");
    for (const id of ["t1", "t2"])
      expect(
        normalizeTasks(operations.getState().tasks).find((item) => item.id === id)
      ).toMatchObject({
        shelvedAt: undefined,
        autoShelve: false,
      });
  });

  it("keeps an active task in the automatic moves when it is snoozed", async () => {
    const { operations } = fixture([task]);
    await operations.snoozeTask("t1", "2099-01-01T00:00:00.000Z");
    expect(operations.task("t1").autoShelve).toBeUndefined();
  });

  it("records only newer activity of live tasks", async () => {
    const { operations } = fixture([
      { ...task, lastActiveAt: "2026-02-01T00:00:00.000Z" },
      { ...task, id: "t2", lastActiveAt: "2026-02-01T00:00:00.000Z" },
      { ...task, id: "t3" },
    ]);
    await operations.recordTaskActivity({
      t1: "2026-03-01T00:00:00.000Z",
      t2: "2026-01-01T00:00:00.000Z",
      t3: "2026-03-02T00:00:00.000Z",
      missing: "2026-03-01T00:00:00.000Z",
    });
    expect(normalizeTasks(operations.getState().tasks).map((item) => item.lastActiveAt)).toEqual([
      "2026-03-01T00:00:00.000Z",
      "2026-02-01T00:00:00.000Z",
      "2026-03-02T00:00:00.000Z",
    ]);
  });

  it("turns the automatic moves off and on for a task", async () => {
    const { operations } = fixture([task]);
    await operations.setTaskAutoShelve("t1", false);
    expect(normalizeTasks(operations.getState().tasks)[0].autoShelve).toBe(false);
    await operations.setTaskAutoShelve("t1", true);
    expect(operations.task("t1").autoShelve).toBeUndefined();
  });

  it("moves a task to Finished and back keeping its pin", async () => {
    const { operations } = fixture([{ ...task, pinOrder: 0 }]);
    await operations.setTaskShelved("t1", true);
    const [shelved] = normalizeTasks(operations.getState().tasks);
    expect(Date.parse(shelved.shelvedAt!)).not.toBeNaN();
    expect(shelved.pinOrder).toBe(0);
    await operations.setTaskShelved("t1", true);
    expect(operations.task("t1").shelvedAt).toBe(shelved.shelvedAt);
    await operations.setTaskShelved("t1", false);
    expect(operations.task("t1")).toMatchObject({ shelvedAt: undefined, pinOrder: 0 });
    await expect(operations.setTaskShelved("missing", true)).rejects.toMatchObject({
      code: "not_found",
    });
  });

  it("remembers the task's agent and skips the write when it is unchanged", async () => {
    const { operations, save } = fixture([task]);
    await operations.setTaskAgent("t1", "codex");
    expect(normalizeTasks(operations.getState().tasks)[0].agent).toBe("codex");
    save.mockClear();
    await operations.setTaskAgent("t1", "codex");
    expect(save).not.toHaveBeenCalled();
    await expect(operations.setTaskAgent("missing", "claude")).rejects.toMatchObject({
      code: "not_found",
    });
  });

  it("rejects cross-workspace and unpinned drops", async () => {
    const { operations, save } = fixture([
      { ...task, pinOrder: 0 },
      { ...task, id: "other", workspaceId: "w2", pinOrder: 0 },
      { ...task, id: "unpinned" },
    ]);
    await expect(operations.reorderPinnedTasks("t1", "other")).rejects.toMatchObject({
      code: "invalid_params",
    });
    await expect(operations.reorderPinnedTasks("t1", "unpinned")).rejects.toMatchObject({
      code: "invalid_params",
    });
    await expect(operations.setTaskPinned("missing", true)).rejects.toMatchObject({
      code: "not_found",
    });
    expect(save).not.toHaveBeenCalled();
  });

  it("retains pin state when persistence fails", async () => {
    const { operations, save } = fixture([task, { ...task, id: "t2", pinOrder: 0 }]);
    save.mockRejectedValue(new Error("disk full"));
    await expect(operations.setTaskPinned("t1", true)).rejects.toMatchObject({
      code: "persist_failed",
    });
    await expect(operations.setTaskPinned("t2", false)).rejects.toMatchObject({
      code: "persist_failed",
    });
    expect(operations.task("t1").pinOrder).toBeUndefined();
    expect(operations.task("t2").pinOrder).toBe(0);
  });
});

it("refreshes existing projects, persists them through normalization and clears removed projects", async () => {
  const linked = { ...task, linearIssueId: "issue-id" };
  const { operations, save } = fixture([linked]);
  await operations.updateWorkspace(workspace.id, { linearApiKey: "test-key" });
  const fetch = vi.spyOn(LinearService.prototype, "fetchIssueLinearInfoBatch").mockResolvedValue({
    "issue-id": { status: null, prs: [], project: { id: "p1", name: "API" } },
  });
  await operations.refreshTaskProjects(workspace.id);
  expect(normalizeTasks(operations.getState().tasks)[0]).toMatchObject({
    linearProjectId: "p1",
    linearProjectName: "API",
  });
  save.mockClear();
  await operations.refreshTaskProjects(workspace.id);
  expect(save).not.toHaveBeenCalled();
  fetch.mockResolvedValueOnce({});
  await operations.refreshTaskProjects(workspace.id);
  expect(operations.getState().tasks[0].linearProjectId).toBe("p1");
  fetch.mockResolvedValueOnce({ "issue-id": { status: null, prs: [], project: null } });
  await operations.refreshTaskProjects(workspace.id);
  expect(operations.getState().tasks[0].linearProjectId).toBeUndefined();
  expect(operations.getState().tasks[0].linearProjectName).toBeUndefined();
  fetch.mockRestore();
});

describe("markPrReady", () => {
  const pr = {
    repoSlug: "org/repo",
    number: 1,
    state: "draft",
    title: "One",
    url: "https://github.com/org/repo/pull/1",
  };
  const status = { state: "open", isDraft: true, ci: "passing", review: "pending" };
  let operations: Operations;
  let fetchInfo: ReturnType<typeof vi.fn<LinearService["fetchIssueLinearInfoBatch"]>>;

  beforeEach(async () => {
    resetGithubCache();
    const state = {
      ...DEFAULT_STATE,
      workspaces: [{ ...workspace, linearApiKey: "test-key" }],
      tasks: [{ ...task, linearIssueId: "i1" }],
    };
    operations = new Operations(
      () => state,
      vi.fn(),
      () => "cursor",
      vi.fn()
    );
    fetchInfo = vi
      .spyOn(LinearService.prototype, "fetchIssueLinearInfoBatch")
      .mockResolvedValue({ i1: { status: null, prs: [pr] } });
    vi.mocked(invoke).mockImplementation((async (command: string) =>
      command === "github_pr_status_batch"
        ? { "org/repo#1": status }
        : undefined) as typeof invoke);
    await refreshGithubPrs([pr]);
    vi.mocked(invoke).mockClear();
  });

  it("validates the link, shares duplicate actions and refreshes the affected repo", async () => {
    const first = operations.markPrReady(task.id, pr);
    expect(operations.markPrReady(task.id, pr)).toBe(first);
    await first;
    expect(fetchInfo).toHaveBeenCalledWith(["i1"]);
    expect(invoke).toHaveBeenCalledWith("github_pr_ready", { repoSlug: "org/repo", prNumber: 1 });
    expect(invoke).toHaveBeenCalledTimes(2);
  });

  it("refreshes PRs from other tasks in the same repository after ready", async () => {
    await refreshGithubPrs([{ ...pr, number: 2 }]);
    vi.mocked(invoke).mockClear();
    await operations.markPrReady(task.id, pr);
    expect(invoke).toHaveBeenLastCalledWith("github_pr_status_batch", {
      prs: [
        { repoSlug: "org/repo", number: 1 },
        { repoSlug: "org/repo", number: 2 },
      ],
    });
  });

  it("rejects a removed attachment before mutating GitHub", async () => {
    fetchInfo.mockResolvedValue({ i1: { status: null, prs: [] } });
    await expect(operations.markPrReady(task.id, pr)).rejects.toThrow("no longer linked");
    expect(invoke).not.toHaveBeenCalled();
  });

  it("does not use cached attachments to validate a ready action after an empty refresh", async () => {
    const workspace = operations.getState().workspaces[0];
    await taskLinearStore.refreshIssues(workspace, ["i1"]);
    fetchInfo.mockResolvedValue({});
    await expect(operations.markPrReady(task.id, pr)).rejects.toThrow("no longer linked");
    expect(invoke).not.toHaveBeenCalled();
  });

  it("rejects a ready action if credentials change while validating the attachment", async () => {
    let resolve!: (info: Awaited<ReturnType<LinearService["fetchIssueLinearInfoBatch"]>>) => void;
    fetchInfo.mockImplementation(
      () =>
        new Promise((done) => {
          resolve = done;
        })
    );
    const request = operations.markPrReady(task.id, pr);
    await Promise.resolve();
    operations.getState().workspaces[0] = { ...workspace, linearApiKey: "new-key" };
    resolve({ i1: { status: null, prs: [pr] } });
    await expect(request).rejects.toThrow("no longer linked");
    expect(invoke).not.toHaveBeenCalled();
  });

  it("retains draft when ready fails", async () => {
    vi.mocked(invoke).mockRejectedValueOnce(new Error("denied"));
    await expect(operations.markPrReady(task.id, pr)).rejects.toThrow("denied");
    expect(githubPrStatus(pr)?.isDraft).toBe(true);
    expect(invoke).toHaveBeenCalledOnce();
  });

  it("preserves success when the subsequent refresh fails", async () => {
    vi.mocked(invoke).mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error("offline"));
    await expect(operations.markPrReady(task.id, pr)).resolves.toBeUndefined();
    expect(githubPrStatus(pr)).toEqual({ ...status, isDraft: false });
  });

  it("marks a PR ready by its URL without a view having loaded its status", async () => {
    resetGithubCache();
    await expect(operations.markPrReadyByUrl(task.id, `${pr.url}/`)).resolves.toEqual(pr);
    expect(invoke).toHaveBeenCalledWith("github_pr_ready", { repoSlug: "org/repo", prNumber: 1 });
  });

  it("rejects the URL of a PR its issue does not have", async () => {
    await expect(
      operations.markPrReadyByUrl(task.id, "https://github.com/org/repo/pull/9")
    ).rejects.toMatchObject({ code: "not_found" });
    expect(invoke).not.toHaveBeenCalled();
  });

  it("rejects a PR URL for a task without a Linear issue", async () => {
    operations.getState().tasks[0] = task;
    await expect(operations.markPrReadyByUrl(task.id, pr.url)).rejects.toMatchObject({
      code: "not_found",
    });
    expect(fetchInfo).not.toHaveBeenCalled();
  });

  it("reports why GitHub refused to mark a PR ready by its URL", async () => {
    vi.mocked(invoke).mockImplementation((async (command: string) => {
      if (command === "github_pr_ready") throw new Error("denied");
      return { "org/repo#1": status };
    }) as typeof invoke);
    await expect(operations.markPrReadyByUrl(task.id, pr.url)).rejects.toMatchObject({
      code: "github_failed",
      message: "Error: denied",
    });
  });

  it("keeps the validation error of a PR that is already ready", async () => {
    vi.mocked(invoke).mockResolvedValue({ "org/repo#1": { ...status, isDraft: false } });
    await expect(operations.markPrReadyByUrl(task.id, pr.url)).rejects.toMatchObject({
      code: "invalid_input",
    });
  });

  it("rejects unverified or inactive PRs", async () => {
    resetGithubCache();
    await expect(operations.markPrReady(task.id, pr)).rejects.toThrow("Refresh the pull request");
    expect(invoke).not.toHaveBeenCalled();
  });
});
