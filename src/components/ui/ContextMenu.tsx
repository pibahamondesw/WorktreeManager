import { KeyboardEvent, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";

const VIEWPORT_MARGIN = 8;

export interface MenuPosition {
  top: number;
  left: number;
}

const withinViewport = (start: number, size: number, viewport: number) =>
  Math.max(VIEWPORT_MARGIN, Math.min(start, viewport - size - VIEWPORT_MARGIN));

export function ContextMenu<Action extends { label: string }>({
  id,
  label,
  position,
  actions,
  onPick,
  onDismiss,
  onClose,
}: {
  id?: string;
  label: string;
  position: MenuPosition;
  actions: Action[];
  onPick: (action: Action) => void;
  onDismiss: () => void;
  onClose: () => void;
}) {
  const menuRef = useRef<HTMLDivElement>(null);
  const [placed, setPlaced] = useState(position);

  useLayoutEffect(() => {
    const rect = menuRef.current!.getBoundingClientRect();
    setPlaced({
      left: withinViewport(position.left, rect.width, window.innerWidth),
      top: withinViewport(position.top, rect.height, window.innerHeight),
    });
  }, [position]);

  useEffect(() => {
    menuRef.current?.querySelector("button")?.focus();
    const dismissOutside = (event: PointerEvent) => {
      if (!menuRef.current?.contains(event.target as Node)) onDismiss();
    };
    document.addEventListener("pointerdown", dismissOutside);
    window.addEventListener("resize", onDismiss);
    window.addEventListener("scroll", onDismiss, true);
    return () => {
      document.removeEventListener("pointerdown", dismissOutside);
      window.removeEventListener("resize", onDismiss);
      window.removeEventListener("scroll", onDismiss, true);
    };
  }, [onDismiss]);

  const navigate = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      onClose();
      return;
    }
    if (event.key === "Tab") {
      onClose();
      return;
    }
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    event.preventDefault();
    const buttons = [...menuRef.current!.querySelectorAll("button")];
    const active = buttons.indexOf(document.activeElement as HTMLButtonElement);
    const step = event.key === "ArrowDown" ? 1 : -1;
    buttons[(active + step + buttons.length) % buttons.length].focus();
  };

  return createPortal(
    <div
      ref={menuRef}
      id={id}
      role="menu"
      tabIndex={-1}
      aria-label={label}
      onKeyDown={navigate}
      style={placed}
      className="fixed z-50 rounded-lg border border-border bg-bg-secondary p-1 shadow-xl"
    >
      {actions.map((action, index) => (
        <button
          key={`${index}:${action.label}`}
          role="menuitem"
          type="button"
          title={action.label}
          onClick={() => onPick(action)}
          className="block w-full rounded-md px-3 py-1.5 text-left text-xs text-text-primary hover:bg-bg-hover focus:bg-bg-hover focus:outline-none cursor-pointer"
        >
          {action.label}
        </button>
      ))}
    </div>,
    document.body
  );
}
