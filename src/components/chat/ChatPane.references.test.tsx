// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { chips, composerText, emit, mocks, snapshot, typeInto } from "../../test/chatPane";
import { ChatPane } from "./ChatPane";
import { describeAgent } from "../../services/agents";
import { QuoteTarget, scriptQuote } from "./chatQuotes";
import { resize } from "../../test/fakeObserveResize";
import { layOutScroller, positionOf } from "../../test/fakeLayout";
import { saveToolVisibility } from "./toolVisibilityPreference";
import { LinearContext } from "../../contexts/useLinear";
import { WorkspaceTasksContext } from "../../contexts/useWorkspaceTasks";
import { TaskConversationsContext } from "./taskConversationContext";
import { Task } from "../../types";
import { LinearService } from "../../services/linear";

describe("File references", () => {
  it("completes @ mentions from the task repositories", async () => {
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(snapshot());
      if (command === "chat_file_search")
        return Promise.resolve([{ path: "src/chat/ChatPane.tsx", name: "ChatPane.tsx" }]);
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a", "/wt/b"]} />);
    const box = await screen.findByRole("textbox", { name: "Message Codex" });
    typeInto(box, "look at @chatp");
    const option = await screen.findByRole("option", { name: /ChatPane.tsx/ });
    expect(mocks.invoke).toHaveBeenCalledWith("chat_file_search", {
      folders: ["/wt/a", "/wt/b"],
      query: "chatp",
    });
    fireEvent.mouseDown(option);
    expect(composerText(box)).toBe("look at @src/chat/ChatPane.tsx ");
  });
});

