import { useShortcutLabels } from "../../shortcuts/runtime";
import { useState, useEffect, useRef, useContext, memo, KeyboardEvent } from "react";
import { Badge } from "../ui/Badge";
import {
  SpinnerIcon,
  WarningCircleIcon,
  BranchIcon,
  PullRequestIcon,
  MoreVerticalIcon,
  TrashIcon,
  PinIcon,
  GripIcon,
  AgentIcon,
  AutomationIcon,
} from "../ui/Icons";
import {
  Task,
  VaultConfig,
  Workspace,
  GitStatus,
  IssueLinearInfo,
  PullRequestInfo,
} from "../../types";
import { PullRequestLinks } from "./PullRequestLinks";
import { TaskTags } from "./TaskTags";
import { runTaskAction, TaskActionId } from "../../services/taskActions";
import { groupTaskPrs } from "../../services/taskLinear";
import { openCreatePr } from "../../services/pullRequest";
import { sortByName, startOfLocalDay, timeAgo } from "../../utils";
import { TerminalStatus } from "../../services/terminal";
import {
  AgentActivity,
  TaskIndicator,
  activityAgentLabel,
  taskIndicator,
} from "../../services/agentActivity";
import { agentPresentation } from "../../services/agents";
import { TaskIndicatorDot } from "../ui/TaskIndicatorDot";
import { DeleteOptions, OperationResult } from "../../services/operations";
import { DeleteRequest } from "../../services/deletion";
import { useDeletion } from "../../hooks/useDeletion";
import { DeleteOutcomeView } from "../ui/DeleteOutcomeView";
import { Popover } from "../ui/Popover";
import { tooltip } from "../ui/tooltip";
import { useSetupReviewable } from "../../hooks/useSetupReviewable";
import { useChangeCount } from "../../hooks/useChangeCount";
import { snoozeDateLabel } from "../../services/snooze";
import { CopyIconButton } from "./CopyIconButton";
import { stateVariant } from "./cardStyles";
import { EditableTaskTitle } from "../task/EditableTaskTitle";
import { TakenOverTasksContext } from "../automations/automationTasks";

interface WorktreeCardProps {
  task: Task;
  workspace: Workspace;
  vault: VaultConfig;
  actions: TaskCardActions;
  linearInfo?: IssueLinearInfo;
  gitStatus?: GitStatus;
  selected?: boolean;
  index?: number;
  sessionStatus?: TerminalStatus;
  agentActivity?: AgentActivity;
  /** Its setup is running. */
  preparing?: boolean;
  /** Another task needs action and this one doesn't, so it steps back until hovered or focused. */
  recede?: boolean;
  repoSlugs: Record<string, string> | null;
  requestDelete?: boolean;
  snoozed?: boolean;
}

export interface TaskCardActions {
  open: (task: Task) => void;
  delete: (taskId: string, options: DeleteOptions) => Promise<OperationResult<{ id: string }>>;
  togglePin?: (task: Task) => void;
  toggleShelved?: (task: Task) => void;
  snooze?: (task: Task, until: string | null) => void;
  pickSnoozeDate?: (task: Task) => void;
  toggleAutoShelve?: (task: Task) => void;
  linkIssue?: (taskId: string) => void;
  reviewSetup?: (taskId: string) => void;
  rename?: (taskId: string, title: string) => Promise<unknown>;
  markPrReady?: (taskId: string, pr: PullRequestInfo) => Promise<void>;
  toast: (message: string) => void;
  reportError: (message: string) => void;
  deleteRequestHandled: () => void;
}

function sameJson(a: unknown, b: unknown) {
  return a === b || JSON.stringify(a) === JSON.stringify(b);
}

function sameCardProps(prev: WorktreeCardProps, next: WorktreeCardProps) {
  const keys = Object.keys(next) as (keyof WorktreeCardProps)[];
  return (
    keys.length === Object.keys(prev).length &&
    keys.every((key) =>
      key === "gitStatus" || key === "repoSlugs"
        ? sameJson(prev[key], next[key])
        : Object.is(prev[key], next[key])
    )
  );
}

