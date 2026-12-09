import { prKey, useGithubPrStatuses } from "../../services/github";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Badge } from "../ui/Badge";
import { GithubPrStatus, PullRequestInfo } from "../../types";
import {
  CiDisplayState,
  CiStateIcon,
  PullRequestDisplayState,
  PullRequestStateIcon,
} from "../ui/Icons";
import { PullRequestChecksPopover } from "./PullRequestChecksPopover";
import { TaskTags } from "./TaskTags";

const prBadgeVariants: Record<string, "success" | "accent" | "danger" | "default"> = {
  merged: "accent",
  closed: "danger",
};

const isInactivePr = (state: string) => state === "draft" || state === "closed";

function prDisplayState(
  state: string,
  draft: boolean,
  hasConflicts: boolean
): PullRequestDisplayState {
  if (state === "merged" || state === "closed") return state;
  if (hasConflicts) return "conflicts";
  return draft ? "draft" : "open";
}

function ciDisplayState(ci: GithubPrStatus["ci"]): CiDisplayState {
  return ci === "passing" || ci === "failing" || ci === "running" ? ci : "unknown";
}

function ciLabel(status: GithubPrStatus) {
  const label = `CI ${status.ci}`;
  if (status.ci !== "running" || !status.checksTotal) return label;
  return `${label} (${status.checksDone ?? 0} of ${status.checksTotal} checks done)`;
}

function ciDoneFraction(status: GithubPrStatus) {
  return status.checksTotal ? (status.checksDone ?? 0) / status.checksTotal : 0;
}

interface PullRequestLinksProps {
  prs: PullRequestInfo[];
  onOpenError?: (msg: string) => void;
  onReady?: (pr: PullRequestInfo) => Promise<void>;
  numbersOnly?: boolean;
}

export function PullRequestLinks({
  prs,
  onOpenError,
  onReady,
  numbersOnly,
}: PullRequestLinksProps) {
  const statuses = useGithubPrStatuses();
  return prs.map((pr, index) => {
    const entry = statuses[prKey(pr)];
    const status = entry?.status;
    const state = status?.state ?? pr.state;
    const draft = status ? status.isDraft : pr.state === "draft";
    const showBadges = !numbersOnly;
    const displayState = prDisplayState(state, draft, !!status?.hasConflicts);
    return (
      <span
        key={pr.url}
        className={`inline-flex items-center gap-1 ${numbersOnly ? "flex-shrink-0 whitespace-nowrap" : "flex-wrap"}`}
      >
        <button
          type="button"
          onClick={(event) => {
            event.stopPropagation();
            openUrl(pr.url).catch(() => onOpenError?.("Could not open the pull request"));
          }}
          title={
            displayState === "open"
              ? `#${pr.number}: ${pr.title}`
              : `#${pr.number} (${displayState}): ${pr.title}`
          }
          className={`pointer-events-auto inline-flex items-center gap-1.5 transition-colors cursor-pointer ${
            isInactivePr(draft ? "draft" : state) ? "text-text-muted" : "text-accent"
          } hover:text-accent-hover`}
        >
          <PullRequestStateIcon state={displayState} className="flex-shrink-0" />#{pr.number}
          {showBadges && state !== "open" && state !== "draft" && (
            <Badge variant={prBadgeVariants[state] ?? "default"}>{state}</Badge>
          )}
        </button>
        {showBadges && status && state === "open" && draft && onReady && (
          <button
            type="button"
            disabled={entry.pendingReady}
            className="pointer-events-auto text-accent hover:text-accent-hover disabled:opacity-50 cursor-pointer"
            onKeyDown={(event) => {
              if (event.key === "Enter" || event.key === " ") event.stopPropagation();
            }}
            onClick={(event) => {
              event.stopPropagation();
              void onReady(pr).catch((error) => onOpenError?.(String(error)));
            }}
          >
            {entry.pendingReady ? "Marking ready…" : "Mark as ready"}
          </button>
        )}
        {showBadges && status && state === "open" && (
          <>
            {status.ci !== "none" && (
              <PullRequestChecksPopover pr={pr} label={ciLabel(status)} onOpenError={onOpenError}>
                <CiStateIcon
                  state={ciDisplayState(status.ci)}
                  doneFraction={ciDoneFraction(status)}
                />
              </PullRequestChecksPopover>
            )}
            <Badge
              variant={
                status.review === "approved"
                  ? "success"
                  : status.review === "changes_requested"
                    ? "danger"
                    : "default"
              }
            >
              {status.review === "approved"
                ? "Approved"
                : status.review === "changes_requested"
                  ? "Changes requested"
                  : "Review pending"}
            </Badge>
          </>
        )}
        {showBadges && <TaskTags tags={status?.labels ?? []} source="github" />}
        {index < prs.length - 1 && <span className="-ml-1 text-text-muted">,</span>}
      </span>
    );
  });
}
