import { useEffect } from "react";
import { HistoryAction } from "../../services/chat";
import { RewindIcon } from "../ui/Icons";
import { usePopoverTrigger } from "../../hooks/usePopoverTrigger";
import { Menu, MenuItem } from "../ui/Menu";

interface HistoryMenuProps {
  disabled?: boolean;
  canRewind: boolean;
  onPick: (action: HistoryAction) => void;
}

const ACTIONS = [
  { id: "conversation", label: "Fork conversation from here" },
  { id: "code", label: "Rewind code to here" },
  { id: "both", label: "Fork conversation and rewind code" },
] as const;

export function HistoryMenu({ disabled, canRewind, onPick }: HistoryMenuProps) {
  const { isOpen, open, trigger, popover } = usePopoverTrigger("menu");
  const { onClose } = popover;

  useEffect(() => {
    if (disabled) onClose();
  }, [disabled, onClose]);

  return (
    <>
      <button
        {...trigger}
        aria-label="Rewind or fork"
        title="Rewind or fork"
        disabled={disabled}
        onKeyDown={(event) => {
          if (event.key === "ArrowDown" || event.key === "ArrowUp") {
            event.preventDefault();
            event.stopPropagation();
            open();
          }
        }}
        className={`absolute -top-2 -right-2 flex size-7 items-center justify-center rounded-full border border-border bg-bg-primary text-text-muted hover:text-text-primary hover:bg-bg-hover transition-opacity cursor-pointer disabled:cursor-default disabled:text-text-muted ${isOpen ? "opacity-100" : "opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 focus-visible:opacity-100"}`}
      >
        <RewindIcon />
      </button>
      {isOpen && !disabled && (
        <Menu {...popover} aria-label="Message history" align="end" className="w-[17.5rem]">
          {ACTIONS.map((action) => {
            const unavailable = action.id !== "conversation" && !canRewind;
            return (
              <MenuItem
                key={action.id}
                disabled={unavailable}
                title={unavailable ? "No code checkpoint is available for this message" : undefined}
                onPick={() => onPick(action.id)}
              >
                {action.label}
              </MenuItem>
            );
          })}
        </Menu>
      )}
    </>
  );
}
