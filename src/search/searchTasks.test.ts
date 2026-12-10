import { describe, it, expect } from "vitest";
import { searchTasks } from "./searchTasks";
import { Task, TaskMember, Workspace } from "../types";

const workspaces: Workspace[] = [
  { id: "ws-web", name: "Web", repos: [] },
  { id: "ws-api", name: "API", repos: [] },
];

function member(overrides: Partial<TaskMember> = {}): TaskMember {
  return {
    repoId: "r1",
    repoName: "frontend",
    localPath: "/repos/frontend",
    path: "/worktrees/frontend/branch",
    branchName: "feature/branch",
    ...overrides,
  };
}

function task(overrides: Partial<Task> = {}): Task {
  return {
    id: "t1",
    workspaceId: "ws-web",
    branchName: "feature/branch",
    members: [member()],
    createdAt: "2026-01-01T00:00:00.000Z",
    ...overrides,
  };
}

const quickSearch = task({
  id: "quick-search",
  linearIssueIdentifier: "WOR-49",
  linearIssueTitle: "Quick search de tarea",
  branchName: "pedrobahamondes/wor-49-quick-search-de-tarea",
  createdAt: "2026-02-01T00:00:00.000Z",
});

const apiFix = task({
  id: "api-fix",
  workspaceId: "ws-api",
  linearIssueIdentifier: "WOR-12",
  linearIssueTitle: "Fix search timeout",
  branchName: "pedrobahamondes/wor-12-fix-timeout",
  members: [member({ repoName: "backend", path: "/worktrees/backend/wor-12" })],
  createdAt: "2026-03-01T00:00:00.000Z",
});

function run(query: string, selectedWorkspaceId: string | null = "ws-web") {
  return searchTasks({
    tasks: [quickSearch, apiFix],
    workspaces,
    selectedWorkspaceId,
    query,
  });
}

const ids = (query: string, selectedWorkspaceId?: string | null) =>
  run(query, selectedWorkspaceId).map((r) => r.task.id);

