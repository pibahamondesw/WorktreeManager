import { CSSProperties } from "react";

const VIEWPORT_MARGIN = 8;
const ANCHOR_GAP = 6;
/** Less room than this is not worth it, since what loads later makes some popovers grow. */
const MIN_HEIGHT = 160;

export interface Point {
  top: number;
  left: number;
}

export interface PlacementPreference {
  side: "above" | "below";
  align: "start" | "end";
}

export interface Placement {
  style: CSSProperties;
  origin: string;
}

const withinViewport = (start: number, size: number, viewport: number) =>
  Math.max(VIEWPORT_MARGIN, Math.min(start, viewport - size - VIEWPORT_MARGIN));

export function placeAt(point: Point, { offsetWidth, offsetHeight }: HTMLElement): Placement {
  return {
    style: {
      left: withinViewport(point.left, offsetWidth, window.innerWidth),
      top: withinViewport(point.top, offsetHeight, window.innerHeight),
      maxHeight: window.innerHeight - 2 * VIEWPORT_MARGIN,
    },
    origin: "origin-top-left",
  };
}

/** Moves to the other side of the anchor when the preferred one is short of room. */
export function placeBeside(
  anchor: DOMRect,
  { offsetWidth, offsetHeight }: HTMLElement,
  { side, align }: PlacementPreference
): Placement {
  const room = {
    above: anchor.top - ANCHOR_GAP - VIEWPORT_MARGIN,
    below: window.innerHeight - anchor.bottom - ANCHOR_GAP - VIEWPORT_MARGIN,
  };
  const otherSide = side === "below" ? "above" : "below";
  const isShort = room[side] < Math.max(offsetHeight, MIN_HEIGHT);
  const above = (isShort && room[otherSide] > room[side] ? otherSide : side) === "above";
  const start = align === "start" ? anchor.left : anchor.right - offsetWidth;
  return {
    style: {
      left: withinViewport(start, offsetWidth, window.innerWidth),
      maxHeight: above ? room.above : room.below,
      ...(above
        ? { bottom: window.innerHeight - anchor.top + ANCHOR_GAP }
        : { top: anchor.bottom + ANCHOR_GAP }),
    },
    origin: ORIGINS[above ? "above" : "below"][align],
  };
}

const ORIGINS = {
  above: { start: "origin-bottom-left", end: "origin-bottom-right" },
  below: { start: "origin-top-left", end: "origin-top-right" },
};
