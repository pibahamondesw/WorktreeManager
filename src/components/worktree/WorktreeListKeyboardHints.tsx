import { Kbd } from "../ui/Kbd";
import { useShortcutLabels } from "../../shortcuts/runtime";

export function WorktreeListKeyboardHints({ onShowShortcuts }: { onShowShortcuts: () => void }) {
  const label = useShortcutLabels();
  const hints = [
    ["↑↓", "navigate"],
    ["↵", "open"],
    [label("list.new"), "new task"],
    [label("app.search"), "palette"],
  ];
  return (
    <div className="flex-shrink-0 px-6 py-2 border-t border-border">
      <div className="flex items-center gap-3 text-[0.625rem] text-text-muted font-mono flex-wrap">
        {hints.map(([keys, action]) => (
          <span key={action}>
            <Kbd>{keys}</Kbd> {action}
          </span>
        ))}
        <button
          type="button"
          onClick={onShowShortcuts}
          className="ml-auto hover:text-text-primary transition-colors cursor-pointer"
        >
          All shortcuts
        </button>
      </div>
    </div>
  );
}
