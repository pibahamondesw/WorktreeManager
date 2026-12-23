// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { act, cleanup, render } from "@testing-library/react";
import { ListMotion } from "./ListMotion";
import { fakeAnimations } from "../../motion.fixture";

const ROW_PX = 50;

let animations: ReturnType<typeof fakeAnimations>;

beforeEach(() => {
  animations = fakeAnimations();
  vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (this: Element) {
    const rows = [...document.querySelectorAll("[data-motion-row]")];
    const top = Math.max(0, rows.indexOf(this)) * ROW_PX;
    return new DOMRect(0, top, 100, ROW_PX);
  });
});

afterEach(() => {
  cleanup();
  animations.restore();
  vi.restoreAllMocks();
});

const list = (rows: string[], scope = "all") => (
  <ListMotion rows={rows} scope={scope}>
    {rows.map((row) => (
      <div key={row} data-motion-row={row}>
        {row}
      </div>
    ))}
  </ListMotion>
);

const moves = () =>
  animations.started.map(({ element, keyframes }) => [
    element.textContent,
    keyframes[0].translate ?? "leaves",
  ]);

it("moves the rows that changed place from where they were", () => {
  const view = render(list(["a", "b", "c"]));
  view.rerender(list(["b", "a", "c"]));
  expect(moves()).toEqual([
    ["b", "0 50px"],
    ["a", "0 -50px"],
  ]);
});

it("brings a new row in", () => {
  const view = render(list(["a"]));
  view.rerender(list(["a", "b"]));
  expect(moves()).toEqual([["b", "0 8px"]]);
});

it("lets a removed row leave while the rest close the gap", async () => {
  const view = render(list(["a", "b"]));
  view.rerender(list(["b"]));
  expect(moves()).toEqual([
    ["b", "0 50px"],
    ["a", "leaves"],
  ]);
  expect(view.container.querySelector("[data-leaving]")).not.toBeNull();
  await act(async () => animations.finish());
  expect(view.container.querySelector("[data-leaving]")).toBeNull();
});

it("replaces the rows without motion when it shows something else", () => {
  const view = render(list(["a", "b"]));
  view.rerender(list(["b", "a"], "project"));
  expect(animations.started).toEqual([]);
});

it("does not move rows that stay out of sight", () => {
  const above = Array.from({ length: 40 }, (_, index) => `row-${index}`);
  const view = render(list([...above, "x", "y"]));
  view.rerender(list([...above, "y", "x"]));
  expect(animations.started).toEqual([]);
});

it("takes over from a move still playing", () => {
  const view = render(list(["a", "b"]));
  view.rerender(list(["b", "a"]));
  view.rerender(list(["a", "b"]));
  expect(animations.started.map(({ cancelled }) => cancelled)).toEqual([true, true, false, false]);
});