describe("searchTasks", () => {
  it("returns every task for a blank query, current workspace first", () => {
    expect(ids("")).toEqual(["quick-search", "api-fix"]);
    expect(ids("", "ws-api")).toEqual(["api-fix", "quick-search"]);
  });

  it("matches the Linear identifier case-insensitively", () => {
    expect(ids("wor-49")).toEqual(["quick-search"]);
  });

  it("matches title text and branch text", () => {
    expect(ids("timeout")).toEqual(["api-fix"]);
    expect(ids("de-tarea")).toEqual(["quick-search"]);
  });

  it("puts current-workspace tasks ahead of better text matches elsewhere", () => {
    // "search" hits api-fix's title word-start and quick-search's title word-start,
    // but quick-search is in the selected workspace.
    expect(ids("search")).toEqual(["quick-search", "api-fix"]);
    expect(ids("search", "ws-api")).toEqual(["api-fix", "quick-search"]);
  });

  it("puts active sessions ahead of tasks in the current workspace", () => {
    const results = searchTasks({
      tasks: [quickSearch, apiFix],
      workspaces,
      selectedWorkspaceId: "ws-web",
      query: "",
      agentSessions: { "api-fix": { kind: "running" } },
    });
    expect(results.map((result) => result.task.id)).toEqual(["api-fix", "quick-search"]);
    expect(results[0].activeSession).toBe(true);
  });

  it("orders errors, agents needing input, idle sessions, then working ones", () => {
    const working = task({ id: "working", createdAt: "2026-04-01T00:00:00.000Z" });
    const idle = task({ id: "idle", createdAt: "2026-05-01T00:00:00.000Z" });
    const failed = task({ id: "failed" });
    const results = searchTasks({
      tasks: [quickSearch, apiFix, working, idle, failed],
      workspaces,
      selectedWorkspaceId: "ws-web",
      query: "",
      agentSessions: {
        failed: { kind: "running", hasError: true },
        idle: { kind: "running" },
        working: { kind: "running" },
      },
      agentActivities: {
        working: { state: "working", agent: "claude", surface: "chat", unread: false, at: 1 },
        "api-fix": { state: "waiting", agent: "codex", surface: "external", unread: false, at: 1 },
      },
    });
    expect(results.map((result) => result.task.id)).toEqual([
      "failed",
      "api-fix",
      "idle",
      "working",
      "quick-search",
    ]);
    expect(results.map((result) => result.indicator)).toEqual([
      "error",
      "input",
      "idle",
      "working",
      null,
    ]);
  });

  it("puts an unread finished agent before sessions that merely run", () => {
    const seen = task({ id: "seen", createdAt: "2026-05-01T00:00:00.000Z" });
    const unread = task({ id: "unread", workspaceId: "ws-api" });
    const done = { state: "done", agent: "claude", surface: "chat", at: 1 } as const;
    const results = searchTasks({
      tasks: [seen, unread],
      workspaces,
      selectedWorkspaceId: "ws-web",
      query: "",
      agentSessions: { seen: { kind: "running" }, unread: { kind: "running" } },
      agentActivities: {
        seen: { ...done, unread: false },
        unread: { ...done, unread: true },
      },
    });
    expect(results.map((result) => result.task.id)).toEqual(["unread", "seen"]);
    expect(results.map((result) => result.needsAction)).toEqual([true, false]);
  });

  it("filters tasks to active sessions", () => {
    const results = searchTasks({
      tasks: [quickSearch, apiFix],
      workspaces,
      selectedWorkspaceId: "ws-web",
      query: "session:active",
      agentSessions: {
        "quick-search": { kind: "exited", code: 0 },
        "api-fix": { kind: "running" },
      },
    });
    expect(results.map((result) => result.task.id)).toEqual(["api-fix"]);
  });

  it("ranks an exact identifier above a title hit within the same workspace", () => {
    const results = searchTasks({
      tasks: [
        task({ id: "title-hit", linearIssueTitle: "wor-49 mentioned here" }),
        task({ id: "id-hit", linearIssueIdentifier: "WOR-49" }),
      ],
      workspaces,
      selectedWorkspaceId: "ws-web",
      query: "wor-49",
    });
    expect(results.map((r) => r.task.id)).toEqual(["id-hit", "title-hit"]);
  });

  it("ANDs multiple terms", () => {
    expect(ids("fix timeout")).toEqual(["api-fix"]);
    expect(ids("fix de-tarea")).toEqual([]);
  });

  it("scopes with in: and supports OR values", () => {
    expect(ids("in:api")).toEqual(["api-fix"]);
    expect(ids("in:web|api")).toEqual(["quick-search", "api-fix"]);
  });

  it("filters by repo, branch, id and path", () => {
    expect(ids("repo:backend")).toEqual(["api-fix"]);
    expect(ids("branch:wor-12")).toEqual(["api-fix"]);
    expect(ids("id:wor-49")).toEqual(["quick-search"]);
    expect(ids("path:worktrees/backend")).toEqual(["api-fix"]);
  });

  it("excludes with negated terms and filters", () => {
    expect(ids("-fix")).toEqual(["quick-search"]);
    expect(ids("-in:web")).toEqual(["api-fix"]);
    expect(ids("search -in:api")).toEqual(["quick-search"]);
  });

  it("breaks ties by newest first", () => {
    const older = task({ id: "older", createdAt: "2026-01-01T00:00:00.000Z" });
    const newer = task({ id: "newer", createdAt: "2026-05-01T00:00:00.000Z" });
    const results = searchTasks({
      tasks: [older, newer],
      workspaces,
      selectedWorkspaceId: "ws-web",
      query: "",
    });
    expect(results.map((r) => r.task.id)).toEqual(["newer", "older"]);
  });

  it("breaks ties by last visit, falling back to createdAt for unvisited tasks", () => {
    const visitedLongAgo = task({ id: "visited-long-ago", createdAt: "2026-01-01T00:00:00.000Z" });
    const visitedRecently = task({ id: "visited-recently", createdAt: "2026-02-01T00:00:00.000Z" });
    const unvisitedNewest = task({ id: "unvisited-newest", createdAt: "2026-06-01T00:00:00.000Z" });
    const lastVisitAt = new Map([
      ["visited-long-ago", "2026-03-01T00:00:00.000Z"],
      ["visited-recently", "2026-09-01T00:00:00.000Z"],
    ]);
    const ids = (query: string) =>
      searchTasks({
        tasks: [visitedLongAgo, unvisitedNewest, visitedRecently],
        workspaces,
        selectedWorkspaceId: "ws-web",
        query,
        lastVisitAt,
      }).map((r) => r.task.id);
    expect(ids("")).toEqual(["visited-recently", "unvisited-newest", "visited-long-ago"]);
    expect(ids("branch")).toEqual(["visited-recently", "unvisited-newest", "visited-long-ago"]);
  });

  it("keeps a better text match above a more recently visited task", () => {
    const recentSubstring = task({ id: "recent", linearIssueTitle: "Refactor quick search" });
    const exactIdentifier = task({ id: "exact", linearIssueIdentifier: "WOR-1" });
    const results = searchTasks({
      tasks: [recentSubstring, exactIdentifier],
      workspaces,
      selectedWorkspaceId: "ws-web",
      query: "wor-1",
      lastVisitAt: new Map([["recent", "2026-09-01T00:00:00.000Z"]]),
    });
    expect(results.map((r) => r.task.id)).toEqual(["exact"]);
  });

  it("attaches the workspace and current-workspace flag to each result", () => {
    const [first] = run("wor-12");
    expect(first.workspace?.name).toBe("API");
    expect(first.inCurrentWorkspace).toBe(false);
  });
});

