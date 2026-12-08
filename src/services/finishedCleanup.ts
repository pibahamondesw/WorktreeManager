import { GitStatus, Task } from "../types";
import type { DeleteOptions } from "./operations";

const DAY_MS = 24 * 60 * 60 * 1000;

export interface AutoDeleteSettings {
  /** `null` keeps Finished tasks until they are deleted by hand. */
  finishedDays: number | null;
  /** When the rule started counting; time in Finished before it does not count. */
  since: string | null;
}

/** Unapproved teardown scripts and worktrees with local changes stop the deletion. */
export const AUTO_DELETE_OPTIONS: DeleteOptions = { deleteWorktrees: true, force: false };

export function isDueForDeletion(
  task: Task,
  gitStatuses: Record<string, GitStatus>,
  now: number,
  { finishedDays, since }: AutoDeleteSettings
): boolean {
  if (finishedDays === null || since === null || task.shelvedAt === undefined) return false;
  if (!hasCleanWorktrees(task, gitStatuses)) return false;
  const finishedFrom = Math.max(
    Date.parse(task.shelvedAt) || 0,
    Date.parse(since),
    Date.parse(task.lastActiveAt ?? "") || 0
  );
  return now - finishedFrom >= finishedDays * DAY_MS;
}

function hasCleanWorktrees(task: Task, gitStatuses: Record<string, GitStatus>) {
  return task.members.every((member) => gitStatuses[member.path]?.dirty === false);
}
