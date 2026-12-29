// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { composerText, emit, mocks, snapshot, typeInto } from "../../test/chatPane";
import { ChatPane } from "./ChatPane";
import { resize } from "../../test/fakeObserveResize";
import { layOutScroller, placeAt, positionOf } from "../../test/fakeLayout";
import { saveToolVisibility } from "./toolVisibilityPreference";

describe("ChatPane conversation", () => {
  it.each([
    ["Rewind code to here", "code"],
    ["Fork conversation and rewind code", "both"],
  ])("previews and confirms files after selecting %s", async (label, action) => {
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open")
        return Promise.resolve(
          snapshot({
            items: [{ id: "u", kind: "user", text: "Fix the bug", checkpoint: "checkpoint" }],
          })
        );
      if (command === "chat_rewind_preview")
        return Promise.resolve({ token: "confirmation", files: ["/wt/a/x.ts"] });
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    fireEvent.click(await screen.findByRole("button", { name: "Rewind or fork" }));
    fireEvent.click(screen.getByRole("menuitem", { name: label }));
    await screen.findByRole("list", { name: "Files to restore" });
    expect(mocks.invoke.mock.calls.some(([command]) => command === "chat_history")).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Confirm restore" }));
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_history", {
        taskId: "t1",
        agent: "codex",
        generation: 3,
        itemId: "u",
        action,
        confirmation: "confirmation",
      })
    );
  });

  it("forks from a user message and attaches to the replacement conversation", async () => {
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    fireEvent.click(await screen.findByRole("button", { name: "Rewind or fork" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Fork conversation from here" }));
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_history", {
        taskId: "t1",
        agent: "codex",
        generation: 3,
        itemId: "u",
        action: "conversation",
        confirmation: undefined,
      })
    );
    await waitFor(() =>
      expect(mocks.invoke.mock.calls.filter(([command]) => command === "chat_open")).toHaveLength(2)
    );
    expect(mocks.invoke).toHaveBeenLastCalledWith(
      "chat_open",
      expect.objectContaining({ mode: "attach" })
    );
  });

  it("disables history actions while the agent works or waits for approval", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? snapshot({ status: { kind: "busy" } }) : undefined)
    );
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    expect(await screen.findByRole("button", { name: "Rewind or fork" })).toBeDisabled();
  });

  it("does not reattach the wrong task when a fork completes after switching tasks", async () => {
    let finishFork: () => void = () => undefined;
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(snapshot());
      if (command === "chat_history")
        return new Promise<void>((resolve) => {
          finishFork = resolve;
        });
      return Promise.resolve(undefined);
    });
    const view = render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    fireEvent.click(await screen.findByRole("button", { name: "Rewind or fork" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Fork conversation from here" }));
    view.rerender(<ChatPane taskId="t2" agent="claude" folders={["/wt/b"]} />);
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith(
        "chat_open",
        expect.objectContaining({ taskId: "t2" })
      )
    );
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    await act(async () => finishFork());
    expect(mocks.invoke.mock.calls.filter(([command]) => command === "chat_open")).toHaveLength(2);
  });

  it("restores the transcript and expands file diffs", async () => {
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a", "/wt/b"]} />);
    await screen.findByText("Fix the bug");
    expect(mocks.invoke).toHaveBeenCalledWith(
      "chat_open",
      expect.objectContaining({
        taskId: "t1",
        agent: "codex",
        folders: ["/wt/a", "/wt/b"],
        mode: "attach",
      })
    );
    expect(screen.getByText("care").tagName).toBe("STRONG");
    expect(screen.queryByRole("button", { name: /Edited 1 file/ })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Made 1 edit" }));
    fireEvent.click(screen.getByRole("button", { name: /Edited 1 file/ }));
    expect(screen.getByText("+added")).toHaveClass("text-success");
  });

  it("renders only the messages near the viewport and follows new ones at the bottom", async () => {
    const items = Array.from({ length: 120 }, (_, index) => ({
      id: `m${index}`,
      kind: "assistant",
      text: `Message ${index}`,
    }));
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? snapshot({ items }) : undefined)
    );
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    await screen.findByText("Message 119");
    expect(screen.getByText("Message 90")).toBeInTheDocument();
    expect(screen.queryByText("Message 89")).not.toBeInTheDocument();

    const scroller = screen.getByText("Message 119").closest(".chat-scroll") as HTMLElement;
    layOutScroller(scroller, 600, () => 120);
    resize();
    expect(screen.getByText("Message 110")).toBeInTheDocument();
    expect(screen.queryByText("Message 109")).not.toBeInTheDocument();
    expect(positionOf(scroller)).toBe(120 * 120 - 600);

    placeAt(scroller, 0);
    fireEvent.scroll(scroller);
    expect(screen.getByText("Message 0")).toBeInTheDocument();
    expect(screen.queryByText("Message 119")).not.toBeInTheDocument();

    emit(3, { type: "upsert", item: { id: "m120", kind: "assistant", text: "Message 120" } });
    expect(positionOf(scroller)).toBe(0);
    expect(screen.queryByText("Message 120")).not.toBeInTheDocument();

    placeAt(scroller, scroller.scrollHeight);
    fireEvent.scroll(scroller);
    emit(3, { type: "upsert", item: { id: "m121", kind: "assistant", text: "Message 121" } });
    expect(screen.getByText("Message 121")).toBeInTheDocument();
    expect(positionOf(scroller)).toBe(122 * 120 - 600);
  });

  it("loads earlier history at the top and keeps the first visible message in place", async () => {
    const message = (index: number) => ({
      id: `m${index}`,
      kind: "assistant",
      text: `Message ${index}`,
    });
    const range = (from: number, to: number) =>
      Array.from({ length: to - from }, (_, index) => message(from + index));
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({ sessionId: "s1", items: range(10, 30), earlier: 10 })
          : undefined
      )
    );
    const loads = () =>
      mocks.invoke.mock.calls.filter(([command]) => command === "chat_load_earlier");
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    await screen.findByText("Message 29");
    const scroller = screen.getByText("Message 29").closest(".chat-scroll") as HTMLElement;
    layOutScroller(scroller, 600, () => 120);
    resize();
    expect(screen.getByText("Loading earlier messages…")).toBeInTheDocument();
    expect(loads()).toEqual([]);

    placeAt(scroller, 0);
    fireEvent.scroll(scroller);
    expect(loads()).toEqual([["chat_load_earlier", { sessionId: "s1", generation: 3 }]]);

    emit(3, { type: "earlier", items: range(0, 10), earlier: 0 });
    expect(positionOf(scroller)).toBe(10 * 120);
    expect(screen.getByText("Message 10")).toBeInTheDocument();
    expect(screen.queryByText("Loading earlier messages…")).not.toBeInTheDocument();
    expect(loads()).toHaveLength(1);
  });

  it("keeps subagent steps inside their card instead of the main conversation", async () => {
    const items = [
      { id: "u1", kind: "user", text: "Investigate" },
      { id: "a1", kind: "agent", text: "", title: "Find the bug", status: "inProgress" },
      { id: "a2", kind: "agent", text: "", title: "Read the docs", status: "inProgress" },
      { id: "s1", kind: "assistant", text: "Sub reply one", parent: "a1" },
      { id: "s2", kind: "assistant", text: "Sub reply two", parent: "a2" },
      { id: "t1", kind: "command", text: "ls", parent: "a1" },
      { id: "m1", kind: "assistant", text: "Main reply" },
    ];
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open" ? snapshot({ status: { kind: "busy" }, items }) : undefined
      )
    );
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    await screen.findByText("Main reply");
    expect(screen.queryByText("Sub reply one")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Ran 1 command/ })).not.toBeInTheDocument();

    const first = screen.getByRole("region", { name: "Subagent: Find the bug" });
    fireEvent.click(within(first).getAllByRole("button")[0]);
    expect(within(first).getByText("Sub reply one")).toBeInTheDocument();
    expect(within(first).queryByText("Sub reply two")).not.toBeInTheDocument();
    expect(
      within(screen.getByRole("region", { name: "Subagent: Read the docs" })).getByText("1 step")
    ).toBeInTheDocument();
  });

  it("gathers reasoning and tools in one line that opens to every step", async () => {
    const items = [
      { id: "u", kind: "user", text: "Investigate" },
      {
        id: "r",
        kind: "reasoning",
        text: "Checking options",
        status: "completed",
        durationMs: 5000,
      },
      { id: "c", kind: "command", text: "ls", status: "completed" },
      { id: "t", kind: "tool", text: "Read file", status: "failed" },
      { id: "a", kind: "assistant", text: "Here is the answer" },
      { id: "live", kind: "reasoning", text: "", status: "inProgress" },
    ];
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open" ? snapshot({ status: { kind: "busy" }, items }) : undefined
      )
    );
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    await screen.findByText("Here is the answer");
    expect(screen.getByRole("button", { name: "Thinking…" })).toBeDisabled();
    expect(screen.queryByText("Codex is working…")).not.toBeInTheDocument();
    expect(screen.queryByText("Checking options")).not.toBeInTheDocument();
    expect(screen.queryByText("ls")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Thought for 5s" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Ran 1 command · Used 1 tool · 1 failed" }));
    fireEvent.click(screen.getByRole("button", { name: "Thought for 5s" }));
    expect(screen.getByText("Checking options")).toBeVisible();
    expect(screen.getByText("ls")).toBeVisible();
    expect(screen.getByText("Read file")).toBeVisible();
  });

  it("shows the message while the turn is prepared and restores it if sending fails", async () => {
    const sends: { resolve: () => void; reject: (e: string) => void }[] = [];
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(snapshot({ items: [] }));
      if (command === "chat_send")
        return new Promise<void>((resolve, reject) => sends.push({ resolve, reject }));
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    const box = await screen.findByRole("textbox", { name: "Message Codex" });
    typeInto(box, "Add tests");
    fireEvent.keyDown(box, { key: "Enter" });

    await waitFor(() => expect(sends).toHaveLength(1));
    expect(composerText(box)).toBe("");
    expect(screen.getByLabelText("Sending message")).toHaveTextContent("Add tests");
    expect(screen.getByRole("status")).toHaveTextContent("Preparing…");
    typeInto(box, "again");
    fireEvent.keyDown(box, { key: "Enter" });
    expect(sends).toHaveLength(1);

    emit(3, { type: "status", status: { kind: "busy" } });
    await act(async () => sends[0].resolve());
    expect(screen.queryByText("Preparing…")).toBeNull();
    expect(screen.getByText("Codex is working…")).toBeInTheDocument();
    expect(screen.getByLabelText("Sending message")).toBeInTheDocument();
    emit(3, { type: "upsert", item: { id: "u1", kind: "user", text: "Add tests" } });
    expect(screen.queryByLabelText("Sending message")).toBeNull();

    emit(3, { type: "status", status: { kind: "idle" } });
    typeInto(box, "");
    typeInto(box, "Fails");
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(sends).toHaveLength(2));
    await act(async () => sends[1].reject("Agent unavailable"));
    expect(composerText(box)).toBe("Fails");
    expect(screen.queryByLabelText("Sending message")).toBeNull();
    expect(screen.getByText("Agent unavailable")).toBeInTheDocument();
  });

  it("re-renders only the streamed row when a delta arrives", async () => {
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open")
        return Promise.resolve(
          snapshot({
            status: { kind: "busy" },
            items: [
              ...snapshot().items,
              { id: "q", kind: "user", text: "Queued note", status: "queued" },
            ],
          })
        );
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    await screen.findByText("Queued note");
    emit(3, { type: "upsert", item: { id: "b", kind: "assistant", text: "Work" } });
    mocks.markdownRenders.length = 0;

    emit(3, { type: "delta", id: "b", field: "text", delta: "ing" });

    expect(screen.getByText("Working")).toBeInTheDocument();
    expect(mocks.markdownRenders).toEqual(["Working"]);
  });

  it("sends on Enter, streams the reply and ignores a stale generation", async () => {
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    const box = await screen.findByRole("textbox", { name: "Message Claude Code" });
    typeInto(box, "Add tests");
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_send", {
        taskId: "t1",
        agent: "claude",
        text: "Add tests",
        images: [],
      })
    );
    await waitFor(() => expect(composerText(box)).toBe(""));

    emit(3, { type: "status", status: { kind: "busy" } });
    emit(3, { type: "upsert", item: { id: "b", kind: "assistant", text: "Work" } });
    emit(3, { type: "delta", id: "b", field: "text", delta: "ing" });
    emit(2, { type: "delta", id: "b", field: "text", delta: " STALE" });
    expect(screen.getByText("Working")).toBeInTheDocument();

    typeInto(box, "and add docs");
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_send", {
        taskId: "t1",
        agent: "claude",
        text: "and add docs",
        images: [],
      })
    );
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    expect(mocks.invoke).toHaveBeenCalledWith("chat_interrupt", { taskId: "t1", agent: "claude" });
  });

  it("detaches its own generation on unmount without closing the session", async () => {
    const view = render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    await screen.findByText("Fix the bug");
    view.unmount();
    expect(mocks.invoke).toHaveBeenCalledWith("chat_detach", {
      taskId: "t1",
      agent: "codex",
      generation: 3,
    });
    expect(mocks.invoke.mock.calls.some(([command]) => command === "chat_close")).toBe(false);
  });
});

