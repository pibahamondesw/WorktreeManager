import { PointerEvent as ReactPointerEvent, useState } from "react";

const STORAGE_KEY = "worktreemanager.sidebarWidth";
export const MIN_SIDEBAR_WIDTH = 180;
export const MAX_SIDEBAR_WIDTH = 480;
const DEFAULT_SIDEBAR_WIDTH = 240;

const clampWidth = (width: number) =>
  Math.round(Math.min(MAX_SIDEBAR_WIDTH, Math.max(MIN_SIDEBAR_WIDTH, width)));

function readWidth(): number {
  try {
    const stored = Number(localStorage.getItem(STORAGE_KEY));
    return stored ? clampWidth(stored) : DEFAULT_SIDEBAR_WIDTH;
  } catch {
    return DEFAULT_SIDEBAR_WIDTH;
  }
}

function storeWidth(width: number) {
  try {
    localStorage.setItem(STORAGE_KEY, String(width));
  } catch {
    // The width still applies for this session when storage is unavailable.
  }
}

export function useSidebarWidth() {
  const [width, setWidth] = useState(readWidth);

  const startResize = (event: ReactPointerEvent<HTMLElement>) => {
    if (event.button !== 0) return;
    event.preventDefault();
    const handle = event.currentTarget;
    const originX = event.clientX;
    const originWidth = width;
    let latest = originWidth;
    const previousUserSelect = document.body.style.userSelect;
    document.body.style.userSelect = "none";
    handle.setPointerCapture(event.pointerId);

    const move = (moved: PointerEvent) => {
      latest = clampWidth(originWidth + moved.clientX - originX);
      setWidth(latest);
    };
    const end = () => {
      handle.removeEventListener("pointermove", move);
      handle.removeEventListener("pointerup", end);
      handle.removeEventListener("pointercancel", end);
      document.body.style.userSelect = previousUserSelect;
      storeWidth(latest);
    };
    handle.addEventListener("pointermove", move);
    handle.addEventListener("pointerup", end);
    handle.addEventListener("pointercancel", end);
  };

  const nudgeWidth = (delta: number) => {
    const next = clampWidth(width + delta);
    setWidth(next);
    storeWidth(next);
  };

  return { width, startResize, nudgeWidth };
}
