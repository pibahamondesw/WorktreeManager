import { useEffect, useEffectEvent, useState } from "react";
import {
  AutomationEntry,
  MigrationPreview,
  MigrationResult,
  applyAutomationMigration,
  previewAutomationMigration,
  undoAutomationMigration,
} from "../../services/automations";
import { isCampaign } from "../../services/automationBoard";
import { migrationDiff } from "../../services/automationMigration";
import { DiffText } from "../chat/ChatItemView";
import { Button } from "../ui/Button";

interface AutomationMigrationProps {
  entry: AutomationEntry;
  onChanged: () => void;
  previewsOnOpen?: boolean;
}

/** Turns a campaign into a routine after showing the change, and back into the campaign it was. */
export function AutomationMigration({
  entry,
  onChanged,
  previewsOnOpen = false,
}: AutomationMigrationProps) {
  const [preview, setPreview] = useState<MigrationPreview | null>(null);
  const [goingBack, setGoingBack] = useState(false);
  const [problems, setProblems] = useState<string[]>([]);
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const act = async (action: () => Promise<void>) => {
    setBusy(true);
    setProblems([]);
    setMessage(null);
    setError(null);
    try {
      await action();
    } catch (reason) {
      setPreview(null);
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  };

  const close = () => {
    setPreview(null);
    setGoingBack(false);
  };

  const finish = (result: MigrationResult, replaced: string) => {
    close();
    if (result.status === "blocked") return setProblems(result.problems);
    setMessage(`The ${replaced} is kept in ${result.kept}`);
    onChanged();
  };

  const show = () =>
    act(async () => {
      const shown = await previewAutomationMigration(entry.name);
      if (shown.status === "blocked") setProblems(shown.problems);
      else setPreview(shown);
    });

  const showOnOpen = useEffectEvent(() => void show());
  useEffect(() => {
    if (previewsOnOpen) showOnOpen();
  }, [previewsOnOpen]);

  const migrate = (hash: string) =>
    act(async () => finish(await applyAutomationMigration(entry.name, hash), "campaign"));

  const goBack = () =>
    act(async () => finish(await undoAutomationMigration(entry.name), "routine"));

  if (entry.archived || !(isCampaign(entry.definition) || entry.wasCampaign)) return null;

  return (
    <section className="space-y-3 text-xs">
      {preview?.status === "ready" ? (
        <div className="space-y-3" role="group" aria-label="Migration to routine">
          <PointList points={preview.notes} />
          <div className="flex gap-2">
            <Button size="sm" loading={busy} onClick={() => void migrate(preview.hash)}>
              Migrate to routine
            </Button>
            <Button variant="ghost" size="sm" disabled={busy} onClick={close}>
              Keep the campaign
            </Button>
          </div>
          <DiffText text={migrationDiff(preview)} />
        </div>
      ) : goingBack ? (
        <div
          className="flex flex-wrap items-center gap-2"
          role="group"
          aria-label="Go back to campaign"
        >
          <span className="text-text-secondary">
            Restore the campaign it was? The routine is kept beside it.
          </span>
          <Button size="sm" loading={busy} onClick={() => void goBack()}>
            Go back to campaign
          </Button>
          <Button variant="ghost" size="sm" disabled={busy} onClick={close}>
            Keep the routine
          </Button>
        </div>
      ) : entry.wasCampaign ? (
        <Button variant="secondary" size="sm" onClick={() => setGoingBack(true)}>
          Go back to campaign
        </Button>
      ) : (
        <Button
          variant="secondary"
          size="sm"
          loading={busy}
          title="Shows the change before applying it"
          onClick={() => void show()}
        >
          Migrate to routine
        </Button>
      )}
      {problems.length > 0 && (
        <div className="space-y-1">
          <p className="text-warning">Nothing was changed:</p>
          <PointList points={problems} />
        </div>
      )}
      {message && <p className="text-text-muted break-all select-text">{message}</p>}
      {error && <p className="text-danger break-words select-text">{error}</p>}
    </section>
  );
}

function PointList({ points }: { points: string[] }) {
  return (
    <ul className="space-y-1 list-disc pl-4 text-text-secondary break-words select-text">
      {points.map((point) => (
        <li key={point}>{point}</li>
      ))}
    </ul>
  );
}
