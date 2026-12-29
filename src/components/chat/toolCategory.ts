import { ChatItem } from "../../services/chat";

export type ToolCategory = "edit" | "command" | "read" | "search" | "web" | "other";

const CATEGORY_BY_TOOL = new Map<string, ToolCategory>([
  ["Read", "read"],
  ["NotebookRead", "read"],
  ["Grep", "search"],
  ["Glob", "search"],
  ["LS", "search"],
  ["WebFetch", "web"],
  ["WebSearch", "web"],
  ["Web search", "web"],
]);

const SUMMARY_PRIORITY: Record<ToolCategory, number> = {
  edit: 0,
  command: 0,
  read: 1,
  search: 1,
  web: 1,
  other: 2,
};

const plural = (count: number, word: string) => `${count} ${word}${count === 1 ? "" : "s"}`;
const times = (count: number) => (count === 1 ? "once" : `${count} times`);

const SUMMARY_LABEL: Record<ToolCategory, (count: number) => string> = {
  edit: (count) => `Made ${plural(count, "edit")}`,
  command: (count) => `Ran ${plural(count, "command")}`,
  read: (count) => `Read ${plural(count, "file")}`,
  search: (count) => `Searched ${times(count)}`,
  web: (count) => `Browsed the web ${times(count)}`,
  other: (count) => `Used ${plural(count, "tool")}`,
};

export function reasoningLabel(thoughts: ChatItem[]): string {
  if (thoughts.at(-1)?.status === "inProgress") return "Thinking…";
  const durations = thoughts.flatMap((thought) => thought.durationMs ?? []);
  if (durations.length === 0) return "Thought";
  const total = durations.reduce((sum, duration) => sum + duration, 0);
  return `Thought for ${total < 1000 ? "<1" : Math.round(total / 1000)}s`;
}

const withoutMarkdown = (line: string) =>
  line
    .replace(/^\s*(?:#+|[-*>])\s+/, "")
    .replace(/\*\*|`/g, "")
    .trim();

/**
 * The last sentence a thought in progress finished, so the line doesn't change with every word;
 * until there is one, what it has written so far.
 */
export function currentThought(step: ChatItem): string | null {
  if (step.kind !== "reasoning" || step.status !== "inProgress") return null;
  const pieces = step.text.split(/\n|(?<=[.!?…]["')*`]*)\s+/);
  const unfinished = withoutMarkdown(pieces.pop() ?? "");
  return pieces.map(withoutMarkdown).filter(Boolean).at(-1) ?? (unfinished || null);
}

export function stepLabel(step: ChatItem): string {
  if (step.kind === "reasoning") return currentThought(step) ?? reasoningLabel([step]);
  const label = step.title ?? step.text;
  const file = step.readPath?.split(/[\\/]/).at(-1);
  return file ? `${label} ${file}` : label;
}

const SUMMARIZED_CATEGORIES = 2;

export function toolCategory(item: ChatItem): ToolCategory {
  if (item.kind === "fileChange") return "edit";
  if (item.kind === "command") return item.commandActivity?.kind ?? "command";
  return CATEGORY_BY_TOOL.get(item.title ?? "") ?? "other";
}

/** Distinct files read; a read whose path isn't known counts on its own. */
const readFiles = (reads: ChatItem[]) =>
  new Set(
    reads.flatMap((read) =>
      read.commandActivity?.kind === "read"
        ? read.commandActivity.paths
        : [read.readPath ?? read.id]
    )
  ).size;

/**
 * Names the two most telling kinds of step, edits and commands first, and counts the rest.
 * Reasoning is only named when there is nothing else.
 */
export function summarizeWork(work: ChatItem[]): string {
  const steps = work.filter((step) => step.kind !== "reasoning");
  if (steps.length === 0) return reasoningLabel(work);
  const byCategory = new Map<ToolCategory, ChatItem[]>();
  for (const step of steps) {
    const category = toolCategory(step);
    const group = byCategory.get(category);
    if (group) group.push(step);
    else byCategory.set(category, [step]);
  }
  const summarized = [...byCategory]
    .map(([category, items], firstSeen) => ({
      category,
      steps: items.length,
      count: category === "read" ? readFiles(items) : items.length,
      firstSeen,
    }))
    .sort(
      (a, b) =>
        SUMMARY_PRIORITY[a.category] - SUMMARY_PRIORITY[b.category] || a.firstSeen - b.firstSeen
    )
    .slice(0, SUMMARIZED_CATEGORIES)
    .sort((a, b) => a.firstSeen - b.firstSeen);
  const remaining = steps.length - summarized.reduce((total, group) => total + group.steps, 0);
  const labels = summarized.map(({ category, count }) => SUMMARY_LABEL[category](count));
  return remaining > 0 ? [...labels, `+${remaining}`].join(" · ") : labels.join(" · ");
}
