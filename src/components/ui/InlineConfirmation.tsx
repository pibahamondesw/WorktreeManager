import { ReactNode, useEffect, useId, useRef } from "react";
import { useLayer } from "../../hooks/useLayer";
import { Button } from "./Button";

interface InlineConfirmationProps {
  label: string;
  children: ReactNode;
  confirmLabel: string;
  cancelLabel?: string;
  tone?: "danger" | "primary";
  busy?: boolean;
  error?: string | null;
  className?: string;
  onConfirm: () => void;
  onCancel: () => void;
}

/**
 * Asks in place before an action that cannot be undone. It takes the focus and gives it back to
 * what opened it, so keep that control mounted (hidden or disabled) while this shows.
 */
export function InlineConfirmation({
  label,
  children,
  confirmLabel,
  cancelLabel = "Cancel",
  tone = "danger",
  busy = false,
  error,
  className = "",
  onConfirm,
  onCancel,
}: InlineConfirmationProps) {
  const ref = useRef<HTMLDivElement>(null);
  const messageId = useId();
  const cancelUnlessBusy = () => {
    if (!busy) onCancel();
  };
  useLayer(ref, { onClose: cancelUnlessBusy });

  useEffect(() => {
    if (busy) ref.current?.focus();
  }, [busy]);

  return (
    <div
      ref={ref}
      role="alertdialog"
      aria-label={label}
      aria-describedby={messageId}
      aria-busy={busy}
      tabIndex={-1}
      className={`flex flex-wrap items-center gap-2 text-xs outline-none ${className}`}
    >
      <div id={messageId} className="min-w-48 flex-1 text-text-secondary">
        {children}
      </div>
      <div className="ml-auto flex shrink-0 gap-2">
        <Button autoFocus variant="ghost" size="sm" disabled={busy} onClick={onCancel}>
          {cancelLabel}
        </Button>
        <Button variant={tone} size="sm" loading={busy} onClick={onConfirm}>
          {confirmLabel}
        </Button>
      </div>
      {error && (
        <p role="alert" className="basis-full text-danger wrap-break-word select-text">
          {error}
        </p>
      )}
    </div>
  );
}
