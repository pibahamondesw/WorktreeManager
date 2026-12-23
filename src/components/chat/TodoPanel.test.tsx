// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { act, cleanup, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { TodoPanel } from "./TodoPanel";
import { TodoItem } from "../../services/chat";

beforeEach(() => void vi.useFakeTimers());

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const plan = (...statuses: TodoItem["status"][]) =>
  statuses.map((status, index) => ({ text: `Step ${index}`, status }));

it("shows the finished plan for a moment before leaving", () => {
  const view = render(<TodoPanel todos={plan("completed", "inProgress")} />);
  expect(screen.getByText("Plan 1/2")).toBeInTheDocument();
  view.rerender(<TodoPanel todos={plan("completed", "completed")} />);
  expect(screen.getByText("Plan complete")).toBeInTheDocument();
  act(() => {
    vi.advanceTimersByTime(1500);
  });
  expect(screen.queryByRole("region", { name: "Plan" })).not.toBeInTheDocument();
});

it("does not show a plan that was already complete", () => {
  render(<TodoPanel todos={plan("completed")} />);
  expect(screen.queryByRole("region", { name: "Plan" })).not.toBeInTheDocument();
});

it("leaves at once when the plan is cleared", () => {
  const view = render(<TodoPanel todos={plan("inProgress")} />);
  view.rerender(<TodoPanel todos={[]} />);
  expect(screen.queryByRole("region", { name: "Plan" })).not.toBeInTheDocument();
});

it("leaves at once when a plan that just finished is cleared", () => {
  const view = render(<TodoPanel todos={plan("inProgress")} />);
  view.rerender(<TodoPanel todos={plan("completed")} />);
  view.rerender(<TodoPanel todos={[]} />);
  expect(screen.queryByRole("region", { name: "Plan" })).not.toBeInTheDocument();
});
