import { useEffect, useRef } from "react";
import { Button } from "../ui/Button";

interface DiscardStepsConfirmationProps {
  onKeepEditing: () => void;
  onDiscard: () => void;
}

export function DiscardStepsConfirmation({
  onKeepEditing,
  onDiscard,
}: DiscardStepsConfirmationProps) {
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const previous = document.activeElement;
    ref.current?.querySelector("button")?.focus();
    return () => {
      const focusMoved = document.activeElement !== document.body;
      if (!focusMoved && previous instanceof HTMLElement) previous.focus();
    };
  }, []);

  return (
    <div
      ref={ref}
      role="alertdialog"
      aria-label="Unsaved changes"
      className="flex items-center gap-2 border-t border-border px-4 py-2 text-xs flex-shrink-0"
    >
      <span className="flex-1 text-text-primary">Discard your unsaved changes?</span>
      <Button variant="ghost" className="h-7 px-2 text-xs" onClick={onKeepEditing}>
        Keep editing
      </Button>
      <Button variant="danger" className="h-7 px-2 text-xs" onClick={onDiscard}>
        Discard
      </Button>
    </div>
  );
}
