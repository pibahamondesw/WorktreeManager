import { describe, expect, it } from "vitest";
import {
  ComposerReference,
  issueReference,
  linkedReferences,
  referenceLink,
  referenceSpans,
  splitReferenceContext,
  withoutReferenceContext,
  withReference,
  withReferences,
} from "./composerReferences";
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

const conversation: ComposerReference = {
  kind: "conversation",
  identifier: "WOR-7",
  title: "Decide the schema",
  conversationTitle: "Pick [the] indexes",
  taskId: "t7",
  agent: "codex",
  agentLabel: "Codex",
  conversationId: "c1",
};

describe("referenceLink", () => {
  it("links an issue by identifier and a conversation by task and id, with a flat label", () => {
    expect(referenceLink(issueReference(issue()))).toBe("[WOR-1 Fix the login](wtm://issue/WOR-1)");
    expect(referenceLink(conversation)).toBe(
      "[Pick the indexes](wtm://conversation/t7/c1?agent=codex)"
    );
    const long = referenceLink(issueReference(issue({ title: "x".repeat(200) })));
    expect(long).toMatch(/^\[WOR-1 x{73}…\]\(/);
  });
});

describe("withReferences", () => {
  const link = referenceLink(issueReference(issue()));

  it("adds what each linked reference is in a context block after the message", () => {
    const message = `Fix ${link} as decided in ${referenceLink(conversation)}`;
    expect(withReferences(message, [issueReference(issue()), conversation])).toBe(
      [
        message,
        "",
        "<wtm_references>",
        "The wtm:// links above reference context from WorktreeManager.",
        "",
        `${link} is Linear issue WOR-1: Fix the login (status: In Progress).`,
        "````markdown",
        "Steps:\n```\nlog in\n```",
        "````",
        "",
        "[Pick the indexes](wtm://conversation/t7/c1?agent=codex) is a conversation with Codex in task WOR-7: Decide the schema. Read it if you need it with `wtm task conversation t7 c1 --agent codex`.",
        "</wtm_references>",
      ].join("\n")
    );
  });

  it("describes a link without details from its address and keeps the block closed", () => {
    const sent = withReferences(
      "[old](wtm://issue/WOR-9) and [chat](wtm://conversation/t1/c2) [chat](wtm://conversation/t1/c2)",
      [issueReference(issue({ identifier: "WOR-3", description: "say </wtm_references>" }))]
    );
    expect(sent).toContain(
      "[old](wtm://issue/WOR-9) is Linear issue WOR-9; its content was not attached."
    );
    expect(sent).toContain(
      "[chat](wtm://conversation/t1/c2) is a conversation in another task. Read it if you need it with `wtm task conversation t1 c2`."
    );
    expect(sent.match(/conversation t1 c2/g)).toHaveLength(1);
    const bare = withReferences(
      `${referenceLink(issueReference(issue({ description: "  ", stateName: undefined, title: "Say </wtm_references>" })))}`,
      [
        issueReference(
          issue({ description: "  ", stateName: undefined, title: "Say </wtm_references>" })
        ),
      ]
    );
    expect(bare).toContain("is Linear issue WOR-1: Say </wtm-references>. It has no description.");
  });

  it("leaves a message without reference links unchanged", () => {
    expect(withReferences("Do it", [issueReference(issue())])).toBe("Do it");
  });

  it("is hidden again when the chat shows the sent message", () => {
    const sent = withReferences(`See ${link}`, [issueReference(issue())]);
    expect(withoutReferenceContext(`${sent}\n\n[Pasted text]`)).toBe(
      `See ${link}\n\n[Pasted text]`
    );
    expect(withoutReferenceContext("No context")).toBe("No context");
  });
});

describe("splitReferenceContext", () => {
  it("gives back what a sent block said of each link, to send it again", () => {
    const sent = withReferences(
      `Fix ${referenceLink(issueReference(issue()))} per ${referenceLink(conversation)}`,
      [issueReference(issue()), conversation]
    );
    const split = splitReferenceContext(sent);
    expect(split.text).toBe(
      `Fix ${referenceLink(issueReference(issue()))} per ${referenceLink(conversation)}`
    );
    expect(withReferences(split.text, [], split.sent)).toBe(sent);
    expect(splitReferenceContext("Plain")).toEqual({ text: "Plain", sent: {} });
  });
});

describe("reference links in a draft", () => {
  it("finds each link's span and keeps only the references still linked", () => {
    const text = `a [WOR-1 Fix](wtm://issue/WOR-1) b [x](https://example.com)`;
    expect(referenceSpans(text)).toEqual([
      { from: 2, to: 32, label: "WOR-1 Fix", url: "wtm://issue/WOR-1" },
    ]);
    expect(linkedReferences(text, [issueReference(issue()), conversation])).toEqual([
      issueReference(issue()),
    ]);
  });

  it("adds a reference once", () => {
    const once = withReference([], issueReference(issue()));
    expect(withReference(once, issueReference(issue()))).toBe(once);
    expect(withReference(once, conversation)).toHaveLength(2);
  });
});
