import { afterEach, describe, it, expect, vi } from "vitest";
import { extractPrsFromAttachments, GqlAttachmentNode, LinearService } from "./linear";
import { UnreachableError } from "./linearFailure";

describe("extractPrsFromAttachments", () => {
  it("returns an empty array for empty attachments", () => {
    expect(extractPrsFromAttachments([])).toEqual([]);
  });

  it("returns an empty array when no attachment has a PR URL", () => {
    const attachments: GqlAttachmentNode[] = [
      { url: "https://example.com/some-page", title: "Docs" },
      { url: "https://github.com/org/repo/issues/42", title: "Issue" },
    ];
    expect(extractPrsFromAttachments(attachments)).toEqual([]);
  });

  it("extracts PR info from a GitHub PR URL", () => {
    const attachments: GqlAttachmentNode[] = [
      { url: "https://github.com/org/repo/pull/123", title: "Fix bug" },
    ];
    expect(extractPrsFromAttachments(attachments)).toEqual([
      {
        url: "https://github.com/org/repo/pull/123",
        title: "Fix bug",
        state: "open",
        number: 123,
        repoSlug: "org/repo",
      },
    ]);
  });

  it("uses a fallback title when attachment has no title", () => {
    const attachments: GqlAttachmentNode[] = [{ url: "https://github.com/org/repo/pull/7" }];
    expect(extractPrsFromAttachments(attachments)[0]?.title).toBe("PR #7");
  });

  it("detects merged state from metadata object", () => {
    const attachments: GqlAttachmentNode[] = [
      {
        url: "https://github.com/org/repo/pull/10",
        title: "Feature",
        metadata: { status: "Merged" },
      },
    ];
    expect(extractPrsFromAttachments(attachments)[0]?.state).toBe("merged");
  });

  it("detects merged state from JSON string metadata", () => {
    const attachments: GqlAttachmentNode[] = [
      {
        url: "https://github.com/org/repo/pull/10",
        title: "Feature",
        metadata: JSON.stringify({ state: "MERGED" }),
      },
    ];
    expect(extractPrsFromAttachments(attachments)[0]?.state).toBe("merged");
  });

  it.each(["null", "42", '"merged"', "[]", '{"status": 42}'])(
    "ignores non-status metadata: %s",
    (metadata) => {
      expect(
        extractPrsFromAttachments([{ url: "https://github.com/org/repo/pull/1", metadata }])[0]
          ?.state
      ).toBe("open");
    }
  );

  it("detects closed state from metadata", () => {
    const attachments: GqlAttachmentNode[] = [
      {
        url: "https://github.com/org/repo/pull/5",
        title: "Abandoned",
        metadata: { status: "Closed" },
      },
    ];
    expect(extractPrsFromAttachments(attachments)[0]?.state).toBe("closed");
  });

  it("falls back to subtitle for merged detection when metadata has no state", () => {
    const attachments: GqlAttachmentNode[] = [
      {
        url: "https://github.com/org/repo/pull/20",
        title: "Done",
        subtitle: "Merged by user",
      },
    ];
    expect(extractPrsFromAttachments(attachments)[0]?.state).toBe("merged");
  });

  it("falls back to subtitle for closed detection", () => {
    const attachments: GqlAttachmentNode[] = [
      {
        url: "https://github.com/org/repo/pull/21",
        title: "Nope",
        subtitle: "Closed without merge",
      },
    ];
    expect(extractPrsFromAttachments(attachments)[0]?.state).toBe("closed");
  });

  it.each([[{ status: "open", draft: true }], [JSON.stringify({ status: "Draft" })]])(
    "detects draft state from metadata %j",
    (metadata) => {
      expect(
        extractPrsFromAttachments([{ url: "https://github.com/org/repo/pull/1", metadata }])[0]
          ?.state
      ).toBe("draft");
    }
  );

  it("prefers merged over draft when both are present", () => {
    const metadata = { status: "merged", draft: true };
    expect(
      extractPrsFromAttachments([{ url: "https://github.com/org/repo/pull/1", metadata }])[0]?.state
    ).toBe("merged");
  });

  it("returns all PRs when multiple attachments have PR URLs", () => {
    const attachments: GqlAttachmentNode[] = [
      { url: "https://example.com/docs" },
      { url: "https://github.com/org/repo-a/pull/1", title: "First" },
      { url: "https://github.com/org/repo-b/pull/2", title: "Second" },
    ];
    const result = extractPrsFromAttachments(attachments);
    expect(result.map((p) => p.number)).toEqual([1, 2]);
    expect(result.map((p) => p.repoSlug)).toEqual(["org/repo-a", "org/repo-b"]);
  });

  it("dedupes attachments pointing at the same PR", () => {
    const attachments: GqlAttachmentNode[] = [
      { url: "https://github.com/org/repo/pull/1", title: "First" },
      { url: "https://github.com/Org/Repo/pull/1", title: "Duplicate" },
    ];
    expect(extractPrsFromAttachments(attachments)).toHaveLength(1);
  });

  it("reads a PR whose metadata is not valid JSON from its other fields", () => {
    const attachments: GqlAttachmentNode[] = [
      { url: "https://github.com/org/repo/pull/1", subtitle: "Merged", metadata: "{broken" },
      { url: "https://github.com/org/repo/pull/2", metadata: { status: "closed" } },
    ];
    expect(extractPrsFromAttachments(attachments).map((pr) => pr.state)).toEqual([
      "merged",
      "closed",
    ]);
  });

  it("skips attachments with no url", () => {
    const attachments: GqlAttachmentNode[] = [
      { title: "No URL" },
      { url: "https://github.com/org/repo/pull/99", title: "Has URL" },
    ];
    expect(extractPrsFromAttachments(attachments)[0]?.number).toBe(99);
  });
});

