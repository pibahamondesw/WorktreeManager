import { useEffect, useLayoutEffect, useRef } from "react";
import { GitStatus, Task } from "../types";
import { AutoDeleteSettings, isDueForDeletion } from "../services/finishedCleanup";

interface Params {
  tasks: Task[];
  gitStatuses: Record<string, GitStatus>;
  settings: AutoDeleteSettings;
  now: number;
  openTaskId: string | null;
  deleteTask: (id: string) => Promise<unknown>;
}

/** Deletes tasks that stayed in Finished long enough, one at a time; a blocked deletion waits for the next launch. */
export function useAutoDeleteFinished(params: Params) {
  const { tasks, gitStatuses, settings, now, openTaskId } = params;
  const latest = useRef(params);
  useLayoutEffect(() => {
    latest.current = params;
  });
  const attempted = useRef(new Set<string>());
  const queue = useRef<Promise<unknown>>(Promise.resolve());

  useEffect(() => {
    const due = tasks.filter(
      (task) => !attempted.current.has(task.id) && isDue(task.id, latest.current)
    );
    for (const { id } of due) {
      attempted.current.add(id);
      queue.current = queue.current.then(() =>
        isDue(id, latest.current) ? latest.current.deleteTask(id).catch(() => undefined) : undefined
      );
    }
  }, [tasks, gitStatuses, settings, now, openTaskId]);
}

function isDue(id: string, { tasks, gitStatuses, settings, now, openTaskId }: Params) {
  const task = tasks.find((item) => item.id === id);
  return !!task && task.id !== openTaskId && isDueForDeletion(task, gitStatuses, now, settings);
}
