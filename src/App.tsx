import { useTaskProjects } from "./hooks/useTaskProjects";
import { useState, useMemo, useCallback, useEffect, useRef } from "react";
import { SetupWizard } from "./components/setup/SetupWizard";
import { WorkspaceList } from "./components/sidebar/WorkspaceList";
import { WorktreeList, TaskActions, ListNavigation } from "./components/worktree/WorktreeList";
import { QuickSearchModal } from "./components/search/QuickSearchModal";
import { RecentlyViewedModal } from "./components/search/RecentlyViewedModal";
import { TooltipLayer } from "./components/ui/TooltipLayer";
import { SettingsModal, SettingsSection } from "./components/settings/SettingsModal";
import { SpinnerIcon } from "./components/ui/Icons";
import { ErrorBoundary } from "./components/ui/ErrorBoundary";
import { useStore } from "./hooks/useStore";
import { FirstPromptContext } from "./components/chat/firstPromptContext";
import { enableVault, VaultAgent } from "./services/vault";
import { isShortcutCaptureActive, useShortcutActions } from "./shortcuts/runtime";
import { useUpdater } from "./hooks/useUpdater";
import { useLinearOrgKeyBackfill } from "./hooks/useLinearOrgKeyBackfill";
import { useDoctor } from "./hooks/useDoctor";
import { useWindowDrag } from "./hooks/useWindowDrag";
import { useNavigationHistory } from "./hooks/useNavigationHistory";
import { usePresence } from "./hooks/usePresence";
import { useOpenTask } from "./hooks/useOpenTask";
import {
  NavigationDirection,
  NavigationEntry,
  lastTaskVisits,
  locationLabel,
} from "./navigation/history";
import { useTaskActivityRecorder } from "./hooks/useTaskActivityRecorder";
import { withScope } from "./search/query";
import { WorkspaceAction } from "./search/commands";
import { CheckSeverity, DoctorConfig } from "./services/doctor";
import { EditorApp, Task, TaskSurface, VaultConfig } from "./types";
import type { SetupRetry } from "./services/operations";
import { listen } from "@tauri-apps/api/event";
import { useCliBridge } from "./hooks/useCliBridge";
import { AppBridge } from "./services/cliBridge";
import { editorPresentation } from "./services/codeEditor";
import { browserPresentation, browseTaskPage } from "./services/taskBrowser";
import { useAgentSessions } from "./hooks/useAgentSessions";
import { useAgentActivity } from "./hooks/useAgentActivity";
import { useAttentionRotation } from "./hooks/useAttentionRotation";
import { SurfaceSwitchDialog } from "./components/task/SurfaceSwitchDialog";
import { NotificationTarget, embeddedSurface } from "./services/agentActivity";
import { loadAgentCatalog } from "./services/agents";
import { prefetchAgentUpdates } from "./services/toolUpdates";
import { useAutomations } from "./hooks/useAutomations";
import { needsAttention } from "./services/automations";
import { AutomationsModal } from "./components/automations/AutomationsModal";
import { useAutomationInbox } from "./hooks/useAutomationInbox";
import {
  ConversationTarget,
  InboxItem,
  opensInInbox,
  takenOverTaskIds,
} from "./services/automationInbox";
import { TakenOverTasksContext } from "./components/automations/automationTasks";
import { forgetModalFocusReturn, leaveModals } from "./hooks/useLayer";
import { requestChatIntent } from "./embedded/chatIntents";
import {
  taskConversations,
  TaskConversationsContext,
} from "./components/chat/taskConversationContext";

