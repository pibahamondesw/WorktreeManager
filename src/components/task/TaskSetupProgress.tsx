import { useEffect, useState, useSyncExternalStore } from "react";
import {
  dismissTaskSetup,
  getTaskSetup,
  markTaskSetupDetailsViewed,
  RepoSetupState,
  SETUP_STAGES,
  SetupStep,
  subscribeTaskSetup,
  TaskSetupState,
} from "../../services/taskSetup";
import { SCRIPT_SOURCE_LABELS, scriptSession } from "../../services/repoScripts";
import type { SetupRetry } from "../../services/operations";
import { CheckIcon, CloseIcon } from "../ui/Icons";
import { ScriptOutput } from "./ScriptOutput";
import { ChatQuote, scriptQuote } from "../chat/chatQuotes";

const AUTO_DISMISS_MS = 5000;

export interface SetupControls {
  rerun: (taskId: string, repoId: string, choice: SetupRetry) => Promise<unknown>;
  cancel: (taskId: string, repoId: string) => Promise<unknown>;
  /** Reads again the waiting setups lost in a restart. */
  restore: (taskId: string) => Promise<unknown>;
}

const isScriptStage = (step: SetupStep) => step.stage === "script" || step.stage === "teardown";

export function TaskSetupProgress({
  taskId,
  controls,
  onQuote,
}: {
  taskId: string;
  controls?: SetupControls;
  /** Absent when no conversation's composer can take a quote of a script's output. */
  onQuote?: (quote: ChatQuote) => void;
}) {
  const setup = useSyncExternalStore(subscribeTaskSetup, () => getTaskSetup(taskId));
  const steps = setup?.repos.flatMap((repo) => repo.steps) ?? [];
  const hasErrors = steps.some((step) => step.status === "error");
  const waiting = steps.some((step) => step.status === "waiting");
  const completedSuccessfully = !!setup && !setup.active && !hasErrors && !setup.warnings.length;
  const autoDismiss = completedSuccessfully && !setup.dismissed && !setup.detailsViewed;

  useEffect(() => {
    if (!autoDismiss) return;
    const timeout = window.setTimeout(() => dismissTaskSetup(taskId), AUTO_DISMISS_MS);
    return () => window.clearTimeout(timeout);
  }, [autoDismiss, taskId]);

  if (!setup || setup.dismissed) return null;
  const summary = hasErrors
    ? setup.active
      ? "Setup running · Errors detected"
      : "Setup completed with errors"
    : setup.active
      ? setup.opened
        ? "Workspace opened · Setup running"
        : "Setup running"
      : waiting
        ? "Setup waiting for review"
        : setup.warnings.length
          ? "Setup completed with warnings"
          : "Setup completed";

  return (
    <div
      className="relative flex items-start gap-2 px-4 py-2 text-xs text-text-secondary select-text"
      onClick={(event) => event.stopPropagation()}
      onKeyDown={(event) => event.stopPropagation()}
    >
      <details className="min-w-0 flex-1">
        <summary
          className="cursor-pointer"
          onClick={(event) => {
            if (!(event.currentTarget.parentElement as HTMLDetailsElement).open) {
              markTaskSetupDetailsViewed(taskId);
            }
          }}
        >
          <span role="status" className={hasErrors ? "text-danger" : undefined}>
            {completedSuccessfully && (
              <CheckIcon size={14} className="inline-block mr-1 align-text-bottom text-success" />
            )}
            {summary}
          </span>
        </summary>
        <SetupStepList setup={setup} taskId={taskId} controls={controls} onQuote={onQuote} />
      </details>
      {autoDismiss && (
        <div
          key={taskId}
          role="progressbar"
          aria-label="Setup notification auto-dismiss countdown"
          className="absolute bottom-0 left-0 h-0.5 w-full origin-left bg-accent"
          style={{ animation: `setup-countdown ${AUTO_DISMISS_MS}ms linear forwards` }}
        />
      )}
      <button
        type="button"
        aria-label="Dismiss setup progress"
        title="Dismiss setup progress"
        className="shrink-0 rounded text-text-muted hover:text-text-primary cursor-pointer"
        onClick={() => dismissTaskSetup(taskId)}
      >
        <CloseIcon size={14} />
      </button>
    </div>
  );
}

const isStepShown = (step: SetupStep) => step.status !== "skipped" && step.status !== "pending";

