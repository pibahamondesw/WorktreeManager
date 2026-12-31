import { useEditorOcclusion } from "../../hooks/useEditorOcclusion";
import { usePopoverTrigger } from "../../hooks/usePopoverTrigger";
import { useResourceSnapshot } from "../../hooks/useResourceSnapshot";
import { busyTasks, formatMemory, ResourceSnapshot } from "../../services/resources";
import { Task, Workspace } from "../../types";
import { CloseIcon, ResourcesIcon } from "../ui/Icons";
import { Popover } from "../ui/Popover";

interface ResourceMonitorProps {
  tasks: Task[];
  workspaces: Workspace[];
  onOpenTask: (task: Task) => void;
}

export function ResourceMonitor({ tasks, workspaces, onOpenTask }: ResourceMonitorProps) {
  const { isOpen, trigger, popover } = usePopoverTrigger("dialog");
  const { snapshot, error } = useResourceSnapshot(isOpen, tasks);
  useEditorOcclusion(isOpen);

  const openTask = (task: Task) => {
    popover.onClose();
    onOpenTask(task);
  };

  return (
    <>
      <button
        {...trigger}
        className="w-full min-w-0 flex items-center gap-2 px-2 py-1.5 rounded-lg text-text-muted hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer text-xs"
        title="Resources"
      >
        <ResourcesIcon size={14} />
        Resources
      </button>
      {isOpen && (
        <Popover {...popover} size="panel" side="above" aria-label="Resources" className="w-80 p-4">
          <div className="flex items-center justify-between mb-3">
            <h2 className="text-sm font-medium text-text-primary">Resources</h2>
            <button
              autoFocus
              type="button"
              aria-label="Close resources"
              onClick={popover.onClose}
              className="text-text-muted hover:text-text-primary cursor-pointer"
            >
              <CloseIcon size={14} />
            </button>
          </div>
          {error ? (
            <p role="alert" className="text-sm text-danger select-text">
              {error}
            </p>
          ) : snapshot ? (
            <ResourceTable
              snapshot={snapshot}
              tasks={tasks}
              workspaces={workspaces}
              onOpenTask={openTask}
            />
          ) : (
            <p className="text-sm text-text-muted">Measuring…</p>
          )}
        </Popover>
      )}
    </>
  );
}

function ResourceTable({
  snapshot,
  tasks,
  workspaces,
  onOpenTask,
}: {
  snapshot: ResourceSnapshot;
  tasks: Task[];
  workspaces: Workspace[];
  onOpenTask: (task: Task) => void;
}) {
  const rows = busyTasks(snapshot).flatMap((usage) => {
    const task = tasks.find((candidate) => candidate.id === usage.taskId);
    return task ? [{ usage, task }] : [];
  });
  return (
    <>
      <p className="text-xs text-text-muted mb-3 tabular-nums">
        System memory {formatMemory(snapshot.usedMemoryBytes)} of{" "}
        {formatMemory(snapshot.totalMemoryBytes)}
      </p>
      {rows.length ? (
        <ul className="flex flex-col gap-0.5 max-h-80 overflow-y-auto -mx-2">
          {rows.map(({ usage, task }) => (
            <li key={task.id}>
              <button
                type="button"
                onClick={() => onOpenTask(task)}
                className="w-full min-w-0 flex items-center gap-3 px-2 py-1.5 rounded-lg text-left hover:bg-bg-hover cursor-pointer"
              >
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-xs text-text-primary">
                    {task.linearIssueTitle ?? task.branchName}
                  </span>
                  <span className="block truncate text-[0.625rem] text-text-muted">
                    {workspaces.find((workspace) => workspace.id === task.workspaceId)?.name}
                  </span>
                </span>
                <span className="text-xs text-text-secondary tabular-nums">
                  {Math.round(usage.cpuPercent)}%
                </span>
                <span className="w-16 text-right text-xs text-text-secondary tabular-nums">
                  {formatMemory(usage.memoryBytes)}
                </span>
              </button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-sm text-text-muted">No task is running processes.</p>
      )}
    </>
  );
}
