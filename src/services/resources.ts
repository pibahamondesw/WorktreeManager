import { invoke } from "@tauri-apps/api/core";
import { Task } from "../types";

interface TaskResources {
  taskId: string;
  /** Percent of one core, as Activity Monitor shows it: may exceed 100. */
  cpuPercent: number;
  memoryBytes: number;
  processes: number;
}

export interface ResourceSnapshot {
  usedMemoryBytes: number;
  totalMemoryBytes: number;
  tasks: TaskResources[];
}

export const RESOURCE_SAMPLE_INTERVAL_MS = 2000;

export function sampleResources(tasks: Task[]) {
  return invoke<ResourceSnapshot>("resource_snapshot", {
    tasks: tasks.map((task) => ({
      taskId: task.id,
      paths: task.members.map((member) => member.path),
    })),
  });
}

/** Tasks running at least one process, heaviest memory first. */
export function busyTasks(snapshot: ResourceSnapshot) {
  return snapshot.tasks
    .filter((task) => task.processes > 0)
    .sort((a, b) => b.memoryBytes - a.memoryBytes);
}

const GB = 1024 ** 3;
const MB = 1024 ** 2;

export function formatMemory(bytes: number) {
  return bytes >= GB ? `${(bytes / GB).toFixed(1)} GB` : `${Math.round(bytes / MB)} MB`;
}
