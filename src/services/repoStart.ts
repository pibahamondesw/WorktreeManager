/** `waiting` holds the script until the user approves its content in the app. */
export type RepoStartStatus = "waiting" | "running" | "stopping" | "stopped" | "finished" | "error";

export interface RepoStartState {
  repoId: string;
  repoName: string;
  variant?: string;
  status: RepoStartStatus;
  /** Counts runs, so an output view can reattach to the newest session. */
  run: number;
  message?: string;
  /** What a waiting script would run, for the user to review. */
  script?: string;
  /** Identifies the content shown, so approving it never trusts other content. */
  reviewed?: string;
}

const NO_STARTS: RepoStartState[] = [];
const states = new Map<string, RepoStartState[]>();
const listeners = new Set<() => void>();

export const subscribeRepoStarts = (listener: () => void) => {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
};

export const getRepoStarts = (taskId: string) => states.get(taskId) ?? NO_STARTS;

export const getRepoStart = (taskId: string, repoId: string) =>
  getRepoStarts(taskId).find((start) => start.repoId === repoId);

export const isStartActive = (start: RepoStartState | undefined) =>
  start?.status === "running" || start?.status === "stopping";

function setStarts(taskId: string, starts: RepoStartState[]) {
  if (starts.length) states.set(taskId, starts);
  else states.delete(taskId);
  listeners.forEach((listener) => listener());
}

export function updateRepoStart(taskId: string, start: RepoStartState) {
  const starts = getRepoStarts(taskId);
  setStarts(
    taskId,
    starts.some((item) => item.repoId === start.repoId)
      ? starts.map((item) => (item.repoId === start.repoId ? start : item))
      : [...starts, start]
  );
}

export function markStartStopping(taskId: string, repoId: string) {
  const start = getRepoStart(taskId, repoId);
  if (start?.status === "running") updateRepoStart(taskId, { ...start, status: "stopping" });
}

/** Records how a run ended, unless its task is gone or a newer run replaced it. */
export function finishRepoStart(
  taskId: string,
  repoId: string,
  run: number,
  outcome: { code: number | null } | { error: string }
) {
  const start = getRepoStart(taskId, repoId);
  if (!start || start.run !== run) return;
  const { repoName } = start;
  const ended = { repoId, repoName, run, variant: start.variant };
  if ("error" in outcome)
    return updateRepoStart(taskId, { ...ended, status: "error", message: outcome.error });
  if (start.status === "stopping" || outcome.code === null)
    return updateRepoStart(taskId, { ...ended, status: "stopped" });
  if (outcome.code === 0) return updateRepoStart(taskId, { ...ended, status: "finished" });
  updateRepoStart(taskId, {
    ...ended,
    status: "error",
    message: `Start script exited with code ${outcome.code}.`,
  });
}

export function dismissRepoStart(taskId: string, repoId: string) {
  setStarts(
    taskId,
    getRepoStarts(taskId).filter((start) => start.repoId !== repoId || isStartActive(start))
  );
}

const checkoutApprovals = new Map<string, Set<string>>();

export function checkoutStartApproved(
  taskId: string,
  repoId: string,
  hash: string,
  reviewed?: string
) {
  const key = JSON.stringify([repoId, hash]);
  const approved = checkoutApprovals.get(taskId) ?? new Set<string>();
  if (hash === reviewed) {
    approved.add(key);
    checkoutApprovals.set(taskId, approved);
  }
  return approved.has(key);
}

export function clearRepoStarts(taskId: string) {
  checkoutApprovals.delete(taskId);
  setStarts(taskId, []);
}
