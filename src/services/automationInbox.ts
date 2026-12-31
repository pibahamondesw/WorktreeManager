import { AgentId, Workspace } from "../types";
import {
  AgentOutage,
  ApprovalDefault,
  AutomationEntry,
  AutomationItem,
  AutomationRun,
  MissedActivity,
  PermissionRequest,
  PipelineStep,
  ReportPolicy,
  StepAttempt,
  humanize,
  isAtCostLimit,
  isRunActive,
  isTakenOver,
  runResult,
  runStartedAt,
} from "./automations";
import { formatCost } from "./tokenUsage";

export type InboxKind =
  | "findings"
  | "failed"
  | "needs_attention"
  | "noop"
  | "completed"
  | "question"
  | "permission"
  | "approval"
  | "taken_over"
  | "cost_limit"
  | "agent_out"
  | "missed_activity";

/** Where an entry leads: an agent conversation in the run's task. */
export interface ConversationTarget {
  taskId: string;
  /** Null when the definition no longer names the step's agent: the task opens as usual. */
  agent: AgentId | null;
  /** Null while its run is active, so the chat never resumes a conversation still in use. */
  conversationId: string | null;
}

export interface InboxEntry {
  key: string;
  automation: string;
  runId: string;
  kind: InboxKind;
  title: string;
  detail: string | null;
  at: number;
  test: boolean;
  /** Null when the run has no task. */
  target: ConversationTarget | null;
  /** A noop run under `archive_noop`: archived on arrival and never notified. */
  autoArchived: boolean;
  notify: boolean;
  /** Set on approval entries. */
  approval?: ApprovalRequest;
  /** Set on entries of an item that reached its cost limit. */
  costLimit?: CostLimitStop;
}

/** The item to continue, and the budget it would get, as the definition sets it now. */
export interface CostLimitStop {
  item: string;
  limit: number | null;
}

/** One attempt of an approval step, and how it was answered once it was. */
export interface ApprovalRequest {
  runId: string;
  item: string;
  step: string;
  attempt: number;
  /** The values the approver may edit, as the definition sets them. */
  params: Record<string, unknown>;
  timeoutAt: number | null;
  default: ApprovalDefault | null;
  /** Null while it waits for an answer. */
  answer: string | null;
}

/** Entries answered in the Inbox itself, so opening one shows it there rather than its task. */
export const opensInInbox = (item: InboxEntry) =>
  item.kind === "approval" || item.kind === "cost_limit";

/** Read and archived entry keys, kept in app data. */
export interface InboxMarks {
  read: string[];
  archived: string[];
}

export interface InboxItem extends InboxEntry {
  read: boolean;
  archived: boolean;
}

/** The app's Inbox; the setters resolve to whether the marks were saved. */
export interface InboxBridge {
  items: InboxItem[];
  /** Automations whose runs could not be read, so their entries are missing. */
  unavailable: string[];
  setRead: (keys: string[], read: boolean) => Promise<boolean>;
  setArchived: (keys: string[], archived: boolean) => Promise<boolean>;
}

export interface AutomationRuns {
  entry: AutomationEntry;
  runs: AutomationRun[];
  githubMissed?: Record<string, MissedActivity>;
}

export const EMPTY_INBOX_MARKS: InboxMarks = { read: [], archived: [] };

const DEFAULT_REPORT: ReportPolicy = { inbox: "on_findings", archiveNoop: true, notify: true };
const MAX_MARKS = 1000;
const MAX_DETAIL = 280;

export type NamedWorkspace = Pick<Workspace, "id" | "name">;

const reportPolicy = (entry: AutomationEntry) => entry.definition?.report ?? DEFAULT_REPORT;

/**
 * Everything that needs the human, newest first. An entry is keyed so a repeat (a question asked
 * again by a later run or attempt) keeps the first one and its read and archived state.
 */
