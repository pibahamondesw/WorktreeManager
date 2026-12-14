import { ChatControls, CommandOption, effortsFor, ReviewTarget } from "../../services/chat";
import { ImageAttachment } from "./composerImages";
import { TextAttachment } from "./composerPastes";
import { ChatQuote } from "./chatQuotes";
import { MenuOption } from "./OptionMenu";
import { ComposerReference } from "./composerReferences";

export type MenuTrigger =
  | { kind: "slash"; query: string; start: number }
  | { kind: "mention"; query: string; start: number }
  | { kind: "issue"; query: string; start: number }
  | { kind: "conversation"; query: string; start: number };

/**
 * Which completion menu the caret is in: a `/command`, an `@path`, an unclosed `@"path` token, a
 * `#issue` token when Linear is connected or a `&task` token when other tasks may have conversations.
 */
export function menuTrigger(
  text: string,
  caret: number,
  { issues = false, conversations = false } = {}
): MenuTrigger | null {
  const before = text.slice(0, caret);
  const slash = /(^|\s)\/(\S*)$/.exec(before);
  if (slash) return { kind: "slash", query: slash[2], start: caret - slash[2].length - 1 };
  const mention = /(^|\s)@(?:"([^"]*)|([^"\s]\S*)?)$/.exec(before);
  if (mention) {
    const token = mention[0].length - mention[1].length;
    return { kind: "mention", query: mention[2] ?? mention[3] ?? "", start: caret - token };
  }
  const issue = issues ? /(^|\s)#([^\s#]*)$/.exec(before) : null;
  if (issue) return { kind: "issue", query: issue[2], start: caret - issue[2].length - 1 };
  const conversation = conversations ? /(^|\s)&([^\s&]*)$/.exec(before) : null;
  if (conversation)
    return {
      kind: "conversation",
      query: conversation[2],
      start: caret - conversation[2].length - 1,
    };
  return null;
}

/** Prefix matches first, then substring matches in the name, then in the description. */
export function filterCommands(commands: CommandOption[], query: string): CommandOption[] {
  const q = query.toLowerCase();
  const rank = (command: CommandOption) => {
    const name = command.name.toLowerCase();
    if (name.startsWith(q)) return 0;
    if (name.includes(q)) return 1;
    if (command.description.toLowerCase().includes(q)) return 2;
    return -1;
  };
  return commands
    .map((command, index) => ({ command, index, rank: rank(command) }))
    .filter((entry) => entry.rank >= 0)
    .sort((a, b) => a.rank - b.rank || a.index - b.index)
    .map((entry) => entry.command);
}

/**
 * Mid-message only commands that insert text apply, matched by name so a path-like word
 * such as `/src` doesn't hijack Enter through a description match.
 */
export function matchSlashCommands(commands: CommandOption[], start: number, query: string) {
  if (start === 0) return filterCommands(commands, query);
  const q = query.toLowerCase();
  const inserting = commands.filter(
    (command) => command.action.kind === "insert" && command.name.toLowerCase().includes(q)
  );
  return filterCommands(inserting, query);
}

export function insertCommand(text: string, start: number, caret: number, insertion: string) {
  const rest = text.slice(caret);
  const inserted = /^\s/.test(rest) ? insertion.trimEnd() : insertion;
  return { text: `${text.slice(0, start)}${inserted}${rest}`, caret: start + inserted.length };
}

const mentionToken = (path: string) => (/\s/.test(path) ? `@"${path}"` : `@${path}`);

/** A chosen directory leaves its token open so the menu lists its contents. */
export function insertMention(text: string, start: number, caret: number, path: string) {
  const directory = path.endsWith("/");
  const quoted = /\s/.test(path);
  const insertion =
    directory && quoted ? `@"${path}` : directory ? `@${path}` : `${mentionToken(path)} `;
  return {
    text: `${text.slice(0, start)}${insertion}${text.slice(caret)}`,
    caret: start + insertion.length,
  };
}

export function insertPaths(text: string, caret: number, paths: string[]) {
  const before = text.slice(0, caret);
  const lead = before && !/\s$/.test(before) ? " " : "";
  const insertion = `${lead}${paths.map(mentionToken).join(" ")} `;
  return { text: `${before}${insertion}${text.slice(caret)}`, caret: caret + insertion.length };
}

export type LocalCommand =
  | { kind: "configure"; setting: "model" | "effort" | "mode"; value: string }
  | { kind: "picker"; picker: "model" | "effort" | "mode" }
  | { kind: "compact"; instructions?: string }
  | { kind: "review"; target: ReviewTarget }
  | { kind: "reviewPicker" }
  | { kind: "clear" }
  | { kind: "hooks" }
  | { kind: "mcp" }
  | { kind: "status" }
  | { kind: "aside"; question: string };

export const ASIDE_COMMAND: CommandOption = {
  name: "btw",
  description: "Ask a side question that stays out of this conversation",
  argumentHint: "<question>",
  action: { kind: "aside" },
};

/** The agent's commands plus `/btw`, which takes the place of any agent command of that name. */
export const withAsideCommand = (commands: CommandOption[]) => [
  ASIDE_COMMAND,
  ...commands.filter((command) => command.name !== ASIDE_COMMAND.name),
];

export const REVIEW_CHOICES = [
  {
    id: "uncommitted",
    label: "Uncommitted changes",
    description: "Staged, unstaged and untracked files",
  },
  { id: "branch", label: "Against a base branch", description: "Type the branch, e.g. main" },
  { id: "commit", label: "A commit", description: "Type the commit SHA" },
  { id: "custom", label: "Custom instructions", description: "Describe what to review" },
];

/** `/review uncommitted`, `/review branch main`, `/review commit <sha>`, `/review custom <text>`. */
export function reviewTarget(argument: string): ReviewTarget | null {
  const match = /^(\S+)\s*([\s\S]*)$/.exec(argument.trim());
  if (!match) return null;
  const [, choice, rest] = match;
  const value = rest.trim();
  if (choice === "uncommitted" && !value) return { type: "uncommittedChanges" };
  if (!value) return null;
  if (choice === "branch" && !/\s/.test(value)) return { type: "baseBranch", branch: value };
  if (choice === "commit" && !/\s/.test(value)) return { type: "commit", sha: value, title: null };
  if (choice === "custom") return { type: "custom", instructions: value };
  return null;
}

/**
 * A submitted message that the chat handles itself instead of sending: `/model sonnet`,
 * `/effort high`, `/plan`, `/compact [instructions]`, `/clear`, `/status`, `/btw <question>`. Unknown arguments
 * open the picker.
 */
export function localCommand(text: string, controls: ChatControls): LocalCommand | null {
  const [, commandName = "", rest = ""] = /^\/(\S+)(?:\s+([\s\S]*))?$/.exec(text.trim()) ?? [];
  const withRest = controls.commands.find((c) => c.name === commandName)?.action.kind;
  if (withRest === "review") {
    const target = reviewTarget(rest);
    return target ? { kind: "review", target } : { kind: "reviewPicker" };
  }
  if (withRest === "aside") return { kind: "aside", question: rest };
  if (withRest === "compact")
    return rest.trim() ? { kind: "compact", instructions: rest.trim() } : { kind: "compact" };
  const match = /^\/(\S+)(?:\s+(\S+))?\s*$/.exec(text.trim());
  if (!match) return null;
  const [, name, argument] = match;
  const command = controls.commands.find((c) => c.name === name);
  if (!command) return null;
  const action = command.action;
  switch (action.kind) {
    case "model":
      return argument && controls.models.some((m) => m.id === argument)
        ? { kind: "configure", setting: "model", value: argument }
        : { kind: "picker", picker: "model" };
    case "effort":
      return argument && effortsFor(controls).includes(argument)
        ? { kind: "configure", setting: "effort", value: argument }
        : { kind: "picker", picker: "effort" };
    case "mode":
      return { kind: "configure", setting: "mode", value: action.mode };
    case "review":
      return { kind: "reviewPicker" };
    case "clear":
      return { kind: "clear" };
    case "status":
      return { kind: "status" };
    case "hooks":
      return { kind: "hooks" };
    case "mcp":
      return { kind: "mcp" };
    case "insert":
    case "aside":
    case "compact":
      return null;
  }
}

const history = new Map<string, string[]>();
export interface ComposerDraft {
  text: string;
  images: ImageAttachment[];
  pastes: TextAttachment[];
  references: ComposerReference[];
}

export const EMPTY_DRAFT: ComposerDraft = { text: "", images: [], pastes: [], references: [] };

const isEmptyDraft = (draft: ComposerDraft) =>
  !draft.text && !draft.images.length && !draft.pastes.length && !draft.references.length;

/** A draft saved for later with ⌘S, quotes included, until the user restores it. */
export interface StashedDraft extends ComposerDraft {
  id: string;
  quotes: ChatQuote[];
}

const drafts = new Map<string, ComposerDraft>();
const stashes = new Map<string, StashedDraft[]>();
const HISTORY_LIMIT = 50;

/** Sent prompts and unsent drafts per task agent, kept for the app session like the chat itself. */
export const promptMemory = {
  history: (key: string) => history.get(key) ?? [],
  remember(key: string, text: string) {
    const previous = (history.get(key) ?? []).filter((entry) => entry !== text);
    history.set(key, [...previous, text].slice(-HISTORY_LIMIT));
  },
  draft: (key: string) => drafts.get(key) ?? EMPTY_DRAFT,
  saveDraft(key: string, draft: ComposerDraft) {
    if (isEmptyDraft(draft)) drafts.delete(key);
    else drafts.set(key, draft);
  },
  stashed: (key: string) => stashes.get(key) ?? [],
  saveStashed(key: string, stashed: StashedDraft[]) {
    if (stashed.length) stashes.set(key, stashed);
    else stashes.delete(key);
  },
};

export function describeStashedDraft(draft: StashedDraft): MenuOption {
  const firstLine = draft.text.trim().split("\n")[0];
  const attachments = [
    countLabel(draft.images.length, "image"),
    countLabel(draft.pastes.length, "pasted text"),
    countLabel(draft.references.length, "reference"),
    countLabel(draft.quotes.length, "quote"),
  ].filter(Boolean);
  return {
    id: draft.id,
    label: firstLine || attachments.join(", "),
    description: firstLine ? attachments.join(", ") || undefined : undefined,
  };
}

const countLabel = (count: number, noun: string) =>
  count === 0 ? "" : `${count} ${noun}${count === 1 ? "" : "s"}`;
