import { useCallback, useEffect, useRef, useState } from "react";
import { loadNavigationHistory, persist } from "../services/store";
import {
  EMPTY_HISTORY,
  NavigationDirection,
  NavigationEntry,
  NavigationHistory,
  appendVisit,
  navigableIndexes,
  nextNavigableIndex,
  pushEntry,
  seedSession,
} from "../navigation/history";
import { Task } from "../types";

interface Params {
  /** Whether the entry still points at something that exists (workspaces and tasks get deleted). */
  isNavigable: (entry: NavigationEntry) => boolean;
  /** Show the entry without recording it again. */
  onNavigate: (entry: NavigationEntry) => void;
}

/**
 * Browser-style back/forward over the places the user visited: workspaces selected and tasks
 * opened or revealed. The stack is per session, seeded with the last visit of the previous one.
 * Every visit is also appended to a persisted log (`navigationHistory`), exposed as `visits`:
 * the source of the recently viewed list, also meant to feed recency into search.
 */
export function useNavigationHistory({ isNavigable, onNavigate }: Params) {
  const [history, setHistory] = useState<NavigationHistory>(EMPTY_HISTORY);
  const historyRef = useRef(history);
  const logRef = useRef<NavigationEntry[]>([]);
  const [visits, setVisits] = useState<NavigationEntry[]>([]);

  const commit = useCallback((next: NavigationHistory) => {
    historyRef.current = next;
    setHistory(next);
  }, []);

  useEffect(() => {
    let cancelled = false;
    loadNavigationHistory()
      .then((loaded) => {
        if (cancelled) return;
        const recorded = historyRef.current.entries;
        logRef.current = recorded.reduce(appendVisit, loaded);
        setVisits(logRef.current);
        commit(seedSession(loaded, recorded));
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [commit]);

  const record = useCallback(
    (entry: NavigationEntry) => {
      commit(pushEntry(historyRef.current, entry));
      logRef.current = appendVisit(logRef.current, entry);
      setVisits(logRef.current);
      persist([["navigationHistory", logRef.current]]).catch(() => undefined);
    },
    [commit]
  );

  const recordWorkspaceVisit = useCallback(
    (workspaceId: string) =>
      record({ kind: "workspace", workspaceId, at: new Date().toISOString() }),
    [record]
  );

  const recordTaskVisit = useCallback(
    (task: Task) =>
      record({
        kind: "task",
        taskId: task.id,
        workspaceId: task.workspaceId,
        at: new Date().toISOString(),
      }),
    [record]
  );

  /** Ignored when `entry` is no longer at `index`, as after a visit reshaped the stack. */
  const jumpTo = useCallback(
    (index: number, entry: NavigationEntry) => {
      const current = historyRef.current;
      if (current.entries[index] !== entry || !isNavigable(entry)) return;
      commit({ ...current, cursor: index });
      onNavigate(entry);
    },
    [commit, isNavigable, onNavigate]
  );

  const step = useCallback(
    (direction: NavigationDirection) => {
      const current = historyRef.current;
      const index = nextNavigableIndex(current, direction, isNavigable);
      if (index !== null) jumpTo(index, current.entries[index]);
    },
    [isNavigable, jumpTo]
  );

  const toward = useCallback(
    (direction: NavigationDirection) => {
      const current = historyRef.current;
      return navigableIndexes(current, direction, isNavigable).map((index) => ({
        index,
        entry: current.entries[index],
      }));
    },
    [isNavigable]
  );

  return {
    entries: history.entries,
    visits,
    canGoBack: nextNavigableIndex(history, -1, isNavigable) !== null,
    canGoForward: nextNavigableIndex(history, 1, isNavigable) !== null,
    back: useCallback(() => step(-1), [step]),
    forward: useCallback(() => step(1), [step]),
    jumpTo,
    toward,
    recordWorkspaceVisit,
    recordTaskVisit,
  };
}