export function inboxEntries(
  automations: AutomationRuns[],
  outages: AgentOutage[] = [],
  workspaces: NamedWorkspace[] = []
): InboxEntry[] {
  const outageEntries = outages.map((outage) => outageEntry(outage, workspaces));
  const byKey = new Map(outageEntries.map((entry) => [entry.key, entry]));
  for (const { entry, runs, githubMissed = {} } of automations) {
    const policy = reportPolicy(entry);
    for (const missed of missedEntries(entry, githubMissed, policy)) byKey.set(missed.key, missed);
    const oldestFirst = [...runs].sort((a, b) => (a.id < b.id ? -1 : 1));
    for (const run of oldestFirst) {
      const entries = [
        ...approvalEntries(entry, run, policy),
        ...takeoverEntries(entry, run),
        ...costLimitEntries(entry, run, policy),
        ...(policy.inbox === "never" ? [] : runEntries(entry, run, policy)),
      ];
      for (const inboxEntry of entries) {
        if (!byKey.has(inboxEntry.key)) byKey.set(inboxEntry.key, inboxEntry);
      }
    }
  }
  return [...byKey.values()].sort((a, b) => b.at - a.at);
}

const OUTAGE_TITLES: Record<AgentOutage["kind"], string> = {
  signed_out: "is signed out",
  usage_limit: "reached its usage limit",
  unreachable: "is not responding",
};

function outageLabel(outage: AgentOutage, workspaces: NamedWorkspace[]): string {
  const { agent, agent_label: label, provider } = outage;
  const workspace = agent === "linear" && workspaces.find(({ id }) => id === provider);
  return workspace ? `${label} (${workspace.name})` : label;
}

const SIGN_IN_AGAIN: Record<string, string> = {
  linear: "Update the workspace's Linear API key",
  circleci: "Update the token in Settings > Integrations > CircleCI",
  slack: "Update the user token in Settings > Integrations > Slack",
};

/** The automations an outage affects, each with its items that wait on the service. */
function affectedAutomations({ automations, readers = [] }: AgentOutage): Map<string, string[]> {
  const affected = new Map<string, string[]>(automations.map((name) => [name, []]));
  for (const { automation, item } of readers) {
    const items = affected.get(automation) ?? [];
    affected.set(automation, item ? [...items, item] : items);
  }
  return affected;
}

/**
 * One entry per agent, service or workspace's Linear out of service, however many runs wait for it
 * or triggers read it, until it is back.
 */
function outageEntry(outage: AgentOutage, workspaces: NamedWorkspace[]): InboxEntry {
  const { agent, message } = outage;
  const affected = [...affectedAutomations(outage)];
  const heldBack = affected.map(([name, items]) =>
    items.length > 0 ? `${name} (${items.join(", ")})` : name
  );
  const at = (ms: number) => new Date(ms).toLocaleString();
  const remedy =
    outage.kind === "signed_out"
      ? (SIGN_IN_AGAIN[agent] ?? "Sign in again")
      : outage.renews_at_ms
        ? `Its limit renews ${at(outage.renews_at_ms)}`
        : `Checked again ${at(outage.next_check_ms)}`;
  return {
    key: `agent_out:${agent}:${outage.since_ms}`,
    automation: affected[0][0],
    runId: outage.run_id,
    kind: "agent_out",
    title: `${outageLabel(outage, workspaces)} ${OUTAGE_TITLES[outage.kind]}`,
    detail: clip(`${remedy}; held back until then: ${heldBack.join(", ")} · ${message}`),
    at: outage.since_ms,
    test: false,
    target: null,
    autoArchived: false,
    notify: true,
  };
}

function missedEntries(
  entry: AutomationEntry,
  missed: Record<string, MissedActivity>,
  policy: ReportPolicy
): InboxEntry[] {
  if (policy.inbox === "never") return [];
  return Object.entries(missed).map(([repo, { at, since }]) => ({
    key: `missed_activity:${entry.name}:${repo}:${at}`,
    automation: entry.name,
    runId: "",
    kind: "missed_activity",
    title: "May have missed GitHub activity",
    detail: `Check older pull requests and failed runs of ${repo} since ${new Date(since).toLocaleString()}`,
    at: Date.parse(at),
    test: false,
    target: null,
    autoArchived: false,
    notify: policy.notify,
  }));
}

