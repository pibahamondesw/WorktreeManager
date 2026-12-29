import { beforeEach, describe, expect, it, vi } from "vitest";
import { DEFAULT_STATE, AppState } from "../types";
import { Operations } from "./operations";
import { dispatchCliBridge } from "./cliBridge";
import type { AttentionBridge } from "./attention";
import { invokeWithAgentCatalog } from "./agents.fixture";
import { LinearService } from "./linear";

const { invokeCommand } = vi.hoisted(() => ({
  invokeCommand: vi.fn<(command: string, args?: unknown) => Promise<unknown>>(() =>
    Promise.resolve(undefined)
  ),
}));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (command: string, args?: unknown) => invokeWithAgentCatalog(invokeCommand, command, args),
}));
vi.mock("@tauri-apps/api/path", () => ({ homeDir: vi.fn().mockResolvedValue("/home/test/") }));
vi.mock("./store", () => ({ persist: vi.fn().mockResolvedValue(undefined) }));

let operations: Operations;
let state: AppState;
beforeEach(() => {
  state = {
    ...DEFAULT_STATE,
    setup: { linearApiKey: "global-secret", isComplete: true },
    workspaces: [
      {
        id: "w1",
        name: "API",
        linearApiKey: "workspace-secret",
        repos: [{ id: "r1", name: "API", localPath: "/repos/api", worktreeBasePath: "/wt/api" }],
      },
    ],
  };
  operations = new Operations(
    () => state,
    (next) => {
      state = next;
    },
    () => "cursor"
  );
});
const call = (method: string, params: Record<string, unknown> = {}, version = 1) =>
  dispatchCliBridge(operations, { id: "request1", version, method, params });

describe("cli bridge contract", () => {
  it("redacts credentials and rejects credential fields and unknown methods", async () => {
    const listed = await call("workspace.list");
    expect(JSON.stringify(listed)).not.toContain("secret");
    expect(
      await call("workspace.update", { id: "w1", input: { linearApiKey: "new-secret" } })
    ).toMatchObject({ ok: false, error: { code: "invalid_params" } });
    expect(await call("task.update", { id: "t1" })).toMatchObject({
      ok: false,
      error: { code: "method_not_found" },
    });
    expect(await call("toString")).toMatchObject({ ok: false });
  });

  it("reports the Git status of each repository, null for one that cannot be read", async () => {
    const member = (repoId: string) => ({
      repoId,
      repoName: repoId,
      localPath: `/repos/${repoId}`,
      path: `/wt/${repoId}`,
      branchName: "b",
    });
    state.tasks = [
      {
        id: "t1",
        workspaceId: "w1",
        branchName: "b",
        createdAt: "2026-12-22",
        members: [member("api"), member("web")],
      },
    ];
    const clean = { ahead: 0, behind: 0, dirty: false, last_commit_epoch: 1 };
    invokeCommand.mockImplementation(async (_command, args) => {
      if ((args as { repoPath: string }).repoPath === "/repos/web") throw new Error("gone");
      return clean;
    });
    const response = await call("task.get", { id: "t1", git: true });
    invokeCommand.mockImplementation(() => Promise.resolve(undefined));
    expect(response).toMatchObject({ ok: true, data: { git: { api: clean, web: null } } });
  });

  it("creates and edits workspace configuration while preserving IDs and credentials", async () => {
    const response = await call("workspace.create", {
      input: { repos: [{ localPath: "/repos/web" }] },
    });
    expect(response).toMatchObject({
      ok: true,
      data: {
        name: "web",
        repos: [{ worktreeBasePath: "/home/test/Documents/.worktreemanager/worktrees/web" }],
      },
    });
    const edited = await call("workspace.update", {
      id: "w1",
      input: { name: "Renamed", repos: [{ localPath: "/repos/api" }] },
    });
    expect(edited).toMatchObject({ ok: true, data: { name: "Renamed", repos: [{ id: "r1" }] } });
    expect(operations.workspace("w1").linearApiKey).toBe("workspace-secret");
    expect(JSON.stringify(edited)).not.toContain("secret");
  });

  it("sets, keeps and clears repository script overrides", async () => {
    const update = (repo: Record<string, unknown>) =>
      call("workspace.update", {
        id: "w1",
        input: { repos: [{ localPath: "/repos/api", ...repo }] },
      });
    expect(await update({ scripts: { setup: " pnpm i ", teardown: "" } })).toMatchObject({
      ok: true,
      data: { repos: [{ scripts: { setup: "pnpm i" } }] },
    });
    await update({ name: "Renamed" });
    expect(operations.workspace("w1").repos[0].scripts).toEqual({ setup: "pnpm i" });
    expect(await update({ scripts: { setup: 1 } })).toMatchObject({
      ok: false,
      error: { code: "invalid_params" },
    });
    await update({ scripts: null });
    expect(operations.workspace("w1").repos[0]).not.toHaveProperty("scripts");
  });

  it("sets, keeps and clears a workspace's first-prompt template", async () => {
    const update = (input: Record<string, unknown>) =>
      call("workspace.update", { id: "w1", input });
    expect(await update({ firstPromptTemplate: "Work on {issue.identifier}" })).toMatchObject({
      ok: true,
      data: { firstPromptTemplate: "Work on {issue.identifier}" },
    });
    await update({ name: "Renamed" });
    expect(operations.workspace("w1").firstPromptTemplate).toBe("Work on {issue.identifier}");
    for (const firstPromptTemplate of [1, "{unknown}"])
      expect(await update({ firstPromptTemplate })).toMatchObject({
        ok: false,
        error: { code: "invalid_params" },
      });
    const cleared = await update({ firstPromptTemplate: null });
    expect(cleared).toMatchObject({ ok: true });
    expect(cleared.ok && cleared.data).not.toHaveProperty("firstPromptTemplate");
    expect(operations.workspace("w1").firstPromptTemplate).toBeUndefined();
  });

  it("rejects mismatched protocol, IDs, flags, and malformed inputs", async () => {
    expect(await call("workspace.list", {}, 2)).toMatchObject({
      ok: false,
      error: { code: "version_mismatch" },
    });
    expect(await call("workspace.get", { id: "missing" })).toMatchObject({
      ok: false,
      error: { code: "not_found" },
    });
    expect(await call("task.list", { workspaceId: "missing" })).toMatchObject({
      ok: false,
      error: { code: "not_found" },
    });
    expect(await call("workspace.list", { git: true })).toMatchObject({
      ok: false,
      error: { code: "invalid_params" },
    });
    expect(
      await call("task.create", {
        input: { workspaceId: "w1", branchName: "foo", repoIds: ["r1", "r1"] },
      })
    ).toMatchObject({ ok: false, error: { code: "invalid_params" } });
    expect(
      await call("task.delete", { id: "t1", deleteWorktrees: false, force: true })
    ).toMatchObject({ ok: false, error: { code: "invalid_params" } });
    expect(
      await call("task.delete", { id: "t1", deleteWorktrees: false, skipTeardown: true })
    ).toMatchObject({ ok: false, error: { code: "invalid_params" } });
    expect(await call("workspace.create", { input: null })).toMatchObject({
      ok: false,
      error: { code: "invalid_params" },
    });
  });
});

