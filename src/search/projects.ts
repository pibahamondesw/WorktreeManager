import { Task } from "../types";

export const NO_PROJECT = "__no_project__";

export function taskProjectKey(task: Task): string {
  return task.linearProjectId ?? task.linearProjectName ?? NO_PROJECT;
}

export function matchesProject(task: Task, project: string): boolean {
  return !project || taskProjectKey(task) === project;
}

/** The name of the project a filter value stands for, or undefined when no task is in it. */
export function projectName(tasks: Task[], project: string): string | undefined {
  return tasks.find((task) => taskProjectKey(task) === project)?.linearProjectName;
}

const MAX_PROJECT_LABEL_LENGTH = 32;

export function projectOptionLabel(name: string): string {
  const characters = Array.from(name);
  if (characters.length <= MAX_PROJECT_LABEL_LENGTH) return name;
  return `${characters
    .slice(0, MAX_PROJECT_LABEL_LENGTH - 1)
    .join("")
    .trimEnd()}…`;
}