function serviceWithRequests() {
  const service = new LinearService("test-key");
  const request = vi.fn();
  Object.defineProperty(service, "gql", { value: { rawRequest: request } });
  return { service, request };
}

it("loads the info of several issues in one request and reports its failure", async () => {
  const { service, request } = serviceWithRequests();
  const node = {
    id: "issue",
    project: { id: "project", name: "API" },
    state: null,
    labels: { nodes: [{ name: "Bug", color: "#eb5757" }] },
    attachments: { nodes: [] },
  };
  request.mockResolvedValueOnce({ data: { issues: { nodes: [node] } } });
  await expect(service.fetchIssueLinearInfoBatch(["issue", "archived"])).resolves.toEqual({
    issue: {
      project: { id: "project", name: "API" },
      status: null,
      prs: [],
      labels: [{ name: "Bug", color: "#eb5757" }],
    },
  });
  expect(request).toHaveBeenCalledExactlyOnceWith(expect.any(String), {
    filter: { id: { in: ["issue", "archived"] } },
  });
  request.mockRejectedValueOnce(new Error("offline"));
  await expect(service.fetchIssueLinearInfoBatch(["issue"])).rejects.toThrow("offline");
});

it("reads an issue with its project in one request", async () => {
  const { service, request } = serviceWithRequests();
  const issue = { id: "issue", identifier: "WOR-1", title: "Thing", branchName: "wor-1" };
  request.mockResolvedValueOnce({
    data: { issue: { ...issue, description: null, project: { id: "project", name: "App" } } },
  });
  await expect(service.getIssue("WOR-1")).resolves.toEqual({
    ...issue,
    description: undefined,
    projectId: "project",
    projectName: "App",
  });
  expect(request).toHaveBeenCalledOnce();
});

describe("starting an issue", () => {
  const startable = (type: string, nodes = [{ id: "in-progress" }]) => ({
    data: { issue: { state: { type }, team: { states: { nodes } } } },
  });

  it("moves it to In Progress with one read and one write", async () => {
    const { service, request } = serviceWithRequests();
    request
      .mockResolvedValueOnce(startable("unstarted"))
      .mockResolvedValueOnce({ data: { issueUpdate: { success: true } } });
    await expect(service.startIssue("issue")).resolves.toBe(true);
    expect(request).toHaveBeenCalledTimes(2);
    expect(request).toHaveBeenLastCalledWith(expect.stringContaining("issueUpdate"), {
      id: "issue",
      input: { stateId: "in-progress" },
    });
  });

  it.each([
    ["was already started", startable("started")],
    ["belongs to a team without In Progress", startable("backlog", [])],
  ])("only reads one that %s", async (_case, response) => {
    const { service, request } = serviceWithRequests();
    request.mockResolvedValueOnce(response);
    await expect(service.startIssue("issue")).resolves.toBe(false);
    expect(request).toHaveBeenCalledOnce();
  });
});

