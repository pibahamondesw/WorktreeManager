import { invoke } from "@tauri-apps/api/core";
import { AgentId, Task, TaskSurface } from "../types";
import { sessionHasError, TerminalStatus } from "./terminal";
import { ChatInfo, isLive } from "./chat";
import { describeAgent } from "./agents";
import { isWithinPath } from "../platform";

export type AgentActivityState = "working" | "waiting" | "done";

/** Where the agent runs: an embedded surface, or outside the app (Cursor, a terminal). */
export type AgentSurfaceKind = "chat" | "terminal" | "editor" | "opencode" | "external";

/** Agents whose activity is tracked: the CLI agents, and OpenCode embedded. The surface tells an
 * `opencode` chat or terminal apart from the embedded OpenCode web, which share the id. */
type ActivityAgent = AgentId | "opencode";

export interface AgentActivity {
  state: AgentActivityState;
  agent: ActivityAgent;
  surface: AgentSurfaceKind;
  /** A finished or waiting agent stays unread until its task is opened. */
  unread: boolean;
  /** When the reported event happened, in ms; older events never overwrite newer ones. */
  at: number;
  /** A non-blocking question is still unanswered, so the agent keeps waiting on you. */
  openQuestion?: boolean;
  /** The agent waits for an approval rather than an answer. */
  approval?: boolean;
  /** The turn stopped on the usage limit. */
  limited?: boolean;
  /** The turn ended, but background work it started still runs and may wake the agent. */
  background?: boolean;
}

export type AgentActivities = Record<string, AgentActivity>;

export interface AgentEvent {
  state: AgentActivityState;
  agent: ActivityAgent;
  cwd?: string;
  at: number;
  /** Set by embedded sessions, which know their task; external agents are matched by cwd. */
  taskId?: string;
  surface: AgentSurfaceKind;
  /** The user submitted a prompt, which answers any open question. */
  prompt?: boolean;
  /** Codex asked with `request_user_input_async`, which does not block its turn. */
  asyncQuestion?: boolean;
  /** The agent waits for a permission, not for an answer to a question. */
  approval?: boolean;
  /** The turn stopped on the usage limit. */
  limited?: boolean;
  /** The turn ended with background work still running. */
  background?: boolean;
}

export const EMBEDDED_SURFACES: readonly AgentSurfaceKind[] = [
  "chat",
  "terminal",
  "editor",
  "opencode",
];

export const AGENT_ACTIVITY_STATES: readonly AgentActivityState[] = ["working", "waiting", "done"];

export const SYSTEM_SOUNDS = [
  "Basso",
  "Blow",
  "Bottle",
  "Frog",
  "Funk",
  "Glass",
  "Hero",
  "Morse",
  "Ping",
  "Pop",
  "Purr",
  "Sosumi",
  "Submarine",
  "Tink",
] as const;

export type AlertCategory = "done" | "waiting";

export interface AgentAlertSettings {
  /** `null` silences the category. */
  sounds: Record<AlertCategory, string | null>;
  notifications: Record<AlertCategory, boolean>;
}

export const DEFAULT_AGENT_ALERTS: AgentAlertSettings = {
  sounds: { done: "Submarine", waiting: "Ping" },
  notifications: { done: true, waiting: true },
};

export const testAgentNotification = () => invoke<boolean>("agent_test_notification");

export const openAgentNotificationSettings = () => invoke<void>("agent_open_notification_settings");

export function normalizeAgentAlerts(value: unknown): AgentAlertSettings {
  const stored = (value && typeof value === "object" ? value : {}) as Record<string, unknown>;
  const sounds = (stored.sounds ?? {}) as Record<string, unknown>;
  const notifications = (stored.notifications ?? {}) as Record<string, unknown>;
  const sound = (category: AlertCategory) => {
    const chosen = sounds[category];
    if (chosen === null) return null;
    return SYSTEM_SOUNDS.includes(chosen as (typeof SYSTEM_SOUNDS)[number])
      ? (chosen as string)
      : DEFAULT_AGENT_ALERTS.sounds[category];
  };
  const notify = (category: AlertCategory) =>
    typeof notifications[category] === "boolean"
      ? (notifications[category] as boolean)
      : DEFAULT_AGENT_ALERTS.notifications[category];
  return {
    sounds: { done: sound("done"), waiting: sound("waiting") },
    notifications: { done: notify("done"), waiting: notify("waiting") },
  };
}

