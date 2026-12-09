// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { RecentlyViewedModal } from "./RecentlyViewedModal";
import { NavigationEntry } from "../../navigation/history";
import { Task } from "../../types";

afterEach(cleanup);

const task = (id: string, workspaceId = "w1", title?: string): Task => ({
  id,
  workspaceId,
  branchName: `feature/${id}`,
  linearIssueTitle: title,
  members: [],
  createdAt: "2026-09-06T00:00:00.000Z",
});
const visit = (taskId: string, workspaceId = "w1"): NavigationEntry => ({
  kind: "task",
  taskId,
  workspaceId,
  at: "2026-09-06T00:00:00.000Z",
});

function renderModal(tasks: Task[], visits: NavigationEntry[]) {
  const onClose = vi.fn();
  const onSelect = vi.fn();
  const modal = (open: boolean) => (
    <RecentlyViewedModal
      open={open}
      onClose={onClose}
      visits={visits}
      tasks={tasks}
      workspaces={[
        { id: "w1", name: "Current", repos: [] },
        { id: "w2", name: "Other", repos: [] },
      ]}
      selectedWorkspaceId="w1"
      openedTaskId={null}
      onSelect={onSelect}
    />
  );
  const view = render(modal(true));
  const reopen = () => {
    view.rerender(modal(false));
    view.rerender(modal(true));
  };
  return { onClose, onSelect, reopen };
}

describe("RecentlyViewedModal", () => {
  const tasks = [task("a", "w1", "First task"), task("b", "w2")];
  const visits = [visit("a"), visit("b", "w2")];

  it("lists recent tasks first and names the workspace only when it is another one", () => {
    renderModal(tasks, visits);
    const rows = screen.getAllByRole("button", { name: /^\d/ });
    expect(rows.map((row) => row.textContent)).toEqual(["0feature/bOther", "1First task"]);
  });

  it("moves with the arrow keys and visits the active task with Enter", () => {
    const { onClose, onSelect } = renderModal(tasks, visits);
    fireEvent.keyDown(document.body, { key: "ArrowDown" });
    fireEvent.keyDown(document.body, { key: "Enter" });
    expect(onClose).toHaveBeenCalledOnce();
    expect(onSelect).toHaveBeenCalledExactlyOnceWith(tasks[0]);
  });

  it("starts again from the most recent task when reopened", () => {
    const { onSelect, reopen } = renderModal(tasks, visits);
    fireEvent.keyDown(document.body, { key: "ArrowDown" });
    reopen();
    fireEvent.keyDown(document.body, { key: "Enter" });
    expect(onSelect).toHaveBeenCalledExactlyOnceWith(tasks[1]);
  });

  it("wraps around with ArrowUp", () => {
    const { onSelect } = renderModal(tasks, visits);
    fireEvent.keyDown(document.body, { key: "ArrowUp" });
    fireEvent.keyDown(document.body, { key: "Enter" });
    expect(onSelect).toHaveBeenCalledExactlyOnceWith(tasks[0]);
  });

  it("visits a task by its number and ignores numbers without a task", () => {
    const { onSelect } = renderModal(tasks, visits);
    fireEvent.keyDown(document.body, { key: "5" });
    expect(onSelect).not.toHaveBeenCalled();
    fireEvent.keyDown(document.body, { key: "1" });
    expect(onSelect).toHaveBeenCalledExactlyOnceWith(tasks[0]);
  });

  it("leaves modified keys to other shortcuts", () => {
    const { onSelect } = renderModal(tasks, visits);
    fireEvent.keyDown(document.body, { key: "1", metaKey: true });
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("makes the hovered task the one Enter visits", () => {
    const { onSelect } = renderModal(tasks, visits);
    fireEvent.mouseMove(screen.getByText("First task"));
    fireEvent.keyDown(document.body, { key: "Enter" });
    expect(onSelect).toHaveBeenCalledExactlyOnceWith(tasks[0]);
  });

  it("visits a task on click", () => {
    const { onSelect } = renderModal(tasks, visits);
    fireEvent.click(screen.getByText("First task"));
    expect(onSelect).toHaveBeenCalledExactlyOnceWith(tasks[0]);
  });

  it("explains when there is nothing to show", () => {
    const { onClose, onSelect } = renderModal([], []);
    expect(screen.getByText("No recently viewed tasks")).toBeInTheDocument();
    fireEvent.keyDown(document.body, { key: "ArrowDown" });
    fireEvent.keyDown(document.body, { key: "Enter" });
    expect(onSelect).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
  });

  it("focuses the active task so Tab and Enter agree", () => {
    const { onSelect } = renderModal(tasks, visits);
    const [first, second] = screen.getAllByRole("button", { name: /^\d/ });
    expect(first).toHaveFocus();
    fireEvent.keyDown(document.body, { key: "ArrowDown" });
    expect(second).toHaveFocus();
    fireEvent.focus(first);
    fireEvent.keyDown(document.body, { key: "Enter" });
    expect(onSelect).toHaveBeenCalledExactlyOnceWith(tasks[1]);
  });

  it("leaves keys to a dialog opened on top of it", () => {
    const { onSelect } = renderModal(tasks, visits);
    const above = document.createElement("div");
    above.setAttribute("role", "dialog");
    document.body.appendChild(above);
    fireEvent.keyDown(document.body, { key: "1" });
    above.remove();
    expect(onSelect).not.toHaveBeenCalled();
  });
});
