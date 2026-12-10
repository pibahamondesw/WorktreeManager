import { Task, Workspace } from "../types";
import { compareTaskPins, TaskSection, taskSection } from "../utils";
import { AgentActivity, needsAction, TaskIndicator, taskIndicator } from "./agentActivity";
import { TerminalStatus } from "./terminal";

export type RotationDirection = 1 | -1;

export type AttentionReason =
  | Extract<TaskIndicator, "error" | "limited" | "approval" | "input">
  | "unread";

export type AttentionTask = Task & { attention: AttentionReason };

/** What `wtm task attention` reads and opens; unlike the shortcuts, it keeps no rotation. */
export interface AttentionBridge {
  list: () => AttentionTask[];
  open: (direction: RotationDirection) => AttentionTask | null;
}

/** Why a task needs action, named after its indicator; an unread result shows as idle. */
export function attentionReason(
  activity: AgentActivity | undefined,
  session: TerminalStatus | undefined
): AttentionReason | null {
  if (!needsAction(activity, session)) return null;
  const indicator = taskIndicator(activity, session);
  return indicator === "idle" ? "unread" : (indicator as AttentionReason);
}

const SECTION_ORDER: TaskSection[] = ["active", "snoozed", "finished"];

/** Every task in the order the lists show them: by workspace, then section, then pins. */
export function listOrder(tasks: Task[], workspaces: Workspace[], now: number): Task[] {
  return workspaces.flatMap((workspace) => {
    const own = tasks.filter((task) => task.workspaceId === workspace.id).sort(compareTaskPins);
    return SECTION_ORDER.flatMap((section) =>
      own.filter((task) => taskSection(task, now) === section)
    );
  });
}

/** The nearest other task that qualifies in `direction` from the current one, wrapping around. */
export function nextInRotation(
  ordered: Task[],
  currentId: string | null,
  direction: RotationDirection,
  qualifies: (task: Task) => boolean
): Task | null {
  const count = ordered.length;
  const found = ordered.findIndex((task) => task.id === currentId);
  const start = found !== -1 ? found : direction === 1 ? -1 : count;
  for (let step = 1; step <= count; step++) {
    const task = ordered[(((start + direction * step) % count) + count) % count];
    if (task.id !== currentId && qualifies(task)) return task;
  }
  return null;
}
