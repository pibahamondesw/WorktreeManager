import { useChangeCount } from "../../hooks/useChangeCount";
import { INDICATOR_LABELS, TaskIndicator } from "../../services/agentActivity";

const INDICATOR_CLASSES: Record<TaskIndicator, string> = {
  error: "bg-danger",
  limited: "bg-warning",
  approval: "bg-warning",
  input: "bg-warning",
  preparing: "bg-accent motion-pulse-steps",
  working: "bg-success motion-pulse-steps",
  background: "bg-success motion-pulse-steps",
  idle: "bg-success",
  ended: "bg-text-muted",
};

/** These keep pulsing, which already tells them apart. */
const ACTIVE_INDICATORS: TaskIndicator[] = ["preparing", "working", "background"];

export function TaskIndicatorDot({
  indicator,
  title = INDICATOR_LABELS[indicator],
}: {
  indicator: TaskIndicator;
  title?: string;
}) {
  const changes = useChangeCount(indicator);
  return (
    <span
      className={`relative w-1.5 h-1.5 rounded-full flex-shrink-0 transition-colors duration-200 ${INDICATOR_CLASSES[indicator]}`}
      title={title}
    >
      {changes > 0 && !ACTIVE_INDICATORS.includes(indicator) && (
        <span
          key={changes}
          aria-hidden="true"
          className="motion-ripple absolute inset-0 rounded-full bg-inherit pointer-events-none"
        />
      )}
    </span>
  );
}
