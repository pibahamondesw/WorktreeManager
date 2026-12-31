import { beforeEach, expect, it, vi } from "vitest";

interface Move {
  taskId: string;
  url: string;
  canGoBack: boolean;
  canGoForward: boolean;
  failed: boolean;
}
type Report = (event: { payload: Move }) => void;

const mocks = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: unknown) => Promise<unknown>>(),
  listen: vi.fn<(event: string, report: Report) => Promise<() => void>>(),
  openUrl: vi.fn<(url: string) => Promise<void>>(),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: mocks.listen }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: mocks.openUrl }));

const DOCS = "https://example.com/docs";
let browser: typeof import("./taskBrowser");

beforeEach(async () => {
  vi.resetModules();
  mocks.invoke.mockReset().mockResolvedValue(undefined);
  mocks.listen.mockReset().mockResolvedValue(() => undefined);
  mocks.openUrl.mockReset().mockResolvedValue(undefined);
  browser = await import("./taskBrowser");
});

it("keeps a page per task and follows where it goes", () => {
  browser.openInTaskBrowser("a", DOCS);
  browser.openInTaskBrowser("b", "https://example.com/b");
  expect(mocks.invoke).toHaveBeenCalledWith("browser_open", { taskId: "a", url: DOCS });
  expect(mocks.listen).toHaveBeenCalledOnce();
  const report = mocks.listen.mock.calls[0][1];
  const next = {
    url: "https://example.com/next",
    canGoBack: true,
    canGoForward: false,
    failed: false,
  };
  report({ payload: { taskId: "a", ...next } });
  report({ payload: { taskId: "closed", ...next } });
  expect(browser.taskBrowserPage("a")).toEqual({ ...next, error: null });
  browser.openInTaskBrowser("a", DOCS);
  expect(browser.taskBrowserPage("a")).toMatchObject({ url: DOCS, canGoBack: true });
  expect(browser.taskBrowserPage("b")?.url).toBe("https://example.com/b");
  expect(browser.taskBrowserPage("closed")).toBeNull();
});

it("tries to follow pages again after failing to", async () => {
  mocks.listen.mockRejectedValueOnce(new Error("not ready"));
  browser.openInTaskBrowser("a", DOCS);
  await vi.waitFor(() => {
    browser.openInTaskBrowser("a", DOCS);
    expect(mocks.listen).toHaveBeenCalledTimes(2);
  });
});

it("opens the page's current address in the default browser", async () => {
  browser.openInTaskBrowser("a", DOCS);
  mocks.invoke.mockResolvedValueOnce("https://example.com/moved");
  await browser.openTaskPageInDefaultBrowser("a");
  expect(mocks.openUrl).toHaveBeenLastCalledWith("https://example.com/moved");
  mocks.invoke.mockResolvedValueOnce(null);
  await browser.openTaskPageInDefaultBrowser("a");
  expect(mocks.openUrl).toHaveBeenLastCalledWith(DOCS);
  mocks.openUrl.mockRejectedValueOnce(new Error("no browser"));
  await browser.openTaskPageInDefaultBrowser("a");
  expect(browser.taskBrowserPage("a")?.error).toBe("Could not open the page in your browser");
});

it.each([
  ["opening", () => browser.openInTaskBrowser("a", DOCS)],
  ["an action", () => browser.actInTaskBrowser("a", "reload")],
])("reports when %s fails", async (_name, run) => {
  browser.openInTaskBrowser("a", DOCS);
  mocks.invoke.mockRejectedValueOnce("no webview");
  run();
  await vi.waitFor(() => expect(browser.taskBrowserPage("a")?.error).toBe("no webview"));
});

it("shows a page in the task's panel, or outside when the task has none", async () => {
  mocks.openUrl.mockRejectedValueOnce(new Error("no browser"));
  browser.browseTaskPage("a", DOCS, false);
  expect(mocks.openUrl).toHaveBeenCalledWith(DOCS);
  expect(browser.taskBrowserPage("a")).toBeNull();
  browser.browseTaskPage("a", DOCS, true);
  expect(browser.taskBrowserPage("a")?.url).toBe(DOCS);
});

it("closes only pages that are open, whatever the backend answers", () => {
  browser.closeTaskBrowser("a");
  expect(mocks.invoke).not.toHaveBeenCalled();
  browser.openInTaskBrowser("a", DOCS);
  mocks.invoke.mockRejectedValueOnce(new Error("gone"));
  browser.closeTaskBrowser("a");
  expect(mocks.invoke).toHaveBeenLastCalledWith("browser_close", { taskId: "a" });
  expect(browser.taskBrowserPage("a")).toBeNull();
});

it.each([
  ["example.com/docs", "https://example.com/docs"],
  [" http://example.com ", "http://example.com/"],
  ["localhost:3000", "http://localhost:3000/"],
  ["127.0.0.1:8080/a", "http://127.0.0.1:8080/a"],
  ["app.localhost:3000", "http://app.localhost:3000/"],
  ["localhost.example.com:x", null],
  ["file:///etc/passwd", null],
  ["two words", null],
  ["", null],
])("reads the typed address %j as %j", (typed, url) => {
  expect(browser.typedWebUrl(typed)).toBe(url);
});
