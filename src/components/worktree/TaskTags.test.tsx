// @vitest-environment jsdom
import { afterEach, expect, it } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { TaskTags } from "./TaskTags";
import { DEFAULT_TASK_TAG_SETTINGS, saveTaskTagSettings } from "../../services/taskTags";

afterEach(() => {
  cleanup();
  saveTaskTagSettings(DEFAULT_TASK_TAG_SETTINGS);
});

it("shows nothing until its source is enabled", () => {
  const { container } = render(<TaskTags tags={[{ name: "Bug" }]} source="linear" />);
  expect(container).toBeEmptyDOMElement();
});

it("shows the tags its source's filter lets through", () => {
  saveTaskTagSettings({
    linear: { mode: "all", pattern: "" },
    github: { mode: "matching", pattern: "^risk:" },
  });
  render(
    <>
      <TaskTags tags={[{ name: "Bug", color: "#d73a4a" }]} source="linear" />
      <TaskTags tags={[{ name: "risk:low" }, { name: "wip" }]} source="github" />
    </>
  );
  expect(screen.getByText("Bug")).toHaveStyle({ backgroundColor: "#d73a4a26" });
  expect(screen.getByText("risk:low")).toBeInTheDocument();
  expect(screen.queryByText("wip")).not.toBeInTheDocument();
});
