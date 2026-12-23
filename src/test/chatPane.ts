import { afterEach, beforeAll, beforeEach, expect, vi } from "vitest";
import { act, cleanup, screen, waitFor } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { EditorView } from "@codemirror/view";
import { loadAgentCatalog } from "../services/agents";
import { AGENT_CATALOG } from "../services/agents.fixture";

// Sets up the native mocks of ChatPane tests: import it before the components they apply to.
const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  catalog: [] as unknown[],
  channels: [] as { onmessage?: (m: unknown) => void }[],
  dropHandlers: new Set<(event: { payload: unknown }) => void>(),
  markdownRenders: [] as unknown[],
  windows: false,
  openUrl: vi.fn(),
}));

vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: mocks.openUrl }));

vi.mock("react-markdown", async (importOriginal) => {
  const { createElement } = await import("react");
  const actual = await importOriginal<typeof import("react-markdown")>();
  return {
    ...actual,
    default: (props: Parameters<typeof actual.default>[0]) => {
      mocks.markdownRenders.push(props.children);
      return createElement(actual.default, props);
    },
  };
});

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (command: string, args?: unknown) =>
    command === "agents_catalog"
      ? Promise.resolve(mocks.catalog)
      : (mocks.invoke(command, args) as Promise<unknown>),
  Channel: class {
    onmessage?: (m: unknown) => void;
    constructor() {
      mocks.channels.push(this);
    }
  },
}));
vi.mock("../platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../platform")>()),
  get IS_WINDOWS() {
    return mocks.windows;
  },
}));
vi.mock("../observeResize", () => import("./fakeObserveResize"));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn().mockResolvedValue(() => undefined) }));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({
    onDragDropEvent: (handler: (event: { payload: unknown }) => void) => {
      mocks.dropHandlers.add(handler);
      return Promise.resolve(() => mocks.dropHandlers.delete(handler));
    },
  }),
}));

export const dropFiles = async (paths: string[], position = { x: 0, y: 0 }) => {
  const box = screen.getByRole("textbox");
  await waitFor(() => expect(box).toHaveAttribute("contenteditable", "true"));
  document.elementFromPoint = (x: number, y: number) => (x === 0 && y === 0 ? box : document.body);
  await act(() => {
    for (const handler of mocks.dropHandlers) {
      handler({ payload: { type: "enter", paths, position } });
      handler({ payload: { type: "drop", paths, position } });
    }
  });
};

const editorOf = (box: HTMLElement) => EditorView.findFromDOM(box)!;
export const composerText = (box: HTMLElement) => editorOf(box).state.doc.toString();
export const chips = (box: HTMLElement) =>
  [...box.querySelectorAll("[data-reference]")].map((chip) => chip.textContent);
export const typeInto = (box: HTMLElement, value: string) =>
  act(() =>
    editorOf(box).dispatch({
      changes: { from: 0, to: editorOf(box).state.doc.length, insert: value },
      selection: { anchor: value.length },
    })
  );

export const snapshot = (overrides = {}) => ({
  generation: 3,
  status: { kind: "idle" },
  items: [
    { id: "u", kind: "user", text: "Fix the bug" },
    { id: "a", kind: "assistant", text: "Done with **care**" },
    {
      id: "f",
      kind: "fileChange",
      text: "/wt/a/x.ts",
      title: "Edited 1 file",
      detail: "--- /wt/a/x.ts\n+added\n-removed",
      status: "completed",
    },
  ],
  pending: [],
  controls: {
    models: [
      { id: "opus", label: "Opus", efforts: ["low", "high"], images: true },
      { id: "haiku", label: "Haiku", efforts: [], images: false },
    ],
    model: "opus",
    effort: "high",
    modes: [
      { id: "default", label: "Ask before edits", description: "" },
      { id: "plan", label: "Plan", description: "" },
    ],
    mode: "default",
    commands: [
      { name: "model", description: "Choose the model", action: { kind: "model" } },
      { name: "plan", description: "Plan first", action: { kind: "mode", mode: "plan" } },
      {
        name: "review",
        description: "Review changes",
        action: { kind: "insert", text: "/review " },
      },
      { name: "status", description: "Show plan usage", action: { kind: "status" } },
      { name: "hooks", description: "Review hooks", action: { kind: "hooks" } },
      { name: "mcp", description: "Manage MCP servers", action: { kind: "mcp" } },
    ],
    todos: [
      { text: "Read the code", status: "completed" },
      { text: "Write the fix", status: "inProgress" },
    ],
    context: { used: 50, max: 200 },
    usage: null,
  },
  ...overrides,
});

export const emit = (generation: number, event: unknown) =>
  act(() => mocks.channels.at(-1)!.onmessage?.({ generation, events: [event] }));

beforeAll(async () => {
  mocks.catalog = AGENT_CATALOG;
  await loadAgentCatalog();
});

beforeEach(() => {
  mocks.catalog = AGENT_CATALOG;
  mocks.channels.length = 0;
  mocks.invoke.mockReset().mockImplementation((command: string) => {
    if (command === "chat_open") return Promise.resolve(snapshot());
    return Promise.resolve(undefined);
  });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

export { mocks };
