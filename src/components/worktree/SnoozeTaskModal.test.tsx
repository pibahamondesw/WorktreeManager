// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { SnoozeTaskModal } from "./SnoozeTaskModal";

beforeEach(() => {
  vi.useFakeTimers({ now: new Date(2026, 1, 1, 15, 30), toFake: ["Date"] });
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

function renderModal(onSnooze = vi.fn().mockResolvedValue(undefined)) {
  const onClose = vi.fn();
  render(<SnoozeTaskModal onSnooze={onSnooze} onClose={onClose} />);
  return { onSnooze, onClose };
}

function day(name: string) {
  return screen.getByRole("button", { name });
}

it("starts at tomorrow and does not offer past days", () => {
  renderModal();
  expect(day("Monday, February 2, 2026")).toHaveAttribute("aria-pressed", "true");
  expect(day("Monday, February 2, 2026")).toHaveFocus();
  expect(day("Sunday, February 1, 2026")).toBeDisabled();
  expect(screen.getByRole("button", { name: "Show previous month" })).toBeDisabled();
});

it("snoozes until the start of the picked day and closes", async () => {
  const { onSnooze, onClose } = renderModal();
  fireEvent.click(screen.getByRole("button", { name: "Show next month" }));
  fireEvent.click(day("Tuesday, March 10, 2026"));
  expect(screen.getByText("Tuesday, March 10")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Snooze" }));
  expect(onSnooze).toHaveBeenCalledWith(new Date(2026, 2, 10).toISOString());
  await waitFor(() => expect(onClose).toHaveBeenCalled());
});

it("picks a preset", () => {
  const { onSnooze } = renderModal();
  fireEvent.click(screen.getByRole("button", { name: "Next Monday" }));
  expect(screen.getByRole("button", { name: "Next Monday" })).toHaveAttribute(
    "aria-pressed",
    "true"
  );
  fireEvent.click(screen.getByRole("button", { name: "Snooze" }));
  expect(onSnooze).toHaveBeenCalledWith(new Date(2026, 1, 9).toISOString());
});

it("moves the selection with arrow keys without going into the past", () => {
  renderModal();
  fireEvent.keyDown(day("Monday, February 2, 2026"), { key: "ArrowDown" });
  expect(day("Monday, February 9, 2026")).toHaveAttribute("aria-pressed", "true");
  expect(day("Monday, February 9, 2026")).toHaveFocus();
  fireEvent.keyDown(day("Monday, February 9, 2026"), { key: "ArrowUp" });
  fireEvent.keyDown(day("Monday, February 2, 2026"), { key: "ArrowLeft" });
  expect(day("Monday, February 2, 2026")).toHaveAttribute("aria-pressed", "true");
});

it("follows the selection into the next month", () => {
  renderModal();
  fireEvent.click(day("Saturday, February 28, 2026"));
  fireEvent.keyDown(day("Saturday, February 28, 2026"), { key: "ArrowRight" });
  expect(screen.getByText("March 2026")).toBeInTheDocument();
  expect(day("Sunday, March 1, 2026")).toHaveFocus();
});

it("moves focus with the selection into a month the grid did not show", () => {
  renderModal();
  fireEvent.click(screen.getByRole("button", { name: "Show next month" }));
  fireEvent.click(day("Sunday, March 1, 2026"));
  fireEvent.keyDown(day("Sunday, March 1, 2026"), { key: "ArrowLeft" });
  expect(screen.getByText("February 2026")).toBeInTheDocument();
  expect(day("Saturday, February 28, 2026")).toHaveFocus();
});

it("caps next month at the last day of a shorter month", () => {
  vi.setSystemTime(new Date(2026, 0, 30, 15, 30));
  const { onSnooze } = renderModal();
  fireEvent.click(screen.getByRole("button", { name: "Next month" }));
  fireEvent.click(screen.getByRole("button", { name: "Snooze" }));
  expect(onSnooze).toHaveBeenCalledWith(new Date(2026, 1, 28).toISOString());
});

it("keeps the dialog open with the error when snoozing fails", async () => {
  const { onClose } = renderModal(vi.fn().mockRejectedValue(new Error("disk full")));
  fireEvent.click(screen.getByRole("button", { name: "Snooze" }));
  expect(await screen.findByText("Error: disk full")).toBeInTheDocument();
  expect(onClose).not.toHaveBeenCalled();
  expect(screen.getByRole("button", { name: "Snooze" })).toBeEnabled();
});

it("closes on cancel", () => {
  const { onClose } = renderModal();
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(onClose).toHaveBeenCalled();
});

it("does not snooze until a day that already started while the dialog was open", () => {
  const { onSnooze } = renderModal();
  vi.setSystemTime(new Date(2026, 1, 2, 0, 1));
  fireEvent.click(screen.getByRole("button", { name: "Snooze" }));
  expect(onSnooze).not.toHaveBeenCalled();
});

it("browses months without changing the picked day", () => {
  renderModal();
  fireEvent.click(screen.getByRole("button", { name: "Show next month" }));
  expect(screen.getByText("March 2026")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Show previous month" }));
  expect(screen.getByText("February 2026")).toBeInTheDocument();
  expect(day("Monday, February 2, 2026")).toHaveAttribute("aria-pressed", "true");
});
