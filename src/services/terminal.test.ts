import type { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke, channels } = vi.hoisted(() => {
  const channels: { onmessage?: (e: unknown) => void }[] = [];
  return { invoke: vi.fn<typeof tauriInvoke>(), channels };
});

vi.mock("@tauri-apps/api/core", () => ({
  invoke,
  Channel: class {
    onmessage?: (e: unknown) => void;
    id = channels.length + 7;
    constructor() {
      channels.push(this);
    }
  },
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

import {
  runTaskScript,
  terminalClose,
  terminalOpen,
  terminalWrite,
  terminalResize,
  terminalDetach,
} from "./terminal";

beforeEach(() => {
  invoke.mockReset();
  channels.length = 0;
});

it("reports registration separately from script completion", async () => {
  const run = { taskId: "t1", session: "start:api", script: "make start", cwd: "/repo", env: [] };
  const started = vi.fn();
  invoke.mockResolvedValue(0);
  const exit = runTaskScript(run, started);
  expect(invoke).toHaveBeenCalledWith("run_task_script", { ...run, onStarted: channels[0] });
  channels[0].onmessage?.(null);
  expect(started).toHaveBeenCalledOnce();
  expect(await exit).toBe(0);
  await runTaskScript(run);
  expect(invoke).toHaveBeenLastCalledWith("run_task_script", { ...run, onStarted: channels[1] });
});

describe("terminalOpen", () => {
  it.each(["claude", "codex"] as const)("passes %s and routes channel messages", async (agent) => {
    invoke.mockResolvedValue({ created: true, status: { kind: "running" }, replay: "" });
    const onEvent = vi.fn();
    const opened = await terminalOpen({
      taskId: "t1",
      agent,
      folders: ["/wt"],
      branchName: "feat/x",
      cols: 80,
      rows: 24,
      onEvent,
    });
    const [command, args] = invoke.mock.calls[0];
    expect(command).toBe("terminal_open");
    expect(args).toMatchObject({ taskId: "t1", agent, folders: ["/wt"], cols: 80 });
    expect(opened.attachment).toBe(7);
    channels[0].onmessage?.({ type: "data", data: "hi" });
    expect(onEvent).toHaveBeenCalledWith({ type: "data", data: "hi" });
  });
});

describe("terminalClose", () => {
  it("swallows rejections", async () => {
    invoke.mockRejectedValue("no terminal for task");
    await expect(terminalClose("t1")).resolves.toBeUndefined();
  });
});

describe("agent session isolation", () => {
  it("targets writes, resizes and detachments to the requested agent", async () => {
    invoke.mockResolvedValue(undefined);
    await terminalWrite("t1", "codex", "hello");
    await terminalResize("t1", "codex", 120, 40);
    await terminalDetach("t1", "claude", 7);
    expect(invoke.mock.calls).toEqual([
      ["terminal_write", { taskId: "t1", agent: "codex", data: "hello" }],
      ["terminal_resize", { taskId: "t1", agent: "codex", cols: 120, rows: 40 }],
      ["terminal_detach", { taskId: "t1", agent: "claude", attachment: 7 }],
    ]);
  });
});