/** The task whose worktree contains `cwd`; the deepest worktree wins for nested paths. */
export function taskForCwd(tasks: Task[], cwd: string): Task | undefined {
  let best: { task: Task; depth: number } | undefined;
  for (const task of tasks) {
    for (const member of task.members) {
      if (!isWithinPath(cwd, member.path)) continue;
      if (!best || member.path.length > best.depth) best = { task, depth: member.path.length };
    }
  }
  return best?.task;
}

/**
 * The activity an event leads to, or `null` when it changes nothing: it is older than the last
 * one, or an open question is still unanswered. Codex keeps working and ends its turn after an
 * async question, but the task needs input until the user replies.
 */
export function nextActivity(
  current: AgentActivity | undefined,
  event: Omit<AgentEvent, "cwd" | "taskId">,
  viewing: boolean
): AgentActivity | null {
  if (current && current.at > event.at) return null;
  if (current?.openQuestion && !event.prompt && !event.asyncQuestion)
    return { ...current, at: event.at };
  const { state, agent, surface, at } = event;
  const unread = state !== "working" && !viewing;
  const askingAlready = current?.state === "waiting" && !current.approval;
  const approval = state === "waiting" && event.approval && !askingAlready;
  return {
    state,
    agent,
    surface,
    unread,
    at,
    ...(event.asyncQuestion && { openQuestion: true }),
    ...(approval && { approval: true }),
    ...(state === "done" && event.limited && { limited: true }),
    ...(state === "working" && event.background && { background: true }),
  };
}

export function applyAgentEvent(
  activities: AgentActivities,
  taskId: string,
  event: Omit<AgentEvent, "cwd" | "taskId">,
  viewing: boolean
): AgentActivities {
  const next = nextActivity(activities[taskId], event, viewing);
  return next ? { ...activities, [taskId]: next } : activities;
}

/**
 * Only a change into waiting or done deserves a sound or a notification. A repeated "done" is the
 * agent waking for a finished background task and going idle again, not a new result.
 */
export function alertsFor(
  current: AgentActivity | undefined,
  next: AgentActivity | null
): AlertCategory | null {
  if (!next || next.state === "working") return null;
  const unchanged = current?.state === next.state && current.openQuestion === next.openQuestion;
  return unchanged && (current?.openQuestion || next.state === "done") ? null : next.state;
}

/** Opening a task reads it and clears a usage limit; the agent stays known for its icon. */
export function markTaskSeen(activities: AgentActivities, taskId: string): AgentActivities {
  const activity = activities[taskId];
  if (!activity || (!activity.unread && !activity.limited)) return activities;
  const seen = { ...activity, unread: false };
  delete seen.limited;
  return { ...activities, [taskId]: seen };
}

export function pruneActivities(activities: AgentActivities, tasks: Task[]): AgentActivities {
  const ids = new Set(tasks.map((task) => task.id));
  const stale = Object.keys(activities).filter((id) => !ids.has(id));
  if (stale.length === 0) return activities;
  const next = { ...activities };
  for (const id of stale) delete next[id];
  return next;
}

/**
 * An embedded session that is no longer running can't be working or waiting: it was closed or
 * interrupted before its agent reported the end of the turn. Terminal starts are not broadcast,
 * so only a terminal's exit counts.
 */
export function endStaleSessions(
  activities: AgentActivities,
  sessions: Record<string, TerminalStatus>
): AgentActivities {
  const ended = (taskId: string, surface: AgentSurfaceKind) => {
    const session = sessions[taskId];
    if (session) return session.kind === "exited";
    return surface !== "terminal";
  };
  const stale = Object.entries(activities).filter(
    ([taskId, activity]) =>
      activity.state !== "done" &&
      EMBEDDED_SURFACES.includes(activity.surface) &&
      ended(taskId, activity.surface)
  );
  if (stale.length === 0) return activities;
  const next = { ...activities };
  for (const [taskId] of stale) delete next[taskId];
  return next;
}

