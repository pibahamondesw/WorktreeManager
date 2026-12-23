// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { Switch } from "./Switch";

afterEach(cleanup);

it("reports the value it is switched to", () => {
  const onChange = vi.fn();
  render(<Switch checked={false} onChange={onChange} aria-label="Alerts" />);
  const control = screen.getByRole("switch", { name: "Alerts" });
  expect(control).not.toBeChecked();
  fireEvent.click(control);
  expect(onChange).toHaveBeenCalledExactlyOnceWith(true);
});
