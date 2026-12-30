// @vitest-environment jsdom
import { afterEach, expect, it } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { Button } from "./Button";

afterEach(cleanup);

it("replaces the default padding and text size instead of adding to them", () => {
  render(<Button size="xs">Retry</Button>);
  const button = screen.getByRole("button", { name: "Retry" });
  expect(button).toHaveClass("min-h-6", "px-2", "text-xs");
  expect(button).not.toHaveClass("px-4");
  expect(button).not.toHaveClass("text-sm");
});

it("keeps the discreet destructive variant red", () => {
  render(<Button variant="danger-ghost">Remove</Button>);
  const button = screen.getByRole("button", { name: "Remove" });
  expect(button).toHaveClass("bg-transparent", "text-danger");
  expect(button).not.toHaveClass("text-text-secondary");
});
