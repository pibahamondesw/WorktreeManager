// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { invoke } from "@tauri-apps/api/core";
import { ChatItemView } from "./ChatItemView";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("../../hooks/useEditorOcclusion", () => ({ useEditorOcclusion: vi.fn() }));

class LoadedImage {
  naturalWidth = 400;
  naturalHeight = 300;
  onload: (() => void) | null = null;
  set src(_: string) {
    queueMicrotask(() => this.onload?.());
  }
}

beforeEach(() => {
  vi.stubGlobal("Image", LoadedImage);
  Object.assign(HTMLElement.prototype, { setPointerCapture: () => {} });
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    const path = (args as { path: string }).path;
    if (command !== "chat_read_image" || path.includes("gone")) throw new Error("missing");
    return { name: "x.png", mediaType: "image/png", data: path.includes("one") ? "b25l" : "dHdv" };
  });
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  delete (HTMLElement.prototype as Partial<HTMLElement>).setPointerCapture;
});

it("shows the images a message sent and opens each in the image preview", async () => {
  render(
    <ChatItemView
      item={{ id: "u", kind: "user", text: "Look", images: ["/saved/one.png", "/saved/two.png"] }}
    />
  );

  const sent = screen.getByRole("list", { name: "Sent images" });
  await waitFor(() => expect(within(sent).getAllByRole("img")).toHaveLength(2));
  expect(screen.getByText("Look")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Preview Image 2" }));
  const viewer = await screen.findByRole("dialog", { name: "Preview of Image 2" });
  expect(within(viewer).getByRole("img", { name: "Image 2" })).toHaveAttribute(
    "src",
    "data:image/png;base64,dHdv"
  );
  fireEvent.click(screen.getByRole("button", { name: "Close image preview" }));
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

it("shows a message of only an image without empty text", async () => {
  const { container } = render(
    <ChatItemView item={{ id: "u", kind: "user", text: "", images: ["/saved/one.png"] }} />
  );

  expect(await screen.findByRole("button", { name: "Preview Image" })).toBeInTheDocument();
  expect(container.querySelector(".chat-user-message p")).toBeNull();
});

it("marks images whose saved copy is gone", async () => {
  render(
    <ChatItemView item={{ id: "u", kind: "user", text: "Look", images: ["/saved/gone.png"] }} />
  );

  expect(await screen.findByText("Not available")).toHaveAttribute(
    "title",
    "Image is no longer available"
  );
  expect(screen.queryByRole("button", { name: "Preview Image" })).not.toBeInTheDocument();
});

it("reuses an image it already loaded", async () => {
  const item = { id: "u", kind: "user" as const, text: "", images: ["/saved/one.png"] };
  const { unmount } = render(<ChatItemView item={item} />);
  await screen.findByRole("button", { name: "Preview Image" });
  unmount();
  vi.mocked(invoke).mockClear();

  render(<ChatItemView item={item} />);
  expect(screen.getByRole("button", { name: "Preview Image" })).toBeInTheDocument();
  await Promise.resolve();
  expect(invoke).not.toHaveBeenCalled();
});
