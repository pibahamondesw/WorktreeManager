import { describe, expect, it } from "vitest";
import { projectOptionLabel } from "./projects";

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
