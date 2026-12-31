import { TokenUsageReader } from "../../services/tokenUsage";
import { ProjectFilter } from "../ui/ProjectFilter";
import { Button } from "../ui/Button";
import { EmptyState } from "../ui/EmptyState";
import { ListMotion } from "../ui/ListMotion";
import { CollapsibleSectionHeader } from "../ui/CollapsibleSectionHeader";
import { CollapsibleSection, TaskSection, taskSection } from "../../utils";
import { useNow } from "../../hooks/useNow";
import { useAutoShelve } from "../../hooks/useAutoShelve";
import { useAutoDeleteFinished } from "../../hooks/useAutoDeleteFinished";
import { AutoShelveSettings, restoreTaskShelf } from "../../services/taskShelf";
import { restorePinnedPlace, restoreTaskPin } from "../../services/taskPins";
import { snoozeDateLabel } from "../../services/snooze";
import { AUTO_DELETE_OPTIONS, AutoDeleteSettings } from "../../services/finishedCleanup";
import { matchesProject, NO_PROJECT, projectName } from "../../search/projects";
import {
  ReactNode,
  SetStateAction,
  useCallback,
  useState,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
} from "react";
import { useChangeCount } from "../../hooks/useChangeCount";
import { focusIsInPanel } from "../../hooks/useLayer";
import { useMouseReorder } from "../../hooks/useMouseReorder";
import { LinearProvider } from "../../contexts/LinearContext";
import { WorkspaceTasksContext } from "../../contexts/useWorkspaceTasks";
import { useEphemeralToast } from "../../hooks/useEphemeralToast";
import { useRevealRing } from "../../hooks/useRevealRing";
import { useProgressiveRows } from "../../hooks/useProgressiveRows";
import { useRecoverSkippedRows } from "../../hooks/useRecoverSkippedRows";
import { useWorktreeListKeyboardShortcuts } from "../../hooks/useWorktreeListKeyboardShortcuts";
import { useWorktreeData } from "../../hooks/useWorktreeData";
import { usePreparingTasks } from "../../hooks/usePreparingTasks";
import { useShowAutomationTasks } from "../../hooks/useShowAutomationTasks";
import { taskLinearStore } from "../../services/taskLinear";
import { WorktreeCard, TaskCardActions } from "./WorktreeCard";
import { cardScrollDelta } from "./cardScroll";
import { WorktreeCardSkeleton } from "./WorktreeCardSkeleton";
import { WorktreeEmptyWorktrees, WorktreeNoRepoPlaceholder } from "./WorktreeListEmptyStates";
import { HistoryLocation, WorktreeListHeader } from "./WorktreeListHeader";
import { NavigationDirection, NavigationEntry } from "../../navigation/history";
import { WorktreeListKeyboardHints } from "./WorktreeListKeyboardHints";
import { WorktreeListToast } from "./WorktreeListToast";
import { DepartingCard } from "./DepartingCard";
import { LinkIssueModal } from "./LinkIssueModal";
import { SnoozeTaskModal } from "./SnoozeTaskModal";
import { NewWorktreeModal } from "./NewWorktreeModal";
import {
  LinearIssue,
  PullRequestInfo,
  Task,
  TaskSurface,
  VaultConfig,
  Workspace,
  EditorApp,
  GitStatus,
} from "../../types";
import { NewIssueInput } from "../../services/linear";
import { TaskView } from "../task/TaskView";
import { TaskEditorContext } from "../chat/markdownPreviewContext";
import type { SetupControls } from "../task/TaskSetupProgress";
import type { StartControls } from "../task/RepoStart";
import { ReviewSetupModal } from "../task/ReviewSetupModal";
import { OpenedTask, OpenTaskOptions } from "../../hooks/useOpenTask";
import {
  CreateTaskInput,
  DeleteOptions,
  OperationResult,
  TaskReady,
} from "../../services/operations";
import { TerminalStatus } from "../../services/terminal";
import { AgentActivities, awaitsYou, needsAction } from "../../services/agentActivity";