it("passes the creating automation through task creation", async () => {
  const create = vi
    .spyOn(operations, "createTask")
    .mockResolvedValue({ data: { id: "t1" }, warnings: [] } as never);
  const input = { workspaceId: "w1", branchName: "wtm/demo/1a2b3c4d", automationId: "demo" };
  expect(await call("task.create", { input })).toMatchObject({ ok: true, data: { id: "t1" } });
  expect(create.mock.calls[0][0]).toEqual(input);
  expect(await call("task.create", { input: { ...input, automationId: " " } })).toMatchObject({
    ok: false,
    error: { code: "invalid_params" },
  });
  const based = { ...input, baseRefs: { r1: "origin/develop" } };
  expect(await call("task.create", { input: based })).toMatchObject({ ok: true });
  expect(create.mock.calls[1][0]).toEqual(based);
  const exact = { ...input, exactBranch: true };
  expect(await call("task.create", { input: exact })).toMatchObject({ ok: true });
  expect(create.mock.calls[2][0]).toEqual(exact);
  const starting = { ...input, startIssue: true };
  expect(await call("task.create", { input: starting })).toMatchObject({ ok: true });
  expect(create.mock.calls[3][0]).toEqual(starting);
  for (const option of ["exactBranch", "startIssue"])
    expect(await call("task.create", { input: { ...input, [option]: "yes" } })).toMatchObject({
      ok: false,
      error: { code: "invalid_params" },
    });
  for (const refs of [["origin/develop"], { r1: " " }, null])
    expect(await call("task.create", { input: { ...input, baseRefs: refs } })).toMatchObject({
      ok: false,
      error: { code: "invalid_params" },
    });
  create.mockRestore();
});

it("creates and starts Linear issues for socket clients", async () => {
  const create = vi
    .spyOn(LinearService.prototype, "createIssue")
    .mockResolvedValue({ identifier: "WOR-1", branchName: "me/wor-1" } as never);
  const start = vi.spyOn(LinearService.prototype, "startIssue").mockResolvedValue(true);
  const id = "3f0c5b0e-6f0e-4a53-9d8b-2f7a4c1e9b10";
  const issue = { id, team: "WOR", title: "New", description: "" };
  expect(
    await call("linear.issue-create", { input: { workspaceId: "w1", ...issue } })
  ).toMatchObject({ ok: true, data: { identifier: "WOR-1", branchName: "me/wor-1" } });
  expect(create).toHaveBeenCalledExactlyOnceWith(issue);
  for (const invalid of [
    { title: " " },
    { description: 1 },
    { id: "WOR-1" },
    { id: undefined },
    { priority: 1 },
  ])
    expect(
      await call("linear.issue-create", { input: { workspaceId: "w1", ...issue, ...invalid } })
    ).toMatchObject({ ok: false, error: { code: "invalid_params" } });
  expect(await call("linear.issue-start", { workspaceId: "w1", issue: "WOR-1" })).toMatchObject({
    ok: true,
    data: { issue: "WOR-1", started: true },
  });
  expect(start).toHaveBeenCalledExactlyOnceWith("WOR-1");
  create.mockRestore();
  start.mockRestore();
});

