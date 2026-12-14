import {
  KeyboardEvent as ReactKeyboardEvent,
  MouseEvent as ReactMouseEvent,
  useEffect,
  useRef,
} from "react";
import { createPortal } from "react-dom";
import { CloseIcon } from "../ui/Icons";
import { useEditorOcclusion } from "../../hooks/useEditorOcclusion";
import { VIEWER_TOOLBAR_BUTTON } from "./viewerToolbar";

export function ImageViewer({
  src,
  name,
  onClose,
}: {
  src: string;
  name: string;
  onClose: () => void;
}) {
  useEditorOcclusion(true);
  const dialogRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const returnFocus = document.activeElement;
    dialogRef.current?.focus();
    return () => {
      if (returnFocus instanceof HTMLElement) returnFocus.focus();
    };
  }, []);

  const onKeyDown = (event: ReactKeyboardEvent) => {
    if (event.key !== "Escape" || event.nativeEvent.isComposing) return;
    event.preventDefault();
    event.stopPropagation();
    onClose();
  };

  const pressedOnBackdrop = useRef(false);
  const isBackdrop = (event: ReactMouseEvent) => !(event.target as Element).closest("img, button");
  const closeOnBackdrop = (event: ReactMouseEvent) => {
    if (pressedOnBackdrop.current && isBackdrop(event)) onClose();
  };

  return createPortal(
    <div
      ref={dialogRef}
      role="dialog"
      aria-modal="true"
      aria-label={`Preview of ${name}`}
      tabIndex={-1}
      onKeyDown={onKeyDown}
      onMouseDown={(event) => (pressedOnBackdrop.current = isBackdrop(event))}
      onClick={closeOnBackdrop}
      className="fixed inset-0 z-50 flex items-center justify-center p-16 bg-bg-primary/95 backdrop-blur-sm motion-fade outline-none"
    >
      <img
        src={src}
        alt={name}
        className="max-w-full max-h-full object-contain rounded-md border border-border shadow-2xl"
      />
      <button
        type="button"
        onClick={onClose}
        aria-label="Close image preview"
        title="Close image preview (Esc)"
        className={`${VIEWER_TOOLBAR_BUTTON} absolute top-10 right-4 bg-bg-secondary border border-border shadow-lg`}
      >
        <CloseIcon size={14} />
      </button>
    </div>,
    document.body
  );
}
