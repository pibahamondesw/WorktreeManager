import { useShortcutLabels } from "../../shortcuts/runtime";
import { MouseEvent, ReactNode, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  BranchIcon,
  ChevronLeftIcon,
  CloseIcon,
  SidebarIcon,
  SpinnerIcon,
  TokenUsageIcon,
} from "../ui/Icons";
import { GitStatus, IssueLinearInfo, Task } from "../../types";
import { SessionStatus } from "../../hooks/useTerminalSession";
import { taskTransitionName } from "../../services/taskTransition";
import { PullRequestLinks } from "../worktree/PullRequestLinks";
import { EditableTaskTitle } from "./EditableTaskTitle";
import { MiddleTruncate } from "../ui/MiddleTruncate";
import { linearIssueUrl } from "../../utils";
import { TokenUsageDialog, TokenUsageScope } from "../usage/TokenUsageDialog";
import { TokenUsageReader } from "../../services/tokenUsage";

interface TaskHeaderProps {
  task: Task;
  linearInfo?: IssueLinearInfo;
  linearOrgUrlKey?: string | null;
  gitStatus?: GitStatus;
  sessionStatus: SessionStatus;
  sidebarCollapsed: boolean;
  onExpandSidebar: () => void;
  onBack: () => void;
  onCloseEditor?: () => void;
  closingEditor?: boolean;
  surfaceSwitcher?: ReactNode;
  onRename?: (title: string) => Promise<unknown>;
  onRenameError?: (message: string) => void;
  usageReader?: TokenUsageReader;
  /** Present while a setup of the task waits for review. */
  onReviewSetup?: () => void;
  startButtons?: ReactNode;
}

const statusLabel: Record<SessionStatus["kind"], { text: string; dot: string }> = {
  connecting: { text: "connecting", dot: "bg-text-muted motion-pulse-steps" },
  running: { text: "running", dot: "bg-success" },
  exited: { text: "ended", dot: "bg-text-muted" },
};

function usageScopes(task: Task, reader: TokenUsageReader): TokenUsageScope[] {
  const issue = task.linearIssueIdentifier;
  const ownUsage = { label: "This task", load: () => reader.readTaskTokenUsage(task.id) };
  return issue
    ? [ownUsage, { label: issue, load: () => reader.readIssueTokenUsage(issue) }]
    : [ownUsage];
}

