import { updateBinding, type Shortcut } from "../shortcuts/catalog";
import { syncNativeShortcuts, setShortcutOverrides } from "../shortcuts/runtime";
import {
  githubPrStatus,
  invalidateGithubRepo,
  prKey,
  refreshGithubPrs,
  refreshGithubRepo,
  setPrReadyPending,
} from "./github";
import { invoke } from "@tauri-apps/api/core";
import { v4 as uuid, validate as isUuid } from "uuid";
import {
  AgentId,
  PullRequestInfo,
  AppState,
  Task,
  TaskMember,
  Workspace,
  EditorApp,
  EDITOR_CONFIG_PATHS,
  ALWAYS_COPIED_CONFIG_PATHS,
  VaultConfig,
} from "../types";
import { isAbsolutePath, joinPath } from "../platform";
import { compareTaskPins, linearIssueUrl } from "../utils";
import { LinearService, MarkedIssueInput, NewIssueInput } from "./linear";
import { linearFailureOf } from "./linearFailure";
import { taskLinearStore } from "./taskLinear";
import { canAutoShelve } from "./taskShelf";
import { emitAppEvent, taskAppEvent } from "./automationEvents";
import { persist } from "./store";
import { persistedEntries } from "./preferences";
import {
  appendTaskNoteEntry,
  archiveTaskNote,
  ensureTaskNote,
  taskNoteFileName,
  taskNotePath,
} from "./notes";
import {
  effectiveFirstPromptTemplate,
  firstPromptProblem,
  firstPromptVariables,
  renderFirstPrompt,
  seededMessage,
} from "./firstPrompt";
import { closeTaskSessions } from "./taskSessions";
import {
  ChatTab,
  chatConversationDigest,
  chatHistory,
  chatRewindPreview,
  chatSessionArchive,
  chatSessionRename,
  chatShell,
  chatTabClose,
  chatTabs,
  chatUserMessages,
  HistoryAction,
  MAIN_TAB,
} from "./chat";
import { loadSessions } from "./taskConversations";
import { issueTokenUsage, runTokenUsage, taskTokenUsage } from "./tokenUsage";
import { requestChatReattach } from "../embedded/chatReattach";
import { VaultAgent, VAULT_AGENT_LABELS } from "./vault";
import {
  SETUP_STAGES,
  SetupStatus,
  DetectedSetupPlan,
  DetectedStep,
  initializeTaskSetup,
  getTaskSetup,
  hasWaitingSetup,
  updateTaskSetup,
  updateSetupStep,
  planRepoSetup,
  beginSetupRun,
  endSetupRun,
  clearTaskSetup,
} from "./taskSetup";
import {
  PhaseScript,
  ResolvedScripts,
  SCRIPT_SOURCE_LABELS,
  ScriptSource,
  approveScripts,
  isHashApproved,
  isScriptTrusted,
  phaseScript,
  scriptEnv,
  scriptSession,
} from "./repoScripts";
import {
  clearRepoStarts,
  checkoutStartApproved,
  finishRepoStart,
  getRepoStart,
  getRepoStarts,
  isStartActive,
  markStartStopping,
  RepoStartState,
  RepoStartStatus,
  updateRepoStart,
} from "./repoStart";
import { scriptCancel } from "./terminal";
import { tauriWorktreeLifecycle, WorktreeLifecycle } from "./worktreeLifecycle";

const MESSAGE_PREVIEW_LENGTH = 200;

const clippedText = (text: string) =>
  text.length > MESSAGE_PREVIEW_LENGTH ? `${text.slice(0, MESSAGE_PREVIEW_LENGTH)}…` : text;

export type TaskReady = (task: Task) => Promise<boolean>;

function replaceTask(tasks: Task[], task: Task) {
  return tasks.map((item) => (item.id === task.id ? task : item));
}

/** A task the user pulls out of Finished stays out of the automatic moves. */
function outOfAutoShelf(task: Task): Partial<Task> {
  return task.shelvedAt !== undefined ? { autoShelve: false } : {};
}

export class OperationError extends Error {
  code: string;
  details?: unknown;
  constructor(code: string, message: string, details?: unknown) {
    super(message);
    this.code = code;
    this.details = details;
  }
}

export interface OperationErrorDetails {
  teardown_needs_approval: {
    scripts: { repoName: string; source: ScriptSource; script: string }[];
  };
  create_failed: { completedMembers: TaskMember[]; failedMembers: FailedMember[] };
}

interface FailedMember extends TaskMember {
  reason: string;
}

function failureMessage(summary: string, failed: FailedMember[]) {
  return [
    summary,
    ...failed.map(({ repoName, path, reason }) => `Failed: ${repoName} · ${path}\n${reason}`),
  ].join("\n");
}

export function operationErrorDetails<Code extends keyof OperationErrorDetails>(
  error: unknown,
  code: Code
): OperationErrorDetails[Code] | null {
  return error instanceof OperationError && error.code === code
    ? (error.details as OperationErrorDetails[Code])
    : null;
}

export interface CreateTaskInput {
  workspaceId: string;
  branchName: string;
  repoIds?: string[];
  linearIssue?: {
    id: string;
    identifier: string;
    title: string;
    projectId?: string;
    projectName?: string;
  };
  /** Moves the linked issue to In Progress once the task exists; by default, when the workspace has Linear. */
  startIssue?: boolean;
  /** The automation that creates the task. */
  automationId?: string;
  /** Ref each repository's new branch starts from, by repository id. */
  baseRefs?: Record<string, string>;
  /** Uses `branchName` as given, without the owner's prefix or a suffix when it is taken. */
  exactBranch?: boolean;
}

/** A message the owner would type in the task's chat, sent on their behalf. */
export interface TaskChatInput {
  agent: AgentId;
  message: string;
  model?: string;
  effort?: string;
  /** Names a new conversation; agents that cannot name one leave it unnamed. */
  name?: string;
  /** Holds a new conversation's replies to this JSON schema; needs `wait`. */
  schema?: Record<string, unknown>;
  /** Waits for the turn to end and returns its reply. */
  wait?: boolean;
  /** Continues this chat tab instead of opening a new one. */
  tab?: string;
  /** Values for the first-prompt template beyond the task's own, such as an automation's. */
  variables?: Record<string, string>;
  withTemplate?: boolean;
  /** Another agent launches it: its chat shows the conversation as a subagent. */
  subagent?: boolean;
  /** The chat tab launching the subagent, which a new conversation links back to. */
  parent?: ChatTabRef;
}

/** A task's chat tab and the agent running in it. */
export interface ChatTabRef {
  taskId: string;
  agent: AgentId;
  tab: string;
}

export interface TaskChat {
  taskId: string;
  agent: AgentId;
  tab: string;
  sessionId: string;
  conversationId: string;
  /** The message went to the tab's chat still running. */
  continued: boolean;
  /** The launching chat shows this conversation as a subagent; see `ChatItem.subagentLaunch`. */
  subagent?: true;
  name?: string;
  reply?: unknown;
}

export interface DeleteOptions {
  deleteWorktrees: boolean;
  force?: boolean;
  /** Delete without running repository teardown scripts. */
  skipTeardown?: boolean;
  /** Approve the repository teardown scripts shown to the user before running them. */
  approveTeardown?: boolean;
}

/** How a repository's setup should run again after the task exists; the `approve` choices trust
 * the shown repository script or detected setup before running it. */
export type SetupRetry = "retry" | "detected" | "approve" | "approve-detected";

/** `unprepared` failed before running anything, so a setup that waited for review still does. */
type SetupOutcome = "waiting" | "unprepared" | "ran";

interface RepoSetupRun {
  choice: SetupRetry;
  /** Setup runs on its own only for a new branch from the default branch; unknown after a restart. */
  defaultCheckout?: boolean;
  /** What the waiting step showed; an approval applies only while the content still matches. */
  reviewed?: string;
  progress?: (message: string) => void;
  detectedPlan?: DetectedSetupPlan | null;
}

const TEARDOWN_TIMEOUT_SECS = 300;

type SetupSteps = { stage: string; status: string }[];

type Teardown = { task: Task; member: TaskMember; script: PhaseScript };

type RepoScriptsResolution = { resolved: ResolvedScripts } | { error: string };

function repoScriptsResolution(
  lifecycle: WorktreeLifecycle,
  path: string
): Promise<RepoScriptsResolution> {
  return lifecycle.readScripts(path).then(
    (resolved) => ({ resolved }),
    (error) => ({ error: typeof error === "string" ? error : "Could not read setup scripts." })
  );
}

async function scriptTrusted(member: TaskMember, script: PhaseScript, approve: boolean) {
  if (approve && script.hash) await approveScripts(member.localPath, [script.hash]);
  return isScriptTrusted(member.localPath, script);
}

async function detectedSetupTrusted(
  member: TaskMember,
  { approvalHash }: DetectedSetupPlan,
  approve: boolean
) {
  if (!approvalHash) return true;
  if (approve) await approveScripts(member.localPath, [approvalHash]);
  return isHashApproved(member.localPath, approvalHash);
}

/** The commands a detected plan runs, grouped under their stage in the order they run. */
function detectedSetupCommands(plan: DetectedSetupPlan | null) {
  const groups = (plan?.steps ?? [])
    .filter((step) => step.commands?.length)
    .map((step) => [`# ${SETUP_STAGES[step.stage]}`, ...step.commands!].join("\n"));
  return groups.length ? groups.join("\n\n") : undefined;
}

function awaitSetupApproval(
  task: Task,
  member: TaskMember,
  warnings: OperationWarning[],
  steps: SetupSteps,
  { stage, source, message, details, content }: SetupReview & { message: string }
) {
  planRepoSetup(task.id, member.repoId, [stage], source);
  warnings.push({ stage, repoId: member.repoId, message });
  steps.push({ stage, status: "waiting" });
  updateSetupStep(task.id, member.repoId, stage, "waiting", warnings, details, content);
}

