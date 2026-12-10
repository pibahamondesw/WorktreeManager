import { expect, it } from "vitest";
import { attentionReason, listOrder, nextInRotation } from "./attention";
import { AgentActivity } from "./agentActivity";
import { Task, Workspace } from "../types";

const workspaces: Workspace[] = [
  { id: "ws-a", name: "A", repos: [] },
  { id: "ws-b", name: "B", repos: [] },
];

const task = (id: string, overrides: Partial<Task> = {}): Task => ({
  id,
  workspaceId: "ws-a",
  branchName: id,
  members: [],
  createdAt: "2026-01-01T00:00:00.000Z",
  ...overrides,
});

const ids = (tasks: (Task | null)[]) => tasks.map((t) => t?.id ?? null);

it("orders tasks by workspace, then section, then pins", () => {
  const now = Date.parse("2026-06-01T00:00:00.000Z");
  const tasks = [
    task("other-workspace", { workspaceId: "ws-b" }),
    task("finished", { shelvedAt: "2026-05-01T00:00:00.000Z" }),
    task("snoozed", { snoozedUntil: "2026-07-01T00:00:00.000Z" }),
    task("active"),
    task("pinned", { pinOrder: 0 }),
    task("orphan", { workspaceId: "ws-gone" }),
  ];
  expect(ids(listOrder(tasks, workspaces, now))).toEqual([
    "pinned",
    "active",
    "snoozed",
    "finished",
    "other-workspace",
  ]);
});

const ordered = ["a", "b", "c", "d"].map((id) => task(id));
const among =
  (...wanted: string[]) =>
  (t: Task) =>
    wanted.includes(t.id);

it("moves to the nearest qualifying task in either direction", () => {
  expect(nextInRotation(ordered, "b", 1, among("a", "d"))?.id).toBe("d");
  expect(nextInRotation(ordered, "c", -1, among("a", "d"))?.id).toBe("a");
});

it("wraps around the ends of the list", () => {
  expect(nextInRotation(ordered, "d", 1, among("b"))?.id).toBe("b");
  expect(nextInRotation(ordered, "a", -1, among("c"))?.id).toBe("c");
});

it("starts from the first or last task when none is open", () => {
  expect(nextInRotation(ordered, null, 1, among("b", "c"))?.id).toBe("b");
  expect(nextInRotation(ordered, null, -1, among("b", "c"))?.id).toBe("c");
});

it("skips the current task and finds nothing when no other qualifies", () => {
  expect(nextInRotation(ordered, "b", 1, among("b"))).toBeNull();
  expect(nextInRotation([], null, 1, () => true)).toBeNull();
});

const activity = (overrides: Partial<AgentActivity>): AgentActivity => ({
  state: "done",
  agent: "claude",
  surface: "chat",
  unread: false,
  at: 1,
  ...overrides,
});

it("names why a task needs attention after its indicator", () => {
  expect(attentionReason(undefined, { kind: "exited", code: 1 })).toBe("error");
  expect(attentionReason(undefined, { kind: "running", hasError: true, limited: true })).toBe(
    "limited"
  );
  expect(attentionReason(activity({ state: "waiting", approval: true }), undefined)).toBe(
    "approval"
  );
  expect(attentionReason(activity({ state: "waiting" }), undefined)).toBe("input");
  expect(attentionReason(activity({ unread: true }), { kind: "running" })).toBe("unread");
});

it("finds no reason for work in progress or a result already read", () => {
  expect(attentionReason(activity({ state: "working", unread: true }), undefined)).toBeNull();
  expect(attentionReason(activity({}), { kind: "running" })).toBeNull();
  expect(attentionReason(undefined, undefined)).toBeNull();
});
