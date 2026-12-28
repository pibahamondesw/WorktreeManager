import { Task } from "../types";
import { compareTaskPins } from "../utils";

interface PinActions {
  setPinned: (id: string, pinned: boolean) => Promise<void>;
  reorderPinned: (id: string, targetId: string) => Promise<void>;
}

const pinnedInOrder = (tasks: Task[]) =>
  tasks.filter((task) => task.pinOrder !== undefined).sort(compareTaskPins);

/** Pins or unpins a task back to how it was in `before`, the tasks of its workspace. */
export async function restoreTaskPin(task: Task, before: Task[], actions: PinActions) {
  if (task.pinOrder === undefined) return actions.setPinned(task.id, false);
  const pins = pinnedInOrder(before);
  const next = pins[pins.findIndex((pin) => pin.id === task.id) + 1];
  await actions.setPinned(task.id, true);
  if (next) await actions.reorderPinned(task.id, next.id);
}

/** Moves a pinned task dropped on `targetId` back to its place in `before`. */
export async function restorePinnedPlace(
  id: string,
  targetId: string,
  before: Task[],
  actions: PinActions
) {
  const ids = pinnedInOrder(before).map((pin) => pin.id);
  const from = ids.indexOf(id);
  const nowInItsPlace = ids[from < ids.indexOf(targetId) ? from + 1 : from - 1];
  await actions.reorderPinned(id, nowInItsPlace);
}