it("routes issue linking through the shared operation and validates its parameters", async () => {
  const link = vi
    .spyOn(operations, "linkTaskIssue")
    .mockResolvedValue({ id: "t1", linearIssueIdentifier: "WOR-123" } as never);
  expect(await call("task.link-issue", { id: "t1", issue: " WOR-123 " })).toMatchObject({
    ok: true,
    data: { id: "t1", linearIssueIdentifier: "WOR-123" },
  });
  expect(link).toHaveBeenCalledWith("t1", "WOR-123");
  for (const params of [
    { id: "t1" },
    { id: "t1", issue: " " },
    { id: "t1", issue: 123 },
    { id: "t1", issue: "WOR-123", force: true },
  ]) {
    expect(await call("task.link-issue", params)).toMatchObject({
      ok: false,
      error: { code: "invalid_params" },
    });
  }
  expect(link).toHaveBeenCalledOnce();
});

it("lists tasks needing attention and opens the next or previous one through the app", async () => {
  const listed = [{ id: "t1", attention: "input" }];
  const attention = {
    list: vi.fn(() => listed),
    open: vi.fn((direction: number) => (direction === 1 ? listed[0] : null)),
  } as unknown as AttentionBridge;
  const request = (params: Record<string, unknown>, bridge?: AttentionBridge) =>
    dispatchCliBridge(
      operations,
      { id: "request1", version: 1, method: "task.attention", params },
      undefined,
      undefined,
      false,
      bridge
    );

  expect(await request({}, attention)).toMatchObject({ ok: true, data: listed });
  expect(await request({ direction: "next" }, attention)).toMatchObject({ data: listed[0] });
  expect(await request({ direction: "previous" }, attention)).toMatchObject({ data: null });
  expect(attention.open).toHaveBeenCalledWith(-1);
  expect(await request({ direction: "sideways" }, attention)).toMatchObject({
    ok: false,
    error: { code: "invalid_params" },
  });
  expect(await request({})).toMatchObject({ ok: false, error: { code: "app_not_ready" } });
});

it("forwards validated agent events to the app and reports the matched task", async () => {
  const onAgentEvent = vi.fn(() => ({ taskId: "t1" }));
  const event = (params: Record<string, unknown>) =>
    dispatchCliBridge(
      operations,
      { id: "request1", version: 1, method: "agent.event", params },
      undefined,
      onAgentEvent
    );

  expect(
    await event({ state: "waiting", agent: "claude", cwd: "/wt/api/t1", at: 5 })
  ).toMatchObject({ ok: true, data: { taskId: "t1" } });
  expect(onAgentEvent).toHaveBeenLastCalledWith({
    state: "waiting",
    agent: "claude",
    cwd: "/wt/api/t1",
    at: 5,
    surface: "external",
  });
  await event({
    state: "done",
    agent: "codex",
    cwd: "/wt",
    at: 6,
    taskId: "t1",
    surface: "editor",
  });
  expect(onAgentEvent).toHaveBeenLastCalledWith(
    expect.objectContaining({ taskId: "t1", surface: "editor" })
  );
  await event({ state: "waiting", agent: "codex", cwd: "/wt", at: 7, asyncQuestion: true });
  expect(onAgentEvent).toHaveBeenLastCalledWith(expect.objectContaining({ asyncQuestion: true }));
  await event({ state: "waiting", agent: "claude", cwd: "/wt", at: 8, approval: true });
  expect(onAgentEvent).toHaveBeenLastCalledWith(expect.objectContaining({ approval: true }));
  await event({ state: "done", agent: "claude", cwd: "/wt", at: 9, limited: true });
  expect(onAgentEvent).toHaveBeenLastCalledWith(expect.objectContaining({ limited: true }));
  await event({ state: "working", agent: "claude", cwd: "/wt", at: 10, background: true });
  expect(onAgentEvent).toHaveBeenLastCalledWith(expect.objectContaining({ background: true }));
  for (const params of [
    { state: "idle", agent: "claude", cwd: "/wt", at: 1 },
    { state: "done", agent: "cursor", cwd: "/wt", at: 1 },
    { state: "done", agent: "codex", at: 1 },
    { state: "done", agent: "codex", cwd: "/wt" },
    { state: "done", agent: "codex", cwd: "/wt", at: 1, extra: true },
    { state: "done", agent: "codex", cwd: "/wt", at: 1, taskId: "t1" },
    { state: "done", agent: "codex", cwd: "/wt", at: 1, taskId: "t1", surface: "external" },
    { state: "working", agent: "codex", cwd: "/wt", at: 1, prompt: false },
  ])
    expect(await event(params)).toMatchObject({ ok: false, error: { code: "invalid_params" } });
  expect(onAgentEvent).toHaveBeenCalledTimes(6);
  expect(
    await call("agent.event", { state: "done", agent: "codex", cwd: "/wt", at: 1 })
  ).toMatchObject({
    ok: false,
    error: { code: "app_not_ready" },
  });
});

