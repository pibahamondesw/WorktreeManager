import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { Kbd } from "./Kbd";

const SHOW_DELAY_MS = 400;
/** Moving to another button within this time shows its tooltip at once. */
const WARM_MS = 300;
const GAP_PX = 6;
const VIEWPORT_MARGIN_PX = 8;

interface Tip {
  anchor: HTMLElement;
  label: string;
  shortcut?: string;
  /** Another tooltip was just showing, so this one takes its place without an entrance. */
  warm: boolean;
}

const anchorAt = (target: EventTarget | null) =>
  target instanceof Element ? target.closest<HTMLElement>("[data-tooltip]") : null;

/** The embedded editor is a native view that would cover a tooltip reaching over it. */
const boundsOf = (anchor: HTMLElement) =>
  anchor.closest("[data-tooltip-bounds]")?.getBoundingClientRect() ??
  new DOMRect(0, 0, window.innerWidth, window.innerHeight);

function placeBeside(anchor: DOMRect, tip: DOMRect, bounds: DOMRect) {
  const below = anchor.bottom + GAP_PX;
  const fitsBelow = below + tip.height + VIEWPORT_MARGIN_PX <= window.innerHeight;
  const left = anchor.left + (anchor.width - tip.width) / 2;
  const rightmost = bounds.right - tip.width - VIEWPORT_MARGIN_PX;
  return {
    top: fitsBelow ? below : anchor.top - tip.height - GAP_PX,
    left: Math.max(bounds.left + VIEWPORT_MARGIN_PX, Math.min(left, rightmost)),
  };
}

/** Shows the tooltip of the hovered element described with `tooltip()`; mounted once per window. */
export function TooltipLayer() {
  const [tip, setTip] = useState<Tip | null>(null);
  const tipRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let hovered: HTMLElement | null = null;
    let shown = false;
    let hiddenAt = -Infinity;
    let timer: ReturnType<typeof setTimeout> | undefined;

    const show = (anchor: HTMLElement, warm: boolean) => {
      if (!anchor.isConnected) return;
      shown = true;
      setTip({
        anchor,
        label: anchor.dataset.tooltip!,
        shortcut: anchor.dataset.tooltipShortcut,
        warm,
      });
    };
    const hide = () => {
      clearTimeout(timer);
      if (!shown) return;
      shown = false;
      hiddenAt = performance.now();
      setTip(null);
    };
    const dismiss = () => {
      hide();
      hiddenAt = -Infinity;
    };
    const onPointerOver = (event: PointerEvent) => {
      const anchor = anchorAt(event.target);
      if (anchor === hovered) return;
      hovered = anchor;
      hide();
      if (!anchor) return;
      if (performance.now() - hiddenAt < WARM_MS) show(anchor, true);
      else timer = setTimeout(() => show(anchor, false), SHOW_DELAY_MS);
    };
    const onPointerLeave = () => {
      hovered = null;
      dismiss();
    };

    document.addEventListener("pointerover", onPointerOver);
    document.documentElement.addEventListener("pointerleave", onPointerLeave);
    document.addEventListener("pointerdown", dismiss, true);
    document.addEventListener("keydown", dismiss, true);
    window.addEventListener("scroll", dismiss, true);
    window.addEventListener("blur", dismiss);
    return () => {
      clearTimeout(timer);
      document.removeEventListener("pointerover", onPointerOver);
      document.documentElement.removeEventListener("pointerleave", onPointerLeave);
      document.removeEventListener("pointerdown", dismiss, true);
      document.removeEventListener("keydown", dismiss, true);
      window.removeEventListener("scroll", dismiss, true);
      window.removeEventListener("blur", dismiss);
    };
  }, []);

  useLayoutEffect(() => {
    if (!tip || !tipRef.current) return;
    const { top, left } = placeBeside(
      tip.anchor.getBoundingClientRect(),
      tipRef.current.getBoundingClientRect(),
      boundsOf(tip.anchor)
    );
    tipRef.current.style.top = `${top}px`;
    tipRef.current.style.left = `${left}px`;
  }, [tip]);

  if (!tip) return null;
  return (
    <div
      ref={tipRef}
      data-testid="tooltip"
      aria-hidden="true"
      className={`fixed z-[60] flex items-center gap-1.5 pointer-events-none whitespace-nowrap rounded-md border border-border bg-bg-active px-2 py-1 text-xs text-text-primary shadow-lg ${
        tip.warm ? "" : "motion-tooltip"
      }`}
    >
      {tip.label}
      {tip.shortcut && (
        <span className="text-[0.625rem] text-text-secondary">
          <Kbd>{tip.shortcut}</Kbd>
        </span>
      )}
    </div>
  );
}