function runEntries(entry: AutomationEntry, run: AutomationRun, policy: ReportPolicy) {
  const outcome = outcomeEntry(entry, run, policy);
  const requests = (run.permission_requests ?? []).flatMap((request, index) =>
    needsOwner(request) ? [requestEntry(entry, run, policy, request, index)] : []
  );
  return outcome ? [outcome, ...requests] : requests;
}

/** Approvals are the only way to answer from the app, so even `inbox: never` shows them. */
function approvalEntries(
  entry: AutomationEntry,
  run: AutomationRun,
  policy: ReportPolicy
): InboxEntry[] {
  const steps = entry.definition?.steps ?? [];
  return run.items.flatMap((item) =>
    item.steps.flatMap((attempt) => {
      const step = steps.find((candidate) => candidate.id === attempt.step);
      if (!step || !("approval" in step.kind) || !attempt.wait) return [];
      const { title, detail, params, default: fallback } = step.kind.approval;
      const answer = approvalAnswer(attempt);
      const shown = attempt.wait.detail ?? detail;
      return [
        {
          ...runFacts(entry, run),
          key: `approval:${entry.name}:${item.id}:${attempt.step}:${run.id}:${attempt.attempt}`,
          kind: "approval" as const,
          title: attempt.wait.title ?? title,
          detail: answer ?? (shown ? clip(shown) : itemLabel(item)),
          target: conversationTarget(steps, inItemTask(run, item), attempt),
          autoArchived: false,
          notify: policy.notify,
          approval: {
            runId: run.id,
            item: item.id,
            step: attempt.step,
            attempt: attempt.attempt,
            params: params ?? {},
            timeoutAt: attempt.wait.timeout_at_ms ?? null,
            default: fallback ?? null,
            answer,
          },
        },
      ];
    })
  );
}

/** Items the owner took over, while they hold them; their own action never notifies. */
function takeoverEntries(entry: AutomationEntry, run: AutomationRun): InboxEntry[] {
  const steps = entry.definition?.steps ?? [];
  return run.items.filter(isTakenOver).map((item) => {
    const attempts = item.steps.filter((attempt) => attempt.step === item.phase);
    const conversation = [...attempts].reverse().find((attempt) => attempt.conversation_id);
    return {
      ...runFacts(entry, run),
      key: `takeover:${entry.name}:${run.id}:${item.id}:${item.phase}:${attempts.length}`,
      kind: "taken_over" as const,
      title: `Taken over: ${item.phase}`,
      detail: itemLabel(item) ?? "Hand it back from the Pipeline tab or the CLI",
      target: conversationTarget(steps, inItemTask(run, item), conversation),
      autoArchived: false,
      notify: false,
    };
  });
}

/** Items stopped at their cost limit, which ask to go on whatever `inbox` says, as approvals do. */
function costLimitEntries(
  entry: AutomationEntry,
  run: AutomationRun,
  policy: ReportPolicy
): InboxEntry[] {
  const steps = entry.definition?.steps ?? [];
  const limit = entry.definition?.budgets?.costUsd ?? null;
  const question = limit
    ? `Continue with another ${formatCost(limit)}, or leave it stopped?`
    : entry.definition
      ? "Its definition no longer has a limit. Continue, or leave it stopped?"
      : "Fix its definition to continue, or leave it stopped.";
  return run.items.filter(isAtCostLimit).map((item) => {
    const conversation = [...item.steps].reverse().find((attempt) => attempt.conversation_id);
    return {
      ...runFacts(entry, run),
      key: `cost_limit:${entry.name}:${run.id}:${item.id}:${item.steps.length}`,
      kind: "cost_limit" as const,
      title: `Reached its cost limit at ${item.phase}`,
      detail: [itemLabel(item), question].filter(Boolean).join(" · "),
      target: conversationTarget(steps, inItemTask(run, item), conversation),
      autoArchived: false,
      notify: policy.notify,
      costLimit: { item: item.id, limit },
    };
  });
}

