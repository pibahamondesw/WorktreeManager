// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { AgentUpdateGate } from "./AgentUpdateGate";
import { resetAgentUpdatesForTests, ToolUpdate } from "../../services/toolUpdates";

const mocks = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));

beforeEach(() => {
  mocks.invoke.mockReset();
  resetAgentUpdatesForTests();
});
afterEach(cleanup);

const outdated: ToolUpdate = {
  name: "codex",
  installed: "0.171.0",
  latest: "0.174.0",
  command: "brew upgrade --cask codex",
  available: true,
};

const gate = (running = false) => (
  <AgentUpdateGate agent="codex" label="Codex" running={running}>
    <p>chat started</p>
  </AgentUpdateGate>
);

function backend(updateResult: () => Promise<unknown>) {
  mocks.invoke.mockImplementation((command: string) =>
    command === "tool_updates_check" ? Promise.resolve([outdated]) : updateResult()
  );
}

describe("AgentUpdateGate", () => {
  it("starts the chat right away when the agent is up to date", async () => {
    mocks.invoke.mockResolvedValue([{ ...outdated, available: false }]);
    render(gate());
    expect(screen.getByText("Checking for Codex updates…")).toBeInTheDocument();
    expect(await screen.findByText("chat started")).toBeInTheDocument();
  });

  it("starts the chat when the check fails", async () => {
    mocks.invoke.mockRejectedValue("offline");
    render(gate());
    expect(await screen.findByText("chat started")).toBeInTheDocument();
  });

  it("updates before starting the chat and does not offer again", async () => {
    backend(() => Promise.resolve({ ...outdated, installed: "0.174.0", available: false }));
    render(gate());
    expect(await screen.findByText("Codex 0.174.0 is available")).toBeInTheDocument();
    expect(screen.queryByText("chat started")).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Update Codex" }));
    expect(await screen.findByText("chat started")).toBeInTheDocument();
    expect(mocks.invoke).toHaveBeenCalledWith("tool_update", { name: "codex" });

    cleanup();
    render(gate());
    expect(screen.getByText("chat started")).toBeInTheDocument();
  });

  it("starts the chat without updating when declined", async () => {
    backend(() => Promise.reject("unused"));
    render(gate());
    fireEvent.click(await screen.findByRole("button", { name: "Not now" }));
    expect(screen.getByText("chat started")).toBeInTheDocument();
    expect(mocks.invoke).not.toHaveBeenCalledWith("tool_update", expect.anything());
  });

  it("shows a chat that is already running without waiting on the offer", async () => {
    backend(() => Promise.reject("unused"));
    const { rerender } = render(gate());
    await screen.findByText("Codex 0.174.0 is available");
    rerender(gate(true));
    expect(screen.getByText("chat started")).toBeInTheDocument();
    rerender(gate(false));
    expect(screen.getByText("chat started")).toBeInTheDocument();
  });

  it("lets the chat start after a failed update", async () => {
    backend(() => Promise.reject("brew: permission denied"));
    render(gate());
    fireEvent.click(await screen.findByRole("button", { name: "Update Codex" }));
    expect(await screen.findByText("brew: permission denied")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Continue without updating" }));
    expect(screen.getByText("chat started")).toBeInTheDocument();
  });
});