describe("Quotes", () => {
  const reply = "First paragraph of the plan.\n\nSecond paragraph with details.";
  const items = [
    { id: "u", kind: "user", text: "Plan the fix" },
    { id: "a", kind: "assistant", text: reply },
  ];
  const selectText = (node: Node, from: number, to: number) =>
    act(() => {
      const range = document.createRange();
      range.setStart(node, from);
      range.setEnd(node, to);
      const selection = document.getSelection()!;
      selection.removeAllRanges();
      selection.addRange(range);
      document.dispatchEvent(new Event("selectionchange"));
    });
  const textNode = (text: string) => screen.getByText(text).firstChild!;
  const quoteButton = () => screen.queryByRole("button", { name: "Quote in composer" });
  const readyComposer = async () => {
    const box = await screen.findByRole("textbox", { name: "Message Claude Code" });
    await waitFor(() => expect(box).not.toHaveAttribute("aria-disabled"));
    return box;
  };
  const quoteFrom = async (text: string, from: number, to: number) => {
    selectText(textNode(text), from, to);
    fireEvent.click(quoteButton()!);
  };
  const sentText = () =>
    (
      mocks.invoke.mock.calls.find(([command]) => command === "chat_send")?.[1] as
        | { text: string }
        | undefined
    )?.text;

  let rangeTop = 100;
  beforeEach(() => {
    rangeTop = 100;
    Object.defineProperty(Range.prototype, "getBoundingClientRect", {
      configurable: true,
      value: () => ({ top: rangeTop, bottom: rangeTop + 20, left: 40, width: 100 }) as DOMRect,
    });
    Object.defineProperty(Range.prototype, "getClientRects", {
      configurable: true,
      value: () => [],
    });
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
      this: HTMLElement
    ) {
      return this.classList.contains("chat-scroll")
        ? ({ top: 0, bottom: 600 } as DOMRect)
        : new DOMRect();
    });
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? snapshot({ items }) : undefined)
    );
  });
  afterEach(() => {
    document.getSelection()?.removeAllRanges();
    delete (Range.prototype as Partial<Range>).getBoundingClientRect;
    delete (Range.prototype as Partial<Range>).getClientRects;
  });

  it("quotes text selected in a reply and sends it before the comment", async () => {
    render(<ChatPane taskId="quote-1" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    expect(quoteButton()).not.toBeInTheDocument();

    selectText(textNode("First paragraph of the plan."), 0, 15);
    expect(quoteButton()).toHaveStyle({ top: "68px", left: "90px" });
    expect(fireEvent.mouseDown(quoteButton()!)).toBe(false);
    fireEvent.click(quoteButton()!);
    expect(quoteButton()).not.toBeInTheDocument();
    expect(document.getSelection()!.isCollapsed).toBe(true);
    const chips = screen.getByRole("list", { name: "Quotes" });
    expect(chips).toHaveTextContent("First paragraph");
    await waitFor(() => expect(box).toHaveFocus());

    await typeInto(box, "Why this order?");
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(sentText()).toBe("From your earlier reply:\n> First paragraph\n\nWhy this order?")
    );
    expect(screen.queryByRole("list", { name: "Quotes" })).not.toBeInTheDocument();
  });

  it("offers quoting only for the agent's replies", async () => {
    render(<ChatPane taskId="quote-2" agent="claude" folders={["/wt/a"]} />);
    await readyComposer();
    selectText(textNode("Plan the fix"), 0, 4);
    expect(quoteButton()).not.toBeInTheDocument();
    selectText(textNode("First paragraph of the plan."), 5, 5);
    expect(quoteButton()).not.toBeInTheDocument();
  });

  it("places the button below a selection at the top of the window", async () => {
    rangeTop = 10;
    render(<ChatPane taskId="quote-3" agent="claude" folders={["/wt/a"]} />);
    await readyComposer();
    selectText(textNode("First paragraph of the plan."), 0, 5);
    expect(quoteButton()).toHaveStyle({ top: "30px" });
    rangeTop = 200;
    act(() => {
      screen.getByText("Plan the fix").closest(".chat-scroll")!.dispatchEvent(new Event("scroll"));
    });
    expect(quoteButton()).toHaveStyle({ top: "168px" });
    rangeTop = 700;
    act(() => {
      screen.getByText("Plan the fix").closest(".chat-scroll")!.dispatchEvent(new Event("scroll"));
    });
    expect(quoteButton()).not.toBeInTheDocument();
  });

  it("attributes a reply carried from another agent to that agent", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({ items: [{ id: "c", kind: "assistant", text: "Old plan", origin: "codex" }] })
          : undefined
      )
    );
    render(<ChatPane taskId="quote-8" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    await quoteFrom("Old plan", 0, 8);
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(sentText()).toBe(`From the earlier ${describeAgent("codex").label} reply:\n> Old plan`)
    );
  });

  it("offers quoting only while the composer can take quotes", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open" ? snapshot({ items, status: { kind: "starting" } }) : undefined
      )
    );
    render(<ChatPane taskId="quote-9" agent="claude" folders={["/wt/a"]} />);
    await screen.findByText("Plan the fix");
    selectText(textNode("First paragraph of the plan."), 0, 5);
    expect(quoteButton()).not.toBeInTheDocument();
  });

  it("sends a quote without a comment and removes quotes on request", async () => {
    render(<ChatPane taskId="quote-4" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    await quoteFrom("First paragraph of the plan.", 0, 5);
    await quoteFrom("Second paragraph with details.", 0, 6);
    const remove = screen.getByRole("button", { name: "Remove quote “First”" });
    expect(fireEvent.mouseDown(remove)).toBe(false);
    fireEvent.click(remove);
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(sentText()).toBe("From your earlier reply:\n> Second"));
  });

  it("saves quotes with the draft for later and restores them", async () => {
    render(<ChatPane taskId="quote-stash" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    await quoteFrom("First paragraph of the plan.", 0, 5);
    fireEvent.keyDown(box, { key: "s", metaKey: true });
    await waitFor(() =>
      expect(screen.queryByRole("list", { name: "Quotes" })).not.toBeInTheDocument()
    );
    fireEvent.keyDown(box, { key: "s", metaKey: true });
    expect(await screen.findByRole("list", { name: "Quotes" })).toHaveTextContent("First");
  });

  it("restores the quotes when sending fails", async () => {
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(snapshot({ items }));
      if (command === "chat_send") return Promise.reject("agent is gone");
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="quote-5" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    await quoteFrom("First paragraph of the plan.", 0, 5);
    fireEvent.keyDown(box, { key: "Enter" });
    expect(await screen.findByRole("alert")).toHaveTextContent("agent is gone");
    expect(screen.getByRole("list", { name: "Quotes" })).toHaveTextContent("First");
  });

  it("scrolls back to the quoted text and highlights it briefly", async () => {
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
    const message = (index: number) => ({
      id: `m${index}`,
      kind: "assistant",
      text: `Message ${index}`,
    });
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({ items: Array.from({ length: 120 }, (_, index) => message(index)) })
          : undefined
      )
    );
    Object.defineProperty(Range.prototype, "getBoundingClientRect", {
      configurable: true,
      value(this: Range) {
        return this.startContainer
          .parentElement!.closest("[data-row-key]")!
          .getBoundingClientRect();
      },
    });
    try {
      render(<ChatPane taskId="quote-6" agent="claude" folders={["/wt/a"]} />);
      await readyComposer();
      const scroller = screen.getByText("Message 119").closest(".chat-scroll") as HTMLElement;
      selectText(textNode("Message 95"), 0, 10);
      fireEvent.click(quoteButton()!);
      act(() => void document.dispatchEvent(new Event("selectionchange")));
      layOutScroller(scroller, 600, () => 120);
      resize();
      expect(within(scroller).queryByText("Message 95")).not.toBeInTheDocument();

      vi.useFakeTimers();
      fireEvent.click(
        screen.getByRole("button", { name: "Show “Message 95” in the conversation" })
      );
      expect(within(scroller).getByText("Message 95")).toBeInTheDocument();
      expect(positionOf(scroller)).toBe(95 * 120);
      expect(highlights.get("chat-quote")?.map((range) => range.toString())).toEqual([
        "Message 95",
      ]);
      act(() => void vi.advanceTimersByTime(2000));
      expect(highlights.has("chat-quote")).toBe(false);
    } finally {
      vi.useRealTimers();
      vi.unstubAllGlobals();
    }
  });

  it("disables a quote whose reply left the conversation", async () => {
    render(<ChatPane taskId="quote-7" agent="claude" folders={["/wt/a"]} />);
    await readyComposer();
    await quoteFrom("First paragraph of the plan.", 0, 5);
    const show = screen.getByRole("button", { name: "Show “First” in the conversation" });
    expect(show).toBeEnabled();
    expect(fireEvent.mouseDown(show)).toBe(false);
    emit(3, { type: "remove", id: "a" });
    expect(show).toBeDisabled();
    expect(show.title).toBe("The quoted text is no longer in the conversation");
  });

  function serveItems(chatItems: unknown[]) {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? snapshot({ items: chatItems }) : undefined)
    );
  }

  it("quotes the output of a command the user ran, naming the command", async () => {
    serveItems([{ id: "s", kind: "shell", text: "make test", detail: "error: boom", exitCode: 1 }]);
    render(<ChatPane taskId="quote-10" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    await quoteFrom("error: boom", 0, 11);
    expect(screen.getByRole("list", { name: "Quotes" })).toHaveTextContent(
      "make test · error: boom"
    );
    expect(
      screen.getByRole("button", { name: "Show “error: boom” in the conversation" })
    ).toBeEnabled();
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(sentText()).toBe("From the output of `make test`:\n```\nerror: boom\n```")
    );
  });

  it("quotes the output of the agent's command from its work group", async () => {
    saveToolVisibility("all");
    serveItems([
      { id: "u", kind: "user", text: "Run the tests" },
      {
        id: "c",
        kind: "command",
        text: "",
        title: "cargo test",
        detail: "test result: FAILED",
        status: "failed",
      },
    ]);
    render(<ChatPane taskId="quote-11" agent="claude" folders={["/wt/a"]} />);
    const box = await readyComposer();
    fireEvent.click(screen.getByRole("button", { name: /Ran 1 command/ }));
    fireEvent.click(screen.getByRole("button", { name: /cargo test/ }));
    await quoteFrom("test result: FAILED", 13, 19);
    expect(screen.getByRole("button", { name: "Show “FAILED” in the conversation" })).toBeEnabled();
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(sentText()).toBe("From the output of `cargo test`:\n```\nFAILED\n```")
    );
  });

  it("offers its composer to quotes from outside the conversation while it is open", async () => {
    let take: QuoteTarget | null = null;
    const onQuoteTarget = vi.fn((target: QuoteTarget | null) => {
      take = target;
    });
    const view = render(
      <ChatPane
        taskId="quote-12"
        agent="claude"
        folders={["/wt/a"]}
        onQuoteTarget={onQuoteTarget}
      />
    );
    const box = await readyComposer();
    act(() => take!(scriptQuote("missing token", "api setup")));
    const chips = screen.getByRole("list", { name: "Quotes" });
    expect(chips).toHaveTextContent("api setup · missing token");
    expect(within(chips).queryByRole("button", { name: /^Show/ })).not.toBeInTheDocument();
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(sentText()).toBe("From the output of the api setup script:\n```\nmissing token\n```")
    );
    view.unmount();
    expect(take).toBeNull();
  });
});

