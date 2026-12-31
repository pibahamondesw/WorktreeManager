import {
  FocusEvent,
  KeyboardEvent,
  RefObject,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";
import { controlsInside, neighborOfFocused } from "../../focus";
import { useLayer } from "../../hooks/useLayer";
import { placeAt, placeBeside, Placement, PlacementPreference, Point } from "./popoverPlacement";
import { PopoverSurface, PopoverSurfaceProps } from "./PopoverSurface";

type Anchor = RefObject<HTMLElement | null> | Point;

export interface PopoverProps
  extends Omit<PopoverSurfaceProps, "style">, Partial<PlacementPreference> {
  /** The control that opens it, or the point where it was asked for. */
  anchor: Anchor;
  onClose: () => void;
}

const anchorElement = (anchor: Anchor) => ("current" in anchor ? anchor.current : null);

const holds = (element: HTMLElement | null, target: EventTarget | null) =>
  target instanceof Node && !!element?.contains(target);

const isElsewhere = (surface: HTMLElement | null, anchor: Anchor, target: EventTarget | null) =>
  !holds(surface, target) && !holds(anchorElement(anchor), target);

/** Moves the focus itself, since WebKit skips links and the document ends after the popover. */
function cycleTab(event: KeyboardEvent<HTMLElement>) {
  if (event.key !== "Tab") return;
  event.preventDefault();
  const controls = controlsInside(event.currentTarget);
  neighborOfFocused(controls, event.shiftKey ? "previous" : "next")?.focus();
}

/** What opens over the app next to its anchor, and closes with Escape or by going elsewhere. */
export function Popover({
  ref,
  anchor,
  side = "below",
  align = "start",
  onClose,
  className = "",
  ...props
}: PopoverProps) {
  const surfaceRef = useRef<HTMLDivElement>(null);
  useImperativeHandle(ref, () => surfaceRef.current!);
  const [placement, setPlacement] = useState<Placement>({ style: { top: 0, left: 0 }, origin: "" });

  useLayoutEffect(() => {
    const surface = surfaceRef.current!;
    setPlacement(
      "current" in anchor
        ? placeBeside(anchor.current!.getBoundingClientRect(), surface, { side, align })
        : placeAt(anchor, surface)
    );
  }, [anchor, side, align]);

  useLayer(surfaceRef, { onClose });

  useEffect(() => {
    const closeFromOutside = (event: PointerEvent) => {
      if (isElsewhere(surfaceRef.current, anchor, event.target)) onClose();
    };
    const closeWhenAnchorMoves = ({ target }: Event) => {
      const element = anchorElement(anchor);
      const movesAnchor = !(target instanceof Node) || !element || target.contains(element);
      if (movesAnchor && !holds(surfaceRef.current, target)) onClose();
    };
    document.addEventListener("pointerdown", closeFromOutside, true);
    window.addEventListener("resize", onClose);
    window.addEventListener("scroll", closeWhenAnchorMoves, true);
    return () => {
      document.removeEventListener("pointerdown", closeFromOutside, true);
      window.removeEventListener("resize", onClose);
      window.removeEventListener("scroll", closeWhenAnchorMoves, true);
    };
  }, [anchor, onClose]);

  const closeWhenFocusLeaves = ({ currentTarget, relatedTarget }: FocusEvent<HTMLElement>) => {
    if (relatedTarget && isElsewhere(currentTarget, anchor, relatedTarget)) onClose();
  };

  return createPortal(
    <PopoverSurface
      ref={surfaceRef}
      role="dialog"
      tabIndex={-1}
      onKeyDown={cycleTab}
      onClick={(event) => event.stopPropagation()}
      {...props}
      onMouseDown={(event) => event.stopPropagation()}
      onBlur={closeWhenFocusLeaves}
      style={placement.style}
      className={`fixed max-w-[calc(100vw-1rem)] overflow-y-auto focus:outline-none ${placement.origin} ${className}`}
    />,
    document.body
  );
}