export function TaskHeader({
  task,
  linearInfo,
  linearOrgUrlKey,
  gitStatus,
  sessionStatus,
  sidebarCollapsed,
  onExpandSidebar,
  onBack,
  onCloseEditor,
  closingEditor,
  surfaceSwitcher,
  onRename,
  onRenameError,
  usageReader,
  onReviewSetup,
  startButtons,
}: TaskHeaderProps) {
  const [linkError, setLinkError] = useState<string | null>(null);
  const issueUrl = task.linearIssueIdentifier
    ? linearIssueUrl(task.linearIssueIdentifier, linearOrgUrlKey)
    : null;
  const openIssue = (event: MouseEvent<HTMLAnchorElement>) => {
    event.preventDefault();
    if (!issueUrl) return;
    setLinkError(null);
    openUrl(issueUrl).catch(() => setLinkError("Could not open Linear"));
  };
  const [showingUsage, setShowingUsage] = useState(false);
  const status = statusLabel[sessionStatus.kind];
  const prs = task.linearIssueId ? (linearInfo?.prs ?? []) : [];
  const label = useShortcutLabels();
  return (
    <>
      <div
        className="flex items-center gap-3 px-4 min-h-12 py-2 border-b border-border flex-shrink-0"
        style={{ viewTransitionName: taskTransitionName("shell") }}
        data-drag-region
      >
        {sidebarCollapsed && (
          <>
            <button
              type="button"
              onClick={onExpandSidebar}
              className="w-6 h-6 flex items-center justify-center flex-shrink-0 rounded-md text-text-muted hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer"
              title={`Expand sidebar (${label("app.sidebar")})`}
            >
              <SidebarIcon size={14} />
            </button>
            <span
              role="separator"
              aria-orientation="vertical"
              className="self-stretch -my-2 w-px bg-border"
            />
          </>
        )}
        <button
          type="button"
          onClick={onBack}
          aria-label={`Back to tasks (${label("native.back")})`}
          title={`Back to tasks (${label("native.back")})`}
          className="w-6 h-6 flex items-center justify-center flex-shrink-0 rounded-md text-text-muted hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer"
        >
          <ChevronLeftIcon size={14} />
        </button>
        <span
          role="img"
          aria-label={status.text}
          title={status.text}
          className={`w-1.5 h-1.5 rounded-full flex-shrink-0 ${status.dot}`}
        />
        {issueUrl && (
          <a
            href={issueUrl}
            title="Open Linear issue"
            onClick={openIssue}
            onAuxClick={(event) => {
              if (event.button === 1) openIssue(event);
            }}
            className="flex-shrink-0 whitespace-nowrap text-xs font-mono text-accent hover:text-accent-hover hover:underline cursor-pointer"
            style={{ viewTransitionName: taskTransitionName("identifier") }}
          >
            {task.linearIssueIdentifier}
          </a>
        )}
        {linkError && (
          <span
            role="alert"
            className="flex-shrink-0 whitespace-nowrap text-xs text-danger select-text"
          >
            {linkError}
          </span>
        )}
        <EditableTaskTitle
          title={task.linearIssueTitle ?? task.branchName}
          className="shrink-[100]"
          textClassName="text-sm font-semibold text-text-primary"
          titleStyle={{ viewTransitionName: taskTransitionName("title") }}
          onRename={onRename}
          onError={onRenameError}
        />
        <span
          className="grid grid-flow-col grid-cols-[auto_minmax(4rem,max-content)] auto-cols-max items-center gap-1 shrink-[100000] text-xs font-mono text-text-muted whitespace-nowrap"
          style={{ viewTransitionName: taskTransitionName("branch") }}
        >
          <BranchIcon className="flex-shrink-0" />
          <MiddleTruncate value={task.branchName} />
          {gitStatus && gitStatus.ahead > 0 && (
            <span className="text-success" title={`${gitStatus.ahead} ahead of main`}>
              ↑{gitStatus.ahead}
            </span>
          )}
          {gitStatus && gitStatus.behind > 0 && (
            <span className="text-warning" title={`${gitStatus.behind} behind main`}>
              ↓{gitStatus.behind}
            </span>
          )}
          {gitStatus?.dirty && (
            <span className="text-warning" title="Uncommitted changes">
              ●
            </span>
          )}
        </span>
        {prs.length > 0 && (
          <span
            className="flex items-center gap-1.5 text-xs min-w-0 shrink overflow-hidden whitespace-nowrap"
            style={{ viewTransitionName: taskTransitionName("prs") }}
          >
            <PullRequestLinks prs={prs} numbersOnly />
          </span>
        )}
        <span className="ml-auto flex items-center gap-1.5 text-xs text-text-muted flex-shrink-0 whitespace-nowrap">
          {onReviewSetup && (
            <button
              type="button"
              onClick={onReviewSetup}
              className="px-1.5 h-6 rounded-md text-accent hover:bg-bg-hover transition-colors cursor-pointer"
            >
              Review setup
            </button>
          )}
          {startButtons}
          {usageReader && (
            <button
              type="button"
              onClick={() => setShowingUsage(true)}
              aria-label="Token usage"
              title="Token usage"
              className="w-6 h-6 flex items-center justify-center rounded-md hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer"
            >
              <TokenUsageIcon size={14} />
            </button>
          )}
          {surfaceSwitcher}
          {onCloseEditor && (
            <button
              type="button"
              onClick={onCloseEditor}
              disabled={closingEditor}
              aria-label={closingEditor ? "Closing editor" : "Close editor"}
              title={closingEditor ? "Closing editor…" : "Close editor"}
              className="w-6 h-6 flex items-center justify-center rounded-md hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer disabled:opacity-50"
            >
              {closingEditor ? <SpinnerIcon size={12} /> : <CloseIcon size={12} />}
            </button>
          )}
        </span>
      </div>
      {usageReader && showingUsage && (
        <TokenUsageDialog
          scopes={usageScopes(task, usageReader)}
          onClose={() => setShowingUsage(false)}
        />
      )}
    </>
  );
}
