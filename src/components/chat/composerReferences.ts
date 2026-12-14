import { AgentId, LinearIssue } from "../../types";
import { TaskConversation, taskIdentifier } from "../../hooks/useConversationSearch";
import { fenceFor } from "./composerPastes";

/** A Linear issue whose content WTM sends with the message: credentials stay in WTM. */
export interface IssueReference {
  kind: "issue";
  identifier: string;
  title: string;
  status?: string;
  description?: string;
}

/** Another task's conversation, which the agent reads on demand with `wtm task conversation`. */
export interface ConversationReference {
  kind: "conversation";
  identifier: string;
  title: string;
  conversationTitle?: string;
  taskId: string;
  agent: AgentId;
  agentLabel: string;
  conversationId: string;
}

export type ComposerReference = IssueReference | ConversationReference;

/** Its own tag: automation prompts already send a `<wtm_context>` the chat must keep showing. */
const CONTEXT_TAG = "wtm_references";
const LABEL_CHARS = 80;
const REFERENCE_LINK = /\[([^[\]\n]+)\]\((wtm:\/\/(?:issue|conversation)\/[^\s()]+)\)/g;

export const REFERENCE_CHIP_CLASS =
  "inline-flex max-w-80 items-center gap-1 align-bottom rounded-md border border-border px-1.5 text-[0.9em] leading-snug text-text-secondary";

export const isReferenceUrl = (url: string | undefined) => !!url?.startsWith("wtm://");

export const referenceKindLabel = (url: string) =>
  url.startsWith("wtm://issue/") ? "Linear issue" : "Conversation in another task";

/** The identifier a `wtm://issue/<identifier>` link points to. */
export const issueIdentifier = (url: string) => /^wtm:\/\/issue\/([^/?]+)$/.exec(url)?.[1] ?? null;

/** The conversation a `wtm://conversation/<task>/<conversation>?agent=<agent>` link points to. */
export function conversationTarget(url: string) {
  const match = /^wtm:\/\/conversation\/([^/?]+)\/([^/?]+)(?:\?agent=([\w-]+))?$/.exec(url);
  return match
    ? { taskId: match[1], conversationId: match[2], agent: (match[3] as AgentId) ?? null }
    : null;
}

export const issueReference = (issue: LinearIssue): IssueReference => ({
  kind: "issue",
  identifier: issue.identifier,
  title: issue.title,
  status: issue.stateName,
  description: issue.description,
});

export const conversationReference = (
  conversation: TaskConversation,
  agentLabel: string
): ConversationReference => ({
  kind: "conversation",
  identifier: taskIdentifier(conversation.task),
  title: conversation.task.linearIssueTitle ?? conversation.task.branchName,
  conversationTitle: conversation.title,
  taskId: conversation.task.id,
  agent: conversation.agent,
  agentLabel,
  conversationId: conversation.conversationId,
});

const referenceUrl = (reference: ComposerReference) =>
  reference.kind === "issue"
    ? `wtm://issue/${reference.identifier}`
    : `wtm://conversation/${reference.taskId}/${reference.conversationId}?agent=${reference.agent}`;

function referenceLabel(reference: ComposerReference) {
  const subject =
    reference.title === reference.identifier
      ? reference.identifier
      : `${reference.identifier} ${reference.title}`;
  const name = (reference.kind === "conversation" && reference.conversationTitle) || subject;
  const flat = name.replace(/[[\]\s]+/g, " ").trim();
  return flat.length > LABEL_CHARS ? `${flat.slice(0, LABEL_CHARS - 1)}…` : flat;
}

/** The Markdown link standing for the reference where the user typed it. */
export const referenceLink = (reference: ComposerReference) =>
  `[${referenceLabel(reference)}](${referenceUrl(reference)})`;

/** The reference links in `text`, each address once, in order. */
export function referenceLinks(text: string) {
  const links = new Map<string, string>();
  for (const [link, , url] of text.matchAll(REFERENCE_LINK))
    if (!links.has(url)) links.set(url, link);
  return [...links].map(([url, link]) => ({ url, link }));
}

/** Where each reference link sits in `text`, with its label, for showing it as a chip. */
export const referenceSpans = (text: string) =>
  [...text.matchAll(REFERENCE_LINK)].map((match) => ({
    from: match.index,
    to: match.index + match[0].length,
    label: match[1],
    url: match[2],
  }));

