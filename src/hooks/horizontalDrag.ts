import { PointerEvent as ReactPointerEvent } from "react";

/** Reports how far the pointer is from where it pressed the handle, until it is released. */
export function trackHorizontalDrag(
  event: ReactPointerEvent<HTMLElement>,
  onMove: (distance: number) => void,
  onEnd: () => void
) {
  if (event.button !== 0) return;
  event.preventDefault();
  const handle = event.currentTarget;
  const originX = event.clientX;
  const previousUserSelect = document.body.style.userSelect;
  document.body.style.userSelect = "none";
  handle.setPointerCapture(event.pointerId);

  const move = (moved: PointerEvent) => onMove(moved.clientX - originX);
  const end = () => {
    handle.removeEventListener("pointermove", move);
    handle.removeEventListener("pointerup", end);
    handle.removeEventListener("pointercancel", end);
    document.body.style.userSelect = previousUserSelect;
    onEnd();
  };
  handle.addEventListener("pointermove", move);
  handle.addEventListener("pointerup", end);
  handle.addEventListener("pointercancel", end);
}
