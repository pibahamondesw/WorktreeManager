import { ComponentProps, KeyboardEvent, MouseEvent, useLayoutEffect, useRef } from "react";
import { controlsInside, neighborOfFocused } from "../../focus";
import { Popover, PopoverProps } from "./Popover";

interface MenuProps extends Omit<PopoverProps, "ref" | "role" | "onKeyDown" | "onClick"> {
  "aria-label": string;
}

function itemToFocus(items: HTMLElement[], key: string) {
  switch (key) {
    case "ArrowDown":
      return neighborOfFocused(items, "next");
    case "ArrowUp":
      return neighborOfFocused(items, "previous");
    case "Home":
      return items[0];
    case "End":
      return items.at(-1);
  }
}

/** Holds `MenuItem`s, and closes once one is picked. */
export function Menu({ className = "", onClose, ...props }: MenuProps) {
  const menuRef = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    const items = controlsInside(menuRef.current!);
    (items.find((item) => item.ariaChecked === "true") ?? items[0])?.focus();
  }, []);

  const navigate = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Tab") return onClose();
    const item = itemToFocus(controlsInside(event.currentTarget), event.key);
    if (!item) return;
    event.preventDefault();
    event.stopPropagation();
    item.focus();
  };

  const closeOnPick = (event: MouseEvent<HTMLDivElement>) => {
    event.stopPropagation();
    if ((event.target as Element).closest("button")) onClose();
  };

  return (
    <Popover
      {...props}
      ref={menuRef}
      role="menu"
      onClose={onClose}
      onKeyDown={navigate}
      onClick={closeOnPick}
      className={`p-1 ${className}`}
    />
  );
}

interface MenuItemProps extends Omit<ComponentProps<"button">, "role" | "type" | "onClick"> {
  onPick: () => void;
  /** Set on items that choose one value among the others. */
  checked?: boolean;
  shortcut?: string;
}

export function MenuItem({ onPick, checked, shortcut, children, ...props }: MenuItemProps) {
  return (
    <button
      {...props}
      type="button"
      role={checked === undefined ? "menuitem" : "menuitemradio"}
      aria-checked={checked}
      onClick={onPick}
      className="flex w-full items-center justify-between gap-2.5 rounded-md px-3 py-1.5 text-left text-xs text-text-primary hover:bg-bg-hover focus:bg-bg-hover focus:outline-none cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed disabled:hover:bg-transparent"
    >
      {children}
      {shortcut && (
        <span aria-hidden="true" className="font-mono text-[0.625rem] text-text-muted">
          {shortcut}
        </span>
      )}
    </button>
  );
}
