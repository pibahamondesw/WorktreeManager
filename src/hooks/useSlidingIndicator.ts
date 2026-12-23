import { RefObject, useLayoutEffect, useRef } from "react";
import { canAnimate, EASE_ENTER } from "../motion";

interface Span {
  left: number;
  width: number;
}

const SLIDE_MS = 180;

/** Slides the `[data-active-indicator]` of `container` from where it was when `active` changes. */
export function useSlidingIndicator(container: RefObject<HTMLElement | null>, active: string) {
  const previous = useRef<{ active: string; span: Span } | null>(null);

  useLayoutEffect(() => {
    const indicator = container.current?.querySelector<HTMLElement>("[data-active-indicator]");
    if (!container.current || !indicator) return;
    const box = indicator.getBoundingClientRect();
    const span = {
      left: box.left - container.current.getBoundingClientRect().left,
      width: box.width,
    };
    const from = previous.current;
    previous.current = { active, span };
    if (!from || from.active === active || !span.width || !canAnimate(indicator)) return;
    indicator.animate(
      [
        {
          transformOrigin: "0 0",
          transform: `translateX(${from.span.left - span.left}px) scaleX(${from.span.width / span.width})`,
        },
        { transformOrigin: "0 0", transform: "none" },
      ],
      { duration: SLIDE_MS, easing: EASE_ENTER }
    );
  });
}