export interface TaskActions {
  create: (
    input: CreateTaskInput,
    progress?: (message: string) => void,
    onReady?: TaskReady
  ) => Promise<OperationResult<Task>>;
  delete: (taskId: string, options: DeleteOptions) => Promise<OperationResult<{ id: string }>>;
  setPinned: (id: string, pinned: boolean) => Promise<void>;
  setShelved: (id: string, shelved: boolean) => Promise<void>;
  snooze: (id: string, until: string | null) => Promise<void>;
  setAutoShelve: (id: string, enabled: boolean) => Promise<void>;
  shelveTasks: (ids: string[]) => Promise<void>;
  reorderPinned: (id: string, targetId: string) => Promise<void>;
  createIssue: (workspaceId: string, input: NewIssueInput) => Promise<LinearIssue>;
  linkIssue: (taskId: string, issue: string) => Promise<Task>;
  rename: (taskId: string, title: string) => Promise<Task>;
  markPrReady?: (taskId: string, pr: PullRequestInfo) => Promise<void>;
}

export interface ListNavigation {
  canGoBack: boolean;
  canGoForward: boolean;
  goBack: () => void;
  goForward: () => void;
  locationsToward: (direction: NavigationDirection) => HistoryLocation[];
  goToLocation: (index: number, entry: NavigationEntry) => void;
  openRecentlyViewed: () => void;
  sidebarCollapsed: boolean;
  expandSidebar: () => void;
  openSearch: () => void;
}

interface WorktreeListProps {
  tasks: Task[];
  agentSessions?: Record<string, TerminalStatus>;
  agentActivities?: AgentActivities;
  workspace: Workspace | undefined;
  vault: VaultConfig;
  taskActions: TaskActions;
  setupControls?: SetupControls;
  startControls?: StartControls;
  usageReader?: TokenUsageReader;
  editorApp: EditorApp;
  onEditorChange: (editor: EditorApp) => void;
  workspaceSwitching: boolean;
  onWorkspaceReady: (workspaceId?: string) => void;
  searchOpen: boolean;
  /** Task picked in the quick search: select it once this workspace's tasks are in. */
  revealTaskId: string | null;
  onRevealHandled: () => void;
  /** A task was opened in the editor (card, Enter, or just created): record the visit. */
  openedTask: OpenedTask | null;
  onOpenTask: (task: Task, options?: OpenTaskOptions) => Promise<boolean>;
  onCloseTask: () => void;
  onSwitchSurface: (taskId: string, surface: TaskSurface) => void;
  navigation: ListNavigation;
  autoShelve: AutoShelveSettings;
  autoDeleteFinished: AutoDeleteSettings;
  /** Palette asking this list to open the new-task modal. */
  requestNewTask?: boolean;
  onRequestNewTaskHandled?: () => void;
  /** Changes when another task is opened over the list's dialogs, which then close. */
  dialogDismissals?: number;
  onShowShortcuts?: () => void;
}

/** Collapse the per-member git statuses of a task into one summary for its card. */
function aggregateTaskStatus(
  task: Task,
  gitStatuses: Record<string, GitStatus>
): GitStatus | undefined {
  const statuses = task.members.map((m) => gitStatuses[m.path]).filter((s): s is GitStatus => !!s);
  if (statuses.length === 0) return undefined;
  return {
    ahead: Math.max(...statuses.map((s) => s.ahead)),
    behind: Math.max(...statuses.map((s) => s.behind)),
    dirty: statuses.some((s) => s.dirty),
    // Oldest commit across the task's worktrees drives the staleness indicator.
    last_commit_epoch: Math.min(...statuses.map((s) => s.last_commit_epoch).filter((e) => e > 0)),
  };
}

const CARD_GAP = 12;

interface ExitingTask {
  task: Task;
  index: number;
  phase: "deleting" | "departing";
}

type Exits = ReadonlyMap<string, ExitingTask>;

function withExits(tasks: Task[], exits: Exits) {
  const rows = tasks
    .filter((task) => exits.get(task.id)?.phase !== "departing")
    .map((task) => ({ task, exit: exits.get(task.id) }));
  const listed = new Set(rows.map((row) => row.task.id));
  const vanished = [...exits.values()]
    .filter((exit) => !listed.has(exit.task.id))
    .sort((a, b) => a.index - b.index);
  for (const exit of vanished)
    rows.splice(Math.min(exit.index, rows.length), 0, { task: exit.task, exit });
  return rows;
}

function exitsIn(exits: Exits, workspaceId: string | undefined): Exits {
  return new Map([...exits].filter(([, exit]) => exit.task.workspaceId === workspaceId));
}

function withExit(exits: Exits, id: string, exit: ExitingTask | undefined): Exits {
  const next = new Map(exits);
  if (exit) next.set(id, exit);
  else next.delete(id);
  return next;
}

function ProgressiveRows<T>({ rows, children }: { rows: T[]; children: (row: T) => ReactNode }) {
  return useProgressiveRows(rows).map(children);
}

