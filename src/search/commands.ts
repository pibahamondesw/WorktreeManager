import {
  bindingById,
  effectiveBindings,
  formatShortcut,
  preferredShortcut,
  type ShortcutOverrides,
} from "../shortcuts/catalog";
import { CUSTOM_THEME_ID, SYSTEM_THEME_ID, themeAppearance, themes } from "../themes";
import { AgentId, EditorApp, EDITOR_APPS, PullRequestInfo, Task, Workspace } from "../types";
import { AgentDescriptor } from "../services/agents";

export type WorkspaceAction =
  | { kind: "settings" }
  | { kind: "vault" }
  | { kind: "themes" }
  | { kind: "automations" }
  | { kind: "edit"; workspaceId: string }
  | { kind: "remove"; workspaceId: string };

export type CommandAction =
  | { type: "select-workspace"; workspaceId: string }
  | { type: "workspace"; action: WorkspaceAction }
  | { type: "set-editor"; editor: EditorApp }
  | { type: "set-theme"; themeId: string }
  | { type: "copy-linear"; taskId: string }
  | { type: "ready-pr"; taskId: string; pr: PullRequestInfo }
  | { type: "open-pr"; taskId: string; repoId: string }
  | { type: "open-agent"; taskId: string; agent: AgentId; label: string }
  | { type: "new-task" };

type CommandGroup = "workspace" | "settings" | "action";

interface CommandShortcut {
  key: string;
  label: string;
  meta?: boolean;
  shift?: boolean;
}

export interface PaletteCommand {
  id: string;
  label: string;
  /** Right-aligned context (workspace name, "current", Linear ID). */
  hint?: string;
  group: CommandGroup;
  /** Lowercased blob scored against free-text terms. */
  keywords: string;
  /** Shown on a blank query (after tasks) so the palette is discoverable. */
  emptyVisible: boolean;
  shortcut?: CommandShortcut;
  action: CommandAction;
}

function commandShortcut(id: string, overrides: ShortcutOverrides): CommandShortcut | undefined {
  const values = effectiveBindings(bindingById.get(id)!, overrides);
  const first = preferredShortcut(values);
  return first
    ? {
        key: first.key,
        label: formatShortcut(first),
        ...(first.modifiers.includes("meta") ? { meta: true } : {}),
        ...(first.modifiers.includes("shift") ? { shift: true } : {}),
      }
    : undefined;
}

interface BuildCommandsArgs {
  shortcutOverrides?: ShortcutOverrides;
  workspaces: Workspace[];
  selectedWorkspaceId: string | null;
  tasks: Task[];
  themeId: string;
  editorApp: EditorApp;
  agents: AgentDescriptor[];
  readyPrsByTask?: Record<string, PullRequestInfo[]>;
}

function workspaceHint(
  workspace: Workspace | undefined,
  selectedWorkspaceId: string | null
): string | undefined {
  if (!workspace) return undefined;
  return workspace.id === selectedWorkspaceId ? "this workspace" : workspace.name;
}

function taskLabel(task: Task): string {
  return task.linearIssueIdentifier || task.linearIssueTitle || task.branchName;
}

