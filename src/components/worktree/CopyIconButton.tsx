import { useEffect, useRef, useState } from "react";
import { TaskActionNotifier } from "../../services/taskActions";
import { CheckIcon, CopyIcon } from "../ui/Icons";
import { tooltip } from "../ui/tooltip";

const CONFIRMATION_MS = 1200;

/** Copies and confirms in its own icon; only a failure is reported elsewhere. */
export function CopyIconButton({
  label,
  copy,
  onError,
}: {
  label: string;
  /** Resolves true when it copied; the outcome's message goes through `notify`. */
  copy: (notify: TaskActionNotifier) => Promise<boolean>;
  onError: TaskActionNotifier;
}) {
  const [copied, setCopied] = useState(false);
  const resetTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(resetTimer.current), []);

  const copyAndConfirm = async () => {
    let outcome = "";
    const succeeded = await copy((message) => (outcome = message));
    if (!succeeded) return onError(outcome);
    clearTimeout(resetTimer.current);
    setCopied(true);
    resetTimer.current = setTimeout(() => setCopied(false), CONFIRMATION_MS);
  };

  return (
    <>
      <button
        type="button"
        onClick={(event) => {
          event.stopPropagation();
          void copyAndConfirm();
        }}
        {...tooltip(label)}
        className={`rounded flex-shrink-0 transition-colors cursor-pointer group-hover:opacity-100 focus-visible:opacity-100 ${
          copied ? "text-success" : "text-text-muted hover:text-text-primary opacity-0"
        }`}
      >
        <span key={String(copied)} className={`block ${copied ? "motion-pop" : ""}`}>
          {copied ? <CheckIcon size={12} /> : <CopyIcon size={12} />}
        </span>
      </button>
      <span role="status" className="sr-only">
        {copied ? "Copied" : ""}
      </span>
    </>
  );
}