interface SetupReview {
  stage: "script" | "detected";
  source?: ScriptSource;
  details?: string;
  content: string;
}

const FOREIGN_CHECKOUT_REVIEW =
  "This checkout does not start from the default branch; review it before its setup runs.";

function scriptStatus(code: number | null): SetupStatus {
  return code === 0 ? "completed" : code === null ? "cancelled" : "error";
}

/** A task repository that declares a start script, or whose config could not be read. */
interface StartRequest {
  taskId: string;
  cancelled?: boolean;
  registered?: Promise<void>;
}

export interface RepoStartInfo {
  variants?: string[];
  variant?: string;
  repoId: string;
  repoName: string;
  /** Null until it is started. */
  status: RepoStartStatus | null;
  message?: string;
}

export interface OperationWarning {
  stage: string;
  message: string;
  repoId?: string;
}

export interface OperationResult<T> {
  data: T;
  warnings: OperationWarning[];
  setup?: { repoId: string; steps: { stage: string; status: string }[] }[];
}

const EMPTY_SCRIPTS: ResolvedScripts = {
  present: true,
  source: null,
  setup: null,
  setupHash: null,
  teardown: null,
  teardownHash: null,
  starts: [],
};

export function operationError(error: unknown): OperationError {
  return error instanceof OperationError
    ? error
    : new OperationError(
        "operation_failed",
        "The operation failed. Inspect the app and retry explicitly."
      );
}

function chatFailure(error: unknown): never {
  throw new OperationError("chat_failed", String(error));
}

function tokenUsageFailure(error: unknown): never {
  throw new OperationError("token_usage_failed", String(error));
}

/**
 * Linear's own messages say what failed; they never carry the credential. The details keep the
 * kind of failure for the automations.
 */
function linearFailure<T>(request: Promise<T>): Promise<T> {
  return request.catch((error: unknown) => {
    throw new OperationError(
      "linear_failed",
      error instanceof Error ? error.message : "The Linear request failed.",
      linearFailureOf(error)
    );
  });
}

function assertFirstPromptTemplate(template: string | undefined) {
  const problem = template ? firstPromptProblem(template) : null;
  if (problem) throw new OperationError("invalid_params", problem);
}

export class Operations {
  private pending: Promise<unknown> = Promise.resolve();
  private readyRequests = new Map<string, Promise<void>>();
  private deletingTaskIds = new Set<string>();
  private deletingWorkspaceIds = new Set<string>();
  /** Worktrees being created outside the queue, not yet owned by a saved task. */
  private creations = new Set<{ workspaceId: string; members: TaskMember[] }>();
  private issueUpdates = new Map<string, Promise<unknown>>();
  /** Repository setups being rerun, by `taskId:repoId`, so a double click cannot start two. */
  private setupReruns = new Set<string>();
  /** Start scripts being read before they run, by `taskId:repoId`. */
  private startRequests = new Map<string, StartRequest>();
  readonly getState: () => AppState;
  private publish: (state: AppState) => void;
  private getEditor: () => EditorApp;
  private save: typeof persist;
  private lifecycle: WorktreeLifecycle;

  constructor(
    getState: () => AppState,
    publish: (state: AppState) => void,
    getEditor: () => EditorApp,
    save = persist,
    lifecycle = tauriWorktreeLifecycle
  ) {
    this.getState = getState;
    this.publish = publish;
    this.getEditor = getEditor;
    this.save = save;
    this.lifecycle = lifecycle;
  }

  private enqueue<T>(run: () => Promise<T>): Promise<T> {
    const result = this.pending.then(run);
    this.pending = result.catch(() => {});
    return result;
  }

  /** Orders a task's Linear changes without holding the shared queue during their requests. */
  private enqueueIssueUpdate<T>(taskId: string, run: () => Promise<T>): Promise<T> {
    const result = (this.issueUpdates.get(taskId) ?? Promise.resolve()).then(run);
    const settled = result
      .catch(() => {})
      .finally(() => {
        if (this.issueUpdates.get(taskId) === settled) this.issueUpdates.delete(taskId);
      });
    this.issueUpdates.set(taskId, settled);
    return result;
  }

  private read<T>(select: () => T): Promise<T> {
    return this.enqueue(async () => select());
  }

  markPrReady(taskId: string, pr: PullRequestInfo): Promise<void> {
    const key = prKey(pr);
    const active = this.readyRequests.get(key);
    if (active) return active;
    setPrReadyPending(pr, true);
    const request = (async () => {
      const task = this.getState().tasks.find((task) => task.id === taskId);
      const workspace = this.getState().workspaces.find(
        (workspace) => workspace.id === task?.workspaceId
      );
      if (!task?.linearIssueId || !workspace?.linearApiKey) {
        throw new OperationError(
          "invalid_input",
          "The pull request is no longer linked to this task."
        );
      }
      const info = await taskLinearStore.refreshIssues(workspace, [task.linearIssueId], true);
      const linked = info[task.linearIssueId]?.prs ?? [];
      if (
        !linked.some((candidate) => prKey(candidate) === key) ||
        this.getState().tasks.find((current) => current.id === taskId)?.linearIssueId !==
          task.linearIssueId ||
        this.getState().workspaces.find((current) => current.id === workspace.id)?.linearApiKey !==
          workspace.linearApiKey
      ) {
        throw new OperationError(
          "invalid_input",
          "The pull request is no longer linked to this task."
        );
      }
      const status = githubPrStatus(pr);
      if (!status || status.state !== "open" || !status.isDraft) {
        throw new OperationError(
          "invalid_input",
          "Refresh the pull request before marking it ready."
        );
      }
      await invoke("github_pr_ready", { repoSlug: pr.repoSlug.toLowerCase(), prNumber: pr.number });
      invalidateGithubRepo(pr.repoSlug, pr);
      await refreshGithubRepo(pr.repoSlug);
    })().finally(() => {
      this.readyRequests.delete(key);
      setPrReadyPending(pr, false);
    });
    this.readyRequests.set(key, request);
    return request;
  }

  /** Marks ready the PR with this URL, loading its status first since no view may have. */
  async markPrReadyByUrl(taskId: string, url: string): Promise<PullRequestInfo> {
    const task = this.liveTask(taskId);
    const workspace = this.workspace(task.workspaceId);
    const wanted = url.replace(/\/+$/, "").toLowerCase();
    const info = task.linearIssueId
      ? await linearFailure(taskLinearStore.refreshIssues(workspace, [task.linearIssueId], true))
      : {};
    const pr = info[task.linearIssueId ?? ""]?.prs.find(
      (item) => item.url.toLowerCase() === wanted
    );
    if (!pr)
      throw new OperationError(
        "not_found",
        "No pull request of this task's Linear issue has that URL."
      );
    await refreshGithubPrs([pr], true);
    await this.markPrReady(taskId, pr).catch((error: unknown) => {
      throw error instanceof OperationError
        ? error
        : new OperationError("github_failed", String(error));
    });
    return pr;
  }

  private async write(patch: Partial<AppState>) {
    try {
      await this.save(persistedEntries(patch));
    } catch {
      throw new OperationError(
        "persist_failed",
        "Could not save changes; the app record was retained."
      );
    }
    this.publish({ ...this.getState(), ...patch });
  }

  change(build: (state: AppState) => Partial<AppState>) {
    return this.enqueue(() => this.write(build(this.getState())));
  }

  updateShortcut(id: string, values: Shortcut[] | null, reassign = false) {
    return this.enqueue(async () => {
      const previous = this.getState().shortcutOverrides ?? {};
      const next = updateBinding(previous, id, values, reassign);
      if (JSON.stringify(previous) === JSON.stringify(next)) return;
      await syncNativeShortcuts(next);
      try {
        await this.write({ shortcutOverrides: next });
      } catch (error) {
        await syncNativeShortcuts(previous);
        throw error;
      }
      setShortcutOverrides(next);
    });
  }

  resetShortcuts() {
    return this.enqueue(async () => {
      const previous = this.getState().shortcutOverrides ?? {};
      await syncNativeShortcuts({});
      try {
        await this.write({ shortcutOverrides: {} });
      } catch (error) {
        await syncNativeShortcuts(previous);
        throw error;
      }
      setShortcutOverrides({});
    });
  }

  updateVault(vault: VaultConfig) {
    return this.enqueue(async () => {
      if (vault.enabled && !isAbsolutePath(vault.path ?? "")) {
        throw new OperationError("invalid_input", "An enabled vault needs an absolute path.");
      }
      // Save first: global agent setup is optional and must not undo a usable vault.
      await this.write({ vault });
      await this.syncVaultAgents(vault, false);
    });
  }

  updateFirstPromptTemplate(template: string) {
    return this.enqueue(async () => {
      assertFirstPromptTemplate(template);
      await this.write({ firstPromptTemplate: template });
    });
  }

  /**
   * The first message a new conversation in the task starts with, from the workspace's
   * template or the global one; null when neither is set or it renders empty.
   */
  async firstPrompt(taskId: string, extra: Record<string, string> = {}): Promise<string | null> {
    const task = this.task(taskId);
    const workspace = this.workspace(task.workspaceId);
    const template = effectiveFirstPromptTemplate(
      this.getState().firstPromptTemplate,
      workspace.firstPromptTemplate
    );
    if (!template.trim()) return null;
    const needsDescription = firstPromptVariables(template).includes("issue.description");
    const description =
      needsDescription && task.linearIssueId ? await this.issueDescription(task) : "";
    const values: Record<string, string> = {
      "issue.identifier": task.linearIssueIdentifier ?? "",
      "issue.title": task.linearIssueTitle ?? "",
      "issue.description": description,
      "issue.url": task.linearIssueIdentifier
        ? linearIssueUrl(task.linearIssueIdentifier, workspace.linearOrgUrlKey)
        : "",
      "issue.project": task.linearProjectName ?? "",
      "task.id": task.id,
      "task.branch": task.branchName,
      "workspace.name": workspace.name,
      repos: task.members.map((member) => `- ${member.repoName}: ${member.path}`).join("\n"),
      "note.path": taskNotePath(this.getState().vault, task) ?? "",
      ...extra,
    };
    return renderFirstPrompt(template, values) || null;
  }

