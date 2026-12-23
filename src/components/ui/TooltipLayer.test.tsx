// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { TooltipLayer } from "./TooltipLayer";
import { tooltip } from "./tooltip";

beforeEach(() => {
  vi.useFakeTimers();
  render(
    <>
      <button {...tooltip("Refresh", "⌘R")} />
      <button {...tooltip("Settings")} />
      <aside data-tooltip-bounds>
        <button {...tooltip("Add workspace")} />
      </aside>
      <p>Outside</p>
      <TooltipLayer />
    </>
  );
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const tip = () => screen.queryByTestId("tooltip");
const hover = (name: string) => fireEvent.pointerOver(screen.getByRole("button", { name }));
const wait = (ms: number) => {
  act(() => {
    vi.advanceTimersByTime(ms);
  });
};

it("shows the name and shortcut after resting on a button", () => {
  hover("Refresh");
  wait(399);
  expect(tip()).toBeNull();
  wait(1);
  expect(tip()).toHaveTextContent("Refresh⌘R");
});

it("does not show when the pointer only passes over", () => {
  hover("Refresh");
  fireEvent.pointerOver(screen.getByText("Outside"));
  wait(1000);
  expect(tip()).toBeNull();
});

it("shows the next one at once while moving between buttons", () => {
  hover("Refresh");
  wait(400);
  hover("Settings");
  expect(tip()).toHaveTextContent("Settings");
});

it.each([
  ["a click", () => fireEvent.pointerDown(document.body)],
  ["a key", () => fireEvent.keyDown(document.body, { key: "a" })],
  ["scrolling", () => fireEvent.scroll(window)],
  ["leaving the window", () => fireEvent.pointerLeave(document.documentElement)],
])("hides on %s and then waits again", (_name, dismiss) => {
  hover("Refresh");
  wait(400);
  dismiss();
  expect(tip()).toBeNull();
  hover("Settings");
  expect(tip()).toBeNull();
});

it("stays inside the bounds of its surface", () => {
  vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (this: Element) {
    if (this.matches("[data-tooltip-bounds]")) return new DOMRect(0, 0, 240, 48);
    if (this.matches("button")) return new DOMRect(200, 12, 24, 24);
    return new DOMRect(0, 0, 130, 26);
  });
  hover("Add workspace");
  wait(400);
  expect(tip()).toHaveStyle({ left: "102px", top: "42px" });
  vi.restoreAllMocks();
});
