import { ReactNode } from "react";
import { ChevronRightIcon } from "./Icons";

export function CollapsibleSectionHeader({
  expanded,
  onToggle,
  controls,
  disabled,
  children,
}: {
  expanded: boolean;
  onToggle: () => void;
  controls: string;
  disabled?: boolean;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      aria-expanded={expanded}
      aria-controls={controls}
      className="w-full flex items-center gap-2 py-2 text-left text-sm font-semibold text-text-primary cursor-pointer"
      disabled={disabled}
      onClick={onToggle}
    >
      <ChevronRightIcon
        size={12}
        className={`text-text-muted transition-transform duration-[160ms] motion-reduce:transition-none ${
          expanded ? "rotate-90" : ""
        }`}
      />
      {children}
    </button>
  );
}
