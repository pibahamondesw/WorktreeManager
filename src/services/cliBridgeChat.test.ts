import { beforeEach, describe, expect, it, vi } from "vitest";
import { AppState, DEFAULT_STATE } from "../types";
import { Operations } from "./operations";
import { dispatchCliBridge } from "./cliBridge";
import { onChatReattach } from "../embedded/chatReattach";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("./store", () => ({ persist: vi.fn().mockResolvedValue(undefined) }));
vi.mock("./agents", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./agents")>()),
  loadAgentCatalog: vi.fn().mockResolvedValue(
    ["claude", "codex"].map((id) => ({
      id,
      label: id,
      installed: true,
      capabilities: { headless: true },
    }))
  ),
}));

const state: AppState = {
  ...DEFAULT_STATE,
  tasks: [
    {
      id: "t1",
      workspaceId: "w1",
      branchName: "t1",
      agent: "claude",
      createdAt: "2026-01-01T00:00:00.000Z",
      members: [
        { repoId: "r1", repoName: "r1", localPath: "/repos/r1", path: "/wt/t1", branchName: "t1" },
      ],
    },
  ],
};
const operations = new Operations(
  () => state,
  vi.fn(),
  () => "cursor"
);

const session = (id: string, updatedAt: number, current = false) => ({
  id,
  title: id,
  updatedAt,
  current,
});
const longText = "x".repeat(250);
const responses: Record<string, (args: Record<string, unknown>) => unknown> = {
  chat_tabs: () => [
    { id: "main", agent: "claude", conversationId: "open" },
    { id: "tab-2", agent: "codex", conversationId: null },
  ],
  chat_sessions: ({ agent }) =>
    agent === "claude"
      ? { sessions: [session("open", 3, true)], canRename: true, canArchive: true }
      : { sessions: [session("old", 5)], canRename: false, canArchive: true },
  chat_user_messages: () => ({
    generation: 7,
    messages: [
      { id: "m1", text: longText, restoresCode: true },
      { id: "m2", text: "short", restoresCode: false },
    ],
  }),
  chat_rewind_preview: () => ({ token: "token", files: ["src/a.ts"] }),
};

let failing: Record<string, string>;
beforeEach(() => {
  vi.clearAllMocks();
  failing = {};
  invoke.mockImplementation((command, args = {}) =>
    command in failing
      ? Promise.reject(failing[command])
      : Promise.resolve(responses[command]?.(args))
  );
});

const call = (method: string, params: Record<string, unknown> = {}) =>
  dispatchCliBridge(operations, { id: "r1", version: 1, method, params: { id: "t1", ...params } });
const failure = (code: string, message?: string) => ({
  ok: false,
  error: { code, ...(message ? { message } : {}) },
});

describe("task conversations", () => {
  it("lists every agent's, newest first, with the tab holding each", async () => {
    expect(await call("task.conversations")).toMatchObject({
      ok: true,
      data: {
        conversations: [
          { id: "old", agent: "codex", tab: null, canRename: false, canArchive: true },
          { id: "open", agent: "claude", tab: "main", canRename: true, canArchive: false },
        ],
        errors: [],
      },
    });
  });

  it("lists them for a task no agent has opened, renaming one no tab holds", async () => {
    const unopened = { ...state.tasks[0], agent: undefined };
    const fresh = new Operations(
      () => ({ ...state, tasks: [unopened] }),
      vi.fn(),
      () => "cursor"
    );
    invoke.mockImplementation((command, args = {}) =>
      Promise.resolve(command === "chat_tabs" ? [] : responses[command]?.(args))
    );
    const { conversations } = await fresh.listTaskConversations("t1");
    expect(conversations.map(({ id, tab }) => [id, tab])).toEqual([
      ["old", null],
      ["open", null],
    ]);
    await fresh.renameTaskConversation("t1", "open", "New");
    expect(invoke).toHaveBeenLastCalledWith(
      "chat_session_rename",
      expect.objectContaining({ id: "open", tab: undefined })
    );
  });

  it("renames one through the tab holding it", async () => {
    const renamed = await call("task.conversation-rename", { conversation: "open", title: "New" });
    expect(renamed).toMatchObject({ ok: true, data: { conversationId: "open", title: "New" } });
    expect(invoke).toHaveBeenLastCalledWith("chat_session_rename", {
      taskId: "t1",
      agent: "claude",
      folders: ["/wt/t1"],
      id: "open",
      title: "New",
      tab: "main",
    });
    expect(
      await call("task.conversation-rename", { conversation: "old", title: "New" })
    ).toMatchObject(failure("invalid_params"));
  });

  it("archives only one that is not open", async () => {
    expect(await call("task.conversation-archive", { conversation: "old" })).toMatchObject({
      ok: true,
      data: { agent: "codex", archived: true },
    });
    expect(await call("task.conversation-archive", { conversation: "open" })).toMatchObject(
      failure("invalid_params")
    );
  });

  it("says which agent could not list its conversations when one is missing", async () => {
    failing.chat_sessions = "agent offline";
    const missing = await call("task.conversation-archive", { conversation: "old" });
    expect(missing).toMatchObject(failure("not_found"));
    expect(missing).toHaveProperty("error.message", expect.stringContaining("agent offline"));
  });
});

describe("rewinding a chat", () => {
  it("lists the messages it can go back to, shortened", async () => {
    expect(await call("task.messages")).toMatchObject({
      ok: true,
      data: {
        tab: "main",
        agent: "claude",
        messages: [
          { id: "m1", text: `${"x".repeat(200)}…`, restoresCode: true },
          { id: "m2", text: "short", restoresCode: false },
        ],
      },
    });
    expect(await call("task.messages", { tab: "tab-9" })).toMatchObject(failure("not_found"));
  });

  it("forks the conversation and reattaches the panes showing it", async () => {
    const reattach = vi.fn();
    const stop = onChatReattach(reattach);
    expect(await call("task.rewind", { message: "m1", action: "conversation" })).toMatchObject({
      ok: true,
      data: { applied: true },
    });
    stop();
    expect(reattach).toHaveBeenCalledWith("t1", "main");
    expect(invoke).toHaveBeenLastCalledWith("chat_history", {
      taskId: "t1",
      agent: "claude",
      generation: 7,
      itemId: "m1",
      action: "conversation",
      confirmation: undefined,
      tab: "main",
    });
  });

  it("only previews a code restore until it is confirmed", async () => {
    const reattach = vi.fn();
    const stop = onChatReattach(reattach);
    expect(await call("task.rewind", { message: "m1", action: "code" })).toMatchObject({
      ok: true,
      data: { applied: false, confirm: "token", files: ["src/a.ts"] },
    });
    expect(invoke.mock.calls.some(([command]) => command === "chat_history")).toBe(false);
    expect(
      await call("task.rewind", { message: "m1", action: "code", confirm: "token" })
    ).toMatchObject({ ok: true, data: { applied: true } });
    stop();
    expect(reattach).not.toHaveBeenCalled();
  });

  it("refuses unknown messages and actions and reports why the chat could not go back", async () => {
    expect(await call("task.rewind", { message: "m9", action: "both" })).toMatchObject(
      failure("not_found")
    );
    expect(await call("task.rewind", { message: "m1", action: "files" })).toMatchObject(
      failure("invalid_params")
    );
    failing.chat_history = "The agent is busy";
    expect(await call("task.rewind", { message: "m1", action: "conversation" })).toMatchObject(
      failure("chat_failed", "The agent is busy")
    );
  });
});