/** A campaign item works in its own task, a routine's in its run's. */
const inItemTask = (run: AutomationRun, item: AutomationItem): AutomationRun => ({
  ...run,
  task_id: item.task_id ?? run.task_id,
});

const itemLabel = (item: AutomationItem) => (item.title ? `Item ${item.title}` : null);

/** How an approval attempt was answered, or null while it waits. */
export function approvalAnswer(attempt: StepAttempt): string | null {
  if (attempt.status === "waiting" || attempt.status === "pending") return null;
  const answer = (attempt.result ?? attempt.signal ?? {}) as {
    decision?: unknown;
    comment?: unknown;
    default?: unknown;
  };
  if (answer.decision !== "approve" && answer.decision !== "reject")
    return attempt.cause ? humanize(attempt.cause) : humanize(attempt.status);
  const decided = answer.decision === "approve" ? "Approved" : "Rejected";
  const how = answer.default === true ? `${decided} by default after the timeout` : decided;
  return typeof answer.comment === "string" && answer.comment.trim()
    ? clip(`${how}: ${answer.comment}`)
    : how;
}

/** How a param shows in its input: strings as they are, other values as JSON. */
export const paramText = (value: unknown) =>
  typeof value === "string" ? value : JSON.stringify(value);

/** The params whose text changed, read back as their original type: strings stay text. */
export function editedParams(
  params: Record<string, unknown>,
  texts: Record<string, string>
): { params: Record<string, unknown> } | { error: string } {
  const edited: Record<string, unknown> = {};
  for (const [key, original] of Object.entries(params)) {
    const text = texts[key] ?? paramText(original);
    if (text === paramText(original)) continue;
    if (typeof original === "string") {
      edited[key] = text;
      continue;
    }
    try {
      edited[key] = JSON.parse(text);
    } catch {
      return { error: `${key} must be JSON, like ${paramText(original)}` };
    }
  }
  return { params: edited };
}

const hasOwnEntry = (item: AutomationItem) => isTakenOver(item) || isAtCostLimit(item);

function outcomeKind(run: AutomationRun, { inbox, archiveNoop }: ReportPolicy): InboxKind | null {
  if (run.status === "failed") return "failed";
  if (run.status !== "completed") return null;
  if (run.outcome === "needs_attention")
    return run.items.length > 0 && run.items.every(hasOwnEntry) ? null : "needs_attention";
  if (run.outcome === "noop") return archiveNoop || inbox === "always" ? "noop" : null;
  if (run.outcome === "reported") return inbox === "on_failure" ? null : "findings";
  return inbox === "always" ? "completed" : null;
}

function outcomeEntry(
  entry: AutomationEntry,
  run: AutomationRun,
  policy: ReportPolicy
): InboxEntry | null {
  const kind = outcomeKind(run, policy);
  if (!kind) return null;
  const attempts = run.items.flatMap((item) => item.steps);
  const autoArchived = kind === "noop" && policy.archiveNoop;
  return {
    ...runFacts(entry, run),
    key: `run:${entry.name}:${run.id}${run.reopened_at_ms ? `:${run.reopened_at_ms}` : ""}`,
    kind,
    title: outcomeTitle(kind, run),
    detail: outcomeDetail(run, attempts.at(-1)),
    target: outcomeTarget(entry.definition?.steps ?? [], run),
    autoArchived,
    notify: policy.notify && !autoArchived,
  };
}

/** The run's last conversation in its task, else the task itself. */
function outcomeTarget(steps: PipelineStep[], run: AutomationRun): ConversationTarget | null {
  const targets = run.items.flatMap((item) => {
    const itemRun = inItemTask(run, item);
    return item.steps.flatMap(
      (attempt) => openedChat(itemRun, attempt) ?? agentConversation(steps, itemRun, attempt) ?? []
    );
  });
  return targets.at(-1) ?? taskTarget(run);
}

