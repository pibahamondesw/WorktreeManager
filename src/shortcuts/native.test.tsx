// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, renderHook, waitFor } from "@testing-library/react";
import { WorktreeListToast } from "../components/worktree/WorktreeListToast";
import { invoke } from "@tauri-apps/api/core";
import {
  isShortcutCaptureActive,
  nativeBindings,
  setShortcutCapture,
  syncNativeShortcuts,
  useShortcutActions,
} from "./runtime";
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
beforeEach(() => {
  Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
  vi.mocked(invoke).mockResolvedValue(undefined);
});
afterEach(async () => {
  cleanup();
  await setShortcutCapture(false);
  Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
  vi.resetAllMocks();
});
it("serializes capture, menu updates and restoration", async () => {
  const suspend = setShortcutCapture(true);
  const update = syncNativeShortcuts({ "native.back": [] });
  const restore = setShortcutCapture(false);
  await Promise.all([suspend, update, restore]);
  expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).toEqual([
    "set_shortcut_capture",
    "set_shortcut_menu",
    "set_shortcut_capture",
  ]);
  expect(invoke).toHaveBeenLastCalledWith("set_shortcut_capture", { active: false });
  expect(isShortcutCaptureActive()).toBe(false);
});
it("releases DOM capture on native suspension failure and permits retry", async () => {
  vi.mocked(invoke).mockRejectedValueOnce(new Error("menu unavailable"));
  await expect(setShortcutCapture(true)).rejects.toThrow("menu unavailable");
  expect(isShortcutCaptureActive()).toBe(false);
  await setShortcutCapture(true);
  expect(isShortcutCaptureActive()).toBe(true);
});
it("does not execute a native accelerator again through the DOM", () => {
  const back = vi.fn();
  renderHook(() => useShortcutActions({ "native.back": { handler: back } }));
  fireEvent.keyDown(window, { key: "[", metaKey: true });
  expect(back).not.toHaveBeenCalled();
});

it("registers Cmd+K as native app search for embedded-editor focus and follows rebinding", async () => {
  await syncNativeShortcuts({});
  const configured = nativeBindings({});
  expect(invoke).toHaveBeenCalledWith("set_shortcut_menu", { bindings: configured });
  const searchBinding = configured.find((binding) => binding.id === "app.search.0");
  expect(searchBinding).toMatchObject({ action: "search", key: "k", modifiers: ["meta"] });
  expect(searchBinding?.contexts).toContain("task");
  const rebound = nativeBindings({ "app.search": [{ key: "y", modifiers: ["meta"] }] });
  expect(rebound.find((binding) => binding.id === "app.search.0")?.key).toBe("y");
  expect(rebound.some((binding) => binding.action === "search" && binding.key === "k")).toBe(false);
  const search = vi.fn();
  renderHook(() => useShortcutActions({ "app.search": { handler: search } }));
  fireEvent.keyDown(window, { key: "k", metaKey: true });
  expect(search).not.toHaveBeenCalled();
});

it.each([
  ["app.history.back", "history-back", "ArrowLeft"],
  ["app.history.forward", "history-forward", "ArrowRight"],
  ["app.history.recent", "history-recent", "y"],
])("routes %s through its native accelerator only", (id, action, key) => {
  const handler = vi.fn();
  renderHook(() => useShortcutActions({ [id]: { handler } }));
  expect(nativeBindings({}).find((binding) => binding.id === id + ".0")).toMatchObject({
    action,
    key,
    modifiers: ["meta"],
    inText: false,
  });
  fireEvent.keyDown(window, { key, metaKey: true });
  expect(handler).not.toHaveBeenCalled();
  expect(nativeBindings({ [id]: [] }).some((binding) => binding.action === action)).toBe(false);
});

it.each([
  ["app.attention.next", "attention-next", ".", "l", ["meta", "alt"]],
  ["app.attention.previous", "attention-previous", ",", "l", ["meta", "alt", "shift"]],
])(
  "routes %s natively, also from text fields",
  (id, action, key, alternativeKey, alternativeModifiers) => {
    const values = nativeBindings({}).filter((binding) => binding.action === action);
    expect(values).toContainEqual(
      expect.objectContaining({ key, modifiers: ["meta", "shift"], inText: true })
    );
    expect(values).toContainEqual(
      expect.objectContaining({ key: alternativeKey, modifiers: alternativeModifiers })
    );
    expect(values.every((binding) => binding.id.startsWith(id))).toBe(true);
  }
);

it.each([
  ["app.attention.next", ">"],
  ["app.attention.previous", "<"],
])("handles %s on the web for the %s key, which native menus cannot bind", (id, key) => {
  const handler = vi.fn();
  renderHook(() => useShortcutActions({ [id]: { handler } }));
  expect(nativeBindings({}).some((binding) => binding.key === key)).toBe(false);
  fireEvent.keyDown(window, { key, metaKey: true, shiftKey: key === ">" });
  expect(handler).toHaveBeenCalledOnce();
});

it("updates native editing state when entering and leaving a text field", async () => {
  renderHook(() => useShortcutActions({}));
  const input = document.createElement("input");
  document.body.appendChild(input);
  input.focus();
  await waitFor(() =>
    expect(invoke).toHaveBeenLastCalledWith("set_shortcut_context", {
      context: "list",
      editing: true,
      webHandlesUndo: false,
    })
  );
  input.blur();
  await waitFor(() =>
    expect(invoke).toHaveBeenLastCalledWith("set_shortcut_context", {
      context: "list",
      editing: false,
      webHandlesUndo: false,
    })
  );
  input.remove();
});

it("takes undo from the native menu only while the web offers it outside text fields", async () => {
  const lastUndoHandling = () =>
    vi
      .mocked(invoke)
      .mock.calls.filter(([command]) => command === "set_shortcut_context")
      .map(([, args]) => (args as { webHandlesUndo: boolean }).webHandlesUndo)
      .at(-1);
  renderHook(() => useShortcutActions({}));
  const toast = render(<WorktreeListToast toast={{ message: "Pinned" }} />);
  await waitFor(() => expect(lastUndoHandling()).toBe(false));
  toast.rerender(
    <WorktreeListToast
      toast={{ message: "Pinned", action: { label: "Undo", run: () => undefined } }}
    />
  );
  await waitFor(() => expect(lastUndoHandling()).toBe(true));
  const input = document.body.appendChild(document.createElement("input"));
  input.focus();
  await waitFor(() => expect(lastUndoHandling()).toBe(false));
  input.remove();
  await waitFor(() => expect(lastUndoHandling()).toBe(true));
  const dialog = render(<div role="dialog" />);
  await waitFor(() => expect(lastUndoHandling()).toBe(false));
  dialog.unmount();
  await waitFor(() => expect(lastUndoHandling()).toBe(true));
  toast.unmount();
  await waitFor(() => expect(lastUndoHandling()).toBe(false));
});
