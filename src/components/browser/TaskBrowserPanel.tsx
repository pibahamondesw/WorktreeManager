import {
  KeyboardEvent,
  ReactNode,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { MAX_SHARE, MIN_SHARE, useBrowserShare } from "../../hooks/useBrowserShare";
import { observeResize } from "../../observeResize";
import {
  actInTaskBrowser,
  browserPresentation,
  closeTaskBrowser,
  onTaskBrowserChange,
  openInTaskBrowser,
  openTaskPageInDefaultBrowser,
  reportBrowserError,
  taskBrowserPage,
  typedWebUrl,
} from "../../services/taskBrowser";
import {
  ChevronLeftIcon,
  ChevronRightIcon,
  CloseIcon,
  ExternalLinkIcon,
  RefreshIcon,
} from "../ui/Icons";

/** The page is drawn over what is below the toolbar, so only native tooltips stay visible there. */
function ToolbarButton({
  label,
  onClick,
  disabled = false,
  children,
}: {
  label: string;
  disabled?: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      onClick={onClick}
      disabled={disabled}
      className="flex size-6 shrink-0 items-center justify-center rounded text-text-muted enabled:hover:bg-bg-hover enabled:hover:text-text-primary enabled:cursor-pointer disabled:opacity-40"
    >
      {children}
    </button>
  );
}

/** Shows where the page is; typing another address and pressing Enter goes there. */
function AddressField({ taskId, url }: { taskId: string; url: string }) {
  const [typed, setTyped] = useState<string | null>(null);
  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      event.currentTarget.blur();
    }
    if (event.key !== "Enter") return;
    const address = typedWebUrl(event.currentTarget.value);
    if (!address) return reportBrowserError(taskId, "Enter a web address");
    openInTaskBrowser(taskId, address);
    event.currentTarget.blur();
  };
  return (
    <input
      aria-label="Address"
      title={url}
      value={typed ?? url}
      spellCheck={false}
      autoCapitalize="off"
      autoCorrect="off"
      onFocus={(event) => event.currentTarget.select()}
      onChange={(event) => setTyped(event.target.value)}
      onBlur={() => setTyped(null)}
      onKeyDown={onKeyDown}
      className="flex-1 min-w-0 h-6 rounded border border-transparent bg-transparent px-1.5 truncate text-xs text-text-secondary outline-none hover:border-border focus:border-accent focus:text-text-primary"
    />
  );
}

/** Reserves the place of the task's page, which the backend draws over it once it loads. */
function PageArea({ taskId, children }: { taskId: string; children: ReactNode }) {
  const area = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const element = area.current!;
    const bounds = () => {
      const { x, y, width, height } = element.getBoundingClientRect();
      return { x, y, width, height };
    };
    const lease = browserPresentation.attach(taskId, "browser", bounds(), (error) =>
      reportBrowserError(taskId, error)
    );
    const move = () => lease.update(bounds());
    const stopObserving = observeResize(element, move);
    window.addEventListener("resize", move);
    return () => {
      stopObserving();
      window.removeEventListener("resize", move);
      lease.release();
    };
  }, [taskId]);
  return (
    <div
      ref={area}
      data-testid="browser-page"
      className="flex-1 min-h-0 flex items-center justify-center p-4 text-sm text-text-muted"
    >
      {children}
    </div>
  );
}

/** The web page opened from one of the task's links, beside the task. */
export function TaskBrowserPanel({ taskId }: { taskId: string }) {
  const page = useSyncExternalStore(onTaskBrowserChange, () => taskBrowserPage(taskId));
  const panel = useRef<HTMLElement>(null);
  const { share, startResize, nudge } = useBrowserShare(panel);
  if (!page) return null;
  const error = page.error ?? (page.failed ? "Could not load the page" : null);
  return (
    <aside
      aria-label="Browser"
      ref={panel}
      style={{ width: `${share}%` }}
      className="shrink-0 min-h-0 flex border-l border-border"
    >
      <div
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize browser"
        aria-valuenow={share}
        aria-valuemin={MIN_SHARE}
        aria-valuemax={MAX_SHARE}
        tabIndex={0}
        title="Resize browser"
        onPointerDown={startResize}
        onKeyDown={(event) => {
          if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
          event.preventDefault();
          nudge(event.key === "ArrowLeft" ? 1 : -1);
        }}
        className="w-1.5 shrink-0 cursor-col-resize hover:bg-accent/30 focus-visible:bg-accent/30 focus:outline-none transition-colors"
      />
      <div className="flex-1 min-w-0 flex flex-col">
        <div className="flex items-center gap-1 shrink-0 h-9 px-2 border-b border-border">
          <ToolbarButton
            label="Back"
            disabled={!page.canGoBack}
            onClick={() => actInTaskBrowser(taskId, "back")}
          >
            <ChevronLeftIcon />
          </ToolbarButton>
          <ToolbarButton
            label="Forward"
            disabled={!page.canGoForward}
            onClick={() => actInTaskBrowser(taskId, "forward")}
          >
            <ChevronRightIcon />
          </ToolbarButton>
          <ToolbarButton label="Reload" onClick={() => actInTaskBrowser(taskId, "reload")}>
            <RefreshIcon size={12} />
          </ToolbarButton>
          <AddressField taskId={taskId} url={page.url} />
          <ToolbarButton
            label="Open in default browser"
            onClick={() => void openTaskPageInDefaultBrowser(taskId)}
          >
            <ExternalLinkIcon size={14} />
          </ToolbarButton>
          <ToolbarButton label="Close browser" onClick={() => closeTaskBrowser(taskId)}>
            <CloseIcon size={12} />
          </ToolbarButton>
        </div>
        {error && (
          <p role="alert" className="px-3 py-1.5 text-xs text-danger select-text break-words">
            {error}
          </p>
        )}
        <PageArea taskId={taskId}>{error ? null : "Loading page…"}</PageArea>
      </div>
    </aside>
  );
}
