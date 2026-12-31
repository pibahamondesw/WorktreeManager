import { useEffect, useState } from "react";
import { useEditorOcclusion } from "../../hooks/useEditorOcclusion";
import { usePopoverTrigger } from "../../hooks/usePopoverTrigger";
import { PlanUsage, UsageWindow, usageTone, UsageTone } from "../../services/usage";
import { CloseIcon } from "../ui/Icons";
import { Popover } from "../ui/Popover";
import { PlanUsageContent } from "./PlanUsageContent";

const TONE: Record<UsageTone, string> = {
  normal: "text-text-secondary",
  warning: "text-warning",
  danger: "text-danger",
};

interface UsageIndicatorProps {
  agentLabel: string;
  label: string;
  usage: PlanUsage | null;
  primaryWindows: UsageWindow[];
  loading?: boolean;
  error?: string | null;
  updatedAt?: number | null;
  emptyMessage?: string;
  planUrl?: string;
  onRefresh: () => Promise<void>;
}

function windowLabel(window: UsageWindow): string {
  if (window.label === "Weekly limit") return "7d";
  return window.label
    .replace(/-hour limit$/, "h")
    .replace(/-day limit$/, "d")
    .replace(/-minute limit$/, "m");
}

export function UsageIndicator({
  agentLabel,
  label,
  usage,
  primaryWindows,
  loading = false,
  error,
  updatedAt,
  emptyMessage,
  planUrl,
  onRefresh,
}: UsageIndicatorProps) {
  const [refreshError, setRefreshError] = useState<string | null>(null);
  const { isOpen, trigger, popover } = usePopoverTrigger("dialog");
  const windows = usage?.windows ?? [];
  const tone = usageTone(Math.max(0, ...windows.map((window) => window.usedPercent)));
  useEditorOcclusion(isOpen);

  useEffect(() => {
    if (!isOpen) return;
    let disposed = false;
    setRefreshError(null);
    void onRefresh().catch((e: unknown) => {
      if (!disposed) setRefreshError(String(e));
    });
    return () => {
      disposed = true;
    };
  }, [isOpen, onRefresh]);

  return (
    <div data-no-drag>
      <button
        {...trigger}
        aria-label={`${agentLabel} usage and limits`}
        className={`flex items-center gap-2 rounded-md px-2 py-1 text-xs hover:bg-bg-hover cursor-pointer ${TONE[tone]}`}
      >
        <span>{label}</span>
        {primaryWindows.length ? (
          primaryWindows.map((window) => (
            <span key={window.id} className="tabular-nums">
              {windowLabel(window)} {Math.round(window.usedPercent)}%
            </span>
          ))
        ) : (
          <span className="text-text-muted">{loading ? "…" : "—"}</span>
        )}
        {tone !== "normal" && (
          <span role="status" className="rounded bg-current/10 px-1.5">
            Limit ≥80%
          </span>
        )}
      </button>
      {isOpen && (
        <Popover
          {...popover}
          size="panel"
          align="end"
          aria-label={`${agentLabel} usage`}
          className="w-80 p-4"
        >
          <div className="flex items-center justify-between mb-4">
            <h2 className="text-sm font-medium text-text-primary">{agentLabel} usage</h2>
            <button
              autoFocus
              type="button"
              aria-label={`Close ${agentLabel} usage`}
              onClick={popover.onClose}
              className="text-text-muted hover:text-text-primary cursor-pointer"
            >
              <CloseIcon size={14} />
            </button>
          </div>
          {error || refreshError || loading || windows.length || !emptyMessage ? (
            <PlanUsageContent usage={usage} error={error ?? refreshError} planUrl={planUrl} />
          ) : (
            <p className="text-sm text-text-muted">{emptyMessage}</p>
          )}
          {updatedAt && (
            <p className="mt-4 text-xs text-text-muted select-text">
              Last updated {new Date(updatedAt).toLocaleString()}
            </p>
          )}
        </Popover>
      )}
    </div>
  );
}