describe("Find in conversation", () => {
  const message = (index: number) => ({
    id: `m${index}`,
    kind: "assistant",
    text: `Message ${index}`,
  });
  const range = (from: number, to: number) =>
    Array.from({ length: to - from }, (_, index) => message(from + index));
  const openFind = async () => {
    const composer = await screen.findByRole("textbox");
    act(() => composer.focus());
    fireEvent.keyDown(composer, { key: "f", metaKey: true });
    return screen.findByRole("textbox", { name: "Find in conversation" });
  };
  const status = () => within(screen.getByRole("search")).getByRole("status");

  beforeEach(() => {
    Object.defineProperty(Range.prototype, "getBoundingClientRect", {
      configurable: true,
      value(this: Range) {
        return this.startContainer
          .parentElement!.closest("[data-row-key]")!
          .getBoundingClientRect();
      },
    });
  });
  afterEach(() => {
    delete (Range.prototype as Partial<Range>).getBoundingClientRect;
  });

  it("counts matches from the newest one and moves through them with Enter", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({
              items: [
                { id: "u", kind: "user", text: "Fix the BUG" },
                { id: "c", kind: "command", text: "grep bug" },
                { id: "a", kind: "assistant", text: "The bug is fixed; no bug left" },
              ],
            })
          : undefined
      )
    );
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    const input = await openFind();
    expect(input).toHaveFocus();
    fireEvent.change(input, { target: { value: "bug" } });
    expect(status()).toHaveTextContent("3/3");
    fireEvent.keyDown(input, { key: "Enter", isComposing: true });
    expect(status()).toHaveTextContent("3/3");
    fireEvent.keyDown(input, { key: "Enter" });
    expect(status()).toHaveTextContent("2/3");
    fireEvent.keyDown(input, { key: "Enter", shiftKey: true });
    fireEvent.keyDown(input, { key: "Enter", shiftKey: true });
    expect(status()).toHaveTextContent("1/3");
    fireEvent.click(screen.getByRole("button", { name: "Previous match" }));
    expect(status()).toHaveTextContent("3/3");

    fireEvent.change(input, { target: { value: "missing" } });
    expect(status()).toHaveTextContent("No results");
    expect(screen.getByRole("button", { name: "Next match" })).toBeDisabled();

    fireEvent.keyDown(input, { key: "Escape" });
    expect(screen.queryByRole("search")).not.toBeInTheDocument();
    expect(screen.getByRole("textbox")).toHaveFocus();
  });

  it("focuses the open find bar again instead of searching the workspace", async () => {
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    const input = await openFind();
    fireEvent.change(input, { target: { value: "care" } });
    const composer = screen.getAllByRole("textbox").find((box) => box !== input)!;
    act(() => composer.focus());
    fireEvent.keyDown(composer, { key: "f", metaKey: true });
    expect(input).toHaveFocus();
    expect(input).toHaveValue("care");
  });

  it("highlights the rendered matches and the current one until the bar closes", async () => {
    const highlights = new Map<string, Range[]>();
    vi.stubGlobal("CSS", { highlights });
    vi.stubGlobal(
      "Highlight",
      class {
        constructor(...ranges: Range[]) {
          return ranges;
        }
      }
    );
    const texts = (name: string) => highlights.get(name)?.map((range) => range.toString());
    try {
      render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
      const input = await openFind();
      fireEvent.change(input, { target: { value: "the" } });
      expect(texts("chat-find")).toEqual(["the"]);
      expect(texts("chat-find-current")).toEqual(["the"]);
      fireEvent.change(input, { target: { value: "" } });
      expect(texts("chat-find")).toEqual([]);
      expect(highlights.has("chat-find-current")).toBe(false);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("highlights only the message text, not the titles and controls around it", async () => {
    const highlights = new Map<string, Range[]>();
    vi.stubGlobal("CSS", { highlights });
    vi.stubGlobal(
      "Highlight",
      class {
        constructor(...ranges: Range[]) {
          return ranges;
        }
      }
    );
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({
              items: [
                { id: "n", kind: "notice", title: "Bug report", text: "bug found" },
                { id: "e", kind: "error", text: "bug crashed" },
              ],
            })
          : undefined
      )
    );
    try {
      render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
      const input = await openFind();
      fireEvent.change(input, { target: { value: "bug" } });
      expect(status()).toHaveTextContent("2/2");
      const [current] = highlights.get("chat-find-current")!;
      expect(current.startContainer.textContent).toBe("bug crashed");
      expect(highlights.get("chat-find")?.map((range) => range.startContainer.textContent)).toEqual(
        ["bug found", "bug crashed"]
      );
      fireEvent.keyDown(input, { key: "Escape" });
      expect(highlights.get("chat-find")).toEqual([]);
      expect(highlights.has("chat-find-current")).toBe(false);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("loads the earlier history while searching", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({ sessionId: "s1", items: range(10, 20), earlier: 10 })
          : undefined
      )
    );
    const loads = () =>
      mocks.invoke.mock.calls.filter(([command]) => command === "chat_load_earlier");
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    const input = await openFind();
    expect(loads()).toEqual([]);
    fireEvent.change(input, { target: { value: "Message 1" } });
    expect(loads()).toHaveLength(1);
    expect(status()).toHaveTextContent("10/10…");

    emit(3, { type: "earlier", items: range(5, 10), earlier: 5 });
    expect(loads()).toHaveLength(2);
    emit(3, { type: "earlier", items: range(0, 5), earlier: 0 });
    expect(status()).toHaveTextContent("11/11");
    expect(loads()).toHaveLength(2);
  });

  it("scrolls to a match that is not rendered yet", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? snapshot({ items: range(0, 120) }) : undefined)
    );
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    await screen.findByText("Message 119");
    const scroller = screen.getByText("Message 119").closest(".chat-scroll") as HTMLElement;
    layOutScroller(scroller, 600, () => 120);
    resize();
    expect(screen.queryByText("Message 5")).not.toBeInTheDocument();

    const input = await openFind();
    fireEvent.change(input, { target: { value: "message 5" } });
    expect(status()).toHaveTextContent("11/11");
    expect(screen.getByText("Message 59")).toBeInTheDocument();
    expect(positionOf(scroller)).toBe(59 * 120);

    fireEvent.keyDown(input, { key: "Enter", shiftKey: true });
    expect(status()).toHaveTextContent("1/11");
    expect(screen.getByText("Message 5")).toBeInTheDocument();
  });
});

