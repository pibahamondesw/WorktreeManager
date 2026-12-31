import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import { PresentationController } from "./nativePresentation";

interface PageState {
  url: string;
  canGoBack: boolean;
  canGoForward: boolean;
  /** Whether the latest load ended without a page. */
  failed: boolean;
}

interface BrowserPage extends PageState {
  error: string | null;
}

export type BrowserAction = "back" | "forward" | "reload";

const pages = new Map<string, BrowserPage>();
const listeners = new Set<() => void>();
let followingPages = false;

export const browserPresentation = new PresentationController<"browser">(
  ({ revision, taskId, bounds, suppressed }) =>
    invoke<void>("browser_present", { revision, taskId, bounds, suppressed })
);

export const isWebUrl = (url: string) => /^https?:\/\//i.test(url);

const LOCAL_HOST = /^(localhost|127\.|0\.0\.0\.0|\[::1\]|[^/:]+\.(localhost|local)\b)/i;

/** The address someone typed, which may leave out the protocol; null when it is not a web one. */
export function typedWebUrl(typed: string): string | null {
  const address = typed.trim();
  const url = /^[a-z][a-z\d+.-]*:\/\//i.test(address)
    ? address
    : `${LOCAL_HOST.test(address) ? "http" : "https"}://${address}`;
  return isWebUrl(url) && !/\s/.test(url) && URL.canParse(url) ? new URL(url).href : null;
}

export const taskBrowserPage = (taskId: string) => pages.get(taskId) ?? null;

export function onTaskBrowserChange(listener: () => void) {
  listeners.add(listener);
  return () => void listeners.delete(listener);
}

function update(taskId: string, change: Partial<BrowserPage>) {
  const page = pages.get(taskId);
  if (!page) return;
  pages.set(taskId, { ...page, ...change });
  listeners.forEach((listener) => listener());
}

export const reportBrowserError = (taskId: string, error: unknown) =>
  update(taskId, { error: String(error) });

function followPages() {
  if (followingPages) return;
  followingPages = true;
  listen<Partial<PageState> & { taskId: string }>(
    "browser-page",
    ({ payload: { taskId, ...state } }) => update(taskId, state)
  ).catch(() => {
    followingPages = false;
  });
}

export function openInTaskBrowser(taskId: string, url: string) {
  followPages();
  pages.set(taskId, {
    canGoBack: false,
    canGoForward: false,
    ...pages.get(taskId),
    url,
    failed: false,
    error: null,
  });
  listeners.forEach((listener) => listener());
  invoke("browser_open", { taskId, url }).catch((error) => reportBrowserError(taskId, error));
}

/** A task that opens in an external editor has no panel for the page. */
export function browseTaskPage(taskId: string, url: string, embedded: boolean) {
  if (embedded) openInTaskBrowser(taskId, url);
  else openUrl(url).catch(() => undefined);
}

export function actInTaskBrowser(taskId: string, action: BrowserAction) {
  update(taskId, { error: null });
  invoke("browser_act", { taskId, action }).catch((error) => reportBrowserError(taskId, error));
}

export async function openTaskPageInDefaultBrowser(taskId: string) {
  update(taskId, { error: null });
  try {
    const url = await invoke<string | null>("browser_url", { taskId });
    await openUrl(url ?? pages.get(taskId)!.url);
  } catch {
    reportBrowserError(taskId, "Could not open the page in your browser");
  }
}

export function closeTaskBrowser(taskId: string) {
  if (!pages.delete(taskId)) return;
  listeners.forEach((listener) => listener());
  invoke("browser_close", { taskId }).catch(() => undefined);
}