it("sends a task chat message as typed and rejects invalid chat requests", async () => {
  state.tasks = [
    {
      id: "t1",
      workspaceId: "w1",
      branchName: "feature",
      createdAt: "2026-11-16",
      members: [
        {
          repoId: "r1",
          repoName: "API",
          localPath: "/repos/api",
          path: "/wt/api/t1",
          branchName: "feature",
        },
      ],
    },
  ];
  invokeCommand.mockImplementation((command) =>
    Promise.resolve(
      command === "chat_hand_over"
        ? { sessionId: "s1", conversationId: "c1", tab: "a1", continued: false }
        : { approved: true }
    )
  );
  const message = "  Review {item.title}\n";
  expect(await call("task.chat", { id: "t1", agent: "claude", message })).toEqual({
    ok: true,
    data: {
      taskId: "t1",
      agent: "claude",
      sessionId: "s1",
      conversationId: "c1",
      tab: "a1",
      continued: false,
    },
    warnings: [],
  });
  expect(invokeCommand).toHaveBeenLastCalledWith("chat_hand_over", {
    request: {
      taskId: "t1",
      agent: "claude",
      folders: ["/wt/api/t1"],
      model: null,
      effort: null,
      name: null,
      message,
      schema: null,
      tab: null,
      mainAgent: "claude",
      parent: null,
    },
  });
  const parent = { taskId: "t0", agent: "codex", tab: "main" };
  expect(
    await call("task.chat", {
      id: "t1",
      agent: "claude",
      message: "Implement",
      subagent: true,
      parent,
    })
  ).toMatchObject({ ok: true, data: { subagent: true } });
  expect(invokeCommand.mock.lastCall).toMatchObject([
    "chat_hand_over",
    { request: { message: "Implement", parent } },
  ]);
  const schema = { type: "object" };
  expect(
    await call("task.chat", {
      id: "t1",
      agent: "codex",
      message: "Review",
      model: "gpt-5",
      effort: "high",
      name: "Review #12",
      schema,
      wait: true,
    })
  ).toMatchObject({ ok: true, data: { agent: "codex", reply: { approved: true } } });
  expect(state.tasks[0].agent).toBe("codex");
  await call("task.chat", { id: "t1", agent: "codex", message: "Go on", tab: "a1" });
  expect(invokeCommand.mock.lastCall).toMatchObject([
    "chat_hand_over",
    { request: { tab: "a1", mainAgent: "codex" } },
  ]);
  await operations.updateFirstPromptTemplate("Run {run.id} on {task.branch}");
  await call("task.chat", {
    id: "t1",
    agent: "claude",
    message: "Review",
    variables: { "run.id": "r-1" },
    withTemplate: true,
  });
  expect(invokeCommand.mock.lastCall).toMatchObject([
    "chat_hand_over",
    { request: { message: "Run r-1 on feature\n\nReview" } },
  ]);
  await operations.updateWorkspace("w1", { firstPromptTemplate: "Implement {task.branch}" });
  const review = "/review-pr https://github.com/acme/api/pull/12";
  expect(await call("task.chat", { id: "t1", agent: "claude", message: review })).toMatchObject({
    ok: true,
  });
  expect(invokeCommand.mock.lastCall).toMatchObject([
    "chat_hand_over",
    { request: { message: review, tab: null } },
  ]);
  await call("task.chat", { id: "t1", agent: "claude", message: review, withTemplate: false });
  expect(invokeCommand.mock.lastCall).toMatchObject([
    "chat_hand_over",
    { request: { message: review, tab: null } },
  ]);
  invokeCommand.mockResolvedValueOnce([{ id: "a1", agent: "codex", conversationId: "c1" }]);
  expect(await call("task.tabs", { id: "t1" })).toMatchObject({
    ok: true,
    data: [{ id: "a1", agent: "codex" }],
  });
  invokeCommand
    .mockResolvedValueOnce([{ id: "a1", agent: "codex", conversationId: "c1" }])
    .mockResolvedValueOnce(undefined);
  expect(await call("task.tab-close", { id: "t1", tab: "a1" })).toMatchObject({
    ok: true,
    data: { tab: "a1", closed: true },
  });
  expect(await call("task.tabs", { id: "t1", tab: "a1" })).toMatchObject({ ok: false });
  invokeCommand.mockResolvedValueOnce("<referenced_conversation>…");
  expect(
    await call("task.conversation", { id: "t1", conversation: "c1", agent: "codex" })
  ).toMatchObject({
    ok: true,
    data: {
      taskId: "t1",
      agent: "codex",
      conversationId: "c1",
      digest: "<referenced_conversation>…",
    },
  });
  expect(invokeCommand.mock.lastCall).toMatchObject([
    "chat_conversation_digest",
    { agent: "codex", conversationId: "c1" },
  ]);
  invokeCommand
    .mockResolvedValueOnce([{ id: "a1", agent: "codex", conversationId: "c3" }])
    .mockResolvedValueOnce("digest");
  expect(await call("task.conversation", { id: "t1", conversation: "c3" })).toMatchObject({
    ok: true,
    data: { agent: "codex", conversationId: "c3" },
  });
  invokeCommand.mockRejectedValueOnce("Conversation c2 has no messages");
  expect(
    await call("task.conversation", { id: "t1", conversation: "c2", agent: "codex" })
  ).toMatchObject({ ok: false, error: { code: "chat_failed" } });
  invokeCommand
    .mockResolvedValueOnce([{ id: "main", agent: "claude", conversationId: "c1" }])
    .mockResolvedValueOnce({ id: "s1", command: "ls", status: "completed", exitCode: 0 });
  expect(await call("task.chat", { id: "t1", shell: "ls" })).toMatchObject({
    ok: true,
    data: { tab: "main", command: "ls", exitCode: 0 },
  });
  invokeCommand
    .mockResolvedValueOnce([{ id: "a1", agent: "codex", conversationId: "c1" }])
    .mockResolvedValueOnce({ id: "s2", command: "pwd", status: "completed", exitCode: 0 });
  expect(await call("task.chat", { id: "t1", shell: "pwd", tab: "a1" })).toMatchObject({
    ok: true,
    data: { tab: "a1" },
  });
  expect(await call("task.chat", { id: "t1", shell: " " })).toMatchObject({ ok: false });
  for (const params of [
    { id: "t1", agent: "cursor", message: "Hi" },
    { id: "t1", agent: "claude" },
    { id: "t1", agent: "claude", message: " " },
    { id: "t1", agent: "claude", message: "Hi", wait: "yes" },
    { id: "t1", agent: "claude", message: "Hi", withTemplate: "yes" },
    { id: "t1", agent: "claude", message: "Hi", subagent: "yes" },
    { id: "t1", agent: "claude", message: "Hi", subagent: true, parent: "main" },
    { id: "t1", agent: "claude", message: "Hi", subagent: true, parent: { taskId: "t0" } },
    { id: "t1", agent: "claude", message: "Hi", schema: [], wait: true },
    { id: "t1", agent: "claude", message: "Hi", schema },
    { id: "t1", agent: "claude", message: "Hi", name: " " },
    { id: "t1", agent: "claude", message: "Hi", variables: [] },
    { id: "t1", agent: "claude", message: "Hi", variables: { "run.id": 1 } },
  ])
    expect(await call("task.chat", params)).toMatchObject({
      ok: false,
      error: { code: "invalid_params" },
    });
  expect(await call("task.chat", { id: "missing", agent: "claude", message: "Hi" })).toMatchObject({
    ok: false,
    error: { code: "not_found" },
  });
});