type ChatActivity = Pick<ChatInfo, "status" | "waiting" | "backgroundAgents" | "backgroundWork">;

/** The turn ended, but background work such as a command still runs. */
export const isChatInBackground = (chat: ChatActivity) =>
  chat.status.kind === "idle" && !chat.backgroundAgents && !!chat.backgroundWork;

export const isChatWorking = (chat: ChatActivity) =>
  chat.status.kind === "busy" ||
  (chat.status.kind === "idle" && chat.backgroundAgents) ||
  isChatInBackground(chat);

/**
 * Embedded chats report their state directly, so their hook events are ignored. A chat works
 * while its turn runs or its background subagents do, and is done once both have ended. An idle
 * compaction the app starts on its own is neither: it raises no alerts or automation events.
 */
export function chatActivityEvent(
  previous: ChatActivity | undefined,
  chat: ChatInfo,
  at: number
): Omit<AgentEvent, "cwd" | "taskId"> | "end" | null {
  const base = { agent: chat.agent, surface: "chat" as const, at };
  if (!isLive(chat.status)) return "end";
  if (chat.waiting)
    return previous?.waiting ? null : { ...base, state: "waiting", approval: !!chat.approval };
  if (chat.idleCompaction) return null;
  if (isChatWorking(chat)) {
    const background = isChatInBackground(chat);
    return previous &&
      isChatWorking(previous) &&
      !previous.waiting &&
      isChatInBackground(previous) === background
      ? null
      : { ...base, state: "working", background };
  }
  if (chat.status.kind === "idle" && previous && (isChatWorking(previous) || previous.waiting))
    return { ...base, state: "done", limited: chat.limitResetsAt !== undefined };
  return null;
}

const needsAttention = (activity: AgentActivity | undefined) =>
  !!activity && activity.unread && activity.state !== "working";

/** Tasks whose alert is now stale: they were read, went back to work, ended or were deleted. */
export function settledAlerts(previous: AgentActivities, next: AgentActivities): string[] {
  return Object.keys(previous).filter(
    (taskId) => needsAttention(previous[taskId]) && !needsAttention(next[taskId])
  );
}

/** The Dock badge counts only unread tasks whose agent is still waiting on you. */
export function pendingInputCount(activities: AgentActivities): number {
  return Object.values(activities).filter(
    (activity) => activity.unread && activity.state === "waiting"
  ).length;
}

/**
 * Whether an embedded surface other than a chat (the backend tracks chat turns itself) has an
 * agent mid-turn, including one waiting on you; quitting the app would end it.
 */
export function surfaceTurnInProgress(activities: AgentActivities): boolean {
  return Object.values(activities).some(
    (activity) =>
      activity.surface !== "chat" &&
      EMBEDDED_SURFACES.includes(activity.surface) &&
      activity.state !== "done"
  );
}

/** In priority order: what stopped the agent, what it waits on, then work, idle and ended sessions. */
export type TaskIndicator =
  | "error"
  | "limited"
  | "approval"
  | "input"
  | "preparing"
  | "working"
  | "background"
  | "idle"
  | "ended";

export function taskIndicator(
  activity: AgentActivity | undefined,
  session: TerminalStatus | undefined,
  preparing = false
): TaskIndicator | null {
  if (sessionHasError(session)) return session?.limited ? "limited" : "error";
  if (activity?.state === "waiting") return activity.approval ? "approval" : "input";
  if (activity?.state === "done" && activity.limited) return "limited";
  if (preparing) return "preparing";
  if (activity?.state === "working") return activity.background ? "background" : "working";
  if (session?.kind === "running" || activity?.unread) return "idle";
  if (session?.kind === "exited") return "ended";
  return null;
}

