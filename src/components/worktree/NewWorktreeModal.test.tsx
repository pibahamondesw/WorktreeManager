// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { NewWorktreeModal } from "./NewWorktreeModal";
import { CreateTaskInput, OperationError, TaskReady } from "../../services/operations";
import { LinearIssue, Task, Workspace } from "../../types";

type NewWorktreeModalPropsForTest = React.ComponentProps<typeof NewWorktreeModal>;

const linearMock = vi.hoisted(() => ({
  current: null as null | Record<string, ReturnType<typeof vi.fn>>,
}));
const createIssue = vi.fn<NewWorktreeModalPropsForTest["onCreateIssue"]>();
vi.mock("../../contexts/useLinear", () => ({ useLinear: () => linearMock.current }));
vi.mock("../../hooks/useEditorOcclusion", () => ({ useEditorOcclusion: vi.fn() }));
vi.mock("../../services/store", () => ({ persist: vi.fn() }));
vi.mock("../../services/taskSessions", () => ({ closeTaskSessions: vi.fn() }));
afterEach(() => {
  cleanup();
  linearMock.current = null;
  createIssue.mockReset();
});

const workspace: Workspace = {
  id: "workspace",
  name: "Workspace",
  repos: [{ id: "api", name: "API", localPath: "/api", worktreeBasePath: "/worktrees" }],
};
const task: Task = {
  id: "task",
  workspaceId: workspace.id,
  branchName: "feature",
  createdAt: "2026-09-22",
  members: [
    {
      repoId: "api",
      repoName: "API",
      localPath: "/api",
      path: "/worktrees/feature",
      branchName: "feature",
    },
  ],
};

it("opens and closes on readiness while setup remains pending, without duplicate submissions", async () => {
  let notifyReady!: TaskReady;
  let finish!: () => void;
  const pending = new Promise<void>((resolve) => {
    finish = resolve;
  });
  const onCreated = vi.fn(
    async (_input: CreateTaskInput, _progress?: (message: string) => void, ready?: TaskReady) => {
      notifyReady = ready!;
      await pending;
      return { data: task, warnings: [] };
    }
  );
  const onClose = vi.fn();
  const onOpenTask = vi.fn().mockResolvedValue(true);
  render(
    <NewWorktreeModal
      open
      workspace={workspace}
      editorApp="cursor"
      onCreated={onCreated}
      onCreateIssue={createIssue}
      onClose={onClose}
      onOpenTask={onOpenTask}
    />
  );
  const branch = screen.getByRole("textbox", { name: "Branch name" });
  fireEvent.change(branch, { target: { value: "feature" } });
  fireEvent.keyDown(branch, { key: "Enter" });
  fireEvent.keyDown(branch, { key: "Enter" });
  fireEvent.keyDown(document, { key: "Escape" });
  expect(onCreated).toHaveBeenCalledOnce();
  expect(onClose).not.toHaveBeenCalled();
  await act(async () => {
    await notifyReady(task);
  });
  expect(onOpenTask).toHaveBeenCalledWith(task, expect.any(Object));
  expect(onClose).toHaveBeenCalledOnce();
  await act(async () => {
    finish();
  });
  expect(onClose).toHaveBeenCalledOnce();
});

