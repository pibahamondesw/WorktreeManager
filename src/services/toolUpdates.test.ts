import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  knownAgentUpdate,
  pendingAgentUpdate,
  prefetchAgentUpdates,
  resetAgentUpdatesForTests,
  updateTool,
} from "./toolUpdates";
import { AGENT_CATALOG } from "./agents.fixture";

const mocks = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));

const outdated = {
  name: "claude",
  installed: "2.1.0",
  latest: "2.2.0",
  command: "claude update",
  available: true,
};

beforeEach(() => {
  mocks.invoke.mockReset();
  resetAgentUpdatesForTests();
});

describe("tool updates", () => {
  it("shares one update run between concurrent requests", async () => {
    mocks.invoke.mockResolvedValue({ ...outdated, available: false });
    await Promise.all([updateTool("claude"), updateTool("claude")]);
    expect(mocks.invoke).toHaveBeenCalledOnce();
  });

  it("stops offering an agent update once the agent is updated elsewhere", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      command === "tool_updates_check"
        ? Promise.resolve([outdated])
        : Promise.resolve({ ...outdated, available: false })
    );
    expect(await pendingAgentUpdate("claude")).toEqual(outdated);
    await updateTool("claude");
    expect(await pendingAgentUpdate("claude")).toBeNull();
  });

  it("checks the installed chat agents ahead of their chats", async () => {
    mocks.invoke.mockResolvedValue([]);
    prefetchAgentUpdates([...AGENT_CATALOG, { ...AGENT_CATALOG[0], id: "gone", installed: false }]);
    await vi.waitFor(() => expect(knownAgentUpdate("codex")).toBeNull());
    expect(mocks.invoke.mock.calls).toEqual([
      ["tool_updates_check", { clis: ["claude"] }],
      ["tool_updates_check", { clis: ["codex"] }],
    ]);
  });
});
