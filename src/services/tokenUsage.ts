import { invoke } from "@tauri-apps/api/core";
import { Task } from "../types";

interface UsageTotals {
  requests: number;
  input: number;
  cacheRead: number;
  cacheWrite: number;
  output: number;
  /** Estimated US dollars at API list prices, without the models that have none. */
  cost: number;
  cacheSavings: number;
}

export interface ModelUsage extends UsageTotals {
  agent: string;
  model: string;
  /** False when some of its requests have no known cost. */
  priced: boolean;
}

export interface TokenUsage {
  totals: UsageTotals;
  models: ModelUsage[];
  /** Unix seconds. */
  firstAt: number | null;
  lastAt: number | null;
  pricesAsOf: string;
}

export interface TokenUsageReader {
  readTaskTokenUsage: (taskId: string) => Promise<TokenUsage>;
  readIssueTokenUsage: (identifier: string) => Promise<TokenUsage>;
}

const usageTask = (task: Task) => ({
  id: task.id,
  issue: task.linearIssueIdentifier ?? null,
  folders: task.members.map((member) => member.path),
  createdAt: task.createdAt,
});

/** Also records the usage, so it outlives the task and the agents' logs. */
export const taskTokenUsage = (task: Task) =>
  invoke<TokenUsage>("token_usage_task", { task: usageTask(task) });

export const issueTokenUsage = (issue: string, tasks: Task[]) =>
  invoke<TokenUsage>("token_usage_issue", { issue, tasks: tasks.map(usageTask) });

export const runTokenUsage = (name: string, runId: string) =>
  invoke<TokenUsage>("token_usage_run", { name, runId });

const tokenFormat = new Intl.NumberFormat("en-US", {
  notation: "compact",
  maximumFractionDigits: 1,
});
const dollarFormat = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD" });

export const formatTokens = (tokens: number) => tokenFormat.format(tokens);

export function formatCost(cost: number): string {
  return cost > 0 && cost < 0.01 ? "<$0.01" : dollarFormat.format(cost);
}
