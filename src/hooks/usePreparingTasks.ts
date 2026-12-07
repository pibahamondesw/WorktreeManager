import { useSyncExternalStore } from "react";
import { getPreparingTasks, subscribeTaskSetup } from "../services/taskSetup";

export const usePreparingTasks = () => useSyncExternalStore(subscribeTaskSetup, getPreparingTasks);
