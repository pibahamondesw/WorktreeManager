// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { composerText, dropFiles, mocks, snapshot, typeInto } from "../../test/chatPane";
import { ChatPane } from "./ChatPane";
import { FirstPromptContext } from "./firstPromptContext";
import { describeAgent } from "../../services/agents";
import { AGENT_CATALOG } from "../../services/agents.fixture";
import { useShortcutActions } from "../../shortcuts/runtime";

describe("ChatPane composer", () => {
  it("fills a new conversation's empty composer with the first prompt once", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? snapshot({ items: [] }) : undefined)
    );
    const firstPrompt = vi.fn().mockResolvedValue("Work on ENG-7");
    const pane = () => (
      <FirstPromptContext.Provider value={firstPrompt}>
        <ChatPane taskId="seeded" agent="claude" folders={["/wt/a"]} />
      </FirstPromptContext.Provider>
    );
    const { unmount } = render(pane());
    const box = await screen.findByRole("textbox", { name: "Message Claude Code" });
    await waitFor(() => expect(composerText(box)).toBe("Work on ENG-7"));
    expect(firstPrompt).toHaveBeenCalledExactlyOnceWith("seeded");

    typeInto(box, "");
    unmount();
    render(pane());
    const reopened = await screen.findByRole("textbox", { name: "Message Claude Code" });
    expect(composerText(reopened)).toBe("");
    expect(firstPrompt).toHaveBeenCalledOnce();
  });

  it("offers the same first prompt again to the conversation /clear starts", async () => {
    const clearCommand = { name: "clear", description: "Start fresh", action: { kind: "clear" } };
    mocks.invoke.mockImplementation((command: string, args: { mode?: string }) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({
              generation: args.mode === "fresh" ? 4 : 3,
              items: [],
              controls: { ...snapshot().controls, commands: [clearCommand] },
            })
          : undefined
      )
    );
    const firstPrompt = vi.fn().mockResolvedValue("Work on ENG-7");
    render(
      <FirstPromptContext.Provider value={firstPrompt}>
        <ChatPane taskId="cleared" agent="claude" folders={["/wt/a"]} />
      </FirstPromptContext.Provider>
    );
    const box = await screen.findByRole("textbox", { name: "Message Claude Code" });
    await waitFor(() => expect(composerText(box)).toBe("Work on ENG-7"));
    typeInto(box, "/clear");
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith(
        "chat_open",
        expect.objectContaining({ mode: "fresh" })
      )
    );
    await waitFor(() => expect(composerText(box)).toBe("Work on ENG-7"));
    expect(firstPrompt).toHaveBeenCalledTimes(2);
  });

  it("leaves the composer alone when the conversation already has messages", async () => {
    const firstPrompt = vi.fn().mockResolvedValue("Work on ENG-7");
    render(
      <FirstPromptContext.Provider value={firstPrompt}>
        <ChatPane taskId="ongoing" agent="claude" folders={["/wt/a"]} />
      </FirstPromptContext.Provider>
    );
    const box = await screen.findByRole("textbox", { name: "Message Claude Code" });
    await screen.findByText("Fix the bug");
    expect(composerText(box)).toBe("");
    expect(firstPrompt).not.toHaveBeenCalled();
  });

  it("attaches pasted and dropped images as removable thumbnails and sends them", async () => {
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    const box = await screen.findByRole("textbox", { name: "Message Claude Code" });
    const png = (name: string) => new File(["hi"], name, { type: "image/png" });
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(snapshot());
      if (command === "chat_read_image")
        return Promise.resolve({ name: "two.png", mediaType: "image/png", data: "aGk=" });
      return Promise.resolve(undefined);
    });
    fireEvent.paste(box, { clipboardData: { files: [png("one.png")] } });
    await dropFiles(["/shots/two.png"]);
    expect(mocks.invoke).toHaveBeenCalledWith("chat_read_image", { path: "/shots/two.png" });
    const thumbnails = await screen.findByRole("list", { name: "Attached images" });
    await waitFor(() => expect(within(thumbnails).getAllByRole("img")).toHaveLength(2));
    fireEvent.click(screen.getByRole("button", { name: "Remove one.png" }));
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_send", {
        taskId: "t1",
        agent: "claude",
        text: "",
        images: [{ mediaType: "image/png", data: "aGk=" }],
      })
    );
    expect(screen.queryByRole("list", { name: "Attached images" })).not.toBeInTheDocument();
  });

  it("inserts dropped non-image files as quoted @ mentions at the caret", async () => {
    render(<ChatPane taskId="drop-mentions" agent="claude" folders={["/wt/a"]} />);
    const box = await screen.findByRole("textbox", { name: "Message Claude Code" });
    await typeInto(box, "read");
    await dropFiles(["/docs/My Notes.md", "/wt/a/spec.pdf"]);
    expect(composerText(box)).toBe('read @"/docs/My Notes.md" @/wt/a/spec.pdf ');

    await dropFiles(["/elsewhere.txt"], { x: 50, y: 50 });
    expect(composerText(box)).toBe('read @"/docs/My Notes.md" @/wt/a/spec.pdf ');
    expect(mocks.invoke).not.toHaveBeenCalledWith("chat_read_image", expect.anything());
  });

  it("reports dropped images that cannot be read", async () => {
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(snapshot());
      if (command === "chat_read_image")
        return Promise.reject("Images must be 10 MB or smaller: huge.png");
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    await screen.findByRole("textbox", { name: "Message Claude Code" });
    await dropFiles(["/shots/huge.png"]);
    expect(await screen.findByRole("alert")).toHaveTextContent("10 MB or smaller: huge.png");
    expect(screen.queryByRole("list", { name: "Attached images" })).not.toBeInTheDocument();
  });

  it("skips unsupported image types and reports oversized ones", async () => {
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    const box = await screen.findByRole("textbox", { name: "Message Claude Code" });
    const huge = new File(["x"], "huge.jpg", { type: "image/jpeg" });
    Object.defineProperty(huge, "size", { value: 10 * 1024 * 1024 + 1 });
    fireEvent.paste(box, {
      clipboardData: {
        files: [new File(["<svg/>"], "a.svg", { type: "image/svg+xml" }), huge],
      },
    });
    expect(await screen.findByRole("alert")).toHaveTextContent("10 MB or smaller: huge.jpg");
    expect(screen.queryByRole("list", { name: "Attached images" })).not.toBeInTheDocument();
  });

  it("ignores images when the model does not accept them", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      command === "chat_open"
        ? Promise.resolve(snapshot({ controls: { ...snapshot().controls, model: "haiku" } }))
        : Promise.resolve(undefined)
    );
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    const box = await screen.findByRole("textbox", { name: "Message Codex" });
    expect(box.getAttribute("aria-placeholder")).not.toContain("paste images");
    fireEvent.paste(box, {
      clipboardData: {
        files: [new File(["hi"], "one.png", { type: "image/png" })],
        getData: () => "",
      },
    });
    await dropFiles(["/shots/two.png"]);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(screen.queryByRole("list", { name: "Attached images" })).not.toBeInTheDocument();
    expect(composerText(box)).toBe("@/shots/two.png ");
  });

  const pasteText = (box: HTMLElement, text: string) =>
    fireEvent.paste(box, {
      clipboardData: { files: [], getData: (type: string) => (type === "text/plain" ? text : "") },
    });
  const readyComposer = async () => {
    Object.assign(Range.prototype, {
      getClientRects: () => [],
      getBoundingClientRect: () => new DOMRect(),
    });
    const box = await screen.findByRole("textbox", { name: "Message Claude Code" });
    await waitFor(() => expect(box).not.toHaveAttribute("aria-disabled"));
    return box;
  };
  const largeLog = "error: something failed\n".repeat(1400);

  describe("attached image preview", () => {
    class LoadedImage {
      naturalWidth = 400;
      naturalHeight = 200;
      onload: (() => void) | null = null;
      set src(_: string) {
        queueMicrotask(() => this.onload?.());
      }
    }
    beforeEach(() => {
      vi.stubGlobal("Image", LoadedImage);
      Object.assign(HTMLElement.prototype, { setPointerCapture: () => {} });
    });
    afterEach(() => {
      vi.unstubAllGlobals();
      delete (HTMLElement.prototype as Partial<HTMLElement>).setPointerCapture;
    });

    const openPreview = async (taskId: string) => {
      render(<ChatPane taskId={taskId} agent="claude" folders={["/wt/a"]} />);
      const box = await readyComposer();
      typeInto(box, "Look at this");
      fireEvent.paste(box, {
        clipboardData: { files: [new File(["hi"], "one.png", { type: "image/png" })] },
      });
      const thumbnails = await screen.findByRole("list", { name: "Attached images" });
      await waitFor(() => expect(within(thumbnails).getAllByRole("img")).toHaveLength(1));
      box.focus();
      fireEvent.click(screen.getByRole("button", { name: "Preview one.png" }));
      const viewer = await screen.findByRole("dialog", { name: "Preview of one.png" });
      expect(within(viewer).getByRole("img", { name: "one.png" })).toBeInTheDocument();
      await waitFor(() => expect(viewer).toHaveFocus());
      return { box, viewer };
    };

    it("closes with Escape and returns focus to the untouched draft", async () => {
      const { box, viewer } = await openPreview("preview-1");
      fireEvent.keyDown(viewer, { key: "Escape" });
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      expect(box).toHaveFocus();
      expect(composerText(box)).toBe("Look at this");
      expect(screen.getByRole("list", { name: "Attached images" })).toBeInTheDocument();
    });

    it("zooms the image from its natural size", async () => {
      const { viewer } = await openPreview("preview-2");
      fireEvent.click(within(viewer).getByRole("button", { name: "Actual size" }));
      expect(within(viewer).getByRole("status")).toHaveTextContent("100%");
      fireEvent.click(within(viewer).getByRole("button", { name: "Zoom in" }));
      expect(within(viewer).getByRole("status")).toHaveTextContent("125%");
    });

    it("closes on a click outside the image, not when a drag starts on the image", async () => {
      const { box, viewer } = await openPreview("preview-3");
      fireEvent.pointerDown(within(viewer).getByRole("img", { name: "one.png" }), { button: 0 });
      fireEvent.pointerUp(viewer);
      expect(viewer).toBeInTheDocument();
      fireEvent.pointerDown(viewer, { button: 0 });
      fireEvent.pointerUp(viewer);
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      expect(box).toHaveFocus();
    });

    it("closes with its close button", async () => {
      await openPreview("preview-4");
      fireEvent.click(screen.getByRole("button", { name: "Close image preview" }));
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });
  });

  it("attaches pastes of 32 KB or more as removable text and sends them after the message", async () => {
    render(<ChatPane taskId="paste-1" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    pasteText(box, "short note");
    expect(composerText(box)).toBe("short note");
    pasteText(box, largeLog);
    pasteText(box, "```js\n" + largeLog + "```");
    expect(composerText(box)).toBe("short note");
    const chips = screen.getByRole("list", { name: "Attached text" });
    expect(within(chips).getAllByRole("listitem")[0]).toHaveTextContent(
      "Pasted text · 1,400 lines · 33 KB"
    );
    expect(within(chips).getAllByRole("listitem")[0].title).toContain(
      "32 KB or more attach as text, sent as a file from 256 KB"
    );
    fireEvent.click(screen.getAllByRole("button", { name: /^Remove Pasted text/ })[0]);
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_send", {
        taskId: "paste-1",
        agent: "claude",
        text: `short note\n\nPasted text · 1,402 lines · 33 KB:\n\`\`\`\`\n\`\`\`js\n${largeLog}\`\`\`\n\`\`\`\``,
        images: [],
      })
    );
    expect(screen.queryByRole("list", { name: "Attached text" })).not.toBeInTheDocument();
  });

  it("keeps attached images and large pastes in the draft after switching tasks", async () => {
    const view = render(<ChatPane taskId="draft-1" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    fireEvent.paste(box, {
      clipboardData: { files: [new File(["hi"], "one.png", { type: "image/png" })] },
    });
    pasteText(box, largeLog);
    await screen.findByRole("list", { name: "Attached images" });
    view.rerender(<ChatPane taskId="draft-2" agent="claude" folders={["/wt/b"]} />);
    await waitFor(() =>
      expect(screen.queryByRole("list", { name: "Attached images" })).not.toBeInTheDocument()
    );
    view.rerender(<ChatPane taskId="draft-1" agent="claude" folders={["/wt/a"]} />);
    const images = await screen.findByRole("list", { name: "Attached images" });
    expect(within(images).getAllByRole("img")).toHaveLength(1);
    expect(screen.getByRole("list", { name: "Attached text" })).toBeInTheDocument();
    fireEvent.keyDown(screen.getByRole("textbox", { name: "Message Claude Code" }), {
      key: "Enter",
    });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_send", {
        taskId: "draft-1",
        agent: "claude",
        text: `Pasted text · 1,400 lines · 33 KB:\n\`\`\`\n${largeLog}\n\`\`\``,
        images: [{ mediaType: "image/png", data: "aGk=" }],
      })
    );
  });

  const saveOrRestoreDraft = (box: HTMLElement) =>
    fireEvent.keyDown(box, { key: "s", metaKey: true });
  const savedDrafts = (count: string) =>
    screen.getByRole("button", { name: `Restore a saved draft: ${count}` });

  it("saves the draft and its attachments for later with ⌘S and restores it into an empty composer", async () => {
    render(<ChatPane taskId="stash-1" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    typeInto(box, "Half-written prompt");
    fireEvent.paste(box, {
      clipboardData: { files: [new File(["hi"], "one.png", { type: "image/png" })] },
    });
    pasteText(box, largeLog);
    await screen.findByRole("list", { name: "Attached images" });
    saveOrRestoreDraft(box);
    await waitFor(() => expect(composerText(box)).toBe(""));
    expect(screen.queryByRole("list", { name: "Attached images" })).not.toBeInTheDocument();
    expect(screen.queryByRole("list", { name: "Attached text" })).not.toBeInTheDocument();
    expect(savedDrafts("1 saved draft")).toBeInTheDocument();
    saveOrRestoreDraft(box);
    await waitFor(() => expect(composerText(box)).toBe("Half-written prompt"));
    expect(screen.getByRole("list", { name: "Attached images" })).toBeInTheDocument();
    expect(screen.getByRole("list", { name: "Attached text" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Restore a saved draft/ })).not.toBeInTheDocument();
  });

  it("lists several saved drafts, newest first, and keeps the current draft when restoring another", async () => {
    render(<ChatPane taskId="stash-2" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    typeInto(box, "First idea");
    saveOrRestoreDraft(box);
    pasteText(box, largeLog);
    saveOrRestoreDraft(box);
    await waitFor(() => expect(savedDrafts("2 saved drafts")).toBeInTheDocument());
    saveOrRestoreDraft(box);
    const drafts = screen.getByRole("listbox", { name: "Saved drafts" });
    expect(
      within(drafts)
        .getAllByRole("option")
        .map((option) => option.textContent)
    ).toEqual(["11 pasted text", "2First idea"]);
    fireEvent.keyDown(box, { key: "2" });
    await waitFor(() => expect(composerText(box)).toBe("First idea"));
    expect(savedDrafts("1 saved draft")).toBeInTheDocument();
    typeInto(box, "First idea, refined");
    fireEvent.click(savedDrafts("1 saved draft"));
    fireEvent.mouseDown(screen.getByRole("option", { name: /1 pasted text/ }));
    await waitFor(() => expect(composerText(box)).toBe(""));
    expect(screen.getByRole("list", { name: "Attached text" })).toBeInTheDocument();
    saveOrRestoreDraft(box);
    saveOrRestoreDraft(box);
    expect(
      within(screen.getByRole("listbox", { name: "Saved drafts" })).getByText("First idea, refined")
    ).toBeInTheDocument();
  });

  it("keeps saved drafts after switching tasks", async () => {
    const view = render(<ChatPane taskId="stash-3" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    typeInto(box, "For later");
    saveOrRestoreDraft(box);
    await waitFor(() => expect(savedDrafts("1 saved draft")).toBeInTheDocument());
    view.rerender(<ChatPane taskId="stash-4" agent="claude" folders={["/wt/b"]} />);
    await waitFor(() =>
      expect(
        screen.queryByRole("button", { name: /Restore a saved draft/ })
      ).not.toBeInTheDocument()
    );
    view.rerender(<ChatPane taskId="stash-3" agent="claude" folders={["/wt/a"]} />);
    saveOrRestoreDraft(await readyComposer());
    await waitFor(() => expect(composerText(screen.getByRole("textbox"))).toBe("For later"));
  });

  it("saves only the draft of the composer being typed in when two are open", async () => {
    render(
      <>
        <ChatPane taskId="stash-main" agent="claude" folders={["/wt/a"]} />
        <ChatPane taskId="stash-side" agent="claude" folders={["/wt/a"]} />
      </>
    );
    const [main, side] = await screen.findAllByRole("textbox", { name: "Message Claude Code" });
    await waitFor(() => expect(side).not.toHaveAttribute("aria-disabled"));
    typeInto(main, "Main draft");
    typeInto(side, "Side draft");
    act(() => main.focus());
    act(() => side.focus());
    saveOrRestoreDraft(side);
    await waitFor(() => expect(composerText(side)).toBe(""));
    expect(composerText(main)).toBe("Main draft");
  });

  it("opens settings with ⌘S when there is no draft to save or restore", async () => {
    const openSettings = vi.fn();
    function SettingsShortcut() {
      useShortcutActions({ "app.settings": { handler: openSettings } });
      return null;
    }
    render(
      <>
        <SettingsShortcut />
        <ChatPane taskId="stash-5" agent="claude" folders={["/wt/a"]} />
      </>
    );
    const box = await readyComposer();
    typeInto(box, "   ");
    saveOrRestoreDraft(box);
    expect(openSettings).toHaveBeenCalledOnce();
    expect(screen.queryByRole("button", { name: /Restore a saved draft/ })).not.toBeInTheDocument();
  });

  it("sends a text attachment alone instead of running it as a slash command", async () => {
    render(<ChatPane taskId="paste-2" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    pasteText(box, largeLog);
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_send", {
        taskId: "paste-2",
        agent: "claude",
        text: `Pasted text · 1,400 lines · 33 KB:\n\`\`\`\n${largeLog}\n\`\`\``,
        images: [],
      })
    );
  });

  it("restores text attachments when sending fails", async () => {
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(snapshot());
      if (command === "chat_send") return Promise.reject("agent is gone");
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="paste-3" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    pasteText(box, largeLog);
    fireEvent.keyDown(box, { key: "Enter" });
    expect(await screen.findByRole("alert")).toHaveTextContent("agent is gone");
    expect(screen.getByRole("list", { name: "Attached text" })).toBeInTheDocument();
  });

  it("sends pastes of 256 KB or more as a saved file the agent reads in parts", async () => {
    const hugeLog = "error: something failed\n".repeat(11000);
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(snapshot());
      if (command === "chat_save_paste") return Promise.resolve("/data/chat-pastes/paste-4/a.txt");
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="paste-4" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    pasteText(box, hugeLog);
    pasteText(box, largeLog);
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_send", {
        taskId: "paste-4",
        agent: "claude",
        text:
          "Pasted text · 11,000 lines · 258 KB, saved as a file to read in parts: " +
          "`/data/chat-pastes/paste-4/a.txt`\n\n" +
          `Pasted text · 1,400 lines · 33 KB:\n\`\`\`\n${largeLog}\n\`\`\``,
        images: [],
      })
    );
    expect(mocks.invoke).toHaveBeenCalledWith("chat_save_paste", {
      taskId: "paste-4",
      text: hugeLog,
    });
  });

  it("keeps the draft when saving a large paste fails", async () => {
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(snapshot());
      if (command === "chat_save_paste") return Promise.reject("disk full");
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="paste-5" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    pasteText(box, "error: something failed\n".repeat(11000));
    fireEvent.keyDown(box, { key: "Enter" });
    expect(await screen.findByRole("alert")).toHaveTextContent("disk full");
    expect(screen.getByRole("list", { name: "Attached text" })).toBeInTheDocument();
    expect(mocks.invoke).not.toHaveBeenCalledWith("chat_send", expect.anything());
  });

  it("pastes the clipboard inline with Command-Shift-V on macOS", async () => {
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(snapshot());
      if (command === "chat_clipboard_text") return Promise.resolve(largeLog);
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="paste-4" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    await typeInto(box, "log: ");
    fireEvent.keyDown(box, { key: "V", metaKey: true, shiftKey: true });
    await waitFor(() => expect(composerText(box)).toBe(`log: ${largeLog}`));
    expect(screen.queryByRole("list", { name: "Attached text" })).not.toBeInTheDocument();
  });

  it("reports a clipboard that cannot be read for an inline paste", async () => {
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(snapshot());
      if (command === "chat_clipboard_text") return Promise.reject("Could not read the clipboard");
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="paste-5" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    fireEvent.keyDown(box, { key: "V", metaKey: true, shiftKey: true });
    expect(await screen.findByRole("alert")).toHaveTextContent("Could not read the clipboard");
  });

  it("keeps the native Ctrl-Shift-V paste inline on Windows", async () => {
    mocks.windows = true;
    try {
      render(<ChatPane taskId="paste-6" agent="claude" folders={["/wt/a"]} />);
      const box = await readyComposer();
      fireEvent.keyDown(box, { key: "V", ctrlKey: true, shiftKey: true });
      pasteText(box, largeLog);
      expect(composerText(box)).toBe(largeLog);
      fireEvent.keyDown(box, { key: "a" });
      pasteText(box, largeLog);
      expect(screen.getByRole("list", { name: "Attached text" })).toBeInTheDocument();
      expect(mocks.invoke).not.toHaveBeenCalledWith("chat_clipboard_text", undefined);
    } finally {
      mocks.windows = false;
    }
  });

  it("keeps the input disabled until the session finishes starting", async () => {
    let resolveOpen: (value: unknown) => void = () => undefined;
    mocks.invoke.mockImplementation((command: string) =>
      command === "chat_open"
        ? new Promise((resolve) => (resolveOpen = resolve))
        : Promise.resolve(undefined)
    );
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    const box = screen.getByRole("textbox", { name: "Message Claude Code" });
    expect(box).toHaveAttribute("aria-disabled", "true");
    expect(box).toHaveAttribute("aria-placeholder", "Starting Claude Code…");

    await act(async () => resolveOpen(snapshot()));
    expect(box).not.toHaveAttribute("aria-disabled");
    expect(box).toHaveFocus();
  });

  it.each([
    [
      "claude",
      "Claude Code is working — messages you send now run after this turn unless you steer them (Esc to stop)",
    ],
    [
      "codex",
      "Codex is working — messages you send now run after this turn unless you steer them (Esc to stop)",
    ],
  ] as const)("tells how %s handles messages sent mid-turn", async (agent, placeholder) => {
    mocks.invoke.mockImplementation((command: string) =>
      command === "chat_open"
        ? Promise.resolve(snapshot({ status: { kind: "busy" } }))
        : Promise.resolve(undefined)
    );
    render(<ChatPane taskId="t1" agent={agent} folders={["/wt/a"]} />);
    const box = screen.getByRole("textbox", { name: `Message ${describeAgent(agent).label}` });
    await waitFor(() => expect(box).toHaveAttribute("aria-placeholder", placeholder));
  });

  it("tells that messages sent mid-turn wait when the agent cannot steer", async () => {
    mocks.catalog = AGENT_CATALOG.map((agent) => ({
      ...agent,
      capabilities: { ...agent.capabilities, steer: false },
    }));
    mocks.invoke.mockImplementation((command: string) =>
      command === "chat_open"
        ? Promise.resolve(snapshot({ status: { kind: "busy" } }))
        : Promise.resolve(undefined)
    );
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    const box = screen.getByRole("textbox", { name: "Message Claude Code" });
    await waitFor(() =>
      expect(box).toHaveAttribute(
        "aria-placeholder",
        "Claude Code is working — messages you send now run after this turn (Esc to stop)"
      )
    );
  });

  const busyWithQueue = () =>
    snapshot({
      status: { kind: "busy" },
      items: [
        { id: "u", kind: "user", text: "Fix the bug" },
        { id: "s", kind: "user", text: "Use merge instead", status: "steered" },
        { id: "i", kind: "notice", text: "Interrupted" },
        { id: "q", kind: "user", text: "Then run the tests", status: "queued" },
      ],
    });

  it("lets a queued message steer the turn or be removed, and marks steered ones", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      command === "chat_open" ? Promise.resolve(busyWithQueue()) : Promise.resolve(undefined)
    );
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    await screen.findByText("Queued");
    expect(screen.getByText("Steered")).toBeInTheDocument();
    expect(screen.getByText("Interrupted")).toBeInTheDocument();
    fireEvent.click(await screen.findByRole("button", { name: "Steer" }));
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_steer_queued", {
        taskId: "t1",
        agent: "claude",
        itemId: "q",
      })
    );
    fireEvent.click(screen.getByRole("button", { name: "Remove queued message" }));
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_unqueue", {
        taskId: "t1",
        agent: "claude",
        itemId: "q",
      })
    );
  });

  const openQueuedEdit = async (taskId: string, held = "Then run the tests") => {
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(busyWithQueue());
      if (command === "chat_hold_queued") return Promise.resolve(held);
      return Promise.resolve(undefined);
    });
    const view = render(<ChatPane taskId={taskId} agent="claude" folders={["/wt/a"]} />);
    const draft = screen.getByRole("textbox", { name: "Message Claude Code" });
    await waitFor(() => expect(draft).toHaveAttribute("contenteditable", "true"));
    await typeInto(draft, "Half a thought");
    fireEvent.click(await screen.findByRole("button", { name: "Edit queued message" }));
    const box = await screen.findByRole("textbox", { name: "Queued message" });
    await waitFor(() => expect(composerText(box)).toBe(held.split("\n\n<wtm_references>")[0]));
    expect(screen.getByText("Editing")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Edit queued message" })).toBeNull();
    return { view, box };
  };

  const released = (taskId: string, edit: unknown) =>
    waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_release_queued", {
        taskId,
        agent: "claude",
        itemId: "q",
        edit,
      })
    );

  it("edits a queued message in the composer and gives the draft back once saved", async () => {
    const { box } = await openQueuedEdit("edit-save");
    expect(mocks.invoke).toHaveBeenCalledWith("chat_hold_queued", {
      taskId: "edit-save",
      agent: "claude",
      itemId: "q",
    });
    await typeInto(box, "Then run the unit tests");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await released("edit-save", { text: "Then run the unit tests", steer: false });
    const draft = await screen.findByRole("textbox", { name: "Message Claude Code" });
    await waitFor(() => expect(composerText(draft)).toBe("Half a thought"));
    expect(screen.queryByText("Editing")).toBeNull();
  });

  it("edits a queued message's references without their context and keeps the context of those left", async () => {
    const issue = "[WOR-1 Fix](wtm://issue/WOR-1)";
    const chat = "[Plan](wtm://conversation/t2/c2?agent=codex)";
    const issueContext = `${issue} is Linear issue WOR-1: Fix.\n\`\`\`markdown\nSteps\n\n- one\n\`\`\``;
    const held = `Use ${issue} and ${chat}\n\n<wtm_references>\nThe wtm:// links above reference context from WorktreeManager.\n\n${issueContext}\n\n${chat} is a conversation.\n</wtm_references>`;
    const { box } = await openQueuedEdit("edit-references", held);
    await typeInto(box, `Use only ${issue}`);
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await released("edit-references", {
      text: `Use only ${issue}\n\n<wtm_references>\nThe wtm:// links above reference context from WorktreeManager.\n\n${issueContext}\n</wtm_references>`,
      steer: false,
    });
  });

  it("opens settings with ⌘S instead of saving a queued message being edited", async () => {
    const openSettings = vi.fn();
    function SettingsShortcut() {
      useShortcutActions({ "app.settings": { handler: openSettings } });
      return null;
    }
    render(<SettingsShortcut />);
    const { box } = await openQueuedEdit("edit-stash");
    act(() => box.focus());
    fireEvent.keyDown(box, { key: "s", metaKey: true });
    expect(openSettings).toHaveBeenCalledOnce();
    expect(composerText(box)).toBe("Then run the tests");
  });

  it("steers with the edited text of a queued message", async () => {
    const { box } = await openQueuedEdit("edit-steer");
    await typeInto(box, "Run the tests now");
    fireEvent.click(screen.getByRole("button", { name: "Steer" }));
    await released("edit-steer", { text: "Run the tests now", steer: true });
  });

  it("leaves a queued message unchanged when its edit is cancelled", async () => {
    const { box } = await openQueuedEdit("edit-cancel");
    await typeInto(box, "Never mind");
    fireEvent.keyDown(box, { key: "Escape" });
    await released("edit-cancel", {});
    expect(mocks.invoke).not.toHaveBeenCalledWith("chat_interrupt", expect.anything());
  });

  it("keeps editing when saving fails and shows why", async () => {
    const { box } = await openQueuedEdit("edit-fail");
    mocks.invoke.mockImplementation((command: string) =>
      command === "chat_release_queued"
        ? Promise.reject("That message is no longer queued")
        : Promise.resolve(undefined)
    );
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("That message is no longer queued");
    expect(composerText(box)).toBe("Then run the tests");
  });

  it("keeps a queued message held with its edit when the pane closes and reopens", async () => {
    const { view, box } = await openQueuedEdit("edit-close");
    await typeInto(box, "Then run the unit tests");
    view.unmount();
    render(<ChatPane taskId="edit-close" agent="claude" folders={["/wt/a"]} />);
    const reopened = await screen.findByRole("textbox", { name: "Queued message" });
    await waitFor(() => expect(composerText(reopened)).toBe("Then run the unit tests"));
    expect(mocks.invoke).not.toHaveBeenCalledWith("chat_release_queued", expect.anything());
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await released("edit-close", { text: "Then run the unit tests", steer: false });
    const draft = await screen.findByRole("textbox", { name: "Message Claude Code" });
    await waitFor(() => expect(composerText(draft)).toBe("Half a thought"));
  });

  it("only offers to remove queued messages when the agent cannot steer", async () => {
    mocks.catalog = AGENT_CATALOG.map((agent) => ({
      ...agent,
      capabilities: { ...agent.capabilities, steer: false },
    }));
    mocks.invoke.mockImplementation((command: string) =>
      command === "chat_open" ? Promise.resolve(busyWithQueue()) : Promise.resolve(undefined)
    );
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    await screen.findByRole("button", { name: "Remove queued message" });
    await waitFor(() => expect(screen.queryByRole("button", { name: "Steer" })).toBeNull());
  });
});
