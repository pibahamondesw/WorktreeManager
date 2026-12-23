import { describe, expect, it } from "vitest";
import { Task } from "../types";
import { projectName, projectOptionLabel, taskProjectKey } from "./projects";

describe("projectOptionLabel", () => {
  it("keeps short project names", () => {
    expect(projectOptionLabel("Billing")).toBe("Billing");
  });

  it("shortens long project names so the native menu stays narrow", () => {
    const label = projectOptionLabel("Separate the documents engine from the main app");
    expect(label).toHaveLength(32);
    expect(label.endsWith("…")).toBe(true);
  });

  it("does not split an emoji at the cut", () => {
    const label = projectOptionLabel(`${"a".repeat(30)}🚀 launch plan`);
    expect(label).toBe(`${"a".repeat(30)}🚀…`);
  });
});

describe("projectName", () => {
  const task: Task = {
    id: "t1",
    workspaceId: "w1",
    branchName: "feature",
    createdAt: "2026-01-01",
    members: [],
    linearProjectId: "p1",
    linearProjectName: "Billing",
  };

  it("names the project of a filter value", () => {
    expect(projectName([task], taskProjectKey(task))).toBe("Billing");
  });

  it("is unknown when no task is in the project", () => {
    expect(projectName([task], "other")).toBeUndefined();
  });
});
