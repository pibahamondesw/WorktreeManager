import { useShortcutLabels } from "../../shortcuts/runtime";
import { MouseEvent, ReactNode, useCallback, useState } from "react";
import { Button } from "../ui/Button";
import { EditorPicker } from "../ui/EditorPicker";
import {
  RefreshIcon,
  PlusIcon,
  SearchIcon,
  SidebarIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  RecentIcon,
} from "../ui/Icons";
import { tooltip } from "../ui/tooltip";
import { Menu, MenuItem } from "../ui/Menu";
import { Point } from "../ui/popoverPlacement";
import { EditorApp } from "../../types";
import { NavigationDirection, NavigationEntry } from "../../navigation/history";

export interface HistoryLocation {
  label: string;
  index: number;
  entry: NavigationEntry;
}

interface HistoryMenu {
  label: string;
  position: Point;
  locations: HistoryLocation[];
}

interface WorktreeListHeaderProps {
  workspaceName: string;
  taskCount: number;
  repoCount: number;
  projectFilter?: ReactNode;
  editorApp: EditorApp;
  onEditorChange: (editor: EditorApp) => void;
  onRefresh: () => void;
  refreshing: boolean;
  onNewTask: () => void;
  onOpenSearch: () => void;
  sidebarCollapsed: boolean;
  onExpandSidebar: () => void;
  canGoBack: boolean;
  canGoForward: boolean;
  onGoBack: () => void;
  onGoForward: () => void;
  locationsToward: (direction: NavigationDirection) => HistoryLocation[];
  onGoToLocation: (index: number, entry: NavigationEntry) => void;
  onOpenRecentlyViewed: () => void;
}

export function WorktreeListHeader({
  workspaceName,
  taskCount,
  repoCount,
  projectFilter,
  editorApp,
  onEditorChange,
  onRefresh,
  refreshing,
  onNewTask,
  onOpenSearch,
  sidebarCollapsed,
  onExpandSidebar,
  canGoBack,
  canGoForward,
  onGoBack,
  onGoForward,
  locationsToward,
  onGoToLocation,
  onOpenRecentlyViewed,
}: WorktreeListHeaderProps) {
  const shortcutLabel = useShortcutLabels();
  const [historyMenu, setHistoryMenu] = useState<HistoryMenu | null>(null);
  const closeHistoryMenu = useCallback(() => setHistoryMenu(null), []);
  const openHistoryMenu =
    (direction: NavigationDirection, label: string) => (event: MouseEvent) => {
      event.preventDefault();
      const locations = locationsToward(direction);
      if (locations.length === 0) return;
      setHistoryMenu({
        label,
        position: { left: event.clientX, top: event.clientY },
        locations,
      });
    };
  return (
    <>
      <div
        className="flex items-center justify-between flex-wrap gap-2 px-6 min-h-12 py-2 border-b border-border flex-shrink-0"
        data-drag-region
      >
        <div className="flex items-center gap-3 min-w-0 flex-wrap">
          {sidebarCollapsed && (
            <>
              <button
                type="button"
                onClick={onExpandSidebar}
                className="w-6 h-6 flex items-center justify-center rounded-md text-text-muted hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer"
                {...tooltip("Expand sidebar", shortcutLabel("app.sidebar"))}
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
          <div className="flex items-center gap-0.5">
            <HistoryButton
              title="Previous location"
              shortcut={shortcutLabel("app.history.back")}
              disabled={!canGoBack}
              onClick={onGoBack}
              onContextMenu={openHistoryMenu(-1, "Previous locations")}
            >
              <ChevronLeftIcon size={14} />
            </HistoryButton>
            <HistoryButton
              title="Next location"
              shortcut={shortcutLabel("app.history.forward")}
              disabled={!canGoForward}
              onClick={onGoForward}
              onContextMenu={openHistoryMenu(1, "Next locations")}
            >
              <ChevronRightIcon size={14} />
            </HistoryButton>
            <HistoryButton
              title="Recently viewed"
              shortcut={shortcutLabel("app.history.recent")}
              onClick={onOpenRecentlyViewed}
            >
              <RecentIcon size={14} />
            </HistoryButton>
          </div>
          <h2 className="text-sm font-semibold text-text-primary">{workspaceName}</h2>
          <span className="text-xs text-text-muted">
            {taskCount} task{taskCount !== 1 ? "s" : ""}
            {repoCount > 1 ? ` · ${repoCount} repos` : ""}
          </span>
          <button
            type="button"
            onClick={onOpenSearch}
            className="w-6 h-6 flex items-center justify-center rounded-md text-text-muted hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer"
            {...tooltip("Search tasks and commands", shortcutLabel("app.search"))}
          >
            <SearchIcon />
          </button>
        </div>
        <div className="flex items-center gap-2">
          {projectFilter}
          <EditorPicker value={editorApp} onChange={onEditorChange} />
          <button
            type="button"
            onClick={onRefresh}
            className="w-8 h-8 flex items-center justify-center rounded-lg text-text-muted hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer"
            {...tooltip("Refresh tasks", shortcutLabel("list.refresh"))}
          >
            <RefreshIcon className={refreshing ? "motion-spin-steps" : ""} />
          </button>
          <Button onClick={onNewTask} size="md">
            <PlusIcon />
            New task
            <kbd className="ml-1 text-[0.625rem] opacity-50 font-mono">
              {shortcutLabel("list.new")}
            </kbd>
          </Button>
        </div>
      </div>
      {historyMenu && (
        <Menu
          aria-label={historyMenu.label}
          anchor={historyMenu.position}
          onClose={closeHistoryMenu}
        >
          {historyMenu.locations.map(({ label, index, entry }) => (
            <MenuItem key={index} onPick={() => onGoToLocation(index, entry)}>
              {label}
            </MenuItem>
          ))}
        </Menu>
      )}
    </>
  );
}

function HistoryButton({
  title,
  shortcut,
  disabled,
  onContextMenu,
  onClick,
  children,
}: {
  title: string;
  shortcut: string;
  disabled?: boolean;
  onContextMenu?: (event: MouseEvent) => void;
  onClick: () => void;
  children: React.ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      onContextMenu={onContextMenu}
      disabled={disabled}
      {...tooltip(title, shortcut)}
      className="w-6 h-6 flex items-center justify-center rounded-md text-text-muted hover:text-text-primary hover:bg-bg-hover transition-colors cursor-pointer disabled:opacity-30 disabled:cursor-default disabled:hover:text-text-muted disabled:hover:bg-transparent"
    >
      {children}
    </button>
  );
}
