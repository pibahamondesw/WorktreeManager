// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { useSlackEventsOff } from "./useSlackEventsOff";

const invoke = vi.hoisted(() => vi.fn());
const listeners = vi.hoisted(() => new Map<string, (event: { payload: unknown }) => void>());
const unlisten = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, handler: (event: { payload: unknown }) => void) => {
    listeners.set(name, handler);
    return Promise.resolve(unlisten);
  }),
}));

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
  listeners.clear();
});

const emit = (off: boolean) => act(() => listeners.get("slack-events-off")?.({ payload: off }));

it("starts from what the app knows and follows each change", async () => {
  invoke.mockResolvedValue(true);
  const { result, unmount } = renderHook(() => useSlackEventsOff());
  await waitFor(() => expect(result.current).toBe(true));
  expect(invoke).toHaveBeenCalledWith("slack_events_off");

  emit(false);
  expect(result.current).toBe(false);
  emit(true);
  expect(result.current).toBe(true);

  unmount();
  await waitFor(() => expect(unlisten).toHaveBeenCalled());
});

it("stays off the notice when the app cannot tell", async () => {
  invoke.mockRejectedValue(new Error("not running"));
  const { result } = renderHook(() => useSlackEventsOff());
  await waitFor(() => expect(invoke).toHaveBeenCalled());
  expect(result.current).toBe(false);
});
