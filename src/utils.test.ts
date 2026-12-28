import { githubSlugFromRemote } from "./utils";
import { describe, it, expect, vi, afterEach } from "vitest";
import {
  timeAgo,
  isTaskActive,
  isTaskSnoozed,
  startOfLocalDay,
  linearIssueUrl,
  collectSecrets,
  hasSecrets,
  mergeSecrets,
  migrateLegacyToWorkspaces,
  normalizeSetup,
  normalizeWorkspaces,
  normalizeTasks,
  redactLegacyBackup,
  setupWithSecret,
  sortByName,
  setupWithoutSecret,
  workspacesWithSecrets,
  workspacesWithoutSecrets,
} from "./utils";

describe("timeAgo", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  function epochSecondsAgo(seconds: number): number {
    return Date.now() / 1000 - seconds;
  }

  it("returns empty label for epoch 0", () => {
    const result = timeAgo(0);
    expect(result).toEqual({ label: "", stale: false, veryStale: false });
  });

  it('returns "just now" for very recent timestamps', () => {
    const result = timeAgo(epochSecondsAgo(10));
    expect(result.label).toBe("just now");
    expect(result.stale).toBe(false);
    expect(result.veryStale).toBe(false);
  });

  it("returns minutes for timestamps under an hour", () => {
    const result = timeAgo(epochSecondsAgo(60 * 15));
    expect(result.label).toBe("15m ago");
    expect(result.stale).toBe(false);
  });

  it("returns hours for timestamps under a day", () => {
    const result = timeAgo(epochSecondsAgo(3600 * 5));
    expect(result.label).toBe("5h ago");
    expect(result.stale).toBe(false);
  });

  it("returns days for timestamps under a month", () => {
    const result = timeAgo(epochSecondsAgo(86400 * 2));
    expect(result.label).toBe("2d ago");
    expect(result.stale).toBe(false);
    expect(result.veryStale).toBe(false);
  });

  it("marks 3-6 day old timestamps as stale", () => {
    const result = timeAgo(epochSecondsAgo(86400 * 4));
    expect(result.label).toBe("4d ago");
    expect(result.stale).toBe(true);
    expect(result.veryStale).toBe(false);
  });

  it("marks 7+ day old timestamps as veryStale", () => {
    const result = timeAgo(epochSecondsAgo(86400 * 10));
    expect(result.label).toBe("10d ago");
    expect(result.stale).toBe(false);
    expect(result.veryStale).toBe(true);
  });

  it("returns months for timestamps over 30 days", () => {
    const result = timeAgo(epochSecondsAgo(86400 * 65));
    expect(result.label).toBe("2mo ago");
    expect(result.veryStale).toBe(true);
  });
});

describe("linearIssueUrl", () => {
  it("includes the org slug when known", () => {
    expect(linearIssueUrl("WOR-84", "acme")).toBe("https://linear.app/acme/issue/WOR-84");
  });

  it("falls back to the slugless link when the org is unknown", () => {
    expect(linearIssueUrl("WOR-84", null)).toBe("https://linear.app/issue/WOR-84");
    expect(linearIssueUrl("WOR-84")).toBe("https://linear.app/issue/WOR-84");
  });
});