const ISSUE_ID = "3f0c5b0e-6f0e-4a53-9d8b-2f7a4c1e9b10";
const TEAM_ID = "8a1d2c3b-4e5f-4a6b-8c7d-9e0f1a2b3c4d";

describe("repeating an issue creation", () => {
  const issue = {
    id: ISSUE_ID,
    identifier: "WOR-1",
    title: "New thing",
    branchName: "me/wor-1",
    description: null,
    priority: 0,
    updatedAt: "2026-10-04T00:00:00.000Z",
    project: null,
    state: null,
  };
  const attempt = { id: ISSUE_ID, team: TEAM_ID, title: "New thing" };

  function serviceFailing(error: Error, lookup: () => unknown) {
    const { service, request } = serviceWithRequests();
    request.mockImplementation(async (query: string) => {
      if (query.includes("CreateIssue")) throw error;
      if (query.includes("CreatedIssue")) return { data: { issue: lookup() } };
      return { data: { viewer: { id: "viewer" } } };
    });
    return { service, request };
  }

  it("returns the issue whose response was lost", async () => {
    const { service, request } = serviceFailing(new Error("timeout"), () => issue);
    await expect(service.createIssue(attempt)).resolves.toMatchObject({ identifier: "WOR-1" });
    expect(request).toHaveBeenLastCalledWith(expect.stringContaining("CreatedIssue"), {
      id: ISSUE_ID,
    });
  });

  it("reports the original failure when no issue has the id or it cannot be read", async () => {
    const missing = serviceFailing(new Error("timeout"), () => null);
    await expect(missing.service.createIssue(attempt)).rejects.toThrow("timeout");
    const offline = serviceFailing(new Error("timeout"), () => {
      throw new Error("offline");
    });
    await expect(offline.service.createIssue(attempt)).rejects.toThrow("timeout");
  });

  it("does not hand over an issue that was deleted", async () => {
    const { service } = serviceFailing(new Error("conflict"), () => ({ ...issue, trashed: true }));
    await expect(service.createIssue(attempt)).rejects.toThrow(
      "WOR-1 was already created with this id and deleted"
    );
  });
});

it("creates an issue in the team named by its key and rejects an unknown team", async () => {
  const { service, request } = serviceWithRequests();
  vi.spyOn(service, "listTeams").mockResolvedValue([{ id: TEAM_ID, key: "WOR", name: "App" }]);
  request.mockImplementation(async (query: string) =>
    query.includes("CreateIssue")
      ? { data: { issueCreate: { success: true, issue: { id: ISSUE_ID } } } }
      : { data: { viewer: { id: "viewer" } } }
  );
  await service.createIssue({ id: ISSUE_ID, team: "wor", title: "New thing" });
  expect(request).toHaveBeenLastCalledWith(expect.stringContaining("CreateIssue"), {
    input: expect.objectContaining({ teamId: TEAM_ID }) as unknown,
  });
  await expect(
    service.createIssue({ id: ISSUE_ID, team: "OPS", title: "New thing" })
  ).rejects.toThrow("Linear team OPS not found");
});

it("creates an assigned issue with nested data returned by the mutation", async () => {
  const service = new LinearService("test-key");
  const issue = {
    id: "issue",
    identifier: "WOR-1",
    title: "New thing",
    branchName: "me/wor-1-new-thing",
    description: "Details",
    priority: 0,
    updatedAt: "2026-10-04T00:00:00.000Z",
    project: { id: "project", name: "App" },
    state: { name: "Todo", type: "unstarted" },
  };
  const request = vi
    .fn()
    .mockResolvedValueOnce({ data: { viewer: { id: "viewer" } } })
    .mockResolvedValueOnce({ data: { issueCreate: { success: true, issue } } });
  Object.defineProperty(service, "gql", { value: { rawRequest: request } });
  await expect(
    service.createIssue({ id: ISSUE_ID, team: TEAM_ID, title: "New thing", description: "Details" })
  ).resolves.toEqual({
    id: "issue",
    identifier: "WOR-1",
    title: "New thing",
    branchName: "me/wor-1-new-thing",
    description: "Details",
    priority: 0,
    updatedAt: issue.updatedAt,
    projectId: "project",
    projectName: "App",
    stateName: "Todo",
    stateType: "unstarted",
  });
  expect(request).toHaveBeenCalledTimes(2);
  expect(request).toHaveBeenLastCalledWith(expect.stringContaining("mutation CreateIssue"), {
    input: {
      id: ISSUE_ID,
      teamId: TEAM_ID,
      title: "New thing",
      description: "Details",
      assigneeId: "viewer",
    },
  });
});

