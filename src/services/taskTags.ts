import { CSSProperties, useSyncExternalStore } from "react";
import { TaskLabel } from "../types";

export type TagSourceMode = "none" | "all" | "matching";

export interface TagSourceFilter {
  mode: TagSourceMode;
  pattern: string;
}

export interface TaskTagSettings {
  linear: TagSourceFilter;
  github: TagSourceFilter;
}

export const TAG_SOURCE_MODES: { id: TagSourceMode; label: string }[] = [
  { id: "none", label: "None" },
  { id: "all", label: "All" },
  { id: "matching", label: "Matching" },
];

const STORAGE_KEY = "worktreemanager.taskTags";
const HIDDEN: TagSourceFilter = { mode: "none", pattern: "" };
export const DEFAULT_TASK_TAG_SETTINGS: TaskTagSettings = { linear: HIDDEN, github: HIDDEN };

const listeners = new Set<() => void>();

function normalizeFilter(value: unknown): TagSourceFilter {
  const filter = (value ?? {}) as Partial<TagSourceFilter>;
  return {
    mode: TAG_SOURCE_MODES.some((mode) => mode.id === filter.mode) ? filter.mode! : "none",
    pattern: typeof filter.pattern === "string" ? filter.pattern : "",
  };
}

export function normalizeTaskTagSettings(value: unknown): TaskTagSettings {
  const settings = (value ?? {}) as Partial<Record<keyof TaskTagSettings, unknown>>;
  return { linear: normalizeFilter(settings.linear), github: normalizeFilter(settings.github) };
}

export function readTaskTagSettings(): TaskTagSettings {
  try {
    return normalizeTaskTagSettings(JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "null"));
  } catch {
    return DEFAULT_TASK_TAG_SETTINGS;
  }
}

let current = readTaskTagSettings();

/** Returns whether the change will survive a restart; the task list follows it either way. */
export function saveTaskTagSettings(settings: TaskTagSettings): boolean {
  current = settings;
  listeners.forEach((listener) => listener());
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(settings));
    return true;
  } catch {
    return false;
  }
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useTaskTagSettings() {
  return useSyncExternalStore(subscribe, () => current);
}

export function tagPattern(pattern: string): RegExp | null {
  try {
    return new RegExp(pattern, "i");
  } catch {
    return null;
  }
}

export function visibleTags(tags: TaskLabel[], filter: TagSourceFilter): TaskLabel[] {
  if (filter.mode === "all") return tags;
  if (filter.mode === "none" || !filter.pattern) return [];
  const pattern = tagPattern(filter.pattern);
  return pattern ? tags.filter((tag) => pattern.test(tag.name)) : [];
}

const HEX_COLOR = /^#[0-9a-f]{6}$/i;

export function tagColorStyle(color: string | undefined): CSSProperties | undefined {
  if (!color || !HEX_COLOR.test(color)) return undefined;
  return {
    color: `color-mix(in srgb, ${color} 65%, var(--color-text-primary))`,
    backgroundColor: `${color}26`,
  };
}
