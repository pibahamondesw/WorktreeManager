// @vitest-environment jsdom
import { expect, it, vi } from "vitest";
import { act, renderHook } from "@testing-library/react";
import { useAttentionRotation } from "./useAttentionRotation";
import { AgentActivities, AgentActivity } from "../services/agentActivity";
import { Task, Workspace } from "../types";

const workspaces: Workspace[] = [{ id: "ws", name: "Web", repos: [] }];
const tasks: Task[] = ["a", "b", "c", "d"].map((id) => ({
  id,
  workspaceId: "ws",
  branchName: id,
  members: [],
  createdAt: "2026-01-01T00:00:00.000Z",
}));
const unread: AgentActivity = {
  state: "done",
  agent: "claude",
  surface: "chat",
  unread: true,
  at: 1,
};
const read: AgentActivity = { ...unread, unread: false };

function setup(activities: AgentActivities, currentTaskId: string | null) {
  const open = vi.fn<(task: Task) => void>();
  const hook = renderHook(
    (props: { activities: AgentActivities; currentTaskId: string | null }) =>
      useAttentionRotation({ tasks, workspaces, sessions: {}, open, ...props }),
    { initialProps: { activities, currentTaskId } }
  );
  const opened = () => open.mock.lastCall?.[0].id;
  return { ...hook, open, opened };
}

it("does nothing when no task needs action", () => {
  const { result, open } = setup({ a: read }, "a");
  act(() => result.current.next());
  act(() => result.current.previous());
  expect(open).not.toHaveBeenCalled();
});

it("keeps the tasks it opened in the rotation in both directions, but not where it started", () => {
  const { result, opened, rerender } = setup({ a: read, b: unread, d: unread }, "a");
  act(() => result.current.next());
  expect(opened()).toBe("b");
  rerender({ activities: { a: read, b: read, d: unread }, currentTaskId: "b" });
  act(() => result.current.next());
  expect(opened()).toBe("d");
  rerender({ activities: { a: read, b: read, d: read }, currentTaskId: "d" });
  act(() => result.current.next());
  expect(opened()).toBe("b");
  rerender({ activities: { a: read, b: read, d: read }, currentTaskId: "b" });
  act(() => result.current.previous());
  expect(opened()).toBe("d");
});

it("forgets the visited tasks once you navigate elsewhere", () => {
  const { result, opened, open, rerender } = setup({ b: unread }, "a");
  act(() => result.current.next());
  expect(opened()).toBe("b");
  rerender({ activities: { b: read }, currentTaskId: "b" });
  rerender({ activities: { b: read }, currentTaskId: "c" });
  act(() => result.current.previous());
  expect(open).toHaveBeenCalledTimes(1);
});

it("lets the CLI list and open pending tasks without revisiting read ones", () => {
  const { result, opened, open, rerender } = setup({ a: read, b: unread, d: unread }, "a");
  expect(result.current.bridge.list().map((task) => [task.id, task.attention])).toEqual([
    ["b", "unread"],
    ["d", "unread"],
  ]);
  act(() => result.current.next());
  rerender({ activities: { a: read, b: read, d: unread }, currentTaskId: "b" });
  expect(result.current.bridge.open(-1)?.id).toBe("d");
  expect(opened()).toBe("d");
  rerender({ activities: { a: read, b: read, d: read }, currentTaskId: "d" });
  expect(result.current.bridge.open(1)).toBeNull();
  expect(open).toHaveBeenCalledTimes(2);
});