  /** Best-effort: a prompt without the description beats a conversation that cannot start. */
  private async issueDescription(task: Task): Promise<string> {
    try {
      const issue = await this.linear(task.workspaceId).getIssue(task.linearIssueId!);
      return issue.description ?? "";
    } catch {
      return "";
    }
  }

  repairVaultAgents(agent?: VaultAgent) {
    return this.enqueue(() =>
      this.syncVaultAgents(this.getState().vault, true, agent ? [agent] : undefined)
    );
  }

  private async syncVaultAgents(
    vault: VaultConfig,
    repair: boolean,
    agents: VaultAgent[] = ["codex", "claude"]
  ) {
    if (vault.enabled && !isAbsolutePath(vault.path ?? "")) {
      throw new OperationError(
        "invalid_input",
        "Configure an absolute vault path in settings before repairing agent setup."
      );
    }
    const failures: string[] = [];
    // Attempt both agents even when one fails, and expose every partial result.
    for (const agent of agents) {
      try {
        await invoke("sync_vault_agent", {
          agent,
          vaultPath: vault.enabled ? vault.path : null,
          repair,
        });
      } catch (error) {
        failures.push(`${VAULT_AGENT_LABELS[agent]}: ${String(error)}`);
      }
    }
    if (failures.length) {
      throw new OperationError(
        "vault_agent_setup_failed",
        `Vault settings were saved, but agent ${vault.enabled ? "setup" : "cleanup"} failed: ${failures.join("; ")}. Retry from vault settings${vault.enabled ? " or Dependencies" : ""}.`
      );
    }
  }

  refresh(load: (getState: () => AppState) => Promise<AppState>) {
    return this.enqueue(async () => {
      const state = await load(this.getState);
      this.publish(state);
      return state;
    });
  }

  workspace(id: string) {
    const workspace = this.getState().workspaces.find((item) => item.id === id);
    if (!workspace) throw new OperationError("not_found", "Workspace not found.");
    return workspace;
  }

  task(id: string) {
    const task = this.getState().tasks.find((item) => item.id === id);
    if (!task) throw new OperationError("not_found", "Task not found.");
    return task;
  }

  private liveTask(id: string) {
    if (this.deletingTaskIds.has(id))
      throw new OperationError("task_deleting", "This task is being deleted.");
    return this.task(id);
  }

  private liveWorkspace(id: string) {
    if (this.deletingWorkspaceIds.has(id))
      throw new OperationError("workspace_deleting", "This workspace is being deleted.");
    return this.workspace(id);
  }

  setTaskPinned(id: string, pinned: boolean) {
    return this.change((state) => {
      const task = this.liveTask(id);
      if ((task.pinOrder !== undefined) === pinned) return {};
      const pins = state.tasks.filter(
        (item) => item.workspaceId === task.workspaceId && item.pinOrder !== undefined
      );
      const pinOrder = pinned ? Math.max(-1, ...pins.map((item) => item.pinOrder!)) + 1 : undefined;
      return { tasks: state.tasks.map((item) => (item.id === id ? { ...item, pinOrder } : item)) };
    });
  }

  setTaskShelved(id: string, shelved: boolean) {
    return this.change((state) => {
      const task = this.liveTask(id);
      if ((task.shelvedAt !== undefined) === shelved) return {};
      const change: Partial<Task> = shelved
        ? { shelvedAt: new Date().toISOString(), snoozedUntil: undefined }
        : { shelvedAt: undefined };
      return { tasks: replaceTask(state.tasks, { ...task, ...outOfAutoShelf(task), ...change }) };
    });
  }

  snoozeTask(id: string, until: string | null) {
    if (until !== null && Number.isNaN(Date.parse(until)))
      return Promise.reject(new OperationError("invalid_params", "Snooze needs a valid date."));
    return this.change((state) => {
      const task = this.liveTask(id);
      const change: Partial<Task> =
        until === null
          ? { snoozedUntil: undefined }
          : { ...outOfAutoShelf(task), snoozedUntil: until, shelvedAt: undefined };
      return { tasks: replaceTask(state.tasks, { ...task, ...change }) };
    });
  }

  setTaskAutoShelve(id: string, enabled: boolean) {
    return this.change((state) => {
      const task = this.liveTask(id);
      return {
        tasks: replaceTask(state.tasks, { ...task, autoShelve: enabled ? undefined : false }),
      };
    });
  }

  /** Saves when tasks were last visited or worked on by an agent, ignoring older times. */
  recordTaskActivity(activity: Record<string, string>) {
    return this.change((state) => {
      const isNewer = (task: Task, at: string | undefined) =>
        at !== undefined &&
        !this.deletingTaskIds.has(task.id) &&
        Date.parse(at) > (Date.parse(task.lastActiveAt ?? "") || 0);
      if (!state.tasks.some((task) => isNewer(task, activity[task.id]))) return {};
      return {
        tasks: state.tasks.map((task) =>
          isNewer(task, activity[task.id]) ? { ...task, lastActiveAt: activity[task.id] } : task
        ),
      };
    });
  }

  /** Moves to Finished the tasks the automatic rules picked that still qualify. */
  shelveTasks(ids: string[]) {
    return this.change((state) => {
      const now = Date.now();
      const shelvedAt = new Date(now).toISOString();
      const picked = new Set(ids.filter((id) => !this.deletingTaskIds.has(id)));
      return {
        tasks: state.tasks.map((task) =>
          picked.has(task.id) && canAutoShelve(task, now) ? { ...task, shelvedAt } : task
        ),
      };
    });
  }

  setTaskAgent(id: string, agent: AgentId) {
    return this.enqueue(async () => {
      if (this.liveTask(id).agent === agent) return;
      await this.write({
        tasks: this.getState().tasks.map((item) => (item.id === id ? { ...item, agent } : item)),
      });
    });
  }

  reorderPinnedTasks(id: string, targetId: string) {
    return this.change((state) => {
      const task = this.liveTask(id);
      const target = this.liveTask(targetId);
      if (
        task.workspaceId !== target.workspaceId ||
        task.pinOrder === undefined ||
        target.pinOrder === undefined
      ) {
        throw new OperationError(
          "invalid_params",
          "Only pinned tasks in the same workspace can be reordered."
        );
      }
      const pins = state.tasks
        .filter((item) => item.workspaceId === task.workspaceId && item.pinOrder !== undefined)
        .sort(compareTaskPins);
      const from = pins.findIndex((item) => item.id === id);
      const to = pins.findIndex((item) => item.id === targetId);
      pins.splice(to, 0, ...pins.splice(from, 1));
      const positions = new Map(pins.map((item, index) => [item.id, index]));
      return {
        tasks: state.tasks.map((item) =>
          positions.has(item.id) ? { ...item, pinOrder: positions.get(item.id)! } : item
        ),
      };
    });
  }

  private async validateWorkspace(workspace: Workspace) {
    if (!workspace.name.trim() || !workspace.repos.length) {
      throw new OperationError(
        "invalid_params",
        "A workspace needs a name and at least one repository."
      );
    }
    if (new Set(workspace.repos.map((repo) => repo.id)).size !== workspace.repos.length) {
      throw new OperationError("invalid_params", "Repository IDs must be unique.");
    }
    assertFirstPromptTemplate(workspace.firstPromptTemplate);
    await this.lifecycle.validateRepos(workspace.repos).catch((error) => {
      throw new OperationError(
        "invalid_repositories",
        `Repositories must be distinct Git repositories with absolute, non-overlapping worktree directories.\n${failureCause(error)}`
      );
    });
  }

  addWorkspace(workspace: Workspace, select = true) {
    return this.enqueue(async () => {
      await this.validateWorkspace(workspace);
      if (this.getState().workspaces.some((item) => item.id === workspace.id)) {
        throw new OperationError("conflict", "Workspace already exists.");
      }
      await this.write({
        workspaces: [...this.getState().workspaces, workspace],
        ...(select ? { selectedWorkspaceId: workspace.id } : {}),
      });
      return workspace;
    });
  }

  /** Moves a workspace to the place another one has in the sidebar. */
  reorderWorkspaces(id: string, targetId: string) {
    return this.change((state) => {
      const from = state.workspaces.indexOf(this.workspace(id));
      const to = state.workspaces.indexOf(this.workspace(targetId));
      if (from === to) return {};
      const workspaces = [...state.workspaces];
      workspaces.splice(to, 0, ...workspaces.splice(from, 1));
      return { workspaces };
    });
  }

  updateWorkspace(
    id: string,
    patch: Partial<
      Pick<Workspace, "name" | "repos" | "linearApiKey" | "linearOrgUrlKey" | "firstPromptTemplate">
    >
  ) {
    return this.enqueue(async () => {
      const workspace = { ...this.workspace(id), ...patch };
      await this.validateWorkspace(workspace);
      await this.write({
        workspaces: this.getState().workspaces.map((item) => (item.id === id ? workspace : item)),
      });
      return workspace;
    });
  }

