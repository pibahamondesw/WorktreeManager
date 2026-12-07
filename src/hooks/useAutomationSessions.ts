import { useCallback, useEffect, useRef, useState } from "react";
import { ChatInfo, chatList, isLive, onChatStatus } from "../services/chat";
import { AutomationSessionSource, loadSessionSources } from "../services/automationSessions";
import { useReloadOnRunsChanged } from "./useAutomations";

export interface AutomationSession {
  chat: ChatInfo;
  /** Null until the runs show which automation and step the session works on. */
  source: AutomationSessionSource | null;
  /** The session ended while its item stays active on an agent step: the engine is relaunching it. */
  relaunching: boolean;
}

const activeOnAgentStep = (source: AutomationSessionSource | undefined) => {
  const step = source?.steps.find((candidate) => candidate.id === source.item.phase);
  return source?.item.status === "active" && !!step && "agent" in step.kind;
};

/** Ended sessions whose item was seen off an active agent step never count as relaunching again. */
const releasedAfter = (
  released: ReadonlySet<string>,
  ended: ReadonlySet<string>,
  sources: Record<string, AutomationSessionSource>
) => {
  const newly = [...ended].filter((id) => !released.has(id) && !activeOnAgentStep(sources[id]));
  return newly.length > 0 ? new Set([...released, ...newly]) : released;
};

/**
 * The automation sessions of a task the app has seen since it opened, ended ones included, in the
 * order they appeared. Their sources are looked up again when a session appears, starts a turn or
 * ends, since a turn may be the next step of a session the steps share, and when the runs change,
 * so an ended session shows whether its item still runs.
 */
export function useAutomationSessions(taskId: string) {
  const [chats, setChats] = useState<Record<string, ChatInfo>>({});
  const [loaded, setLoaded] = useState(false);
  const [transitions, setTransitions] = useState(0);
  const [sources, setSources] = useState<Record<string, AutomationSessionSource>>({});
  const [released, setReleased] = useState<ReadonlySet<string>>(() => new Set());
  const ended = useRef(new Set<string>());
  const [runChanges, setRunChanges] = useState(0);
  useReloadOnRunsChanged(useCallback(() => setRunChanges((current) => current + 1), []));

  useEffect(() => {
    let disposed = false;
    const statuses = new Map<string, ChatInfo["status"]>();
    const record = (chat: ChatInfo) => {
      if (disposed || chat.taskId !== taskId || chat.origin !== "automation") return;
      const previous = statuses.get(chat.sessionId);
      statuses.set(chat.sessionId, chat.status);
      if (isLive(chat.status)) ended.current.delete(chat.sessionId);
      else ended.current.add(chat.sessionId);
      setChats((current) => ({ ...current, [chat.sessionId]: chat }));
      const startedTurn = previous?.kind !== "busy" && chat.status.kind === "busy";
      const endedNow = isLive(previous ?? chat.status) && !isLive(chat.status);
      if (previous !== undefined && (startedTurn || endedNow))
        setTransitions((current) => current + 1);
    };
    const listening = onChatStatus(record);
    chatList()
      .then((listed) => listed.forEach(record))
      .catch(() => undefined)
      .finally(() => !disposed && setLoaded(true));
    return () => {
      disposed = true;
      void listening.then((stop) => stop()).catch(() => undefined);
    };
  }, [taskId]);

  const ids = Object.keys(chats);
  const lookup = ids.length > 0 ? `${transitions}.${runChanges}:${[...ids].sort().join(",")}` : "";
  useEffect(() => {
    if (!lookup) return;
    let cancelled = false;
    loadSessionSources(lookup.split(":")[1].split(","))
      .then((found) => {
        if (cancelled) return;
        setSources(found);
        setReleased((current) => releasedAfter(current, ended.current, found));
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [lookup]);

  const sessions: AutomationSession[] = ids.map((id) => ({
    chat: chats[id],
    source: sources[id] ?? null,
    relaunching: !isLive(chats[id].status) && !released.has(id) && activeOnAgentStep(sources[id]),
  }));
  return { sessions, loaded };
}
