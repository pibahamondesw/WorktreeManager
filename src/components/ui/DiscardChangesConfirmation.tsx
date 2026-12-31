import { InlineConfirmation } from "./InlineConfirmation";

interface DiscardChangesConfirmationProps {
  onKeepEditing: () => void;
  onDiscard: () => void;
}

export function DiscardChangesConfirmation({
  onKeepEditing,
  onDiscard,
}: DiscardChangesConfirmationProps) {
  return (
    <InlineConfirmation
      label="Unsaved changes"
      confirmLabel="Discard"
      cancelLabel="Keep editing"
      className="shrink-0 border-t border-border px-4 py-2"
      onConfirm={onDiscard}
      onCancel={onKeepEditing}
    >
      Discard your unsaved changes?
    </InlineConfirmation>
  );
}
