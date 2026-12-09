// @vitest-environment jsdom
import { afterEach, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { TaskTagsSettings } from "./TaskTagsSettings";
import {
  DEFAULT_TASK_TAG_SETTINGS,
  readTaskTagSettings,
  saveTaskTagSettings,
} from "../../services/taskTags";

afterEach(() => {
  cleanup();
  saveTaskTagSettings(DEFAULT_TASK_TAG_SETTINGS);
});

it("saves the mode and the pattern of a source", () => {
  render(<TaskTagsSettings />);
  fireEvent.change(screen.getByRole("combobox", { name: /Pull request labels/ }), {
    target: { value: "matching" },
  });
  const pattern = screen.getByLabelText("Pull request labels pattern");
  fireEvent.change(pattern, { target: { value: "^risk:" } });
  fireEvent.blur(pattern);
  expect(readTaskTagSettings().github).toEqual({ mode: "matching", pattern: "^risk:" });
  expect(readTaskTagSettings().linear.mode).toBe("none");
});

it("flags an invalid pattern", () => {
  saveTaskTagSettings({ ...DEFAULT_TASK_TAG_SETTINGS, linear: { mode: "matching", pattern: "" } });
  render(<TaskTagsSettings />);
  const pattern = screen.getByLabelText("Linear issue labels pattern");
  expect(screen.queryByText("Invalid regular expression")).not.toBeInTheDocument();
  fireEvent.change(pattern, { target: { value: "(" } });
  expect(screen.getByText("Invalid regular expression")).toBeInTheDocument();
});