  async createTask(
    input: CreateTaskInput,
    progress: (message: string) => void = () => {},
    onReady?: TaskReady
  ): Promise<OperationResult<Task>> {
    if (input.startIssue && !input.linearIssue)
      throw new OperationError("invalid_params", "startIssue needs a linearIssue.");
    const reserved = await this.reserveWorktrees(input);
    const { task, workspace, editor, warnings, vault, defaultCheckouts } =
      await this.createReservedTask(input, reserved, progress).finally(() =>
        this.creations.delete(reserved.creation)
      );
    const setup: NonNullable<OperationResult<Task>["setup"]> = task.members.map((member) => ({
      repoId: member.repoId,
      steps: [],
    }));
    const resolutions = new Map<string, RepoScriptsResolution>();
    const detectedPlans = new Map<string, DetectedSetupPlan | null>();
    const startsIssue = input.startIssue ?? !!(input.linearIssue && workspace.linearApiKey);
    const issueStarted = startsIssue ? this.startTaskIssue(task, warnings) : undefined;
    try {
      progress("Copying local configuration…");
      await Promise.all([
        ...task.members.map(async (member, index) => {
          const resolution = await repoScriptsResolution(this.lifecycle, member.path);
          resolutions.set(member.repoId, resolution);
          updateSetupStep(task.id, member.repoId, "config", "running", warnings);
          const copied = await this.optional(warnings, "config", member.repoId, () =>
            this.lifecycle.copyLocalConfigs(
              member,
              EDITOR_CONFIG_PATHS[editor],
              ALWAYS_COPIED_CONFIG_PATHS
            )
          );
          setup[index].steps.push({ stage: "config", status: copied ? "completed" : "error" });
          updateSetupStep(
            task.id,
            member.repoId,
            "config",
            copied ? "completed" : "error",
            warnings
          );
          if (!this.setupScript(member.repoId, workspace, resolution)) {
            updateSetupStep(task.id, member.repoId, "detected", "running", warnings);
            detectedPlans.set(
              member.repoId,
              await this.lifecycle.prepareDetectedSetup(member.path).catch(() => null)
            );
          }
        }),
        this.optional(warnings, "note", undefined, async () => {
          if (vault.enabled && vault.path && !(await ensureTaskNote(vault, workspace, task)))
            throw new Error();
        }),
      ]);
      if (onReady) {
        progress("Opening workspace…");
        await this.optional(warnings, "open", undefined, async () => {
          if (!(await onReady(this.task(task.id)))) throw new Error();
          updateTaskSetup(task.id, { ...getTaskSetup(task.id)!, opened: true });
        });
      }
      await Promise.all(
        task.members.map((member, index) =>
          this.runRepoSetup(
            task,
            member,
            resolutions.get(member.repoId)!,
            warnings,
            setup[index].steps,
            {
              choice: "retry",
              defaultCheckout: defaultCheckouts.has(member.repoId),
              progress,
              detectedPlan: detectedPlans.get(member.repoId),
            }
          ).then((outcome) => this.saveSetupWaiting(task.id, member.repoId, outcome, warnings))
        )
      );
      await issueStarted;
      warnings.sort(
        (a, b) =>
          task.members.findIndex((m) => m.repoId === a.repoId) -
          task.members.findIndex((m) => m.repoId === b.repoId)
      );
      progress(warnings.length ? "Setup completed with warnings" : "Setup completed");
      return { data: this.task(task.id), warnings, setup };
    } finally {
      endSetupRun(task.id, warnings);
      emitAppEvent(taskAppEvent("task.created", task));
    }
  }

  private async startTaskIssue(task: Task, warnings: OperationWarning[]) {
    try {
      await this.startIssue(task.workspaceId, task.linearIssueId!);
    } catch (error) {
      warnings.push({
        stage: "linear",
        message: `Could not move ${task.linearIssueIdentifier} to In Progress: ${failureCause(error)}`,
      });
    }
  }

  private reserveWorktrees(input: CreateTaskInput) {
    return this.enqueue(async () => {
      const workspace = this.liveWorkspace(input.workspaceId);
      const editor = this.getEditor();
      const repos = input.repoIds
        ? workspace.repos.filter((repo) => input.repoIds!.includes(repo.id))
        : workspace.repos;
      if (
        !input.branchName.trim() ||
        !repos.length ||
        (input.repoIds && repos.length !== new Set(input.repoIds).size)
      ) {
        throw new OperationError(
          "invalid_params",
          "Provide a branch and at least one repository belonging to the workspace."
        );
      }
      await this.validateWorkspace({ ...workspace, repos });
      const membersBeingCreated = [...this.creations].flatMap((creation) => creation.members);
      const ownedPaths = [
        ...this.getState().tasks.flatMap((task) => task.members),
        ...membersBeingCreated,
      ].map((member) => member.path);
      const members: TaskMember[] = await Promise.all(
        repos.map(async (repo) => {
          const resolved =
            input.linearIssue || input.exactBranch
              ? {
                  branchName: input.branchName.trim(),
                  path: joinPath(repo.worktreeBasePath, ...input.branchName.trim().split("/")),
                }
              : await this.lifecycle.resolveManualWorktree(repo, input.branchName, ownedPaths);
          return {
            repoId: repo.id,
            repoName: repo.name,
            localPath: repo.localPath,
            path: resolved.path,
            branchName: resolved.branchName,
          };
        })
      );
      const validation = await this.lifecycle.validateWorktrees(
        members,
        repos.map((repo) => repo.worktreeBasePath),
        ownedPaths
      );
      const branchBeingCreated = members.some((member) =>
        membersBeingCreated.some(
          (other) => other.localPath === member.localPath && other.branchName === member.branchName
        )
      );
      if (validation === "owned" || branchBeingCreated)
        throw new OperationError("conflict", "A task already owns one of these worktrees.");
      if (validation !== "valid") {
        const failed = members.flatMap((member) =>
          validation.invalid
            .filter(({ path }) => path === member.path)
            .map(({ reason }) => ({ ...member, reason }))
        );
        throw new OperationError(
          "invalid_worktrees",
          failureMessage(
            "Check branch names, destination paths, and existing worktree ownership.",
            failed
          ),
          { failedMembers: failed }
        );
      }
      const creation = { workspaceId: workspace.id, members };
      this.creations.add(creation);
      return { workspace, editor, members, creation };
    });
  }

  private async createReservedTask(
    input: CreateTaskInput,
    { workspace, editor, members }: Awaited<ReturnType<Operations["reserveWorktrees"]>>,
    progress: (message: string) => void
  ) {
    const warnings: OperationWarning[] = [];
    let completed = 0;
    progress(`Creating worktrees… 0/${members.length} completed`);
    const results = await Promise.allSettled(
      members.map(async (member) => {
        const added = await this.lifecycle.addWorktree(member, input.baseRefs?.[member.repoId]);
        completed += 1;
        progress(`Creating worktrees… ${completed}/${members.length} completed`);
        return added;
      })
    );
    const failedMembers = members.flatMap((member, index) => {
      const result = results[index];
      return result.status === "rejected"
        ? [{ ...member, reason: failureCause(result.reason) }]
        : [];
    });
    if (failedMembers.length) {
      throw new OperationError(
        "create_failed",
        failureMessage(
          "Some worktrees could not be created. Existing worktrees were retained.",
          failedMembers
        ),
        {
          completedMembers: members.filter((_, index) => results[index].status === "fulfilled"),
          failedMembers,
          attemptedMember: failedMembers[0],
        }
      );
    }
    const defaultCheckouts = new Set(
      members
        .filter((_, index) => {
          const result = results[index];
          return result.status === "fulfilled" && result.value.fromDefaultBranch;
        })
        .map((member) => member.repoId)
    );
    results.forEach((result, index) => {
      if (result.status === "fulfilled" && result.value.warning)
        warnings.push({
          stage: "git",
          repoId: members[index].repoId,
          message: "Worktree created using local refs; origin may be unavailable or stale.",
        });
    });
    const taskId = uuid();
    const task: Task = {
      id: taskId,
      noteFolder: taskId,
      workspaceId: workspace.id,
      branchName: members[0].branchName,
      members,
      createdAt: new Date().toISOString(),
      workspaceFilePath: null,
      ...(input.automationId ? { automationId: input.automationId } : {}),
      ...(input.linearIssue
        ? {
            linearIssueId: input.linearIssue.id,
            linearIssueIdentifier: input.linearIssue.identifier,
            linearIssueTitle: input.linearIssue.title,
            linearProjectId: input.linearIssue.projectId,
            linearProjectName: input.linearIssue.projectName,
          }
        : {}),
    };
    return this.enqueue(async () => {
      try {
        await this.write({ tasks: [...this.getState().tasks, task] });
      } catch {
        throw new OperationError(
          "persist_failed",
          "Worktrees exist but the task could not be saved.",
          { task }
        );
      }
      initializeTaskSetup(task, warnings, defaultCheckouts);
      const { vault } = this.getState();
      return { task, workspace, editor, warnings, vault, defaultCheckouts };
    });
  }

  /** The setup script that applies to a repository, or a resolution error for explicit config. */
  private setupScript(
    repoId: string,
    workspace: Workspace | undefined,
    resolution: RepoScriptsResolution
  ): PhaseScript | { error: string } | null {
    const repo = workspace?.repos.find((item) => item.id === repoId);
    if ("error" in resolution)
      return repo?.scripts?.setup ? phaseScript(repo, EMPTY_SCRIPTS, "setup") : resolution;
    return phaseScript(repo, resolution.resolved, "setup");
  }

  /** Saves whether a repository's setup waits for review, so it can be resumed after a restart. */
  private async saveSetupWaiting(
    taskId: string,
    repoId: string,
    outcome: SetupOutcome,
    warnings: OperationWarning[]
  ) {
    if (outcome === "unprepared") return;
    const waiting = outcome === "waiting";
    try {
      await this.enqueue(async () => {
        const task = this.task(taskId);
        const saved = task.setupWaiting ?? [];
        if (saved.includes(repoId) === waiting) return;
        const repoIds = waiting ? [...saved, repoId] : saved.filter((id) => id !== repoId);
        const setupWaiting = repoIds.length ? repoIds : undefined;
        await this.write({ tasks: replaceTask(this.getState().tasks, { ...task, setupWaiting }) });
      });
    } catch {
      warnings.push({
        stage: "setup",
        repoId,
        message: "Could not save whether this setup waits for review.",
      });
    }
  }

