import { describe, expect, it } from "vitest";
import { buildCommands } from "./commands";
import { AGENT_CATALOG } from "../services/agents.fixture";
import { Task, Workspace } from "../types";

const workspaces: Workspace[] = [
  { id: "ws-1", name: "Payments", repos: [] },
  { id: "ws-2", name: "Ledger", repos: [] },
];

const task: Task = {
  id: "t-1",
  workspaceId: "ws-1",
  branchName: "feat/palette",
  linearIssueIdentifier: "WOR-67",
  linearIssueTitle: "Command palette",
  members: [
    {
      repoId: "r1",
      repoName: "web",
      localPath: "/repos/web",
      path: "/wt/web",
      branchName: "feat/palette",
    },
    {
      repoId: "r2",
      repoName: "api",
      localPath: "/repos/api",
      path: "/wt/api",
      branchName: "feat/palette",
    },
  ],
  createdAt: "2026-01-01T00:00:00Z",
};

function ids(overrides: Partial<Parameters<typeof buildCommands>[0]> = {}) {
  return buildCommands({
    workspaces,
    selectedWorkspaceId: "ws-1",
    tasks: [task],
    themeId: "default",
    editorApp: "cursor",
    agents: AGENT_CATALOG,
    ...overrides,
  }).map((c) => c.id);
}

describe("buildCommands", () => {
  it.each([
    { label: "VSCode", editor: "vscode-web" },
    { label: "OpenCode", editor: "opencode-web" },
  ] as const)("offers $label with the existing embedded editor preference", ({ label, editor }) => {
    const commands = buildCommands({
      workspaces,
      selectedWorkspaceId: "ws-1",
      tasks: [task],
      themeId: "default",
      editorApp: editor,
      agents: AGENT_CATALOG,
    });

    expect(commands.filter((command) => command.label === `Editor: ${label}`)).toEqual([
      expect.objectContaining({
        hint: "current",
        action: { type: "set-editor", editor },
      }),
    ]);
  });

  it("exposes switch/edit/remove for each workspace and settings", () => {
    const all = ids();
    expect(all).toEqual(
      expect.arrayContaining([
        "switch-ws:ws-1",
        "switch-ws:ws-2",
        "edit-ws:ws-1",
        "remove-ws:ws-1",
        "new-task",
        "settings",
        "automations",
        "vault",
        "theme-picker",
        "theme:system",
        "theme:default",
        "theme:light",
        "editor:cursor",
        "editor:claude-code",
      ])
    );
  });

  it("only empty-shows switch for other workspaces and edit/remove for the current one", () => {
    const commands = buildCommands({
      workspaces,
      selectedWorkspaceId: "ws-1",
      tasks: [task],
      themeId: "default",
      editorApp: "cursor",
      agents: AGENT_CATALOG,
    });
    const empty = commands.filter((c) => c.emptyVisible).map((c) => c.id);
    expect(empty).toContain("switch-ws:ws-2");
    expect(empty).not.toContain("switch-ws:ws-1");
    expect(empty).toContain("edit-ws:ws-1");
    expect(empty).not.toContain("edit-ws:ws-2");
    expect(empty).toContain("remove-ws:ws-1");
    expect(empty).toContain("new-task");
    expect(empty).toContain("vault");
    expect(empty).toContain("automations");
    expect(empty).toContain("theme-picker");
    expect(empty).not.toContain("theme:default");
  });

  it("omits New task when no workspace is selected", () => {
    expect(ids({ selectedWorkspaceId: null })).not.toContain("new-task");
  });

  it("emits a PR command per member repo plus copy-linear and one per catalog agent", () => {
    const all = ids();
    expect(all).toEqual(
      expect.arrayContaining([
        "copy-linear:t-1",
        "open-pr:t-1:r1",
        "open-pr:t-1:r2",
        "open-claude:t-1",
        "open-codex:t-1",
      ])
    );
    expect(ids({ agents: [] }).some((id) => id.startsWith("open-claude"))).toBe(false);
    const inactive = {
      ...AGENT_CATALOG[0],
      id: "opencode",
      capabilities: { ...AGENT_CATALOG[0].capabilities, headless: false },
    };
    expect(ids({ agents: [...AGENT_CATALOG, inactive] })).not.toContain("open-opencode:t-1");
    expect(all.filter((id) => id.startsWith("open-pr:t-1:")).length).toBe(2);
  });

  it("includes existing shortcuts for runnable commands", () => {
    const commands = buildCommands({
      workspaces,
      selectedWorkspaceId: "ws-1",
      tasks: [task],
      themeId: "default",
      editorApp: "cursor",
      agents: AGENT_CATALOG,
    });

    expect(commands.find((command) => command.id === "settings")?.shortcut).toEqual({
      key: "s",
      label: "⌘S",
      meta: true,
    });
    expect(commands.find((command) => command.id === "new-task")?.shortcut).toEqual({
      key: "n",
      label: "N",
    });
    expect(commands.find((command) => command.id === "switch-ws:ws-2")?.shortcut).toEqual({
      key: "1",
      label: "⇧⌘1",
      meta: true,
      shift: true,
    });
  });
});

it("identifies ready actions by task, repo and PR number", () => {
  const pr = {
    repoSlug: "org/repo",
    number: 1,
    state: "draft",
    title: "One",
    url: "https://github.com/org/repo/pull/1",
  };
  const commands = buildCommands({
    workspaces,
    selectedWorkspaceId: "ws-1",
    tasks: [task],
    themeId: "default",
    editorApp: "cursor",
    agents: AGENT_CATALOG,
    readyPrsByTask: { [task.id]: [pr, { ...pr, number: 2 }, { ...pr, repoSlug: "other/repo" }] },
  });
  const ready = commands.filter((command) => command.action.type === "ready-pr");
  expect(new Set(ready.map((command) => command.id)).size).toBe(3);
  expect(ready[0].label).toContain("org/repo #1");
  expect(ready[0].action).toEqual({ type: "ready-pr", taskId: task.id, pr });
});

it("uses personal bindings in command badges and removes disabled defaults", () => {
  const commands = buildCommands({
    workspaces,
    selectedWorkspaceId: "ws-1",
    tasks: [task],
    themeId: "default",
    editorApp: "cursor",
    agents: AGENT_CATALOG,
    shortcutOverrides: {
      "palette.settings": [{ key: "y", modifiers: ["meta"] }],
      "palette.new": [],
    },
  });
  expect(commands.find((command) => command.id === "settings")?.shortcut?.label).toBe("⌘Y");
  expect(commands.find((command) => command.id === "new-task")?.shortcut).toBeUndefined();
});
