import { useSyncExternalStore } from "react";
import { reviewableSetups, subscribeTaskSetup } from "../services/taskSetup";
import { Task } from "../types";

/** Whether a setup of the task waits for the user's review and is not running yet. */
export const useSetupReviewable = (task: Task) =>
  useSyncExternalStore(subscribeTaskSetup, () => reviewableSetups(task).length > 0);