/** Every command the palette can run, ranked later by `searchPalette`. */
export function buildCommands({
  workspaces,
  selectedWorkspaceId,
  tasks,
  themeId,
  editorApp,
  agents,
  readyPrsByTask = {},
  shortcutOverrides = {},
}: BuildCommandsArgs): PaletteCommand[] {
  const commands: PaletteCommand[] = [];
  const workspaceById = new Map(workspaces.map((w) => [w.id, w]));
  const current = workspaces.find((w) => w.id === selectedWorkspaceId);

  if (current) {
    commands.push({
      id: "new-task",
      label: "New task",
      group: "action",
      keywords: `new task create ${current.name}`.toLowerCase(),
      emptyVisible: true,
      shortcut: commandShortcut("palette.new", shortcutOverrides),
      action: { type: "new-task" },
    });
  }

  for (const [index, workspace] of workspaces.entries()) {
    const isCurrent = workspace.id === selectedWorkspaceId;
    commands.push({
      id: `switch-ws:${workspace.id}`,
      label: `Switch to ${workspace.name}`,
      hint: isCurrent ? "current" : undefined,
      group: "workspace",
      keywords: `switch workspace change ${workspace.name}`.toLowerCase(),
      emptyVisible: !isCurrent,
      shortcut:
        index <= 9 ? commandShortcut(`palette.workspace.${index}`, shortcutOverrides) : undefined,
      action: { type: "select-workspace", workspaceId: workspace.id },
    });
    commands.push({
      id: `edit-ws:${workspace.id}`,
      label: `Edit ${workspace.name}`,
      hint: isCurrent ? "current" : undefined,
      group: "workspace",
      keywords: `edit workspace settings ${workspace.name}`.toLowerCase(),
      emptyVisible: isCurrent,
      action: { type: "workspace", action: { kind: "edit", workspaceId: workspace.id } },
    });
    commands.push({
      id: `remove-ws:${workspace.id}`,
      label: `Remove ${workspace.name}`,
      hint: isCurrent ? "current" : undefined,
      group: "workspace",
      keywords: `remove delete workspace ${workspace.name}`.toLowerCase(),
      emptyVisible: isCurrent,
      action: { type: "workspace", action: { kind: "remove", workspaceId: workspace.id } },
    });
  }

  commands.push({
    id: "settings",
    label: "Settings",
    group: "settings",
    keywords: "settings preferences theme obsidian vault dependencies agent alerts",
    emptyVisible: true,
    shortcut: commandShortcut("palette.settings", shortcutOverrides),
    action: { type: "workspace", action: { kind: "settings" } },
  });

  commands.push({
    id: "automations",
    label: "Automations",
    group: "settings",
    keywords: "automations routines runs schedule",
    emptyVisible: true,
    action: { type: "workspace", action: { kind: "automations" } },
  });

  commands.push({
    id: "vault",
    label: "Obsidian vault",
    hint: "settings",
    group: "settings",
    keywords: "obsidian vault notes settings",
    emptyVisible: true,
    action: { type: "workspace", action: { kind: "vault" } },
  });

  commands.push({
    id: "theme-picker",
    label: "Theme",
    hint: "picker",
    group: "settings",
    keywords: "theme appearance color picker",
    emptyVisible: true,
    action: { type: "workspace", action: { kind: "themes" } },
  });

  const themeOptions = [
    { id: SYSTEM_THEME_ID, name: "System", tags: "light dark" },
    ...themes.map((t) => ({ id: t.id, name: t.name, tags: themeAppearance(t.colors) })),
    { id: CUSTOM_THEME_ID, name: "Custom", tags: "" },
  ];
  for (const theme of themeOptions) {
    const isCurrent = theme.id === themeId;
    commands.push({
      id: `theme:${theme.id}`,
      label: `Theme: ${theme.name}`,
      hint: isCurrent ? "current" : undefined,
      group: "settings",
      keywords: `theme appearance ${theme.name} ${theme.tags}`.toLowerCase(),
      emptyVisible: false,
      action: { type: "set-theme", themeId: theme.id },
    });
  }

  for (const editor of EDITOR_APPS) {
    const isCurrent = editor.id === editorApp;
    commands.push({
      id: `editor:${editor.id}`,
      label: `Editor: ${editor.label}`,
      hint: isCurrent ? "current" : undefined,
      group: "settings",
      keywords: `editor picker change ${editor.label} ${editor.id}`.toLowerCase(),
      emptyVisible: true,
      action: { type: "set-editor", editor: editor.id },
    });
  }

  for (const task of tasks) {
    const workspace = workspaceById.get(task.workspaceId);
    const hint = workspaceHint(workspace, selectedWorkspaceId);
    const label = taskLabel(task);
    const taskKeywords = [
      task.linearIssueIdentifier,
      task.linearIssueTitle,
      task.branchName,
      workspace?.name,
    ]
      .filter(Boolean)
      .join(" ")
      .toLowerCase();

    if (task.linearIssueIdentifier) {
      commands.push({
        id: `copy-linear:${task.id}`,
        label: `Copy Linear ID · ${task.linearIssueIdentifier}`,
        hint,
        group: "action",
        keywords: `copy linear id identifier ${taskKeywords}`,
        emptyVisible: false,
        action: { type: "copy-linear", taskId: task.id },
      });
    }

    for (const pr of readyPrsByTask[task.id] ?? []) {
      commands.push({
        id: `ready-pr:${task.id}:${pr.repoSlug.toLowerCase()}:${pr.number}`,
        label: `Mark as ready · ${label} · ${pr.repoSlug} #${pr.number}`,
        hint,
        group: "action",
        emptyVisible: false,
        keywords:
          `mark ready draft pr pull request github ${pr.repoSlug} ${pr.number} ${taskKeywords}`.toLowerCase(),
        action: { type: "ready-pr", taskId: task.id, pr },
      });
    }

    const showRepo = task.members.length > 1;
    for (const member of task.members) {
      commands.push({
        id: `open-pr:${task.id}:${member.repoId}`,
        label: showRepo ? `Open PR · ${label} · ${member.repoName}` : `Open PR · ${label}`,
        hint,
        group: "action",
        keywords:
          `open pr pull request create github ${member.repoName} ${taskKeywords}`.toLowerCase(),
        emptyVisible: false,
        action: { type: "open-pr", taskId: task.id, repoId: member.repoId },
      });
    }

    for (const agent of agents.filter(({ capabilities }) => capabilities.headless))
      commands.push({
        id: `open-${agent.id}:${task.id}`,
        label: `Open in ${agent.label} · ${label}`,
        hint,
        group: "action",
        keywords: `open in ${agent.label} ${agent.id} terminal agent ${taskKeywords}`.toLowerCase(),
        emptyVisible: false,
        action: { type: "open-agent", taskId: task.id, agent: agent.id, label: agent.label },
      });
  }

  return commands;
}
