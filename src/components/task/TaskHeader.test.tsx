// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { openUrl } from "@tauri-apps/plugin-opener";

vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));

import { TaskHeader } from "./TaskHeader";
import { IssueLinearInfo, Task } from "../../types";

const task = {
  id: "t1",
  branchName: "feat/x",
  linearIssueId: "issue",
  linearIssueIdentifier: "WOR-79",
  members: [],
} as unknown as Task;

const linearInfo: IssueLinearInfo = {
  status: null,
  prs: [
    {
      url: "https://github.com/o/r/pull/424",
      title: "First",
      state: "open",
      number: 424,
      repoSlug: "o/r",
    },
    {
      url: "https://github.com/o/r/pull/425",
      title: "Second",
      state: "merged",
      number: 425,
      repoSlug: "o/r",
    },
  ],
} as unknown as IssueLinearInfo;

afterEach(cleanup);
beforeEach(() => vi.mocked(openUrl).mockReset().mockResolvedValue(undefined));

const renderHeader = (info?: IssueLinearInfo, orgUrlKey?: string | null, headerTask = task) =>
  render(
    <TaskHeader
      task={headerTask}
      linearInfo={info}
      linearOrgUrlKey={orgUrlKey}
      sessionStatus={{ kind: "running" }}
      sidebarCollapsed={false}
      onExpandSidebar={vi.fn()}
      onBack={vi.fn()}
    />
  );

it.each([
  [undefined, "https://linear.app/issue/WOR-79"],
  ["my-org", "https://linear.app/my-org/issue/WOR-79"],
])("opens the Linear issue with organization %s before issue details load", (orgUrlKey, url) => {
  renderHeader(undefined, orgUrlKey);
  const link = screen.getByRole("link", { name: "WOR-79" });
  expect(link).toHaveAttribute("href", url);
  expect(fireEvent.click(link)).toBe(false);
  expect(openUrl).toHaveBeenCalledExactlyOnceWith(url);
});

it("offers to review the setup only while one waits", () => {
  renderHeader();
  expect(screen.queryByRole("button", { name: "Review setup" })).not.toBeInTheDocument();
  cleanup();
  const onReviewSetup = vi.fn();
  render(
    <TaskHeader
      task={task}
      sessionStatus={{ kind: "running" }}
      sidebarCollapsed={false}
      onExpandSidebar={vi.fn()}
      onBack={vi.fn()}
      onReviewSetup={onReviewSetup}
    />
  );
  fireEvent.click(screen.getByRole("button", { name: "Review setup" }));
  expect(onReviewSetup).toHaveBeenCalledOnce();
});

it("handles modified and middle clicks without navigating the webview", () => {
  renderHeader();
  const link = screen.getByRole("link", { name: "WOR-79" });
  expect(fireEvent.click(link, { metaKey: true })).toBe(false);
  expect(
    fireEvent(link, new MouseEvent("auxclick", { bubbles: true, cancelable: true, button: 1 }))
  ).toBe(false);
  fireEvent(link, new MouseEvent("auxclick", { bubbles: true, cancelable: true, button: 2 }));
  expect(openUrl).toHaveBeenCalledTimes(2);
});

it("reports opening failures and lets the user retry", async () => {
  vi.mocked(openUrl).mockRejectedValueOnce(new Error("Browser unavailable"));
  renderHeader();
  fireEvent.click(screen.getByRole("link", { name: "WOR-79" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not open Linear");
  fireEvent.click(screen.getByRole("link", { name: "WOR-79" }));
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(openUrl).toHaveBeenCalledTimes(2);
});

it("omits the Linear link for tasks without an issue", () => {
  renderHeader(undefined, "my-org", {
    ...task,
    linearIssueId: undefined,
    linearIssueIdentifier: undefined,
  });
  expect(screen.queryByRole("link")).not.toBeInTheDocument();
});

it("links every attached PR by number with its full title on hover", () => {
  renderHeader(linearInfo);
  expect(screen.getByTitle("#424: First")).toHaveTextContent("#424");
  fireEvent.click(screen.getByTitle("#425 (merged): Second"));
  expect(openUrl).toHaveBeenCalledWith("https://github.com/o/r/pull/425");
});

it("omits the PR links when the issue has none", () => {
  renderHeader({ ...linearInfo, prs: [] });
  expect(screen.queryByTitle(/^#\d+:/)).not.toBeInTheDocument();
});

it("shows the full title and branch name on hover", () => {
  renderHeader(undefined, null, { ...task, linearIssueTitle: "A long title" });
  expect(screen.getByTitle("A long title")).toHaveClass("truncate");
  expect(screen.getByTitle("feat/x")).toHaveTextContent("feat/x");
  expect(screen.getByTitle("feat/x").parentElement).toHaveClass(
    "grid-cols-[auto_minmax(4rem,max-content)]"
  );
});

it("orders shrink factors branch > title > PR list", () => {
  renderHeader(linearInfo, null, { ...task, linearIssueTitle: "A long title" });
  expect(screen.getByTitle("feat/x").parentElement).toHaveClass("shrink-[100000]");
  expect(screen.getByTitle("A long title").parentElement).toHaveClass("shrink-[100]");
  expect(screen.getByTitle("#424: First").closest(".overflow-hidden")).toHaveClass("shrink");
});

it("shows PR numbers without status badges", () => {
  renderHeader(linearInfo);
  expect(screen.getByTitle("#425 (merged): Second")).toHaveTextContent(/^#425$/);
  expect(screen.queryByText("merged")).not.toBeInTheDocument();
});

it("shows the session status as a dot and the Linear status nowhere", () => {
  renderHeader({
    ...linearInfo,
    status: { name: "In Review", type: "started" },
  } as IssueLinearInfo);
  expect(screen.getByRole("img", { name: "running" })).toHaveTextContent("");
  expect(screen.queryByText("running")).not.toBeInTheDocument();
  expect(screen.queryByText("In Review")).not.toBeInTheDocument();
});

it("disables the close button while the editor is closing", () => {
  render(
    <TaskHeader
      task={task}
      sessionStatus={{ kind: "running" }}
      sidebarCollapsed={false}
      onExpandSidebar={vi.fn()}
      onBack={vi.fn()}
      onCloseEditor={vi.fn()}
      closingEditor
    />
  );
  expect(screen.getByRole("button", { name: "Closing editor" })).toBeDisabled();
});

it("shows the usage of the task and of its issue", async () => {
  const usageReader = {
    readTaskTokenUsage: vi.fn().mockRejectedValue("task usage"),
    readIssueTokenUsage: vi.fn().mockRejectedValue("issue usage"),
  };
  const header = (headerTask: Task) => (
    <TaskHeader
      task={headerTask}
      sessionStatus={{ kind: "running" }}
      sidebarCollapsed={false}
      onExpandSidebar={vi.fn()}
      onBack={vi.fn()}
      usageReader={usageReader}
    />
  );
  const { rerender } = render(header(task));

  fireEvent.click(screen.getByRole("button", { name: "Token usage" }));
  expect(await screen.findByText("task usage")).toBeInTheDocument();
  expect(screen.getByRole("dialog").closest("[data-drag-region]")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "WOR-79" }));
  expect(await screen.findByText("issue usage")).toBeInTheDocument();
  expect(usageReader.readIssueTokenUsage).toHaveBeenCalledWith("WOR-79");

  rerender(header({ ...task, linearIssueIdentifier: undefined }));
  expect(await screen.findByText("task usage")).toBeInTheDocument();
  fireEvent.keyDown(document, { key: "Escape" });
  expect(screen.queryByRole("dialog")).toBeNull();
});
