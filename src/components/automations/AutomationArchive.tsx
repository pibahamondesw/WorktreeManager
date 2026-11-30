import { useState } from "react";
import {
  AutomationReference,
  archiveAutomation,
  listAutomationReferences,
} from "../../services/automations";
import { Button } from "../ui/Button";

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

  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  };

  const confirm = () => run(async () => setReferences(await listAutomationReferences(name)));

  const archive = () =>
    run(async () => {
      await archiveAutomation(name);
      setReferences(null);
      onArchived();
    });

  if (!references)
    return (
      <>
        <Button
          variant="secondary"
          className="h-7 px-3 text-xs"
          loading={busy}
          disabled={disabled}
          title="Pause it and hide it from the list; its files and runs stay"
          onClick={() => void confirm()}
        >
          Archive
        </Button>
        {error && (
          <p className="basis-full text-right text-xs text-danger break-words select-text">
            {error}
          </p>
        )}
      </>
    );

  return (
    <div
      className="flex basis-full flex-wrap items-center justify-end gap-2 text-xs"
      aria-label="Confirm archive"
    >
      <span className="text-text-secondary">
        Archive {name}? It is paused and leaves the list; its files and runs stay.
      </span>
      {references.length > 0 && (
        <ul className="basis-full text-right text-warning select-text">
          {references.map(({ automation, files }) => (
            <li key={automation}>
              {automation} mentions it in {files.join(", ")}
            </li>
          ))}
        </ul>
      )}
      <Button
        variant="ghost"
        className="h-7 px-3 text-xs"
        disabled={busy}
        onClick={() => setReferences(null)}
      >
        Keep
      </Button>
      <Button
        variant="primary"
        className="h-7 px-3 text-xs"
        loading={busy}
        onClick={() => void archive()}
      >
        Archive
      </Button>
      {error && (
        <p className="basis-full text-right text-danger break-words select-text">{error}</p>
      )}
    </div>
  );
}