it("reads automations and their runs through the Rust commands", async () => {
  invokeCommand.mockImplementation((command) =>
    command === "automation_run_get"
      ? Promise.reject("No run r9 for automation babysitter")
      : Promise.resolve({ command })
  );
  expect(await call("automation.list")).toMatchObject({
    ok: true,
    data: { command: "automations_list" },
  });
  expect(await call("automation.get", { name: " babysitter " })).toMatchObject({ ok: true });
  expect(invokeCommand).toHaveBeenCalledWith("automations_get", { name: "babysitter" });
  await call("automation.runs", { name: "babysitter" });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_runs_list", {
    name: "babysitter",
    before: null,
    limit: 20,
  });
  await call("automation.runs", { name: "babysitter", before: "r5", limit: 5 });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_runs_list", {
    name: "babysitter",
    before: "r5",
    limit: 5,
  });
  expect(await call("automation.status", { name: "babysitter", runId: "r9" })).toEqual({
    ok: false,
    error: { code: "operation_failed", message: "No run r9 for automation babysitter" },
  });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_run_get", {
    name: "babysitter",
    runId: "r9",
  });
  const calls = invokeCommand.mock.calls.length;
  for (const [method, params] of [
    ["automation.list", { name: "babysitter" }],
    ["automation.get", {}],
    ["automation.runs", { name: "babysitter", limit: 0 }],
    ["automation.runs", { name: "babysitter", limit: 2.5 }],
    ["automation.runs", { name: "babysitter", limit: "5" }],
    ["automation.runs", { name: "babysitter", before: " " }],
    ["automation.status", { name: "babysitter" }],
  ] as const)
    expect(await call(method, params)).toMatchObject({
      ok: false,
      error: { code: "invalid_params" },
    });
  expect(invokeCommand).toHaveBeenCalledTimes(calls);
});

it("tells the CLI why an automation is paused, and gets it even without its state", async () => {
  const state = { enabled: false, pause_reason: "stop_after" };
  invokeCommand.mockImplementation((command) =>
    Promise.resolve(command === "automation_state" ? state : { name: "nightly", errors: [] })
  );
  expect(await call("automation.get", { name: "nightly" })).toMatchObject({
    ok: true,
    data: { name: "nightly", errors: [], state },
  });

  invokeCommand.mockImplementation((command) =>
    command === "automation_state"
      ? Promise.reject("state.json: malformed")
      : Promise.resolve({ name: "nightly", errors: [] })
  );
  expect(await call("automation.get", { name: "nightly" })).toMatchObject({
    ok: true,
    data: { name: "nightly", state: null },
  });
});