function App() {
  const {
    state,
    loading,
    editorApp,
    themeId,
    customColors,
    typography,
    updateTypography,
    contrast,
    updateContrast,
    selectedWorkspace,
    selectedTasks,
    persistError,
    keychainError,
    keychainRetrying,
    retryKeychain,
    dismissPersistError,
    updateSetup,
    updateVault,
    repairVaultAgents,
    addWorkspace,
    updateWorkspace,
    removeWorkspace,
    reorderWorkspaces,
    selectWorkspace,
    clearWorkspaceSwitching,
    workspaceSwitching,
    createTask,
    operations,
    removeTask,
    updateEditorApp,
    agentViews,
    updateAgentView,
    sidebarCollapsed,
    toggleSidebarCollapsed,
    keepRunningInBackground,
    updateKeepRunningInBackground,
    compactIdleChats,
    updateCompactIdleChats,
    suspendIdleChatsAfterMinutes,
    updateSuspendIdleChatsAfterMinutes,
    cloneCheckouts,
    updateCloneCheckouts,
    autoShelve,
    updateAutoShelveInactiveDays,
    autoDeleteFinished,
    updateAutoDeleteFinishedDays,
    updateThemeId,
    updateCustomColors,
    interfaceSettings,
  } = useStore();

  useTaskProjects(state.tasks, state.workspaces, operations);

  const firstPrompt = useCallback(
    (taskId: string) => operations.firstPrompt(taskId).catch(() => null),
    [operations]
  );

  const setupControls = useMemo(
    () => ({
      rerun: (taskId: string, repoId: string, choice: SetupRetry) =>
        operations.rerunRepoSetup(taskId, repoId, choice),
      cancel: (taskId: string, repoId: string) => operations.cancelRepoSetup(taskId, repoId),
      restore: (taskId: string) => operations.restoreWaitingSetup(taskId),
    }),
    [operations]
  );

  const startControls = useMemo(
    () => ({
      list: (taskId: string) => operations.listRepoStarts(taskId),
      start: (taskId: string, repoId: string, options?: { reviewed?: string; variant?: string }) =>
        operations.startRepo(taskId, repoId, options),
      stop: (taskId: string, repoId: string) => operations.stopRepoStart(taskId, repoId),
      stopAll: (taskId: string) => operations.stopTaskStarts(taskId),
    }),
    [operations]
  );

  const [showAddWorkspace, setShowAddWorkspace] = useState(false);
  const [search, setSearch] = useState<{ open: boolean; query: string }>({
    open: false,
    query: "",
  });
  const [revealTaskId, setRevealTaskId] = useState<string | null>(null);
  const [settingsSection, setSettingsSection] = useState<SettingsSection | null>(null);
  const [revealShortcuts, setRevealShortcuts] = useState(false);
  const showSettingsSection = (section: SettingsSection | null) => {
    setSettingsSection(section);
    setRevealShortcuts(false);
  };
  const showAllShortcuts = () => {
    setSettingsSection("preferences");
    setRevealShortcuts(true);
  };
  const [doctorAlertDismissed, setDoctorAlertDismissed] = useState(false);
  const [workspaceAction, setWorkspaceAction] = useState<WorkspaceAction | null>(null);
  const handleWorkspaceAction = (action: WorkspaceAction) => {
    if (action.kind === "settings") setSettingsSection("theme");
    else if (action.kind === "vault") setSettingsSection("vault");
    else if (action.kind === "themes") setSettingsSection("theme");
    else if (action.kind === "automations") setAutomationsOpen(true);
    else setWorkspaceAction(action);
  };
  const [newTaskRequested, setNewTaskRequested] = useState(false);
  const automations = useAutomations();
  const [automationsOpen, setAutomationsOpen] = useState(false);
  const [recentlyViewedOpen, setRecentlyViewedOpen] = useState(false);
  const [dialogDismissals, setDialogDismissals] = useState(0);
  const [selectedAutomationName, setSelectedAutomationName] = useState<string | null>(null);
  const [automationInboxSelected, setAutomationInboxSelected] = useState(true);
  const selectAutomation = useCallback((name: string) => {
    setSelectedAutomationName(name);
    setAutomationInboxSelected(false);
  }, []);

  useEffect(() => {
    editorPresentation.reset();
    browserPresentation.reset();
    void loadAgentCatalog()
      .then(prefetchAgentUpdates)
      .catch(() => undefined);
  }, []);

  const openSearch = useCallback(
    (scoped: boolean) => {
      const name = selectedWorkspace?.name;
      setSearch({ open: true, query: scoped && name ? withScope("", name) : "" });
    },
    [selectedWorkspace?.name]
  );

  const showTask = useCallback(
    (task: Task) => {
      if (task.workspaceId !== state.selectedWorkspaceId) selectWorkspace(task.workspaceId);
      setRevealTaskId(task.id);
    },
    [state.selectedWorkspaceId, selectWorkspace]
  );

  const isNavigable = useCallback(
    (entry: NavigationEntry) =>
      entry.kind === "task"
        ? state.tasks.some((t) => t.id === entry.taskId)
        : state.workspaces.some((w) => w.id === entry.workspaceId),
    [state.tasks, state.workspaces]
  );

  const {
    recordTaskVisit,
    recordWorkspaceVisit,
    back: goBack,
    forward: goForward,
    jumpTo: jumpToLocation,
    toward: historyToward,
    ...history
  } = useNavigationHistory({
    isNavigable,
    onNavigate: (entry) => {
      if (entry.kind === "task") {
        const task = state.tasks.find((t) => t.id === entry.taskId);
        if (task) void restoreTask(task);
      } else {
        closeTask({ animate: entry.workspaceId === state.selectedWorkspaceId });
        if (entry.workspaceId !== state.selectedWorkspaceId) selectWorkspace(entry.workspaceId);
      }
    },
  });

  const lastVisitAt = useMemo(() => lastTaskVisits(history.entries), [history.entries]);
  const recordTaskActivity = useCallback(
    (activity: Record<string, string>) => operations.recordTaskActivity(activity),
    [operations]
  );

  const initialVisitRecorded = useRef(false);
  useEffect(() => {
    if (loading || initialVisitRecorded.current || !state.selectedWorkspaceId) return;
    initialVisitRecorded.current = true;
    recordWorkspaceVisit(state.selectedWorkspaceId);
  }, [loading, state.selectedWorkspaceId, recordWorkspaceVisit]);

  const openRecentlyViewed = useCallback(() => setRecentlyViewedOpen(true), []);
  const closeRecentlyViewed = useCallback(() => setRecentlyViewedOpen(false), []);

  const handleReveal = useCallback(
    (task: Task) => {
      showTask(task);
      recordTaskVisit(task);
    },
    [showTask, recordTaskVisit]
  );

  const {
    openedTask,
    openTask,
    openTaskSurface,
    closeTask,
    restoreTask,
    switchSurface,
    surfaceSwitch,
    resolveSurfaceSwitch,
  } = useOpenTask({
    editorApp,
    agentViews,
    tasks: state.tasks,
    recordTaskVisit,
    showTask,
  });
  const openTaskFromPalette = useCallback<typeof openTask>(
    async (task, options) => {
      const opened = await openTask(task, options);
      if (opened) forgetModalFocusReturn();
      return opened;
    },
    [openTask]
  );
  const agentSessions = useAgentSessions(openedTask !== null);
  const visitRecentTask = useCallback(
    (task: Task) => {
      const embedded = restoreTask(task);
      recordTaskVisit(task);
      return embedded;
    },
    [restoreTask, recordTaskVisit]
  );

  const taskActions = useMemo<TaskActions>(
    () => ({
      create: createTask,
      delete: removeTask,
      setPinned: (id, pinned) => operations.setTaskPinned(id, pinned),
      setShelved: (id, shelved) => operations.setTaskShelved(id, shelved),
      snooze: (id, until) => operations.snoozeTask(id, until),
      setAutoShelve: (id, enabled) => operations.setTaskAutoShelve(id, enabled),
      shelveTasks: (ids) => operations.shelveTasks(ids),
      reorderPinned: (id, targetId) => operations.reorderPinnedTasks(id, targetId),
      createIssue: (workspaceId, input) => operations.createIssue(workspaceId, input),
      linkIssue: (id, issue) => operations.linkTaskIssue(id, issue),
      rename: (id, title) => operations.renameTask(id, title),
      markPrReady: (taskId, pr) => operations.markPrReady(taskId, pr),
    }),
    [operations, createTask, removeTask]
  );

  const locationsToward = useCallback(
    (direction: NavigationDirection) =>
      historyToward(direction).map(({ index, entry }) => ({
        label: locationLabel(entry, state.tasks, state.workspaces),
        index,
        entry,
      })),
    [historyToward, state.tasks, state.workspaces]
  );

  const listNavigation = useMemo<ListNavigation>(
    () => ({
      canGoBack: history.canGoBack,
      canGoForward: history.canGoForward,
      goBack,
      goForward,
      locationsToward,
      goToLocation: jumpToLocation,
      openRecentlyViewed,
      sidebarCollapsed,
      expandSidebar: toggleSidebarCollapsed,
      openSearch: () => openSearch(false),
    }),
    [
      history.canGoBack,
      history.canGoForward,
      goBack,
      goForward,
      locationsToward,
      jumpToLocation,
      openRecentlyViewed,
      sidebarCollapsed,
      toggleSidebarCollapsed,
      openSearch,
    ]
  );

  const changeEditorApp = useCallback(
    (editor: EditorApp) => void updateEditorApp(editor),
    [updateEditorApp]
  );
  const clearRevealTask = useCallback(() => setRevealTaskId(null), []);
  const clearNewTaskRequest = useCallback(() => setNewTaskRequested(false), []);
  const switchTaskSurface = useCallback(
    (taskId: string, surface: TaskSurface) => {
      switchSurface(taskId, surface);
      if (surface.kind === "chat" || surface.kind === "terminal") {
        void updateAgentView(surface.agent, surface.kind);
        void operations.setTaskAgent(taskId, surface.agent).catch(() => undefined);
      }
    },
    [switchSurface, updateAgentView, operations]
  );
  const openNotificationTarget = useCallback(
    (task: Task, target: NotificationTarget) => {
      const surface = embeddedSurface(target);
      if (surface) openTaskSurface(task, surface);
      else void openTask(task);
    },
    [openTask, openTaskSurface]
  );
  const openConversation = useCallback(
    (target: ConversationTarget) => {
      const task = state.tasks.find((t) => t.id === target.taskId);
      if (!task) return false;
      if (!target.agent) {
        void openTask(task);
        return true;
      }
      if (target.conversationId)
        requestChatIntent(task.id, {
          agent: target.agent,
          mode: "restart",
          conversation: target.conversationId,
        });
      openTaskSurface(task, { kind: "chat", agent: target.agent });
      return true;
    },
    [state.tasks, openTask, openTaskSurface]
  );
  const openAutomationConversation = useCallback(
    (target: ConversationTarget) => {
      const opened = openConversation(target);
      if (opened) {
        forgetModalFocusReturn();
        setAutomationsOpen(false);
      }
      return opened;
    },
    [openConversation]
  );
  const conversationLinks = useMemo(
    () => taskConversations(state.tasks, openConversation),
    [state.tasks, openConversation]
  );
  const [focusedInboxEntry, setFocusedInboxEntry] = useState<string | null>(null);
  const openInboxEntry = useCallback(
    (item: InboxItem) =>
      leaveModals(() => {
        if (!opensInInbox(item) && item.target && openAutomationConversation(item.target)) return;
        setFocusedInboxEntry(item.key);
        setAutomationInboxSelected(true);
        setAutomationsOpen(true);
      }),
    [openAutomationConversation]
  );
  const automationInbox = useAutomationInbox(
    automations.automations,
    openInboxEntry,
    automations.loaded,
    state.workspaces
  );
  const takenOverTasks = useMemo(
    () => takenOverTaskIds(automationInbox.items),
    [automationInbox.items]
  );
  const agentActivity = useAgentActivity({
    tasks: state.tasks,
    sessions: agentSessions,
    openedTaskId: openedTask?.taskId ?? null,
    onOpenTarget: openNotificationTarget,
    inboxBadge: automationInbox.badge,
  });
  useTaskActivityRecorder({
    tasks: state.tasks,
    lastVisitAt,
    agentActivities: agentActivity.activities,
    record: recordTaskActivity,
  });
  const dismissDialogs = useCallback(() => {
    forgetModalFocusReturn();
    setShowAddWorkspace(false);
    setSearch((current) => ({ ...current, open: false }));
    setSettingsSection(null);
    setWorkspaceAction(null);
    setAutomationsOpen(false);
    setRecentlyViewedOpen(false);
    setDialogDismissals((count) => count + 1);
  }, []);
  const showTaskOverDialogs = useCallback(
    (task: Task) =>
      leaveModals(() => {
        dismissDialogs();
        const activity = agentActivity.activities[task.id];
        if (!activity) return void visitRecentTask(task);
        openNotificationTarget(task, {
          taskId: task.id,
          surface: activity.surface,
          agent: activity.agent,
        });
      }),
    [agentActivity.activities, openNotificationTarget, visitRecentTask, dismissDialogs]
  );
  const attentionRotation = useAttentionRotation({
    tasks: state.tasks,
    workspaces: state.workspaces,
    activities: agentActivity.activities,
    sessions: agentSessions,
    currentTaskId: openedTask?.taskId ?? null,
    open: showTaskOverDialogs,
  });
  const { next: nextNeedingAttention, previous: previousNeedingAttention } = attentionRotation;

  useEffect(() => {
    const unlisten = listen<string>("editor-navigate", ({ payload }) => {
      if (isShortcutCaptureActive()) return;
      if (payload === "back") closeTask();
      if (payload === "search") openSearch(false);
      if (payload === "history-back") goBack();
      if (payload === "history-forward") goForward();
      if (payload === "history-recent") openRecentlyViewed();
      if (payload === "attention-next") nextNeedingAttention();
      if (payload === "attention-previous") previousNeedingAttention();
    });
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, [
    closeTask,
    openSearch,
    goBack,
    goForward,
    openRecentlyViewed,
    nextNeedingAttention,
    previousNeedingAttention,
  ]);

  const handleSelectWorkspace = useCallback(
    (workspaceId: string) => {
      const isCurrentWorkspace = workspaceId === state.selectedWorkspaceId;
      if (isCurrentWorkspace && !openedTask) return;
      closeTask({ animate: isCurrentWorkspace });
      if (!isCurrentWorkspace) selectWorkspace(workspaceId);
      recordWorkspaceVisit(workspaceId);
    },
    [state.selectedWorkspaceId, openedTask, selectWorkspace, recordWorkspaceVisit, closeTask]
  );

  const defaultLinearApiKey = useMemo(() => {
    const lastWithKey = [...state.workspaces].reverse().find((w) => w.linearApiKey);
    return lastWithKey?.linearApiKey ?? state.setup.linearApiKey ?? null;
  }, [state.workspaces, state.setup.linearApiKey]);

  // Nothing is checked before setup completes: there are no repos or workspace keys to check yet,
  // and the wizard validates the Linear key it collects inline.
  const doctorConfig = useMemo<DoctorConfig | null>(() => {
    if (loading || !state.setup.isComplete) return null;
    return {
      editor: editorApp,
      keychainError,
      vaultEnabled: state.vault.enabled,
      vaultPath: state.vault.path,
      repoPaths: [...new Set(state.workspaces.flatMap((w) => w.repos.map((r) => r.localPath)))],
      linearKeys: state.workspaces.map((w) => ({
        label: w.name,
        key: w.linearApiKey ?? null,
      })),
    };
  }, [
    loading,
    state.setup.isComplete,
    state.vault.enabled,
    state.vault.path,
    state.workspaces,
    editorApp,
    keychainError,
  ]);

  const {
    report: doctorReport,
    running: doctorRunning,
    recheck: recheckDoctor,
  } = useDoctor(doctorConfig);

  const handleVaultChange = useCallback(
    async (vault: VaultConfig) => {
      try {
        await updateVault(vault);
      } finally {
        if (doctorConfig) {
          const currentVault = operations.getState().vault;
          void recheckDoctor({
            ...doctorConfig,
            vaultEnabled: currentVault.enabled,
            vaultPath: currentVault.path,
          });
        }
      }
    },
    [updateVault, doctorConfig, operations, recheckDoctor]
  );

  const { alerts, currentAlerts, updateAlerts } = agentActivity;
  const cliApp = useMemo<AppBridge>(
    () => ({
      navigation: {
        openTask: (task) =>
          leaveModals(() => {
            dismissDialogs();
            void visitRecentTask(task);
          }),
        browse: (task, url) =>
          leaveModals(() => {
            dismissDialogs();
            void visitRecentTask(task).then((embedded) => browseTaskPage(task.id, url, embedded));
          }),
        selectWorkspace: (workspaceId) =>
          leaveModals(() => {
            dismissDialogs();
            handleSelectWorkspace(workspaceId);
          }),
      },
      inbox: automationInbox.bridge,
      settings: {
        ...interfaceSettings,
        updateVault: handleVaultChange,
        currentAlerts,
        updateAlerts,
      },
    }),
    [
      visitRecentTask,
      dismissDialogs,
      handleSelectWorkspace,
      automationInbox.bridge,
      interfaceSettings,
      handleVaultChange,
      currentAlerts,
      updateAlerts,
    ]
  );
  useCliBridge(
    operations,
    !loading,
    agentActivity.handleAgentEvent,
    attentionRotation.bridge,
    cliApp
  );

  const handleRepairVaultAgents = async (agent?: VaultAgent) => {
    try {
      await repairVaultAgents(agent);
    } finally {
      await recheckDoctor();
    }
  };

  const doctorSeverity: CheckSeverity | null = doctorReport
    ? doctorReport.errors > 0
      ? "error"
      : doctorReport.warnings > 0
        ? "warning"
        : "ok"
    : null;

  const missingDependencies = (doctorReport?.checks ?? [])
    .filter((c) => c.scope === "app" && c.severity === "error")
    .map((c) => c.label);
  const showDoctorAlert = missingDependencies.length > 0 && !doctorAlertDismissed;

  useShortcutActions({
    "app.workspace.add": {
      handler: () => setShowAddWorkspace(true),
      enabled: state.setup.isComplete && !search.open,
    },
    "app.reload": { handler: () => window.location.reload() },
    "app.sidebar": {
      handler: toggleSidebarCollapsed,
      enabled: state.setup.isComplete && !search.open,
    },
    "app.settings": {
      handler: () => {
        setSearch((current) => ({ ...current, open: false }));
        setSettingsSection("theme");
      },
      enabled: state.setup.isComplete,
      inTextFields: search.open,
    },
    "app.search": {
      handler: () => openSearch(false),
      enabled: state.setup.isComplete,
      inTextFields: true,
    },
    "app.search.workspace": {
      handler: () => openSearch(true),
      enabled: state.setup.isComplete,
      inTextFields: true,
    },
    "app.history.back": {
      handler: goBack,
      enabled: state.setup.isComplete && !search.open && history.canGoBack,
    },
    "app.history.forward": {
      handler: goForward,
      enabled: state.setup.isComplete && !search.open && history.canGoForward,
    },
    "app.history.recent": {
      handler: openRecentlyViewed,
      enabled: state.setup.isComplete && !search.open,
    },
    "app.attention.next": {
      handler: nextNeedingAttention,
      enabled: state.setup.isComplete,
      inTextFields: true,
    },
    "app.attention.previous": {
      handler: previousNeedingAttention,
      enabled: state.setup.isComplete,
      inTextFields: true,
    },
    ...Object.fromEntries(
      Array.from({ length: 10 }, (_, i) => [
        `workspace.${i}`,
        {
          handler: () => handleSelectWorkspace(state.workspaces[i].id),
          enabled: state.setup.isComplete && !search.open && i < state.workspaces.length,
        },
      ])
    ),
  });

  const sidebar = usePresence(!sidebarCollapsed);

  useUpdater();
  useWindowDrag();
  useLinearOrgKeyBackfill(state.workspaces, updateWorkspace);

  if (loading) {
    return (
      <div className="flex items-center justify-center h-full" data-drag-region>
        <SpinnerIcon size={24} className="text-text-muted" />
      </div>
    );
  }

  if (!state.setup.isComplete) {
    return (
      <SetupWizard
        initialSetup={state.setup}
        onComplete={(setup, { enableVault: wantsVault }) => {
          void updateSetup(setup).catch(() => {});
          // Best-effort here — the sidebar's vault settings are the recovery path.
          if (wantsVault) {
            enableVault()
              .then(handleVaultChange)
              .catch(() => undefined);
          }
        }}
      />
    );
  }

  return (
    <div className="flex flex-col h-full relative">
      <div
        className="h-[33px] shrink-0 flex items-center justify-end px-3 bg-bg-secondary border-b border-border"
        data-drag-region
      />
      {(persistError || showDoctorAlert) && (
        <div className="shrink-0 bg-bg-secondary">
          {persistError && (
            <div className="px-4 py-2 bg-danger/10 border-b border-danger/20 flex items-center justify-between">
              <span className="min-w-0 max-h-32 overflow-y-auto text-xs text-danger select-text cursor-text whitespace-pre-wrap wrap-break-word">
                {persistError}
              </span>
              <button
                onClick={dismissPersistError}
                className="text-xs text-danger/70 hover:text-danger transition-colors cursor-pointer ml-4 flex-shrink-0"
              >
                Dismiss
              </button>
            </div>
          )}
          {showDoctorAlert && (
            <div
              role="status"
              className="px-4 py-2 bg-warning/10 border-b border-warning/20 flex items-center justify-between gap-3"
            >
              <span className="min-w-0 text-xs text-warning break-words">
                WorktreeManager needs attention: {missingDependencies.join(", ")}
              </span>
              <span className="flex items-center gap-3 ml-4 flex-shrink-0">
                <button
                  onClick={() => setSettingsSection("dependencies")}
                  className="text-xs text-warning underline hover:no-underline transition-all cursor-pointer"
                >
                  Review
                </button>
                <button
                  onClick={() => setDoctorAlertDismissed(true)}
                  className="text-xs text-warning/70 hover:text-warning transition-colors cursor-pointer"
                >
                  Dismiss
                </button>
              </span>
            </div>
          )}
        </div>
      )}
      <div className="flex flex-1 min-h-0">
        <ErrorBoundary fallbackClassName="w-60 h-full bg-bg-secondary border-r border-border">
          <div
            className={
              !sidebar.rendered
                ? "hidden"
                : `h-full ${sidebar.exiting ? "motion-panel-conceal" : "motion-panel-reveal"}`
            }
            onAnimationEnd={sidebar.onAnimationEnd}
          >
            <WorkspaceList
              workspaces={state.workspaces}
              tasks={state.tasks}
              agentSessions={agentSessions}
              agentActivities={agentActivity.activities}
              selectedWorkspaceId={state.selectedWorkspaceId}
              onSelect={handleSelectWorkspace}
              onAdd={addWorkspace}
              onUpdate={updateWorkspace}
              onRemove={removeWorkspace}
              onReorder={reorderWorkspaces}
              showAddExternal={showAddWorkspace}
              onCloseAddExternal={() => setShowAddWorkspace(false)}
              defaultLinearApiKey={defaultLinearApiKey}
              vault={state.vault}
              onCollapse={toggleSidebarCollapsed}
              doctorSeverity={doctorSeverity}
              onOpenSettings={() => setSettingsSection("theme")}
              onOpenAutomations={() => setAutomationsOpen(true)}
              onOpenTask={(task) => void openTask(task)}
              automationsNeedAttention={
                automationInbox.unread > 0 || automations.automations.some(needsAttention)
              }
              workspaceAction={workspaceAction}
              onWorkspaceActionHandled={() => setWorkspaceAction(null)}
            />
          </div>
        </ErrorBoundary>
        <ErrorBoundary fallbackClassName="flex-1">
          <TakenOverTasksContext.Provider value={takenOverTasks}>
            <TaskConversationsContext.Provider value={conversationLinks}>
              <FirstPromptContext.Provider value={firstPrompt}>
                <WorktreeList
                  tasks={selectedTasks}
                  agentSessions={agentSessions}
                  agentActivities={agentActivity.activities}
                  workspace={selectedWorkspace}
                  vault={state.vault}
                  taskActions={taskActions}
                  navigation={listNavigation}
                  setupControls={setupControls}
                  startControls={startControls}
                  usageReader={operations}
                  editorApp={editorApp}
                  onEditorChange={changeEditorApp}
                  workspaceSwitching={workspaceSwitching}
                  onWorkspaceReady={clearWorkspaceSwitching}
                  searchOpen={search.open}
                  revealTaskId={revealTaskId}
                  onRevealHandled={clearRevealTask}
                  openedTask={openedTask}
                  onOpenTask={openTask}
                  onCloseTask={closeTask}
                  onSwitchSurface={switchTaskSurface}
                  requestNewTask={newTaskRequested}
                  onRequestNewTaskHandled={clearNewTaskRequest}
                  dialogDismissals={dialogDismissals}
                  autoShelve={autoShelve}
                  autoDeleteFinished={autoDeleteFinished}
                  onShowShortcuts={showAllShortcuts}
                />
              </FirstPromptContext.Provider>
            </TaskConversationsContext.Provider>
          </TakenOverTasksContext.Provider>
        </ErrorBoundary>
      </div>
      <AutomationsModal
        open={automationsOpen}
        onClose={() => {
          setAutomationsOpen(false);
          setFocusedInboxEntry(null);
        }}
        automations={automations.automations}
        error={automations.error}
        onChanged={automations.reload}
        selectedName={selectedAutomationName}
        onSelect={selectAutomation}
        editorApp={editorApp}
        inbox={{ ...automationInbox, focusKey: focusedInboxEntry }}
        inboxSelected={automationInboxSelected}
        onSelectInbox={() => setAutomationInboxSelected(true)}
        onOpenConversation={openAutomationConversation}
        tasks={state.tasks}
      />
      <SettingsModal
        shortcutOperations={operations}
        workspaceCount={state.workspaces.length}
        taskCount={selectedTasks.length}
        paletteTaskCount={state.tasks.length}
        section={settingsSection}
        onSectionChange={showSettingsSection}
        onClose={() => showSettingsSection(null)}
        revealShortcuts={revealShortcuts}
        themeId={themeId}
        onThemeChange={(id) => void updateThemeId(id)}
        customColors={customColors}
        onCustomColorsChange={(colors) => void updateCustomColors(colors)}
        typography={typography}
        onTypographyChange={(next) => void updateTypography(next)}
        contrast={contrast}
        onContrastChange={(level) => void updateContrast(level)}
        vault={state.vault}
        onVaultChange={handleVaultChange}
        onRepairVaultAgents={handleRepairVaultAgents}
        alerts={alerts}
        onAlertsChange={(next) => void updateAlerts(next)}
        keepRunningInBackground={keepRunningInBackground}
        onKeepRunningInBackgroundChange={(keepRunning) =>
          void updateKeepRunningInBackground(keepRunning)
        }
        compactIdleChats={compactIdleChats}
        onCompactIdleChatsChange={(compact) => void updateCompactIdleChats(compact)}
        suspendIdleChatsAfterMinutes={suspendIdleChatsAfterMinutes}
        onSuspendIdleChatsAfterMinutesChange={(minutes) =>
          void updateSuspendIdleChatsAfterMinutes(minutes)
        }
        cloneCheckouts={cloneCheckouts}
        onCloneCheckoutsChange={(clone) => void updateCloneCheckouts(clone)}
        autoShelveInactiveDays={autoShelve.inactiveDays}
        onAutoShelveInactiveDaysChange={(days) => void updateAutoShelveInactiveDays(days)}
        autoDeleteFinishedDays={autoDeleteFinished.finishedDays}
        onAutoDeleteFinishedDaysChange={(days) => void updateAutoDeleteFinishedDays(days)}
        firstPromptTemplate={state.firstPromptTemplate}
        onFirstPromptTemplateChange={(template) => operations.updateFirstPromptTemplate(template)}
        severity={doctorSeverity}
        report={doctorReport}
        running={doctorRunning || keychainRetrying}
        onRecheck={() => {
          void (async () => {
            if (!keychainError || !doctorConfig) {
              await recheckDoctor();
              return;
            }
            try {
              const restored = await retryKeychain();
              await recheckDoctor({
                ...doctorConfig,
                keychainError: null,
                linearKeys: restored.workspaces.map((workspace) => ({
                  label: workspace.name,
                  key: workspace.linearApiKey ?? null,
                })),
              });
            } catch (error) {
              await recheckDoctor({ ...doctorConfig, keychainError: String(error) });
            }
          })().catch(() => console.error("Could not recheck system status"));
        }}
      />
      <QuickSearchModal
        onPrReady={(taskId, pr) => operations.markPrReady(taskId, pr)}
        open={search.open}
        onClose={() => setSearch((s) => ({ ...s, open: false }))}
        initialQuery={search.query}
        tasks={state.tasks}
        workspaces={state.workspaces}
        selectedWorkspaceId={state.selectedWorkspaceId}
        historyEntries={history.entries}
        agentSessions={agentSessions}
        agentActivities={agentActivity.activities}
        themeId={themeId}
        editorApp={editorApp}
        onReveal={handleReveal}
        onOpenTask={openTaskFromPalette}
        onSelectWorkspace={handleSelectWorkspace}
        onWorkspaceAction={handleWorkspaceAction}
        onThemeChange={(id) => void updateThemeId(id)}
        onEditorChange={(editor) => void updateEditorApp(editor)}
        onNewTask={() => setNewTaskRequested(true)}
      />
      <RecentlyViewedModal
        open={recentlyViewedOpen}
        onClose={closeRecentlyViewed}
        visits={history.visits}
        tasks={state.tasks}
        workspaces={state.workspaces}
        selectedWorkspaceId={state.selectedWorkspaceId}
        openedTaskId={openedTask?.taskId ?? null}
        onSelect={(task) => {
          forgetModalFocusReturn();
          void visitRecentTask(task);
        }}
      />
      <SurfaceSwitchDialog
        prompt={surfaceSwitch}
        agentActivity={surfaceSwitch ? agentActivity.activities[surfaceSwitch.taskId] : undefined}
        onChoose={resolveSurfaceSwitch}
      />
      <TooltipLayer />
    </div>
  );
}

export default App;