it("shows completed and failed destinations for partial creation", async () => {
  const onCreated = vi.fn().mockRejectedValue(
    new OperationError("create_failed", "Failed: Web · /web/feature\nfatal: no space left", {
      completedMembers: task.members,
      failedMembers: [],
    })
  );
  render(
    <NewWorktreeModal
      open
      workspace={workspace}
      editorApp="cursor"
      onCreated={onCreated}
      onCreateIssue={createIssue}
      onClose={vi.fn()}
    />
  );
  fireEvent.change(screen.getByRole("textbox", { name: "Branch name" }), {
    target: { value: "feature" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Create Task" }));
  await waitFor(() =>
    expect(screen.getByText(/Created: API/)).toHaveTextContent(
      "Failed: Web · /web/feature fatal: no space left"
    )
  );
});

it("creates the Linear issue first and uses its branch name for the task", async () => {
  const order: string[] = [];
  const createdIssue = {
    id: "issue-1",
    identifier: "WOR-1",
    title: "New thing",
    branchName: "me/wor-1-new-thing",
    priority: 0,
    updatedAt: "2026-10-04",
  };
  linearMock.current = {
    fetchSuggestedIssues: vi.fn().mockResolvedValue([]),
    listTeams: vi.fn().mockResolvedValue([{ id: "team-1", key: "WOR", name: "Worktree" }]),
    forgetSuggestions: vi.fn(),
  };
  createIssue.mockImplementation(async () => {
    order.push("issue");
    return createdIssue;
  });
  const onCreated = vi.fn(async (input: CreateTaskInput) => {
    order.push(`task:${input.branchName}`);
    return { data: task, warnings: [] };
  });
  render(
    <NewWorktreeModal
      open
      workspace={workspace}
      editorApp="cursor"
      onCreated={onCreated}
      onCreateIssue={createIssue}
      onClose={vi.fn()}
    />
  );

  fireEvent.click(await screen.findByText("Create without Linear issue"));
  fireEvent.click(screen.getByLabelText("Also create Linear issue"));
  fireEvent.change(screen.getByPlaceholderText("What needs to be done?"), {
    target: { value: "New thing" },
  });
  await waitFor(() => expect(screen.getByRole("combobox")).toHaveValue("team-1"));
  fireEvent.click(screen.getByRole("button", { name: "Create Task" }));

  await waitFor(() => expect(onCreated).toHaveBeenCalled());
  expect(createIssue).toHaveBeenCalledWith("workspace", {
    id: expect.any(String) as unknown,
    team: "team-1",
    title: "New thing",
    description: "",
  });
  expect(order).toEqual(["issue", "task:me/wor-1-new-thing"]);
  expect(onCreated.mock.calls[0][0]).toMatchObject({
    branchName: "me/wor-1-new-thing",
    linearIssue: { id: "issue-1", identifier: "WOR-1" },
    startIssue: true,
  });
  expect(linearMock.current.forgetSuggestions).toHaveBeenCalledOnce();
});

async function renderNewIssueForm(
  onCreated: NewWorktreeModalPropsForTest["onCreated"],
  repos = workspace.repos
) {
  const service = {
    fetchSuggestedIssues: vi.fn().mockResolvedValue([]),
    listTeams: vi.fn().mockResolvedValue([{ id: "team-1", key: "WOR", name: "Worktree" }]),
    forgetSuggestions: vi.fn(),
  };
  linearMock.current = service;
  createIssue.mockResolvedValue({
    id: "issue-1",
    identifier: "WOR-1",
    title: "New thing",
    branchName: "me/wor-1-new-thing",
    priority: 0,
    updatedAt: "2026-10-04",
  });
  render(
    <NewWorktreeModal
      open
      workspace={{ ...workspace, repos }}
      editorApp="cursor"
      onCreated={onCreated}
      onCreateIssue={createIssue}
      onClose={vi.fn()}
    />
  );
  fireEvent.click(await screen.findByText("Create without Linear issue"));
  fireEvent.click(screen.getByLabelText("Also create Linear issue"));
  fireEvent.change(screen.getByPlaceholderText("What needs to be done?"), {
    target: { value: "New thing" },
  });
  await waitFor(() => expect(screen.getByRole("combobox")).toHaveValue("team-1"));
}

it("reuses a created issue after worktree failure and locks its fields", async () => {
  const onCreated = vi
    .fn()
    .mockRejectedValueOnce(new Error("worktree failed"))
    .mockResolvedValue({ data: task, warnings: [] });
  await renderNewIssueForm(onCreated);
  fireEvent.click(screen.getByRole("button", { name: "Create Task" }));
  await screen.findByText("worktree failed");
  expect(screen.getByLabelText("Issue title")).toBeDisabled();
  expect(screen.getByLabelText("Team")).toBeDisabled();
  expect(screen.getByLabelText("Description (optional)")).toBeDisabled();
  expect(screen.getByText(/Issue WOR-1 was created/)).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Create Task" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalledTimes(2));
  expect(createIssue).toHaveBeenCalledOnce();
  expect(onCreated.mock.calls[1][0]).toEqual(onCreated.mock.calls[0][0]);
});

it("uses the manual branch after disabling issue creation and retains the issue for a later retry", async () => {
  const onCreated = vi.fn().mockRejectedValue(new Error("worktree failed"));
  await renderNewIssueForm(onCreated);
  fireEvent.click(screen.getByRole("button", { name: "Create Task" }));
  await screen.findByText("worktree failed");
  fireEvent.click(screen.getByLabelText("Also create Linear issue"));
  fireEvent.change(screen.getByRole("textbox", { name: "Branch name" }), {
    target: { value: "manual-retry" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Create Task" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalledTimes(2));
  expect(onCreated.mock.calls[1][0]).toEqual({
    workspaceId: "workspace",
    branchName: "manual-retry",
    repoIds: ["api"],
  });
  await screen.findByText("worktree failed");
  fireEvent.click(screen.getByLabelText("Also create Linear issue"));
  expect(screen.getByLabelText("Issue title")).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "Create Task" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalledTimes(3));
  expect(createIssue).toHaveBeenCalledOnce();
  expect(onCreated.mock.calls[2][0]).toMatchObject({ linearIssue: { id: "issue-1" } });
});

it("retries with the same issue id, and corrects the draft, when Linear fails to create it", async () => {
  const onCreated = vi.fn().mockResolvedValue({ data: task, warnings: [] });
  await renderNewIssueForm(onCreated);
  createIssue.mockRejectedValueOnce(new Error("Linear unavailable"));
  fireEvent.click(screen.getByRole("button", { name: "Create Task" }));
  await screen.findByText("Linear unavailable");
  expect(onCreated).not.toHaveBeenCalled();
  expect(screen.getByLabelText("Issue title")).toBeEnabled();
  fireEvent.change(screen.getByLabelText("Issue title"), { target: { value: "Corrected title" } });
  fireEvent.click(screen.getByRole("button", { name: "Create Task" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalledOnce());
  expect(createIssue).toHaveBeenLastCalledWith("workspace", {
    id: createIssue.mock.calls[0][1].id,
    team: "team-1",
    title: "Corrected title",
    description: "",
  });
});

it("validates repository selection before creating an issue and passes only selected repositories", async () => {
  const onCreated = vi.fn().mockResolvedValue({ data: task, warnings: [] });
  await renderNewIssueForm(onCreated, [
    ...workspace.repos,
    { id: "web", name: "Web", localPath: "/web", worktreeBasePath: "/webtrees" },
  ]);
  fireEvent.click(screen.getByLabelText("API"));
  fireEvent.click(screen.getByLabelText("Web"));
  fireEvent.click(screen.getByRole("button", { name: "Create Task" }));
  await screen.findByText("Select at least one repository");
  expect(createIssue).not.toHaveBeenCalled();
  fireEvent.click(screen.getByLabelText("Web"));
  fireEvent.click(screen.getByRole("button", { name: "Create Task" }));
  await waitFor(() => expect(onCreated).toHaveBeenCalledOnce());
  expect(onCreated.mock.calls[0][0]).toMatchObject({ repoIds: ["web"] });
});

it("toggles all repositories from the checklist header", async () => {
  const onCreated = vi.fn().mockResolvedValue({ data: task, warnings: [] });
  await renderNewIssueForm(onCreated, [
    ...workspace.repos,
    { id: "web", name: "Web", localPath: "/web", worktreeBasePath: "/webtrees" },
  ]);
  const toggleAll = screen.getByRole("checkbox", {
    name: /Repositories in this task/,
  }) as HTMLInputElement;
  fireEvent.click(toggleAll);
  expect(screen.getByLabelText("API")).not.toBeChecked();
  expect(screen.getByLabelText("Web")).not.toBeChecked();
  fireEvent.click(screen.getByLabelText("Web"));
  expect(toggleAll.indeterminate).toBe(true);
  fireEvent.click(toggleAll);
  expect(screen.getByLabelText("API")).toBeChecked();
  expect(screen.getByLabelText("Web")).toBeChecked();
  expect(toggleAll).toBeChecked();
});

it("lists the checklist repositories alphabetically", async () => {
  await renderNewIssueForm(vi.fn(), [
    { id: "web", name: "web", localPath: "/web", worktreeBasePath: "/webtrees" },
    ...workspace.repos,
  ]);
  const api = screen.getByLabelText("API");
  const web = screen.getByLabelText("web");
  expect(api.compareDocumentPosition(web) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

it("prevents duplicate submissions and mode changes while issue creation is pending", async () => {
  const onCreated = vi.fn().mockResolvedValue({ data: task, warnings: [] });
  await renderNewIssueForm(onCreated);
  let finish!: (issue: LinearIssue) => void;
  const pending = new Promise<LinearIssue>((resolve) => {
    finish = resolve;
  });
  createIssue.mockReturnValueOnce(pending);
  const title = screen.getByLabelText("Issue title");
  fireEvent.keyDown(title, { key: "Enter" });
  fireEvent.keyDown(title, { key: "Enter" });
  expect(createIssue).toHaveBeenCalledOnce();
  expect(onCreated).not.toHaveBeenCalled();
  expect(screen.getByLabelText("Also create Linear issue")).toBeDisabled();
  expect(screen.getByRole("button", { name: "Back to Linear issues" })).toBeDisabled();
  await act(async () => {
    finish({
      id: "issue-1",
      identifier: "WOR-1",
      title: "New thing",
      branchName: "me/wor-1-new-thing",
      priority: 0,
      updatedAt: "2026-10-04",
    });
  });
  expect(onCreated).toHaveBeenCalledOnce();
});

it("shows team loading errors and keeps issue creation disabled", async () => {
  const onCreated = vi.fn();
  linearMock.current = {
    fetchSuggestedIssues: vi.fn().mockResolvedValue([]),
    listTeams: vi.fn().mockRejectedValue(new Error("offline")),
  };
  render(
    <NewWorktreeModal
      open
      workspace={workspace}
      editorApp="cursor"
      onCreated={onCreated}
      onCreateIssue={createIssue}
      onClose={vi.fn()}
    />
  );
  fireEvent.click(await screen.findByText("Create without Linear issue"));
  fireEvent.click(screen.getByLabelText("Also create Linear issue"));
  fireEvent.change(screen.getByLabelText("Issue title"), { target: { value: "New thing" } });
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not load Linear teams");
  expect(screen.getByRole("button", { name: "Create Task" })).toBeDisabled();
  expect(createIssue).not.toHaveBeenCalled();
  expect(onCreated).not.toHaveBeenCalled();
});
