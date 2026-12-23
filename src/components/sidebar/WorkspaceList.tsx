import { useShortcutLabels } from "../../shortcuts/runtime";
import { useCallback, useEffect, useMemo, useState } from "react";
import { useMouseReorder } from "../../hooks/useMouseReorder";
import { Task, VaultConfig, Workspace } from "../../types";
import { AddWorkspaceModal } from "./AddWorkspaceModal";
import { EditWorkspaceModal } from "./EditWorkspaceModal";
import { RemoveWorkspaceModal } from "./RemoveWorkspaceModal";
import { PlusIcon, GearIcon, GripIcon, SidebarIcon, AutomationIcon } from "../ui/Icons";
import { ResourceMonitor } from "./ResourceMonitor";
import { ContextMenu, MenuPosition } from "../ui/ContextMenu";
import { MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH, useSidebarWidth } from "../../hooks/useSidebarWidth";
import { DeleteOptions, OperationResult } from "../../services/operations";
import { CheckSeverity } from "../../services/doctor";
import { WorkspaceAction } from "../../search/commands";
import { TerminalStatus } from "../../services/terminal";
import {
  AgentActivities,
  INDICATOR_RANK,
  TaskIndicator,
  taskIndicator,
} from "../../services/agentActivity";
import { TaskIndicatorDot } from "../ui/TaskIndicatorDot";
import { EmptyState } from "../ui/EmptyState";
import { ListMotion } from "../ui/ListMotion";
import { tooltip } from "../ui/tooltip";
import { isTaskActive } from "../../utils";
import { useNow } from "../../hooks/useNow";
import { usePreparingTasks } from "../../hooks/usePreparingTasks";

const RESIZE_STEP_PX = 16;

interface TaskDot {
  taskId: string;
  indicator: TaskIndicator;
}

interface WorkspaceMenu {
  workspace: Workspace;
  position: MenuPosition;
}

interface WorkspaceListProps {
  workspaces: Workspace[];
  tasks: Task[];
  agentSessions?: Record<string, TerminalStatus>;
  agentActivities?: AgentActivities;
  selectedWorkspaceId: string | null;
  onSelect: (workspaceId: string) => void;
  onAdd: (workspace: Workspace) => Promise<Workspace>;
  onUpdate: (
    workspaceId: string,
    updates: Partial<
      Pick<Workspace, "name" | "linearApiKey" | "linearOrgUrlKey" | "repos" | "firstPromptTemplate">
    >
  ) => Promise<Workspace>;
  onRemove: (
    workspaceId: string,
    options: DeleteOptions
  ) => Promise<OperationResult<{ id: string }>>;
  onReorder: (fromIndex: number, toIndex: number) => void;
  showAddExternal?: boolean;
  onCloseAddExternal?: () => void;
  defaultLinearApiKey?: string | null;
  vault: VaultConfig;
  onCollapse: () => void;
  /** Worst severity the dependency check found, or null before it has run. */
  doctorSeverity: CheckSeverity | null;
  onOpenSettings: () => void;
  onOpenAutomations: () => void;
  onOpenTask: (task: Task) => void;
  /** An automation is invalid, failing or auto-paused. */
  automationsNeedAttention: boolean;
  /** Palette (or anything else) asking this list to open a sidebar overlay. */
  workspaceAction?: WorkspaceAction | null;
  onWorkspaceActionHandled?: () => void;
}

