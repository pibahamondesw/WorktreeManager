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

export function TaskIndicatorDot({
  indicator,
  title = INDICATOR_LABELS[indicator],
}: {
  indicator: TaskIndicator;
  title?: string;
}) {
  return (
    <span
      className={`w-1.5 h-1.5 rounded-full flex-shrink-0 ${INDICATOR_CLASSES[indicator]}`}
      title={title}
    />
  );
}
