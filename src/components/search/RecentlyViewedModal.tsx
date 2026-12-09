import { useEffect, useMemo, useRef, useState } from "react";
import { NavigationEntry, recentlyViewedTasks } from "../../navigation/history";
import { Task, Workspace } from "../../types";
import { Badge } from "../ui/Badge";
import { Modal } from "../ui/Modal";

interface RecentlyViewedModalProps {
  open: boolean;
  onClose: () => void;
  visits: NavigationEntry[];
  tasks: Task[];
  workspaces: Workspace[];
  selectedWorkspaceId: string | null;
  openedTaskId: string | null;
  onSelect: (task: Task) => void;
}

export function RecentlyViewedModal({
  open,
  onClose,
  visits,
  tasks,
  workspaces,
  selectedWorkspaceId,
  openedTaskId,
  onSelect,
}: RecentlyViewedModalProps) {
  const recent = useMemo(
    () => (open ? recentlyViewedTasks(visits, tasks, openedTaskId) : []),
    [open, visits, tasks, openedTaskId]
  );
  const [activeIndex, setActiveIndex] = useState(0);
  const [wasOpen, setWasOpen] = useState(open);
  if (wasOpen !== open) {
    setWasOpen(open);
    setActiveIndex(0);
  }
  const contentRef = useRef<HTMLDivElement>(null);
  const rowRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const workspaceNames = useMemo(
    () => new Map(workspaces.map((workspace) => [workspace.id, workspace.name])),
    [workspaces]
  );

  useEffect(() => {
    if (open) rowRefs.current[activeIndex]?.focus();
  }, [open, activeIndex, recent]);

  useEffect(() => {
    if (!open) return;
    const isTopDialog = () => {
      const dialogs = document.querySelectorAll('[role="dialog"]');
      return dialogs[dialogs.length - 1] === contentRef.current?.closest('[role="dialog"]');
    };
    const select = (task: Task | undefined) => {
      if (!task) return;
      onClose();
      onSelect(task);
    };
    const handleKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing) return;
      if (event.metaKey || event.ctrlKey || event.altKey || !isTopDialog()) return;
      const moves: Record<string, number> = { ArrowDown: 1, ArrowUp: -1 };
      if (event.key in moves && recent.length > 0) {
        event.preventDefault();
        setActiveIndex((index) => (index + moves[event.key] + recent.length) % recent.length);
      } else if (event.key === "Enter") {
        event.preventDefault();
        select(recent[activeIndex]);
      } else if (/^[0-9]$/.test(event.key)) {
        event.preventDefault();
        select(recent[Number(event.key)]);
      }
    };
    document.addEventListener("keydown", handleKey);
    return () => document.removeEventListener("keydown", handleKey);
  }, [open, recent, activeIndex, onClose, onSelect]);

  return (
    <Modal open={open} onClose={onClose} title="Recently viewed" wide trapFocus>
      <div ref={contentRef}>
        {recent.length === 0 ? (
          <p className="text-sm text-text-muted text-center py-10">No recently viewed tasks</p>
        ) : (
          <ul className="py-2">
            {recent.map((task, index) => (
              <li key={task.id}>
                <button
                  type="button"
                  ref={(row) => {
                    rowRefs.current[index] = row;
                  }}
                  data-active={index === activeIndex ? "true" : undefined}
                  onFocus={() => setActiveIndex(index)}
                  onMouseMove={() => setActiveIndex(index)}
                  onClick={() => {
                    onClose();
                    onSelect(task);
                  }}
                  className={`w-full text-left px-4 py-2 flex items-center gap-3 cursor-pointer transition-colors ${
                    index === activeIndex ? "bg-bg-hover" : "hover:bg-bg-hover/50"
                  }`}
                >
                  <span className="text-xs font-mono text-text-muted/40 flex-shrink-0 w-4 text-right">
                    {index}
                  </span>
                  {task.linearIssueIdentifier && (
                    <span className="text-xs font-mono text-text-muted flex-shrink-0">
                      {task.linearIssueIdentifier}
                    </span>
                  )}
                  <span className="flex-1 min-w-0 text-sm text-text-primary truncate">
                    {task.linearIssueTitle || task.branchName}
                  </span>
                  {task.workspaceId !== selectedWorkspaceId &&
                    workspaceNames.has(task.workspaceId) && (
                      <Badge>{workspaceNames.get(task.workspaceId)!}</Badge>
                    )}
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>
    </Modal>
  );
}
