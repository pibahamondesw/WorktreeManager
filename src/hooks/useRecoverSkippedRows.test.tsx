// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { renderHook } from "@testing-library/react";
import { useRecoverSkippedRows } from "./useRecoverSkippedRows";

const VIEWPORT = { top: 0, bottom: 500 };

type RowState = { top: number; skipped: boolean; hidden?: boolean };

function box(top: number, height: number) {
  return { top, bottom: top + height, left: 0, right: 100, width: 100, height } as DOMRect;
}

function listWith(states: RowState[]) {
  const container = document.createElement("div");
  container.getBoundingClientRect = () => box(VIEWPORT.top, VIEWPORT.bottom);
  const rows = states.map((state) => {
    const row = document.createElement("div");
    row.className = "offscreen-lazy";
    row.getBoundingClientRect = () => box(state.top, 100);
    row.checkVisibility = () => !state.hidden;
    const card = document.createElement("div");
    card.checkVisibility = () => !state.skipped;
    row.append(card);
    container.append(row);
    return row;
  });
  document.body.append(container);
  return { ref: { current: container }, rows };
}

function renderRecovery(ref: { current: HTMLElement | null }, order = "a,b") {
  return renderHook((props) => useRecoverSkippedRows(ref, props.order), {
    initialProps: { order },
  });
}

const advanceRendering = () => {
  vi.advanceTimersToNextFrame();
  vi.advanceTimersToNextFrame();
};

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame"] });
});

afterEach(() => {
  vi.useRealTimers();
  document.body.replaceChildren();
});

it("renders rows left skipped on screen visibly for a frame once the new order has rendered", () => {
  const { ref, rows } = listWith([
    { top: 0, skipped: false },
    { top: 120, skipped: true },
  ]);
  renderRecovery(ref);

  advanceRendering();
  expect(rows[0].style.contentVisibility).toBe("");
  expect(rows[1].style.contentVisibility).toBe("visible");

  advanceRendering();
  expect(rows[1].style.contentVisibility).toBe("");
});

it("leaves skipped rows off screen or in a collapsed section alone", () => {
  const { ref, rows } = listWith([
    { top: 600, skipped: true },
    { top: 0, skipped: true, hidden: true },
  ]);
  renderRecovery(ref);

  advanceRendering();
  expect(rows.map((row) => row.style.contentVisibility)).toEqual(["", ""]);
});

it("checks again when the order changes", () => {
  const states = [{ top: 0, skipped: false }];
  const { ref, rows } = listWith(states);
  const view = renderRecovery(ref);
  advanceRendering();

  states[0].skipped = true;
  view.rerender({ order: "b,a" });
  advanceRendering();
  expect(rows[0].style.contentVisibility).toBe("visible");
});

it("restores the rows it made visible when the list unmounts mid-recovery", () => {
  const { ref, rows } = listWith([{ top: 0, skipped: true }]);
  const view = renderRecovery(ref);
  advanceRendering();

  view.unmount();
  expect(rows[0].style.contentVisibility).toBe("");
});

function skipEvent(skipped: boolean) {
  const event = new Event("contentvisibilityautostatechange");
  return Object.assign(event, { skipped });
}

it("renders a row skipped later on screen visibly for a frame", () => {
  const { ref, rows } = listWith([{ top: 0, skipped: false }]);
  renderRecovery(ref);
  advanceRendering();

  rows[0].dispatchEvent(skipEvent(true));
  expect(rows[0].style.contentVisibility).toBe("visible");

  advanceRendering();
  expect(rows[0].style.contentVisibility).toBe("");
});

it("ignores rows shown, skipped off screen or outside the list", () => {
  const { ref, rows } = listWith([
    { top: 0, skipped: false },
    { top: 600, skipped: false },
  ]);
  const outsider = document.createElement("div");
  document.body.append(outsider);
  renderRecovery(ref);

  rows[0].dispatchEvent(skipEvent(false));
  rows[1].dispatchEvent(skipEvent(true));
  outsider.dispatchEvent(skipEvent(true));
  document.dispatchEvent(skipEvent(true));
  expect(rows.map((row) => row.style.contentVisibility)).toEqual(["", ""]);
  expect(outsider.style.contentVisibility).toBe("");
});

it("stops listening once unmounted", () => {
  const { ref, rows } = listWith([{ top: 0, skipped: false }]);
  renderRecovery(ref).unmount();

  rows[0].dispatchEvent(skipEvent(true));
  expect(rows[0].style.contentVisibility).toBe("");
});

it("ignores state changes once the list is gone", () => {
  const { rows } = listWith([{ top: 0, skipped: true }]);
  renderRecovery({ current: null });
  advanceRendering();

  rows[0].dispatchEvent(skipEvent(true));
  expect(rows[0].style.contentVisibility).toBe("");
});

it("recovers a row skipped late only once until the order changes", () => {
  const { ref, rows } = listWith([{ top: 0, skipped: false }]);
  const view = renderRecovery(ref);
  advanceRendering();
  rows[0].dispatchEvent(skipEvent(true));
  advanceRendering();

  rows[0].dispatchEvent(skipEvent(true));
  expect(rows[0].style.contentVisibility).toBe("");

  view.rerender({ order: "b,a" });
  advanceRendering();
  rows[0].dispatchEvent(skipEvent(true));
  expect(rows[0].style.contentVisibility).toBe("visible");
});

it("keeps a row visible for a whole frame when it is recovered again mid-recovery", () => {
  const { ref, rows } = listWith([{ top: 0, skipped: true }]);
  renderRecovery(ref);
  advanceRendering();
  vi.advanceTimersToNextFrame();

  rows[0].dispatchEvent(skipEvent(true));
  vi.advanceTimersToNextFrame();
  expect(rows[0].style.contentVisibility).toBe("visible");

  vi.advanceTimersToNextFrame();
  expect(rows[0].style.contentVisibility).toBe("");
});
