import { describe, expect, it } from "vitest";
import {
  commandQuote,
  quoteExcerpt,
  quoteOrigin,
  replyQuote,
  scriptQuote,
  withQuotes,
  withoutTerminalEscapes,
} from "./chatQuotes";

describe("withQuotes", () => {
  it("puts each quote before the message as a blockquote from the agent's reply", () => {
    const quotes = [replyQuote("a1", "First line\n\nSecond line"), replyQuote("a2", "Other")];
    expect(withQuotes("Why?", quotes)).toBe(
      "From your earlier reply:\n> First line\n>\n> Second line\n\nFrom your earlier reply:\n> Other\n\nWhy?"
    );
  });

  it("sends the quotes alone when the comment is empty", () => {
    expect(withQuotes("", [replyQuote("a1", "Only this")])).toBe(
      "From your earlier reply:\n> Only this"
    );
  });

  it("attributes a quote to the other agent that wrote the reply", () => {
    expect(withQuotes("", [replyQuote("a1", "Plan", "Codex")])).toBe(
      "From the earlier Codex reply:\n> Plan"
    );
  });

  it("names the command whose output a quote comes from", () => {
    expect(withQuotes("Fix it", [commandQuote("w1", "error: boom", "make test")])).toBe(
      "From the output of `make test`:\n```\nerror: boom\n```\n\nFix it"
    );
  });

  it("keeps a command with backticks inside its inline code", () => {
    expect(withQuotes("", [commandQuote("w1", "x", "echo `date`")])).toBe(
      "From the output of `` echo `date` ``:\n```\nx\n```"
    );
  });

  it("names the script whose output a quote comes from", () => {
    expect(withQuotes("", [scriptQuote("missing token", "api setup")])).toBe(
      "From the output of the api setup script:\n```\nmissing token\n```"
    );
  });

  it("leaves a message without quotes as it is", () => {
    expect(withQuotes("Hello", [])).toBe("Hello");
  });
});

describe("withoutTerminalEscapes", () => {
  it("drops colors, links and other escape sequences", () => {
    expect(
      withoutTerminalEscapes("\x1b[1;31mred\x1b[0m \x1b]8;;https://x\x07link\x1b]8;;\x1b\\ \x1b=ok")
    ).toBe("red link ok");
  });

  it("drops character set designations such as tput's reset", () => {
    expect(withoutTerminalEscapes("\x1b[31mfail\x1b(B\x1b[m done")).toBe("fail done");
  });

  it("cleans the text of every quote", () => {
    expect(scriptQuote("\x1b[31mfailed\x1b[0m", "api setup").text).toBe("failed");
  });
});

describe("quoteOrigin", () => {
  it("names a command or a script, and nothing for a reply", () => {
    expect(quoteOrigin(commandQuote("w1", "x", "git status"))).toBe("git status");
    expect(quoteOrigin(scriptQuote("x", "api setup"))).toBe("api setup");
    expect(quoteOrigin(replyQuote("a1", "x"))).toBeNull();
  });
});

describe("quoteExcerpt", () => {
  it("flattens whitespace", () => {
    expect(quoteExcerpt(replyQuote("a", "  one\n\ttwo  "))).toBe("one two");
  });

  it("shortens long quotes", () => {
    const excerpt = quoteExcerpt(replyQuote("a", "x".repeat(200)));
    expect(excerpt).toHaveLength(80);
    expect(excerpt.endsWith("…")).toBe(true);
  });
});
