import { useEffect, useState } from "react";
import { formatCost, formatTokens, ModelUsage, TokenUsage } from "../../services/tokenUsage";
import { Button } from "../ui/Button";
import { Modal } from "../ui/Modal";

export interface TokenUsageScope {
  label: string;
  load: () => Promise<TokenUsage>;
}

interface TokenUsageDialogProps {
  /** What the usage can be added up by; the first one shows first. */
  scopes: TokenUsageScope[];
  onClose: () => void;
}

export function TokenUsageDialog({ scopes, onClose }: TokenUsageDialogProps) {
  const [label, setLabel] = useState(scopes[0].label);
  const scope = scopes.find((candidate) => candidate.label === label) ?? scopes[0];
  return (
    <Modal open onClose={onClose} title="Token usage" wide>
      <div className="px-6 py-5 space-y-4">
        {scopes.length > 1 && (
          <div role="group" aria-label="Usage of" className="flex gap-2">
            {scopes.map((candidate) => (
              <Button
                key={candidate.label}
                variant={candidate === scope ? "secondary" : "ghost"}
                className="h-7 px-3 text-xs"
                aria-pressed={candidate === scope}
                onClick={() => setLabel(candidate.label)}
              >
                {candidate.label}
              </Button>
            ))}
          </div>
        )}
        <ScopeUsage key={scope.label} scope={scope} />
      </div>
    </Modal>
  );
}

function ScopeUsage({ scope }: { scope: TokenUsageScope }) {
  const [usage, setUsage] = useState<TokenUsage | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [load] = useState(() => scope.load);

  useEffect(() => {
    let disposed = false;
    load().then(
      (loaded) => !disposed && setUsage(loaded),
      (failure: unknown) =>
        !disposed && setError(failure instanceof Error ? failure.message : String(failure))
    );
    return () => {
      disposed = true;
    };
  }, [load]);

  if (error)
    return (
      <p role="alert" className="text-sm text-danger break-words select-text">
        {error}
      </p>
    );
  if (!usage) return <p className="text-sm text-text-muted">Loading usage…</p>;
  return (
    <>
      {usage.totals.requests === 0 ? (
        <p className="text-sm text-text-muted">No usage recorded</p>
      ) : (
        <UsageReport usage={usage} />
      )}
      <p className="text-xs text-text-muted select-text">
        Costs are the ones each agent logged, or estimates at the API list prices of{" "}
        {usage.pricesAsOf}, not what a subscription bills.
      </p>
    </>
  );
}

function UsageReport({ usage }: { usage: TokenUsage }) {
  const { totals, models } = usage;
  const unpriced = models.filter((model) => !model.priced).map((model) => model.model);
  return (
    <div className="space-y-4 select-text">
      <dl className="flex gap-8">
        <Figure label="Estimated cost" value={formatCost(totals.cost)} />
        <Figure label="Cache savings" value={formatCost(totals.cacheSavings)} />
        <Figure label="Requests" value={totals.requests.toLocaleString()} />
      </dl>
      <table className="w-full text-xs text-text-secondary tabular-nums">
        <thead className="text-text-muted text-right">
          <tr>
            <th className="py-1.5 font-medium text-left">Model</th>
            <th className="py-1.5 font-medium">Input</th>
            <th className="py-1.5 font-medium">Cache read</th>
            <th className="py-1.5 font-medium">Cache write</th>
            <th className="py-1.5 font-medium">Output</th>
            <th className="py-1.5 font-medium">Cost</th>
          </tr>
        </thead>
        <tbody className="text-right">
          {models.map((model) => (
            <ModelRow key={`${model.agent}:${model.model}`} model={model} />
          ))}
        </tbody>
      </table>
      {unpriced.length > 0 && (
        <p className="text-xs text-warning">
          The cost leaves out models without a known price: {unpriced.join(", ")}
        </p>
      )}
    </div>
  );
}

function Figure({ label, value }: { label: string; value: string }) {
  return (
    <div>
      <dt className="text-xs text-text-muted">{label}</dt>
      <dd className="text-sm font-semibold text-text-primary tabular-nums">{value}</dd>
    </div>
  );
}

function ModelRow({ model }: { model: ModelUsage }) {
  return (
    <tr className="border-t border-border">
      <th scope="row" className="py-1.5 font-normal text-left break-all">
        {model.model}
      </th>
      <td>{formatTokens(model.input)}</td>
      <td>{formatTokens(model.cacheRead)}</td>
      <td>{formatTokens(model.cacheWrite)}</td>
      <td>{formatTokens(model.output)}</td>
      <td>{model.priced ? formatCost(model.cost) : "—"}</td>
    </tr>
  );
}
