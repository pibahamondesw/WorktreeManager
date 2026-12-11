export const LARGE_PASTE_BYTES = 32 * 1024;
export const PASTE_FILE_BYTES = 256 * 1024;

export interface TextAttachment {
  id: string;
  text: string;
  lines: number;
  bytes: number;
}

export interface SentTextAttachment extends TextAttachment {
  path?: string;
}

export const sendsAsFile = ({ bytes }: TextAttachment) => bytes >= PASTE_FILE_BYTES;

const byteLength = (text: string) => new TextEncoder().encode(text).length;

export const isLargePaste = (text: string) => byteLength(text) >= LARGE_PASTE_BYTES;

export const textAttachment = (text: string): TextAttachment => ({
  id: crypto.randomUUID(),
  text,
  lines: text.replace(/\n$/, "").split("\n").length,
  bytes: byteLength(text),
});

const formatKilobytes = (bytes: number) => `${Math.round(bytes / 1024).toLocaleString("en-US")} KB`;

export const describeTextAttachment = ({ lines, bytes }: TextAttachment) =>
  `Pasted text · ${lines.toLocaleString("en-US")} lines · ${formatKilobytes(bytes)}`;

export function fenceFor(text: string) {
  const longestRun = Math.max(0, ...(text.match(/`+/g) ?? []).map((run) => run.length));
  return "`".repeat(Math.max(3, longestRun + 1));
}

const quotedAttachment = (attachment: TextAttachment) => {
  const fence = fenceFor(attachment.text);
  return `${describeTextAttachment(attachment)}:\n${fence}\n${attachment.text}\n${fence}`;
};

const savedAttachment = (attachment: TextAttachment, path: string) =>
  `${describeTextAttachment(attachment)}, saved as a file to read in parts: \`${path}\``;

const sentAttachment = ({ path, ...attachment }: SentTextAttachment) =>
  path ? savedAttachment(attachment, path) : quotedAttachment(attachment);

export const withTextAttachments = (message: string, attachments: SentTextAttachment[]) =>
  [message, ...attachments.map(sentAttachment)].filter(Boolean).join("\n\n");