describe("Linear issue references", () => {
  const loginIssue = {
    id: "i1",
    identifier: "WOR-1",
    title: "Fix the login",
    branchName: "wor-1-fix-the-login",
    description: "Users get logged out.",
    stateName: "Todo",
    priority: 2,
    updatedAt: "2026-12-01T00:00:00Z",
  };
  const searchedIssue = { ...loginIssue, id: "i2", identifier: "WOR-2", title: "Log rotation" };
  const fakeLinear = (fetchSuggestedIssues: (query?: string) => Promise<unknown>) =>
    ({ fetchSuggestedIssues: vi.fn(fetchSuggestedIssues) }) as unknown as LinearService;
  const renderWithLinear = (linear: LinearService | null, taskId: string) =>
    render(
      <LinearContext.Provider value={linear}>
        <ChatPane taskId={taskId} agent="claude" folders={["/wt/a"]} />
      </LinearContext.Provider>
    );
  const readyComposer = async () => {
    const box = await screen.findByRole("textbox", { name: "Message Claude Code" });
    await waitFor(() => expect(box).not.toHaveAttribute("aria-disabled"));
    return box;
  };
  const sentText = () =>
    (
      mocks.invoke.mock.calls.find(([command]) => command === "chat_send")?.[1] as
        | { text: string }
        | undefined
    )?.text;
  const referenced = async (identifier: string) => {
    const box = screen.getByRole("textbox", { name: "Message Claude Code" });
    await waitFor(() => expect(chips(box).join(" ")).toContain(identifier));
    await act(() => new Promise((resolve) => requestAnimationFrame(resolve)));
  };

  it("references a picked issue inline and sends its content after the message", async () => {
    const linear = fakeLinear((query) => Promise.resolve(query ? [searchedIssue] : [loginIssue]));
    renderWithLinear(linear, "issues-1");
    const box = await readyComposer();
    expect(box).toHaveAttribute("aria-placeholder", expect.stringContaining("# for Linear issues"));

    await typeInto(box, "look at #log");
    expect(await screen.findByRole("option", { name: /WOR-2/ })).toBeInTheDocument();
    expect(linear.fetchSuggestedIssues).toHaveBeenCalledWith("log");
    fireEvent.mouseDown(screen.getByRole("option", { name: /WOR-1/ }));

    expect(composerText(box)).toBe("look at [WOR-1 Fix the login](wtm://issue/WOR-1) ");
    await waitFor(() => expect(chips(box)).toEqual(["WOR-1 Fix the login"]));
    await typeInto(box, `${composerText(box)}— why does this happen?`);
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(sentText()).toBe(
        [
          "look at [WOR-1 Fix the login](wtm://issue/WOR-1) — why does this happen?",
          "",
          "<wtm_references>",
          "The wtm:// links above reference context from WorktreeManager.",
          "",
          "[WOR-1 Fix the login](wtm://issue/WOR-1) is Linear issue WOR-1: Fix the login (status: Todo).",
          "```markdown",
          "Users get logged out.",
          "```",
          "</wtm_references>",
        ].join("\n")
      )
    );
    await waitFor(() => expect(chips(box)).toEqual([]));
  });

  it("sends a reference alone and drops the context of a removed one", async () => {
    renderWithLinear(
      fakeLinear(() => Promise.resolve([loginIssue, searchedIssue])),
      "issues-2"
    );
    const box = await readyComposer();
    for (const identifier of ["WOR-1", "WOR-2"]) {
      await typeInto(box, `${composerText(box)}#`);
      fireEvent.mouseDown(await screen.findByRole("option", { name: new RegExp(identifier) }));
      await referenced(identifier);
    }
    await typeInto(box, composerText(box).replace("[WOR-1 Fix the login](wtm://issue/WOR-1) ", ""));
    await waitFor(() => expect(chips(box)).toEqual(["WOR-2 Log rotation"]));
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(sentText()).toMatch(/is Linear issue WOR-2: Log rotation/));
    expect(sentText()).not.toContain("WOR-1");
  });

  it("sends a # in prose on Enter instead of picking an issue", async () => {
    renderWithLinear(
      fakeLinear(() => Promise.resolve([{ ...loginIssue, title: "PR 42" }])),
      "issues-6"
    );
    const box = await readyComposer();
    await typeInto(box, "fix the regression from PR #42");
    const option = await screen.findByRole("option", { name: /WOR-1/ });
    expect(option).toHaveAttribute("aria-selected", "false");
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(sentText()).toBe("fix the regression from PR #42"));
  });

  it("picks an issue on Enter when typing its identifier or after browsing", async () => {
    renderWithLinear(
      fakeLinear(() => Promise.resolve([loginIssue, searchedIssue])),
      "issues-7"
    );
    const box = await readyComposer();
    await typeInto(box, "#wor-2");
    await screen.findByRole("option", { name: /WOR-2/ });
    fireEvent.keyDown(box, { key: "Enter" });
    await referenced("WOR-2");
    await typeInto(box, `${composerText(box)}#`);
    await screen.findByRole("option", { name: /WOR-1/ });
    fireEvent.keyDown(box, { key: "ArrowDown" });
    fireEvent.keyDown(box, { key: "ArrowUp" });
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(chips(box)).toEqual(["WOR-2 Log rotation", "WOR-1 Fix the login"]));
    expect(sentText()).toBeUndefined();
  });

  it("saves referenced issues with the draft and restores them", async () => {
    renderWithLinear(
      fakeLinear(() => Promise.resolve([loginIssue])),
      "issues-8"
    );
    const box = await readyComposer();
    await typeInto(box, "#");
    fireEvent.mouseDown(await screen.findByRole("option", { name: /WOR-1/ }));
    await referenced("WOR-1");
    fireEvent.keyDown(box, { key: "s", metaKey: true });
    await waitFor(() => expect(chips(box)).toEqual([]));
    expect(
      screen.getByRole("button", { name: "Restore a saved draft: 1 saved draft" })
    ).toBeInTheDocument();
    fireEvent.keyDown(box, { key: "s", metaKey: true });
    await referenced("WOR-1");
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(sentText()).toContain("Users get logged out."));
  });

  it("tells when Linear can't load the issues", async () => {
    renderWithLinear(
      fakeLinear(() => Promise.reject(new Error("offline"))),
      "issues-3"
    );
    const box = await readyComposer();
    await typeInto(box, "#");
    expect(await screen.findByText("Couldn't load issues from Linear")).toBeInTheDocument();
  });

  it("tells when searching Linear fails", async () => {
    renderWithLinear(
      fakeLinear((query) => (query ? Promise.reject(new Error("offline")) : Promise.resolve([]))),
      "issues-5"
    );
    const box = await readyComposer();
    await typeInto(box, "#login");
    expect(await screen.findByText("Couldn't load issues from Linear")).toBeInTheDocument();
  });

  it("leaves # as text without a Linear connection", async () => {
    renderWithLinear(null, "issues-4");
    const box = await readyComposer();
    expect(box).not.toHaveAttribute(
      "aria-placeholder",
      expect.stringContaining("# for Linear issues")
    );
    await typeInto(box, "#wor");
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
  });
});