  /**
   * Prepare one repository after its worktree exists: its declared setup script when there is
   * one, otherwise the detected Doppler, Node and Python steps. Code from the checkout waits for
   * the user: any setup on a checkout that did not start from the default branch, and an
   * unapproved repository script anywhere.
   */
  private async runRepoSetup(
    task: Task,
    member: TaskMember,
    resolution: RepoScriptsResolution,
    warnings: OperationWarning[],
    steps: SetupSteps,
    { choice, defaultCheckout, reviewed, progress = () => undefined, detectedPlan }: RepoSetupRun
  ): Promise<SetupOutcome> {
    const workspace = this.getState().workspaces.find((item) => item.id === task.workspaceId);
    const script =
      choice === "detected" || choice === "approve-detected"
        ? null
        : this.setupScript(member.repoId, workspace, resolution);
    if (script && "error" in script) {
      planRepoSetup(task.id, member.repoId, ["script"], "worktreemanager");
      warnings.push({ stage: "script", repoId: member.repoId, message: script.error });
      steps.push({ stage: "script", status: "error" });
      updateSetupStep(task.id, member.repoId, "script", "error", warnings, script.error);
      return "unprepared";
    }
    const plan = script
      ? null
      : detectedPlan === undefined
        ? await this.prepareDetectedSetup(task, member, warnings)
        : detectedPlan;
    if (!script && !plan?.approvalHash) {
      await this.runDetectedSetup(task, member, warnings, steps, progress, plan);
      return !plan || plan.steps.some((step) => step.status === "error") ? "unprepared" : "ran";
    }
    const review: SetupReview = script
      ? {
          stage: "script",
          source: script.source,
          details: script.script,
          content: `${script.source}\n${script.script}`,
        }
      : {
          stage: "detected",
          details: detectedSetupCommands(plan),
          content: plan?.approvalHash ?? "",
        };
    const approved =
      (choice === "approve" || choice === "approve-detected") && review.content === reviewed;
    const waitForReview = (message: string): SetupOutcome => {
      awaitSetupApproval(task, member, warnings, steps, { ...review, message });
      return "waiting";
    };
    const reviewMessage = script
      ? `Review the setup script from ${SCRIPT_SOURCE_LABELS[script.source]} before it runs.`
      : "Review the detected setup before it runs.";
    if (!defaultCheckout && !approved)
      return waitForReview(defaultCheckout === false ? FOREIGN_CHECKOUT_REVIEW : reviewMessage);
    if (!script) {
      if (!plan || !(await detectedSetupTrusted(member, plan, approved)))
        return waitForReview(reviewMessage);
      await this.runDetectedSetup(task, member, warnings, steps, progress, plan);
      return "ran";
    }
    if (!(await scriptTrusted(member, script, approved))) return waitForReview(reviewMessage);
    planRepoSetup(task.id, member.repoId, ["script"], script.source);
    progress(`${member.repoName} · ${SETUP_STAGES.script}…`);
    const session = scriptSession("setup", member.repoId);
    updateSetupStep(task.id, member.repoId, "script", "running", warnings);
    const code = await this.lifecycle
      .runScript({
        taskId: task.id,
        session,
        script: script.script,
        cwd: member.path,
        env: scriptEnv(task, member, workspace),
      })
      .catch(() => undefined);
    const status = code === undefined ? "error" : scriptStatus(code);
    const message =
      status === "completed"
        ? undefined
        : status === "cancelled"
          ? "Setup script was stopped."
          : code === undefined
            ? "Setup script could not start."
            : `Setup script exited with code ${code}.`;
    if (message)
      warnings.push({
        stage: "script",
        repoId: member.repoId,
        message: `${message} Open its output to inspect and retry.`,
      });
    steps.push({ stage: "script", status });
    updateSetupStep(task.id, member.repoId, "script", status, warnings, message);
    return "ran";
  }

  private prepareDetectedSetup(task: Task, member: TaskMember, warnings: OperationWarning[]) {
    planRepoSetup(task.id, member.repoId, ["detected"]);
    updateSetupStep(task.id, member.repoId, "detected", "running", warnings);
    return this.lifecycle.prepareDetectedSetup(member.path).catch(() => null);
  }

  private async runDetectedSetup(
    task: Task,
    member: TaskMember,
    warnings: OperationWarning[],
    steps: SetupSteps,
    progress: (message: string) => void,
    plan: DetectedSetupPlan | null
  ) {
    planRepoSetup(task.id, member.repoId, ["detected"]);
    updateSetupStep(task.id, member.repoId, "detected", "running", warnings);
    if (!plan) {
      warnings.push({
        stage: "detected",
        repoId: member.repoId,
        message: "Detected setup preparation did not complete; retry this setup step manually.",
      });
      steps.push({ stage: "detected", status: "error" });
      updateSetupStep(task.id, member.repoId, "detected", "error", warnings);
      return;
    }
    planRepoSetup(
      task.id,
      member.repoId,
      plan.steps.map((step) => step.stage)
    );
    const outcomes = new Map<DetectedStep["stage"], DetectedStep>();
    const report = (outcome: DetectedStep) => {
      const previous = outcomes.get(outcome.stage);
      if (previous && previous.status !== "running") return;
      outcomes.set(outcome.stage, outcome);
      if (outcome.status === "running")
        progress(`${member.repoName} · ${SETUP_STAGES[outcome.stage]}…`);
      if (outcome.status === "error")
        warnings.push({
          stage: outcome.stage,
          repoId: member.repoId,
          message: `${SETUP_STAGES[outcome.stage]} did not complete; retry this setup step manually.`,
        });
      updateSetupStep(
        task.id,
        member.repoId,
        outcome.stage,
        outcome.status,
        warnings,
        outcome.message
      );
    };
    try {
      const results = await this.lifecycle.runDetectedSetup(plan, report);
      results.forEach(report);
    } catch {
      for (const step of plan.steps)
        report({
          stage: step.stage,
          status: step.status === "pending" ? "error" : step.status,
        });
    }
    for (const outcome of outcomes.values())
      steps.push({ stage: outcome.stage, status: outcome.status });
  }

  /**
   * Run one repository's setup again: re-read its scripts or fall back to detected setup. Setup
   * that needs review runs only when the user approves the content its waiting step showed.
   */
  async rerunRepoSetup(
    taskId: string,
    repoId: string,
    choice: SetupRetry = "retry"
  ): Promise<OperationResult<{ repoId: string; steps: SetupSteps }>> {
    const task = this.liveTask(taskId);
    const member = task.members.find((item) => item.repoId === repoId);
    if (!member) throw new OperationError("not_found", "Repository not found in this task.");
    const current = getTaskSetup(taskId)?.repos.find((repo) => repo.repoId === repoId);
    const rerun = `${taskId}:${repoId}`;
    if (this.setupReruns.has(rerun) || current?.steps.some((step) => step.status === "running"))
      throw new OperationError("setup_active", "This repository's setup is still running.");
    this.setupReruns.add(rerun);
    beginSetupRun(task);
    const warnings: OperationWarning[] = [];
    const steps: SetupSteps = [];
    try {
      const resolution = await repoScriptsResolution(this.lifecycle, member.path);
      if ("resolved" in resolution && !resolution.resolved.present) {
        const message = "The worktree no longer exists.";
        warnings.push({ stage: "setup", repoId, message });
        throw new OperationError("not_found", message);
      }
      const outcome = await this.runRepoSetup(task, member, resolution, warnings, steps, {
        choice,
        defaultCheckout: current?.defaultCheckout,
        reviewed: current?.steps.find((step) => step.status === "waiting")?.reviewed,
      });
      await this.saveSetupWaiting(taskId, repoId, outcome, warnings);
      return { data: { repoId, steps }, warnings };
    } finally {
      this.setupReruns.delete(rerun);
      const previous = getTaskSetup(taskId)?.warnings ?? [];
      endSetupRun(taskId, [...previous.filter((item) => item.repoId !== repoId), ...warnings]);
    }
  }

  /** Reads again the waiting setups whose steps were lost in a restart, so the user can review them. */
  async restoreWaitingSetup(taskId: string) {
    const lost = (this.liveTask(taskId).setupWaiting ?? []).filter(
      (repoId) => !this.setupReruns.has(`${taskId}:${repoId}`) && !hasWaitingSetup(taskId, repoId)
    );
    await Promise.all(lost.map((repoId) => this.rerunRepoSetup(taskId, repoId)));
  }

  /** Stop a running setup script; its output stays available. */
  cancelRepoSetup(taskId: string, repoId: string) {
    return scriptCancel(taskId, scriptSession("setup", repoId));
  }

  /** The task's repositories that can be started, with the state of their start script. */
  async listRepoStarts(taskId: string): Promise<RepoStartInfo[]> {
    const { members } = this.liveTask(taskId);
    const infos = await Promise.all(
      members.map(async ({ repoId, repoName, path }): Promise<RepoStartInfo[]> => {
        const resolution = await repoScriptsResolution(this.lifecycle, path);
        const current = getRepoStart(taskId, repoId);
        const error = "error" in resolution ? resolution.error : resolution.resolved.startError;
        if (error && !current) return [{ repoId, repoName, status: "error", message: error }];
        const starts = "resolved" in resolution ? resolution.resolved.starts : [];
        if (!current && !starts.length) return [];
        const variants = starts.flatMap(({ name }) => (name ? [name] : []));
        const message = current?.message;
        return [
          {
            repoId,
            repoName,
            ...(variants.length ? { variants } : {}),
            variant: current?.variant,
            status: current?.status ?? null,
            ...(message ? { message } : {}),
          },
        ];
      })
    );
    return infos.flat();
  }

