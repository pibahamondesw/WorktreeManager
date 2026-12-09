import { describe, expect, it } from "vitest";
import {
  EMPTY_HISTORY,
  MAX_HISTORY_ENTRIES,
  NavigationEntry,
  appendVisit,
  historyFromEntries,
  seedSession,
  isNavigationEntry,
  lastTaskVisits,
  nextNavigableIndex,
  pushEntry,
  HISTORY_MENU_LIMIT,
  locationLabel,
  navigableIndexes,
  RECENTLY_VIEWED_LIMIT,
  recentlyViewedTasks,
} from "./history";
import { Task } from "../types";

const ws = (id: string, at = "2026-09-06T00:00:00.000Z"): NavigationEntry => ({
  kind: "workspace",
  workspaceId: id,
  at,
});
const task = (
  id: string,
  workspaceId = "w1",
  at = "2026-09-06T00:00:00.000Z"
): NavigationEntry => ({
  kind: "task",
  taskId: id,
  workspaceId,
  at,
});

describe("navigableIndexes", () => {
  const history = {
    entries: [ws("w1"), task("gone"), task("t1"), ws("w2"), task("t2")],
    cursor: 3,
  };
  const isNavigable = (e: NavigationEntry) => e.kind !== "task" || e.taskId !== "gone";

  it("lists visitable entries nearest first in each direction", () => {
    expect(navigableIndexes(history, -1, isNavigable)).toEqual([2, 0]);
    expect(navigableIndexes(history, 1, isNavigable)).toEqual([4]);
  });

  it("stops at the menu limit", () => {
    const long = historyFromEntries(
      Array.from({ length: HISTORY_MENU_LIMIT + 5 }, (_, i) => ws(`w${i}`))
    );
    expect(navigableIndexes(long, -1, () => true)).toHaveLength(HISTORY_MENU_LIMIT);
  });
});

describe("locationLabel", () => {
  const tasks: Task[] = [
    {
      id: "t1",
      workspaceId: "w1",
      branchName: "feature/login",
      linearIssueIdentifier: "ABC-1",
      linearIssueTitle: "Fix login",
      members: [],
      createdAt: "2026-09-06T00:00:00.000Z",
    },
    { id: "t2", workspaceId: "w1", branchName: "chore/deps", members: [], createdAt: "" },
  ];
  const workspaces = [{ id: "w1", name: "Payments", repos: [] }];

  it("names tasks by issue and title, or branch, and workspaces by name", () => {
    expect(locationLabel(task("t1"), tasks, workspaces)).toBe("ABC-1 Fix login");
    expect(locationLabel(task("t2"), tasks, workspaces)).toBe("chore/deps");
    expect(locationLabel(ws("w1"), tasks, workspaces)).toBe("Payments");
  });

  it("returns an empty label for entries that no longer resolve", () => {
    expect(locationLabel(task("gone"), tasks, workspaces)).toBe("");
    expect(locationLabel(ws("gone"), tasks, workspaces)).toBe("");
  });
});

describe("recentlyViewedTasks", () => {
  const taskRecord = (id: string): Task => ({
    id,
    workspaceId: "w1",
    branchName: id,
    members: [],
    createdAt: "2026-09-06T00:00:00.000Z",
  });
  const ids = (tasks: Task[]) => tasks.map((t) => t.id);

  it("lists each visited task once, most recent visit first, ignoring workspaces", () => {
    const tasks = ["t1", "t2", "t3"].map(taskRecord);
    const visits = [task("t1"), ws("w1"), task("t2"), task("t3"), task("t1")];
    expect(ids(recentlyViewedTasks(visits, tasks, null))).toEqual(["t1", "t3", "t2"]);
  });

  it("skips the opened task and tasks that no longer exist", () => {
    const tasks = ["a", "b"].map(taskRecord);
    const visits = [task("a"), task("gone"), task("b")];
    expect(ids(recentlyViewedTasks(visits, tasks, "b"))).toEqual(["a"]);
  });

  it("keeps only the most recent tasks", () => {
    const tasks = Array.from({ length: RECENTLY_VIEWED_LIMIT + 2 }, (_, i) => taskRecord(`t${i}`));
    const recent = recentlyViewedTasks(
      tasks.map((t) => task(t.id)),
      tasks,
      null
    );
    expect(recent).toHaveLength(RECENTLY_VIEWED_LIMIT);
    expect(recent[0].id).toBe(`t${RECENTLY_VIEWED_LIMIT + 1}`);
  });
});

describe("lastTaskVisits", () => {
  it("maps each task to its latest visit and ignores workspace entries", () => {
    const visits = lastTaskVisits([
      task("t1", "w1", "2026-09-01T00:00:00.000Z"),
      ws("w1"),
      task("t2", "w1", "2026-09-02T00:00:00.000Z"),
      task("t1", "w1", "2026-09-03T00:00:00.000Z"),
    ]);
    expect(visits.get("t1")).toBe("2026-09-03T00:00:00.000Z");
    expect(visits.get("t2")).toBe("2026-09-02T00:00:00.000Z");
    expect(visits.size).toBe(2);
  });
});

