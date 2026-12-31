// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";

type Report = (event: { payload: Record<string, unknown> }) => void;

const mocks = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: unknown) => Promise<unknown>>(),
  move: null as Report | null,
  openUrl: vi.fn<(url: string) => Promise<void>>(),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: (_event: string, report: Report) => {
    mocks.move = report;
    return Promise.resolve(() => undefined);
  },
}));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: mocks.openUrl }));

import { TaskBrowserPanel } from "./TaskBrowserPanel";
import { clickedWebLink } from "./clickedWebLink";
import { PopoverSurface } from "../ui/PopoverSurface";
import { MarkdownLink } from "../chat/MarkdownLink";
import { LinkBrowserContext } from "./linkBrowserContext";
import { closeTaskBrowser, openInTaskBrowser } from "../../services/taskBrowser";

const DOCS = "https://example.com/docs";

const lastPresentation = () =>
  mocks.invoke.mock.calls.filter(([command]) => command === "browser_present").at(-1)?.[1];

beforeEach(() => {
  globalThis.ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as never;
  mocks.invoke.mockReset().mockResolvedValue(undefined);
  mocks.openUrl.mockReset().mockResolvedValue(undefined);
});

afterEach(() => {
  cleanup();
  closeTaskBrowser("t1");
  localStorage.clear();
  vi.restoreAllMocks();
});

function renderPage() {
  render(<TaskBrowserPanel taskId="t1" />);
  act(() => openInTaskBrowser("t1", DOCS));
}

const moveTo = (state: { canGoBack: boolean; canGoForward: boolean }) =>
  act(() => mocks.move!({ payload: { taskId: "t1", url: DOCS, ...state } }));

const click = (name: string) => fireEvent.click(screen.getByRole("button", { name }));

it("shows the page of its own task until it is closed", () => {
  render(<TaskBrowserPanel taskId="t1" />);
  act(() => openInTaskBrowser("t2", DOCS));
  expect(screen.queryByLabelText("Browser")).toBeNull();
  act(() => openInTaskBrowser("t1", DOCS));
  expect(screen.getByLabelText("Browser")).toContainElement(screen.getByDisplayValue(DOCS));
  expect(lastPresentation()).toMatchObject({ taskId: "t1", suppressed: false });
  fireEvent(window, new Event("resize"));
  click("Close browser");
  expect(screen.queryByLabelText("Browser")).toBeNull();
  expect(lastPresentation()).toMatchObject({ taskId: null });
});

it("says when a page could not be loaded, until another one is asked for", () => {
  renderPage();
  expect(screen.getByTestId("browser-page")).toHaveTextContent("Loading page…");
  act(() => mocks.move!({ payload: { taskId: "t1", failed: true } }));
  expect(screen.getByRole("alert")).toHaveTextContent("Could not load the page");
  expect(screen.getByTestId("browser-page")).toBeEmptyDOMElement();
  expect(screen.getByDisplayValue(DOCS)).toBeInTheDocument();
  act(() => openInTaskBrowser("t1", DOCS));
  expect(screen.queryByRole("alert")).toBeNull();
});

it.each([
  ["Back", "back"],
  ["Forward", "forward"],
  ["Reload", "reload"],
])("%s acts on the page", (name, action) => {
  renderPage();
  moveTo({ canGoBack: true, canGoForward: true });
  click(name);
  expect(mocks.invoke).toHaveBeenCalledWith("browser_act", { taskId: "t1", action });
});

it("offers going back or forward only when the page can", () => {
  renderPage();
  const back = screen.getByRole("button", { name: "Back" });
  const forward = screen.getByRole("button", { name: "Forward" });
  expect(back).toBeDisabled();
  expect(forward).toBeDisabled();
  moveTo({ canGoBack: true, canGoForward: false });
  expect(back).toBeEnabled();
  expect(forward).toBeDisabled();
  moveTo({ canGoBack: false, canGoForward: true });
  expect(back).toBeDisabled();
  expect(forward).toBeEnabled();
});

it("goes to the typed address, and Escape brings back the current one", () => {
  renderPage();
  const address = screen.getByRole("textbox", { name: "Address" });
  const type = (value: string, key: string) => {
    act(() => address.focus());
    fireEvent.change(address, { target: { value } });
    fireEvent.keyDown(address, { key });
  };
  type("two words", "Enter");
  expect(screen.getByRole("alert")).toHaveTextContent("Enter a web address");
  type("localhost:3000", "a");
  expect(address).toHaveValue("localhost:3000");
  type("localhost:3000", "Escape");
  expect(address).toHaveValue(DOCS);
  fireEvent.keyDown(address, { key: "Enter", isComposing: true });
  expect(address).toHaveValue(DOCS);
  type("localhost:3000", "Enter");
  const opened = { taskId: "t1", url: "http://localhost:3000/" };
  expect(mocks.invoke).toHaveBeenCalledWith("browser_open", opened);
  expect(address).toHaveValue(opened.url);
});

