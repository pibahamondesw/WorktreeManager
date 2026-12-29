// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";

const mocks = vi.hoisted(() => ({
  type: undefined as unknown as (data: string) => void,
  terminalWrite: vi.fn<(taskId: string, session: string, data: string) => Promise<void>>(),
  connect: vi.fn(),
}));

vi.mock("@xterm/xterm", () => ({
  Terminal: vi.fn(function () {
    return {
      open: vi.fn(),
      write: vi.fn(),
      focus: vi.fn(),
      dispose: vi.fn(),
      loadAddon: vi.fn(),
      onData: (listener: (data: string) => void) => {
        mocks.type = listener;
        return { dispose: vi.fn() };
      },
      onSelectionChange: () => ({ dispose: vi.fn() }),
      options: {},
      cols: 80,
      rows: 24,
    };
  }),
}));
vi.mock("@xterm/addon-fit", () => ({
  FitAddon: vi.fn(function () {
    return { fit: vi.fn() };
  }),
}));
vi.mock("@xterm/xterm/css/xterm.css", () => ({}));
vi.mock("../components/terminal/webglRenderer", () => ({ loadWebglRenderer: vi.fn() }));
vi.mock("./useFileDrop", () => ({ useFileDrop: vi.fn() }));
vi.mock("../observeResize", () => ({ observeResize: () => vi.fn() }));
vi.mock("../services/terminal", () => ({
  terminalOpen: mocks.connect,
  terminalAttach: mocks.connect,
  terminalDetach: vi.fn(),
  terminalResize: vi.fn(),
  terminalWrite: mocks.terminalWrite,
}));

import { TerminalPane } from "../components/terminal/TerminalPane";
import { ScriptOutput } from "../components/task/ScriptOutput";

const UNSENT = "Input not sent: a terminal can hold up to 4 MB of unread input";

beforeEach(() => {
  mocks.connect.mockResolvedValue({
    created: true,
    status: { kind: "running" },
    replay: "",
    attachment: 1,
  });
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

const agentTerminal = <TerminalPane taskId="t1" agent="codex" folders={["/api"]} branchName="b" />;
const scriptTerminal = <ScriptOutput taskId="t1" session="setup:api" running generation={1} />;

it.each([
  ["an agent terminal", agentTerminal],
  ["a script terminal", scriptTerminal],
])("%s says when input was not sent until the next one is", async (_name, terminal) => {
  render(terminal);
  await waitFor(() => expect(mocks.connect).toHaveBeenCalled());
  mocks.terminalWrite.mockRejectedValueOnce(UNSENT).mockResolvedValueOnce();

  act(() => mocks.type("long paste"));
  expect(await screen.findByRole("alert")).toHaveTextContent(UNSENT);

  act(() => mocks.type("a"));
  await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
});

it("does not report input typed before the terminal connected", async () => {
  const session = { created: true, status: { kind: "running" }, replay: "", attachment: 1 };
  let connected: (opened: typeof session) => void = () => undefined;
  mocks.connect.mockReturnValueOnce(new Promise((resolve) => (connected = resolve)));
  mocks.terminalWrite.mockRejectedValueOnce("no terminal for task");
  const onStatusChange = vi.fn();
  render(
    <TerminalPane
      taskId="t1"
      agent="codex"
      folders={["/api"]}
      branchName="b"
      onStatusChange={onStatusChange}
    />
  );

  await act(async () => mocks.type("a"));
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();

  await act(async () => connected(session));
  expect(onStatusChange).toHaveBeenLastCalledWith({ kind: "running" });
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});
