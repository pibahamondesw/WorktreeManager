// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { MarkdownText } from "./ChatItemView";
import { applyTheme, themes } from "../../themes";
import { HTML_PREVIEW_ESCAPE_MESSAGE, HTML_PREVIEW_READY_MESSAGE } from "./htmlPreviewPage";

vi.mock("../../hooks/useEditorOcclusion", () => ({ useEditorOcclusion: vi.fn() }));

afterEach(() => {
  cleanup();
  document.documentElement.removeAttribute("style");
  delete document.documentElement.dataset.appearance;
});

const PAGE = '<h1>Report</h1><script>parent.alert("escaped")</script>';
const previewFence = (page: string) => "```html preview\n" + page + "\n```";
const PREVIEW = previewFence(PAGE);

const frames = () => screen.queryAllByTitle("HTML preview") as HTMLIFrameElement[];

const postFrom = (frame: HTMLIFrameElement, data: unknown) =>
  act(() => {
    window.dispatchEvent(new MessageEvent("message", { data, source: frame.contentWindow }));
  });

function framePage(frame: HTMLIFrameElement) {
  const post = vi.spyOn(frame.contentWindow!, "postMessage").mockImplementation(() => {});
  postFrom(frame, HTML_PREVIEW_READY_MESSAGE);
  expect(post).toHaveBeenCalledExactlyOnceWith(expect.any(String), "*");
  const page = post.mock.calls[0][0] as string;
  post.mockRestore();
  return page;
}

const expectIsolated = (frame: HTMLElement) => {
  expect(frame).toHaveAttribute("src", "wtm-preview://localhost/");
  expect(frame).toHaveAttribute("sandbox", "allow-scripts");
  expect(frame).toHaveAttribute("referrerpolicy", "no-referrer");
};

it("loads an html preview fence from the preview protocol in a sandbox without same-origin access", () => {
  render(<MarkdownText text={`Here it is:\n\n${PREVIEW}\n\nDone`} />);

  const [frame] = frames();
  expect(frame.tagName).toBe("IFRAME");
  expectIsolated(frame);
  expect(framePage(frame)).toContain(`<body>${PAGE}\n</body>`);
  expect(screen.getByText("Done")).toBeVisible();
});

it("keeps non-ASCII text intact in the page", () => {
  render(<MarkdownText text={"```html preview\n<p>Año 📈</p>\n```"} />);

  expect(framePage(frames()[0])).toContain("<p>Año 📈</p>");
});

it("sends pages of any size to the frame, again if it reloads", () => {
  const page = PAGE + "x".repeat(1_000_000);
  render(<MarkdownText text={previewFence(page)} />);

  const [frame] = frames();
  expect(framePage(frame)).toContain(page);
  expect(framePage(frame)).toContain(page);
});

it("sends the page only to its own frame when it asks for it", () => {
  render(<MarkdownText text={PREVIEW} />);
  const [frame] = frames();
  const post = vi.spyOn(frame.contentWindow!, "postMessage").mockImplementation(() => {});

  postFrom(frame, "other");
  act(() => {
    window.dispatchEvent(
      new MessageEvent("message", { data: HTML_PREVIEW_READY_MESSAGE, source: window })
    );
  });

  expect(post).not.toHaveBeenCalled();
});

it("keeps plain html fences as code", () => {
  render(<MarkdownText text={"```html\n<h1>Report</h1>\n```"} />);

  expect(frames()).toHaveLength(0);
  expect(screen.getByText("html")).toBeInTheDocument();
});

it("shows the source until the fence closes so streaming doesn't reload the page", () => {
  const { rerender } = render(<MarkdownText text={"```html preview\n<h1>Rep"} />);
  expect(frames()).toHaveLength(0);
  expect(screen.getByText(/Rep/)).toBeInTheDocument();

  rerender(<MarkdownText text={"```html preview\n<h1>Report</h1>\n```\n"} />);
  expect(frames()).toHaveLength(1);
});

it.each([
  ["a blockquote", "> ```html preview\n> <h1>Report</h1>\n> ```", 1],
  ["a shorter closing run", "````html preview\n<pre>\n```", 0],
  ["a different closing character", "```html preview\n<h1>Report</h1>\n~~~", 0],
  ["a longer closing run", "```html preview\n<h1>Report</h1>\n`````", 1],
])("matches closing fences in %s like CommonMark", (_, text, count) => {
  render(<MarkdownText text={text} />);

  expect(frames()).toHaveLength(count);
});

it("renders a closed tilde fence inside a list", () => {
  render(<MarkdownText text={"- Chart:\n\n  ~~~html preview\n  <svg></svg>\n  ~~~"} />);

  expect(frames()).toHaveLength(1);
});

