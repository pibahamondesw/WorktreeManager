import type { Task, Workspace } from "../types";

export type NavigationEntry =
  | { kind: "workspace"; workspaceId: string; at: string }
  | { kind: "task"; taskId: string; workspaceId: string; at: string };

export interface NavigationHistory {
  entries: NavigationEntry[];
  cursor: number;
}

export type NavigationDirection = -1 | 1;

export const MAX_HISTORY_ENTRIES = 200;

export const EMPTY_HISTORY: NavigationHistory = { entries: [], cursor: -1 };

export function historyFromEntries(entries: NavigationEntry[]): NavigationHistory {
  return { entries, cursor: entries.length - 1 };
}

function sameTarget(a: NavigationEntry, b: NavigationEntry): boolean {
  if (a.kind === "workspace" && b.kind === "workspace") return a.workspaceId === b.workspaceId;
  if (a.kind === "task" && b.kind === "task") return a.taskId === b.taskId;
  return false;
}

/**
 * Browser-style push onto the session stack: entries ahead of the cursor are dropped and the
 * cursor moves to the new entry. Revisiting the current target only refreshes its timestamp.
 */
export function pushEntry(history: NavigationHistory, entry: NavigationEntry): NavigationHistory {
  const current = history.entries[history.cursor];
  if (current && sameTarget(current, entry)) {
    const entries = [...history.entries];
    entries[history.cursor] = entry;
    return { entries, cursor: history.cursor };
  }
  const previous = history.entries[history.cursor - 1];
  if (
    entry.kind === "workspace" &&
    current?.kind === "task" &&
    current.workspaceId === entry.workspaceId &&
    previous &&
    sameTarget(previous, entry)
  ) {
    const entries = [...history.entries.slice(0, history.cursor - 1), current, entry].slice(
      -MAX_HISTORY_ENTRIES
    );
    return { entries, cursor: entries.length - 1 };
  }
  const entries = [...history.entries.slice(0, history.cursor + 1), entry].slice(
    -MAX_HISTORY_ENTRIES
  );
  return { entries, cursor: entries.length - 1 };
}

/** Append to the persisted visit log (recency source for search); never drops earlier visits. */
export function appendVisit(log: NavigationEntry[], entry: NavigationEntry): NavigationEntry[] {
  const last = log[log.length - 1];
  const base = last && sameTarget(last, entry) ? log.slice(0, -1) : log;
  return [...base, entry].slice(-MAX_HISTORY_ENTRIES);
}

/** A new session's stack starts at the last visit of the previous one, then replays `recorded`. */
export function seedSession(
  previous: NavigationEntry[],
  recorded: NavigationEntry[]
): NavigationHistory {
  return recorded.reduce(pushEntry, historyFromEntries(previous.slice(-1)));
}

/**
 * Index of the nearest entry in `direction` that still resolves to something visitable,
 * or `null` when there is none. Stale entries (deleted tasks or workspaces) are skipped.
 */
export function nextNavigableIndex(
  history: NavigationHistory,
  direction: NavigationDirection,
  isNavigable: (entry: NavigationEntry) => boolean
): number | null {
  return navigableIndexes(history, direction, isNavigable, 1)[0] ?? null;
}

export const HISTORY_MENU_LIMIT = 15;

/** Indexes of the visitable entries in `direction`, nearest first, as a browser's back menu. */
export function navigableIndexes(
  history: NavigationHistory,
  direction: NavigationDirection,
  isNavigable: (entry: NavigationEntry) => boolean,
  limit = HISTORY_MENU_LIMIT
): number[] {
  const indexes: number[] = [];
  for (
    let i = history.cursor + direction;
    i >= 0 && i < history.entries.length && indexes.length < limit;
    i += direction
  ) {
    if (isNavigable(history.entries[i])) indexes.push(i);
  }
  return indexes;
}

export function lastTaskVisits(entries: NavigationEntry[]): Map<string, string> {
  const visits = new Map<string, string>();
  for (const entry of entries) {
    if (entry.kind === "task") visits.set(entry.taskId, entry.at);
  }
  return visits;
}

/** How a history menu names an entry; callers pass entries that still resolve. */
export function locationLabel(
  entry: NavigationEntry,
  tasks: Task[],
  workspaces: Workspace[]
): string {
  if (entry.kind === "workspace") {
    return workspaces.find((w) => w.id === entry.workspaceId)?.name ?? "";
  }
  const task = tasks.find((t) => t.id === entry.taskId);
  return [task?.linearIssueIdentifier, task?.linearIssueTitle || task?.branchName]
    .filter(Boolean)
    .join(" ");
}

export const RECENTLY_VIEWED_LIMIT = 10;

/** Tasks from the most recently visited, once each, without the opened one or deleted ones. */
export function recentlyViewedTasks(
  visits: NavigationEntry[],
  tasks: Task[],
  openedTaskId: string | null
): Task[] {
  const tasksById = new Map(tasks.map((task) => [task.id, task]));
  const recent = new Set<Task>();
  for (let i = visits.length - 1; i >= 0 && recent.size < RECENTLY_VIEWED_LIMIT; i--) {
    const visit = visits[i];
    const task = visit.kind === "task" ? tasksById.get(visit.taskId) : undefined;
    if (task && task.id !== openedTaskId) recent.add(task);
  }
  return [...recent];
}

export function isNavigationEntry(value: unknown): value is NavigationEntry {
  if (!value || typeof value !== "object") return false;
  const e = value as Record<string, unknown>;
  if (typeof e.workspaceId !== "string" || typeof e.at !== "string") return false;
  if (e.kind === "workspace") return true;
  return e.kind === "task" && typeof e.taskId === "string";
}
