import { LinearIssue } from "../../types";
import { fenceFor } from "./composerPastes";

/** Context WTM resolves for the agent, sent before the message: credentials stay in WTM. */
export interface IssueReference {
  kind: "issue";
  id: string;
  identifier: string;
  title: string;
  status?: string;
  description?: string;
}

export type ComposerReference = IssueReference;

export const issueReference = (issue: LinearIssue): IssueReference => ({
  kind: "issue",
  id: issue.id,
  identifier: issue.identifier,
  title: issue.title,
  status: issue.stateName,
  description: issue.description,
});

export const withReference = (references: ComposerReference[], added: ComposerReference) =>
  references.some((reference) => reference.id === added.id) ? references : [...references, added];

export const referenceLabel = (reference: ComposerReference) =>
  `${reference.identifier} ${reference.title}`;

function referencedText({ identifier, title, status, description }: IssueReference) {
  const heading = `Linear issue ${identifier}: ${title}${status ? ` (status: ${status})` : ""}`;
  const body = description?.trim();
  if (!body) return `${heading}\nIt has no description.`;
  const fence = fenceFor(body);
  return `${heading}\n${fence}markdown\n${body}\n${fence}`;
}

export const withReferences = (message: string, references: ComposerReference[]) =>
  [...references.map(referencedText), message].filter(Boolean).join("\n\n");
