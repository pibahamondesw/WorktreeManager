import { useState } from "react";
import { cancelRun } from "../../services/automations";
import { Button } from "../ui/Button";
import { InlineConfirmation } from "../ui/InlineConfirmation";

interface AutomationRunCancelProps {
  name: string;
  runId: string;
  onCanceled: () => void;
}

/** Cancels a queued or active run after the owner confirms it. */
export function AutomationRunCancel({ name, runId, onCanceled }: AutomationRunCancelProps) {
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const cancel = async () => {
    setBusy(true);
    setError(null);
    try {
      await cancelRun(name, runId);
      setConfirming(false);
      onCanceled();
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  };

  const ask = () => {
    setError(null);
    setConfirming(true);
  };

  return (
    <>
      <Button
        variant="danger"
        size="sm"
        hidden={confirming}
        title="Stop this run: its open items end canceled"
        onClick={ask}
      >
        Cancel run
      </Button>
      {confirming && (
        <InlineConfirmation
          label="Confirm cancel run"
          confirmLabel="Cancel run"
          cancelLabel="Keep run"
          className="basis-full"
          busy={busy}
          error={error}
          onConfirm={() => void cancel()}
          onCancel={() => setConfirming(false)}
        >
          Cancel this run? Its open items end canceled and agent turns in progress stop; tasks, PRs
          and issues stay.
        </InlineConfirmation>
      )}
    </>
  );
}