describe("references to other tasks' conversations", () => {
  const task = (id: string, overrides: Partial<Task> = {}): Task => ({
    id,
    workspaceId: "w1",
    branchName: `${id}-branch`,
    members: [
      { repoId: "r1", repoName: "api", localPath: "/repos/api", path: `/wt/${id}`, branchName: id },
    ],
    createdAt: "2026-12-01T00:00:00Z",
    ...overrides,
  });
  const schema = task("t-schema", {
    linearIssueIdentifier: "WOR-7",
    linearIssueTitle: "Decide the schema",
    agent: "codex",
    lastActiveAt: "2026-12-10T00:00:00Z",
  });
  const docs = task("t-docs", { lastActiveAt: "2026-12-12T00:00:00Z" });
  const renderWithTasks = (tasks: Task[], taskId: string) =>
    render(
      <WorkspaceTasksContext.Provider
        value={{ tasks: [task(taskId), ...tasks], linearOrgUrlKey: null }}
      >
        <ChatPane taskId={taskId} agent="claude" folders={["/wt/a"]} />
      </WorkspaceTasksContext.Provider>
    );
  const withTabs = (tabsByTask: Record<string, unknown>) =>
    mocks.invoke.mockImplementation((command: string, args?: { taskId?: string }) => {
      if (command === "chat_open") return Promise.resolve(snapshot());
      if (command === "chat_tabs") {
        const tabs = tabsByTask[args!.taskId!];
        return tabs instanceof Error ? Promise.reject(tabs) : Promise.resolve(tabs ?? []);
      }
      if (command === "chat_sessions")
        return Promise.resolve(
          args!.taskId === "t-schema"
            ? {
                sessions: [{ id: "c2", title: "Pick indexes" }],
                canRename: true,
                canArchive: false,
              }
            : { sessions: [], canRename: false, canArchive: false }
        );
      return Promise.resolve(undefined);
    });
  const readyComposer = async () => {
    const box = await screen.findByRole("textbox", { name: "Message Claude Code" });
    await waitFor(() => expect(box).not.toHaveAttribute("aria-disabled"));
    return box;
  };
  const sentText = () =>
    (
      mocks.invoke.mock.calls.find(([command]) => command === "chat_send")?.[1] as
        | { text: string }
        | undefined
    )?.text;

  it("references a picked conversation and tells the agent how to read it", async () => {
    withTabs({
      "t-schema": [
        { id: "main", agent: "codex", conversationId: "c1" },
        { id: "a1", agent: "claude", conversationId: "c2" },
        { id: "a2", agent: "claude", conversationId: null },
      ],
      "t-docs": [{ id: "main", agent: "claude", conversationId: "c3" }],
    });
    renderWithTasks([schema, docs], "t-current-1");
    const box = await readyComposer();
    expect(box).toHaveAttribute(
      "aria-placeholder",
      expect.stringContaining("& for other tasks' conversations")
    );

    await typeInto(box, "as decided in &");
    await waitFor(() => expect(screen.getAllByRole("option")).toHaveLength(3));
    expect(screen.getAllByRole("option").map((option) => option.textContent)).toEqual([
      expect.stringContaining("t-docs-branch"),
      expect.stringContaining("chat 1 · Decide the schema · Codex"),
      expect.stringContaining("Pick indexes · Decide the schema · Claude Code"),
    ]);
    expect(mocks.invoke).not.toHaveBeenCalledWith(
      "chat_tabs",
      expect.objectContaining({ taskId: "t-current-1" })
    );
    expect(mocks.invoke).toHaveBeenCalledWith("chat_tabs", {
      taskId: "t-schema",
      mainAgent: "codex",
      folders: ["/wt/t-schema"],
    });

    await typeInto(box, "as decided in &wor-7");
    await waitFor(() => expect(screen.getAllByRole("option")).toHaveLength(2));
    fireEvent.keyDown(box, { key: "ArrowDown" });
    fireEvent.keyDown(box, { key: "Enter" });
    const picked = "[Pick indexes](wtm://conversation/t-schema/c2?agent=claude)";
    expect(composerText(box)).toBe(`as decided in ${picked} `);
    await waitFor(() => expect(chips(box)).toEqual(["Pick indexes"]));
    await act(() => new Promise((resolve) => requestAnimationFrame(resolve)));
    await typeInto(box, `${composerText(box)}and &wor-7`);
    await waitFor(() => expect(screen.getAllByRole("option")).toHaveLength(2));
    fireEvent.keyDown(box, { key: "Enter" });
    const main = "[WOR-7 Decide the schema](wtm://conversation/t-schema/c1?agent=codex)";
    expect(composerText(box)).toBe(`as decided in ${picked} and ${main} `);
    await waitFor(() => expect(chips(box)).toEqual(["Pick indexes", "WOR-7 Decide the schema"]));
    await act(() => new Promise((resolve) => requestAnimationFrame(resolve)));

    await typeInto(box, `${composerText(box)}— do it`);
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(sentText()).toBe(
        [
          `as decided in ${picked} and ${main} — do it`,
          "",
          "<wtm_references>",
          "The wtm:// links above reference context from WorktreeManager.",
          "",
          `${picked} is a conversation with Claude Code in task WOR-7: Decide the schema. Read it if you need it with \`wtm task conversation t-schema c2 --agent claude\`.`,
          "",
          `${main} is a conversation with Codex in task WOR-7: Decide the schema. Read it if you need it with \`wtm task conversation t-schema c1 --agent codex\`.`,
          "</wtm_references>",
        ].join("\n")
      )
    );
  });

  it("names a task without a Linear issue by its branch and lists unreadable tabs as none", async () => {
    withTabs({
      "t-docs": [{ id: "main", agent: "claude", conversationId: "c3" }],
      "t-schema": new Error("gone"),
    });
    renderWithTasks([schema, docs], "t-current-2");
    const box = await readyComposer();
    await typeInto(box, "&");
    await waitFor(() => expect(screen.getAllByRole("option")).toHaveLength(1));
    fireEvent.mouseDown(screen.getByRole("option", { name: /t-docs-branch/ }));
    await waitFor(() => expect(chips(box)).toEqual(["t-docs-branch"]));
    await act(() => new Promise((resolve) => requestAnimationFrame(resolve)));
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(sentText()).toContain(
        "is a conversation with Claude Code in task t-docs-branch. Read it if you need it with `wtm task conversation t-docs c3 --agent claude`."
      )
    );
  });

  it("shows sent references as chips and hides their context", async () => {
    const link = "[Pick indexes](wtm://conversation/t-schema/c2)";
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({
              items: [
                {
                  id: "u1",
                  kind: "user",
                  text: `As in ${link}\n\n<wtm_references>\n${link} is a conversation.\n</wtm_references>`,
                },
              ],
            })
          : undefined
      )
    );
    render(<ChatPane taskId="t-bubble" agent="claude" folders={["/wt/a"]} />);
    const chip = await screen.findByTitle("Conversation in another task");
    expect(chip).toHaveTextContent("Pick indexes");
    expect(chip.closest("a")).toBeNull();
    expect(screen.queryByText(/is a conversation/)).not.toBeInTheDocument();
  });

  it("picks the highlighted conversation on Enter after a bare &", async () => {
    withTabs({ "t-docs": [{ id: "main", agent: "claude", conversationId: "c3" }] });
    renderWithTasks([docs], "t-current-5");
    const box = await readyComposer();
    await typeInto(box, "&");
    const option = await screen.findByRole("option", { name: /t-docs-branch/ });
    expect(option).toHaveAttribute("aria-selected", "true");
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(chips(box)).toEqual(["t-docs-branch"]));
    expect(sentText()).toBeUndefined();
  });

  it("opens a referenced conversation from its chip in the composer and the chat", async () => {
    const link = "[Pick indexes](wtm://conversation/t-schema/c2?agent=codex)";
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({ items: [{ id: "u1", kind: "user", text: `As in ${link}` }] })
          : undefined
      )
    );
    const open = vi.fn(() => true);
    render(
      <TaskConversationsContext.Provider value={{ label: () => "WOR-7", open }}>
        <ChatPane taskId="t-open" agent="claude" folders={["/wt/a"]} />
      </TaskConversationsContext.Provider>
    );
    const box = await readyComposer();
    await typeInto(box, `Also ${link}`);
    const buttons = await screen.findAllByRole("button", { name: "Pick indexes" });
    expect(buttons).toHaveLength(2);
    for (const button of buttons) fireEvent.click(button);
    expect(open).toHaveBeenCalledTimes(2);
    expect(open).toHaveBeenCalledWith({ taskId: "t-schema", conversationId: "c2", agent: "codex" });
    expect(composerText(box)).toBe(`Also ${link}`);
  });

  it("opens a referenced issue in the workspace's Linear from its chip", async () => {
    const link = "[WOR-1 Fix the login](wtm://issue/WOR-1)";
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({ items: [{ id: "u1", kind: "user", text: `See ${link}` }] })
          : undefined
      )
    );
    mocks.openUrl.mockReset().mockRejectedValueOnce(new Error("no browser"));
    render(
      <WorkspaceTasksContext.Provider value={{ tasks: [], linearOrgUrlKey: "acme" }}>
        <ChatPane taskId="t-issue-open" agent="claude" folders={["/wt/a"]} />
      </WorkspaceTasksContext.Provider>
    );
    const chip = await screen.findByRole("button", { name: "WOR-1 Fix the login" });
    expect(chip.querySelector(".agent-logo-linear")).toBeInTheDocument();
    fireEvent.click(chip);
    expect(mocks.openUrl).toHaveBeenCalledWith("https://linear.app/acme/issue/WOR-1");
    await waitFor(() => expect(chip).toHaveAttribute("title", "Could not open Linear"));
    mocks.openUrl.mockResolvedValueOnce(undefined);
    fireEvent.click(chip);
    await waitFor(() => expect(chip).toHaveAttribute("title", "Open in Linear"));
  });

  it("sends a command or a shell line with a reference as a message, with its context", async () => {
    renderWithTasks([], "t-current-6");
    const box = await readyComposer();
    await typeInto(box, "!ls [Plan](wtm://conversation/t2/c2?agent=codex)");
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(sentText()).toContain("<wtm_references>"));
    expect(mocks.invoke).not.toHaveBeenCalledWith("chat_shell", expect.anything());
  });

  it("sends a & in prose on Enter and says when nothing matches", async () => {
    withTabs({});
    renderWithTasks([docs], "t-current-3");
    const box = await readyComposer();
    await typeInto(box, "&nothing");
    expect(await screen.findByText("No matching conversations")).toBeInTheDocument();
    await typeInto(box, "run lint &");
    expect(await screen.findByText("No matching conversations")).toBeInTheDocument();
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(sentText()).toBe("run lint &"));
  });

  it("leaves & as text when the workspace has no other task", async () => {
    renderWithTasks([], "t-current-4");
    const box = await readyComposer();
    expect(box).not.toHaveAttribute(
      "aria-placeholder",
      expect.stringContaining("& for other tasks' conversations")
    );
    await typeInto(box, "&wor");
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
  });
});
