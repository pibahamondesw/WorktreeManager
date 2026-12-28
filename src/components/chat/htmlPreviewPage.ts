import type { ExtraProps } from "react-markdown";
import { THEME_COLOR_TOKENS } from "../../themes";
import { customProtocolUrl } from "../../platform";

type HastElement = NonNullable<ExtraProps["node"]>;
type HastChild = HastElement["children"][number];

/**
 * The page runs under the CSP of this protocol (src-tauri/src/html_preview.rs). Without
 * allow-same-origin its origin is opaque, so it can't read the app, navigate it or open windows.
 */
export const HTML_PREVIEW_URL = customProtocolUrl("wtm-preview");
export const HTML_PREVIEW_PROPERTY = "dataHtmlPreview";
/** Posted by the preview protocol's bootstrap when it can receive the page. */
export const HTML_PREVIEW_READY_MESSAGE = "wtm-preview:ready";
/** Posted by the preview protocol's bootstrap on Escape. */
export const HTML_PREVIEW_ESCAPE_MESSAGE = "wtm-preview:escape";

const OPENING_FENCE = /^[ \t>]*(`{3,}|~{3,})/;
const CLOSING_FENCE = /\n[ \t>]*(`{3,}|~{3,})[ \t]*\n?$/;

function isClosedFence(fence: string) {
  const opening = OPENING_FENCE.exec(fence)?.[1];
  const closing = CLOSING_FENCE.exec(fence)?.[1];
  return !!opening && !!closing && closing[0] === opening[0] && closing.length >= opening.length;
}

const isHtmlPreviewCode = (node: HastChild): node is HastElement =>
  node.type === "element" &&
  node.tagName === "code" &&
  String(node.properties.className).split(/[ ,]/).includes("language-html") &&
  String((node.data as { meta?: string } | undefined)?.meta ?? "")
    .split(/\s+/)
    .includes("preview");

function markHtmlPreviews(parent: { children: HastChild[] }, text: string) {
  for (const child of parent.children) {
    if (child.type !== "element") continue;
    if (child.tagName !== "pre") {
      markHtmlPreviews(child, text);
      continue;
    }
    if (!child.children.some(isHtmlPreviewCode)) continue;
    const fence = text.slice(child.position?.start.offset, child.position?.end.offset);
    child.properties[HTML_PREVIEW_PROPERTY] = isClosedFence(fence) ? "ready" : "streaming";
  }
}

/** Marks ```html preview fences, and whether they are closed so a streaming page isn't reloaded. */
export function rehypeHtmlPreview() {
  return (tree: { children: HastChild[] }, file: { value: unknown }) =>
    markHtmlPreviews(tree, String(file.value));
}

function themeStyle() {
  const root = document.documentElement;
  const computed = getComputedStyle(root);
  const colors = THEME_COLOR_TOKENS.map(({ key }) => {
    const value = computed.getPropertyValue(`--color-${key}`).trim();
    return value ? `--color-${key}: ${value};` : "";
  }).join(" ");
  const scheme = root.dataset.appearance === "light" ? "light" : "dark";
  return `:root { ${colors} color-scheme: ${scheme}; }
html { background: var(--color-bg-secondary, Canvas); color: var(--color-text-primary, CanvasText); font: 14px/1.5 -apple-system, BlinkMacSystemFont, "Segoe UI", "Helvetica Neue", sans-serif; }
body { margin: 1rem; }
a { color: var(--color-accent, LinkText); }`;
}

export const htmlPreviewDocument = (source: string) =>
  `<!doctype html><html><head><meta charset="utf-8"><style>${themeStyle()}</style></head><body>${source}</body></html>`;
