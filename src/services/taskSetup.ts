import { Task } from "../types";
import type { OperationWarning } from "./operations";
import type { ScriptSource } from "./repoScripts";

export const SETUP_STAGES = {
  config: "Copying local configuration",
  detected: "Preparing detected setup",
  doppler: "Configuring Doppler",
  node: "Installing Node dependencies",
  python: "Installing Python dependencies",
  script: "Running setup script",
  teardown: "Running teardown script",
} as const;

export type SetupStage = keyof typeof SETUP_STAGES;
type DetectedStage = "doppler" | "node" | "python";
export interface DetectedStep {
  stage: DetectedStage;
  status: "pending" | "running" | "completed" | "skipped" | "error";
  message?: string;
  /** What a pending step runs, for the user to review before approving it. */
  commands?: string[];
}
export interface DetectedSetupPlan {
  worktreePath: string;
  steps: DetectedStep[];
  /** Approval key for the plan's exact commands; null when it runs nothing. */
  approvalHash: string | null;
}
/** `waiting` holds code from the checkout until the user approves it in the app. */
export type SetupStatus =
  | "pending"
  | "running"
  | "completed"
  | "skipped"
  | "error"
  | "cancelled"
  | "waiting";

export interface RepoSetupState {
  repoId: string;
  repoName: string;
  /** Where the setup comes from; absent while resolving and for detected setup. */
  source?: ScriptSource;
  /** True only for a new branch from the default branch; unknown, so false, after a restart. */
  defaultCheckout?: boolean;
  steps: SetupStep[];
}

export interface SetupStep {
  stage: SetupStage;
  status: SetupStatus;
  message?: string;
  /** Counts script runs, so an output view can reattach to the newest session. */
  run?: number;
  /** Identifies what a waiting step showed, so approving it never trusts other content. */
  reviewed?: string;
}

export interface TaskSetupState {
  active: boolean;
  opened: boolean;
  dismissed: boolean;
  detailsViewed: boolean;
  repos: RepoSetupState[];
  warnings: OperationWarning[];
}

const states = new Map<string, TaskSetupState>();
const runs = new Map<string, number>();
const listeners = new Set<() => void>();

export const subscribeTaskSetup = (listener: () => void) => {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
};
export const getTaskSetup = (taskId: string) => states.get(taskId);

let preparing: ReadonlySet<string> = new Set();

/** Tasks whose setup is running; the same set until one starts or finishes. */
export const getPreparingTasks = () => preparing;

function notifyTaskSetup() {
  const active = [...states].filter(([, state]) => state.active).map(([taskId]) => taskId);
  if (active.length !== preparing.size || active.some((taskId) => !preparing.has(taskId)))
    preparing = new Set(active);
  listeners.forEach((listener) => listener());
}

export function updateTaskSetup(taskId: string, state: TaskSetupState) {
  states.set(taskId, state);
  notifyTaskSetup();
}

function pendingSteps(stages: SetupStage[]) {
  return stages.map((stage) => ({ stage, status: "pending" as SetupStatus }));
}

export function initializeTaskSetup(
  task: Task,
  warnings: OperationWarning[],
  defaultCheckouts: ReadonlySet<string> = new Set()
) {
  runs.set(task.id, 1);
  updateTaskSetup(task.id, {
    active: true,
    opened: false,
    dismissed: false,
    detailsViewed: false,
    repos: task.members.map((member) => ({
      repoId: member.repoId,
      repoName: member.repoName,
      defaultCheckout: defaultCheckouts.has(member.repoId),
      steps: pendingSteps(["config", "detected"]),
    })),
    warnings: [...warnings],
  });
}

/** Mark the task busy for a retry or teardown; pairs with `endSetupRun`. */
export function beginSetupRun(task: Task) {
  runs.set(task.id, (runs.get(task.id) ?? 0) + 1);
  const state = states.get(task.id);
  updateTaskSetup(task.id, {
    ...(state ?? {
      opened: true,
      dismissed: false,
      detailsViewed: false,
      repos: task.members.map((member) => ({
        repoId: member.repoId,
        repoName: member.repoName,
        steps: [],
      })),
      warnings: [],
    }),
    active: true,
    dismissed: false,
  });
}

export function endSetupRun(taskId: string, warnings?: OperationWarning[]) {
  const remaining = Math.max((runs.get(taskId) ?? 1) - 1, 0);
  runs.set(taskId, remaining);
  const state = states.get(taskId);
  if (!state) return;
  updateTaskSetup(taskId, {
    ...state,
    active: remaining > 0,
    ...(warnings ? { warnings: [...warnings] } : {}),
  });
}

function updateRepoSetup(
  taskId: string,
  repoId: string,
  update: (repo: RepoSetupState) => RepoSetupState
) {
  const state = states.get(taskId);
  if (!state) return;
  updateTaskSetup(taskId, {
    ...state,
    repos: state.repos.map((repo) => (repo.repoId === repoId ? update(repo) : repo)),
  });
}

/** Replace a repository's remaining steps once its setup source is known, keeping `config`. */
export function planRepoSetup(
  taskId: string,
  repoId: string,
  stages: SetupStage[],
  source?: ScriptSource
) {
  updateRepoSetup(taskId, repoId, (repo) => ({
    ...repo,
    source,
    steps: [
      ...repo.steps.filter((step) => step.stage === "config"),
      ...pendingSteps(stages).map((step) => {
        const run = repo.steps.find((previous) => previous.stage === step.stage)?.run;
        return run ? { ...step, run } : step;
      }),
    ],
  }));
}

export function updateSetupStep(
  taskId: string,
  repoId: string,
  stage: SetupStage,
  status: SetupStatus,
  warnings: OperationWarning[],
  message?: string,
  reviewed?: string
) {
  const state = states.get(taskId);
  if (!state) return;
  const stepFor = (previous?: SetupStep): SetupStep => {
    const run = status === "running" ? (previous?.run ?? 0) + 1 : previous?.run;
    return {
      stage,
      status,
      ...(message ? { message } : {}),
      ...(run ? { run } : {}),
      ...(reviewed ? { reviewed } : {}),
    };
  };
  updateTaskSetup(taskId, {
    ...state,
    repos: state.repos.map((repo) =>
      repo.repoId !== repoId
        ? repo
        : {
            ...repo,
            steps: repo.steps.some((item) => item.stage === stage)
              ? repo.steps.map((item) => (item.stage === stage ? stepFor(item) : item))
              : [...repo.steps, stepFor()],
          }
    ),
    warnings: [...warnings],
  });
}

export function hasWaitingSetup(taskId: string, repoId: string) {
  const repo = states.get(taskId)?.repos.find((item) => item.repoId === repoId);
  return !!repo?.steps.some((step) => step.status === "waiting");
}

/** Repositories whose setup waits for review, leaving out the ones already running. */
export function reviewableSetups({ id, setupWaiting = [] }: Task) {
  const running = states
    .get(id)
    ?.repos.filter((repo) => repo.steps.some((step) => step.status === "running"))
    .map((repo) => repo.repoId);
  return setupWaiting.filter((repoId) => !running?.includes(repoId));
}

export function clearTaskSetup(taskId: string) {
  states.delete(taskId);
  runs.delete(taskId);
  notifyTaskSetup();
}

export function dismissTaskSetup(taskId: string) {
  const state = states.get(taskId);
  if (state) updateTaskSetup(taskId, { ...state, dismissed: true });
}

export function markTaskSetupDetailsViewed(taskId: string) {
  const state = states.get(taskId);
  if (state && !state.detailsViewed) updateTaskSetup(taskId, { ...state, detailsViewed: true });
}