it("signals a waiting step for the CLI", async () => {
  invokeCommand.mockImplementation((command) => Promise.resolve({ command }));
  const payload = { decision: "approve" };
  expect(await call("automation.signal", { runId: "r1", step: "ship", payload })).toMatchObject({
    ok: true,
  });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_signal", {
    signal: { name: null, runId: "r1", step: "ship", item: null, payload, by: "cli" },
  });
  await call("automation.signal", { runId: "r1", step: "go", item: "a" });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_signal", {
    signal: { name: null, runId: "r1", step: "go", item: "a", payload: {}, by: "cli" },
  });
  expect(await call("automation.signal", { runId: "r1", step: "go", payload: [1] })).toMatchObject({
    ok: false,
    error: { code: "invalid_params" },
  });
});

it("cancels runs and takes over, hands back and retries items for the CLI", async () => {
  invokeCommand.mockImplementation((command) => Promise.resolve({ command }));
  const target = (item: string | null) => ({ name: null, runId: "r1", item, by: "cli" });

  expect(await call("automation.cancel", { runId: "r1" })).toMatchObject({ ok: true });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_cancel", {
    target: { name: null, runId: "r1", by: "cli" },
  });
  expect(await call("automation.take-over", { runId: "r1" })).toMatchObject({ ok: true });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_take_over", { target: target(null) });
  await call("automation.hand-back", { runId: "r1", item: "a", note: "Use the API" });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_hand_back", {
    target: target("a"),
    note: "Use the API",
  });
  await call("automation.hand-back", { runId: "r1" });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_hand_back", {
    target: target(null),
    note: null,
  });
  await call("automation.retry", { runId: "r1" });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_retry", {
    target: target(null),
    definition: "current",
    from: null,
  });
  await call("automation.retry", {
    runId: "r1",
    item: "a",
    definition: "original",
    from: "implement",
  });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_retry", {
    target: target("a"),
    definition: "original",
    from: "implement",
  });
});

it("starts, pauses and resumes automations for the CLI", async () => {
  invokeCommand.mockImplementation((command) => Promise.resolve({ command }));
  expect(await call("automation.run", { name: " babysitter " })).toMatchObject({
    ok: true,
    data: { command: "automation_run" },
  });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_run", {
    name: "babysitter",
    test: false,
    payload: null,
    taskId: null,
  });
  await call("automation.run", { name: "babysitter", payload: { pr: 7 } });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_run", {
    name: "babysitter",
    test: false,
    payload: { pr: 7 },
    taskId: null,
  });
  await call("automation.run", { name: "babysitter", test: true, task: " t1 " });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_run", {
    name: "babysitter",
    test: true,
    payload: null,
    taskId: "t1",
  });
  await call("automation.fire", { name: "babysitter", key: " pr:7 ", payload: { pr: 7 } });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_fire", {
    name: "babysitter",
    key: "pr:7",
    payload: { pr: 7 },
  });
  await call("automation.pause", { name: "babysitter", reason: " vacation " });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_pause", {
    name: "babysitter",
    by: "cli",
    reason: "vacation",
  });
  await call("automation.resume", { name: "babysitter" });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_resume", {
    name: "babysitter",
    by: "cli",
    reason: null,
  });
  await call("automation.archive", { name: "babysitter" });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_archive", {
    name: "babysitter",
    by: "cli",
    force: false,
  });
  await call("automation.archive", { name: "babysitter", force: true });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_archive", {
    name: "babysitter",
    by: "cli",
    force: true,
  });
  await call("automation.unarchive", { name: "babysitter" });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_unarchive", {
    name: "babysitter",
    by: "cli",
  });
  const calls = invokeCommand.mock.calls.length;
  for (const [method, params] of [
    ["automation.run", { name: "babysitter", payload: [1] }],
    ["automation.run", { name: "babysitter", payload: null }],
    ["automation.fire", { name: "babysitter" }],
    ["automation.fire", { name: "babysitter", key: "pr:7", payload: "{}" }],
    ["automation.pause", { name: "babysitter", reason: " " }],
    ["automation.resume", { name: "babysitter", test: true }],
    ["automation.unarchive", { name: "babysitter", force: true }],
  ] as const)
    expect(await call(method, params)).toMatchObject({
      ok: false,
      error: { code: "invalid_params" },
    });
  expect(invokeCommand).toHaveBeenCalledTimes(calls);
});