describe("migrateLegacyToWorkspaces", () => {
  it("returns empty for empty/undefined input", () => {
    expect(migrateLegacyToWorkspaces([], [])).toEqual({ workspaces: [], tasks: [] });
    expect(migrateLegacyToWorkspaces(undefined, undefined)).toEqual({
      workspaces: [],
      tasks: [],
    });
  });

  it("turns each legacy repo into a single-member workspace, preserving ids", () => {
    const { workspaces } = migrateLegacyToWorkspaces(
      [{ id: "r1", name: "app", localPath: "/code/app", worktreeBasePath: "/wt/app" }],
      []
    );
    expect(workspaces).toHaveLength(1);
    expect(workspaces[0].id).toBe("r1");
    expect(workspaces[0].name).toBe("app");
    expect(workspaces[0].repos).toEqual([
      {
        id: "r1",
        name: "app",
        localPath: "/code/app",
        worktreeBasePath: "/wt/app",
      },
    ]);
  });

  it("turns each legacy worktree into a single-member task tied to its workspace", () => {
    const { tasks } = migrateLegacyToWorkspaces(
      [{ id: "r1", name: "app", localPath: "/code/app", worktreeBasePath: "/wt/app" }],
      [
        {
          id: "w1",
          repoId: "r1",
          branchName: "feature/x",
          path: "/wt/app/feature/x",
          createdAt: "2024-01-01T00:00:00Z",
          linearIssueId: "iss1",
          linearIssueTitle: "Do X",
          linearIssueIdentifier: "ABC-1",
        },
      ]
    );
    expect(tasks).toHaveLength(1);
    expect(tasks[0]).toMatchObject({
      id: "w1",
      workspaceId: "r1",
      branchName: "feature/x",
      linearIssueId: "iss1",
      linearIssueIdentifier: "ABC-1",
      workspaceFilePath: null,
    });
    expect(tasks[0].members).toEqual([
      {
        repoId: "r1",
        repoName: "app",
        localPath: "/code/app",
        path: "/wt/app/feature/x",
        branchName: "feature/x",
      },
    ]);
  });

  it("applies the global Linear key to workspaces when no repo has one", () => {
    const { workspaces } = migrateLegacyToWorkspaces(
      [
        { id: "r1", name: "a", localPath: "/a", worktreeBasePath: "/wt/a" },
        { id: "r2", name: "b", localPath: "/b", worktreeBasePath: "/wt/b" },
      ],
      [],
      "lin_api_global"
    );
    expect(workspaces[0].linearApiKey).toBe("lin_api_global");
    expect(workspaces[1].linearApiKey).toBe("lin_api_global");
  });

  it("does not overwrite an existing per-repo Linear key with the global one", () => {
    const { workspaces } = migrateLegacyToWorkspaces(
      [
        { id: "r1", name: "a", localPath: "/a", worktreeBasePath: "/wt/a", linearApiKey: "keep" },
        { id: "r2", name: "b", localPath: "/b", worktreeBasePath: "/wt/b" },
      ],
      [],
      "lin_api_global"
    );
    expect(workspaces[0].linearApiKey).toBe("keep");
    // global only applied when *every* repo lacks a key, so r2 stays null
    expect(workspaces[1].linearApiKey).toBeNull();
  });
});

