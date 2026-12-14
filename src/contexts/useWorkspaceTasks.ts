import { createContext, useContext } from "react";
import { Task } from "../types";

/** The open workspace as chats see it: its tasks, and its Linear organization for issue links. */
export interface WorkspaceTasks {
  tasks: Task[];
  linearOrgUrlKey: string | null;
}

export const WorkspaceTasksContext = createContext<WorkspaceTasks>({
  tasks: [],
  linearOrgUrlKey: null,
});

export function useWorkspaceTasks(): Task[] {
  return useContext(WorkspaceTasksContext).tasks;
}

export function useLinearOrgUrlKey(): string | null {
  return useContext(WorkspaceTasksContext).linearOrgUrlKey;
}
