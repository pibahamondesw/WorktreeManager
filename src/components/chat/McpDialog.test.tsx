// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { openUrl } from "@tauri-apps/plugin-opener";
import { McpDialog } from "./McpDialog";
import { McpControls, McpServer } from "../../services/chat";

vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));

const server = (name: string, changes: Partial<McpServer> = {}): McpServer => ({
  name,
  status: "connected",
  error: null,
  source: "user",
  tools: 3,
  toggleable: true,
  ...changes,
});

const controls = (changes: Partial<McpControls> = {}): McpControls => ({
  servers: [
    server("linear"),
    server("docs", { status: "needsAuth", source: "claudeai", tools: 0 }),
    server("local", { status: "failed", error: "ECONNREFUSED", tools: 0 }),
    server("paused", { status: "disabled", tools: 0 }),
    server("plugin", { toggleable: false, tools: 1, source: null }),
  ],
  loading: false,
  error: null,
  signIn: null,
  reconnectsAll: false,
  ...changes,
});

afterEach(() => {
  cleanup();
  vi.mocked(openUrl).mockReset();
});

const section = (name: string) => screen.getByRole("region", { name: `${name} MCP server` });

it("lists servers with the actions each status allows", async () => {
  const onConfigure = vi.fn().mockResolvedValue(undefined);
  render(
    <McpDialog agentLabel="Claude" mcp={controls()} onConfigure={onConfigure} onClose={vi.fn()} />
  );
  expect(onConfigure).toHaveBeenCalledExactlyOnceWith({ kind: "mcp" });
  expect(screen.getByRole("dialog", { name: "Claude MCP servers" })).toBeVisible();
  expect(within(section("linear")).getByText("Connected · 3 tools · user")).toBeVisible();
  expect(within(section("plugin")).getByText("Connected · 1 tool")).toBeVisible();
  expect(within(section("local")).getByText("ECONNREFUSED")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Reconnect all" })).not.toBeInTheDocument();
  const buttons = (name: string) =>
    within(section(name))
      .queryAllByRole("button")
      .map((button) => button.textContent);
  expect(buttons("linear")).toEqual(["Disable"]);
  expect(buttons("docs")).toEqual(["Sign in", "Disable"]);
  expect(buttons("local")).toEqual(["Reconnect", "Disable"]);
  expect(buttons("paused")).toEqual(["Enable"]);
  expect(buttons("plugin")).toEqual([]);
  fireEvent.click(within(section("local")).getByRole("button", { name: "Reconnect" }));
  await waitFor(() =>
    expect(onConfigure).toHaveBeenLastCalledWith({
      kind: "mcpServer",
      value: { server: "local", action: "reconnect" },
    })
  );
  fireEvent.click(within(section("paused")).getByRole("button", { name: "Enable" }));
  await waitFor(() =>
    expect(onConfigure).toHaveBeenLastCalledWith({
      kind: "mcpServer",
      value: { server: "paused", action: "enable" },
    })
  );
});

it("reconnects every server at once when the agent can only do that", async () => {
  const onConfigure = vi.fn().mockResolvedValue(undefined);
  render(
    <McpDialog
      agentLabel="Codex"
      mcp={controls({ reconnectsAll: true })}
      onConfigure={onConfigure}
      onClose={vi.fn()}
    />
  );
  expect(within(section("local")).queryByRole("button", { name: "Reconnect" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Reconnect all" }));
  await waitFor(() => expect(onConfigure).toHaveBeenLastCalledWith({ kind: "mcpReconnectAll" }));
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  await waitFor(() => expect(onConfigure).toHaveBeenLastCalledWith({ kind: "mcp" }));
});

it("opens a sign-in page once and offers to open it again", async () => {
  vi.mocked(openUrl).mockResolvedValue(undefined);
  const onConfigure = vi.fn().mockResolvedValue(undefined);
  const url = "https://auth.example/start";
  const { rerender } = render(
    <McpDialog
      agentLabel="Claude"
      mcp={controls({ signIn: { server: "docs", url: "" } })}
      onConfigure={onConfigure}
      onClose={vi.fn()}
    />
  );
  expect(screen.getByText("Opening the sign-in page for docs…")).toBeVisible();
  expect(openUrl).not.toHaveBeenCalled();
  const signingIn = controls({ signIn: { server: "docs", url } });
  rerender(
    <McpDialog agentLabel="Claude" mcp={signingIn} onConfigure={onConfigure} onClose={vi.fn()} />
  );
  await waitFor(() => expect(openUrl).toHaveBeenCalledExactlyOnceWith(url));
  rerender(
    <McpDialog
      agentLabel="Claude"
      mcp={{ ...signingIn }}
      onConfigure={onConfigure}
      onClose={vi.fn()}
    />
  );
  expect(openUrl).toHaveBeenCalledOnce();
  expect(
    screen.getByText("Finish signing in to docs in your browser, then refresh.")
  ).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Open sign-in page" }));
  expect(openUrl).toHaveBeenCalledTimes(2);
});

it("does not reopen a sign-in page left from before the dialog opened", () => {
  render(
    <McpDialog
      agentLabel="Claude"
      mcp={controls({ signIn: { server: "docs", url: "https://auth.example" } })}
      onConfigure={vi.fn().mockResolvedValue(undefined)}
      onClose={vi.fn()}
    />
  );
  expect(screen.getByRole("button", { name: "Open sign-in page" })).toBeVisible();
  expect(openUrl).not.toHaveBeenCalled();
});

it("never opens a sign-in link that is not a web page", () => {
  const { rerender } = render(
    <McpDialog
      agentLabel="Claude"
      mcp={controls({ signIn: { server: "docs", url: "" } })}
      onConfigure={vi.fn().mockResolvedValue(undefined)}
      onClose={vi.fn()}
    />
  );
  rerender(
    <McpDialog
      agentLabel="Claude"
      mcp={controls({ signIn: { server: "docs", url: "file:///etc/passwd" } })}
      onConfigure={vi.fn().mockResolvedValue(undefined)}
      onClose={vi.fn()}
    />
  );
  expect(openUrl).not.toHaveBeenCalled();
  expect(screen.queryByRole("button", { name: "Open sign-in page" })).toBeNull();
});

it("shows opener, provider and request errors", async () => {
  vi.mocked(openUrl).mockRejectedValue("blocked");
  const onConfigure = vi
    .fn()
    .mockResolvedValueOnce(undefined)
    .mockRejectedValueOnce("Claude is busy");
  const { rerender } = render(
    <McpDialog
      agentLabel="Claude"
      mcp={controls({ signIn: { server: "docs", url: "" } })}
      onConfigure={onConfigure}
      onClose={vi.fn()}
    />
  );
  rerender(
    <McpDialog
      agentLabel="Claude"
      mcp={controls({ signIn: { server: "docs", url: "https://auth.example" } })}
      onConfigure={onConfigure}
      onClose={vi.fn()}
    />
  );
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "Could not open the sign-in page: blocked"
  );
  fireEvent.click(within(section("linear")).getByRole("button", { name: "Disable" }));
  await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("Claude is busy"));
  rerender(
    <McpDialog
      agentLabel="Claude"
      mcp={controls({ servers: [], error: "Server not found" })}
      onConfigure={onConfigure}
      onClose={vi.fn()}
    />
  );
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("Server not found"));
});

it("shows loading and empty states, and a failed first load", async () => {
  const { rerender } = render(
    <McpDialog
      agentLabel="Codex"
      mcp={undefined}
      onConfigure={vi.fn().mockRejectedValue("not ready")}
      onClose={vi.fn()}
    />
  );
  expect(await screen.findByRole("alert")).toHaveTextContent("not ready");
  rerender(
    <McpDialog
      agentLabel="Codex"
      mcp={controls({ servers: [], loading: true })}
      onConfigure={vi.fn().mockResolvedValue(undefined)}
      onClose={vi.fn()}
    />
  );
  expect(screen.getByRole("status")).toHaveTextContent("Loading MCP servers…");
  cleanup();
  render(
    <McpDialog
      agentLabel="Codex"
      mcp={controls({ servers: [] })}
      onConfigure={vi.fn().mockResolvedValue(undefined)}
      onClose={vi.fn()}
    />
  );
  await waitFor(() => expect(screen.getByText("No MCP servers configured.")).toBeVisible());
});
