import { useState } from "react";
import { CostLimitStop } from "../../services/automationInbox";
import { formatCost } from "../../services/tokenUsage";
import { Button } from "../ui/Button";

interface AutomationCostLimitProps {
  title: string;
  stop: CostLimitStop;
  onContinue: () => Promise<unknown>;
  /** The item already stopped: only its Inbox entry goes away. */
  onLeaveStopped: () => void;
}

export function AutomationCostLimit({
  title,
  stop,
  onContinue,
  onLeaveStopped,
}: AutomationCostLimitProps) {
  const [continuing, setContinuing] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const goOn = () => {
    setError(null);
    setContinuing(true);
    onContinue()
      .catch((reason: unknown) => setError(String(reason)))
      .finally(() => setContinuing(false));
  };

  return (
    <div role="group" aria-label={`Answer ${title}`} className="px-3 pb-3 pl-7 space-y-2">
      <div className="flex items-center gap-2">
        <Button className="h-7 px-3 text-xs" loading={continuing} onClick={goOn}>
          {stop.limit ? `Continue with another ${formatCost(stop.limit)}` : "Continue"}
        </Button>
        <Button
          variant="secondary"
          className="h-7 px-3 text-xs"
          disabled={continuing}
          onClick={onLeaveStopped}
        >
          Leave stopped
        </Button>
      </div>
      {error && (
        <p role="alert" className="text-xs text-danger select-text">
          {error}
        </p>
      )}
    </div>
  );
}
