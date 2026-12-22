import { persist } from "./store";

const listeners = new Set<(show: boolean) => void>();

export function onShowAutomationTasks(listener: (show: boolean) => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** Resolves to whether the choice was saved; the task list follows it either way. */
export function chooseShowAutomationTasks(show: boolean): Promise<boolean> {
  listeners.forEach((listener) => listener(show));
  return persist([["showAutomationTasks", show]]).then(
    () => true,
    () => false
  );
}