describe("normalizeWorkspaces / normalizeTasks", () => {
  it("fills defaults for partial workspace/repo objects", () => {
    const [w] = normalizeWorkspaces([{ id: "w1", repos: [{ id: "r1" }] }]);
    expect(w).toEqual({
      id: "w1",
      name: "",
      linearApiKey: null,
      linearOrgUrlKey: null,
      repos: [{ id: "r1", name: "", localPath: "", worktreeBasePath: "" }],
    });
  });

  it("keeps a workspace's first-prompt template unless it is blank", () => {
    const [kept, blank] = normalizeWorkspaces([
      { id: "w1", repos: [], firstPromptTemplate: "On {task.branch}" },
      { id: "w2", repos: [], firstPromptTemplate: "  " },
    ]);
    expect(kept.firstPromptTemplate).toBe("On {task.branch}");
    expect(blank).not.toHaveProperty("firstPromptTemplate");
  });

  it("keeps only non-blank repository script overrides", () => {
    const [w] = normalizeWorkspaces([
      {
        id: "w1",
        repos: [
          { id: "r1", scripts: { setup: " pnpm i ", teardown: " ", extra: "x" } },
          { id: "r2", scripts: { setup: "" } },
        ],
      },
    ]);
    expect(w.repos[0].scripts).toEqual({ setup: "pnpm i" });
    expect(w.repos[1]).not.toHaveProperty("scripts");
  });

  it("fills task member defaults", () => {
    const [t] = normalizeTasks([
      {
        id: "t1",
        workspaceId: "w1",
        members: [{ repoId: "r1", path: "/a" }],
      },
    ]);
    expect(t.members[0]).toEqual({
      repoId: "r1",
      repoName: "",
      localPath: "",
      path: "/a",
      branchName: "",
    });
    expect(t.workspaceFilePath).toBeNull();
  });

  it("preserves legacy workspace paths on reload", () => {
    const path = "/workspaces/payments/feature.code-workspace";
    const [task] = normalizeTasks([{ id: "t1", workspaceId: "w1", workspaceFilePath: path }]);
    expect(task.workspaceFilePath).toBe(path);
  });

  it("preserves task note folders on reload and keeps old tasks flat", () => {
    const [current, legacy] = normalizeTasks([
      { id: "new", workspaceId: "w1", noteFolder: "new" },
      { id: "old", workspaceId: "w1" },
    ]);
    expect(current.noteFolder).toBe("new");
    expect(legacy.noteFolder).toBeUndefined();
  });

  it("keeps task agents outside the catalog and drops malformed ones", () => {
    const [codex, unknown, empty, malformed] = normalizeTasks([
      { id: "a", workspaceId: "w1", agent: "codex" },
      { id: "b", workspaceId: "w1", agent: "gemini" },
      { id: "c", workspaceId: "w1", agent: "" },
      { id: "d", workspaceId: "w1", agent: 42 },
    ]);
    expect(codex.agent).toBe("codex");
    expect(unknown.agent).toBe("gemini");
    expect(empty.agent).toBeUndefined();
    expect(malformed.agent).toBeUndefined();
  });

  it("keeps the automation that created a task and drops malformed ones", () => {
    const [created, manual, malformed] = normalizeTasks([
      { id: "a", workspaceId: "w1", automationId: "pr-babysitter" },
      { id: "b", workspaceId: "w1" },
      { id: "c", workspaceId: "w1", automationId: 7 },
    ]);
    expect(created.automationId).toBe("pr-babysitter");
    expect(manual.automationId).toBeUndefined();
    expect(malformed.automationId).toBeUndefined();
  });

  it("keeps the repositories whose setup waits for review and drops malformed ones", () => {
    const [waiting, empty, malformed] = normalizeTasks([
      { id: "a", workspaceId: "w1", setupWaiting: ["api", 7, ""] },
      { id: "b", workspaceId: "w1", setupWaiting: [] },
      { id: "c", workspaceId: "w1", setupWaiting: "api" },
    ]);
    expect(waiting.setupWaiting).toEqual(["api"]);
    expect(empty.setupWaiting).toBeUndefined();
    expect(malformed.setupWaiting).toBeUndefined();
  });

  it("keeps when a task moved to Finished and drops malformed instants", () => {
    const [shelved, active, malformed] = normalizeTasks([
      { id: "a", workspaceId: "w1", shelvedAt: "2026-02-01T00:00:00.000Z" },
      { id: "b", workspaceId: "w1" },
      { id: "c", workspaceId: "w1", shelvedAt: "yesterday" },
    ]);
    expect(shelved.shelvedAt).toBe("2026-02-01T00:00:00.000Z");
    expect(active.shelvedAt).toBeUndefined();
    expect(malformed.shelvedAt).toBeUndefined();
  });

  it("keeps until when a task is snoozed and drops malformed instants", () => {
    const [snoozed, malformed] = normalizeTasks([
      { id: "a", workspaceId: "w1", snoozedUntil: "2026-02-01T00:00:00.000Z" },
      { id: "b", workspaceId: "w1", snoozedUntil: 3 },
    ]);
    expect(snoozed.snoozedUntil).toBe("2026-02-01T00:00:00.000Z");
    expect(malformed.snoozedUntil).toBeUndefined();
  });

  it("keeps the automatic move opt-out and the last activity, dropping malformed values", () => {
    const [kept, malformed] = normalizeTasks([
      { id: "a", workspaceId: "w1", autoShelve: false, lastActiveAt: "2026-02-01T00:00:00.000Z" },
      { id: "b", workspaceId: "w1", autoShelve: true, lastActiveAt: "soon" },
    ]);
    expect(kept).toMatchObject({ autoShelve: false, lastActiveAt: "2026-02-01T00:00:00.000Z" });
    expect(malformed.autoShelve).toBeUndefined();
    expect(malformed.lastActiveAt).toBeUndefined();
  });

  it("returns empty arrays for nullish input", () => {
    expect(normalizeWorkspaces(undefined)).toEqual([]);
    expect(normalizeTasks(null)).toEqual([]);
  });
});

describe("normalizeSetup", () => {
  it("drops keys the app no longer uses", () => {
    const setup = normalizeSetup({
      linearApiKey: "lin_abc",
      isComplete: true,
      githubToken: "github_pat_dead",
    });

    expect(setup).toEqual({ linearApiKey: "lin_abc", isComplete: true });
    expect(setup).not.toHaveProperty("githubToken");
  });

  it("falls back to an empty setup for nullish input", () => {
    expect(normalizeSetup(undefined)).toEqual({ linearApiKey: null, isComplete: false });
    expect(normalizeSetup(null)).toEqual({ linearApiKey: null, isComplete: false });
  });
});

