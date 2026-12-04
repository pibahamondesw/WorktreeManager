import { RefObject, useEffect, useState } from "react";

const OFFSCREEN_ROW = ".offscreen-lazy";

function afterNextRendering(callback: () => void) {
  let frame = requestAnimationFrame(() => {
    frame = requestAnimationFrame(callback);
  });
  return () => cancelAnimationFrame(frame);
}

function contentSkipped(row: HTMLElement) {
  return row.firstElementChild?.checkVisibility?.({ contentVisibilityAuto: true }) === false;
}

function onScreen(row: HTMLElement, list: HTMLElement) {
  if (row.checkVisibility?.() === false) return false;
  const box = row.getBoundingClientRect();
  const viewport = list.getBoundingClientRect();
  return box.bottom > viewport.top && box.top < viewport.bottom;
}

function skippedRowsOnScreen(list: HTMLElement) {
  return [...list.querySelectorAll<HTMLElement>(OFFSCREEN_ROW)].filter(
    (row) => contentSkipped(row) && onScreen(row, list)
  );
}

function rowRecovery() {
  const pending = new Map<HTMLElement, () => void>();
  let recoveredLate = new WeakSet<HTMLElement>();
  const restore = (row: HTMLElement) => {
    pending.get(row)?.();
    pending.delete(row);
    row.style.removeProperty("content-visibility");
  };
  const recover = (row: HTMLElement) => {
    pending.get(row)?.();
    row.style.contentVisibility = "visible";
    pending.set(
      row,
      afterNextRendering(() => restore(row))
    );
  };
  return {
    afterReorder(rows: HTMLElement[]) {
      recoveredLate = new WeakSet();
      rows.forEach(recover);
    },
    afterLateSkip(row: HTMLElement) {
      if (recoveredLate.has(row)) return;
      recoveredLate.add(row);
      recover(row);
    },
    stop() {
      [...pending.keys()].forEach(restore);
    },
  };
}

/**
 * WebKit can leave a `content-visibility: auto` row skipped while it is on screen: silently when
 * React moves it within the list, or with a state change event a moment later. It shows as a blank
 * gap until the next scroll. Such rows render visibly for a frame, which makes WebKit observe them
 * anew; a late skip is recovered once per order so a row WebKit keeps skipping cannot loop.
 */
export function useRecoverSkippedRows(list: RefObject<HTMLElement | null>, order: string) {
  const [recovery] = useState(rowRecovery);

  useEffect(() => recovery.stop, [recovery]);

  useEffect(
    () =>
      afterNextRendering(() => {
        if (list.current) recovery.afterReorder(skippedRowsOnScreen(list.current));
      }),
    [list, order, recovery]
  );

  useEffect(() => {
    const onStateChange = (event: Event) => {
      const row = event.target;
      const skipped = (event as ContentVisibilityAutoStateChangeEvent).skipped;
      if (!skipped || !list.current || !(row instanceof HTMLElement)) return;
      if (list.current.contains(row) && onScreen(row, list.current)) recovery.afterLateSkip(row);
    };
    document.addEventListener("contentvisibilityautostatechange", onStateChange, true);
    return () =>
      document.removeEventListener("contentvisibilityautostatechange", onStateChange, true);
  }, [list, recovery]);
}
