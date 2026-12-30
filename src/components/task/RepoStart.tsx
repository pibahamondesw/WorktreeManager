import { useEffect, useState, useSyncExternalStore } from "react";
import type { RepoStartInfo } from "../../services/operations";
import {
  dismissRepoStart,
  getRepoStarts,
  isStartActive,
  RepoStartState,
  subscribeRepoStarts,
} from "../../services/repoStart";
import { scriptSession } from "../../services/repoScripts";
import { ChatQuote, scriptQuote } from "../chat/chatQuotes";
import { Button } from "../ui/Button";
import { ChevronDownIcon, CloseIcon, PlayIcon, StopIcon } from "../ui/Icons";
import { ScriptOutput } from "./ScriptOutput";

export interface StartControls {
  list: (taskId: string) => Promise<RepoStartInfo[]>;
  start: (
    taskId: string,
    repoId: string,
    options?: { reviewed?: string; variant?: string }
  ) => Promise<unknown>;
  stop: (taskId: string, repoId: string) => Promise<unknown>;
  stopAll: (taskId: string) => Promise<unknown>;
}

const useRepoStarts = (taskId: string) =>
  useSyncExternalStore(subscribeRepoStarts, () => getRepoStarts(taskId));

/** Read again when the window regains focus, since the config may have been edited elsewhere. */
function useStartableRepos(taskId: string, controls: StartControls) {
  const [repos, setRepos] = useState<RepoStartInfo[]>([]);
  useEffect(() => {
    let current = true;
    const load = () =>
      void controls.list(taskId).then(
        (listed) => current && setRepos(listed),
        () => undefined
      );
    load();
    window.addEventListener("focus", load);
    return () => {
      current = false;
      window.removeEventListener("focus", load);
    };
  }, [taskId, controls]);
  return repos;
}

export function RepoStartButtons({
  taskId,
  repoCount,
  controls,
  onError,
}: {
  taskId: string;
  repoCount: number;
  controls: StartControls;
  onError: (message: string | null) => void;
}) {
  const repos = useStartableRepos(taskId, controls);
  const starts = useRepoStarts(taskId);
  const [choices, setChoices] = useState<Record<string, string>>({});
  return repos.map(({ repoId, repoName, variants = [] }) => {
    const key = `${taskId}:${repoId}`;
    const selected = variants.includes(choices[key]) ? choices[key] : variants[0];
    const start = starts.find((item) => item.repoId === repoId);
    const active = isStartActive(start);
    const action = active ? "Stop" : "Start";
    const variant = active ? start?.variant : selected;
    const caption = repoCount > 1 ? [repoName, variant].filter(Boolean).join(" · ") : variant;
    const label = `${action} ${caption ?? repoName}`;
    const toggle = () => {
      onError(null);
      (active ? controls.stop(taskId, repoId) : controls.start(taskId, repoId, { variant })).catch(
        (error) => onError(error instanceof Error ? error.message : String(error))
      );
    };
    return (
      <div key={repoId} className="inline-flex items-center rounded-lg bg-bg-tertiary">
        <Button
          variant="ghost"
          size="xs"
          disabled={start?.status === "stopping"}
          aria-label={label}
          title={label}
          onClick={toggle}
        >
          {active ? (
            <StopIcon className="shrink-0 fill-current text-danger" />
          ) : (
            <PlayIcon className="shrink-0 fill-current text-success" />
          )}
          {caption && <span className="max-w-40 truncate">{caption}</span>}
        </Button>
        {!active && variants.length > 1 && (
          <label className="relative grid size-6 place-items-center rounded-lg text-text-secondary hover:bg-bg-hover focus-within:ring-1 focus-within:ring-accent">
            <span className="absolute left-0 h-3 border-l border-border" />
            <ChevronDownIcon size={12} />
            <select
              aria-label={`Start variant for ${repoName}`}
              title={`Start variant for ${repoName}`}
              className="absolute inset-0 size-full cursor-pointer opacity-0"
              value={selected}
              onChange={(event) => setChoices({ ...choices, [key]: event.target.value })}
            >
              {variants.map((name) => (
                <option key={name} value={name}>
                  {name}
                </option>
              ))}
            </select>
          </label>
        )}
      </div>
    );
  });
}

export function RepoStartProgress({
  taskId,
  controls,
  onQuote,
}: {
  taskId: string;
  controls: StartControls;
  /** Absent when no conversation's composer can take a quote of the output. */
  onQuote?: (quote: ChatQuote) => void;
}) {
  const starts = useRepoStarts(taskId);
  if (!starts.length) return null;
  return (
    <ul className="px-4 py-2 space-y-1 text-xs text-text-secondary select-text">
      {starts.map((start) => (
        <RepoStartRow
          key={start.repoId}
          taskId={taskId}
          start={start}
          controls={controls}
          onQuote={onQuote}
        />
      ))}
    </ul>
  );
}

function RepoStartRow({
  taskId,
  start,
  controls,
  onQuote,
}: {
  taskId: string;
  start: RepoStartState;
  controls: StartControls;
  onQuote?: (quote: ChatQuote) => void;
}) {
  const { repoId, repoName, status, run, message, script, reviewed } = start;
  const [showOutput, setShowOutput] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const active = isStartActive(start);
  const hasOutput = run > 0 && status !== "waiting";
  const approve = () => {
    setError(null);
    controls
      .start(taskId, repoId, { reviewed, variant: start.variant })
      .catch((reason) => setError(reason instanceof Error ? reason.message : String(reason)));
  };
  return (
    <li>
      <div className="flex items-center gap-2">
        <span role="status" className={status === "error" ? "text-danger" : undefined}>
          {repoName} · {start.variant ?? "Start script"} · {status}
        </span>
        {status === "waiting" && (
          <Button variant="ghost" size="xs" onClick={approve}>
            Approve and start
          </Button>
        )}
        {hasOutput && (
          <Button variant="ghost" size="xs" onClick={() => setShowOutput((shown) => !shown)}>
            {showOutput ? "Hide output" : "Output"}
          </Button>
        )}
        {!active && (
          <button
            type="button"
            aria-label={`Dismiss ${repoName} start script`}
            title={`Dismiss ${repoName} start script`}
            className="ml-auto shrink-0 rounded text-text-muted hover:text-text-primary cursor-pointer"
            onClick={() => dismissRepoStart(taskId, repoId)}
          >
            <CloseIcon size={14} />
          </button>
        )}
      </div>
      {script && <pre className="mt-1 whitespace-pre-wrap break-words font-mono">{script}</pre>}
      {message && <p className="text-danger break-words">{message}</p>}
      {error && (
        <p role="alert" className="text-danger break-words">
          {error}
        </p>
      )}
      {showOutput && hasOutput && (
        <div className="mt-1">
          <ScriptOutput
            taskId={taskId}
            session={scriptSession("start", repoId)}
            running={active}
            generation={run}
            onQuote={onQuote && ((text) => onQuote(scriptQuote(text, `${repoName} start`)))}
          />
        </div>
      )}
    </li>
  );
}
