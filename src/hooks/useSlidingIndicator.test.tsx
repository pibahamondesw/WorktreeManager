// @vitest-environment jsdom
import { useRef } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, render } from "@testing-library/react";
import { useSlidingIndicator } from "./useSlidingIndicator";
import { fakeAnimations } from "../motion.fixture";

const TABS = ["chat", "terminal"];
const TAB_PX = 80;

function Tabs({ active }: { active: string }) {
  const ref = useRef<HTMLDivElement>(null);
  useSlidingIndicator(ref, active);
  return (
    <div ref={ref}>
      {TABS.map((tab) => (
        <button key={tab} data-tab={tab}>
          {tab === active && <span data-active-indicator />}
        </button>
      ))}
    </div>
  );
}

let animations: ReturnType<typeof fakeAnimations>;

beforeEach(() => {
  animations = fakeAnimations();
  vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (this: Element) {
    const tab = this.closest<HTMLElement>("[data-tab]")?.dataset.tab;
    return new DOMRect(tab ? TABS.indexOf(tab) * TAB_PX : 0, 0, TAB_PX, 2);
  });
});

afterEach(() => {
  cleanup();
  animations.restore();
  vi.restoreAllMocks();
});

it("slides from the previous tab, and only when the tab changes", () => {
  const view = render(<Tabs active="chat" />);
  view.rerender(<Tabs active="chat" />);
  expect(animations.started).toEqual([]);

  view.rerender(<Tabs active="terminal" />);
  expect(animations.started).toHaveLength(1);
  expect(animations.started[0].keyframes[0]).toMatchObject({
    transform: "translateX(-80px) scaleX(1)",
  });
});
