// @vitest-environment jsdom
import { expect, it, vi } from "vitest";
import { act, renderHook, waitFor } from "@testing-library/react";
import { useAutoDeleteFinished } from "./useAutoDeleteFinished";
import { GitStatus, Task } from "../types";

const DAY = 24 * 60 * 60 * 1000;
const NOW = Date.parse("2026-03-01T00:00:00.000Z");
const clean: GitStatus = { ahead: 0, behind: 0, dirty: false, last_commit_epoch: 0 };
const task = (id: string, shelvedDaysAgo?: number): Task => ({
  id,
  workspaceId: "w1",
  branchName: id,
  members: [{ repoId: "r", repoName: "r", localPath: "/r", path: `/wt/${id}`, branchName: id }],
  createdAt: "2026-01-01T00:00:00.000Z",
  shelvedAt:
    shelvedDaysAgo === undefined ? undefined : new Date(NOW - shelvedDaysAgo * DAY).toISOString(),
});
const statuses = (...ids: string[]) =>
  Object.fromEntries(ids.map((id) => [`/wt/${id}`, clean])) as Record<string, GitStatus>;

function renderAutoDelete(
  tasks: Task[],
  deleteTask: (id: string) => Promise<unknown> = vi.fn().mockResolvedValue(undefined),
  openTaskId: string | null = null
) {
  const props = {
    tasks,
    gitStatuses: statuses(...tasks.map((item) => item.id)),
    settings: { finishedDays: 30, since: "2026-01-01T00:00:00.000Z" },
    now: NOW,
    openTaskId,
    deleteTask,
  };
  const view = renderHook((current: typeof props) => useAutoDeleteFinished(current), {
    initialProps: props,
  });
  return {
    deleteTask,
    rerender: (next: Partial<typeof props>) => view.rerender({ ...props, ...next }),
  };
}

it("deletes the due tasks one at a time", async () => {
  const finishers: (() => void)[] = [];
  const deleteTask = vi.fn(() => new Promise<void>((resolve) => finishers.push(resolve)));
  renderAutoDelete([task("a", 31), task("b", 5), task("c", 40), task("d")], deleteTask);
  await waitFor(() => expect(deleteTask).toHaveBeenCalledWith("a"));
  expect(deleteTask).toHaveBeenCalledOnce();
  await act(async () => finishers[0]());
  await waitFor(() => expect(deleteTask).toHaveBeenLastCalledWith("c"));
  expect(deleteTask).toHaveBeenCalledTimes(2);
});

it("keeps the task that is open", async () => {
  const { deleteTask } = renderAutoDelete([task("a", 31)], undefined, "a");
  await act(async () => undefined);
  expect(deleteTask).not.toHaveBeenCalled();
});

it("skips a queued task that stopped being due before its turn", async () => {
  let finish!: () => void;
  const deleteTask = vi.fn(() => new Promise<void>((resolve) => (finish = resolve)));
  const { rerender } = renderAutoDelete([task("a", 31), task("b", 31)], deleteTask);
  await waitFor(() => expect(deleteTask).toHaveBeenCalledWith("a"));
  rerender({ openTaskId: "b" });
  await act(async () => finish());
  expect(deleteTask).toHaveBeenCalledOnce();
});

it("does not retry a blocked deletion in the same session", async () => {
  const deleteTask = vi.fn().mockRejectedValue(new Error("teardown needs approval"));
  const { rerender } = renderAutoDelete([task("a", 31)], deleteTask);
  await waitFor(() => expect(deleteTask).toHaveBeenCalledOnce());
  rerender({ now: NOW + DAY });
  await act(async () => undefined);
  expect(deleteTask).toHaveBeenCalledOnce();
});
