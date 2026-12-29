import { ChatItem } from "../../services/chat";
import { launchesOf } from "./subagentLaunches";

const WORK_KINDS = new Set<ChatItem["kind"]>(["command", "fileChange", "tool", "reasoning"]);

export type ChatEntry =
  | { kind: "item"; id: string; item: ChatItem; lastIndex: number }
  | { kind: "work"; id: string; items: ChatItem[]; lastIndex: number };

export type SubagentSteps = ReadonlyMap<string, ChatItem[]>;

const isWorkItem = (item: ChatItem) => WORK_KINDS.has(item.kind) && launchesOf(item).length === 0;

export const isVisibleStep = (item: ChatItem) =>
  item.kind !== "reasoning" || !!item.text || !!item.status || item.durationMs !== undefined;

/** Whether the last row shown is a work group with the conversation's latest step in it. */
export function showsLatestStep(shown: readonly ChatEntry[], all: readonly ChatEntry[]) {
  const row = shown.at(-1);
  const latest = all.at(-1);
  return (
    row?.kind === "work" &&
    latest?.kind === "work" &&
    row.items.at(-1) === latest.items.at(-1) &&
    row.items.some(isVisibleStep)
  );
}

export const isMainItem = (item: ChatItem) => !item.parent;

/** Collapses each run of consecutive tools, edits and reasoning into one entry. */
export function chatEntries(items: ChatItem[]): ChatEntry[] {
  const entries: ChatEntry[] = [];
  items.forEach((item, index) => {
    const last = entries.at(-1);
    if (!isWorkItem(item)) entries.push({ kind: "item", id: item.id, item, lastIndex: index });
    else if (last?.kind === "work") {
      last.items.push(item);
      last.lastIndex = index;
    } else entries.push({ kind: "work", id: item.id, items: [item], lastIndex: index });
  });
  return entries;
}

/** Each subagent run's steps in arrival order, keyed by the run's `agent` item id. */
export function subagentSteps(items: ChatItem[]): SubagentSteps {
  const steps = new Map<string, ChatItem[]>();
  for (const item of items) {
    if (!item.parent) continue;
    const run = steps.get(item.parent);
    if (run) run.push(item);
    else steps.set(item.parent, [item]);
  }
  return steps;
}
