import { RefObject, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { controlsInside } from "../focus";
import { useEditorOcclusion } from "./useEditorOcclusion";

interface LayerOptions {
  onClose: () => void;
  /** Covers the whole window: keeps the focus inside and hides the native editor. */
  modal?: boolean;
  /** Returns false to stay open while it asks; calling `close` then goes ahead. */
  canClose?: (close: () => void) => boolean;
}

interface Layer {
  element: HTMLElement;
  latest: RefObject<LayerOptions>;
  returnFocus: HTMLElement | null;
}

const MODAL = '[aria-modal="true"]';

/** Marks where panels cover each other; those in different areas sit side by side. */
export const LAYER_AREA = { "data-layer-area": "" };

const layers = new Set<Layer>();

const modalAround = (layer: Layer) => layer.element.closest<HTMLElement>(MODAL);

/** Modals cover everything else; among equals, what comes later in the document is drawn on top. */
function byDrawingOrder(a: Layer, b: Layer) {
  const coverage = Number(!!modalAround(a)) - Number(!!modalAround(b));
  if (coverage !== 0) return coverage;
  const follows = a.element.compareDocumentPosition(b.element) & Node.DOCUMENT_POSITION_FOLLOWING;
  return follows ? -1 : 1;
}

const isDrawn = ({ element }: Layer) => !element.closest("[hidden]");

const drawnLayers = () => [...layers].filter(isDrawn).sort(byDrawingOrder);
const topLayer = () => drawnLayers().at(-1);

function topModal() {
  const top = topLayer();
  return top ? modalAround(top) : null;
}

const areaOf = ({ element }: Layer) => element.closest("[data-layer-area]");

function isCovered(layer: Layer) {
  const overlapping = (other: Layer) => !!modalAround(other) || areaOf(other) === areaOf(layer);
  return drawnLayers().filter(overlapping).at(-1) !== layer;
}

function layerHolding(target: EventTarget | null) {
  const holdsTarget = ({ element }: Layer) => target instanceof Node && element.contains(target);
  return drawnLayers().filter(holdsTarget).at(-1);
}

/** For what refreshes behind an open menu or panel. Modals keep the focus on their own. */
export function focusIsInPanel() {
  const layer = layerHolding(document.activeElement);
  return !!layer && !modalAround(layer);
}

/** Panels can sit side by side, so the one holding the focus wins unless a modal covers them. */
const layerFor = (target: EventTarget | null) =>
  topModal() ? topLayer() : (layerHolding(target) ?? topLayer());

function requestClose({ onClose, canClose }: LayerOptions) {
  if (canClose?.(onClose) !== false) onClose();
}

const isPlainEscape = (event: KeyboardEvent) =>
  event.key === "Escape" &&
  !event.defaultPrevented &&
  !event.isComposing &&
  !event.metaKey &&
  !event.ctrlKey &&
  !event.altKey;

function closeWithEscape(event: KeyboardEvent) {
  const layer = layerFor(event.target);
  if (!layer || !isPlainEscape(event)) return;
  event.preventDefault();
  event.stopPropagation();
  requestClose(layer.latest.current);
}

const isBehind = (modal: HTMLElement, target: EventTarget | null) =>
  target instanceof HTMLElement && target !== document.body && !modal.contains(target);

/** Runs before the focused element's own handlers, which must not act from behind a modal. */
function interceptEscapeBehindModal(event: KeyboardEvent) {
  const modal = topModal();
  if (modal && isBehind(modal, event.target)) closeWithEscape(event);
}

function cycleTabInModal(event: KeyboardEvent) {
  const modal = topModal();
  if (!modal || event.key !== "Tab" || event.defaultPrevented) return;
  const controls = controlsInside(modal);
  const focused = document.activeElement;
  const leavesBackwards = event.shiftKey && (focused === controls[0] || focused === modal);
  const leavesForwards = !event.shiftKey && focused === controls.at(-1);
  if (!leavesBackwards && !leavesForwards) return;
  event.preventDefault();
  controls.at(leavesBackwards ? -1 : 0)?.focus();
}

function keepFocusInModal(event: FocusEvent) {
  const modal = topModal();
  if (!modal || !isBehind(modal, event.target)) return;
  const previous = event.relatedTarget;
  const wasInside = previous instanceof HTMLElement && modal.contains(previous);
  (wasInside ? previous : modal).focus();
}

function addLayer(layer: Layer) {
  if (layers.size === 0) {
    window.addEventListener("keydown", interceptEscapeBehindModal, true);
    document.addEventListener("keydown", closeWithEscape);
    document.addEventListener("keydown", cycleTabInModal);
    document.addEventListener("focusin", keepFocusInModal);
  }
  layers.add(layer);
}

function removeLayer(layer: Layer) {
  layers.delete(layer);
  if (layers.size > 0) return;
  window.removeEventListener("keydown", interceptEscapeBehindModal, true);
  document.removeEventListener("keydown", closeWithEscape);
  document.removeEventListener("keydown", cycleTabInModal);
  document.removeEventListener("focusin", keepFocusInModal);
}

const focusIsNowhere = () => !document.activeElement || document.activeElement === document.body;

const connectedElement = (element: Element | null) =>
  element instanceof HTMLElement && element.isConnected ? element : null;

const openModals = () => drawnLayers().filter(({ latest }) => latest.current.modal);

function askFrom(modals: Layer[], leave: () => void) {
  const asking = modals.findIndex(({ latest }, index) => {
    const goOn = () => askFrom(modals.slice(index + 1), leave);
    return latest.current.canClose?.(goOn) === false;
  });
  if (asking === -1) return leave();
  for (const { latest } of modals.slice(0, asking)) latest.current.onClose();
}

/**
 * Runs `leave`, which takes the app elsewhere, once no open modal has something to lose. The one
 * that asks is uncovered first.
 */
export const leaveModals = (leave: () => void) => askFrom(openModals().reverse(), leave);

/** For closing modals to show something else, which takes the focus instead of what opened them. */
export function forgetModalFocusReturn() {
  for (const layer of openModals()) layer.returnFocus = null;
}

/** A menu closes as it opens a dialog, which then returns the focus to what opened the menu. */
const openersInOrder = () => [
  document.activeElement,
  layerHolding(document.activeElement)?.returnFocus ?? null,
];

/**
 * Registers `ref` as a layer while it is mounted: Escape only reaches the top one, and the layer
 * takes the focus and gives it back. Returns how to close it asking first, as Escape does.
 */
export function useLayer(ref: RefObject<HTMLElement | null>, options: LayerOptions) {
  const { modal = false } = options;
  useEditorOcclusion(modal);
  const [openers] = useState(openersInOrder);
  const opener = useRef<HTMLElement | null>(null);
  const latest = useRef(options);
  useLayoutEffect(() => {
    latest.current = options;
  });

  useEffect(() => {
    const element = ref.current!;
    opener.current ??=
      openers.map(connectedElement).find(Boolean) ?? connectedElement(document.activeElement);
    const layer: Layer = { element, latest, returnFocus: opener.current };
    addLayer(layer);
    if (!isCovered(layer) && !element.contains(document.activeElement)) element.focus();
    return () => {
      removeLayer(layer);
      if (focusIsNowhere()) connectedElement(layer.returnFocus)?.focus({ preventScroll: true });
    };
  }, [ref, openers]);

  return useCallback(() => requestClose(latest.current), []);
}