  /**
   * Starts a repository's start script and leaves it running. A script the user has not approved
   * waits for review; `reviewed` approves it only while its content is the one they saw.
   */
  async startRepo(
    taskId: string,
    repoId: string,
    options: { reviewed?: string; variant?: string } = {}
  ): Promise<RepoStartState> {
    const member = this.liveTask(taskId).members.find((item) => item.repoId === repoId);
    if (!member) throw new OperationError("not_found", "Repository not found in this task.");
    const request = `${taskId}:${repoId}`;
    if (this.startRequests.has(request) || isStartActive(getRepoStart(taskId, repoId)))
      throw new OperationError("start_active", "This repository's start script is still running.");
    const pending = { taskId };
    this.startRequests.set(request, pending);
    try {
      return await this.launchStartScript(pending, member, options);
    } finally {
      this.startRequests.delete(request);
    }
  }

  private async launchStartScript(
    request: StartRequest,
    member: TaskMember,
    { reviewed, variant }: { reviewed?: string; variant?: string }
  ): Promise<RepoStartState> {
    const { taskId } = request;
    const { repoId, repoName } = member;
    const resolution = await repoScriptsResolution(this.lifecycle, member.path);
    if ("error" in resolution) throw new OperationError("start_failed", resolution.error);
    const { starts, startError } = resolution.resolved;
    if (startError) throw new OperationError("start_failed", startError);
    const selected =
      variant === undefined ? starts[0] : starts.find((item) => item.name === variant);
    if (!selected && variant !== undefined)
      throw new OperationError("not_found", `Unknown start variant '${variant}'.`);
    if (!selected)
      throw new OperationError(
        "not_found",
        `This repository declares no start script in ${SCRIPT_SOURCE_LABELS.worktreemanager}.`
      );
    const script = { source: "worktreemanager" as const, ...selected };
    const defaultCheckout = getTaskSetup(taskId)?.repos.find(
      (repo) => repo.repoId === repoId
    )?.defaultCheckout;
    const trusted = defaultCheckout
      ? await scriptTrusted(member, script, script.hash === reviewed)
      : checkoutStartApproved(taskId, repoId, script.hash, reviewed);
    if (request.cancelled) throw new OperationError("start_cancelled", "Start cancelled.");
    const task = this.liveTask(taskId);
    if (getTaskSetup(taskId)?.active)
      throw new OperationError("setup_active", "Wait for the task's setup to finish.");
    const previousRun = getRepoStart(taskId, repoId)?.run ?? 0;
    if (!trusted) {
      const waiting: RepoStartState = {
        variant: selected.name ?? undefined,
        repoId,
        repoName,
        status: "waiting",
        run: previousRun,
        script: script.script,
        reviewed: script.hash,
      };
      updateRepoStart(taskId, waiting);
      return waiting;
    }
    const running: RepoStartState = {
      variant: selected.name ?? undefined,
      repoId,
      repoName,
      status: "running",
      run: previousRun + 1,
    };
    let registered!: () => void;
    request.registered = new Promise<void>((resolve) => {
      registered = resolve;
    });
    updateRepoStart(taskId, running);
    const workspace = this.getState().workspaces.find((item) => item.id === task.workspaceId);
    void this.lifecycle
      .runScript(
        {
          taskId,
          session: scriptSession("start", repoId),
          script: script.script,
          cwd: member.path,
          env: scriptEnv(task, member, workspace),
        },
        registered
      )
      .then(
        (code) => ({ code }),
        () => ({ error: "Start script could not start." })
      )
      .then((outcome) => {
        registered();
        finishRepoStart(taskId, repoId, running.run, outcome);
      });
    await request.registered;
    return getRepoStart(taskId, repoId) ?? running;
  }

  /** Stops a repository's start script and the processes it started; its output stays available. */
  async stopRepoStart(taskId: string, repoId: string) {
    if (!isStartActive(getRepoStart(taskId, repoId)))
      throw new OperationError("start_inactive", "This repository has no start script running.");
    markStartStopping(taskId, repoId);
    await this.startRequests.get(`${taskId}:${repoId}`)?.registered;
    await scriptCancel(taskId, scriptSession("start", repoId));
  }

  async stopTaskStarts(taskId: string) {
    for (const request of this.startRequests.values()) {
      if (request.taskId === taskId) request.cancelled = true;
    }
    const active = getRepoStarts(taskId).filter(isStartActive);
    await Promise.all(active.map(({ repoId }) => this.stopRepoStart(taskId, repoId)));
  }

  /** The member a setup or start command names, which it may omit in a task with a single repository. */
  memberRepoId(taskId: string, repoId?: string): string {
    const { members } = this.liveTask(taskId);
    if (repoId === undefined && members.length !== 1)
      throw new OperationError("invalid_params", "Name one of the task's repositories.");
    const member = members.find((item) => repoId === undefined || item.repoId === repoId);
    if (!member) throw new OperationError("not_found", "Repository not found in this task.");
    return member.repoId;
  }

  /** Stops a repository's setup script, failing when none runs. */
  async stopRepoSetup(taskId: string, repoId: string) {
    const setup = getTaskSetup(taskId)?.repos.find((repo) => repo.repoId === repoId);
    if (!setup?.steps.some((step) => step.stage === "script" && step.status === "running"))
      throw new OperationError("setup_inactive", "This repository has no setup script running.");
    await this.cancelRepoSetup(taskId, repoId);
  }

  /** The task's note, created when missing. */
  async taskNote(id: string): Promise<string> {
    const task = this.liveTask(id);
    const { vault } = this.getState();
    if (!vault.enabled)
      throw new OperationError("vault_disabled", "Enable the vault in the app's settings first.");
    const path = await ensureTaskNote(vault, this.workspace(task.workspaceId), task);
    if (!path) throw new OperationError("note_failed", "Could not create the task note.");
    return path;
  }

  /**
   * Resolve each repository's teardown script, skipping missing worktrees. Repository scripts need
   * approval: unapproved ones stop the deletion before anything closes so the user can review them.
   */
  private async approvedTeardowns(tasks: Task[], options: DeleteOptions): Promise<Teardown[]> {
    const pending: Teardown[] = [];
    const resolutions = await Promise.all(
      tasks.flatMap((task) =>
        task.members.map(async (member) => ({
          task,
          member,
          resolution: await repoScriptsResolution(this.lifecycle, member.path),
        }))
      )
    );
    for (const { task, member, resolution } of resolutions) {
      if ("resolved" in resolution && !resolution.resolved.present) continue;
      const workspace = this.getState().workspaces.find((item) => item.id === task.workspaceId);
      const script = phaseScript(
        workspace?.repos.find((item) => item.id === member.repoId),
        "resolved" in resolution ? resolution.resolved : EMPTY_SCRIPTS,
        "teardown"
      );
      if (script) pending.push({ task, member, script });
      else if ("error" in resolution)
        throw new OperationError("teardown_failed", resolution.error, {
          repoName: member.repoName,
        });
    }
    if (!pending.length) return [];
    const untrusted = [];
    for (const item of pending)
      if (!(await isScriptTrusted(item.member.localPath, item.script))) untrusted.push(item);
    if (untrusted.length && !options.approveTeardown)
      throw new OperationError(
        "teardown_needs_approval",
        "Review the repository teardown scripts before they run, or delete without them.",
        {
          scripts: untrusted.map(({ member, script }) => ({
            repoName: member.repoName,
            source: script.source,
            script: script.script,
          })),
        }
      );
    for (const { member, script } of untrusted)
      await approveScripts(member.localPath, [script.hash!]);
    return pending;
  }

  /** Run the teardown scripts before their worktrees are removed; any failure retains the task. */
  private async runTeardowns(tasks: Task[], pending: Teardown[]) {
    const failed: string[] = [];
    for (const task of tasks) {
      const taskScripts = pending.filter((item) => item.task === task);
      if (!taskScripts.length) continue;
      beginSetupRun(task);
      const warnings = getTaskSetup(task.id)?.warnings ?? [];
      try {
        await Promise.all(
          taskScripts.map(async ({ member, script }) => {
            updateSetupStep(task.id, member.repoId, "teardown", "running", warnings);
            const workspace = this.getState().workspaces.find(
              (item) => item.id === task.workspaceId
            );
            const code = await this.lifecycle
              .runScript({
                taskId: task.id,
                session: scriptSession("teardown", member.repoId),
                script: script.script,
                cwd: member.path,
                env: scriptEnv(task, member, workspace),
                timeoutSecs: TEARDOWN_TIMEOUT_SECS,
              })
              .catch(() => undefined);
            const status = code === undefined ? "error" : scriptStatus(code);
            if (status !== "completed") failed.push(member.repoName);
            updateSetupStep(
              task.id,
              member.repoId,
              "teardown",
              status === "cancelled" ? "error" : status,
              warnings,
              status === "completed"
                ? undefined
                : code == null
                  ? "Teardown script did not finish."
                  : `Teardown script exited with code ${code}.`
            );
          })
        );
      } finally {
        endSetupRun(task.id);
      }
    }
    if (failed.length)
      throw new OperationError(
        "teardown_failed",
        `Teardown failed for ${failed.join(", ")}. The task was retained; inspect the output, or delete without teardown.`,
        { repoNames: failed }
      );
  }

  async refreshTaskProjects(workspaceId: string) {
    const workspace = this.getState().workspaces.find((item) => item.id === workspaceId);
    if (!workspace?.linearApiKey) return;
    const tasks = this.getState().tasks.filter((task) => task.workspaceId === workspaceId);
    await taskLinearStore.refreshWorkspace(workspace, tasks, true);
    return this.syncTaskProjects(workspaceId);
  }

