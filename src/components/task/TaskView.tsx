import { MouseEvent, useCallback, useState } from "react";
import { SetupControls, TaskSetupProgress } from "./TaskSetupProgress";
import { RepoStartButtons, RepoStartProgress, StartControls } from "./RepoStart";
import { TaskHeader } from "./TaskHeader";
import { TerminalPane } from "../terminal/TerminalPane";
import { ChatWorkspace } from "../chat/ChatWorkspace";
import { AgentSurfaceSwitcher } from "./AgentSurfaceSwitcher";
import { EmbeddedSurfacePane } from "../editor/EmbeddedSurfacePane";
import { embeddedSurfaces } from "../editor/embeddedSurfaces";
import { sessionRegistry } from "../../embedded/sessionTransports";
import { useShortcutActions } from "../../shortcuts/runtime";
import { useSetupReviewable } from "../../hooks/useSetupReviewable";
import { SessionStatus } from "../../hooks/useTerminalSession";
import { AgentId, GitStatus, IssueLinearInfo, Task, TaskSurface } from "../../types";
import { TokenUsageReader } from "../../services/tokenUsage";
import { AgentActivity } from "../../services/agentActivity";
import { QuoteTarget } from "../chat/chatQuotes";
import { TaskBrowserPanel } from "../browser/TaskBrowserPanel";
import { LinkBrowserContext } from "../browser/linkBrowserContext";
import { clickedWebLink } from "../browser/clickedWebLink";
import { closeTaskBrowser, openInTaskBrowser } from "../../services/taskBrowser";

interface TaskViewProps {
  task: Task;
  surface: TaskSurface;
  linearInfo?: IssueLinearInfo;
  linearOrgUrlKey?: string | null;
  gitStatus?: GitStatus;
  sidebarCollapsed: boolean;
  onExpandSidebar: () => void;
  onBack: () => void;
  onSwitchSurface: (surface: TaskSurface) => void;
  agentActivity?: AgentActivity;
  onRename?: (title: string) => Promise<unknown>;
  onRenameError?: (message: string) => void;
  onSnooze?: (until: string) => Promise<void>;
  setupControls?: SetupControls;
  onReviewSetup?: () => void;
  startControls?: StartControls;
  usageReader?: TokenUsageReader;
}

