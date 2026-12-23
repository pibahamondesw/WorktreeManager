import { useState, useEffect, useRef, useCallback } from "react";

export interface Toast {
  message: string;
  action?: { label: string; run: () => void };
}

const ACTION_MS = 5000;

const durationOf = ({ message, action }: Toast) =>
  action ? ACTION_MS : message.length > 40 ? 4000 : 1500;

export function useEphemeralToast() {
  const [toast, setToast] = useState<Toast | null>(null);
  const toastTimer = useRef<number>(undefined!);

  useEffect(() => {
    return () => window.clearTimeout(toastTimer.current);
  }, []);

  const show = useCallback((next: Toast) => {
    window.clearTimeout(toastTimer.current);
    setToast(next);
    toastTimer.current = window.setTimeout(() => setToast(null), durationOf(next));
  }, []);

  const showToast = useCallback((message: string) => show({ message }), [show]);

  /** Offers to undo what `message` reports; undoing closes the toast. */
  const showUndoToast = useCallback(
    (message: string, undo: () => void) =>
      show({
        message,
        action: {
          label: "Undo",
          run: () => {
            setToast(null);
            undo();
          },
        },
      }),
    [show]
  );

  return { toast, showToast, showUndoToast };
}
