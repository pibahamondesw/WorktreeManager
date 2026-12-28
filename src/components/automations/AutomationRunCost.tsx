import { useEffect, useState } from "react";
import { AutomationRun, isRunWorking } from "../../services/automations";
import { formatCost, runTokenUsage } from "../../services/tokenUsage";

const LIVE_COST_REFRESH_MS = 60_000;

interface Spent {
  cost: number;
  /** Models without a known price, which `cost` leaves out. */
  unpriced: string[];
}

interface AutomationRunCostProps {
  name: string;
  run: AutomationRun;
  /** The definition's `cost_usd` budget. */
  limit: number | null;
}

/** What the run's agents have cost so far; nothing while it is unknown. */
export function AutomationRunCost({ name, run, limit }: AutomationRunCostProps) {
  const [spent, setSpent] = useState<Spent | null>(null);
  const live = isRunWorking(run);

  useEffect(() => {
    let disposed = false;
    const load = () =>
      void runTokenUsage(name, run.id)
        .then(({ totals, models }) => {
          const unpriced = models.filter((model) => !model.priced).map((model) => model.model);
          if (!disposed) setSpent({ cost: totals.cost, unpriced });
        })
        .catch(() => undefined);
    load();
    const interval = live ? window.setInterval(load, LIVE_COST_REFRESH_MS) : undefined;
    return () => {
      disposed = true;
      window.clearInterval(interval);
    };
  }, [name, run.id, live]);

  if (!spent) return null;
  const { cost, unpriced } = spent;
  const resets = run.items.reduce((total, item) => total + (item.cost_resets ?? 0), 0);
  const facts = [
    `${unpriced.length > 0 ? "At least " : ""}${formatCost(cost)} spent`,
    limit && `${formatCost(limit)} limit${run.items.length > 1 ? " per item" : ""}`,
    resets > 0 && `continued ${resets === 1 ? "once" : `${resets} times`}`,
  ].filter(Boolean);
  return (
    <span
      className="select-text"
      title={
        unpriced.length > 0
          ? `Estimated cost, without models that have no known price: ${unpriced.join(", ")}`
          : "Estimated cost"
      }
    >
      {facts.join(" · ")}
    </span>
  );
}
