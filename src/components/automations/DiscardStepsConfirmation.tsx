import { useRef } from "react";
import { useLayer } from "../../hooks/useLayer";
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
  useLayer(ref, { onClose: onKeepEditing });

  return (
    <div
      ref={ref}
      role="alertdialog"
      aria-label="Unsaved changes"
      className="flex items-center gap-2 border-t border-border px-4 py-2 text-xs flex-shrink-0"
    >
      <span className="flex-1 text-text-primary">Discard your unsaved changes?</span>
      <Button autoFocus variant="ghost" className="h-7 px-2 text-xs" onClick={onKeepEditing}>
        Keep editing
      </Button>
      <Button variant="danger" className="h-7 px-2 text-xs" onClick={onDiscard}>
        Discard
      </Button>
    </div>
  );
}
