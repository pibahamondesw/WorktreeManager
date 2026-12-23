import {
  KeyboardEvent as ReactKeyboardEvent,
  ReactNode,
  useCallback,
  useEffect,
  useRef,
} from "react";
import { CloseIcon } from "./Icons";
import { useEditorOcclusion } from "../../hooks/useEditorOcclusion";
import { leaveOverlay } from "../../motion";

/** Cycles Tab and Shift+Tab through the dialog's visible controls. */
function keepTabFocusInside(event: ReactKeyboardEvent<HTMLDivElement>) {
  if (event.key !== "Tab") return;
  const controls = Array.from(
    event.currentTarget.querySelectorAll<HTMLElement>(
      'button, input, select, textarea, a[href], [tabindex="0"]'
    )
  ).filter(
    (element) =>
      !element.closest("[hidden]") && !element.matches(":disabled") && element.tabIndex >= 0
  );
  const first = controls[0];
  const last = controls[controls.length - 1];
  if (event.shiftKey && document.activeElement === first) {
    event.preventDefault();
    last?.focus();
  } else if (!event.shiftKey && document.activeElement === last) {
    event.preventDefault();
    first?.focus();
  }
}

interface ModalProps {
  open: boolean;
  onClose: () => void;
  title: string;
  children: ReactNode;
  wide?: boolean;
  size?: "settings";
  trapFocus?: boolean;
}

export function Modal({ open, onClose, title, children, wide, size, trapFocus }: ModalProps) {
  useEditorOcclusion(open);
  const overlayRef = useRef<HTMLDivElement>(null);
  const attachOverlay = useCallback((overlay: HTMLDivElement) => {
    overlayRef.current = overlay;
    const leave = leaveOverlay(overlay);
    return () => {
      overlayRef.current = null;
      leave();
    };
  }, []);

  useEffect(() => {
    const handleEsc = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented || e.isComposing) return;
      const dialogs = Array.from(document.querySelectorAll('[role="dialog"]'));
      if (dialogs.at(-1) !== overlayRef.current?.querySelector('[role="dialog"]')) return;
      e.preventDefault();
      e.stopPropagation();
      onClose();
    };
    if (open) document.addEventListener("keydown", handleEsc);
    return () => document.removeEventListener("keydown", handleEsc);
  }, [open, onClose]);

  if (!open) return null;

  return (
    <div
      ref={attachOverlay}
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm motion-fade"
      onClick={(e) => {
        if (e.target === overlayRef.current) onClose();
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label={title}
        onKeyDown={trapFocus ? keepTabFocusInside : undefined}
        className={`motion-rise bg-bg-secondary border border-border rounded-xl shadow-2xl flex flex-col max-h-[80vh] max-w-[92vw] ${
          size === "settings" ? "w-[56rem] h-[40rem]" : wide ? "w-[40rem]" : "w-[30rem]"
        }`}
      >
        <div className="flex items-center justify-between px-6 py-4 border-b border-border">
          <h2 className="text-base font-semibold text-text-primary">{title}</h2>
          <button
            onClick={onClose}
            aria-label={`Close ${title}`}
            className="text-text-muted hover:text-text-primary transition-colors cursor-pointer"
          >
            <CloseIcon />
          </button>
        </div>
        <div className="flex-1 min-h-0 overflow-y-auto">{children}</div>
      </div>
    </div>
  );
}