const SELECTED_CARD_SCROLL_ATTEMPTS = 60;

/** Its box is not where it will end up while `ListMotion` moves its row. */
const isMoving = (card: HTMLElement) =>
  !!card.closest("[data-motion-row]")?.getAnimations?.().length;

function SectionCount({ count }: { count: number }) {
  const changes = useChangeCount(count);
  return (
    <span
      key={changes}
      className={`inline-block text-xs font-normal text-text-muted ${changes > 0 ? "motion-count" : ""}`}
    >
      {count}
    </span>
  );
}

function listedTasks(tasks: Task[], showAutomationTasks: boolean) {
  return showAutomationTasks ? tasks : tasks.filter((task) => !task.automationId);
}

const COLLAPSIBLE_SECTIONS: { id: CollapsibleSection; label: string }[] = [
  { id: "snoozed", label: "Snoozed" },
  { id: "finished", label: "Finished" },
];

function noTasksTitle(tasks: Task[], project: string) {
  if (!project) return "No tasks to show";
  if (project === NO_PROJECT) return "No tasks without a project";
  return `No tasks in ${projectName(tasks, project) ?? "this project"}`;
}

const sectionRowKey = (section: CollapsibleSection) => `section:${section}`;

const SNOOZE_REFRESH_MS = 60_000;

/** Tasks keyboard navigation walks: active ones, then those of each expanded section. */
function navigableTasks(tasks: Task[], expanded: ReadonlySet<CollapsibleSection>, now: number) {
  const sections: TaskSection[] = [
    "active",
    ...COLLAPSIBLE_SECTIONS.map((section) => section.id).filter((id) => expanded.has(id)),
  ];
  return sections.flatMap((section) => tasks.filter((task) => taskSection(task, now) === section));
}

function withSectionOf(
  expanded: ReadonlySet<CollapsibleSection>,
  task: Task,
  now: number
): ReadonlySet<CollapsibleSection> {
  const section = taskSection(task, now);
  return section === "active" || expanded.has(section) ? expanded : new Set([...expanded, section]);
}