const agentConversation = (steps: PipelineStep[], run: AutomationRun, attempt: StepAttempt) =>
  attempt.session_id ? conversationTarget(steps, run, attempt) : null;

const taskTarget = (run: AutomationRun): ConversationTarget | null =>
  run.task_id ? { taskId: run.task_id, agent: null, conversationId: null } : null;

/** The chat a `wtm.chat_open` effect of the attempt handed over, recorded as `agent:conversation`. */
function openedChat(run: AutomationRun, attempt: StepAttempt): ConversationTarget | null {
  const reference = attempt.effects
    ?.filter(({ effect }) => effect === "wtm.chat_open")
    .at(-1)?.reference;
  if (!run.task_id || !reference) return null;
  const [agent, conversationId] = reference.split(":", 2);
  return { taskId: run.task_id, agent, conversationId };
}

function outcomeTitle(kind: InboxKind, run: AutomationRun): string {
  if (kind === "findings") return "Findings to review";
  if (kind === "needs_attention") return "Needs attention";
  if (kind === "noop") return "Nothing to report";
  return runResult(run);
}

function outcomeDetail(run: AutomationRun, last: StepAttempt | undefined): string | null {
  const resting = run.items.find((item) => item.cause);
  const text =
    run.task_error?.message ??
    resultSummary(last?.result) ??
    last?.reply ??
    resting?.cause ??
    (last?.cause ? `${last.step}: ${humanize(last.cause)}` : null);
  return text ? clip(text) : null;
}

function resultSummary(result: unknown): string | null {
  if (!result || typeof result !== "object") return null;
  const { summary, findings } = result as { summary?: unknown; findings?: unknown };
  const count = Array.isArray(findings) ? findings.length : 0;
  const found = count > 0 ? `${count} finding${count === 1 ? "" : "s"}` : null;
  const text = typeof summary === "string" && summary.trim() ? summary : null;
  return [found, text].filter(Boolean).join(": ") || null;
}

/**
 * Under `auto` the classifier's refusals are settled and the agent moves on, so only the run
 * detail lists them. Under `strict` a refusal points at a missing `allow` rule.
 */
const needsOwner = (request: PermissionRequest) =>
  request.kind === "question" || request.resolution === "allowed" || request.mode !== "auto";

function requestEntry(
  entry: AutomationEntry,
  run: AutomationRun,
  policy: ReportPolicy,
  request: PermissionRequest,
  index: number
): InboxEntry {
  const question = request.kind === "question";
  const items = run.items.filter((item) => request.item === undefined || item.id === request.item);
  const attempt = items
    .flatMap((item) => item.steps)
    .find((step) => step.step === request.step && step.attempt === request.attempt);
  const asking = items.find((item) => item.id === request.item);
  return {
    ...runFacts(entry, run),
    key: requestKey(entry.name, run, request, index),
    kind: question ? "question" : "permission",
    title: question
      ? (questionText(request.input) ?? request.tool)
      : `${request.resolution === "denied" ? "Denied" : "Allowed by default"}: ${request.tool}`,
    detail: question ? `Unanswered in ${request.step}` : inputDetail(request),
    target: conversationTarget(
      entry.definition?.steps ?? [],
      asking ? inItemTask(run, asking) : run,
      attempt
    ),
    autoArchived: false,
    notify: policy.notify,
  };
}

/** A question is keyed by what it asks, so a later run or attempt never asks it again. */
function requestKey(
  automation: string,
  run: AutomationRun,
  request: PermissionRequest,
  index: number
): string {
  if (request.kind === "question") {
    const asked = stableHash(JSON.stringify(request.input ?? request.tool));
    return `question:${automation}:${request.item ?? ""}:${request.step}:${asked}`;
  }
  if (request.session_id && request.request_id)
    return `permission:${request.session_id}:${request.request_id}`;
  return `permission:${automation}:${run.id}:${index}`;
}