it("previews, applies and undoes the migration of a campaign for the CLI", async () => {
  const migrate = (params: object) => call("automation.migrate", { name: "lint-sweep", ...params });
  const before = "---\nselector: {}\n---\n";
  const after = "---\nsteps: []\n---\n";
  invokeCommand.mockResolvedValue({ status: "ready", hash: "h", before, after, notes: ["One"] });
  expect(await migrate({})).toMatchObject({
    ok: true,
    data: {
      status: "ready",
      diff: "@@ -1,3 +1,3 @@\n ---\n-selector: {}\n+steps: []\n ---",
      notes: ["One"],
    },
  });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_migration_preview", {
    name: "lint-sweep",
  });

  const applied = { status: "applied", kept: "/a/AUTOMATION.campaign.md" };
  invokeCommand.mockResolvedValue(applied);
  expect(await migrate({ apply: true })).toMatchObject({ ok: true, data: applied });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_migration_apply", {
    name: "lint-sweep",
    hash: null,
  });
  await migrate({ undo: true });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_migration_undo", {
    name: "lint-sweep",
  });

  const blocked = { status: "blocked", problems: ["First", "Second"] };
  invokeCommand.mockResolvedValue(blocked);
  expect(await migrate({})).toMatchObject({ ok: true, data: blocked });
  expect(await migrate({ apply: true })).toMatchObject({
    ok: false,
    error: { code: "migration_blocked", message: "First\nSecond" },
  });
  expect(await migrate({ apply: true, undo: true })).toMatchObject({
    ok: false,
    error: { code: "invalid_params" },
  });
});

it("lists campaign items and applies operator verbs for the CLI", async () => {
  invokeCommand.mockImplementation((command) => Promise.resolve({ command }));
  expect(await call("automation.items", { name: " lint-sweep " })).toMatchObject({
    ok: true,
    data: { command: "automation_items_list" },
  });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_items_list", { name: "lint-sweep" });
  await call("automation.next", { name: "lint-sweep" });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_next", {
    name: "lint-sweep",
    by: "cli",
  });
  await call("automation.continuous", { name: "lint-sweep" });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_continuous", {
    name: "lint-sweep",
    by: "cli",
  });
  await call("automation.limit", { name: "lint-sweep", limit: "max_active", value: 3 });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_set_limit", {
    name: "lint-sweep",
    by: "cli",
    limit: "max_active",
    value: 3,
  });
  await call("automation.limit", { name: "lint-sweep", limit: "batch_size", value: null });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_set_limit", {
    name: "lint-sweep",
    by: "cli",
    limit: "batch_size",
    value: null,
  });
  const calls = invokeCommand.mock.calls.length;
  for (const params of [
    { name: "lint-sweep", limit: "max_active", value: 0 },
    { name: "lint-sweep", limit: "max_active", value: "3" },
    { name: "lint-sweep", limit: "max_active" },
    { name: "lint-sweep", value: 2 },
  ])
    expect(await call("automation.limit", params)).toMatchObject({
      ok: false,
      error: { code: "invalid_params" },
    });
  expect(invokeCommand).toHaveBeenCalledTimes(calls);
});

it("lists, sets and resets automation variables for the CLI", async () => {
  await call("automation.variables", { name: "queue" });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_variables", { name: "queue" });
  for (const value of ["3", "", null]) {
    await call("automation.set", { name: "queue", variable: "parallel", value });
    expect(invokeCommand).toHaveBeenLastCalledWith("automation_set_variable", {
      name: "queue",
      by: "cli",
      variable: "parallel",
      value,
    });
  }
  for (const params of [{ value: 3 }, {}])
    expect(
      await call("automation.set", { name: "queue", variable: "parallel", ...params })
    ).toMatchObject({ ok: false, error: { code: "invalid_params" } });
});

it("records, lists and revokes decisions for the CLI", async () => {
  invokeCommand.mockResolvedValueOnce({ steered: 1 });
  expect(
    await call("automation.decide", { name: "lint-sweep", text: " Never use define_method " })
  ).toMatchObject({ ok: true, data: { steered: 1 } });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_decide", {
    name: "lint-sweep",
    text: "Never use define_method",
    by: "cli",
  });
  const decision = { id: "1a2b3c4d", text: "Rebase", by: "user", at: "2026-11-01T10:00:00Z" };
  invokeCommand.mockResolvedValueOnce({ enabled: true, decisions: [decision] });
  expect(await call("automation.decisions", { name: "lint-sweep" })).toMatchObject({
    ok: true,
    data: [decision],
  });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_state", { name: "lint-sweep" });
  invokeCommand.mockResolvedValueOnce({ enabled: true });
  expect(await call("automation.decisions", { name: "lint-sweep" })).toMatchObject({
    ok: true,
    data: [],
  });
  await call("automation.revoke", { name: "lint-sweep", id: "1a2b3c4d" });
  expect(invokeCommand).toHaveBeenLastCalledWith("automation_revoke_decision", {
    name: "lint-sweep",
    id: "1a2b3c4d",
  });
  expect(await call("automation.decide", { name: "lint-sweep", text: " " })).toMatchObject({
    ok: false,
    error: { code: "invalid_params" },
  });
});