describe("pushEntry", () => {
  it("appends and moves the cursor to the new entry", () => {
    const h = pushEntry(pushEntry(EMPTY_HISTORY, ws("a")), ws("b"));
    expect(h.entries.map((e) => e.workspaceId)).toEqual(["a", "b"]);
    expect(h.cursor).toBe(1);
  });

  it("refreshes the timestamp instead of duplicating the current target", () => {
    const h = pushEntry(pushEntry(EMPTY_HISTORY, ws("a", "t1")), ws("a", "t2"));
    expect(h.entries).toEqual([ws("a", "t2")]);
    expect(h.cursor).toBe(0);
  });

  it("treats a task and its workspace as different targets", () => {
    const h = pushEntry(pushEntry(EMPTY_HISTORY, ws("w1")), task("t1"));
    expect(h.entries).toHaveLength(2);
  });

  it("drops the initial workspace when returning from its task", () => {
    const h = pushEntry(pushEntry(pushEntry(EMPTY_HISTORY, ws("w1")), task("t1")), ws("w1"));
    expect(h.entries).toEqual([task("t1"), ws("w1")]);
    expect(h.cursor).toBe(1);
  });

  it("drops entries ahead of the cursor when pushing after going back", () => {
    const h = { ...pushEntry(pushEntry(EMPTY_HISTORY, ws("a")), ws("b")), cursor: 0 };
    const next = pushEntry(h, ws("c"));
    expect(next.entries.map((e) => e.workspaceId)).toEqual(["a", "c"]);
    expect(next.cursor).toBe(1);
  });

  it("drops the oldest entries past the cap", () => {
    let h = EMPTY_HISTORY;
    for (let i = 0; i <= MAX_HISTORY_ENTRIES; i++) h = pushEntry(h, ws(`w${i}`));
    expect(h.entries).toHaveLength(MAX_HISTORY_ENTRIES);
    expect(h.entries[0].workspaceId).toBe("w1");
    expect(h.cursor).toBe(MAX_HISTORY_ENTRIES - 1);
  });
});

describe("nextNavigableIndex", () => {
  const h = historyFromEntries([ws("a"), task("t1"), ws("b"), ws("c")]);

  it("steps back and forward from the cursor", () => {
    expect(nextNavigableIndex(h, -1, () => true)).toBe(2);
    expect(nextNavigableIndex({ ...h, cursor: 1 }, 1, () => true)).toBe(2);
  });

  it("skips entries that no longer resolve", () => {
    const skipTasks = (e: NavigationEntry) => e.kind !== "task";
    expect(nextNavigableIndex({ ...h, cursor: 2 }, -1, skipTasks)).toBe(0);
  });

  it("returns null at either end", () => {
    expect(nextNavigableIndex(h, 1, () => true)).toBeNull();
    expect(nextNavigableIndex({ ...h, cursor: 0 }, -1, () => true)).toBeNull();
    expect(nextNavigableIndex(h, -1, () => false)).toBeNull();
  });
});

describe("historyFromEntries", () => {
  it("starts at the most recent entry", () => {
    expect(historyFromEntries([ws("a"), ws("b")]).cursor).toBe(1);
    expect(historyFromEntries([]).cursor).toBe(-1);
  });
});

describe("isNavigationEntry", () => {
  it("accepts both kinds and rejects malformed values", () => {
    expect(isNavigationEntry(ws("a"))).toBe(true);
    expect(isNavigationEntry(task("t1"))).toBe(true);
    expect(isNavigationEntry({ kind: "task", workspaceId: "w", at: "x" })).toBe(false);
    expect(isNavigationEntry({ kind: "other", workspaceId: "w", at: "x" })).toBe(false);
    expect(isNavigationEntry(null)).toBe(false);
  });
});

describe("appendVisit", () => {
  it("keeps every visit, refreshing only a repeated last target", () => {
    const log = appendVisit(appendVisit(appendVisit([], ws("a", "t1")), ws("b")), ws("b", "t2"));
    expect(log).toEqual([ws("a", "t1"), ws("b", "t2")]);
  });
});

describe("seedSession", () => {
  it("starts at the previous session's last visit and replays what was recorded meanwhile", () => {
    const h = seedSession([ws("a"), ws("b")], [ws("c")]);
    expect(h.entries.map((e) => e.workspaceId)).toEqual(["b", "c"]);
    expect(h.cursor).toBe(1);
  });

  it("does not duplicate the seed when the session reopened on the same target", () => {
    const h = seedSession([ws("a"), ws("b", "t1")], [ws("b", "t2")]);
    expect(h.entries).toEqual([ws("b", "t2")]);
  });

  it("is empty for a first run", () => {
    expect(seedSession([], [])).toEqual(EMPTY_HISTORY);
  });
});
