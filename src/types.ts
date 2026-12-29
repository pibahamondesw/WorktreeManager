import { IS_WINDOWS } from "./platform";
import type { ShortcutOverrides } from "./shortcuts/catalog";
/** A peer repo that belongs to a Workspace. No member is privileged. */
export interface WorkspaceRepo {
  id: string;
  name: string;
  localPath: string;
  worktreeBasePath: string;
  /** Local override of the setup/teardown the repository declares; only set phases apply. */
  scripts?: RepoScripts;
}

export interface RepoScripts {
  setup?: string;
  teardown?: string;
}

/** A named group of peer repos opened together. Replaces the old single-repo "Repo"/project. */
export interface Workspace {
  id: string;
  name: string;
  repos: WorkspaceRepo[];
  linearApiKey?: string | null;
  linearOrgUrlKey?: string | null;
  /** Seeds the first message of a new agent conversation; overrides the global template. */
  firstPromptTemplate?: string;
}

/** One repo's worktree within a task. */
export interface TaskMember {
  repoId: string;
  repoName: string;
  /** The member repo's main clone (used for git operations on the worktree). */
  localPath: string;
  /** The worktree directory opened for this member. */
  path: string;
  branchName: string;
}

/**
 * A unit of work spanning one or more member repos on a shared branch.
 * Replaces the old single-repo "Worktree". Branch + Linear issue live at the task
 * level; each member is a per-repo worktree so no repo is hoisted to the top.
 */
export interface Task {
  id: string;
  workspaceId: string;
  branchName: string;
  linearIssueId?: string;
  linearIssueTitle?: string;
  linearIssueIdentifier?: string;
  linearProjectId?: string;
  linearProjectName?: string;
  members: TaskMember[];
  /** Legacy generated workspace path, retained for cleanup and settings migration. */
  workspaceFilePath?: string | null;
  noteFolder?: string;
  noteFileName?: string;
  pinOrder?: number;
  /** When the task moved to the Finished section; absent while it is active. */
  shelvedAt?: string;
  /** Instant until which the task stays in the Snoozed section. */
  snoozedUntil?: string;
  /** `false` keeps the task out of the automatic moves to Finished. */
  autoShelve?: false;
  /** Last visit or agent event, recorded at most hourly; inactivity counts from it. */
  lastActiveAt?: string;
  /** Agent the task's chat or terminal last used; reopening the task picks it again. */
  agent?: AgentId;
  /** Automation that created the task; the task list can hide such tasks. */
  automationId?: string;
  /** Repositories whose setup waits for the user's review; absent when none does. */
  setupWaiting?: string[];
  createdAt: string;
}

/** Global Obsidian vault config. One vault serves every workspace and task. */
export interface VaultConfig {
  enabled: boolean;
  /** Vault root. Kept when disabled so re-enabling reuses the same folder. */
  path: string | null;
}

export interface AppState {
  shortcutOverrides?: ShortcutOverrides;
  setup: {
    linearApiKey: string | null;
    isComplete: boolean;
  };
  vault: VaultConfig;
  /** Seeds the first message of a new agent conversation; empty leaves it unseeded. */
  firstPromptTemplate?: string;
  workspaces: Workspace[];
  tasks: Task[];
  selectedWorkspaceId: string | null;
}

export interface LinearIssue {
  id: string;
  identifier: string;
  title: string;
  branchName: string;
  description?: string;
  projectId?: string;
  projectName?: string;
  stateName?: string;
  stateType?: string;
  priority: number;
  updatedAt: string;
}

export const CLOSED_LINEAR_STATE_TYPES = ["completed", "canceled", "duplicate"];

export interface LinearTeam {
  id: string;
  key: string;
  name: string;
}

export interface GitStatus {
  ahead: number;
  behind: number;
  dirty: boolean;
  last_commit_epoch: number;
}

export interface TaskLabel {
  name: string;
  color?: string;
}

