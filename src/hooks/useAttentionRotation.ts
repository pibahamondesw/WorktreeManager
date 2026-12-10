import { useCallback, useEffect, useLayoutEffect, useMemo, useRef } from "react";
import { Task, Workspace } from "../types";
import { AgentActivities } from "../services/agentActivity";
import { TerminalStatus } from "../services/terminal";
import {
  AttentionBridge,
  attentionReason,
  AttentionTask,
  listOrder,
  nextInRotation,
  RotationDirection,
} from "../services/attention";

interface Args {
  tasks: Task[];
  workspaces: Workspace[];
  activities: AgentActivities;
  sessions: Record<string, TerminalStatus>;
  currentTaskId: string | null;
  open: (task: Task) => void;
}

/**
 * Rotates through the tasks needing action in list order. The tasks it opened stay in the rotation
 * though reading them settled them, until any other navigation ends it.
 */
export function useAttentionRotation({
  tasks,
  workspaces,
  activities,
  sessions,
  currentTaskId,
  open,
}: Args) {
  const visited = useRef(new Set<string>());
  const landing = useRef<string | null>(null);

  useEffect(() => {
    if (currentTaskId === landing.current) return;
    visited.current = new Set();
    landing.current = null;
  }, [currentTaskId]);

  const withReason = useCallback(
    (task: Task): AttentionTask | null => {
      const attention = attentionReason(activities[task.id], sessions[task.id]);
      return attention && { ...task, attention };
    },
    [activities, sessions]
  );

  const rotate = useCallback(
    (direction: RotationDirection) => {
      const inRotation = (task: Task) => visited.current.has(task.id) || withReason(task) !== null;
      const target = nextInRotation(
        listOrder(tasks, workspaces, Date.now()),
        currentTaskId,
        direction,
        inRotation
      );
      if (!target) return;
      visited.current.add(target.id);
      landing.current = target.id;
      open(target);
    },
    [tasks, workspaces, withReason, currentTaskId, open]
  );

  const bridge = useMemo<AttentionBridge>(
    () => ({
      list: () =>
        listOrder(tasks, workspaces, Date.now()).flatMap((task) => withReason(task) ?? []),
      open: (direction) => {
        const ordered = listOrder(tasks, workspaces, Date.now());
        const target = nextInRotation(ordered, currentTaskId, direction, (task) =>
          Boolean(withReason(task))
        );
        if (target) open(target);
        return target && withReason(target);
      },
    }),
    [tasks, workspaces, withReason, currentTaskId, open]
  );

  const latestRotate = useRef(rotate);
  useLayoutEffect(() => {
    latestRotate.current = rotate;
  }, [rotate]);
  const next = useCallback(() => latestRotate.current(1), []);
  const previous = useCallback(() => latestRotate.current(-1), []);

  return useMemo(() => ({ next, previous, bridge }), [next, previous, bridge]);
}
