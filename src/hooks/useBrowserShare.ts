import { PointerEvent, RefObject, useState } from "react";
import { trackHorizontalDrag } from "./horizontalDrag";

const STORAGE_KEY = "worktreemanager.browserShare";
export const MIN_SHARE = 20;
export const MAX_SHARE = 80;
const DEFAULT_SHARE = 50;
const STEP = 2;

const clampShare = (share: number) => Math.min(MAX_SHARE, Math.max(MIN_SHARE, share));

const readShare = () => clampShare(Number(localStorage.getItem(STORAGE_KEY)) || DEFAULT_SHARE);

const storeShare = (share: number) => localStorage.setItem(STORAGE_KEY, String(share));

/** The percentage of the task the browser takes, so both sides follow the window's size. */
export function useBrowserShare(panel: RefObject<HTMLElement | null>) {
  const [share, setShare] = useState(readShare);

  const startResize = (event: PointerEvent<HTMLElement>) => {
    const available = panel.current!.parentElement!.getBoundingClientRect().width;
    let latest = share;
    trackHorizontalDrag(
      event,
      (moved) => {
        latest = clampShare(share - (moved / available) * 100);
        setShare(latest);
      },
      () => storeShare(latest)
    );
  };

  const nudge = (steps: number) => {
    const next = clampShare(share + steps * STEP);
    setShare(next);
    storeShare(next);
  };

  return { share, startResize, nudge };
}