it("keeps the frame from painting a light page while the content arrives in dark themes", () => {
  render(<MarkdownText text={PREVIEW} />);

  expect(frames()[0].style.colorScheme).toBe("normal");
});

it("styles the page with the app theme and reloads it on theme changes", () => {
  applyTheme("light");
  render(<MarkdownText text={PREVIEW} />);
  const lightFrame = frames()[0];
  expect(framePage(lightFrame)).toContain(
    `--color-accent: ${themes.find((t) => t.id === "light")!.colors.accent};`
  );
  expect(framePage(lightFrame)).toContain("color-scheme: light;");

  act(() => applyTheme("default"));
  const darkFrame = frames()[0];
  expect(darkFrame).not.toBe(lightFrame);
  expect(framePage(darkFrame)).toContain(`--color-accent: ${themes[0].colors.accent};`);
  expect(framePage(darkFrame)).toContain("color-scheme: dark;");
});

it("opens the page full screen with zoom and closes it with Escape", () => {
  render(<MarkdownText text={PREVIEW} />);
  const opener = screen.getByRole("button", { name: "Open HTML preview full screen" });
  opener.focus();
  fireEvent.click(opener);

  const viewer = screen.getByRole("dialog", { name: "HTML preview" });
  expect(viewer).toHaveFocus();
  const frame = within(viewer).getByTitle("HTML preview") as HTMLIFrameElement;
  expectIsolated(frame);
  expect(framePage(frame)).toBe(framePage(frames()[0]));
  const status = within(viewer).getByRole("status");

  fireEvent.click(within(viewer).getByRole("button", { name: "Zoom in" }));
  expect(status).toHaveTextContent("125%");
  expect(frame.parentElement!.style.transform).toBe("scale(1.25)");
  expect(frame.parentElement!.style.width).toBe("80%");
  fireEvent.keyDown(viewer, { key: "+" });
  fireEvent.keyDown(viewer, { key: "=" });
  fireEvent.keyDown(viewer, { key: "+" });
  fireEvent.keyDown(viewer, { key: "+" });
  expect(status).toHaveTextContent("200%");
  expect(within(viewer).getByRole("button", { name: "Zoom in" })).toBeDisabled();

  fireEvent.keyDown(viewer, { key: "0" });
  expect(status).toHaveTextContent("100%");
  fireEvent.click(within(viewer).getByRole("button", { name: "Zoom out" }));
  fireEvent.keyDown(viewer, { key: "-" });
  expect(status).toHaveTextContent("50%");
  expect(within(viewer).getByRole("button", { name: "Zoom out" })).toBeDisabled();
  fireEvent.click(within(viewer).getByRole("button", { name: "Zoom 50%. Reset zoom" }));
  expect(status).toHaveTextContent("100%");

  fireEvent.keyDown(viewer, { key: "+", metaKey: true });
  fireEvent.keyDown(viewer, { key: "x" });
  expect(status).toHaveTextContent("100%");

  fireEvent.keyDown(viewer, { key: "Escape" });
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(opener).toHaveFocus();
});

it("closes full screen from its close button", () => {
  render(<MarkdownText text={PREVIEW} />);
  fireEvent.click(screen.getByRole("button", { name: "Open HTML preview full screen" }));

  fireEvent.click(screen.getByRole("button", { name: "Close HTML preview full screen" }));

  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

function openFullScreen() {
  render(<MarkdownText text={PREVIEW} />);
  fireEvent.click(screen.getByRole("button", { name: "Open HTML preview full screen" }));
  const viewer = screen.getByRole("dialog", { name: "HTML preview" });
  return within(viewer).getByTitle("HTML preview") as HTMLIFrameElement;
}

it("closes full screen when its page forwards Escape", () => {
  const frame = openFullScreen();

  postFrom(frame, HTML_PREVIEW_ESCAPE_MESSAGE);

  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

it("ignores Escape messages from other frames and other messages from its page", () => {
  const frame = openFullScreen();
  const inlineFrame = frames().find((candidate) => candidate !== frame)!;

  postFrom(inlineFrame, HTML_PREVIEW_ESCAPE_MESSAGE);
  postFrom(frame, "other");
  act(() => {
    window.dispatchEvent(new MessageEvent("message", { data: HTML_PREVIEW_ESCAPE_MESSAGE }));
  });

  expect(screen.getByRole("dialog")).toBeInTheDocument();
});

it("keeps the full screen action outside the page", () => {
  render(<MarkdownText text={PREVIEW} />);

  const bar = screen.getByRole("button", { name: "Open HTML preview full screen" }).parentElement!;
  expect(bar.tagName).toBe("FIGCAPTION");
  expect(bar).not.toContainElement(frames()[0]);
});