export function WorkspaceList({
  workspaces,
  tasks,
  agentSessions = {},
  agentActivities = {},
  selectedWorkspaceId,
  onSelect,
  onAdd,
  onUpdate,
  onRemove,
  onReorder,
  showAddExternal,
  onCloseAddExternal,
  defaultLinearApiKey,
  vault,
  onCollapse,
  doctorSeverity,
  onOpenSettings,
  onOpenAutomations,
  onOpenTask,
  automationsNeedAttention,
  workspaceAction,
  onWorkspaceActionHandled,
}: WorkspaceListProps) {
  const shortcutLabel = useShortcutLabels();
  const [showAdd, setShowAdd] = useState(false);
  const [menu, setMenu] = useState<WorkspaceMenu | null>(null);
  const dismissMenu = useCallback(() => setMenu(null), []);
  const sidebarWidth = useSidebarWidth();
  const [editWorkspace, setEditWorkspace] = useState<Workspace | null>(null);
  const [removeWorkspace, setRemoveWorkspace] = useState<Workspace | null>(null);
  const indexOf = (id: string) => workspaces.findIndex((w) => w.id === id);
  const reorder = useMouseReorder((source, target) => onReorder(indexOf(source), indexOf(target)));
  const draggingId = reorder.dragging;
  const draggingIndex = draggingId ? indexOf(draggingId) : -1;

  const now = useNow(60_000);
  const taskCountByWorkspaceId = useMemo(() => {
    const m = new Map<string, number>();
    for (const t of tasks.filter((task) => isTaskActive(task, now))) {
      m.set(t.workspaceId, (m.get(t.workspaceId) ?? 0) + 1);
    }
    return m;
  }, [tasks, now]);

  const preparingTasks = usePreparingTasks();
  const taskDotsByWorkspaceId = useMemo(() => {
    const byWorkspace = new Map<string, TaskDot[]>();
    for (const task of tasks) {
      const indicator = taskIndicator(
        agentActivities[task.id],
        agentSessions[task.id],
        preparingTasks.has(task.id)
      );
      if (!indicator || indicator === "ended") continue;
      const dots = byWorkspace.get(task.workspaceId) ?? [];
      dots.push({ taskId: task.id, indicator });
      byWorkspace.set(task.workspaceId, dots);
    }
    for (const dots of byWorkspace.values()) {
      dots.sort((a, b) => INDICATOR_RANK[b.indicator] - INDICATOR_RANK[a.indicator]);
    }
    return byWorkspace;
  }, [tasks, agentActivities, agentSessions, preparingTasks]);

  useEffect(() => {
    if (!workspaceAction) return;
    switch (workspaceAction.kind) {
      case "edit": {
        const workspace = workspaces.find((w) => w.id === workspaceAction.workspaceId);
        if (workspace) setEditWorkspace(workspace);
        break;
      }
      case "remove": {
        const workspace = workspaces.find((w) => w.id === workspaceAction.workspaceId);
        if (workspace) setRemoveWorkspace(workspace);
        break;
      }
    }
    onWorkspaceActionHandled?.();
  }, [workspaceAction, workspaces, onWorkspaceActionHandled]);

  const addOpen = showAdd || !!showAddExternal;
  const closeAdd = () => {
    setShowAdd(false);
    onCloseAddExternal?.();
  };

  return (
    <aside
      style={{ width: sidebarWidth.width }}
      className="relative h-full bg-bg-secondary border-r border-border flex flex-col"
    >
      <div
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize sidebar"
        aria-valuenow={sidebarWidth.width}
        aria-valuemin={MIN_SIDEBAR_WIDTH}
        aria-valuemax={MAX_SIDEBAR_WIDTH}
        tabIndex={0}
        title="Resize sidebar"
        onPointerDown={sidebarWidth.startResize}
        onKeyDown={(event) => {
          if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
          event.preventDefault();
          sidebarWidth.nudgeWidth(event.key === "ArrowLeft" ? -RESIZE_STEP_PX : RESIZE_STEP_PX);
        }}
        className="absolute top-0 -right-1 z-10 h-full w-2 cursor-col-resize hover:bg-accent/30 focus-visible:bg-accent/30 focus:outline-none transition-colors"
      />
      {/* Header */}
      <div
        className="flex items-center justify-between px-4 h-12 border-b border-border flex-shrink-0"
        data-drag-region
        data-tooltip-bounds
      >
        <div className="flex items-center gap-1.5">
          <span className="text-xs font-semibold uppercase tracking-wider text-text-muted">
            Workspaces
          </span>
          <button
            onClick={onCollapse}
            className="w-6 h-6 flex items-center justify-center rounded-md text-text-muted hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer"
            {...tooltip("Collapse sidebar", shortcutLabel("app.sidebar"))}
          >
            <SidebarIcon size={14} />
          </button>
        </div>
        <button
          onClick={() => setShowAdd(true)}
          className="w-6 h-6 flex items-center justify-center rounded-md text-text-muted hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer"
          {...tooltip("Add workspace", shortcutLabel("app.workspace.add"))}
        >
          <PlusIcon size={14} />
        </button>
      </div>

      {/* Workspace list */}
      <div className="flex-1 overflow-y-auto">
        {workspaces.length === 0 && (
          <EmptyState
            className="px-4 py-8"
            title="No workspaces yet"
            action={
              <button
                onClick={() => setShowAdd(true)}
                className="text-sm text-accent hover:text-accent-hover transition-colors cursor-pointer"
              >
                Add your first workspace
              </button>
            }
          />
        )}

        <ListMotion rows={workspaces.map((workspace) => workspace.id)}>
          {workspaces.map((workspace, index) => {
            const activeTaskCount = taskCountByWorkspaceId.get(workspace.id) ?? 0;
            const isSelected = selectedWorkspaceId === workspace.id;
            const isDragging = draggingId === workspace.id;
            const showDropIndicator =
              draggingId !== null && reorder.over === workspace.id && !isDragging;
            const dropAbove = showDropIndicator && draggingIndex > index;
            const dropBelow = showDropIndicator && draggingIndex < index;
            return (
              <div
                key={workspace.id}
                data-motion-row={workspace.id}
                {...reorder.itemProps(workspace.id)}
                onClick={() => onSelect(workspace.id)}
                onContextMenu={(event) => {
                  event.preventDefault();
                  setMenu({ workspace, position: { left: event.clientX, top: event.clientY } });
                }}
                className={`group relative flex items-center gap-2 pl-5 pr-3 py-2 cursor-pointer transition-colors ${
                  isDragging ? "opacity-50" : ""
                } ${
                  dropAbove
                    ? "before:absolute before:inset-x-0 before:-top-px before:h-0.5 before:bg-accent before:content-['']"
                    : ""
                } ${
                  dropBelow
                    ? "after:absolute after:inset-x-0 after:-bottom-px after:h-0.5 after:bg-accent after:content-['']"
                    : ""
                } ${
                  isSelected
                    ? "bg-bg-active text-text-primary"
                    : "text-text-secondary hover:bg-bg-hover hover:text-text-primary"
                }`}
              >
                <span
                  className="absolute left-1 top-1/2 -translate-y-1/2 flex items-center justify-center text-text-muted opacity-0 group-hover:opacity-60 transition-opacity pointer-events-none"
                  aria-hidden="true"
                >
                  <GripIcon size={12} />
                </span>
                {isSelected && (
                  <span
                    className="absolute left-0 inset-y-0 w-[3px] bg-accent"
                    aria-hidden="true"
                  />
                )}
                <div className="flex flex-col min-w-0 flex-1">
                  <p className="text-sm font-medium truncate">{workspace.name}</p>
                  <div className="flex items-center gap-1.5 min-w-0">
                    <p
                      className={`text-[0.625rem] flex-shrink-0 ${isSelected ? "text-text-secondary" : "text-text-muted"}`}
                    >
                      {activeTaskCount} task{activeTaskCount !== 1 ? "s" : ""}
                    </p>
                    <div className="flex items-center gap-1 min-w-0 overflow-x-clip">
                      {(taskDotsByWorkspaceId.get(workspace.id) ?? []).map(
                        ({ taskId, indicator }) => (
                          <TaskIndicatorDot key={taskId} indicator={indicator} />
                        )
                      )}
                    </div>
                  </div>
                </div>

                {index <= 9 && (
                  <span
                    className="text-[0.625rem] font-mono text-text-muted/50 flex-shrink-0"
                    title={`Switch with ${shortcutLabel(`workspace.${index}`)}`}
                  >
                    {shortcutLabel(`workspace.${index}`)}
                  </span>
                )}
              </div>
            );
          })}
        </ListMotion>
      </div>

      {/* Footer: automations, resources and global settings */}
      <div className="flex-shrink-0 border-t border-border px-4 py-2 flex flex-col gap-0.5">
        <button
          onClick={onOpenAutomations}
          aria-label={automationsNeedAttention ? "Automations (needs attention)" : "Automations"}
          title={
            automationsNeedAttention ? "Automations: something needs your attention" : "Automations"
          }
          className="w-full min-w-0 flex items-center gap-2 px-2 py-1.5 rounded-lg text-text-muted hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer text-xs"
        >
          <AutomationIcon size={14} />
          Automations
          {automationsNeedAttention && (
            <span aria-hidden="true" className="ml-auto w-1.5 h-1.5 rounded-full bg-warning" />
          )}
        </button>
        <ResourceMonitor tasks={tasks} workspaces={workspaces} onOpenTask={onOpenTask} />
        <button
          onClick={onOpenSettings}
          className="w-full min-w-0 flex items-center gap-2 px-2 py-1.5 rounded-lg text-text-muted hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer text-xs"
          title={`Settings (${shortcutLabel("app.settings")})`}
        >
          <GearIcon size={14} />
          Settings
          <kbd className="ml-auto text-text-muted/50">{shortcutLabel("app.settings")}</kbd>
          {doctorSeverity && doctorSeverity !== "ok" && (
            <span
              className={`ml-auto w-1.5 h-1.5 rounded-full ${
                doctorSeverity === "error" ? "bg-danger" : "bg-warning"
              }`}
              title={
                doctorSeverity === "error"
                  ? "Something this setup needs is missing"
                  : "Something worth a look"
              }
            />
          )}
        </button>
      </div>

      {menu && (
        <ContextMenu
          label={menu.workspace.name}
          position={menu.position}
          actions={[{ label: "Edit workspace", run: () => setEditWorkspace(menu.workspace) }]}
          onPick={({ run }) => {
            setMenu(null);
            run();
          }}
          onDismiss={dismissMenu}
          onClose={dismissMenu}
        />
      )}

      <AddWorkspaceModal
        open={addOpen}
        onClose={closeAdd}
        onAdd={async (workspace) => {
          await onAdd(workspace);
          closeAdd();
        }}
        workspaces={workspaces}
        defaultLinearApiKey={defaultLinearApiKey}
      />

      {editWorkspace && (
        <EditWorkspaceModal
          open={!!editWorkspace}
          onClose={() => setEditWorkspace(null)}
          workspace={editWorkspace}
          workspaces={workspaces}
          defaultLinearApiKey={defaultLinearApiKey}
          onSave={onUpdate}
          onRequestDelete={() => {
            setRemoveWorkspace(editWorkspace);
            setEditWorkspace(null);
          }}
        />
      )}

      {removeWorkspace && (
        <RemoveWorkspaceModal
          open={!!removeWorkspace}
          onClose={() => setRemoveWorkspace(null)}
          workspace={removeWorkspace}
          vault={vault}
          tasks={tasks.filter((t) => t.workspaceId === removeWorkspace.id)}
          onConfirm={(options) => onRemove(removeWorkspace.id, options)}
        />
      )}
    </aside>
  );
}