describe("pinned task ranking", () => {
  it.each(["", "feature"])("uses pin order before text score and recency for %j", (query) => {
    const tasks = [
      task({ id: "recent", createdAt: "2026-09-01", linearIssueTitle: "feature" }),
      task({ id: "second", pinOrder: 1 }),
      task({ id: "first", pinOrder: 0 }),
      task({ id: "excluded", pinOrder: 2, branchName: "other", members: [] }),
    ];
    const results = searchTasks({ tasks, workspaces, selectedWorkspaceId: "ws-web", query });
    expect(results.map((result) => result.task.id)).toEqual(
      query ? ["first", "second", "recent"] : ["first", "second", "excluded", "recent"]
    );
  });

  it("preserves agent and current-workspace priority", () => {
    const tasks = [
      task({ id: "pin", pinOrder: 0, workspaceId: "ws-api" }),
      task({ id: "current" }),
      task({ id: "agent", workspaceId: "ws-api" }),
    ];
    expect(
      searchTasks({
        tasks,
        workspaces,
        selectedWorkspaceId: "ws-web",
        query: "",
        agentSessions: { agent: { kind: "running" } },
      }).map((result) => result.task.id)
    ).toEqual(["agent", "current", "pin"]);
  });
});

it("filters projects with phrases, alternatives, exclusions and unassigned tasks", () => {
  const tasks = [
    task({ id: "payments", linearProjectName: "Payment API" }),
    task({ id: "ledger", linearProjectName: "Ledger" }),
    task({ id: "manual" }),
  ];
  const find = (query: string) =>
    searchTasks({ tasks, workspaces, selectedWorkspaceId: null, query })
      .map((result) => result.task.id)
      .sort();
  expect(find('project:"payment api"')).toEqual(["payments"]);
  expect(find("project:payment|ledger")).toEqual(["ledger", "payments"]);
  expect(find("-project:ledger")).toEqual(["manual", "payments"]);
  expect(find("project:none")).toEqual(["manual"]);
  expect(find("payment")).toEqual(["payments"]);
});

describe("PR number matching", () => {
  const tasks = [task({ id: "linked" }), task({ id: "unlinked" })];
  const find = (query: string) =>
    searchTasks({
      tasks,
      workspaces,
      selectedWorkspaceId: null,
      query,
      prNumbersByTask: { linked: [1234, 5678] },
    }).map((result) => result.task.id);

  it.each(["1234", "#1234", "5678", "#5678", "1234 repo:frontend"])(
    "matches any associated PR for %s",
    (query) => expect(find(query)).toEqual(["linked"])
  );

  it.each(["123", "#123", "9999", "#", "1234 repo:backend"])(
    "does not match an unrelated query %s",
    (query) => expect(find(query)).toEqual([])
  );

  it("supports excluding PR numbers", () => {
    expect(find("-#1234")).toEqual(["unlinked"]);
  });
});