describe("Conversation minimap", () => {
  const turn = (index: number) => [
    { id: `u${index}`, kind: "user", text: `Prompt  ${index}\nin detail` },
    ...Array.from({ length: 8 }, (_, step) => ({
      id: `a${index}.${step}`,
      kind: "assistant",
      text: `Reply ${index}.${step}`,
    })),
  ];
  const conversation = (turns: number) =>
    Array.from({ length: turns }, (_, index) => turn(index)).flat();
  const openWith = (items: unknown[]) => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? snapshot({ items }) : undefined)
    );
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    return screen.findByRole("navigation", { name: "Conversation messages" });
  };
  const mark = (position: number) =>
    screen.getByRole("button", { name: `Jump to message ${position}` });

  it("stays hidden until the conversation has two messages", async () => {
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    await screen.findByText("care");
    expect(
      screen.queryByRole("navigation", { name: "Conversation messages" })
    ).not.toBeInTheDocument();
  });

  it("previews a message and its last reply on hover or focus", async () => {
    const nav = await openWith([...turn(0), { id: "u1", kind: "user", text: "Follow up" }]);
    fireEvent.mouseEnter(mark(1));
    const tooltip = screen.getByRole("tooltip");
    expect(tooltip).toHaveTextContent(/^Prompt 0 in detailReply 0\.7$/);
    expect(mark(1)).toHaveAttribute("aria-describedby", tooltip.id);
    fireEvent.mouseLeave(nav);
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();

    act(() => mark(2).focus());
    expect(screen.getByRole("tooltip")).toHaveTextContent(/^Follow up$/);
    expect(fireEvent.keyDown(mark(2), { key: "Escape" })).toBe(false);
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
    expect(fireEvent.keyDown(mark(2), { key: "Escape" })).toBe(true);

    act(() => mark(1).focus());
    expect(screen.getByRole("tooltip")).toBeInTheDocument();
    act(() => mark(1).blur());
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
  });

  it("moves between the marks with the arrow keys, Home and End", async () => {
    const nav = await openWith(conversation(4));
    expect(mark(4)).toHaveAttribute("aria-current", "location");
    expect(mark(4)).toHaveAttribute("tabindex", "0");
    expect(mark(1)).toHaveAttribute("tabindex", "-1");

    act(() => mark(4).focus());
    fireEvent.keyDown(mark(4), { key: "ArrowUp" });
    expect(mark(3)).toHaveFocus();
    fireEvent.keyDown(mark(3), { key: "Home" });
    fireEvent.keyDown(mark(1), { key: "ArrowUp" });
    expect(mark(1)).toHaveFocus();
    fireEvent.keyDown(mark(1), { key: "End" });
    fireEvent.keyDown(mark(4), { key: "ArrowDown" });
    fireEvent.keyDown(mark(4), { key: "a" });
    expect(mark(4)).toHaveFocus();

    act(() => mark(4).blur());
    fireEvent.keyDown(nav, { key: "ArrowUp" });
    expect(document.body).toHaveFocus();
  });

  it("jumps to a message that is not rendered and marks the message in view", async () => {
    const nav = await openWith(conversation(12));
    const scroller = nav.closest(".chat-scroll") as HTMLElement;
    layOutScroller(scroller, 600, () => 120);
    resize();
    expect(screen.queryByText("Prompt 2 in detail")).not.toBeInTheDocument();

    fireEvent.click(mark(3));
    expect(screen.getByText("Prompt 2 in detail")).toBeInTheDocument();
    expect(positionOf(scroller)).toBe(18 * 120 - 16);
    fireEvent.scroll(scroller);
    expect(mark(3)).toHaveAttribute("aria-current", "location");

    placeAt(scroller, scroller.scrollHeight);
    fireEvent.scroll(scroller);
    expect(screen.queryByText("Prompt 2 in detail")).not.toBeInTheDocument();
    expect(mark(12)).toHaveAttribute("aria-current", "location");
  });

  it("keeps the current find match mounted after a jump", async () => {
    Object.defineProperty(Range.prototype, "getBoundingClientRect", {
      configurable: true,
      value: () => ({ top: 0, bottom: 0 }),
    });
    try {
      const nav = await openWith(conversation(12));
      const scroller = nav.closest(".chat-scroll") as HTMLElement;
      layOutScroller(scroller, 600, () => 120);
      resize();
      const composer = screen.getByRole("textbox");
      act(() => composer.focus());
      fireEvent.keyDown(composer, { key: "f", metaKey: true });
      const input = await screen.findByRole("textbox", { name: "Find in conversation" });
      fireEvent.change(input, { target: { value: "Reply 1.3" } });
      expect(screen.getByText("Reply 1.3")).toBeInTheDocument();

      fireEvent.click(mark(12));
      fireEvent.scroll(scroller);
      expect(mark(12)).toHaveAttribute("aria-current", "location");
      expect(screen.getByText("Reply 1.3")).toBeInTheDocument();
    } finally {
      delete (Range.prototype as Partial<Range>).getBoundingClientRect;
    }
  });
});

