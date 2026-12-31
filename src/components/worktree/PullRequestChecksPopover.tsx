import { MouseEvent, ReactNode, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { usePopoverTrigger } from "../../hooks/usePopoverTrigger";
import { fetchGithubPrChecks } from "../../services/github";
import { GithubPrCheck, GithubPrChecks, PullRequestInfo } from "../../types";
import { CheckIcon, CloseIcon, SpinnerIcon } from "../ui/Icons";
import { Popover } from "../ui/Popover";

type ChecksLoad =
  | { status: "loading" }
  | ({ status: "loaded" } & GithubPrChecks)
  | { status: "error"; message: string };

function CheckStateIcon({ state }: { state: GithubPrCheck["state"] }) {
  if (state === "passing") return <CheckIcon size={12} className="text-success flex-shrink-0" />;
  if (state === "failing") return <CloseIcon size={12} className="text-danger flex-shrink-0" />;
  if (state === "running")
    return (
      <span
        data-state="running"
        className="w-3 flex-shrink-0 inline-flex items-center justify-center"
        aria-hidden="true"
      >
        <span className="w-2 h-2 rounded-full bg-warning" />
      </span>
    );
  return <span className="w-3 flex-shrink-0 text-center text-text-muted">–</span>;
}

interface PullRequestChecksPopoverProps {
  pr: PullRequestInfo;
  label: string;
  children: ReactNode;
  onOpenError?: (msg: string) => void;
}

export function PullRequestChecksPopover({
  pr,
  label,
  children,
  onOpenError,
}: PullRequestChecksPopoverProps) {
  const { isOpen, trigger, popover } = usePopoverTrigger("dialog");
  const [load, setLoad] = useState<ChecksLoad>({ status: "loading" });
  const requestRef = useRef(0);

  const toggle = (event: MouseEvent) => {
    trigger.onClick(event);
    if (isOpen) return;
    setLoad({ status: "loading" });
    const request = ++requestRef.current;
    fetchGithubPrChecks(pr)
      .then((loaded) => {
        if (request === requestRef.current) setLoad({ status: "loaded", ...loaded });
      })
      .catch((error) => {
        if (request === requestRef.current) setLoad({ status: "error", message: String(error) });
      });
  };

  const openCheck = (url: string) => {
    openUrl(url).catch(() => onOpenError?.("Could not open the check"));
  };

  return (
    <>
      <button
        {...trigger}
        aria-label={label}
        title={label}
        onKeyDown={(event) => {
          if (event.key === "Enter" || event.key === " ") event.stopPropagation();
        }}
        onClick={toggle}
        className="pointer-events-auto inline-flex cursor-pointer rounded-md hover:opacity-80"
      >
        {children}
      </button>
      {isOpen && (
        <Popover {...popover} aria-label={`Checks for #${pr.number}`} className="w-80 p-1 text-xs">
          {load.status === "loading" && (
            <div className="flex items-center gap-2 px-2 py-1.5 text-text-muted">
              <SpinnerIcon size={12} />
              Loading checks…
            </div>
          )}
          {load.status === "error" && (
            <div className="px-2 py-1.5 text-danger select-text">{load.message}</div>
          )}
          {load.status === "loaded" && load.total === 0 && (
            <div className="px-2 py-1.5 text-text-muted">No checks reported</div>
          )}
          {load.status === "loaded" && load.checks.length < load.total && (
            <div className="px-2 py-1.5 text-text-muted">
              Showing {load.checks.length} of {load.total} checks
            </div>
          )}
          {load.status === "loaded" &&
            load.checks.map((check, index) => {
              const content = (
                <>
                  <CheckStateIcon state={check.state} />
                  <span className="truncate">{check.name}</span>
                </>
              );
              const rowClass =
                "flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-text-primary";
              return check.url ? (
                <button
                  key={`${check.name}-${index}`}
                  type="button"
                  title={`${check.name}: ${check.state}`}
                  onClick={() => openCheck(check.url!)}
                  className={`${rowClass} cursor-pointer hover:bg-bg-hover focus:bg-bg-hover focus:outline-none`}
                >
                  {content}
                </button>
              ) : (
                <div
                  key={`${check.name}-${index}`}
                  title={`${check.name}: ${check.state}`}
                  className={rowClass}
                >
                  {content}
                </div>
              );
            })}
        </Popover>
      )}
    </>
  );
}