describe("redactLegacyBackup", () => {
  const legacy = {
    repos: [
      { id: "r1", name: "api", localPath: "/a", linearApiKey: "lin_abc" },
      { id: "r2", name: "web", localPath: "/b", linearApiKey: "lin_def" },
    ],
    worktrees: [{ id: "w1", repoId: "r1", path: "/a/wt" }],
    selectedRepoId: "r1",
    setup: { linearApiKey: "lin_abc", isComplete: true, githubToken: "github_pat_dead" },
  };

  it("keeps the structure needed to recover from the backup", () => {
    const out = redactLegacyBackup(legacy);

    expect(out.repos).toEqual([
      { id: "r1", name: "api", localPath: "/a" },
      { id: "r2", name: "web", localPath: "/b" },
    ]);
    expect(out.worktrees).toEqual(legacy.worktrees);
    expect(out.selectedRepoId).toBe("r1");
    expect(out.setup).toEqual({ isComplete: true });
  });

  it("leaves no credential anywhere in the output", () => {
    const serialized = JSON.stringify(redactLegacyBackup(legacy));

    expect(serialized).not.toContain("lin_abc");
    expect(serialized).not.toContain("lin_def");
    expect(serialized).not.toContain("github_pat_dead");
  });

  it("omits absent sections rather than writing empty ones", () => {
    expect(redactLegacyBackup({})).toEqual({
      worktrees: undefined,
      selectedRepoId: undefined,
    });
  });
});

describe("secret split and merge", () => {
  const setup = { linearApiKey: "lin_setup", isComplete: true };
  const workspaces = [
    { id: "w1", name: "api", linearApiKey: "lin_one", repos: [] },
    { id: "w2", name: "web", linearApiKey: null, repos: [] },
  ];

  it("collects only the keys that are set", () => {
    expect(collectSecrets(setup, workspaces)).toEqual({
      setup: "lin_setup",
      workspaces: { w1: "lin_one" },
    });
  });

  it("reports an empty bundle so a fresh install can skip the keychain", () => {
    expect(hasSecrets(collectSecrets(null, []))).toBe(false);
    expect(hasSecrets(collectSecrets(null, workspaces))).toBe(true);
    expect(hasSecrets(collectSecrets(setup, []))).toBe(true);
  });

  it("leaves no key behind when stripping", () => {
    const stripped = {
      setup: setupWithoutSecret(setup),
      workspaces: workspacesWithoutSecrets(workspaces),
    };

    expect(stripped.setup).toEqual({ linearApiKey: null, isComplete: true });
    expect(JSON.stringify(stripped)).not.toContain("lin_setup");
    expect(JSON.stringify(stripped)).not.toContain("lin_one");
  });

  it("round-trips through strip and restore", () => {
    const secrets = collectSecrets(setup, workspaces);

    expect(setupWithSecret(setupWithoutSecret(setup), secrets)).toEqual(setup);
    expect(workspacesWithSecrets(workspacesWithoutSecrets(workspaces), secrets)).toEqual(
      workspaces
    );
  });

  it("keeps non-secret workspace fields intact through the round trip", () => {
    const rich = [
      {
        id: "w1",
        name: "api",
        linearApiKey: "lin_one",
        linearOrgUrlKey: "acme",
        repos: [{ id: "r1" }],
      },
    ];
    const secrets = collectSecrets(null, rich as never);

    expect(workspacesWithSecrets(workspacesWithoutSecrets(rich as never), secrets)).toEqual(rich);
  });

  it("prefers the second bundle but keeps keys only the first has", () => {
    const fromKeychain = { setup: "lin_old", workspaces: { w1: "lin_old", w2: "lin_keep" } };
    const fromDisk = { setup: "lin_new", workspaces: { w1: "lin_new" } };

    expect(mergeSecrets(fromKeychain, fromDisk)).toEqual({
      setup: "lin_new",
      workspaces: { w1: "lin_new", w2: "lin_keep" },
    });
  });

  it("falls back to the first bundle when the second has no setup key", () => {
    const merged = mergeSecrets(
      { setup: "lin_old", workspaces: {} },
      { setup: null, workspaces: {} }
    );

    expect(merged.setup).toBe("lin_old");
  });
});

it("normalizes valid pin positions and ignores malformed or legacy values", () => {
  expect(
    normalizeTasks(
      [
        {},
        { pinOrder: 0 },
        { pinOrder: 3 },
        { pinOrder: -1 },
        { pinOrder: "1" },
        { pinOrder: null },
        { pinOrder: 1.5 },
      ].map((fields, index) => ({ id: `t${index}`, workspaceId: "w1", ...fields }))
    ).map((task) => task.pinOrder)
  ).toEqual([undefined, 0, 3, undefined, undefined, undefined, undefined]);
});

