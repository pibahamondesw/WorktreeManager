import { useState } from "react";
import {
  AutomationReference,
  archiveAutomation,
  listAutomationReferences,
} from "../../services/automations";
import { Button } from "../ui/Button";
import { InlineConfirmation } from "../ui/InlineConfirmation";

interface AutomationArchiveProps {
  name: string;
  disabled: boolean;
  onArchived: () => void;
}

/** Archives the automation once the owner confirms, after naming the automations that mention it. */
export function AutomationArchive({ name, disabled, onArchived }: AutomationArchiveProps) {
  const [references, setReferences] = useState<AutomationReference[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const ask = async () => {
    setError(null);
    try {
      setReferences(await listAutomationReferences(name));
    } catch (reason) {
      setError(String(reason));
    }
  };

  const archive = async () => {
    setBusy(true);
    setError(null);
    try {
      await archiveAutomation(name);
      setReferences(null);
      onArchived();
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  };

  const keep = () => {
    setError(null);
    setReferences(null);
  };

  return (
    <>
      <Button
        variant="secondary"
        size="sm"
        hidden={references !== null}
        disabled={disabled}
        title="Pause it and hide it from the list; its files and runs stay"
        onClick={() => void ask()}
      >
        Archive
      </Button>
      {references ? (
        <InlineConfirmation
          label="Confirm archive"
          confirmLabel="Archive"
          cancelLabel="Keep"
          tone="primary"
          className="basis-full"
          busy={busy}
          error={error}
          onConfirm={() => void archive()}
          onCancel={keep}
        >
          Archive {name}? It is paused and leaves the list; its files and runs stay.
          {references.length > 0 && (
            <ul className="text-warning select-text">
              {references.map(({ automation, files }) => (
                <li key={automation}>
                  {automation} mentions it in {files.join(", ")}
                </li>
              ))}
            </ul>
          )}
        </InlineConfirmation>
      ) : (
        error && (
          <p className="basis-full text-right text-xs text-danger wrap-break-word select-text">
            {error}
          </p>
        )
      )}
    </>
  );
}
