import { ReactNode } from "react";
import { DeleteOutcome, DeleteRequest } from "../../services/deletion";
import { SCRIPT_SOURCE_LABELS } from "../../services/repoScripts";
import { Button } from "./Button";

interface DeleteOutcomeViewProps {
  outcome: DeleteOutcome;
  deleting: boolean;
  onRetry: (request: DeleteRequest) => void;
  onDismiss: () => void;
  compact?: boolean;
}

export function DeleteOutcomeView({
  outcome,
  deleting,
  onRetry,
  onDismiss,
  compact,
}: DeleteOutcomeViewProps) {
  const textSize = compact ? "text-xs" : "text-sm";
  const detailSize = compact ? "text-[0.625rem]" : "text-xs";
  const cancel = (label = "Cancel") => (
    <Button onClick={onDismiss} disabled={deleting} variant="ghost" size="sm">
      {label}
    </Button>
  );

  if (outcome.kind === "deleted")
    return (
      <div className="space-y-2 select-text">
        <p className={`${textSize} text-text-secondary`}>Deleted with warnings:</p>
        <ul className={`${detailSize} text-warning list-disc pl-4 space-y-1`}>
          {outcome.warnings.map((warning, index) => (
            <li key={index}>{warning.message}</li>
          ))}
        </ul>
        <Actions>{cancel("Done")}</Actions>
      </div>
    );

  if (outcome.kind === "failed")
    return (
      <div className="space-y-2 select-text">
        <p
          className={`${textSize} text-danger leading-relaxed whitespace-pre-wrap wrap-break-word`}
        >
          {outcome.message}
        </p>
        <div className="flex items-center justify-between gap-3">
          {outcome.canRemoveFromApp && (
            <span className={`${textSize} text-text-secondary`}>Remove from app anyway?</span>
          )}
          <Actions>
            {cancel()}
            {outcome.canRemoveFromApp && (
              <Button
                onClick={() => onRetry({ deleteWorktrees: false })}
                disabled={deleting}
                variant="danger"
                size="sm"
              >
                Remove
              </Button>
            )}
          </Actions>
        </div>
      </div>
    );

  return (
    <div className="space-y-2 select-text">
      <p
        className={`${textSize} leading-relaxed ${outcome.teardown === "failed" ? "text-danger" : "text-text-secondary"}`}
      >
        {outcome.message}
      </p>
      {outcome.scripts.map((script) => (
        <div key={script.repoName} className="space-y-1">
          <p className={`${detailSize} text-text-muted`}>
            {script.repoName} · {SCRIPT_SOURCE_LABELS[script.source]}
          </p>
          <pre
            className={`max-h-32 overflow-auto rounded-md border border-border bg-bg-tertiary p-2 ${detailSize} font-mono whitespace-pre-wrap`}
          >
            {script.script}
          </pre>
        </div>
      ))}
      <Actions>
        {cancel()}
        <Button
          onClick={() => onRetry({ deleteWorktrees: true, teardown: { skipTeardown: true } })}
          disabled={deleting}
          variant="danger-ghost"
          size="sm"
        >
          Delete without teardown
        </Button>
        {outcome.teardown === "approval" && (
          <Button
            onClick={() => onRetry({ deleteWorktrees: true, teardown: { approveTeardown: true } })}
            disabled={deleting}
            variant="danger"
            size="sm"
          >
            Run and delete
          </Button>
        )}
      </Actions>
    </div>
  );
}

function Actions({ children }: { children: ReactNode }) {
  return <div className="flex justify-end gap-2 flex-shrink-0 ml-auto">{children}</div>;
}