function questionText(input: unknown): string | null {
  if (!Array.isArray(input)) return null;
  const asked = input
    .map((question: { question?: unknown }) => question?.question)
    .filter((text): text is string => typeof text === "string" && text.trim() !== "");
  return asked.length > 0 ? clip(asked.join(" · ")) : null;
}

function inputDetail({ step, input }: PermissionRequest): string {
  if (input === null || input === undefined) return step;
  return clip(`${step}: ${typeof input === "string" ? input : JSON.stringify(input)}`);
}

function runFacts(entry: AutomationEntry, run: AutomationRun) {
  return {
    automation: entry.name,
    runId: run.id,
    at: run.ended_at_ms ?? runStartedAt(run).getTime(),
    test: run.trigger?.test ?? false,
  };
}

/** The conversation of an agent attempt in its run's task; null without a task, or for a step
 * that works without one. */
export function conversationTarget(
  steps: PipelineStep[],
  run: AutomationRun,
  attempt: StepAttempt | undefined
): ConversationTarget | null {
  const step = steps.find((candidate) => candidate.id === attempt?.step);
  if (!run.task_id || step?.task === "none") return null;
  const agent = step && "agent" in step.kind ? step.kind.agent.agent.id : null;
  const conversationId = isRunActive(run) ? null : (attempt?.conversation_id ?? null);
  return { taskId: run.task_id, agent, conversationId };
}

/** Tasks with an automation item the owner took over and has not handed back. */
export const takenOverTaskIds = (entries: InboxEntry[]): ReadonlySet<string> =>
  new Set(
    entries.flatMap((entry) =>
      entry.kind === "taken_over" && entry.target ? [entry.target.taskId] : []
    )
  );

export function withMarks(entries: InboxEntry[], marks: InboxMarks): InboxItem[] {
  const read = new Set(marks.read);
  const archived = new Set(marks.archived);
  return entries.map((entry) => ({
    ...entry,
    read: read.has(entry.key),
    archived: entry.autoArchived || archived.has(entry.key),
  }));
}

/** Sets or clears a mark; the oldest marks go once there are too many to keep. */
export function mark(
  marks: InboxMarks,
  field: keyof InboxMarks,
  keys: string[],
  on: boolean
): InboxMarks {
  const remaining = marks[field].filter((key) => !keys.includes(key));
  const next = on ? [...remaining, ...keys] : remaining;
  return { ...marks, [field]: next.slice(-MAX_MARKS) };
}

const isPending = (item: InboxItem) => !item.read && !item.archived;

export const unreadCount = (items: InboxItem[]) => items.filter(isPending).length;

/** The Dock badge counts unread entries of automations that notify. */
export const badgeCount = (items: InboxItem[]) =>
  items.filter((item) => isPending(item) && item.notify).length;

/**
 * Unread entries to notify about, remembered in `known` by automation. The entries of an
 * automation loaded for the first time are only remembered, so its history never notifies. An outage
 * keeps its key when another automation comes first among those it affects.
 */
export function freshEntries(
  items: InboxItem[],
  loaded: string[],
  known: Map<string, Set<string>>
): InboxItem[] {
  const firstSeen = new Set(loaded.filter((automation) => !known.has(automation)));
  firstSeen.forEach((automation) => known.set(automation, new Set()));
  return items.filter((item) => {
    const keys = known.get(item.automation);
    if (!keys || [...known.values()].some((seen) => seen.has(item.key))) return false;
    keys.add(item.key);
    return !firstSeen.has(item.automation) && isPending(item) && item.notify;
  });
}

function clip(text: string): string {
  const line = text.trim().replace(/\s+/g, " ");
  return line.length > MAX_DETAIL ? `${line.slice(0, MAX_DETAIL - 1)}…` : line;
}

function stableHash(text: string): string {
  let hash = 5381;
  for (let index = 0; index < text.length; index++) {
    hash = Math.imul(hash, 33) ^ text.charCodeAt(index);
  }
  return (hash >>> 0).toString(36);
}
