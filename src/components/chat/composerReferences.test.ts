import { describe, expect, it } from "vitest";
import { issueReference, withReference, withReferences } from "./composerReferences";
import { LinearIssue } from "../../types";

const issue = (overrides: Partial<LinearIssue> = {}): LinearIssue => ({
  id: "i1",
  identifier: "WOR-1",
  title: "Fix the login",
  branchName: "wor-1-fix-the-login",
  description: "Steps:\n```\nlog in\n```",
  stateName: "In Progress",
  priority: 2,
  updatedAt: "2026-12-01T00:00:00Z",
  ...overrides,
});

describe("withReferences", () => {
  it("sends each issue's title, status and description before the message", () => {
    expect(withReferences("Do it", [issueReference(issue())])).toBe(
      [
        "Linear issue WOR-1: Fix the login (status: In Progress)",
        "````markdown",
        "Steps:\n```\nlog in\n```",
        "````",
        "",
        "Do it",
      ].join("\n")
    );
  });

  it("says when an issue has no description or status", () => {
    const bare = issueReference(issue({ description: "  ", stateName: undefined }));
    expect(withReferences("", [bare])).toBe(
      "Linear issue WOR-1: Fix the login\nIt has no description."
    );
  });

  it("leaves a message without references unchanged", () => {
    expect(withReferences("Do it", [])).toBe("Do it");
  });
});

describe("withReference", () => {
  it("adds an issue once", () => {
    const reference = issueReference(issue());
    const once = withReference([], reference);
    expect(withReference(once, issueReference(issue()))).toBe(once);
    expect(withReference(once, issueReference(issue({ id: "i2" })))).toHaveLength(2);
  });
});
