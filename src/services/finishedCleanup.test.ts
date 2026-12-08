import { expect, it } from "vitest";
import { GitStatus, Task } from "../types";
import { AutoDeleteSettings, isDueForDeletion } from "./finishedCleanup";

const DAY = 24 * 60 * 60 * 1000;
const NOW = Date.parse("2026-03-01T00:00:00.000Z");
const SETTINGS: AutoDeleteSettings = { finishedDays: 30, since: "2026-01-01T00:00:00.000Z" };
const TASK: Task = {
  id: "t1",
  workspaceId: "w1",
  branchName: "feature",
  members: [
    { repoId: "api", repoName: "api", localPath: "/api", path: "/wt/api", branchName: "feature" },
    { repoId: "web", repoName: "web", localPath: "/web", path: "/wt/web", branchName: "feature" },
  ],
  createdAt: "2026-01-01T00:00:00.000Z",
  shelvedAt: new Date(NOW - 30 * DAY).toISOString(),
};
const clean: GitStatus = { ahead: 3, behind: 0, dirty: false, last_commit_epoch: 0 };
const CLEAN = { "/wt/api": clean, "/wt/web": clean };

function due(
  task: Partial<Task> = {},
  gitStatuses: Record<string, GitStatus> = CLEAN,
  settings = SETTINGS
) {
  return isDueForDeletion({ ...TASK, ...task }, gitStatuses, NOW, settings);
}

it("deletes a clean task once it spent the configured days in Finished", () => {
  expect(due()).toBe(true);
  expect(due({ shelvedAt: new Date(NOW - 29 * DAY).toISOString() })).toBe(false);
});

it("keeps tasks outside Finished", () => {
  expect(due({ shelvedAt: undefined })).toBe(false);
});

it("keeps every task while the rule is off or has not started counting", () => {
  expect(due({}, CLEAN, { finishedDays: null, since: SETTINGS.since })).toBe(false);
  expect(due({}, CLEAN, { finishedDays: 30, since: null })).toBe(false);
});

it("counts from when the rule was turned on", () => {
  const since = new Date(NOW - 10 * DAY).toISOString();
  expect(due({}, CLEAN, { finishedDays: 30, since })).toBe(false);
});

it("counts from the last visit or agent event in Finished", () => {
  expect(due({ lastActiveAt: new Date(NOW - DAY).toISOString() })).toBe(false);
});

it("keeps a task while any worktree has uncommitted changes", () => {
  expect(due({}, { ...CLEAN, "/wt/web": { ...clean, dirty: true } })).toBe(false);
});

it("waits until the status of every worktree is known", () => {
  expect(due({}, { "/wt/api": clean })).toBe(false);
});