describe("Tool calls in chat", () => {
  beforeEach(() => {
    Object.defineProperty(Range.prototype, "getBoundingClientRect", {
      configurable: true,
      value: () => ({ top: 0, bottom: 0 }),
    });
  });
  afterEach(() => {
    saveToolVisibility("all");
    delete (Range.prototype as Partial<Range>).getBoundingClientRect;
  });

  const openConversation = (status = "idle") => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({
              status: { kind: status },
              items: [
                { id: "u", kind: "user", text: "Fix the bug" },
                { id: "c", kind: "command", text: "grep bug", status: "completed" },
                { id: "n", kind: "assistant", text: "Looking for the bug" },
                { id: "e", kind: "error", text: "Network hiccup" },
                { id: "a", kind: "assistant", text: "The bug is fixed" },
              ],
            })
          : undefined
      )
    );
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
  };

  it("shows only prompts, final replies and errors in zen, for every chat", async () => {
    openConversation();
    await screen.findByText("Looking for the bug");
    expect(screen.getByRole("button", { name: /Ran 1 command/ })).toBeInTheDocument();

    act(() => void saveToolVisibility("zen"));

    expect(screen.queryByText("Looking for the bug")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Ran 1 command/ })).not.toBeInTheDocument();
    expect(screen.getByText("Fix the bug")).toBeInTheDocument();
    expect(screen.getByText("Network hiccup")).toBeInTheDocument();
    expect(screen.getByText("The bug is fixed")).toBeInTheDocument();
  });

  it("shows the in-between replies to find while the find bar is open in zen", async () => {
    saveToolVisibility("zen");
    openConversation();
    await screen.findByText("The bug is fixed");
    expect(screen.queryByText("Looking for the bug")).not.toBeInTheDocument();

    const composer = screen.getByRole("textbox");
    act(() => composer.focus());
    fireEvent.keyDown(composer, { key: "f", metaKey: true });
    const input = await screen.findByRole("textbox", { name: "Find in conversation" });
    fireEvent.change(input, { target: { value: "bug" } });

    expect(screen.getByText("Looking for the bug")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Ran 1 command/ })).not.toBeInTheDocument();
    expect(within(screen.getByRole("search")).getByRole("status")).toHaveTextContent("3/3");

    fireEvent.keyDown(input, { key: "Escape" });
    expect(screen.queryByText("Looking for the bug")).not.toBeInTheDocument();
  });

  const openWorking = (extra: object = {}) => {
    const items = [
      { id: "u", kind: "user", text: "Fix the bug" },
      { id: "r", kind: "reasoning", text: "Hmm", status: "completed", durationMs: 5000 },
      { id: "c", kind: "command", text: "run tests", status: "inProgress" },
    ];
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({ status: { kind: "busy" }, items, ...extra })
          : undefined
      )
    );
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
  };

  it("says the agent is working when the step it is on is hidden", async () => {
    openWorking();
    await screen.findByRole("button", { name: /Ran 1 command/ });
    expect(screen.queryByText("Codex is working…")).not.toBeInTheDocument();
    act(() => void saveToolVisibility("hideAll"));
    expect(screen.getByRole("button", { name: "Thought for 5s" })).toBeInTheDocument();
    expect(screen.getByText("Codex is working…")).toBeInTheDocument();
  });

  it("still says it is compacting below a running work line", async () => {
    openWorking({ compacting: true });
    expect(await screen.findByText("Codex is compacting the conversation…")).toBeInTheDocument();
  });

  it("keeps a running call visible while hiding successful ones", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({
              status: { kind: "busy" },
              items: [
                { id: "u", kind: "user", text: "Fix the bug" },
                { id: "c", kind: "command", text: "grep bug", status: "completed" },
                { id: "t", kind: "command", text: "run tests", status: "inProgress" },
              ],
            })
          : undefined
      )
    );
    saveToolVisibility("hideSuccessful");
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    const group = await screen.findByRole("button", { name: /Ran 1 command/ });
    fireEvent.click(group);
    expect(screen.getByRole("button", { name: /^run tests/ })).toBeInTheDocument();
    expect(screen.queryByText("grep bug")).not.toBeInTheDocument();
  });
});
