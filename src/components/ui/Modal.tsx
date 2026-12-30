import { ReactNode, useRef } from "react";
import { CloseIcon } from "./Icons";
import { useLayer } from "../../hooks/useLayer";
import { leaveOverlay } from "../../motion";

interface ModalProps {
  open: boolean;
  onClose: () => void;
  /** Returns false to stay open while it asks; calling `close` then goes ahead. */
  canClose?: (close: () => void) => boolean;
  title: string;
  children: ReactNode;
  wide?: boolean;
  size?: "settings";
}

export function Modal({ open, ...props }: ModalProps) {
  return open ? <OpenModal {...props} /> : null;
}

function OpenModal({ onClose, canClose, title, children, wide, size }: Omit<ModalProps, "open">) {
  const dialogRef = useRef<HTMLDivElement>(null);
  const requestClose = useLayer(dialogRef, { onClose, canClose, modal: true });

  return (
    <div
      ref={leaveOverlay}
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm motion-fade"
      onClick={(e) => {
        if (e.target === e.currentTarget) requestClose();
      }}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-label={title}
        tabIndex={-1}
        className={`motion-rise bg-bg-secondary border border-border rounded-xl shadow-2xl flex flex-col max-h-[80vh] max-w-[92vw] outline-none ${
          size === "settings" ? "w-[56rem] h-[40rem]" : wide ? "w-[40rem]" : "w-[30rem]"
        }`}
      >
        <div className="flex items-center justify-between px-6 py-4 border-b border-border">
          <h2 className="text-base font-semibold text-text-primary">{title}</h2>
          <button
            onClick={requestClose}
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