export function WorktreeList({
  tasks: allTasks,
  agentSessions = {},
  agentActivities = {},
  workspace,
  vault,
  taskActions,
  setupControls,
  startControls,
  usageReader,
  editorApp,
  onEditorChange,
  workspaceSwitching,
  onWorkspaceReady,
  searchOpen,
  navigation,
  revealTaskId,
  onRevealHandled,
  openedTask,
  onOpenTask,
  onCloseTask,
  onSwitchSurface,
  requestNewTask,
  onRequestNewTaskHandled,
  dialogDismissals,
  autoShelve,
  autoDeleteFinished,
  onShowShortcuts = () => undefined,
}: WorktreeListProps) {
  const {
    create: onTaskCreated,
    delete: onTaskDeleted,
    setPinned: onTaskPinned,
    setShelved: onTaskShelved,
    snooze: onTaskSnoozed,
    setAutoShelve: onTaskAutoShelveChanged,
    shelveTasks: onShelveFinishedTasks,
    reorderPinned: onPinnedTasksReordered,
    linkIssue: onTaskIssueLinked,
    rename: onTaskRenamed,
    markPrReady: onPrReady,
  } = taskActions;
  const {
    canGoBack,
    canGoForward,
    goBack: onGoBack,
    goForward: onGoForward,
    locationsToward,
    goToLocation: onGoToLocation,
    openRecentlyViewed: onOpenRecentlyViewed,
    sidebarCollapsed,
    expandSidebar: onExpandSidebar,
    openSearch: onOpenSearch,
  } = navigation;
  const [projectFilter, setProjectFilter] = useState({ workspaceId: workspace?.id, value: "" });
  const project = projectFilter.workspaceId === workspace?.id ? projectFilter.value : "";
  const {
    show: showAutomationTasks,
    reveal: revealAutomationTasks,
    choose: chooseShowAutomationTasks,
  } = useShowAutomationTasks();
  const automationTaskCount = allTasks.filter((task) => task.automationId).length;
  const revealing = !!revealTaskId && allTasks.some((task) => task.id === revealTaskId);
  const now = useNow(SNOOZE_REFRESH_MS);
  const [expandedSections, setExpandedSections] = useState<ReadonlySet<CollapsibleSection>>(
    new Set()
  );
  const shownTasks = useMemo(
    () =>
      revealing
        ? allTasks
        : listedTasks(allTasks, showAutomationTasks).filter((task) =>
            matchesProject(task, project)
          ),
    [allTasks, project, revealing, showAutomationTasks]
  );
  const tasks = useMemo(
    () => navigableTasks(shownTasks, expandedSections, now),
    [shownTasks, expandedSections, now]
  );
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const selectedIndex = tasks.findIndex((task) => task.id === selectedTaskId);
  if (selectedTaskId !== null && selectedIndex === -1) setSelectedTaskId(null);
  const setSelectedIndex = (index: SetStateAction<number>) => {
    const next = typeof index === "function" ? index(selectedIndex) : index;
    setSelectedTaskId(tasks[next]?.id ?? null);
  };
  const sectionCount = (section: TaskSection) =>
    shownTasks.filter((task) => taskSection(task, now) === section).length;
  const toggleSection = (section: CollapsibleSection) => {
    setExpandedSections((expanded) => {
      const next = new Set(expanded);
      if (!next.delete(section)) next.add(section);
      return next;
    });
    setSelectedTaskId(null);
    setDeleteRequested(false);
  };
  const changeShowAutomationTasks = (show: boolean) => {
    chooseShowAutomationTasks(show);
    setSelectedTaskId(null);
    setDeleteRequested(false);
  };
  const changeProject = (value: string) => {
    setProjectFilter({ workspaceId: workspace?.id, value });
    setSelectedTaskId(null);
    setDeleteRequested(false);
  };
  const [linkTaskId, setLinkTaskId] = useState<string | null>(null);
  const linkTask = shownTasks.find((task) => task.id === linkTaskId && !task.linearIssueId);
  const [snoozeTaskId, setSnoozeTaskId] = useState<string | null>(null);
  const snoozeTask = shownTasks.find((task) => task.id === snoozeTaskId);
  const [setupReview, setSetupReview] = useState<{ taskId: string; error?: string } | null>(null);
  const reviewSetup = (taskId: string) => {
    setSetupReview({ taskId });
    setupControls
      ?.restore(taskId)
      .catch((error) =>
        setSetupReview((current) =>
          current?.taskId === taskId
            ? { taskId, error: error instanceof Error ? error.message : String(error) }
            : current
        )
      );
  };
  const [showNew, setShowNew] = useState(false);
  const [deleteRequested, setDeleteRequested] = useState(false);
  const [revealNonce, setRevealNonce] = useState(0);
  const [allExits, setExits] = useState<Exits>(new Map());
  const exits = useMemo(() => exitsIn(allExits, workspace?.id), [allExits, workspace?.id]);
  const linearOrgUrlKey = workspace?.linearOrgUrlKey ?? null;
  const workspaceTasks = useMemo(
    () => ({ tasks: allTasks, linearOrgUrlKey }),
    [allTasks, linearOrgUrlKey]
  );
  const finishDeparture = useCallback(
    (taskId: string) => setExits((current) => withExit(current, taskId, undefined)),
    []
  );
  const { toast, showToast, showUndoToast } = useEphemeralToast();
  const { ring, ringTask, clearRing } = useRevealRing();
  const reorder = useMouseReorder((source, target) => {
    void onPinnedTasksReordered(source, target)
      .then(() => {
        setSelectedTaskId(null);
        offerUndo("Pinned tasks reordered", () =>
          restorePinnedPlace(source, target, allTasks, taskActions)
        );
      })
      .catch((error) => showToast(String(error)));
  });
  const listRef = useRef<HTMLDivElement>(null);

  const { linearInfo, gitStatuses, refreshing, handleRefresh } = useWorktreeData(
    allTasks,
    workspace,
    onWorkspaceReady
  );

  useAutoShelve({
    tasks: allTasks,
    linearInfo,
    gitStatuses,
    settings: autoShelve,
    now,
    shelveTasks: onShelveFinishedTasks,
  });

  useAutoDeleteFinished({
    tasks: allTasks,
    gitStatuses,
    settings: autoDeleteFinished,
    now,
    openTaskId: openedTask?.taskId ?? null,
    deleteTask: (id) => latest.current.deleteTask(id, AUTO_DELETE_OPTIONS),
  });

  useEffect(() => {
    if (!requestNewTask) return;
    setShowNew(true);
    onRequestNewTaskHandled?.();
  }, [requestNewTask, onRequestNewTaskHandled]);

  useEffect(() => {
    if (!dialogDismissals) return;
    setShowNew(false);
    setDeleteRequested(false);
    setLinkTaskId(null);
    setSnoozeTaskId(null);
    setSetupReview(null);
  }, [dialogDismissals]);

  useEffect(() => {
    setSelectedTaskId(null);
  }, [workspace?.id]);

  // Declared after the reset above so a reveal wins when a workspace switch lands in the
  // same commit: the task may only appear in `tasks` after that switch.
  useEffect(() => {
    if (!revealTaskId) return;
    const task = shownTasks.find((t) => t.id === revealTaskId);
    if (!task) return;
    const expanded = withSectionOf(expandedSections, task, now);
    setProjectFilter({ workspaceId: workspace?.id, value: "" });
    if (task.automationId) revealAutomationTasks();
    setExpandedSections(expanded);
    setSelectedTaskId(task.id);
    setRevealNonce((n) => n + 1);
    if (!openedTask) ringTask(revealTaskId);
    onRevealHandled();
  }, [
    revealTaskId,
    shownTasks,
    expandedSections,
    now,
    revealAutomationTasks,
    onRevealHandled,
    openedTask,
    ringTask,
    workspace?.id,
  ]);

  // The card may not be mounted yet when a reveal lands mid workspace switch (skeletons are
  // rendered instead). Retries on a timer rather than rAF, which is throttled to nothing while
  // the window sits behind a just-opened editor. Off-screen rows above it take their real height
  // once scrolled near, which can push it out of view again, so it re-checks after each scroll.
  const lastFocusedTaskId = useRef<string | null>(null);
  useEffect(() => {
    if (selectedIndex < 0) return;
    let attempts = 0;
    const focusSelectedCard = () => {
      const container = listRef.current;
      const selectionLeavesCard =
        lastFocusedTaskId.current !== selectedTaskId &&
        !!container?.contains(document.activeElement);
      if (focusIsInPanel() && !selectionLeavesCard) return;
      const card = container?.querySelector<HTMLElement>('[data-selected="true"]');
      if (!container || !card) {
        if (attempts++ < SELECTED_CARD_SCROLL_ATTEMPTS) timer = setTimeout(focusSelectedCard, 32);
        return;
      }
      if (isMoving(card) && attempts++ < SELECTED_CARD_SCROLL_ATTEMPTS) {
        timer = setTimeout(focusSelectedCard, 32);
        return;
      }
      const delta = cardScrollDelta(
        container.getBoundingClientRect(),
        card.getBoundingClientRect()
      );
      container.scrollTop += delta;
      card.focus({ preventScroll: true });
      lastFocusedTaskId.current = selectedTaskId;
      if (delta !== 0 && attempts++ < SELECTED_CARD_SCROLL_ATTEMPTS)
        timer = setTimeout(focusSelectedCard, 32);
    };
    let timer = setTimeout(focusSelectedCard, 0);
    return () => clearTimeout(timer);
  }, [selectedIndex, selectedTaskId, revealNonce, tasks, workspaceSwitching]);

  const selectableTask = selectedIndex >= 0 ? tasks[selectedIndex] : null;
  const selectedTask = selectableTask && !exits.has(selectableTask.id) ? selectableTask : null;

  const deleteTask: typeof onTaskDeleted = async (id, options) => {
    const index = tasks.findIndex((task) => task.id === id);
    if (index !== -1)
      setExits((current) =>
        withExit(current, id, { task: tasks[index], index, phase: "deleting" })
      );
    try {
      const result = await onTaskDeleted(id, options);
      setExits((current) => {
        const exit = current.get(id);
        return exit ? withExit(current, id, { ...exit, phase: "departing" }) : current;
      });
      return result;
    } catch (error) {
      setExits((current) => withExit(current, id, undefined));
      const task = tasks[index];
      if (task && latest.current.workspaceId !== task.workspaceId)
        latest.current.showToast(
          `Could not delete "${task.linearIssueTitle ?? task.branchName}". Open its workspace to review.`
        );
      throw error;
    }
  };

  const openTask = openedTask ? (allTasks.find((t) => t.id === openedTask.taskId) ?? null) : null;

  const handleCloseTask = () => {
    if (openTask) {
      const expanded = withSectionOf(expandedSections, openTask, now);
      setProjectFilter({ workspaceId: workspace?.id, value: "" });
      if (openTask.automationId) revealAutomationTasks();
      setExpandedSections(expanded);
      setSelectedTaskId(openTask.id);
      setRevealNonce((n) => n + 1);
    }
    onCloseTask();
  };

  useWorktreeListKeyboardShortcuts({
    workspace,
    vault,
    tasks,
    selectedTask,
    showNew,
    searchOpen: searchOpen || !!linkTask || !!setupReview,
    setShowNew,
    setSelectedIndex,
    jumpToIndex: (index) => {
      setSelectedIndex(index);
      ringTask(tasks[index].id);
    },
    setDeleteRequested,
    handleRefresh: () => void handleRefresh(),
    showToast,
    onOpenTask,
    taskOpen: openTask !== null,
  });

  const offerUndo = (message: string, undo: () => Promise<void>) =>
    showUndoToast(message, () => {
      undo().catch((error) => showToast(String(error)));
    });

  const offerShelfUndo = (task: Task, message: string) =>
    offerUndo(message, () => restoreTaskShelf(task, taskActions, Date.now()));

  const togglePinned = async (task: Task) => {
    const pinning = task.pinOrder === undefined;
    await onTaskPinned(task.id, pinning);
    offerUndo(pinning ? "Pinned" : "Unpinned", () => restoreTaskPin(task, allTasks, taskActions));
  };

  const toggleShelved = async (task: Task) => {
    const shelving = task.shelvedAt === undefined;
    await onTaskShelved(task.id, shelving);
    offerShelfUndo(task, shelving ? "Moved to Finished" : "Moved to active");
  };

  const snoozeTaskUntil = async (task: Task, until: string | null) => {
    await onTaskSnoozed(task.id, until);
    offerShelfUndo(task, until === null ? "Unsnoozed" : `Snoozed until ${snoozeDateLabel(until)}`);
  };

  const latest = useRef({
    deleteTask,
    togglePinned,
    toggleShelved,
    snoozeTaskUntil,
    onTaskAutoShelveChanged,
    onTaskRenamed,
    onPrReady,
    onOpenTask,
    reviewSetup,
    showToast,
    workspaceId: workspace?.id,
  });
  useLayoutEffect(() => {
    latest.current = {
      deleteTask,
      togglePinned,
      toggleShelved,
      snoozeTaskUntil,
      onTaskAutoShelveChanged,
      onTaskRenamed,
      onPrReady,
      onOpenTask,
      reviewSetup,
      showToast,
      workspaceId: workspace?.id,
    };
  });
  const hasPrReady = !!onPrReady;
  const cardActions = useMemo<TaskCardActions>(
    () => ({
      open: (task) =>
        void latest.current.onOpenTask(task, {
          onMessage: latest.current.showToast,
          onError: latest.current.showToast,
        }),
      delete: (id, options) => latest.current.deleteTask(id, options),
      togglePin: (task) => {
        void latest.current
          .togglePinned(task)
          .then(() => setSelectedTaskId(null))
          .catch((error) => latest.current.showToast(String(error)));
      },
      toggleShelved: (task) => {
        void latest.current
          .toggleShelved(task)
          .then(() => setSelectedTaskId(null))
          .catch((error) => latest.current.showToast(String(error)));
      },
      snooze: (task, until) => {
        void latest.current
          .snoozeTaskUntil(task, until)
          .then(() => setSelectedTaskId(null))
          .catch((error) => latest.current.showToast(String(error)));
      },
      pickSnoozeDate: (task) => setSnoozeTaskId(task.id),
      toggleAutoShelve: (task) => {
        void latest.current
          .onTaskAutoShelveChanged(task.id, task.autoShelve === false)
          .catch((error) => latest.current.showToast(String(error)));
      },
      linkIssue: setLinkTaskId,
      reviewSetup: (id) => latest.current.reviewSetup(id),
      rename: (id, title) => latest.current.onTaskRenamed(id, title),
      markPrReady: hasPrReady ? (id, pr) => latest.current.onPrReady!(id, pr) : undefined,
      toast: (message) => latest.current.showToast(message),
      reportError: (message) => latest.current.showToast(message),
      deleteRequestHandled: () => setDeleteRequested(false),
    }),
    [hasPrReady]
  );

  const rows = withExits(tasks, exits);
  const preparingTasks = usePreparingTasks();
  const anyAwaitsYou = tasks.some((task) =>
    awaitsYou(agentActivities[task.id], agentSessions[task.id])
  );
  useRecoverSkippedRows(listRef, rows.map((row) => row.task.id).join());

  if (!workspace) return <WorktreeNoRepoPlaceholder />;

  const renderCard = (task: Task, i: number) => (
    <WorktreeCard
      task={task}
      workspace={workspace}
      vault={vault}
      actions={cardActions}
      linearInfo={task.linearIssueId ? linearInfo[task.linearIssueId] : undefined}
      gitStatus={aggregateTaskStatus(task, gitStatuses)}
      selected={i >= 0 && i === selectedIndex}
      index={i}
      sessionStatus={agentSessions[task.id]}
      agentActivity={agentActivities[task.id]}
      preparing={preparingTasks.has(task.id)}
      recede={anyAwaitsYou && !needsAction(agentActivities[task.id], agentSessions[task.id])}
      repoSlugs={taskLinearStore.repoSlugs(task.members)}
      requestDelete={i >= 0 && i === selectedIndex && deleteRequested}
      snoozed={taskSection(task, now) === "snoozed"}
    />
  );

  const rowsIn = (section: TaskSection) =>
    rows.filter((row) => taskSection(row.task, now) === section);

  const renderRow = ({ task, exit }: (typeof rows)[number]) =>
    exit?.phase === "departing" ? (
      <DepartingCard key={task.id} gap={CARD_GAP} taskId={task.id} onDeparted={finishDeparture}>
        {renderCard(task, -1)}
      </DepartingCard>
    ) : (
      <div
        key={task.id}
        data-motion-row={task.id}
        {...reorder.itemProps(
          task.id,
          task.pinOrder !== undefined && taskSection(task, now) === "active" && !exit
        )}
        inert={!!exit}
        className={`offscreen-lazy [contain-intrinsic-size:auto_7rem] relative transition-opacity ${
          exit ? "opacity-50 saturate-50" : ""
        } ${
          reorder.over === task.id && reorder.dragging !== task.id
            ? "rounded-xl outline outline-2 outline-accent"
            : ""
        } ${reorder.dragging === task.id ? "opacity-50" : ""}`}
      >
        {ring?.taskId === task.id && (
          <span
            key={ring.nonce}
            data-testid="reveal-ring"
            data-overflows-row
            aria-hidden="true"
            className="motion-reveal-ring rounded-xl z-10"
            onAnimationEnd={clearRing}
          />
        )}
        {renderCard(task, tasks.indexOf(task))}
      </div>
    );

  const sectionShown = (id: CollapsibleSection) => sectionCount(id) > 0 || rowsIn(id).length > 0;
  const motionRows = [
    ...rowsIn("active").map((row) => row.task.id),
    ...COLLAPSIBLE_SECTIONS.filter(({ id }) => sectionShown(id)).flatMap(({ id }) => [
      sectionRowKey(id),
      ...rowsIn(id).map((row) => row.task.id),
    ]),
  ];
  const listScope = [workspace.id, project, showAutomationTasks, ...expandedSections].join();

  const taskOpen = openTask !== null && openedTask !== null;

  return (
    <LinearProvider apiKey={workspace.linearApiKey ?? null}>
      <div className="flex-1 flex flex-col min-h-0 min-w-0 relative">
        {openTask && openedTask && (
          <WorkspaceTasksContext.Provider value={workspaceTasks}>
            <TaskEditorContext.Provider value={editorApp}>
              <TaskView
                key={openTask.id}
                task={openTask}
                surface={openedTask.surface}
                linearInfo={openTask.linearIssueId ? linearInfo[openTask.linearIssueId] : undefined}
                linearOrgUrlKey={workspace.linearOrgUrlKey}
                gitStatus={aggregateTaskStatus(openTask, gitStatuses)}
                sidebarCollapsed={sidebarCollapsed}
                onExpandSidebar={onExpandSidebar}
                onBack={handleCloseTask}
                onSwitchSurface={(surface) => onSwitchSurface(openTask.id, surface)}
                agentActivity={agentActivities[openTask.id]}
                onRename={
                  openTask.linearIssueId ? (title) => onTaskRenamed(openTask.id, title) : undefined
                }
                onRenameError={showToast}
                onSnooze={(until) => snoozeTaskUntil(openTask, until)}
                setupControls={setupControls}
                startControls={startControls}
                onReviewSetup={() => reviewSetup(openTask.id)}
                usageReader={usageReader}
              />
            </TaskEditorContext.Provider>
          </WorkspaceTasksContext.Provider>
        )}
        {/* The grid stays mounted while a task is open so returning is instant (no re-probing of
            editors, no card remounts). */}
        <div className="contents" hidden={taskOpen}>
          <WorktreeListHeader
            workspaceName={workspace.name}
            taskCount={sectionCount("active")}
            repoCount={workspace.repos.length}
            projectFilter={
              allTasks.length > 0 && (
                <>
                  {automationTaskCount > 0 && (
                    <label className="flex items-center gap-1.5 text-xs text-text-secondary cursor-pointer">
                      <input
                        type="checkbox"
                        checked={showAutomationTasks}
                        onChange={(event) => changeShowAutomationTasks(event.target.checked)}
                        className="accent-accent cursor-pointer"
                      />
                      Automation tasks ({automationTaskCount})
                    </label>
                  )}
                  <ProjectFilter tasks={allTasks} value={project} onChange={changeProject} />
                </>
              )
            }
            editorApp={editorApp}
            onEditorChange={onEditorChange}
            onRefresh={() => void handleRefresh()}
            refreshing={refreshing}
            onNewTask={() => setShowNew(true)}
            onOpenSearch={onOpenSearch}
            sidebarCollapsed={sidebarCollapsed}
            onExpandSidebar={onExpandSidebar}
            canGoBack={canGoBack}
            canGoForward={canGoForward}
            onGoBack={onGoBack}
            onGoForward={onGoForward}
            locationsToward={locationsToward}
            onGoToLocation={onGoToLocation}
            onOpenRecentlyViewed={onOpenRecentlyViewed}
          />

          <div ref={listRef} className="flex-1 overflow-y-auto p-3">
            {workspaceSwitching ? (
              <div key="skeleton" className="grid gap-3">
                {Array.from({ length: Math.max(tasks.length, 3) }).map((_, i) => (
                  <WorktreeCardSkeleton key={i} index={i} />
                ))}
              </div>
            ) : shownTasks.length === 0 && exits.size === 0 ? (
              allTasks.length > 0 ? (
                <EmptyState
                  className="py-10"
                  title={noTasksTitle(allTasks, project)}
                  action={
                    project ? (
                      <Button variant="secondary" size="md" onClick={() => changeProject("")}>
                        Show all projects
                      </Button>
                    ) : (
                      <Button
                        variant="secondary"
                        size="md"
                        onClick={() => changeShowAutomationTasks(true)}
                      >
                        Show automation tasks
                      </Button>
                    )
                  }
                />
              ) : (
                <WorktreeEmptyWorktrees onCreateFirst={() => setShowNew(true)} />
              )
            ) : (
              <ListMotion
                key="tasks"
                rows={motionRows}
                scope={listScope}
                className="grid gap-3 motion-rise"
              >
                <ProgressiveRows rows={rowsIn("active")}>{renderRow}</ProgressiveRows>
                {COLLAPSIBLE_SECTIONS.map(({ id, label }) => {
                  if (!sectionShown(id)) return null;
                  const expanded = expandedSections.has(id);
                  return (
                    <section key={id} className="grid gap-3">
                      <h3 data-motion-row={sectionRowKey(id)}>
                        <CollapsibleSectionHeader
                          expanded={expanded}
                          onToggle={() => toggleSection(id)}
                          controls={`${id}-tasks`}
                        >
                          {label}
                          <SectionCount key={listScope} count={sectionCount(id)} />
                        </CollapsibleSectionHeader>
                      </h3>
                      <div
                        id={`${id}-tasks`}
                        hidden={!expanded}
                        className="grid gap-3 motion-disclose"
                      >
                        <ProgressiveRows rows={rowsIn(id)}>{renderRow}</ProgressiveRows>
                      </div>
                    </section>
                  );
                })}
              </ListMotion>
            )}
          </div>

          <WorktreeListKeyboardHints onShowShortcuts={onShowShortcuts} />
        </div>

        {toast && <WorktreeListToast toast={toast} />}

        {snoozeTask && (
          <SnoozeTaskModal
            key={snoozeTask.id}
            onSnooze={(until) => snoozeTaskUntil(snoozeTask, until)}
            onClose={() => setSnoozeTaskId(null)}
          />
        )}
        {setupReview && setupControls && (
          <ReviewSetupModal
            key={setupReview.taskId}
            taskId={setupReview.taskId}
            controls={setupControls}
            error={setupReview.error}
            onClose={() => setSetupReview(null)}
          />
        )}
        {linkTask && (
          <LinkIssueModal
            key={linkTask.id}
            task={linkTask}
            configured={!!workspace.linearApiKey}
            onLink={onTaskIssueLinked}
            onClose={() => setLinkTaskId(null)}
          />
        )}
        <NewWorktreeModal
          open={showNew}
          onClose={() => setShowNew(false)}
          workspace={workspace}
          onCreated={onTaskCreated}
          onCreateIssue={taskActions.createIssue}
          onOpenTask={onOpenTask}
          editorApp={editorApp}
          onOpenHint={showToast}
        />
      </div>
    </LinearProvider>
  );
}