  syncTaskProjects(workspaceId: string) {
    const workspace = this.getState().workspaces.find((item) => item.id === workspaceId);
    if (!workspace?.linearApiKey) return Promise.resolve();
    const info = taskLinearStore.info(workspace);
    return this.enqueue(async () => {
      if (
        this.getState().workspaces.find((item) => item.id === workspaceId)?.linearApiKey !==
        workspace.linearApiKey
      )
        return;
      let changed = false;
      const updated = this.getState().tasks.map((task) => {
        const project =
          task.workspaceId === workspaceId && task.linearIssueId
            ? info[task.linearIssueId]?.project
            : undefined;
        if (
          project === undefined ||
          (task.linearProjectId === project?.id && task.linearProjectName === project?.name)
        )
          return task;
        changed = true;
        return { ...task, linearProjectId: project?.id, linearProjectName: project?.name };
      });
      if (changed) await this.write({ tasks: updated });
    });
  }

  linkTaskIssue(id: string, identifier: string) {
    return this.enqueueIssueUpdate(id, async () => {
      const wanted = identifier.trim();
      const { linked, apiKey } = await this.read(() => {
        const task = this.liveTask(id);
        if (!wanted) throw new OperationError("invalid_params", "Provide a Linear issue ID.");
        if (task.linearIssueId) {
          if (
            [task.linearIssueId, task.linearIssueIdentifier?.toLowerCase()].includes(
              wanted.toLowerCase()
            )
          )
            return { linked: task };
          throw new OperationError("conflict", "This task already has a Linear issue.");
        }
        return { apiKey: this.linearKey(task.workspaceId) };
      });
      if (linked) return linked;
      const issue = await new LinearService(apiKey).getIssue(wanted).catch((error: unknown) => {
        throw new OperationError(
          "linear_issue_unavailable",
          "Could not load the Linear issue. Check the issue ID, workspace credentials, and connection.",
          linearFailureOf(error)
        );
      });
      return this.enqueue(async () => {
        const task = this.liveTask(id);
        const updated = {
          ...task,
          noteFileName: taskNoteFileName(task),
          linearIssueId: issue.id,
          linearIssueIdentifier: issue.identifier,
          linearIssueTitle: issue.title,
          linearProjectId: issue.projectId,
          linearProjectName: issue.projectName,
        };
        await this.write({ tasks: replaceTask(this.getState().tasks, updated) });
        return updated;
      });
    });
  }

  private linearKey(workspaceId: string) {
    const { linearApiKey } = this.workspace(workspaceId);
    if (!linearApiKey)
      throw new OperationError(
        "linear_not_configured",
        "Configure Linear in this workspace first."
      );
    return linearApiKey;
  }

  private linear(workspaceId: string) {
    return new LinearService(this.linearKey(workspaceId));
  }

  /** Creates an issue; repeating the call with the same `id` returns the one it created. */
  async createIssue(workspaceId: string, input: NewIssueInput) {
    if (!isUuid(input.id))
      throw new OperationError("invalid_params", "The issue id must be a UUID.");
    return linearFailure(this.linear(workspaceId).createIssue(input));
  }

  async startIssue(workspaceId: string, issue: string) {
    return { issue, started: await linearFailure(this.linear(workspaceId).startIssue(issue)) };
  }

  /** Automation effects: the issue marked in its description, created or retitled. */
  upsertMarkedIssue(workspaceId: string, input: MarkedIssueInput) {
    return linearFailure(this.linear(workspaceId).upsertMarkedIssue(input));
  }

  /** Automation effects: an issue with the branch Linear suggests for it. */
  linearIssue(workspaceId: string, identifier: string) {
    return linearFailure(this.linear(workspaceId).getIssue(identifier));
  }

  moveMarkedIssue(workspaceId: string, marker: string, state: string, issue?: string) {
    return linearFailure(this.linear(workspaceId).moveMarkedIssue(marker, state, issue));
  }

  /**
   * Sends a message to the task agent's chat as the owner would type it, as its primary
   * conversation, and makes the agent the one opening the task shows.
   */
  async openTaskChat(id: string, input: TaskChatInput): Promise<TaskChat> {
    const task = this.liveTask(id);
    const chatFailure = (error: unknown) => {
      throw new OperationError("chat_failed", String(error));
    };
    const seed =
      input.withTemplate && !input.tab ? await this.firstPrompt(id, input.variables) : null;
    const started = await invoke<Omit<TaskChat, "taskId" | "agent">>("chat_hand_over", {
      request: {
        taskId: id,
        agent: input.agent,
        folders: task.members.map((member) => member.path),
        model: input.model ?? null,
        effort: input.effort ?? null,
        name: input.name ?? null,
        message: seededMessage(seed, input.message),
        schema: input.schema ?? null,
        tab: input.tab ?? null,
        mainAgent: task.agent ?? input.agent,
        parent: input.subagent ? (input.parent ?? null) : null,
      },
    }).catch(chatFailure);
    await this.setTaskAgent(id, input.agent);
    const launch = input.subagent ? { subagent: true as const, name: input.name } : {};
    const chat: TaskChat = { taskId: id, agent: input.agent, ...started, ...launch };
    if (!input.wait) return chat;
    const reply = await invoke("chat_await_reply", {
      sessionId: started.sessionId,
      structured: input.schema !== undefined,
    }).catch(chatFailure);
    return { ...chat, reply };
  }

  /** The task's open chat tabs; one whose chat was never shown nor chose an agent has none. */
  async listTaskChatTabs(id: string): Promise<ChatTab[]> {
    const task = this.liveTask(id);
    return chatTabs(
      id,
      task.agent ?? null,
      task.members.map((member) => member.path)
    );
  }

  /**
   * A task's conversation as a digest, for another task's agent to read on demand. Its agent is
   * the one of the open tab holding it, else the task's, unless `agent` names it.
   */
  async readTaskConversation(id: string, conversationId: string, agent?: string) {
    const task = this.liveTask(id);
    agent ??=
      (await this.listTaskChatTabs(id)).find((tab) => tab.conversationId === conversationId)
        ?.agent ?? task.agent;
    if (!agent)
      throw new OperationError(
        "invalid_params",
        "No open tab holds this conversation; name its agent with --agent."
      );
    const digest = await chatConversationDigest(
      id,
      agent,
      task.members.map((member) => member.path),
      conversationId
    ).catch(chatFailure);
    return { taskId: id, agent, conversationId, digest };
  }

  /** Closes a chat tab and stops its agent; the conversation stays in the agent's history. */
  async closeTaskChatTab(id: string, tab: string) {
    const closing = await this.openChatTab(id, tab);
    await chatTabClose(id, closing.agent, tab);
    return { taskId: id, tab, closed: true };
  }

  /** Runs a command in an open tab's chat as typing `!command` there does, once it ends. */
  async runTaskChatShell(id: string, command: string, tab = MAIN_TAB) {
    const target = await this.openChatTab(id, tab);
    const run = await chatShell(id, target.agent, command, tab, true).catch(chatFailure);
    return { taskId: id, tab, ...run };
  }

  private async openChatTab(id: string, tab: string): Promise<ChatTab> {
    const open = (await this.listTaskChatTabs(id)).find((entry) => entry.id === tab);
    if (!open) throw new OperationError("not_found", `No chat tab ${tab} is open in this task.`);
    return open;
  }

  /** The conversations of every installed agent in the task's worktree, newest first. */
  async listTaskConversations(id: string) {
    const task = this.liveTask(id);
    const tabs = await this.listTaskChatTabs(id).catch(chatFailure);
    const { sessions, errors } = await loadSessions(
      id,
      task.agent ?? tabs[0]?.agent ?? null,
      task.members.map((member) => member.path)
    );
    const conversations = sessions.map(({ current, canArchive, ...session }) => {
      const tab = tabs.find(
        (entry) => entry.agent === session.agent && entry.conversationId === session.id
      );
      return {
        ...session,
        tab: tab?.id ?? null,
        canArchive: canArchive && !current && !tab,
      };
    });
    return { conversations, errors };
  }

  readTaskTokenUsage(id: string) {
    return taskTokenUsage(this.liveTask(id)).catch(tokenUsageFailure);
  }

  readIssueTokenUsage(identifier: string) {
    const issue = identifier.toUpperCase();
    const tasks = this.getState().tasks.filter((task) => task.linearIssueIdentifier === issue);
    return issueTokenUsage(issue, tasks).catch(tokenUsageFailure);
  }

  readRunTokenUsage(name: string, runId: string) {
    return runTokenUsage(name, runId).catch(tokenUsageFailure);
  }

  private async taskConversation(id: string, conversationId: string) {
    const { conversations, errors } = await this.listTaskConversations(id);
    const found = conversations.find((conversation) => conversation.id === conversationId);
    if (!found)
      throw new OperationError(
        "not_found",
        ["No conversation of this task has that ID.", ...errors].join(" ")
      );
    return found;
  }

  async renameTaskConversation(id: string, conversationId: string, title: string) {
    const { agent, canRename, tab } = await this.taskConversation(id, conversationId);
    if (!canRename)
      throw new OperationError("invalid_params", `${agent} cannot rename its conversations.`);
    const folders = this.liveTask(id).members.map((member) => member.path);
    await chatSessionRename(id, agent, folders, conversationId, title, tab ?? undefined).catch(
      chatFailure
    );
    return { taskId: id, agent, conversationId, title };
  }

  async archiveTaskConversation(id: string, conversationId: string) {
    const { agent, canArchive } = await this.taskConversation(id, conversationId);
    if (!canArchive)
      throw new OperationError(
        "invalid_params",
        "This conversation is open in the task, or its agent cannot archive conversations."
      );
    const folders = this.liveTask(id).members.map((member) => member.path);
    await chatSessionArchive(id, agent, folders, conversationId).catch(chatFailure);
    return { taskId: id, agent, conversationId, archived: true };
  }

  /** The messages the open chat of a tab can go back to with `rewindTaskChat`. */
  async listTaskMessages(id: string, tab = MAIN_TAB) {
    const { agent } = await this.openChatTab(id, tab);
    const { messages } = await chatUserMessages(id, agent, tab).catch(chatFailure);
    return {
      taskId: id,
      tab,
      agent,
      messages: messages.map((message) => ({ ...message, text: clippedText(message.text) })),
    };
  }

