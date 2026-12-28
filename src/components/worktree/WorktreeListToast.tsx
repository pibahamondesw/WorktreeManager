import { Toast } from "../../hooks/useEphemeralToast";
import { leaveToast } from "../../motion";
import { shortcutLabel, useShortcutActions } from "../../shortcuts/runtime";

export function WorktreeListToast({ toast: { message, action } }: { toast: Toast }) {
  useShortcutActions(action ? { "list.undo": { handler: action.run } } : {});
  return (
    <div
      ref={leaveToast}
      role="status"
      className="absolute bottom-16 left-1/2 -translate-x-1/2 z-40 flex items-center gap-3 px-4 py-2 bg-bg-active border border-border rounded-lg text-xs text-text-primary shadow-xl motion-toast select-text"
    >
      {message}
      {action && (
        <button
          type="button"
          onClick={action.run}
          className="font-semibold text-accent-hover hover:underline cursor-pointer"
        >
          {action.label}{" "}
          <span aria-hidden="true" className="font-normal">
            {shortcutLabel("list.undo")}
          </span>
        </button>
      )}
    </div>
  );
}
