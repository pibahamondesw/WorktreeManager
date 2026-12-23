import { beforeEach, afterEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { GithubPrStatus, PullRequestInfo } from "../types";
import {
  githubPrStatus,
  invalidateGithubRepo,
  refreshGithubPrs,
  refreshGithubRepo,
  resetGithubCache,
} from "./github";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
const pr: PullRequestInfo = {
  repoSlug: "Org/Repo",
  number: 1,
  state: "draft",
  title: "One",
  url: "https://github.com/Org/Repo/pull/1",
};
const status: GithubPrStatus = { state: "open", isDraft: true, ci: "passing", review: "approved" };

beforeEach(() => {
  resetGithubCache();
  vi.mocked(invoke).mockReset().mockResolvedValue({ "org/repo#1": status });
  vi.useFakeTimers();
  vi.setSystemTime(new Date("2026-10-07"));
});
afterEach(() => vi.useRealTimers());

const prNumber = (number: number, repoSlug = pr.repoSlug) => ({ ...pr, repoSlug, number });
const requestedPrs = () =>
  vi
    .mocked(invoke)
    .mock.calls.map(([, args]) =>
      (args as { prs: { repoSlug: string; number: number }[] }).prs.map(
        ({ repoSlug, number }) => `${repoSlug}#${number}`
      )
    );

function pendingResponse() {
  let resolve!: (value: unknown) => void;
  vi.mocked(invoke).mockImplementationOnce(() => new Promise((done) => (resolve = done)));
  return (value: unknown) => resolve(value);
}

const flush = () => vi.advanceTimersByTimeAsync(0);

describe("GitHub cache", () => {
  it("asks for the PRs of several workspaces together and only once each", async () => {
    await Promise.all([
      refreshGithubPrs([pr, pr, prNumber(2)]),
      refreshGithubPrs([pr, prNumber(1, "other/repo")]),
    ]);
    expect(invoke).toHaveBeenCalledExactlyOnceWith("github_pr_status_batch", {
      prs: [
        { repoSlug: "org/repo", number: 1 },
        { repoSlug: "org/repo", number: 2 },
        { repoSlug: "other/repo", number: 1 },
      ],
    });
    expect(githubPrStatus(pr)).toEqual(status);
  });

  it("splits many PRs into bounded requests that fail independently", async () => {
    vi.mocked(invoke).mockRejectedValueOnce(new Error("timeout"));
    const prs = Array.from({ length: 61 }, (_, index) => prNumber(61 - index));
    await refreshGithubPrs(prs);
    expect(requestedPrs().map((keys) => keys.length)).toEqual([30, 30, 1]);
    expect(githubPrStatus(pr)).toEqual(status);
  });

  it("refreshes open PRs every minute, closed ones every five and merged ones never", async () => {
    const closed = prNumber(2);
    const merged = prNumber(3);
    vi.mocked(invoke).mockResolvedValue({
      "org/repo#1": status,
      "org/repo#2": { ...status, state: "closed" },
      "org/repo#3": { ...status, state: "merged" },
    });
    const refresh = (force = false) => refreshGithubPrs([pr, closed, merged], force);
    await refresh();
    await refresh();
    expect(invoke).toHaveBeenCalledOnce();
    vi.advanceTimersByTime(60 * 1000);
    await refresh();
    vi.advanceTimersByTime(4 * 60 * 1000);
    await refresh();
    await refresh(true);
    expect(requestedPrs().slice(1)).toEqual([
      ["org/repo#1"],
      ["org/repo#1", "org/repo#2"],
      ["org/repo#1", "org/repo#2"],
    ]);
  });

  it("counts the minute from the request, so a slow answer does not skip a cycle", async () => {
    const respond = pendingResponse();
    const slow = refreshGithubPrs([pr]);
    await vi.advanceTimersByTimeAsync(20 * 1000);
    respond({ "org/repo#1": status });
    await slow;
    await vi.advanceTimersByTimeAsync(40 * 1000);
    await refreshGithubPrs([pr]);
    expect(invoke).toHaveBeenCalledTimes(2);
  });

  it("shares overlapping requests and groups what is asked meanwhile", async () => {
    const respond = pendingResponse();
    const first = refreshGithubPrs([pr]);
    await flush();
    const second = refreshGithubPrs([pr, prNumber(2)]);
    const third = refreshGithubPrs([prNumber(1, "other/repo")]);
    await flush();
    expect(invoke).toHaveBeenCalledOnce();
    respond({ "org/repo#1": status });
    await Promise.all([first, second, third]);
    expect(requestedPrs()).toEqual([["org/repo#1"], ["org/repo#2", "other/repo#1"]]);
  });

  it("does not make a forced refresh wait for a background one", async () => {
    const respond = pendingResponse();
    const background = refreshGithubPrs([prNumber(2)]);
    await flush();
    await refreshGithubPrs([pr], true);
    expect(githubPrStatus(pr)).toEqual(status);
    respond({});
    await background;
  });

  it("discards a response started before ready invalidation", async () => {
    await refreshGithubPrs([pr]);
    const respond = pendingResponse();
    const pending = refreshGithubPrs([pr], true);
    invalidateGithubRepo(pr.repoSlug, pr);
    expect(githubPrStatus(pr)?.isDraft).toBe(false);
    const ready = { ...status, isDraft: false, ci: "running" as const };
    vi.mocked(invoke).mockResolvedValueOnce({ "org/repo#1": ready });
    await refreshGithubRepo(pr.repoSlug);
    respond({ "org/repo#1": status });
    await pending;
    expect(githubPrStatus(pr)).toEqual(ready);
  });

  it("keeps the last status when GitHub fails and retries once per cycle", async () => {
    await refreshGithubPrs([pr]);
    vi.advanceTimersByTime(60 * 1000);
    vi.mocked(invoke).mockRejectedValueOnce(new Error("offline"));
    await Promise.all([refreshGithubPrs([pr]), refreshGithubPrs([pr])]);
    await refreshGithubPrs([pr]);
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(githubPrStatus(pr)).toEqual(status);
    vi.advanceTimersByTime(60 * 1000);
    const passed = { ...status, isDraft: false };
    vi.mocked(invoke).mockResolvedValueOnce({ "org/repo#1": passed });
    await refreshGithubPrs([pr]);
    expect(githubPrStatus(pr)).toEqual(passed);
  });

  it("does not repeat a request that failed while others waited for it", async () => {
    let fail!: (error: Error) => void;
    vi.mocked(invoke).mockImplementationOnce(
      () => new Promise((_resolve, reject) => (fail = reject))
    );
    const first = refreshGithubPrs([pr]);
    await flush();
    const second = refreshGithubPrs([pr]);
    fail(new Error("timeout"));
    await Promise.all([first, second]);
    expect(invoke).toHaveBeenCalledOnce();
  });

  it("retries right after a failure when forced or invalidated", async () => {
    vi.mocked(invoke).mockRejectedValue(new Error("offline"));
    await refreshGithubPrs([pr]);
    await refreshGithubPrs([pr], true);
    invalidateGithubRepo(pr.repoSlug);
    await refreshGithubPrs([pr]);
    expect(invoke).toHaveBeenCalledTimes(3);
  });

  it("leaves out PR numbers GitHub cannot accept", async () => {
    await refreshGithubPrs([pr, prNumber(99999999999)]);
    expect(requestedPrs()).toEqual([["org/repo#1"]]);
  });

  it("updates the other repositories when one is inaccessible", async () => {
    const hidden = prNumber(1, "private/repo");
    await refreshGithubPrs([hidden, pr]);
    expect(githubPrStatus(pr)).toEqual(status);
    expect(githubPrStatus(hidden)).toBeUndefined();
    await refreshGithubPrs([hidden, pr]);
    expect(invoke).toHaveBeenCalledOnce();
  });
});
