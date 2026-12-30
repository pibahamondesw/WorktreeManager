import { Channel, invoke } from "@tauri-apps/api/core";
import { Task, TaskMember, WorkspaceRepo } from "../types";
import { ResolvedScripts, resolveRepoScripts } from "./repoScripts";
import { DetectedSetupPlan, DetectedStep } from "./taskSetup";
import { taskTokenUsage } from "./tokenUsage";
import { runTaskScript, TaskScriptRun, terminalClose } from "./terminal";

interface WorktreeFailure {
  path: string;
  reason: string;
}

export type WorktreeValidation = "valid" | "owned" | { invalid: WorktreeFailure[] };

/** Native work behind a task's lifecycle; Operations owns ordering, persistence and recovery. */
export interface WorktreeLifecycle {
  validateRepos(repos: WorkspaceRepo[]): Promise<void>;
  resolveManualWorktree(
    repo: WorkspaceRepo,
    rawName: string,
    ownedPaths: string[]
  ): Promise<{ branchName: string; path: string }>;
  validateWorktrees(
    members: TaskMember[],
    basePaths: string[],
    ownedPaths: string[]
  ): Promise<WorktreeValidation>;
  /**
   * A new branch starts from `base` when given, otherwise from the default branch.
   * `fromDefaultBranch` is true only for a new branch started from the default branch.
   */
  addWorktree(
    member: TaskMember,
    base?: string
  ): Promise<{ warning: string | null; fromDefaultBranch: boolean }>;
  readScripts(worktreePath: string): Promise<ResolvedScripts>;
  /** Copies `paths` plus the `.worktreeinclude` selection, or `fallbackPaths` without one. */
  copyLocalConfigs(member: TaskMember, paths: string[], fallbackPaths: string[]): Promise<void>;
  prepareDetectedSetup(worktreePath: string): Promise<DetectedSetupPlan>;
  runDetectedSetup(
    plan: DetectedSetupPlan,
    onStep: (step: DetectedStep) => void
  ): Promise<DetectedStep[]>;
  /** Exit code of a repository script; null when it was stopped. */
  runScript(run: TaskScriptRun, onStarted?: () => void): Promise<number | null>;
  removeWorktree(member: TaskMember, force: boolean): Promise<void>;
  recordTokenUsage(task: Task): Promise<unknown>;
  removeTaskWorkspace(task: Task): Promise<void>;
  /** Removes what the app stored for tasks whose sessions are closed. */
  forgetTaskData(tasks: Task[]): Promise<void>;
  /** Best-effort cleanup after removal; resolves with the cleanup stages that failed. */
  cleanupRemovedTasks(tasks: Task[]): Promise<string[]>;
}

const REMOVAL_CLEANUPS = ["cleanup_claude_json", "doppler_cleanup"];

export const tauriWorktreeLifecycle: WorktreeLifecycle = {
  validateRepos: (repos) => invoke("validate_workspace_repos", { repos }),
  resolveManualWorktree: (repo, rawName, ownedPaths) =>
    invoke("resolve_manual_worktree", {
      repoPath: repo.localPath,
      worktreeBasePath: repo.worktreeBasePath,
      rawName,
      ownedPaths,
    }),
  validateWorktrees: (members, basePaths, ownedPaths) =>
    invoke("validate_task_worktrees", { members, basePaths, ownedPaths }).then(
      () => "valid",
      (error: "owned" | { invalid?: WorktreeFailure[] }) =>
        error === "owned" ? "owned" : { invalid: error.invalid ?? [] }
    ),
  addWorktree: (member, base) =>
    invoke("git_worktree_add", {
      repoPath: member.localPath,
      worktreePath: member.path,
      branchName: member.branchName,
      base: base ?? null,
    }),
  readScripts: resolveRepoScripts,
  copyLocalConfigs: (member, paths, fallbackPaths) =>
    invoke("copy_local_configs", {
      sourceRepo: member.localPath,
      worktreePath: member.path,
      paths,
      fallbackPaths,
    }),
  prepareDetectedSetup: (worktreePath) => invoke("prepare_detected_setup", { worktreePath }),
  runDetectedSetup: (plan, onStep) => {
    const channel = new Channel<DetectedStep>();
    channel.onmessage = onStep;
    return invoke("run_detected_setup", { plan, onStep: channel });
  },
  runScript: runTaskScript,
  removeWorktree: (member, force) =>
    invoke("git_worktree_remove", {
      repoPath: member.localPath,
      worktreePath: member.path,
      force,
    }),
  recordTokenUsage: taskTokenUsage,
  removeTaskWorkspace: (task) =>
    invoke("remove_task_workspace", {
      taskId: task.id,
      legacyPath: task.workspaceFilePath ?? null,
    }),
  forgetTaskData: (tasks) =>
    invoke("forget_task_data", {
      tasks: tasks.map((task) => ({
        id: task.id,
        folders: task.members.map((member) => member.path),
      })),
    }),
  cleanupRemovedTasks: async (tasks) => {
    const failed = await invoke<string[]>("cleanup_removed_worktrees", {
      paths: tasks.flatMap((task) => task.members.map((member) => member.path)),
    }).catch(() => REMOVAL_CLEANUPS);
    await Promise.all(tasks.map((task) => terminalClose(task.id)));
    return failed;
  },
};