  /**
   * Goes back to before a message of a tab's open chat. Restoring code changes files, so without
   * the preview's token it only returns the preview.
   */
  async rewindTaskChat(
    id: string,
    messageId: string,
    action: HistoryAction,
    { tab = MAIN_TAB, confirmation }: { tab?: string; confirmation?: string } = {}
  ) {
    const { agent } = await this.openChatTab(id, tab);
    const { generation, messages } = await chatUserMessages(id, agent, tab).catch(chatFailure);
    if (!messages.some((message) => message.id === messageId))
      throw new OperationError("not_found", "No message of this chat has that ID.");
    const target = { taskId: id, tab, message: messageId, action };
    if (action !== "conversation" && !confirmation) {
      const { token, files } = await chatRewindPreview(id, agent, generation, messageId, tab).catch(
        chatFailure
      );
      return { ...target, applied: false, confirm: token, files };
    }
    await chatHistory(id, agent, generation, messageId, action, confirmation, tab).catch(
      chatFailure
    );
    if (action !== "code") requestChatReattach(id, tab);
    return { ...target, applied: true };
  }

  /** Appends an automation's entry to the task log once per key. */
  appendTaskLog(id: string, entry: string, key: string) {
    const task = this.task(id);
    return appendTaskNoteEntry(
      this.getState().vault,
      this.workspace(task.workspaceId),
      task,
      entry,
      key
    );
  }

  renameTask(id: string, title: string) {
    return this.enqueueIssueUpdate(id, async () => {
      const trimmed = title.trim();
      const { task, issueId, apiKey } = await this.read(() => {
        const task = this.liveTask(id);
        if (!trimmed) throw new OperationError("invalid_params", "Provide a title.");
        if (!task.linearIssueId)
          throw new OperationError("invalid_params", "Only tasks linked to Linear can be renamed.");
        if (trimmed === task.linearIssueTitle) return { task };
        return { task, issueId: task.linearIssueId, apiKey: this.linearKey(task.workspaceId) };
      });
      if (!issueId) return task;
      await new LinearService(apiKey).updateIssueTitle(issueId, trimmed).catch(() => {
        throw new OperationError(
          "linear_update_failed",
          "Could not rename the Linear issue. Check the workspace credentials and connection."
        );
      });
      return this.enqueue(async () => {
        const updated = { ...this.task(id), linearIssueTitle: trimmed };
        await this.write({ tasks: replaceTask(this.getState().tasks, updated) });
        return updated;
      });
    });
  }

  private async optional(
    warnings: OperationWarning[],
    stage: string,
    repoId: string | undefined,
    run: () => Promise<unknown>
  ) {
    try {
      await run();
      return true;
    } catch (error) {
      const cause = stage === "open" ? "" : failureCause(error);
      warnings.push({
        stage,
        ...(repoId ? { repoId } : {}),
        message: `${stage} did not complete${cause ? `: ${cause}` : ""}; retry this setup or cleanup step manually.`,
      });
      return false;
    }
  }

  private async removeResources(
    tasks: Task[],
    options: DeleteOptions,
    warnings: OperationWarning[]
  ) {
    if (tasks.some((task) => getTaskSetup(task.id)?.active)) {
      throw new OperationError(
        "setup_active",
        "Setup is still running. Wait for it to finish before deleting this task or workspace."
      );
    }
    const teardowns =
      options.deleteWorktrees && !options.skipTeardown
        ? await this.approvedTeardowns(tasks, options)
        : [];
    for (const task of tasks)
      for (const { repoId } of getRepoStarts(task.id)) markStartStopping(task.id, repoId);
    try {
      await Promise.all(
        tasks.map(async (task) => {
          for (const request of this.startRequests.values()) {
            if (request.taskId === task.id) await request.registered;
          }
          await closeTaskSessions(task.id);
        })
      );
    } catch {
      throw new OperationError(
        "sessions_active",
        "Could not close task sessions; records were retained."
      );
    }
    if (!tasks.length) return;
    await this.recordTokenUsage(tasks, warnings);
    if (!options.deleteWorktrees) {
      await this.removeTaskWorkspaces(tasks, warnings);
      await this.forgetTaskData(tasks, warnings);
      return;
    }
    await this.runTeardowns(tasks, teardowns);
    const { removed, failed } = await this.removeWorktrees(
      tasks.flatMap((task) => task.members),
      options.force ?? false
    );
    if (failed.length)
      throw new OperationError(
        "delete_failed",
        failureMessage(
          "Some worktrees could not be removed. Records were retained; inspect local changes before retrying with --force.",
          failed
        ),
        { removed, failed }
      );
    await this.removeTaskWorkspaces(tasks, warnings);
    for (const stage of await this.lifecycle.cleanupRemovedTasks(tasks))
      warnings.push({
        stage,
        message: `${stage} did not complete; retry this setup or cleanup step manually.`,
      });
    await this.forgetTaskData(tasks, warnings);
  }

  private forgetTaskData(tasks: Task[], warnings: OperationWarning[]) {
    return this.optional(warnings, "forget_task_data", undefined, () =>
      this.lifecycle.forgetTaskData(tasks)
    );
  }

  /** Repositories run in parallel; the worktrees of one share Git metadata, so they take turns. */
  private async removeWorktrees(members: TaskMember[], force: boolean) {
    const reasons = new Map<TaskMember, string>();
    const byRepo = new Map<string, TaskMember[]>();
    for (const member of members)
      byRepo.set(member.localPath, [...(byRepo.get(member.localPath) ?? []), member]);
    await Promise.all(
      [...byRepo.values()].map(async (repoMembers) => {
        for (const member of repoMembers)
          await this.lifecycle
            .removeWorktree(member, force)
            .catch((error) => reasons.set(member, failureCause(error)));
      })
    );
    return {
      removed: members.filter((member) => !reasons.has(member)),
      failed: members.flatMap((member) => {
        const reason = reasons.get(member);
        return reason === undefined ? [] : [{ ...member, reason }];
      }),
    };
  }

  private async removeTaskWorkspaces(tasks: Task[], warnings: OperationWarning[]) {
    for (const task of tasks)
      await this.optional(warnings, "workspace_file", undefined, () =>
        this.lifecycle.removeTaskWorkspace(task)
      );
  }

  /** A deleted task keeps counting toward its issue and runs with what is recorded here. */
  private async recordTokenUsage(tasks: Task[], warnings: OperationWarning[]) {
    for (const task of tasks)
      await this.optional(warnings, "record_token_usage", undefined, () =>
        this.lifecycle.recordTokenUsage(task)
      );
  }

  private async archiveNotes(tasks: Task[], warnings: OperationWarning[]) {
    for (const task of tasks)
      await this.optional(warnings, "archive_note", undefined, () =>
        archiveTaskNote(this.getState().vault, task, true)
      );
  }

  async deleteTask(id: string, options: DeleteOptions): Promise<OperationResult<{ id: string }>> {
    const task = await this.enqueue(async () => {
      const task = this.liveTask(id);
      this.deletingTaskIds.add(id);
      return task;
    });
    try {
      const warnings: OperationWarning[] = [];
      await this.removeResources([task], options, warnings);
      await this.enqueue(() =>
        this.write({ tasks: this.getState().tasks.filter((item) => item.id !== id) })
      );
      clearTaskSetup(id);
      clearRepoStarts(id);
      emitAppEvent(taskAppEvent("task.deleted", task));
      await this.archiveNotes([task], warnings);
      return { data: { id }, warnings };
    } finally {
      this.deletingTaskIds.delete(id);
    }
  }

  async deleteWorkspace(
    id: string,
    options?: DeleteOptions
  ): Promise<OperationResult<{ id: string }>> {
    const tasks = await this.read(() => this.claimWorkspaceDeletion(id, options));
    try {
      const warnings: OperationWarning[] = [];
      await this.removeResources(tasks, options ?? { deleteWorktrees: false }, warnings);
      await this.enqueue(() => {
        const state = this.getState();
        const workspaces = state.workspaces.filter((workspace) => workspace.id !== id);
        return this.write({
          workspaces,
          tasks: state.tasks.filter((task) => task.workspaceId !== id),
          selectedWorkspaceId:
            state.selectedWorkspaceId === id
              ? (workspaces[0]?.id ?? null)
              : state.selectedWorkspaceId,
        });
      });
      tasks.forEach((task) => {
        clearTaskSetup(task.id);
        clearRepoStarts(task.id);
        emitAppEvent(taskAppEvent("task.deleted", task));
      });
      await this.archiveNotes(tasks, warnings);
      return { data: { id }, warnings };
    } finally {
      this.deletingWorkspaceIds.delete(id);
      tasks.forEach((task) => this.deletingTaskIds.delete(task.id));
    }
  }

  /** Marks the workspace and its tasks as being deleted, so nothing edits or adds to them. */
  private claimWorkspaceDeletion(id: string, options?: DeleteOptions): Task[] {
    this.liveWorkspace(id);
    const tasks = this.getState().tasks.filter((task) => task.workspaceId === id);
    if (tasks.some((task) => this.deletingTaskIds.has(task.id)))
      throw new OperationError(
        "task_deleting",
        "A task in this workspace is still being deleted. Try again when it finishes."
      );
    if ([...this.creations].some((creation) => creation.workspaceId === id))
      throw new OperationError(
        "task_creating",
        "A task in this workspace is still being created. Try again when it finishes."
      );
    if (tasks.length && !options)
      throw new OperationError("invalid_params", "Choose --keep-worktrees or --delete-worktrees.");
    this.deletingWorkspaceIds.add(id);
    tasks.forEach((task) => this.deletingTaskIds.add(task.id));
    return tasks;
  }
}

function failureCause(error: unknown) {
  const message = error instanceof Error ? error.message : typeof error === "string" ? error : "";
  return message.trim();
}