it.each([
  { success: false, issue: null },
  { success: true, issue: null },
])("rejects unsuccessful creation payloads: %j", async (payload) => {
  const service = new LinearService("test-key");
  const request = vi
    .fn()
    .mockResolvedValueOnce({ data: { viewer: { id: "viewer" } } })
    .mockResolvedValueOnce({ data: { issueCreate: payload } })
    .mockResolvedValueOnce({ data: { issue: null } });
  Object.defineProperty(service, "gql", { value: { rawRequest: request } });
  await expect(
    service.createIssue({ id: ISSUE_ID, team: TEAM_ID, title: "New thing" })
  ).rejects.toThrow("Linear rejected the issue creation");
});

describe("Linear issue suggestions", () => {
  const me = { isMe: { eq: true } };
  const filters = [
    { assignee: me },
    { creator: me },
    { project: { lead: me } },
    { project: { members: { some: me } } },
    { project: { creator: me } },
  ];
  const node = (id: string, priority = 0, updatedAt = "2026-10-01T00:00:00Z") => ({
    id,
    identifier: id,
    title: id,
    branchName: id,
    description: null,
    priority,
    updatedAt,
    project: { id: "project", name: "App" },
    state: { name: "Todo", type: "unstarted" },
  });
  const page = (nodes: ReturnType<typeof node>[], next: string | null = null) => ({
    nodes,
    pageInfo: { hasNextPage: next !== null, endCursor: next },
  });
  it("orders all five groups by relevance, then urgency, and keeps overlaps in the first group", async () => {
    const { service, request } = serviceWithRequests();
    for (const [index] of filters.entries()) {
      request.mockResolvedValueOnce({
        data: {
          issues: page([
            node(`${index}-none`),
            node(`${index}-low`, 4),
            node(`${index}-medium`, 3),
            node(`${index}-high`, 2),
            node(`${index}-urgent`, 1),
            node("overlap", 2),
          ]),
        },
      });
    }
    const issues = await service.fetchSuggestedIssues();
    expect(issues.map((issue) => issue.id)).toEqual(
      filters.flatMap((_, index) => [
        `${index}-urgent`,
        `${index}-high`,
        ...(index === 0 ? ["overlap"] : []),
        `${index}-medium`,
        `${index}-low`,
        `${index}-none`,
      ])
    );
    expect(issues[0]).toMatchObject({
      projectId: "project",
      projectName: "App",
      stateName: "Todo",
    });
    expect(request).toHaveBeenCalledTimes(5);
    filters.forEach((filter, index) => {
      expect(request).toHaveBeenNthCalledWith(
        index + 1,
        expect.stringContaining("query IssueSuggestions"),
        {
          filter: { ...filter, state: { type: { nin: ["completed", "canceled", "duplicate"] } } },
          first: 50,
          after: null,
        }
      );
    });
  });

  it("loads later pages before sorting and uses recency to break priority ties", async () => {
    const { service, request } = serviceWithRequests();
    request.mockImplementation(
      async (
        _query: string,
        { filter, after }: { filter: Record<string, unknown>; after: string | null }
      ) => ({
        data: {
          issues: filter.assignee
            ? after
              ? page([node("urgent", 1), node("recent", 2, "2026-10-20T00:00:00Z")])
              : page([node("old", 2)], "next")
            : page([]),
        },
      })
    );
    expect((await service.fetchSuggestedIssues()).map((issue) => issue.id)).toEqual([
      "urgent",
      "recent",
      "old",
    ]);
    expect(request).toHaveBeenCalledWith(
      expect.any(String),
      expect.objectContaining({ after: "next" })
    );
    expect(request).toHaveBeenCalledTimes(6);
  });

  it("falls back to issues in all viewer teams only when every personal group is empty", async () => {
    const { service, request } = serviceWithRequests();
    for (let index = 0; index < filters.length; index++)
      request.mockResolvedValueOnce({ data: { issues: page([]) } });
    request
      .mockResolvedValueOnce({
        data: { viewer: { teams: { ...page([], "next-team"), nodes: [{ id: "team-a" }] } } },
      })
      .mockResolvedValueOnce({
        data: { viewer: { teams: { ...page([]), nodes: [{ id: "team-b" }] } } },
      })
      .mockResolvedValueOnce({ data: { issues: page([node("low", 4), node("urgent", 1)]) } });
    expect((await service.fetchSuggestedIssues()).map((issue) => issue.id)).toEqual([
      "urgent",
      "low",
    ]);
    expect(request).toHaveBeenNthCalledWith(7, expect.stringContaining("query ViewerTeams"), {
      after: "next-team",
    });
    expect(request).toHaveBeenLastCalledWith(expect.any(String), {
      filter: {
        team: { id: { in: ["team-a", "team-b"] } },
        state: { type: { nin: ["completed", "canceled", "duplicate"] } },
      },
      first: 50,
      after: null,
    });
  });

  it("returns no suggestions when the viewer has no teams", async () => {
    const { service, request } = serviceWithRequests();
    for (let index = 0; index < filters.length; index++)
      request.mockResolvedValueOnce({ data: { issues: page([]) } });
    request.mockResolvedValueOnce({ data: { viewer: { teams: page([]) } } });
    await expect(service.fetchSuggestedIssues()).resolves.toEqual([]);
    expect(request).toHaveBeenCalledTimes(6);
  });

  it("propagates load failures rather than treating them as empty results", async () => {
    const { service, request } = serviceWithRequests();
    request.mockRejectedValue(new Error("offline"));
    await expect(service.fetchSuggestedIssues()).rejects.toThrow("offline");
    expect(request).toHaveBeenCalledTimes(5);
  });

  it("reuses recent suggestions, also while they load, and asks again after a minute", async () => {
    vi.useFakeTimers();
    const { service, request } = serviceWithRequests();
    request.mockResolvedValue({ data: { issues: page([node("mine")]) } });
    const [first, second] = await Promise.all([
      service.fetchSuggestedIssues(),
      service.fetchSuggestedIssues(),
    ]);
    expect(second).toBe(first);
    expect(request).toHaveBeenCalledTimes(5);
    vi.advanceTimersByTime(60_000);
    await service.fetchSuggestedIssues();
    expect(request).toHaveBeenCalledTimes(10);
    vi.useRealTimers();
  });

  it("asks again after a failure", async () => {
    const { service, request } = serviceWithRequests();
    request.mockRejectedValue(new Error("offline"));
    await expect(service.fetchSuggestedIssues("term")).rejects.toThrow("offline");
    request
      .mockReset()
      .mockResolvedValueOnce({ data: { viewer: { id: "viewer" } } })
      .mockResolvedValueOnce({ data: { searchIssues: { nodes: [] } } });
    await expect(service.fetchSuggestedIssues("term")).resolves.toEqual([]);
    expect(request).toHaveBeenCalledTimes(2);
  });

  it("asks for the viewer once across searches and does not repeat a recent one", async () => {
    const { service, request } = serviceWithRequests();
    request.mockImplementation(async (query: string) =>
      query.includes("SearchIssues")
        ? { data: { searchIssues: { nodes: [] } } }
        : { data: { viewer: { id: "viewer" } } }
    );
    await service.fetchSuggestedIssues("one");
    await service.fetchSuggestedIssues("two");
    await service.fetchSuggestedIssues(" one ");
    expect(request).toHaveBeenCalledTimes(3);
  });

  it("shows an issue right after creating it", async () => {
    const { service, request } = serviceWithRequests();
    let issues = [node("old")];
    request.mockImplementation(async (query: string) => {
      if (query.includes("CreateIssue")) {
        issues = [...issues, node("new")];
        return { data: { issueCreate: { success: true, issue: node("new") } } };
      }
      return { data: { viewer: { id: "viewer" }, issues: page(issues) } };
    });
    await service.fetchSuggestedIssues();
    await service.createIssue({ id: ISSUE_ID, team: TEAM_ID, title: "new" });
    service.forgetSuggestions();
    expect((await service.fetchSuggestedIssues()).map((issue) => issue.id)).toEqual(["old", "new"]);
  });

  it("preserves remote search with assigned issues first", async () => {
    const { service, request } = serviceWithRequests();
    request.mockResolvedValueOnce({ data: { viewer: { id: "viewer" } } }).mockResolvedValueOnce({
      data: {
        searchIssues: {
          nodes: [
            { ...node("other"), assignee: null },
            { ...node("mine"), assignee: { id: "viewer" } },
          ],
        },
      },
    });
    expect((await service.fetchSuggestedIssues("  issue  ")).map((issue) => issue.id)).toEqual([
      "mine",
      "other",
    ]);
    expect(request).toHaveBeenLastCalledWith(expect.stringContaining("query SearchIssues"), {
      query: "issue",
      first: 50,
    });
  });
});

