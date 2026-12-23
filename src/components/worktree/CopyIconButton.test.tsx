// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { CopyIconButton } from "./CopyIconButton";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

it("confirms for a moment and goes back to offering the copy", async () => {
  vi.useFakeTimers();
  render(<CopyIconButton label="Copy ID" copy={async () => true} onError={vi.fn()} />);
  await act(async () => fireEvent.click(screen.getByRole("button", { name: "Copy ID" })));
  expect(screen.getByRole("status")).toHaveTextContent("Copied");
  act(() => {
    vi.advanceTimersByTime(1200);
  });
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
});

it("reports why it could not copy", async () => {
  const onError = vi.fn();
  const copy = async (notify: (message: string) => void) => {
    notify("Could not copy");
    return false;
  };
  render(<CopyIconButton label="Copy ID" copy={copy} onError={onError} />);
  await act(async () => fireEvent.click(screen.getByRole("button", { name: "Copy ID" })));
  expect(onError).toHaveBeenCalledWith("Could not copy");
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
});