export function SetupStepList({
  setup,
  taskId,
  controls,
  onQuote,
}: {
  setup: TaskSetupState;
  taskId: string;
  controls?: SetupControls;
  onQuote?: (quote: ChatQuote) => void;
}) {
  return (
    <ul className="mt-2 space-y-1">
      {setup.repos.flatMap((repo) =>
        repo.steps
          .filter(isStepShown)
          .map((step) =>
            isScriptStage(step) ? (
              <ScriptStep
                key={`${repo.repoId}:${step.stage}`}
                taskId={taskId}
                repo={repo}
                step={step}
                controls={controls}
                onQuote={onQuote}
              />
            ) : (
              <DetectedStep
                key={`${repo.repoId}:${step.stage}`}
                taskId={taskId}
                repo={repo}
                step={step}
                controls={controls}
              />
            )
          )
      )}
      {setup.warnings.map((warning, index) => (
        <li key={index} className="text-danger">
          {warning.repoId &&
            `${setup.repos.find((repo) => repo.repoId === warning.repoId)?.repoName ?? warning.repoId} · `}
          {warning.message}
        </li>
      ))}
    </ul>
  );
}

function useStepAction() {
  const [error, setError] = useState<string | null>(null);
  const act = (action: () => Promise<unknown>) => {
    setError(null);
    action().catch((reason) => setError(reason instanceof Error ? reason.message : String(reason)));
  };
  return { error, act };
}

function DetectedStep({
  taskId,
  repo,
  step,
  controls,
}: {
  taskId: string;
  repo: RepoSetupState;
  step: SetupStep;
  controls?: SetupControls;
}) {
  const { error, act } = useStepAction();
  return (
    <li className={step.status === "error" ? "text-danger" : undefined}>
      {repo.repoName} · {SETUP_STAGES[step.stage]} · {step.status}
      {controls && step.status === "waiting" && (
        <StepAction
          onClick={() => act(() => controls.rerun(taskId, repo.repoId, "approve-detected"))}
        >
          Approve and run
        </StepAction>
      )}
      {step.message && <p className="whitespace-pre-wrap break-words">{step.message}</p>}
      {error && <p className="text-danger">{error}</p>}
    </li>
  );
}

function StepAction({ onClick, children }: { onClick: () => void; children: string }) {
  return (
    <button
      type="button"
      className="ml-2 rounded px-1.5 text-accent hover:bg-bg-hover cursor-pointer"
      onClick={onClick}
    >
      {children}
    </button>
  );
}

function ScriptStep({
  taskId,
  repo,
  step,
  controls,
  onQuote,
}: {
  taskId: string;
  repo: RepoSetupState;
  step: SetupStep;
  controls?: SetupControls;
  onQuote?: (quote: ChatQuote) => void;
}) {
  const [showOutput, setShowOutput] = useState(step.status === "running");
  const { error: actionError, act } = useStepAction();
  const running = step.status === "running";
  const isSetup = step.stage === "script";
  const session = scriptSession(isSetup ? "setup" : "teardown", repo.repoId);
  const rerun = (choice: SetupRetry) =>
    controls &&
    act(() => {
      if (choice !== "detected") setShowOutput(true);
      return controls.rerun(taskId, repo.repoId, choice);
    });

  return (
    <li className={step.status === "error" ? "text-danger" : undefined}>
      {repo.repoName} · {SETUP_STAGES[step.stage]}
      {repo.source && ` from ${SCRIPT_SOURCE_LABELS[repo.source]}`} · {step.status}
      {step.run !== undefined && (
        <StepAction onClick={() => setShowOutput((shown) => !shown)}>
          {showOutput ? "Hide output" : "Output"}
        </StepAction>
      )}
      {controls && running && isSetup && (
        <StepAction onClick={() => act(() => controls.cancel(taskId, repo.repoId))}>
          Stop
        </StepAction>
      )}
      {controls && isSetup && !running && (
        <>
          {step.status === "waiting" ? (
            <StepAction onClick={() => rerun("approve")}>Approve and run</StepAction>
          ) : (
            <StepAction onClick={() => rerun("retry")}>Run again</StepAction>
          )}
          <StepAction onClick={() => rerun("detected")}>Use detected setup</StepAction>
        </>
      )}
      {step.message && <p className="whitespace-pre-wrap break-words">{step.message}</p>}
      {actionError && <p className="text-danger">{actionError}</p>}
      {showOutput && step.run !== undefined && (
        <div className="mt-1">
          <ScriptOutput
            taskId={taskId}
            session={session}
            running={running}
            generation={step.run}
            onQuote={
              onQuote &&
              ((text) =>
                onQuote(scriptQuote(text, `${repo.repoName} ${isSetup ? "setup" : "teardown"}`)))
            }
          />
        </div>
      )}
    </li>
  );
}
