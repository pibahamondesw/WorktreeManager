// @vitest-environment jsdom
import { afterEach, expect, it } from "vitest";
import { cleanup, render } from "@testing-library/react";
import { TaskIndicatorDot } from "./TaskIndicatorDot";

afterEach(cleanup);

const ripple = () => document.querySelector(".motion-ripple");

it("ripples when it changes to a state that waits for the user, not on load", () => {
  const view = render(<TaskIndicatorDot indicator="working" />);
  expect(ripple()).toBeNull();
  view.rerender(<TaskIndicatorDot indicator="input" />);
  expect(ripple()).not.toBeNull();
});

it("does not ripple when work starts", () => {
  const view = render(<TaskIndicatorDot indicator="idle" />);
  view.rerender(<TaskIndicatorDot indicator="working" />);
  expect(ripple()).toBeNull();
});
