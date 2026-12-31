import { MouseEvent, useCallback, useId, useRef, useState } from "react";

/** What a button and the menu or popover it opens need to know about each other. */
export function usePopoverTrigger(kind: "menu" | "dialog") {
  const [isOpen, setIsOpen] = useState(false);
  const anchor = useRef<HTMLButtonElement>(null);
  const id = useId();
  const onClose = useCallback(() => setIsOpen(false), []);

  /** WebKit does not focus a clicked button, and the focus returns to where it was on opening. */
  const open = () => {
    anchor.current!.focus();
    setIsOpen(true);
  };
  const toggle = (event: MouseEvent) => {
    event.stopPropagation();
    if (isOpen) onClose();
    else open();
  };

  /** Pressing it must not move the focus out of what is open, which would close it before `toggle`. */
  const keepFocus = (event: MouseEvent) => event.preventDefault();

  return {
    isOpen,
    open,
    trigger: {
      ref: anchor,
      type: "button" as const,
      "aria-haspopup": kind,
      "aria-expanded": isOpen,
      "aria-controls": isOpen ? id : undefined,
      onMouseDown: keepFocus,
      onClick: toggle,
    },
    popover: { id, anchor, onClose },
  };
}
