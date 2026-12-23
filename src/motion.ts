export const EASE_ENTER = "cubic-bezier(0.16, 1, 0.3, 1)";
export const EASE_EXIT = "cubic-bezier(0.4, 0, 1, 1)";

/** Copying more than this to animate it out would cost more than the exit is worth. */
const MAX_LEAVING_ELEMENTS = 4000;

/** Rows only render their off-screen overflow, such as menus, while they hold this. */
const KEPT_DATA_ATTRIBUTE = "data-overflows-row";

type Exit = (copy: HTMLElement) => Animation[];

function prefersReducedMotion() {
  return window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;
}

export function canAnimate(element: Element) {
  return typeof element.animate === "function" && !prefersReducedMotion();
}

const withDescendants = (element: HTMLElement) => [
  element,
  ...element.querySelectorAll<HTMLElement>("*"),
];

function makeAnonymous(element: HTMLElement) {
  for (const { name } of [...element.attributes]) {
    const identifies = ["id", "role", "name"].includes(name) || name.startsWith("data-");
    if (identifies && name !== KEPT_DATA_ATTRIBUTE) element.removeAttribute(name);
  }
}

function copyFieldState(from: HTMLElement, to: HTMLElement) {
  if (from instanceof HTMLInputElement && to instanceof HTMLInputElement) {
    if (from.type === "file") return;
    to.value = from.value;
    to.checked = from.checked;
  } else if (from instanceof HTMLTextAreaElement && to instanceof HTMLTextAreaElement) {
    to.value = from.value;
  } else if (from instanceof HTMLSelectElement && to instanceof HTMLSelectElement) {
    to.selectedIndex = from.selectedIndex;
  }
}

/** An inert copy of `element` as it looks now; `mount` attaches it and restores its scrolling. */
export function leavingCopy(element: HTMLElement) {
  const originals = withDescendants(element);
  if (originals.length > MAX_LEAVING_ELEMENTS) return null;
  const copy = element.cloneNode(true) as HTMLElement;
  const copies = withDescendants(copy);
  const scrolled = originals.flatMap(({ scrollTop, scrollLeft }, index) =>
    scrollTop || scrollLeft ? [{ element: copies[index], scrollTop, scrollLeft }] : []
  );
  copies.forEach((copied, index) => {
    makeAnonymous(copied);
    copyFieldState(originals[index], copied);
  });
  copy.querySelectorAll("iframe").forEach((frame) => frame.remove());
  copy.dataset.leaving = "";
  copy.inert = true;
  copy.setAttribute("aria-hidden", "true");
  copy.style.pointerEvents = "none";
  const mount = (parent: Element) => {
    parent.append(copy);
    for (const { element: target, scrollTop, scrollLeft } of scrolled) {
      target.scrollTop = scrollTop;
      target.scrollLeft = scrollLeft;
    }
  };
  return { copy, mount };
}

export function removeWhenDone(copy: HTMLElement, animations: Animation[]) {
  void Promise.allSettled(animations.map((animation) => animation.finished)).then(() =>
    copy.remove()
  );
}

/**
 * Animates out a copy of an element React is about to remove, so what closes stops taking clicks,
 * focus and shortcuts at once and its contents need no freezing. For elements out of the flow.
 */
function playExit(element: HTMLElement, exit: Exit) {
  const parent = element.parentElement;
  if (!parent || !canAnimate(element)) return;
  const leaving = leavingCopy(element);
  if (!leaving) return;
  queueMicrotask(() => {
    if (element.isConnected || !parent.isConnected) return;
    leaving.mount(parent);
    removeWhenDone(leaving.copy, exit(leaving.copy));
  });
}

const leaveWith = (exit: Exit) => (element: HTMLElement | null) => () => {
  if (element) playExit(element, exit);
};

const animateOut = (element: Element, to: Keyframe, duration: number) =>
  element.animate([{ opacity: 1, transform: "none" }, to], {
    duration,
    easing: EASE_EXIT,
    fill: "forwards",
  });

/** Ref callbacks: attach one to an element to play its exit when it unmounts. */
export const leaveMenu = leaveWith((copy) => [animateOut(copy, { opacity: 0 }, 90)]);

export const leaveOverlay = leaveWith((copy) => [
  animateOut(copy, { opacity: 0 }, 120),
  ...[...copy.children].map((dialog) =>
    animateOut(dialog, { transform: "translateY(4px) scale(0.985)" }, 120)
  ),
]);

const leaveFromBottom = (copy: HTMLElement) => [
  animateOut(copy, { opacity: 0, transform: "translateY(6px)" }, 140),
];

export const leaveToast = leaveWith(leaveFromBottom);

/** Keeps the copy where the panel was, measured from the bottom, which stays put as it closes. */
export const leaveAboveComposer = (panel: HTMLElement | null) => () => {
  if (!panel) return;
  const { offsetLeft, offsetTop, offsetWidth, offsetHeight, parentElement } = panel;
  const bottom = (parentElement?.clientHeight ?? 0) - offsetTop - offsetHeight;
  playExit(panel, (copy) => {
    Object.assign(copy.style, {
      position: "absolute",
      margin: "0",
      left: `${offsetLeft}px`,
      bottom: `${bottom}px`,
      width: `${offsetWidth}px`,
    });
    return leaveFromBottom(copy);
  });
};

export const leaveFading = leaveWith((copy) => [animateOut(copy, { opacity: 0 }, 120)]);

export const leaveSidePanel = leaveWith((copy) => [
  animateOut(copy, { opacity: 0, transform: "translateX(16px)" }, 120),
]);
