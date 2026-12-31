const FOCUSABLE =
  'button, input, select, textarea, summary, iframe, a[href], [contenteditable="true"], [tabindex="0"]';

export const controlsInside = (container: HTMLElement) =>
  [...container.querySelectorAll<HTMLElement>(FOCUSABLE)].filter(
    (element) =>
      !element.closest("[hidden]") && !element.matches(":disabled") && element.tabIndex >= 0
  );

/** The control after or before the focused one, going around at the ends. */
export function neighborOfFocused(controls: HTMLElement[], direction: "next" | "previous") {
  const focused = controls.findIndex((control) => control === document.activeElement);
  return direction === "next"
    ? controls[(focused + 1) % controls.length]
    : controls.at(Math.max(focused, 0) - 1);
}
