import { invoke } from "@tauri-apps/api/core";
import { useSyncExternalStore } from "react";
import { GithubPrCheck, GithubPrStatus, PullRequestInfo } from "../types";

/** Under the one-minute refresh cycle, so a cycle that starts slightly early still finds open PRs due. */
const OPEN_PR_REFRESH_INTERVAL_MS = 50 * 1000;
const GITHUB_REFRESH_INTERVAL_MS = 5 * 60 * 1000;
const MAX_PRS_PER_REQUEST = 30;
const MAX_GRAPHQL_INT = 2 ** 31 - 1;
interface Entry {
  status?: GithubPrStatus;
  fetchedAt: number;
  pendingReady?: boolean;
}
let entries: Record<string, Entry> = {};
const listeners = new Set<() => void>();
const generations = new Map<string, number>();
const inFlight = new Map<string, Promise<void>>();
const failedAt = new Map<string, number>();
let queued: { keys: Set<string>; done: Promise<void> } | undefined;
let lastQueued: Promise<void> = Promise.resolve();

export function prKey(pr: Pick<PullRequestInfo, "repoSlug" | "number">): string {
  return `${pr.repoSlug.toLowerCase()}#${pr.number}`;
}

const repoOf = (key: string) => key.slice(0, key.lastIndexOf("#"));
const generationOf = (key: string) => generations.get(repoOf(key)) ?? 0;

function publish(next: Record<string, Entry>) {
  entries = next;
  listeners.forEach((listener) => listener());
}

export function useGithubPrStatuses() {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    () => entries
  );
}

export function githubPrStatus(pr: PullRequestInfo): GithubPrStatus | undefined {
  return entries[prKey(pr)]?.status;
}

export function setPrReadyPending(pr: PullRequestInfo, pendingReady: boolean) {
  const key = prKey(pr);
  publish({
    ...entries,
    [key]: { ...entries[key], fetchedAt: entries[key]?.fetchedAt ?? 0, pendingReady },
  });
}

export function invalidateGithubRepo(repoSlug: string, readyPr?: PullRequestInfo) {
  const slug = repoSlug.toLowerCase();
  generations.set(slug, (generations.get(slug) ?? 0) + 1);
  for (const key of inFlight.keys()) if (repoOf(key) === slug) inFlight.delete(key);
  for (const key of failedAt.keys()) if (repoOf(key) === slug) failedAt.delete(key);
  const next = { ...entries };
  for (const key of Object.keys(next)) {
    if (repoOf(key) === slug) next[key] = { ...next[key], fetchedAt: 0 };
  }
  if (readyPr && next[prKey(readyPr)]?.status) {
    const key = prKey(readyPr);
    next[key] = { ...next[key], status: { ...next[key].status!, isDraft: false } };
  }
  publish(next);
}

function isDue(key: string, force: boolean): boolean {
  const failed = failedAt.get(key);
  if (!force && failed !== undefined && Date.now() - failed < OPEN_PR_REFRESH_INTERVAL_MS)
    return false;
  const entry = entries[key];
  if (!entry) return true;
  if (entry.status?.state === "merged") return false;
  const interval =
    entry.status?.state === "open" ? OPEN_PR_REFRESH_INTERVAL_MS : GITHUB_REFRESH_INTERVAL_MS;
  return force || Date.now() - entry.fetchedAt >= interval;
}

async function requestStatuses(keys: string[]): Promise<void> {
  const startedAt = Date.now();
  const startedGenerations = new Map(keys.map((key) => [key, generationOf(key)]));
  const isCurrent = (key: string) => startedGenerations.get(key) === generationOf(key);
  let statuses: Record<string, GithubPrStatus>;
  try {
    statuses = await invoke<Record<string, GithubPrStatus>>("github_pr_status_batch", {
      prs: keys.map((key) => ({
        repoSlug: repoOf(key),
        number: Number(key.slice(key.lastIndexOf("#") + 1)),
      })),
    });
  } catch {
    for (const key of keys.filter(isCurrent)) failedAt.set(key, startedAt);
    return;
  }
  const next = { ...entries };
  for (const key of keys.filter(isCurrent)) {
    failedAt.delete(key);
    next[key] = {
      ...next[key],
      fetchedAt: startedAt,
      status: statuses[key] ?? next[key]?.status,
    };
  }
  publish(next);
}

async function fetchDue(keys: string[], force: boolean): Promise<void> {
  const requests = new Set<Promise<void>>();
  const due = keys.filter((key) => {
    const active = inFlight.get(key);
    if (active) requests.add(active);
    return !active && isDue(key, force);
  });
  for (let start = 0; start < due.length; start += MAX_PRS_PER_REQUEST) {
    const batch = due.slice(start, start + MAX_PRS_PER_REQUEST);
    const request = requestStatuses(batch).finally(() => {
      for (const key of batch) if (inFlight.get(key) === request) inFlight.delete(key);
    });
    for (const key of batch) inFlight.set(key, request);
    requests.add(request);
  }
  await Promise.all(requests);
}

/** Runs one background refresh at a time, so what several workspaces ask meanwhile goes together. */
function enqueue(keys: string[]): Promise<void> {
  if (!queued) {
    const batch = { keys: new Set<string>(), done: Promise.resolve() };
    batch.done = lastQueued.then(() => {
      if (queued === batch) queued = undefined;
      return fetchDue([...batch.keys], false);
    });
    queued = batch;
    lastQueued = batch.done;
  }
  for (const key of keys) queued.keys.add(key);
  return queued.done;
}

export async function refreshGithubPrs(prs: PullRequestInfo[], force = false): Promise<void> {
  const valid = prs.filter((pr) => pr.number > 0 && pr.number <= MAX_GRAPHQL_INT);
  const keys = [...new Set(valid.map(prKey))];
  if (force) return fetchDue(keys, true);
  const wanted = keys.filter((key) => inFlight.has(key) || isDue(key, false));
  if (wanted.length) await enqueue(wanted);
}

export async function refreshGithubRepo(repoSlug: string): Promise<void> {
  const slug = repoSlug.toLowerCase();
  await fetchDue(
    Object.keys(entries).filter((key) => repoOf(key) === slug),
    true
  );
}

export function resetGithubCache() {
  for (const key of inFlight.keys()) generations.set(repoOf(key), generationOf(key) + 1);
  inFlight.clear();
  failedAt.clear();
  queued = undefined;
  lastQueued = Promise.resolve();
  publish({});
}

export function fetchGithubPrChecks(pr: PullRequestInfo): Promise<GithubPrCheck[]> {
  return invoke<GithubPrCheck[]>("github_pr_checks", {
    repoSlug: pr.repoSlug.toLowerCase(),
    prNumber: pr.number,
  });
}
