// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { act, cleanup, render } from "@testing-library/react";
import { leaveAboveComposer, leaveMenu, leaveOverlay, leaveSidePanel, leavingCopy } from "./motion";
import { fakeAnimations } from "./motion.fixture";

let animations: ReturnType<typeof fakeAnimations>;

beforeEach(() => {
  animations = fakeAnimations();
});

afterEach(() => {
  cleanup();
  animations.restore();
  vi.unstubAllGlobals();
});

const leaving = () => document.querySelector<HTMLElement>("[data-leaving]");

async function close(view: ReturnType<typeof render>) {
  await act(async () => view.rerender(<main />));
}

const menu = (
  <main>
    <div ref={leaveMenu} id="menu" role="menu" data-testid="menu">
      <input name="query" defaultValue="" />
    </div>
  </main>
);

it("leaves an inert, anonymous copy that goes away when its exit ends", async () => {
  const view = render(menu);
  view.container.querySelector("input")!.value = "typed";
  await close(view);

  const copy = leaving()!;
  expect(copy.inert).toBe(true);
  expect(copy.getAttribute("aria-hidden")).toBe("true");
  for (const name of ["id", "role", "data-testid"]) expect(copy.hasAttribute(name)).toBe(false);
  expect(copy.querySelector("input")!.value).toBe("typed");
  expect(copy.querySelector("input")!.hasAttribute("name")).toBe(false);

  await act(async () => animations.finish());
  expect(leaving()).toBeNull();
});

it("leaves nothing behind when motion is reduced", async () => {
  vi.stubGlobal("matchMedia", () => ({ matches: true }));
  const view = render(menu);
  await close(view);
  expect(leaving()).toBeNull();
});

it("leaves nothing behind when its whole surface closed", async () => {
  const view = render(menu);
  await act(async () => view.unmount());
  expect(leaving()).toBeNull();
});

it("animates the overlay together with its dialog", async () => {
  const view = render(
    <main>
      <div ref={leaveOverlay}>
        <div>Dialog</div>
      </div>
    </main>
  );
  await close(view);
  expect(animations.started).toHaveLength(2);
});

it("moves a side panel out sideways", async () => {
  const view = render(
    <main>
      <aside ref={leaveSidePanel} />
    </main>
  );
  await close(view);
  expect(animations.started[0].keyframes[1]).toMatchObject({ transform: "translateX(16px)" });
});

it("takes a panel above the composer out of the flow", async () => {
  const view = render(
    <main>
      <section ref={leaveAboveComposer} />
    </main>
  );
  await close(view);
  expect(leaving()!.style.position).toBe("absolute");
});

it("does not copy a surface too large to be worth it", () => {
  const large = document.createElement("div");
  large.innerHTML = "<i></i>".repeat(4001);
  expect(leavingCopy(large)).toBeNull();
});

it("keeps the state of fields and scrolling, without embedded pages", () => {
  const element = document.createElement("div");
  element.innerHTML =
    "<textarea></textarea><select><option>a</option><option>b</option></select>" +
    "<input type='checkbox'><input type='file'><iframe></iframe>";
  element.querySelector("textarea")!.value = "draft";
  element.querySelector("select")!.selectedIndex = 1;
  element.querySelector("input")!.checked = true;
  element.scrollTop = 40;

  const { copy, mount } = leavingCopy(element)!;
  mount(document.createElement("div"));
  expect(copy.querySelector("textarea")!.value).toBe("draft");
  expect(copy.querySelector("select")!.selectedIndex).toBe(1);
  expect(copy.querySelector("input")!.checked).toBe(true);
  expect(copy.querySelector("iframe")).toBeNull();
  expect(copy.scrollTop).toBe(40);
});
