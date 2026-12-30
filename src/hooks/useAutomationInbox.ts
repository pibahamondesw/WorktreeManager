import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  AgentOutage,
  AutomationRun,
  AutomationSummary,
  listAgentOutages,
  listInboxRuns,
} from "../services/automations";
import {
  EMPTY_INBOX_MARKS,
  InboxBridge,
  InboxItem,
  InboxMarks,
  NamedWorkspace,
  badgeCount,
  freshEntries,
  inboxEntries,
  mark,
  unreadCount,
  withMarks,
} from "../services/automationInbox";
import { NotificationTarget } from "../services/agentActivity";
import { loadAutomationInbox, persist } from "../services/store";

/** Newest runs per automation the Inbox reads; earlier ones that wait or ended lately come too. */
const INBOX_RUNS = 50;
const NOTIFICATION_OPEN_EVENT = "agent-notification-open";

interface LoadedRuns {
  /** Whether these are the runs of a loaded list of automations. */
  settled: boolean;
  /** Automations whose runs could not be read. */
  unavailable: string[];
  /** Automations whose runs loaded, in the order listed. */
  loaded: string[];
  byName: Record<string, AutomationRun[]>;
  outages: AgentOutage[];
}

const NO_WORKSPACES: NamedWorkspace[] = [];
const NO_RUNS: LoadedRuns = {
  settled: false,
  unavailable: [],
  loaded: [],
  byName: {},
  outages: [],
};

function notify(item: InboxItem) {
  const target: NotificationTarget = {
    taskId: item.target?.taskId ?? "",
    surface: "chat",
    agent: item.target?.agent ?? "",
    inboxEntry: item.key,
  };
  void invoke("agent_attention", {
    sound: null,
    notification: { title: item.automation, body: item.title, target, taskOpen: false },
  }).catch(() => undefined);
}

/**
 * The automation Inbox: entries derived from the newest runs of every automation and the earlier
 * ones that wait for the owner or ended lately, with their read and archived marks. New unread
 * entries notify; clicking a notification opens its entry.
 */
export function useAutomationInbox(
  automations: AutomationSummary[],
  onOpenEntry: (item: InboxItem) => void,
  automationsLoaded = true,
  workspaces = NO_WORKSPACES
) {
  const [runs, setRuns] = useState<LoadedRuns>(NO_RUNS);
  const [marks, setMarks] = useState<InboxMarks | null>(null);
  const marksRef = useRef(marks);

  useEffect(() => {
    void loadAutomationInbox()
      .catch(() => EMPTY_INBOX_MARKS)
      .then((loaded) => {
        marksRef.current = loaded;
        setMarks(loaded);
      });
  }, []);

  useEffect(() => {
    let current = true;
    const names = automations.map(({ entry }) => entry.name);
    const loadingRuns = names.map((name) => listInboxRuns(name, INBOX_RUNS));
    void Promise.all([Promise.allSettled(loadingRuns), listAgentOutages().catch(() => [])]).then(
      ([results, outages]) => {
        if (!current) return;
        const next: LoadedRuns = {
          settled: automationsLoaded,
          unavailable: [],
          loaded: [],
          byName: {},
          outages,
        };
        results.forEach((result, index) => {
          if (result.status !== "fulfilled") {
            next.unavailable.push(names[index]);
            return;
          }
          next.loaded.push(names[index]);
          next.byName[names[index]] = result.value;
        });
        setRuns(next);
      }
    );
    return () => {
      current = false;
    };
  }, [automations, automationsLoaded]);

  const items = useMemo(() => {
    const loaded = automations
      .filter(({ entry }) => entry.name in runs.byName)
      .map(({ entry, state }) => ({
        entry,
        runs: runs.byName[entry.name],
        githubMissed: state?.github_missed,
      }));
    const entries = inboxEntries(loaded, runs.outages, workspaces);
    return withMarks(entries, marks ?? EMPTY_INBOX_MARKS);
  }, [automations, runs, marks, workspaces]);

  const known = useRef(new Map<string, Set<string>>());
  useEffect(() => {
    if (!marks) return;
    freshEntries(items, runs.loaded, known.current).forEach(notify);
  }, [items, runs.loaded, marks]);

  const updateMarks = useCallback((update: (marks: InboxMarks) => InboxMarks) => {
    const next = update(marksRef.current ?? EMPTY_INBOX_MARKS);
    marksRef.current = next;
    setMarks(next);
    return persist([["automationInbox", next]]).then(
      () => true,
      () => false
    );
  }, []);

  const setRead = useCallback(
    (keys: string[], read: boolean) => updateMarks((current) => mark(current, "read", keys, read)),
    [updateMarks]
  );
  const setArchived = useCallback(
    (keys: string[], archived: boolean) =>
      updateMarks((current) => mark(current, "archived", keys, archived)),
    [updateMarks]
  );

  const latest = useRef({ items, onOpenEntry, setRead });
  useEffect(() => {
    latest.current = { items, onOpenEntry, setRead };
  }, [items, onOpenEntry, setRead]);

  useEffect(() => {
    const unlisten = listen<NotificationTarget>(NOTIFICATION_OPEN_EVENT, ({ payload }) => {
      const item = latest.current.items.find((candidate) => candidate.key === payload.inboxEntry);
      if (!item) return;
      void latest.current.setRead([item.key], true);
      latest.current.onOpenEntry(item);
    });
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, []);

  const ready = marks !== null && runs.settled;
  const bridge = useMemo<InboxBridge | undefined>(
    () => (ready ? { items, unavailable: runs.unavailable, setRead, setArchived } : undefined),
    [ready, items, runs.unavailable, setRead, setArchived]
  );

  return {
    bridge,
    items,
    unread: unreadCount(items),
    badge: badgeCount(items),
    setRead,
    setArchived,
  };
}