/** Palette order: errors, then what waits on you, idle sessions, then work. */
export const INDICATOR_RANK: Record<TaskIndicator, number> = {
  error: 4,
  limited: 3,
  approval: 3,
  input: 3,
  idle: 2,
  preparing: 1,
  working: 1,
  background: 1,
  ended: 0,
};

/** Workspace rollup order: a working agent outranks idle sessions so its pulse stays visible. */
const ROLLUP_RANK: Record<TaskIndicator, number> = {
  error: 4,
  limited: 3,
  approval: 3,
  input: 3,
  preparing: 2,
  working: 2,
  background: 2,
  idle: 1,
  ended: 0,
};

export function strongestIndicator(indicators: (TaskIndicator | null)[]): TaskIndicator | null {
  return indicators.reduce<TaskIndicator | null>(
    (best, indicator) =>
      indicator && (!best || ROLLUP_RANK[indicator] > ROLLUP_RANK[best]) ? indicator : best,
    null
  );
}

/** A pending approval or answer, or an unread result, waits for you; work and seen idle don't. */
export function awaitsYou(
  activity: AgentActivity | undefined,
  session: TerminalStatus | undefined
): boolean {
  const indicator = taskIndicator(activity, session);
  if (indicator === "error" || indicator === "limited") return false;
  return indicator === "approval" || indicator === "input" || needsAttention(activity);
}

/** Errors also need action, but they last until the next prompt, so only they never recede. */
export const needsAction = (
  activity: AgentActivity | undefined,
  session: TerminalStatus | undefined
) => sessionHasError(session) || awaitsYou(activity, session);

export const INDICATOR_LABELS: Record<TaskIndicator, string> = {
  error: "Agent error requires attention",
  limited: "Agent reached its usage limit",
  approval: "Agent needs your approval",
  input: "Agent needs your input",
  preparing: "Setting up task",
  working: "Agent working",
  background: "Agent waiting on background work",
  idle: "Agent session active",
  ended: "Agent session ended",
};

export const activityAgentLabel = (agent: ActivityAgent) =>
  agent === "opencode" ? "OpenCode" : describeAgent(agent).label;

export interface NotificationTarget {
  taskId: string;
  surface: AgentSurfaceKind;
  agent: ActivityAgent;
  /** The automation Inbox entry the notification announces; the Inbox opens it. */
  inboxEntry?: string;
}

export function embeddedSurface(
  target: Pick<NotificationTarget, "surface" | "agent">
): TaskSurface | null {
  if (target.surface === "opencode") return { kind: "opencode" };
  if (target.surface === "chat" || target.surface === "terminal")
    return { kind: target.surface, agent: target.agent };
  if (target.surface === "editor") return { kind: "editor" };
  return null;
}

export function notificationFor(
  task: Task,
  event: Pick<AgentEvent, "state" | "agent" | "surface" | "approval" | "limited">
) {
  const subject = task.linearIssueIdentifier
    ? `${task.linearIssueIdentifier} · ${task.linearIssueTitle ?? task.branchName}`
    : task.branchName;
  const agent = activityAgentLabel(event.agent);
  const title =
    event.state === "waiting"
      ? `${agent} needs your ${event.approval ? "approval" : "input"}`
      : event.limited
        ? `${agent} reached its usage limit`
        : `${agent} finished`;
  const target: NotificationTarget = {
    taskId: task.id,
    surface: event.surface,
    agent: event.agent,
  };
  return { title, body: subject, target };
}

/** `otherApp`: another WorktreeManager build or profile receives the events, at `target`. */
export type HooksState =
  | { state: "missing" | "outdated" | "installed" }
  | { state: "otherApp"; target: string };

export type AgentHooksStatus = Partial<Record<AgentId, HooksState>>;

export const agentHooksStatus = () => invoke<AgentHooksStatus>("agent_hooks_status");
export const installAgentHooks = (agent: AgentId, replaceOtherApp = false) =>
  invoke<void>("agent_hooks_install", { agent, replaceOtherApp });
export const removeAgentHooks = (agent: AgentId) => invoke<void>("agent_hooks_remove", { agent });
export const previewSound = (sound: string) =>
  invoke<void>("agent_attention", { sound, notification: null });
