import { PointerEvent, useState } from "react";
import { trackHorizontalDrag } from "./horizontalDrag";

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

  const startResize = (event: PointerEvent<HTMLElement>) => {
    let latest = width;
    trackHorizontalDrag(
      event,
      (moved) => {
        latest = clampWidth(width + moved);
        setWidth(latest);
      },
      () => storeWidth(latest)
    );
  };

  const nudgeWidth = (delta: number) => {
    const next = clampWidth(width + delta);
    setWidth(next);
    storeWidth(next);
  };

  return { width, startResize, nudgeWidth };
}