describe("persisted input validation", () => {
  it("preserves legacy defaults and current task metadata", () => {
    const [workspace] = normalizeWorkspaces([
      { id: "w1", name: null, linearApiKey: "keep", repos: null, obsolete: "drop" },
    ]);
    expect(workspace).toEqual({
      id: "w1",
      name: "",
      linearApiKey: "keep",
      linearOrgUrlKey: null,
      repos: [],
    });
    const [task] = normalizeTasks([
      {
        id: "t1",
        workspaceId: "w1",
        branchName: null,
        createdAt: "2026-09-28T00:00:00Z",
        linearProjectId: "p1",
        linearProjectName: "API",
        noteFolder: "task-folder",
        noteFileName: "task.md",
        pinOrder: 0,
        members: [{ repoId: "r1", path: "/wt", repoName: null }],
        obsolete: "drop",
      },
    ]);
    expect(task).toMatchObject({
      id: "t1",
      workspaceId: "w1",
      branchName: "",
      createdAt: "2026-09-28T00:00:00Z",
      linearProjectId: "p1",
      linearProjectName: "API",
      noteFolder: "task-folder",
      noteFileName: "task.md",
      pinOrder: 0,
      members: [{ repoId: "r1", path: "/wt", repoName: "", localPath: "", branchName: "" }],
    });
    expect(task).not.toHaveProperty("obsolete");
  });

  it.each([
    { normalize: normalizeSetup, input: { linearApiKey: 42 } },
    { normalize: normalizeSetup, input: { isComplete: "true" } },
    { normalize: normalizeSetup, input: [] },
    { normalize: normalizeWorkspaces, input: {} },
    { normalize: normalizeWorkspaces, input: [null] },
    { normalize: normalizeWorkspaces, input: [{ name: "No ID" }] },
    { normalize: normalizeWorkspaces, input: [{ id: "w1", linearApiKey: {} }] },
    { normalize: normalizeWorkspaces, input: [{ id: "w1", repos: {} }] },
    { normalize: normalizeWorkspaces, input: [{ id: "w1", repos: [{ id: 7 }] }] },
    { normalize: normalizeTasks, input: [{ id: "t1" }] },
    { normalize: normalizeTasks, input: [{ id: "t1", workspaceId: "w1", members: [null] }] },
    { normalize: normalizeTasks, input: [{ id: "t1", workspaceId: "w1", noteFolder: 42 }] },
  ])("rejects incompatible data instead of discarding it: $input", ({ normalize, input }) => {
    expect(() => normalize(input)).toThrow();
  });
});

it("normalizes GitHub SSH and HTTPS remotes and rejects other hosts", () => {
  expect(githubSlugFromRemote("git@github.com:Acme/Web.git")).toBe("acme/web");
  expect(githubSlugFromRemote("https://github.com/acme/web")).toBe("acme/web");
  expect(githubSlugFromRemote("https://github.com/acme/acme.js")).toBe("acme/acme.js");
  expect(githubSlugFromRemote("https://gitlab.com/x/y")).toBeNull();
});

describe("task sections", () => {
  const base = { id: "t", workspaceId: "w", branchName: "b", members: [], createdAt: "" };
  const now = Date.parse("2026-02-01T12:00:00.000Z");

  it("keeps a task snoozed only until its instant", () => {
    const task = { ...base, snoozedUntil: "2026-02-02T00:00:00.000Z" };
    expect(isTaskSnoozed(task, now)).toBe(true);
    expect(isTaskActive(task, now)).toBe(false);
    expect(isTaskSnoozed(task, Date.parse(task.snoozedUntil))).toBe(false);
    expect(isTaskActive(task, Date.parse(task.snoozedUntil))).toBe(true);
  });

  it("keeps finished tasks out of the active ones", () => {
    expect(isTaskActive({ ...base, shelvedAt: "2026-01-01T00:00:00.000Z" }, now)).toBe(false);
    expect(isTaskActive(base, now)).toBe(true);
  });

  it("starts days at local midnight", () => {
    const local = new Date(2026, 1, 1, 15, 30);
    expect(startOfLocalDay(local.getTime(), 1)).toEqual(new Date(2026, 1, 2));
    expect(startOfLocalDay(local.getTime(), 7)).toEqual(new Date(2026, 1, 8));
    expect(startOfLocalDay(new Date(2026, 0, 31, 23).getTime(), 1)).toEqual(new Date(2026, 1, 1));
  });
});

describe("sortByName", () => {
  it("sorts case-insensitively with numeric segments in natural order, without mutating", () => {
    const names = ["web", "API", "service10", "service2", "Billing"];
    expect(sortByName(names, (name) => name)).toEqual([
      "API",
      "Billing",
      "service2",
      "service10",
      "web",
    ]);
    expect(names[0]).toBe("web");
  });
});