function preservePrButtonActivation(event: KeyboardEvent<HTMLButtonElement>) {
  if (event.key === "Enter" || event.key === " ") event.stopPropagation();
}

const ATTENTION_BADGES: Partial<Record<TaskIndicator, string>> = {
  limited: "Usage limit",
  approval: "Needs approval",
  input: "Needs input",
};

export const WorktreeCard = memo(function WorktreeCard({
  task,
  workspace,
  vault,
  actions,
  linearInfo,
  gitStatus,
  selected,
  index,
  sessionStatus,
  agentActivity,
  preparing,
  recede,
  repoSlugs,
  requestDelete,
  snoozed = false,
}: WorktreeCardProps) {
  const onToast = actions.toast;
  const onOpenError = actions.reportError;
  const onRename =
    task.linearIssueId && actions.rename
      ? (title: string) => actions.rename!(task.id, title)
      : undefined;
  const onPrReady = actions.markPrReady
    ? (pr: PullRequestInfo) => actions.markPrReady!(task.id, pr)
    : undefined;
  const onLinkIssue = actions.linkIssue ? () => actions.linkIssue!(task.id) : undefined;
  const onTogglePin = actions.togglePin ? () => actions.togglePin!(task) : undefined;
  const shortcutLabel = useShortcutLabels();
  const status = linearInfo?.status ?? null;
  // No Linear issue → no PR attachments will ever load; treat as "loaded, zero PRs"
  // so the Create PR links still render. undefined = still loading, hide PR slots.
  const prs = task.linearIssueId ? linearInfo?.prs : [];
  const [confirmDelete, setConfirmDelete] = useState(false);
  const deletion = useDeletion(task.id, (options) => actions.delete(task.id, options));
  const setupReviewable = useSetupReviewable(task);
  const [menuOpen, setMenuOpen] = useState(false);
  const menuRef = useRef<HTMLDivElement>(null);

  const folders = task.members.map((m) => m.path);
  const copyPathLabel = folders.length > 1 ? "Copy worktree paths" : "Copy worktree path";
  // Repo used for git-remote / PR-compare links: the first member (order = workspace repo order).
  const primaryRepo = task.members[0];
  const showRepoChips = workspace.repos.length > 1 || task.members.length > 1;
  const pinned = task.pinOrder !== undefined;
  const showIndex = index !== undefined && index <= 9;

  useEffect(() => {
    if (requestDelete) {
      setConfirmDelete(true);
      actions.deleteRequestHandled();
    }
  }, [requestDelete, actions]);

  useEffect(() => {
    if (!menuOpen) return;
    const handler = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
        setMenuOpen(false);
      }
    };
    document.addEventListener("mousedown", handler);
    return () => document.removeEventListener("mousedown", handler);
  }, [menuOpen]);

  const handleOpen = () => actions.open(task);

  const handleDeleteClick = (e: React.MouseEvent) => {
    e.stopPropagation();
    setConfirmDelete(true);
  };

  const deleteTask = async (request: DeleteRequest) => {
    setConfirmDelete(false);
    const outcome = await deletion.run(request);
    if (outcome.kind !== "deleted") return;
    deletion.dismiss();
    for (const warning of outcome.warnings) onToast(warning.message);
  };

  const handleDeleteConfirm = async (event: React.MouseEvent) => {
    event.stopPropagation();
    await deleteTask({ deleteWorktrees: true });
  };

  const handleDeleteCancel = (e: React.MouseEvent) => {
    e.stopPropagation();
    setConfirmDelete(false);
  };

  const { byMember, unmatched: unmatchedPrsByRepo } = groupTaskPrs(task, prs ?? [], repoSlugs);
  const createPrForPrimaryRepo = (event: React.MouseEvent) => {
    event.stopPropagation();
    if (primaryRepo) void openCreatePr(task.branchName, primaryRepo);
  };

  const runAction = (action: TaskActionId) =>
    void runTaskAction(action, { task, workspace, vault }, (message) => onToast(message));

  const snoozeFromMenu = (daysAhead: number | null) => {
    setMenuOpen(false);
    actions.snooze!(
      task,
      daysAhead === null ? null : startOfLocalDay(Date.now(), daysAhead).toISOString()
    );
  };

  const handleMenuAction = (action: TaskActionId) => {
    setMenuOpen(false);
    runAction(action);
  };

  const runActionFromClick = (event: React.MouseEvent, action: TaskActionId) => {
    event.stopPropagation();
    runAction(action);
  };

  const age = gitStatus ? timeAgo(gitStatus.last_commit_epoch) : null;
  const indicator = taskIndicator(agentActivity, sessionStatus, preparing);
  const indicatorChanges = useChangeCount(indicator);
  const attentionBadge = indicator && ATTENTION_BADGES[indicator];
  const takenOver = useContext(TakenOverTasksContext).has(task.id);

  return (
    <div
      onClick={handleOpen}
      tabIndex={-1}
      data-task-card={task.id}
      data-selected={selected ? "true" : undefined}
      data-attention={agentActivity?.state === "waiting" ? "" : undefined}
      data-recede={recede && !selected ? "" : undefined}
      className={`group relative bg-bg-secondary border rounded-xl p-3 pl-2 hover:border-border-light hover:bg-bg-tertiary/50 transition-all cursor-pointer outline-none ${
        selected ? "border-accent/50 bg-bg-tertiary/30" : "border-border"
      } ${recede && !selected ? "opacity-60 hover:opacity-100 focus-within:opacity-100" : ""}`}
    >
      <div className="relative flex items-start justify-between gap-3">
        {pinned && (
          <span
            className="absolute left-0 w-3 flex justify-center top-1/2 -translate-y-1/2 text-text-muted cursor-grab"
            title="Drag to reorder pinned tasks"
          >
            <GripIcon size={12} />
          </span>
        )}
        <span className="group/pin relative flex-shrink-0 w-3 h-5 -mr-1 flex items-center justify-center">
          {showIndex && (
            <span
              className={`text-xs font-mono text-text-muted/40 ${
                onTogglePin ? "group-hover:invisible group-has-[:focus-visible]/pin:invisible" : ""
              }`}
            >
              {shortcutLabel(`list.jump.${index}`)}
            </span>
          )}
          {onTogglePin && (
            <button
              onClick={(event) => {
                event.stopPropagation();
                onTogglePin();
              }}
              aria-pressed={pinned}
              {...tooltip(pinned ? "Unpin task" : "Pin task")}
              className={`absolute inset-0 flex items-center justify-center cursor-pointer opacity-0 group-hover:opacity-100 focus-visible:opacity-100 rounded ${
                pinned ? "text-accent" : "text-text-muted hover:text-text-primary"
              }`}
            >
              <PinIcon size={12} />
            </button>
          )}
        </span>

        <div className="min-w-0 flex-1">
          {/* Row 1: identifier + status + branch + age */}
          <div className="flex items-center gap-2 h-5 mb-1">
            {task.linearIssueIdentifier ? (
              <div className="flex items-center gap-1 flex-shrink-0">
                <button
                  data-task-part="identifier"
                  onClick={(event) => runActionFromClick(event, "open-linear")}
                  className="text-xs font-mono text-accent hover:text-accent-hover transition-colors cursor-pointer"
                  title="Open Linear issue"
                >
                  {task.linearIssueIdentifier}
                </button>
                <CopyIconButton
                  label="Copy Linear ID"
                  copy={(notify) => runTaskAction("copy-linear-id", { task }, notify)}
                  onError={onOpenError}
                />
              </div>
            ) : onLinkIssue ? (
              <button
                onClick={(event) => {
                  event.stopPropagation();
                  onLinkIssue();
                }}
                className="text-xs text-text-muted hover:text-accent cursor-pointer"
              >
                Link Linear issue
              </button>
            ) : (
              <span className="text-xs font-mono text-text-muted flex-shrink-0">No issue</span>
            )}
            {status && (
              <span data-task-part="status" className="inline-flex">
                <Badge subtle variant={stateVariant[status.type] ?? "default"}>
                  {status.name}
                </Badge>
              </span>
            )}
            <TaskTags tags={linearInfo?.labels ?? []} source="linear" />
            {task.automationId && (
              <span
                className="inline-flex text-accent"
                role="img"
                aria-label={`Created by automation ${task.automationId}`}
                title={`Created by automation ${task.automationId}`}
              >
                <AutomationIcon size={12} />
              </span>
            )}
            {takenOver && (
              <span
                className="inline-flex"
                title="You took over its automation step; hand it back from the Automations Pipeline tab or the CLI"
              >
                <Badge subtle variant="warning">
                  Taken over
                </Badge>
              </span>
            )}
            {indicator && <TaskIndicatorDot indicator={indicator} />}
            {agentActivity && (
              <span className="inline-flex" title={activityAgentLabel(agentActivity.agent)}>
                <AgentIcon
                  agent={agentActivity.agent}
                  className={agentPresentation(agentActivity.agent).tone.text}
                />
              </span>
            )}
            {attentionBadge && (
              <span className={`inline-flex ${indicatorChanges > 0 ? "motion-badge" : ""}`}>
                <Badge subtle variant="warning">
                  {attentionBadge}
                </Badge>
              </span>
            )}
            {snoozed && task.snoozedUntil && (
              <Badge subtle>{`Snoozed until ${snoozeDateLabel(task.snoozedUntil)}`}</Badge>
            )}
            <div className="flex justify-end min-w-0 flex-1">
              <div data-task-part="branch" className="flex items-center gap-1.5 min-w-0">
                <BranchIcon size={12} className="text-text-muted flex-shrink-0" />
                <span className="text-xs font-mono text-text-muted truncate select-text">
                  {task.branchName}
                </span>
                <CopyIconButton
                  label="Copy branch name"
                  copy={(notify) => runTaskAction("copy-branch", { task }, notify)}
                  onError={onOpenError}
                />
                {gitStatus && (
                  <div className="flex items-center gap-2 flex-shrink-0">
                    {(gitStatus.ahead > 0 || gitStatus.behind > 0) && (
                      <span className="text-xs text-text-muted">
                        {gitStatus.ahead > 0 && (
                          <span className="text-success" title={`${gitStatus.ahead} ahead of main`}>
                            ↑{gitStatus.ahead}
                          </span>
                        )}
                        {gitStatus.ahead > 0 && gitStatus.behind > 0 && " "}
                        {gitStatus.behind > 0 && (
                          <span className="text-warning" title={`${gitStatus.behind} behind main`}>
                            ↓{gitStatus.behind}
                          </span>
                        )}
                      </span>
                    )}
                    {gitStatus.dirty && (
                      <span
                        className="w-2 h-2 rounded-full bg-warning flex-shrink-0"
                        title="Uncommitted changes"
                      />
                    )}
                  </div>
                )}
              </div>
            </div>
            {age && age.label && (
              <span
                className={`text-xs ml-auto flex-shrink-0 ${
                  age.veryStale ? "text-warning" : "text-text-muted"
                }`}
                title={`Last commit: ${age.label}`}
              >
                {age.veryStale && <WarningCircleIcon size={10} className="inline mr-1 -mt-0.5" />}
                {age.label}
              </span>
            )}
          </div>

          {/* Row 2: title */}
          <EditableTaskTitle
            title={task.linearIssueTitle || task.branchName}
            textClassName="text-sm font-medium text-text-primary"
            onRename={onRename}
            onError={onOpenError}
          />

          {/* Row 3: PR info. Multi-repo tasks get one row per member repo (replacing the old
              repo chips). pointer-events-none containers so empty space clicks pass through to card */}
          {showRepoChips ? (
            <div
              data-task-part={prs?.length ? "prs" : undefined}
              className="mt-2 flex flex-col gap-1 text-left pointer-events-none"
            >
              {sortByName(task.members, (m) => m.repoName).map((m) => {
                const memberPrs = byMember[m.repoId] ?? [];
                return (
                  <div key={m.repoId} className="flex flex-wrap items-center gap-1.5 text-xs">
                    <PullRequestIcon size={12} className="text-text-muted flex-shrink-0" />
                    <span
                      className="inline-flex items-center rounded px-1.5 py-0.5 text-[0.625rem] bg-bg-hover text-text-muted"
                      title={m.path}
                    >
                      {m.repoName}
                    </span>
                    {prs !== undefined &&
                      repoSlugs !== null &&
                      (memberPrs.length > 0 ? (
                        <PullRequestLinks
                          prs={memberPrs}
                          onOpenError={onOpenError}
                          onReady={onPrReady}
                        />
                      ) : (
                        <button
                          type="button"
                          onKeyDown={preservePrButtonActivation}
                          onClick={(e) => {
                            e.stopPropagation();
                            void openCreatePr(task.branchName, m);
                          }}
                          className="pointer-events-auto text-text-muted hover:text-accent transition-colors cursor-pointer"
                        >
                          Create PR
                        </button>
                      ))}
                  </div>
                );
              })}
              {[...unmatchedPrsByRepo].map(([repoSlug, repoPrs]) => (
                <div key={repoSlug} className="flex flex-wrap items-center gap-1.5 text-xs">
                  <PullRequestIcon size={12} className="text-text-muted flex-shrink-0" />
                  <span
                    className="inline-flex items-center rounded px-1.5 py-0.5 text-[0.625rem] bg-bg-hover text-text-muted"
                    title={repoSlug}
                  >
                    {repoSlug.split("/")[1] ?? repoSlug}
                  </span>
                  <PullRequestLinks prs={repoPrs} onOpenError={onOpenError} onReady={onPrReady} />
                </div>
              ))}
            </div>
          ) : (
            prs !== undefined && (
              <div
                data-task-part={prs.length ? "prs" : undefined}
                className="mt-2 flex flex-wrap items-center gap-1.5 text-xs text-left pointer-events-none"
              >
                {prs.length === 0 && (
                  <PullRequestIcon size={12} className="text-text-muted flex-shrink-0" />
                )}
                {prs.length > 0 ? (
                  <PullRequestLinks prs={prs} onOpenError={onOpenError} onReady={onPrReady} />
                ) : (
                  <button
                    type="button"
                    onKeyDown={preservePrButtonActivation}
                    onClick={createPrForPrimaryRepo}
                    className="pointer-events-auto text-text-muted hover:text-accent transition-colors cursor-pointer"
                  >
                    Create PR
                  </button>
                )}
              </div>
            )
          )}
        </div>

        {/* Right side: action buttons */}
        <div className="flex flex-col items-center justify-between self-stretch flex-shrink-0 -my-1.5 -mr-1.5">
          {/* Context menu */}
          <div className="relative" ref={menuRef}>
            <button
              onClick={(e) => {
                e.stopPropagation();
                setMenuOpen(!menuOpen);
              }}
              className="w-8 h-8 flex items-center justify-center rounded-lg text-text-muted hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer"
              {...tooltip("More actions")}
            >
              <MoreVerticalIcon />
            </button>

            {menuOpen && (
              <Popover
                data-overflows-row
                className="absolute right-0 top-9 origin-top-right w-48 py-1"
              >
                <MenuButton
                  label={shortcutLabel("list.branch")}
                  onClick={() => handleMenuAction("copy-branch")}
                >
                  Copy branch name
                </MenuButton>
                <MenuButton
                  label={shortcutLabel("list.path")}
                  onClick={() => handleMenuAction("copy-path")}
                >
                  {copyPathLabel}
                </MenuButton>
                {setupReviewable && actions.reviewSetup && (
                  <MenuButton
                    onClick={() => {
                      setMenuOpen(false);
                      actions.reviewSetup!(task.id);
                    }}
                  >
                    Review setup
                  </MenuButton>
                )}
                {actions.toggleShelved && (
                  <MenuButton
                    onClick={() => {
                      setMenuOpen(false);
                      actions.toggleShelved!(task);
                    }}
                  >
                    {task.shelvedAt === undefined ? "Move to Finished" : "Move to active"}
                  </MenuButton>
                )}
                {actions.toggleAutoShelve && (
                  <MenuButton
                    onClick={() => {
                      setMenuOpen(false);
                      actions.toggleAutoShelve!(task);
                    }}
                  >
                    {task.autoShelve === false
                      ? "Move to Finished automatically"
                      : "Never move to Finished automatically"}
                  </MenuButton>
                )}
                {actions.snooze &&
                  (snoozed ? (
                    <MenuButton onClick={() => snoozeFromMenu(null)}>Unsnooze</MenuButton>
                  ) : (
                    <>
                      <MenuButton onClick={() => snoozeFromMenu(1)}>
                        Snooze until tomorrow
                      </MenuButton>
                      <MenuButton onClick={() => snoozeFromMenu(7)}>
                        Snooze until next week
                      </MenuButton>
                    </>
                  ))}
                {actions.pickSnoozeDate && !snoozed && (
                  <MenuButton
                    onClick={() => {
                      setMenuOpen(false);
                      actions.pickSnoozeDate!(task);
                    }}
                  >
                    Snooze until…
                  </MenuButton>
                )}
                {vault.enabled && (
                  <MenuButton
                    label={shortcutLabel("list.note")}
                    onClick={() => handleMenuAction("open-note")}
                  >
                    Open task note
                  </MenuButton>
                )}
              </Popover>
            )}
          </div>

          {/* Delete button */}
          <button
            onClick={handleDeleteClick}
            disabled={deletion.deleting}
            data-genie-target
            className={`w-8 h-8 flex items-center justify-center rounded-lg text-text-muted hover:text-danger hover:bg-danger/10 transition-colors cursor-pointer ${
              deletion.deleting
                ? "opacity-100"
                : "opacity-0 group-hover:opacity-100 focus-visible:opacity-100"
            }`}
            {...tooltip("Delete task", shortcutLabel("list.delete"))}
          >
            {deletion.deleting ? <SpinnerIcon size={16} /> : <TrashIcon />}
          </button>
        </div>
      </div>

      {/* Inline delete confirmation */}
      {confirmDelete && (
        <div className="motion-expand">
          <div
            className="mt-3 flex items-center justify-between gap-3 pt-3 pl-5 border-t border-border"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="min-w-0">
              <span className="text-xs text-text-secondary truncate">
                Delete{" "}
                <strong className="text-text-primary">
                  {task.linearIssueIdentifier || task.branchName}
                </strong>
                {task.members.length > 1
                  ? ` and its ${task.members.length} worktrees from disk?`
                  : " and remove from disk?"}
              </span>
              {vault.enabled && (
                <p className="text-[0.625rem] text-text-muted mt-0.5">
                  Notes are kept, moved to <span className="font-mono">_archive/</span>.
                </p>
              )}
            </div>
            <div className="flex gap-2 flex-shrink-0">
              <button
                onClick={handleDeleteCancel}
                className="px-3 py-1 text-xs rounded-md text-text-secondary hover:text-text-primary hover:bg-bg-hover border border-border transition-colors cursor-pointer"
              >
                Cancel
              </button>
              <button
                onClick={(event) => void handleDeleteConfirm(event)}
                className="px-3 py-1 text-xs rounded-md text-white bg-danger hover:bg-danger-hover transition-colors cursor-pointer"
              >
                Delete
              </button>
            </div>
          </div>
        </div>
      )}

      {deletion.outcome && deletion.outcome.kind !== "deleted" && (
        <div className="motion-expand">
          <div
            className="mt-3 pt-3 pl-5 border-t border-border"
            onClick={(e) => e.stopPropagation()}
          >
            <DeleteOutcomeView
              outcome={deletion.outcome}
              deleting={deletion.deleting}
              onRetry={(request) => void deleteTask(request)}
              onDismiss={deletion.dismiss}
              compact
            />
          </div>
        </div>
      )}
    </div>
  );
}, sameCardProps);

function MenuButton({
  onClick,
  children,
  label,
}: {
  onClick: () => void;
  children: React.ReactNode;
  label?: string;
}) {
  return (
    <button
      onClick={(e) => {
        e.stopPropagation();
        onClick();
      }}
      className="w-full flex items-center justify-between px-3 py-1.5 text-xs text-left text-text-secondary hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer"
    >
      <span>{children}</span>
      {label && <span className="text-text-muted font-mono text-[0.625rem]">{label}</span>}
    </button>
  );
}