describe("engine-only operations", () => {
  const engineCall = (method: string, params: Record<string, unknown>) =>
    dispatchCliBridge(
      operations,
      { id: "request1", version: 1, method, params },
      undefined,
      undefined,
      true
    );
  const upsert = {
    workspaceId: "w1",
    marker: "m:1",
    team: "ENG",
    title: " Lint ",
    project: null,
    labels: ["Lint"],
  };

  it("are unknown to socket clients", async () => {
    for (const method of [
      "linear.issue",
      "linear.issue-upsert",
      "linear.issue-state",
      "task.log-append",
    ])
      expect(await call(method, {})).toMatchObject({
        ok: false,
        error: { code: "method_not_found" },
      });
  });

  it("upsert and move marked Linear issues with the workspace credential", async () => {
    const upsertIssue = vi.spyOn(LinearService.prototype, "upsertMarkedIssue").mockResolvedValue({
      id: "i",
      identifier: "ENG-1",
      title: "Lint",
      url: "u",
      branchName: "me/dx-1",
      created: true,
      updated: false,
      warnings: [],
    });
    const moveIssue = vi
      .spyOn(LinearService.prototype, "moveMarkedIssue")
      .mockRejectedValueOnce(new Error("Linear state Shipped not found in the issue's team"))
      .mockRejectedValueOnce("offline");

    expect(await engineCall("linear.issue-upsert", upsert)).toMatchObject({
      ok: true,
      data: { identifier: "ENG-1", title: "Lint", created: true },
    });
    expect(upsertIssue).toHaveBeenCalledWith({
      marker: "m:1",
      team: "ENG",
      title: "Lint",
      project: null,
      assignee: "me",
      labels: ["Lint"],
      milestone: null,
    });
    await engineCall("linear.issue-upsert", {
      ...upsert,
      project: "P",
      assignee: "ana",
      labels: undefined,
    });
    expect(upsertIssue).toHaveBeenLastCalledWith(
      expect.objectContaining({ project: "P", assignee: "ana", labels: [] })
    );
    await engineCall("linear.issue-upsert", { ...upsert, labels: ["Lint", ""], milestone: "" });
    expect(upsertIssue).toHaveBeenLastCalledWith(
      expect.objectContaining({ labels: ["Lint", ""], milestone: "" })
    );
    expect(await engineCall("linear.issue-upsert", { ...upsert, milestone: 1 })).toMatchObject({
      ok: false,
      error: { code: "invalid_params" },
    });
    expect(await engineCall("linear.issue-upsert", { ...upsert, labels: "Lint" })).toMatchObject({
      ok: false,
      error: { code: "invalid_params" },
    });

    const state = { workspaceId: "w1", marker: "m:1", state: "Shipped" };
    expect(await engineCall("linear.issue-state", state)).toEqual({
      ok: false,
      error: {
        code: "linear_failed",
        message: "Linear state Shipped not found in the issue's team",
      },
    });
    expect(await engineCall("linear.issue-state", state)).toMatchObject({
      ok: false,
      error: { code: "linear_failed", message: "The Linear request failed." },
    });
    expect(moveIssue).toHaveBeenLastCalledWith("m:1", "Shipped", undefined);
    moveIssue.mockResolvedValueOnce({ identifier: "ENG-1", changed: true });
    expect(await engineCall("linear.issue-state", { ...state, issue: "ENG-1" })).toMatchObject({
      ok: true,
      data: { identifier: "ENG-1", changed: true },
    });
    expect(moveIssue).toHaveBeenLastCalledWith("m:1", "Shipped", "ENG-1");
    expect(JSON.stringify(upsertIssue.mock.calls)).not.toContain("secret");
    upsertIssue.mockRestore();
    moveIssue.mockRestore();
  });

  it("read an issue with the branch Linear suggests for it", async () => {
    const getIssue = vi.spyOn(LinearService.prototype, "getIssue").mockResolvedValue({
      id: "i",
      identifier: "ENG-7",
      title: "Review",
      branchName: "me/eng-7-review",
    });

    expect(await engineCall("linear.issue", { workspaceId: "w1", issue: "ENG-7" })).toMatchObject({
      ok: true,
      data: { identifier: "ENG-7", branchName: "me/eng-7-review" },
    });
    expect(getIssue).toHaveBeenCalledWith("ENG-7");
    getIssue.mockRejectedValueOnce(new Error("Entity not found"));
    expect(await engineCall("linear.issue", { workspaceId: "w1", issue: "ENG-8" })).toMatchObject({
      ok: false,
      error: { code: "linear_failed", message: "Entity not found" },
    });
    getIssue.mockRestore();
  });

  it("need Linear configured in the workspace", async () => {
    state.workspaces[0].linearApiKey = undefined;
    expect(await engineCall("linear.issue-upsert", upsert)).toMatchObject({
      ok: false,
      error: { code: "linear_not_configured" },
    });
  });

  it("append to the task log of an existing task", async () => {
    state.tasks = [
      {
        id: "t1",
        workspaceId: "w1",
        branchName: "wtm/demo/1",
        members: [],
        createdAt: "2026-11-03T00:00:00.000Z",
      },
    ];
    const entry = { id: "t1", entry: "Integrated", key: "wtm:k" };
    expect(await engineCall("task.log-append", entry)).toEqual({
      ok: true,
      data: { status: "vault_disabled", path: null },
      warnings: [],
    });
    expect(await engineCall("task.log-append", { ...entry, id: "t2" })).toMatchObject({
      ok: false,
      error: { code: "not_found" },
    });
  });
});