describe("marked issues", () => {
  const marker = "lint:api:unit-1";
  const input = {
    marker,
    team: "eng",
    title: "Lint: unit 1",
    project: "Code quality",
    assignee: "me",
    labels: ["Lint"],
  };
  const marked = (title: string, state = "Todo", labels = [{ id: "label" }]) => ({
    issues: {
      nodes: [
        {
          id: "issue",
          identifier: "ENG-9",
          url: "https://linear.app/x/ENG-9",
          branchName: "me/eng-9-lint-unit-1",
          title,
          state: { id: "s-todo", name: state },
          labels: { nodes: labels },
          projectMilestone: null,
          team: {
            id: "team",
            key: "ENG",
            states: {
              nodes: [
                { id: "s-todo", name: "Todo" },
                { id: "s-review", name: "In Review" },
              ],
            },
          },
        },
      ],
    },
  });
  const context = {
    viewer: { id: "viewer" },
    teams: { nodes: [{ id: "team", key: "ENG", name: "Engineering" }] },
    issueLabels: {
      nodes: [
        { id: "other-team-label", name: "Lint", team: { id: "other" } },
        { id: "label", name: "Lint", team: null },
      ],
    },
  };
  const service = (...responses: unknown[]) => {
    const linear = new LinearService("test-key");
    const request = vi.fn();
    for (const data of responses) request.mockResolvedValueOnce({ data });
    Object.defineProperty(linear, "gql", { value: { rawRequest: request } });
    return { linear, request };
  };

  it("reuses the issue the marker finds and retitles it when the title changed", async () => {
    const same = service(marked("Lint: unit 1"), context);
    await expect(same.linear.upsertMarkedIssue(input)).resolves.toEqual({
      id: "issue",
      identifier: "ENG-9",
      title: "Lint: unit 1",
      url: "https://linear.app/x/ENG-9",
      branchName: "me/eng-9-lint-unit-1",
      created: false,
      updated: false,
      warnings: [],
    });
    expect(same.request.mock.calls[0][1]).toEqual({ marker });
    expect(same.request).toHaveBeenCalledTimes(2);

    const renamed = service(marked("Old"), context, { issueUpdate: { success: true } });
    await expect(renamed.linear.upsertMarkedIssue(input)).resolves.toMatchObject({
      updated: true,
      title: "Lint: unit 1",
    });
    expect(renamed.request.mock.calls[2][1]).toEqual({
      id: "issue",
      input: { title: "Lint: unit 1" },
    });

    const rejected = service(marked("Old"), context, { issueUpdate: { success: false } });
    await expect(rejected.linear.upsertMarkedIssue(input)).rejects.toThrow(
      "Linear rejected the issue update"
    );
  });

  it("does not take a known issue for missing when Linear does not answer", async () => {
    const { linear, request } = service();
    request.mockRejectedValue(new UnreachableError("down"));
    await expect(linear.moveMarkedIssue(marker, "Done", "ENG-1")).rejects.toThrow("down");
    expect(request).toHaveBeenCalledOnce();
  });

  it("creates the issue with the marker as its description", async () => {
    const created = {
      id: "new",
      identifier: "ENG-10",
      url: "https://linear.app/x/ENG-10",
      branchName: "me/eng-10-lint-unit-1",
    };
    const { linear, request } = service(
      { issues: { nodes: [] } },
      context,
      { projects: { nodes: [{ id: "project" }] } },
      { issueCreate: { success: true, issue: created } }
    );
    await expect(linear.upsertMarkedIssue(input)).resolves.toEqual({
      ...created,
      title: "Lint: unit 1",
      created: true,
      updated: false,
      warnings: [],
    });
    expect(request.mock.calls[1][1]).toEqual({ labels: ["Lint"] });
    expect(request.mock.calls[2][1]).toEqual({ project: "Code quality" });
    expect(request.mock.calls[3][1]).toEqual({
      input: {
        teamId: "team",
        title: "Lint: unit 1",
        description: marker,
        assigneeId: "viewer",
        labelIds: ["label"],
        projectId: "project",
      },
    });
  });

  it("assigns another user without a project", async () => {
    const { linear, request } = service(
      { issues: { nodes: [] } },
      context,
      { users: { nodes: [{ id: "user" }] } },
      { issueCreate: { success: true, issue: { id: "n", identifier: "ENG-1", url: "u" } } }
    );
    await linear.upsertMarkedIssue({
      ...input,
      team: "team",
      project: null,
      assignee: "ana@example.com",
      labels: [],
    });
    expect(request.mock.calls[2][1]).toEqual({ user: "ana@example.com" });
    expect(request.mock.calls[3][1]).toEqual({
      input: {
        teamId: "team",
        title: "Lint: unit 1",
        description: marker,
        assigneeId: "user",
        labelIds: [],
      },
    });
  });

  it.each([
    [{ team: "web" }, [context], "Linear team web not found"],
    [{}, [context, { projects: { nodes: [] } }], "Linear project Code quality not found"],
    [
      { project: null },
      [context, { issueCreate: { success: false, issue: null } }],
      "Linear rejected the issue creation",
    ],
  ])("reports what it cannot resolve or create: %j", async (overrides, responses, message) => {
    const { linear } = service({ issues: { nodes: [] } }, ...responses);
    await expect(linear.upsertMarkedIssue({ ...input, ...overrides })).rejects.toThrow(message);
  });

  const milestones = {
    projects: {
      nodes: [{ id: "project", projectMilestones: { nodes: [{ id: "m1", name: "M1" }] } }],
    },
  };

  it("creates the issue with the labels and milestone that resolve and warns about the rest", async () => {
    const { linear, request } = service({ issues: { nodes: [] } }, context, milestones, {
      issueCreate: { success: true, issue: { id: "n", identifier: "ENG-1", url: "u" } },
    });
    const result = await linear.upsertMarkedIssue({
      ...input,
      labels: ["Lint", " ", "lint:missing"],
      milestone: "m1",
    });
    expect(result.warnings).toEqual([
      "A Linear label rendered empty; skipped it",
      "Linear label lint:missing not found in team ENG; skipped it",
    ]);
    expect(request.mock.calls[1][1]).toEqual({ labels: ["Lint", "lint:missing"] });
    expect(request.mock.calls[3][1]).toMatchObject({
      input: { labelIds: ["label"], projectId: "project", projectMilestoneId: "m1" },
    });
  });

  it.each([
    [{ milestone: "M9" }, "Linear milestone M9 not found in the project; skipped it"],
    [{ milestone: " " }, "The Linear milestone rendered empty; skipped it"],
    [{ milestone: "M1", project: null }, "Linear milestone M1 needs a project; skipped it"],
  ])(
    "creates the issue without a milestone that does not resolve: %j",
    async (overrides, warning) => {
      const lookups = "project" in overrides ? [] : [milestones];
      const { linear, request } = service({ issues: { nodes: [] } }, context, ...lookups, {
        issueCreate: { success: true, issue: { id: "n", identifier: "ENG-1", url: "u" } },
      });
      const result = await linear.upsertMarkedIssue({ ...input, ...overrides });
      expect(result.warnings).toEqual([warning]);
      expect(request.mock.calls.at(-1)![1]).not.toHaveProperty("input.projectMilestoneId");
    }
  );

  it("adds the labels and milestone a reused issue lacks", async () => {
    const { linear, request } = service(marked("Lint: unit 1", "Todo", []), context, milestones, {
      issueUpdate: { success: true },
    });
    const result = await linear.upsertMarkedIssue({
      ...input,
      labels: ["Lint", "Missing"],
      milestone: "M1",
    });
    expect(result).toMatchObject({
      updated: true,
      warnings: ["Linear label Missing not found in team ENG; skipped it"],
    });
    expect(request.mock.calls[2][1]).toEqual({ project: "Code quality" });
    expect(request.mock.calls[3][1]).toEqual({
      id: "issue",
      input: { addedLabelIds: ["label"], projectMilestoneId: "m1" },
    });
  });

  it("moves the marked issue to a state of its team by name", async () => {
    const moved = service(marked("t"), { issueUpdate: { success: true } });
    await expect(moved.linear.moveMarkedIssue(marker, "in review")).resolves.toEqual({
      identifier: "ENG-9",
      changed: true,
    });
    expect(moved.request.mock.calls[1][1]).toEqual({ id: "issue", input: { stateId: "s-review" } });

    const already = service(marked("t", "In Review"));
    await expect(already.linear.moveMarkedIssue(marker, "In Review")).resolves.toEqual({
      identifier: "ENG-9",
      changed: false,
    });

    const unknown = service(marked("t"));
    await expect(unknown.linear.moveMarkedIssue(marker, "Shipped")).rejects.toThrow(
      "Linear state Shipped not found in the issue's team"
    );

    const missing = service({ issues: { nodes: [] } });
    await expect(missing.linear.moveMarkedIssue(marker, "Done")).rejects.toThrow(
      `No Linear issue carries the marker ${marker}`
    );
  });

  it("moves the known issue without the marker search, which misses a just-created one", async () => {
    const issue = marked("t").issues.nodes[0];
    const known = service({ issue }, { issueUpdate: { success: true } });
    await expect(known.linear.moveMarkedIssue(marker, "In Review", "ENG-9")).resolves.toEqual({
      identifier: "ENG-9",
      changed: true,
    });
    expect(known.request.mock.calls[0][1]).toEqual({ id: "ENG-9" });
    expect(known.request.mock.calls[1][1]).toEqual({ id: "issue", input: { stateId: "s-review" } });
    expect(known.request).toHaveBeenCalledTimes(2);
  });

  it("falls back to the marker search when the known issue does not resolve", async () => {
    const gone = service({ issue: null }, marked("t", "In Review"));
    await expect(gone.linear.moveMarkedIssue(marker, "In Review", "ENG-1")).resolves.toEqual({
      identifier: "ENG-9",
      changed: false,
    });
    expect(gone.request.mock.calls[1][1]).toEqual({ marker });

    const failing = service(marked("t", "In Review"));
    failing.request.mockReset();
    failing.request
      .mockRejectedValueOnce(new Error("Entity not found"))
      .mockResolvedValueOnce({ data: { issues: { nodes: [] } } });
    await expect(failing.linear.moveMarkedIssue(marker, "Done", "ENG-1")).rejects.toThrow(
      `No Linear issue carries the marker ${marker}`
    );
  });
});

describe("Linear requests", () => {
  const unanswered = vi.fn(
    (_url: string, init: RequestInit) =>
      new Promise((_resolve, reject) => {
        init.signal!.addEventListener("abort", () => reject(init.signal!.reason));
      })
  );

  afterEach(() => vi.unstubAllGlobals());

  it("fail with a timeout when Linear never answers, raw or through the SDK", async () => {
    vi.stubGlobal("fetch", unanswered);
    const linear = new LinearService("test-key", 20);

    await expect(linear.moveMarkedIssue("lint:api:unit-1", "Done")).rejects.toThrow(
      "Linear did not answer within 0.02s"
    );
    await expect(linear.updateIssueTitle("issue", "Title")).rejects.toThrow(
      "Linear did not answer within 0.02s"
    );
    const [first, second] = unanswered.mock.calls.map(([, init]) => init.signal);
    expect(first).not.toBe(second);
  });
});
