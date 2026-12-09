// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { useNavigationHistory } from "./useNavigationHistory";
import { NavigationEntry } from "../navigation/history";
import type { persist } from "../services/store";
import { Task } from "../types";

const mocks = vi.hoisted(() => ({
  loadNavigationHistory: vi.fn(),
  persist: vi.fn<typeof persist>(),
}));

vi.mock("../services/store", () => ({
  loadNavigationHistory: mocks.loadNavigationHistory,
  persist: mocks.persist,
}));

const task = (id: string, workspaceId: string): Task => ({
  id,
  workspaceId,
  branchName: id,
  members: [],
  createdAt: "2026-09-06T00:00:00.000Z",
});

beforeEach(() => {
  mocks.loadNavigationHistory.mockReset().mockResolvedValue([]);
  mocks.persist.mockReset().mockResolvedValue(undefined);
});
afterEach(cleanup);

function setup(isNavigable: (e: NavigationEntry) => boolean = () => true) {
  const onNavigate = vi.fn();
  const hook = renderHook(() => useNavigationHistory({ isNavigable, onNavigate }));
  return { ...hook, onNavigate };
}

describe("useNavigationHistory", () => {
  it("records visits, persists them and walks back and forward without re-recording", async () => {
    const { result, onNavigate } = setup();
    await waitFor(() => expect(mocks.loadNavigationHistory).toHaveBeenCalled());

    act(() => result.current.recordWorkspaceVisit("w1"));
    act(() => result.current.recordTaskVisit(task("t1", "w1")));
    act(() => result.current.recordWorkspaceVisit("w2"));

    expect(result.current.entries.map((e) => e.kind)).toEqual(["workspace", "task", "workspace"]);
    expect(mocks.persist).toHaveBeenLastCalledWith([["navigationHistory", result.current.entries]]);
    expect(result.current.canGoBack).toBe(true);
    expect(result.current.canGoForward).toBe(false);

    act(() => result.current.back());
    expect(onNavigate).toHaveBeenLastCalledWith(
      expect.objectContaining({ kind: "task", taskId: "t1" })
    );
    expect(result.current.canGoForward).toBe(true);

    act(() => result.current.back());
    expect(onNavigate).toHaveBeenLastCalledWith(expect.objectContaining({ workspaceId: "w1" }));
    expect(result.current.canGoBack).toBe(false);

    act(() => result.current.forward());
    expect(onNavigate).toHaveBeenLastCalledWith(
      expect.objectContaining({ kind: "task", taskId: "t1" })
    );
    expect(result.current.entries).toHaveLength(3);
    expect(mocks.persist).toHaveBeenCalledTimes(3);
  });

  it("truncates the session stack when visiting after going back but keeps the persisted log", async () => {
    const { result } = setup();
    await waitFor(() => expect(mocks.loadNavigationHistory).toHaveBeenCalled());

    act(() => result.current.recordWorkspaceVisit("w1"));
    act(() => result.current.recordWorkspaceVisit("w2"));
    act(() => result.current.back());
    act(() => result.current.recordWorkspaceVisit("w3"));

    expect(result.current.entries.map((e) => e.workspaceId)).toEqual(["w1", "w3"]);
    expect(result.current.canGoForward).toBe(false);
    const persisted = mocks.persist.mock.lastCall?.[0][0][1] as NavigationEntry[];
    expect(persisted.map((e) => e.workspaceId)).toEqual(["w1", "w2", "w3"]);
  });

  it("records returning from a task without retaining a duplicate initial workspace", async () => {
    const { result, onNavigate } = setup();
    await waitFor(() => expect(mocks.loadNavigationHistory).toHaveBeenCalled());

    act(() => result.current.recordWorkspaceVisit("w1"));
    act(() => result.current.recordTaskVisit(task("t1", "w1")));
    act(() => result.current.recordWorkspaceVisit("w1"));

    expect(result.current.entries.map((entry) => entry.kind)).toEqual(["task", "workspace"]);
    act(() => result.current.back());
    expect(onNavigate).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ kind: "task", taskId: "t1" })
    );
    expect(result.current.canGoBack).toBe(false);
    const persisted = mocks.persist.mock.lastCall?.[0][0][1] as NavigationEntry[];
    expect(persisted.map((entry) => entry.kind)).toEqual(["workspace", "task", "workspace"]);
  });

  it("seeds the session with the previous session's last visit only", async () => {
    mocks.loadNavigationHistory.mockResolvedValue([
      { kind: "workspace", workspaceId: "w1", at: "2026-09-05T00:00:00.000Z" },
      { kind: "workspace", workspaceId: "w2", at: "2026-09-06T00:00:00.000Z" },
    ]);
    const { result, onNavigate } = setup();
    await waitFor(() => expect(result.current.entries).toHaveLength(1));
    expect(result.current.canGoBack).toBe(false);

    act(() => result.current.recordWorkspaceVisit("w3"));
    act(() => result.current.back());
    expect(onNavigate).toHaveBeenCalledWith(expect.objectContaining({ workspaceId: "w2" }));
    expect(result.current.canGoBack).toBe(false);

    const persisted = mocks.persist.mock.lastCall?.[0][0][1] as NavigationEntry[];
    expect(persisted.map((e) => e.workspaceId)).toEqual(["w1", "w2", "w3"]);
  });

  it("exposes the persisted visits of earlier sessions followed by the new ones", async () => {
    mocks.loadNavigationHistory.mockResolvedValue([
      { kind: "task", taskId: "t1", workspaceId: "w1", at: "2026-09-05T00:00:00.000Z" },
      { kind: "workspace", workspaceId: "w1", at: "2026-09-06T00:00:00.000Z" },
    ]);
    const { result } = setup();
    await waitFor(() => expect(result.current.visits).toHaveLength(2));

    act(() => result.current.recordTaskVisit(task("t2", "w1")));

    expect(result.current.visits.map((e) => (e.kind === "task" ? e.taskId : e.kind))).toEqual([
      "t1",
      "workspace",
      "t2",
    ]);
  });

  it("merges a visit recorded before the store loaded without duplicating the seed", async () => {
    let resolveLoad: (v: NavigationEntry[]) => void = () => undefined;
    mocks.loadNavigationHistory.mockReturnValue(new Promise((r) => (resolveLoad = r)));
    const { result } = setup();

    act(() => result.current.recordWorkspaceVisit("w2"));
    await act(async () => {
      resolveLoad([{ kind: "workspace", workspaceId: "w2", at: "2026-09-05T00:00:00.000Z" }]);
    });

    expect(result.current.entries).toHaveLength(1);
    expect(result.current.canGoBack).toBe(false);
  });

  it("skips entries that no longer resolve", async () => {
    const { result, onNavigate } = setup((e) => e.kind !== "task");
    await waitFor(() => expect(mocks.loadNavigationHistory).toHaveBeenCalled());

    act(() => result.current.recordWorkspaceVisit("w1"));
    act(() => result.current.recordTaskVisit(task("gone", "w1")));
    act(() => result.current.recordWorkspaceVisit("w2"));

    act(() => result.current.back());
    expect(onNavigate).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ workspaceId: "w1" })
    );
  });

  it("lists the locations in each direction and jumps to one without re-recording", async () => {
    const { result, onNavigate } = setup((e) => e.kind !== "task" || e.taskId !== "gone");
    await waitFor(() => expect(mocks.loadNavigationHistory).toHaveBeenCalled());

    act(() => result.current.recordWorkspaceVisit("w1"));
    act(() => result.current.recordTaskVisit(task("gone", "w1")));
    act(() => result.current.recordTaskVisit(task("t1", "w1")));
    act(() => result.current.recordWorkspaceVisit("w2"));

    const back = result.current.toward(-1);
    expect(back.map(({ index }) => index)).toEqual([2, 0]);
    expect(result.current.toward(1)).toEqual([]);

    act(() => result.current.jumpTo(0, back[1].entry));
    expect(onNavigate).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ workspaceId: "w1" })
    );
    expect(result.current.toward(1).map(({ index }) => index)).toEqual([2, 3]);
    expect(mocks.persist).toHaveBeenCalledTimes(4);

    act(() => result.current.jumpTo(1, result.current.entries[1]));
    act(() => result.current.jumpTo(9, back[0].entry));
    expect(onNavigate).toHaveBeenCalledOnce();
  });

  it("ignores a jump whose entry moved after a new visit reshaped the stack", async () => {
    const { result, onNavigate } = setup();
    await waitFor(() => expect(mocks.loadNavigationHistory).toHaveBeenCalled());

    act(() => result.current.recordWorkspaceVisit("w1"));
    act(() => result.current.recordWorkspaceVisit("w2"));
    act(() => result.current.recordWorkspaceVisit("w3"));
    act(() => result.current.back());
    act(() => result.current.back());
    const [next] = result.current.toward(1);
    onNavigate.mockClear();

    act(() => result.current.recordWorkspaceVisit("w4"));
    act(() => result.current.jumpTo(next.index, next.entry));

    expect(onNavigate).not.toHaveBeenCalled();
  });

  it("does nothing when there is nowhere to go", async () => {
    const { result, onNavigate } = setup();
    await waitFor(() => expect(mocks.loadNavigationHistory).toHaveBeenCalled());
    act(() => result.current.back());
    act(() => result.current.forward());
    expect(onNavigate).not.toHaveBeenCalled();
  });
});