/** The references still linked from the text, so a removed chip drops its context. */
export const linkedReferences = (text: string, references: ComposerReference[]) => {
  const urls = new Set(referenceLinks(text).map(({ url }) => url));
  return references.filter((reference) => urls.has(referenceUrl(reference)));
};

export const withReference = (references: ComposerReference[], added: ComposerReference) =>
  references.some((reference) => referenceUrl(reference) === referenceUrl(added))
    ? references
    : [...references, added];

function issueContext(link: string, { identifier, title, status, description }: IssueReference) {
  const heading = `${link} is Linear issue ${identifier}: ${title}${status ? ` (status: ${status})` : ""}.`;
  const body = description?.trim();
  if (!body) return `${heading} It has no description.`;
  const fence = fenceFor(body);
  return `${heading}\n${fence}markdown\n${body}\n${fence}`;
}

function conversationContext(link: string, reference: ConversationReference) {
  const { identifier, title, taskId, agent, agentLabel, conversationId } = reference;
  const task = title === identifier ? identifier : `${identifier}: ${title}`;
  return `${link} is a conversation with ${agentLabel} in task ${task}. ${readCommand(taskId, conversationId, agent)}`;
}

const readCommand = (taskId: string, conversationId: string, agent: string | null) =>
  `Read it if you need it with \`wtm task conversation ${taskId} ${conversationId}${agent ? ` --agent ${agent}` : ""}\`.`;

/** A link whose details are gone, such as one recalled from history: what its address tells. */
function addressContext(link: string, url: string) {
  const conversation = conversationTarget(url);
  if (conversation)
    return `${link} is a conversation in another task. ${readCommand(conversation.taskId, conversation.conversationId, conversation.agent)}`;
  return `${link} is Linear issue ${issueIdentifier(url)}; its content was not attached.`;
}

/** What a sent message's context block said of each link, by address. */
export type SentReferenceContext = Record<string, string>;

const contextOf = (
  link: string,
  url: string,
  references: ComposerReference[],
  sent: SentReferenceContext
) => {
  const reference = references.find((candidate) => referenceUrl(candidate) === url);
  if (!reference) return sent[url] ?? addressContext(link, url);
  return reference.kind === "issue"
    ? issueContext(link, reference)
    : conversationContext(link, reference);
};

/**
 * The message with what its reference links point to, in a block the chat hides; `sent` keeps
 * what an earlier block said of links the composer has no details for, such as a queued message's.
 */
export function withReferences(
  message: string,
  references: ComposerReference[],
  sent: SentReferenceContext = {}
) {
  const links = referenceLinks(message);
  if (!links.length) return message;
  const context = links
    .map(({ link, url }) => contextOf(link, url, references, sent))
    .join("\n\n")
    .replaceAll(`</${CONTEXT_TAG}>`, "</wtm-references>");
  return `${message}\n\n<${CONTEXT_TAG}>\nThe wtm:// links above reference context from WorktreeManager.\n\n${context}\n</${CONTEXT_TAG}>`;
}

const SENT_CONTEXT = new RegExp(`\\n*<${CONTEXT_TAG}>\\n[\\s\\S]*?</${CONTEXT_TAG}>`, "g");

/** A sent message as the user wrote it, without the context block added for the agent. */
export const withoutReferenceContext = (text: string) => text.replace(SENT_CONTEXT, "");

/** A sent message as previews quote it: without the context block, each reference as its label. */
export const referencesAsLabels = (text: string) =>
  withoutReferenceContext(text).replace(REFERENCE_LINK, "$1");

/** The text chat search matches: the chips are buttons it skips, so their labels drop too. */
export const withoutReferences = (text: string) =>
  withoutReferenceContext(text).replace(REFERENCE_LINK, "");

const SENT_ENTRY = /^\[[^[\]\n]+\]\((wtm:\/\/[^\s()]+)\) is /gm;

/** A sent message's text and what its context block said of each link, to edit and send it again. */
export function splitReferenceContext(text: string) {
  const blocks = text.match(SENT_CONTEXT) ?? [];
  const sent: SentReferenceContext = {};
  for (const block of blocks) {
    const starts = [...block.matchAll(SENT_ENTRY)];
    starts.forEach((start, index) => {
      const end = starts[index + 1]?.index ?? block.lastIndexOf(`</${CONTEXT_TAG}>`);
      sent[start[1]] = block.slice(start.index, end).trim();
    });
  }
  return { text: withoutReferenceContext(text), sent };
}