/** A task opened inside the app: compact header on top, the task's surface filling the rest. */
export function TaskView({
  task,
  surface,
  linearInfo,
  linearOrgUrlKey,
  gitStatus,
  sidebarCollapsed,
  onExpandSidebar,
  onBack,
  onSwitchSurface,
  agentActivity,
  onRename,
  onRenameError,
  onSnooze,
  setupControls,
  onReviewSetup,
  startControls,
  usageReader,
}: TaskViewProps) {
  const setupReviewable = useSetupReviewable(task);
  const [switching, setSwitching] = useState(false);
  const [sessionStatus, setSessionStatus] = useState<SessionStatus>({ kind: "connecting" });
  const [closeError, setCloseError] = useState<string | null>(null);
  const [startError, setStartError] = useState<string | null>(null);
  const [closing, setClosing] = useState(false);
  const [quoteTarget, setQuoteTarget] = useState<QuoteTarget | null>(null);
  const offerQuoteTarget = useCallback(
    (take: QuoteTarget | null) => setQuoteTarget(() => take),
    []
  );

  const browse = useCallback((url: string) => openInTaskBrowser(task.id, url), [task.id]);
  /** Links no component handles, such as those in diagrams, would load over the whole app. */
  const browseUnhandledLink = (event: MouseEvent) => {
    const url = event.defaultPrevented ? null : clickedWebLink(event.target);
    if (!url) return;
    event.preventDefault();
    browse(url);
  };

  const stopSurface = () => sessionRegistry.stop(task.id, surface);

  /** Chat and terminal are exclusive: stop the running one before the other takes over. */
  const switchSurface = async (to: TaskSurface) => {
    setSwitching(true);
    setCloseError(null);
    try {
      await stopSurface();
      onSwitchSurface(to);
    } catch (error) {
      setCloseError(String(error));
    } finally {
      setSwitching(false);
    }
  };

  /** The active chat tab runs another agent; its session already switched, so nothing stops. */
  const followChatAgent = useCallback(
    (agent: AgentId) => onSwitchSurface({ kind: "chat", agent }),
    [onSwitchSurface]
  );

  const closeEditor = async () => {
    setClosing(true);
    setCloseError(null);
    try {
      await stopSurface();
      await startControls?.stopAll(task.id);
      closeTaskBrowser(task.id);
      onBack();
    } catch (error) {
      setCloseError(String(error));
    } finally {
      setClosing(false);
    }
  };

  useShortcutActions({
    "native.back": { handler: onBack, inTextFields: true },
    "task.close": { handler: onBack },
  });

  return (
    <div
      className="flex-1 flex flex-col min-h-0 min-w-0"
      data-shortcut-context="task"
      onClick={browseUnhandledLink}
      data-attention={agentActivity?.state === "waiting" ? "" : undefined}
    >
      <TaskHeader
        task={task}
        linearInfo={linearInfo}
        linearOrgUrlKey={linearOrgUrlKey}
        gitStatus={gitStatus}
        sessionStatus={sessionStatus}
        sidebarCollapsed={sidebarCollapsed}
        onExpandSidebar={onExpandSidebar}
        onBack={onBack}
        onCloseEditor={surface.kind !== "external" ? () => void closeEditor() : undefined}
        closingEditor={closing}
        onRename={onRename}
        onRenameError={onRenameError}
        usageReader={usageReader}
        onReviewSetup={setupReviewable ? onReviewSetup : undefined}
        startButtons={
          startControls && (
            <RepoStartButtons
              taskId={task.id}
              repoCount={task.members.length}
              controls={startControls}
              onError={setStartError}
            />
          )
        }
        surfaceSwitcher={
          <AgentSurfaceSwitcher
            surface={surface}
            disabled={switching}
            onChange={(to) => void switchSurface(to)}
          />
        }
      />
      <TaskSetupProgress
        taskId={task.id}
        controls={setupControls}
        onQuote={quoteTarget ?? undefined}
      />
      {startControls && (
        <RepoStartProgress
          taskId={task.id}
          controls={startControls}
          onQuote={quoteTarget ?? undefined}
        />
      )}
      {startError && (
        <p role="alert" className="px-4 py-2 text-sm text-danger select-text">
          {startError}
        </p>
      )}
      {closeError && (
        <p role="alert" className="px-4 py-2 text-sm text-danger">
          {closeError}
        </p>
      )}
      <div className="flex-1 min-h-0 flex">
        <div className="flex-1 min-w-0 flex flex-col">
          <LinkBrowserContext.Provider value={browse}>
            <TaskSurfaceView
              task={task}
              surface={surface}
              closing={closing}
              onStatusChange={setSessionStatus}
              onChatAgentChange={followChatAgent}
              onSnooze={onSnooze}
              onQuoteTarget={offerQuoteTarget}
            />
          </LinkBrowserContext.Provider>
        </div>
        <TaskBrowserPanel key={task.id} taskId={task.id} />
      </div>
    </div>
  );
}

function TaskSurfaceView({
  task,
  surface,
  closing,
  onStatusChange,
  onChatAgentChange,
  onSnooze,
  onQuoteTarget,
}: {
  task: Task;
  surface: TaskSurface;
  closing: boolean;
  onStatusChange: (status: SessionStatus) => void;
  onChatAgentChange: (agent: AgentId) => void;
  onSnooze?: TaskViewProps["onSnooze"];
  onQuoteTarget: (take: QuoteTarget | null) => void;
}) {
  switch (surface.kind) {
    case "editor":
      return (
        <EmbeddedSurfacePane
          key={surface.kind}
          surface={embeddedSurfaces[surface.kind]}
          workspaceId={task.workspaceId}
          taskId={task.id}
          folders={task.members.map((member) => member.path)}
          closing={closing}
          onStatusChange={onStatusChange}
        />
      );
    case "terminal":
      return (
        <TerminalPane
          taskId={task.id}
          agent={surface.agent}
          folders={task.members.map((m) => m.path)}
          branchName={task.branchName}
          onStatusChange={onStatusChange}
        />
      );
    case "chat":
      return (
        <ChatWorkspace
          key={task.id}
          taskId={task.id}
          agent={surface.agent}
          folders={task.members.map((m) => m.path)}
          onStatusChange={onStatusChange}
          onAgentChange={onChatAgentChange}
          onSnooze={onSnooze}
          onQuoteTarget={onQuoteTarget}
        />
      );
    default:
      return (
        <div className="flex-1 flex items-center justify-center text-sm text-text-muted">
          This task opens in an external editor.
        </div>
      );
  }
}