export interface GithubPrStatus {
  state: "open" | "closed" | "merged";
  isDraft: boolean;
  ci: "passing" | "failing" | "running" | "none" | "unknown";
  review: "approved" | "changes_requested" | "commented" | "pending";
  hasConflicts?: boolean;
  headSha?: string;
  labels?: TaskLabel[];
  checksTotal?: number;
  checksDone?: number;
  checksFailed?: number;
  reviewedBy?: "human" | "bot";
}

export interface GithubPrCheck {
  name: string;
  state: "passing" | "failing" | "running" | "skipped";
  url?: string;
}

export interface GithubPrChecks {
  checks: GithubPrCheck[];
  /** How many checks the PR has, which may be more than those listed. */
  total: number;
}

export interface PullRequestInfo {
  url: string;
  title: string;
  state: string;
  number: number;
  // "owner/repo" parsed from the PR URL, used to match the PR to a task member's remote.
  repoSlug: string;
}

export interface IssueLinearInfo {
  project?: { id: string; name: string } | null;
  status: { name: string; type: string } | null;
  prs: PullRequestInfo[];
  labels?: TaskLabel[];
}

export type EditorApp = "cursor" | "vscode-web" | "claude-code" | "codex" | "opencode" | "zed";

export const DEFAULT_EDITOR_APP: EditorApp = "vscode-web";

/** A CLI agent that can run inside an embedded terminal or chat: an id in the `agents_catalog`. */
export type AgentId = string;

/** Where a task opens: an external editor process, or a surface rendered inside the app. */
export type TaskSurface =
  | { kind: "external" }
  | { kind: "terminal"; agent: AgentId }
  | { kind: "chat"; agent: AgentId }
  | { kind: "editor" };

/** How an agent opens inside a task; remembered per agent, chat unless the user picks terminal. */
export type AgentView = "chat" | "terminal";
export type AgentViews = Partial<Record<AgentId, AgentView>>;
export const DEFAULT_AGENT_VIEWS: AgentViews = {};

/**
 * Editor-specific local config directories carried into a new worktree.
 * `git worktree add` only checks out tracked files, so gitignored editor config
 * would be lost. Only the dir for the editor in use is copied.
 */
export const EDITOR_CONFIG_PATHS: Record<EditorApp, string[]> = {
  cursor: [".cursor", ".claude"],
  "vscode-web": [".vscode", ".claude"],
  "claude-code": [".claude"],
  codex: [".codex", ".agents"],
  opencode: [".opencode"],
  zed: [".zed", ".claude"],
};

/** Editor-agnostic local config copied into every new worktree. */
export const ALWAYS_COPIED_CONFIG_PATHS: string[] = [
  ".env",
  ".env.local",
  ".env.development",
  ".env.development.local",
];

export const EDITOR_REQUIREMENTS: Record<
  EditorApp,
  { apps: string[]; clis: string[]; optionalClis: string[] }
> = {
  cursor: { apps: ["Cursor"], clis: [], optionalClis: [] },
  "vscode-web": { apps: [], clis: IS_WINDOWS ? ["code"] : [], optionalClis: [] },
  "claude-code": { apps: [], clis: ["claude"], optionalClis: [] },
  codex: { apps: [], clis: ["codex"], optionalClis: [] },
  opencode: { apps: [], clis: ["opencode"], optionalClis: [] },
  zed: { apps: ["Zed"], clis: [], optionalClis: ["zed"] },
};

export const EDITOR_APPS: { id: EditorApp; label: string; isCli: boolean }[] = [
  { id: "vscode-web", label: "VSCode", isCli: false },
  { id: "cursor", label: "Cursor", isCli: false },
  { id: "claude-code", label: "Claude Code", isCli: true },
  { id: "codex", label: "Codex", isCli: true },
  { id: "opencode", label: "OpenCode", isCli: true },
  { id: "zed", label: "Zed", isCli: false },
];

export const DEFAULT_STATE: AppState = {
  shortcutOverrides: {},
  setup: {
    linearApiKey: null,
    isComplete: false,
  },
  vault: { enabled: false, path: null },
  workspaces: [],
  tasks: [],
  selectedWorkspaceId: null,
};
