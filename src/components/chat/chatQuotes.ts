import { fenceFor } from "./composerPastes";

type QuoteSource =
  /** `author` is the other agent that wrote the reply, when it came from that agent's conversation. */
  | { kind: "reply"; author?: string }
  | { kind: "command"; command: string }
  | { kind: "script"; name: string };

export interface ChatQuote {
  id: string;
  /** The timeline row the text comes from; absent when it comes from outside the conversation. */
  rowKey?: string;
  text: string;
  source: QuoteSource;
}

/** Adds a quote to a conversation's composer. */
export type QuoteTarget = (quote: ChatQuote) => void;

/** Where a quote's text renders in the conversation. */
export interface QuoteLocation {
  rowKey: string;
  text: string;
}

const EXCERPT_LENGTH = 80;
const TERMINAL_ESCAPES =
  // eslint-disable-next-line no-control-regex
  /\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[ -/]+[0-~]|[0-Z\\-_])/g;

export const withoutTerminalEscapes = (text: string) => text.replace(TERMINAL_ESCAPES, "");

const quoteOf = (text: string, source: QuoteSource, rowKey?: string): ChatQuote => ({
  id: crypto.randomUUID(),
  rowKey,
  text: withoutTerminalEscapes(text),
  source,
});

export const replyQuote = (rowKey: string, text: string, author?: string) =>
  quoteOf(text, { kind: "reply", author }, rowKey);

export const commandQuote = (rowKey: string, text: string, command: string) =>
  quoteOf(text, { kind: "command", command }, rowKey);

export const scriptQuote = (text: string, name: string) => quoteOf(text, { kind: "script", name });

const shorten = (text: string) => {
  const flat = text.replace(/\s+/g, " ").trim();
  return flat.length > EXCERPT_LENGTH ? `${flat.slice(0, EXCERPT_LENGTH - 1)}…` : flat;
};

export const quoteExcerpt = ({ text }: ChatQuote) => shorten(text);

/** Where the quote comes from when it is not one of the agent's replies. */
export function quoteOrigin({ source }: ChatQuote) {
  if (source.kind === "command") return shorten(source.command);
  if (source.kind === "script") return source.name;
  return null;
}

function inlineCode(text: string) {
  const longestRun = Math.max(0, ...(text.match(/`+/g) ?? []).map((run) => run.length));
  const ticks = "`".repeat(longestRun + 1);
  return longestRun ? `${ticks} ${text} ${ticks}` : `${ticks}${text}${ticks}`;
}

const fenced = (text: string) => {
  const fence = fenceFor(text);
  return `${fence}\n${text}\n${fence}`;
};

function quotedText({ text, source }: ChatQuote) {
  switch (source.kind) {
    case "command":
      return `From the output of ${inlineCode(source.command)}:\n${fenced(text)}`;
    case "script":
      return `From the output of the ${source.name} script:\n${fenced(text)}`;
    case "reply":
      return [
        source.author ? `From the earlier ${source.author} reply:` : "From your earlier reply:",
        ...text.split("\n").map((line) => `> ${line}`.trimEnd()),
      ].join("\n");
  }
}

export const withQuotes = (message: string, quotes: ChatQuote[]) =>
  [...quotes.map(quotedText), message].filter(Boolean).join("\n\n");