it("resizes within bounds by dragging or from the keyboard, and remembers it", () => {
  const rect = vi.spyOn(Element.prototype, "getBoundingClientRect");
  rect.mockReturnValue(new DOMRect(0, 0, 1000, 600));
  renderPage();
  const panel = screen.getByLabelText("Browser");
  const handle = screen.getByRole("separator", { name: "Resize browser" });
  handle.setPointerCapture = vi.fn();
  expect(panel).toHaveStyle({ width: "50%" });
  fireEvent.pointerDown(handle, { button: 2, clientX: 500 });
  fireEvent.pointerMove(handle, { clientX: 400 });
  expect(panel).toHaveStyle({ width: "50%" });
  fireEvent.pointerDown(handle, { button: 0, clientX: 500 });
  fireEvent.pointerMove(handle, { clientX: 400 });
  expect(panel).toHaveStyle({ width: "60%" });
  fireEvent.pointerMove(handle, { clientX: 0 });
  fireEvent.pointerUp(handle);
  expect(panel).toHaveStyle({ width: "80%" });
  fireEvent.keyDown(handle, { key: "ArrowRight" });
  fireEvent.keyDown(handle, { key: "Tab" });
  expect(panel).toHaveStyle({ width: "78%" });
  fireEvent.keyDown(handle, { key: "ArrowLeft" });
  cleanup();
  render(<TaskBrowserPanel taskId="t1" />);
  expect(screen.getByLabelText("Browser")).toHaveStyle({ width: "80%" });
});

it("opens the page in the default browser with one click", async () => {
  renderPage();
  click("Open in default browser");
  await waitFor(() => expect(mocks.openUrl).toHaveBeenCalledWith(DOCS));
});

it("shows why the page could not be shown", async () => {
  mocks.invoke.mockImplementation((command) =>
    command === "browser_present" ? Promise.reject("no webview") : Promise.resolve()
  );
  renderPage();
  expect(await screen.findByRole("alert")).toHaveTextContent("no webview");
});

it("hides the page under a menu only while the menu covers it", () => {
  vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (this: Element) {
    if (this.matches("[data-testid=browser-page]")) return new DOMRect(500, 40, 500, 600);
    return this.matches(".over") ? new DOMRect(450, 50, 100, 80) : new DOMRect(10, 50, 100, 80);
  });
  renderPage();
  const beside = render(<PopoverSurface className="beside" />);
  expect(lastPresentation()).toMatchObject({ suppressed: false });
  beside.unmount();
  const over = render(<PopoverSurface className="over" />);
  expect(lastPresentation()).toMatchObject({ suppressed: true });
  over.unmount();
  expect(lastPresentation()).toMatchObject({ suppressed: false });
});

it("receives the web links of the chat, and leaves other links to the system", () => {
  const browse = vi.fn();
  render(
    <LinkBrowserContext.Provider value={browse}>
      <MarkdownLink href={DOCS}>docs</MarkdownLink>
      <MarkdownLink href="mailto:someone@example.com">mail</MarkdownLink>
    </LinkBrowserContext.Provider>
  );
  fireEvent.click(screen.getByText("docs"));
  expect(browse).toHaveBeenCalledExactlyOnceWith(DOCS);
  fireEvent.click(screen.getByText("mail"));
  expect(mocks.openUrl).toHaveBeenCalledExactlyOnceWith("mailto:someone@example.com");
  expect(browse).toHaveBeenCalledOnce();
});

it("finds the web link that was clicked, also inside a diagram", () => {
  document.body.innerHTML = `
    <a href="${DOCS}"><b id="html"></b></a>
    <svg><a xlink:href="${DOCS}"><text id="svg"></text></a></svg>
    <a href="#section"><b id="anchor"></b></a><p id="none"></p>`;
  const linkAt = (id: string) => clickedWebLink(document.getElementById(id)!);
  expect(linkAt("html")).toBe(DOCS);
  expect(linkAt("svg")).toBe(DOCS);
  expect(linkAt("anchor")).toBeNull();
  expect(linkAt("none")).toBeNull();
  expect(clickedWebLink(document)).toBeNull();
  document.body.innerHTML = "";
});
