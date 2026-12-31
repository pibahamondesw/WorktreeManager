// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { composerText, emit, mocks, snapshot, typeInto } from "../../test/chatPane";
import { ChatPane } from "./ChatPane";
import { describeAgent } from "../../services/agents";
import { AGENT_CATALOG } from "../../services/agents.fixture";

describe("ChatPane session", () => {
  it("shows why a session failed and restarts it", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      command === "chat_open"
        ? Promise.resolve(
            snapshot({ items: [], status: { kind: "failed", message: "Codex is not signed in" } })
          )
        : Promise.resolve(undefined)
    );
    const onStatusChange = vi.fn();
    render(
      <ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} onStatusChange={onStatusChange} />
    );
    await screen.findByText("Codex is not signed in");
    await waitFor(() =>
      expect(onStatusChange).toHaveBeenLastCalledWith({ kind: "exited", code: null })
    );
    expect(screen.getByRole("textbox")).toHaveAttribute("aria-disabled", "true");
    fireEvent.click(screen.getByRole("button", { name: "Restart chat" }));
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith(
        "chat_open",
        expect.objectContaining({ mode: "restart" })
      )
    );
  });

  it("shows a suspended chat as it was and sends the message that wakes it", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open" ? snapshot({ status: { kind: "suspended" } }) : undefined
      )
    );
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    await screen.findByText("Fix the bug");
    const box = screen.getByRole("textbox", { name: "Message Claude Code" });
    expect(box).not.toHaveAttribute("aria-disabled", "true");
    typeInto(box, "Go on");
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith(
        "chat_send",
        expect.objectContaining({ text: "Go on" })
      )
    );
  });

  it("shows the message that wakes a chat once, though fewer earlier ones load again", async () => {
    const said = (id: string, text: string) => ({ id, kind: "user" as const, text });
    const earlier = [said("u1", "One"), said("u2", "Two"), said("u3", "Three")];
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open")
        return Promise.resolve(snapshot({ status: { kind: "suspended" }, items: earlier }));
      return command === "chat_send" ? new Promise(() => {}) : Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    await screen.findByText("Three");
    const box = screen.getByRole("textbox", { name: "Message Claude Code" });
    typeInto(box, "Go on");
    fireEvent.keyDown(box, { key: "Enter" });
    expect(await screen.findByLabelText("Sending message")).toHaveTextContent("Go on");

    emit(3, { type: "items", items: earlier.slice(2) });
    expect(screen.getByLabelText("Sending message")).toBeInTheDocument();
    emit(3, { type: "status", status: { kind: "busy" } });
    emit(3, { type: "upsert", item: said("u4", "Go on") });
    expect(screen.queryByLabelText("Sending message")).toBeNull();
  });

  it("offers to retry a conversation that could not resume or to start a new one", async () => {
    const failure = "Could not resume that conversation (its transcript no longer exists)";
    mocks.invoke.mockImplementation((command: string) =>
      command === "chat_open" ? Promise.reject(failure) : Promise.resolve(undefined)
    );
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    await screen.findByText(failure);
    const openedWith = (mode: string) =>
      waitFor(() =>
        expect(mocks.invoke).toHaveBeenLastCalledWith(
          "chat_open",
          expect.objectContaining({ mode })
        )
      );
    fireEvent.click(screen.getByRole("button", { name: "Restart chat" }));
    await openedWith("restart");
    fireEvent.click(await screen.findByRole("button", { name: "New conversation" }));
    await openedWith("fresh");
  });

  const signedOut = () =>
    snapshot({
      items: [],
      status: { kind: "failed", message: "Authentication required" },
      controls: { ...snapshot().controls, signIn: true },
    });

  const signInCalls = () =>
    mocks.invoke.mock.calls.filter(([command]) => command === "chat_sign_in");

  it("signs a signed-out agent in from its failed chat and restarts it", async () => {
    let finish: () => void = () => undefined;
    mocks.openUrl.mockReset().mockResolvedValue(undefined);
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(signedOut());
      if (command === "chat_sign_in") return new Promise<void>((resolve) => (finish = resolve));
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    fireEvent.click(await screen.findByRole("button", { name: "Sign in to Codex" }));
    await screen.findByText("Opening the sign-in page for Codex…");
    expect(signInCalls()[0][1]).toMatchObject({ agent: "codex", folders: ["/wt/a"] });
    const pages = mocks.channels[mocks.channels.length - 1];
    act(() => pages.onmessage?.("https://example.test/login"));
    await screen.findByText("Finish signing in to Codex in your browser.");
    expect(screen.getByText("https://example.test/login")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Open sign-in page" }));
    expect(mocks.openUrl).toHaveBeenCalledTimes(2);
    mocks.invoke.mockClear();
    act(() => finish());
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith(
        "chat_open",
        expect.objectContaining({ mode: "restart" })
      )
    );
  });

  it("leaves a chat restarted meanwhile alone once signing in finishes", async () => {
    let finish: () => void = () => undefined;
    let opened = signedOut();
    mocks.openUrl.mockReset().mockResolvedValue(undefined);
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(opened);
      if (command === "chat_sign_in") return new Promise<void>((resolve) => (finish = resolve));
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    fireEvent.click(await screen.findByRole("button", { name: "Sign in to Codex" }));
    opened = snapshot();
    fireEvent.click(screen.getByRole("button", { name: "Restart chat" }));
    await screen.findByText("Fix the bug");
    mocks.invoke.mockClear();
    act(() => finish());
    await act(async () => undefined);
    expect(mocks.invoke).not.toHaveBeenCalledWith("chat_open", expect.anything());
  });

  it("says why signing in failed and offers it again", async () => {
    let fail: (error: string) => void = () => undefined;
    mocks.openUrl.mockReset().mockRejectedValueOnce(new Error("no browser"));
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(signedOut());
      if (command === "chat_sign_in") return new Promise<void>((_, reject) => (fail = reject));
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    fireEvent.click(await screen.findByRole("button", { name: "Sign in to Codex" }));
    const pages = mocks.channels[mocks.channels.length - 1];
    act(() => pages.onmessage?.("https://example.test/login"));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Could not open the sign-in page: Error: no browser"
    );
    act(() => fail("Cannot sign in to Grok Build: Sign-in was cancelled"));
    await waitFor(() =>
      expect(screen.getByRole("alert")).toHaveTextContent(
        "Cannot sign in to Grok Build: Sign-in was cancelled"
      )
    );
    expect(screen.getByRole("button", { name: "Sign in to Codex" })).toBeEnabled();
  });

  it("opens the model picker from /model instead of sending it", async () => {
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    const box = await screen.findByRole("textbox", { name: "Message Claude Code" });
    typeInto(box, "/mo");
    const commands = screen.getByRole("listbox", { name: "Commands" });
    expect(within(commands).getAllByRole("option")[0]).toHaveTextContent("/model");
    fireEvent.keyDown(box, { key: "Enter" });

    const models = screen.getByRole("listbox", { name: "Model" });
    expect(
      within(models)
        .getAllByRole("option")
        .map((o) => o.textContent)
    ).toEqual(["1Opus", "2Haiku"]);
    fireEvent.keyDown(box, { key: "2" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_configure", {
        taskId: "t1",
        agent: "claude",
        setting: { kind: "model", value: "haiku" },
      })
    );
    expect(mocks.invoke.mock.calls.some(([command]) => command === "chat_send")).toBe(false);
  });

  it("handles typed UI commands and inserts pass-through ones", async () => {
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    const box = await screen.findByRole("textbox", { name: "Message Claude Code" });
    typeInto(box, "/plan");
    fireEvent.keyDown(box, { key: "Escape" });
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_configure", {
        taskId: "t1",
        agent: "claude",
        setting: { kind: "mode", value: "plan" },
      })
    );

    typeInto(box, "/rev");
    fireEvent.keyDown(box, { key: "Tab" });
    expect(composerText(box)).toBe("/review ");
  });

  it("compacts from /compact with the instructions typed after it", async () => {
    const compactCommand = {
      name: "compact",
      description: "Free up context",
      argumentHint: "<instructions>",
      action: { kind: "compact" },
    };
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({ controls: { ...snapshot().controls, commands: [compactCommand] } })
          : undefined
      )
    );
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    const box = await screen.findByRole("textbox", { name: "Message Claude Code" });
    typeInto(box, "/compact keep the API notes");
    fireEvent.keyDown(box, { key: "Escape" });
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_compact", {
        taskId: "t1",
        agent: "claude",
        instructions: "keep the API notes",
      })
    );

    mocks.invoke.mockClear();
    typeInto(box, "/comp");
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_compact", { taskId: "t1", agent: "claude" })
    );
    expect(mocks.invoke.mock.calls.some(([command]) => command === "chat_send")).toBe(false);
  });

  it("shows the composer controls, plan and context usage", async () => {
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    await screen.findByText("Fix the bug");
    expect(screen.getByRole("button", { name: "Model: Opus" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Reasoning effort: high" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Permissions: Ask before edits" }));
    fireEvent.mouseDown(
      within(screen.getByRole("listbox", { name: "Permissions" })).getByText("Plan")
    );
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_configure", {
        taskId: "t1",
        agent: "codex",
        setting: { kind: "mode", value: "plan" },
      })
    );
    expect(screen.getByRole("region", { name: "Plan" })).toHaveTextContent("Plan 1/2");
    expect(
      screen.getByRole("button", { name: "Context 25% used. Show plan usage and limits" })
    ).toBeInTheDocument();
  });

  it("opens /hooks locally and closes it when the session generation changes", async () => {
    const { rerender } = render(<ChatPane taskId="hooks-task" agent="codex" folders={["/wt/a"]} />);
    await screen.findByText("Fix the bug");
    const box = screen.getByRole("textbox", { name: "Message Codex" });
    typeInto(box, "/hooks");
    fireEvent.keyDown(box, { key: "Enter" });
    expect(await screen.findByRole("dialog", { name: "Codex hooks" })).toBeVisible();
    expect(mocks.invoke).toHaveBeenCalledWith("chat_configure", {
      taskId: "hooks-task",
      agent: "codex",
      setting: { kind: "hooks" },
    });
    expect(mocks.invoke.mock.calls.some(([command]) => command === "chat_send")).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Close Codex hooks" }));
    typeInto(box, "/hooks");
    fireEvent.keyDown(box, { key: "Escape" });
    fireEvent.keyDown(box, { key: "Enter" });
    expect(await screen.findByRole("dialog", { name: "Codex hooks" })).toBeVisible();
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? snapshot({ generation: 4 }) : undefined)
    );
    const newControls = {
      ...snapshot().controls,
      hooks: { items: [], loading: false, error: null, warnings: [] },
    };
    emit(3, { type: "controls", controls: newControls });
    expect(screen.getByText("No hooks configured for this worktree.")).toBeVisible();
    rerender(<ChatPane taskId="hooks-task" agent="codex" folders={["/wt/b"]} />);
    await waitFor(() =>
      expect(mocks.invoke.mock.calls.filter(([command]) => command === "chat_open")).toHaveLength(2)
    );
    expect(screen.queryByRole("dialog", { name: "Codex hooks" })).not.toBeInTheDocument();
  });

  it("opens /mcp locally instead of sending it to the agent", async () => {
    render(<ChatPane taskId="mcp-task" agent="claude" folders={["/wt/a"]} />);
    await screen.findByText("Fix the bug");
    const box = screen.getByRole("textbox", { name: "Message Claude Code" });
    typeInto(box, "/mcp");
    fireEvent.keyDown(box, { key: "Escape" });
    fireEvent.keyDown(box, { key: "Enter" });
    expect(await screen.findByRole("dialog", { name: "Claude Code MCP servers" })).toBeVisible();
    expect(mocks.invoke).toHaveBeenCalledWith("chat_configure", {
      taskId: "mcp-task",
      agent: "claude",
      setting: { kind: "mcp" },
    });
    expect(mocks.invoke.mock.calls.some(([command]) => command === "chat_send")).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Close Claude Code MCP servers" }));
    typeInto(box, "/mcp");
    fireEvent.keyDown(box, { key: "Enter" });
    expect(await screen.findByRole("dialog", { name: "Claude Code MCP servers" })).toBeVisible();
  });

  it.each([
    ["/mcp", "Claude Code MCP servers"],
    ["/hooks", "Claude Code hooks"],
    ["/status", "Plan usage"],
  ])("closes %s with Escape without interrupting the agent", async (command, name) => {
    mocks.invoke.mockImplementation((called: string) =>
      Promise.resolve(called === "chat_open" ? snapshot({ status: { kind: "busy" } }) : undefined)
    );
    render(<ChatPane taskId="busy-task" agent="claude" folders={["/wt/a"]} />);
    await screen.findByText("Fix the bug");
    const box = screen.getByRole("textbox", { name: "Message Claude Code" });
    box.focus();
    typeInto(box, command);
    fireEvent.keyDown(box, { key: "Enter" });
    const dialog = await screen.findByRole("dialog", { name });
    expect(dialog).toHaveFocus();

    fireEvent.keyDown(box, { key: "Escape" });

    expect(dialog).not.toBeInTheDocument();
    expect(box).toHaveFocus();
    expect(mocks.invoke).not.toHaveBeenCalledWith("chat_interrupt", expect.anything());
    fireEvent.keyDown(box, { key: "Escape" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_interrupt", expect.anything())
    );
  });

  it("runs a command typed after ! in the chat folder instead of sending it", async () => {
    render(<ChatPane taskId="shell-task" agent="claude" folders={["/wt/api", "/wt/web"]} />);
    await screen.findByText("Fix the bug");
    const box = screen.getByRole("textbox", { name: "Message Claude Code" });
    typeInto(box, "!");
    expect(screen.getByRole("button", { name: "Run command" })).toBeDisabled();
    typeInto(box, " ! git status @src ");
    expect(screen.getByText(/Shell command: runs in api/)).toBeVisible();
    expect(screen.queryByRole("listbox", { name: "Files" })).not.toBeInTheDocument();
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_shell", {
        taskId: "shell-task",
        agent: "claude",
        command: "git status @src",
        wait: false,
      })
    );
    expect(composerText(box)).toBe("");
    expect(mocks.invoke.mock.calls.some(([command]) => command === "chat_send")).toBe(false);

    mocks.invoke.mockImplementation((command: string) =>
      command === "chat_shell"
        ? Promise.reject("This chat has no folder to run the command in")
        : Promise.resolve(undefined)
    );
    typeInto(box, "!ls");
    fireEvent.click(screen.getByRole("button", { name: "Run command" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "This chat has no folder to run the command in"
    );
    expect(composerText(box)).toBe("!ls");
  });

  it("shows a command the user ran with its output and exit code, and stops it while it runs", async () => {
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    await screen.findByText("Fix the bug");
    emit(3, {
      type: "upsert",
      item: { id: "s1", kind: "shell", text: "make test", status: "inProgress", detail: "1/2" },
    });
    const row = screen.getByRole("region", { name: "Command you ran: make test" });
    expect(within(row).getByText("1/2")).toBeVisible();
    fireEvent.click(within(row).getByRole("button", { name: "Stop command" }));
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_shell_stop", {
        taskId: "t1",
        agent: "codex",
        itemId: "s1",
      })
    );
    emit(3, {
      type: "upsert",
      item: {
        id: "s1",
        kind: "shell",
        text: "make test",
        status: "failed",
        exitCode: 2,
        detail: "1/2\nfailed",
      },
    });
    expect(within(row).getByText("exit 2")).toHaveClass("text-danger");
    expect(within(row).queryByRole("button", { name: "Stop command" })).not.toBeInTheDocument();
    fireEvent.click(within(row).getByRole("button", { expanded: true }));
    expect(within(row).queryByText(/failed/)).not.toBeInTheDocument();
  });

  it("opens plan usage from /status and the context ring, updating with new limits", async () => {
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    await screen.findByText("Fix the bug");
    const box = screen.getByRole("textbox", { name: "Message Claude Code" });
    typeInto(box, "/status");
    fireEvent.keyDown(box, { key: "Enter" });
    expect(await screen.findByText("Loading usage…")).toBeInTheDocument();
    expect(mocks.invoke).toHaveBeenCalledWith("chat_refresh_usage", {
      taskId: "t1",
      agent: "claude",
    });
    const usage = {
      supported: true,
      plan: "Claude Team",
      account: "a@b.c",
      windows: [
        { id: "five_hour", label: "5-hour limit", usedPercent: 25, resetsAt: 1790809800 },
        { id: "seven_day", label: "Weekly limit", usedPercent: 86, resetsAt: null },
      ],
      session: null,
      error: null,
    };
    emit(3, { type: "controls", controls: { ...snapshot().controls, usage } });
    expect(screen.getByRole("progressbar", { name: "Weekly limit" })).toHaveAttribute(
      "aria-valuenow",
      "86"
    );
    expect(screen.getByText("25% used")).toBeInTheDocument();
    expect(screen.getAllByText(/^Resets/)).toHaveLength(1);
    const appShortcut = vi.fn();
    window.addEventListener("keydown", appShortcut);
    fireEvent.keyDown(document, { key: "Escape" });
    window.removeEventListener("keydown", appShortcut);
    expect(appShortcut).not.toHaveBeenCalled();
    expect(screen.queryByText("Weekly limit")).not.toBeInTheDocument();
    fireEvent.click(
      screen.getByRole("button", { name: "Context 25% used. Show plan usage and limits" })
    );
    expect(screen.getByText("Claude Team")).toBeInTheDocument();
  });

  it("shows why plan usage could not be refreshed", async () => {
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(snapshot());
      if (command === "chat_refresh_usage") return Promise.reject("Claude is not running");
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    await screen.findByText("Fix the bug");
    fireEvent.click(
      screen.getByRole("button", { name: "Context 25% used. Show plan usage and limits" })
    );
    expect(await screen.findByText("Claude is not running")).toBeInTheDocument();
    expect(screen.queryByText("Loading usage…")).not.toBeInTheDocument();
  });

  it.each([
    ["codex", "auto", "Approve for me", "full", "Full access"],
    ["claude", "auto", "Auto", "bypassPermissions", "Bypass permissions"],
  ] as const)(
    "switches %s permissions from automatic to relaxed and manual",
    async (agent, auto, autoLabel, relaxed, relaxedLabel) => {
      const state = snapshot();
      const modes = [
        { id: auto, label: autoLabel, description: "" },
        { id: relaxed, label: relaxedLabel, description: "" },
        { id: "ask", label: "Manual", description: "" },
      ];
      const controls = { ...state.controls, modes, mode: auto };
      mocks.invoke.mockImplementation((command: string) =>
        Promise.resolve(
          command === "chat_open" ? { ...state, controls, status: { kind: "busy" } } : undefined
        )
      );
      render(<ChatPane taskId="t1" agent={agent} folders={["/wt/a"]} />);
      await screen.findByRole("button", { name: `Permissions: ${autoLabel}` });
      for (const mode of [modes[1], modes[2]]) {
        fireEvent.click(screen.getByRole("button", { name: /^Permissions:/ }));
        fireEvent.mouseDown(
          within(screen.getByRole("listbox", { name: "Permissions" })).getByText(mode.label)
        );
        await waitFor(() =>
          expect(mocks.invoke).toHaveBeenCalledWith("chat_configure", {
            taskId: "t1",
            agent,
            setting: { kind: "mode", value: mode.id },
          })
        );
        emit(3, { type: "controls", controls: { ...controls, mode: mode.id } });
        expect(
          screen.getByRole("button", { name: `Permissions: ${mode.label}` })
        ).toBeInTheDocument();
      }
    }
  );
});

it.each(["claude", "codex"] as const)(
  "shows usage for the current chat agent: %s",
  async (agent) => {
    render(<ChatPane taskId="t1" agent={agent} folders={["/wt/a"]} />);
    await screen.findByRole("textbox", {
      name: `Message ${describeAgent(agent).label}`,
    });
    const indicator = screen.queryByRole("button", { name: "Claude Code usage and limits" });
    if (agent === "claude") {
      expect(indicator).toBeInTheDocument();
      expect(mocks.invoke).toHaveBeenCalledWith("agent_cached_usage", { agent: "claude" });
    } else {
      expect(screen.getByRole("button", { name: "Codex usage and limits" })).toBeInTheDocument();
      expect(mocks.invoke).toHaveBeenCalledWith("agent_cached_usage", { agent: "codex" });
      expect(indicator).not.toBeInTheDocument();
      expect(mocks.invoke).not.toHaveBeenCalledWith("agent_cached_usage", { agent: "claude" });
    }
  }
);

describe("switching agents", () => {
  it("offers only installed agents", async () => {
    mocks.catalog = AGENT_CATALOG.map((agent) => ({ ...agent, installed: agent.id === "claude" }));
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} onSwitchAgent={vi.fn()} />);
    await screen.findByText("Fix the bug");
    fireEvent.click(screen.getByRole("button", { name: "Agent: Claude Code" }));
    await waitFor(() =>
      expect(
        within(screen.getByRole("listbox", { name: "Agent" })).getAllByRole("option")
      ).toHaveLength(1)
    );
  });

  it("runs an agent outside the catalog under its id and offers the installed ones", async () => {
    render(<ChatPane taskId="t1" agent="gemini" folders={["/wt/a"]} onSwitchAgent={vi.fn()} />);
    await screen.findByText("Fix the bug");
    await waitFor(() =>
      expect(screen.getByRole("textbox", { name: "Message gemini" })).toHaveAttribute(
        "aria-placeholder",
        expect.stringMatching(/^Message gemini — /)
      )
    );
    fireEvent.click(screen.getByRole("button", { name: "Agent: gemini" }));
    expect(
      within(screen.getByRole("listbox", { name: "Agent" }))
        .getAllByRole("option")
        .map((option) => option.textContent)
    ).toEqual(["1Claude Code", "2Codex", "3gemini"]);
  });

  const pickAgent = async (label: string) => {
    fireEvent.click(await screen.findByRole("button", { name: /^Agent: / }));
    fireEvent.mouseDown(within(screen.getByRole("listbox", { name: "Agent" })).getByText(label));
  };

  it("asks before handing a conversation in progress to the other agent", async () => {
    const onSwitchAgent = vi.fn();
    render(
      <ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} onSwitchAgent={onSwitchAgent} />
    );
    await screen.findByText("Fix the bug");
    expect(screen.getByRole("button", { name: "Agent: Claude Code" })).toHaveClass(
      "text-agent-claude"
    );
    await pickAgent("Codex");
    const dialog = screen.getByRole("dialog", { name: "Switch to Codex?" });
    expect(dialog).toHaveTextContent("reasoning, raw tool output");
    fireEvent.click(within(dialog).getByRole("button", { name: "Continue in Codex" }));
    expect(onSwitchAgent).toHaveBeenLastCalledWith({
      agent: "codex",
      mode: "fresh",
      handoffFrom: "claude",
    });

    await pickAgent("Codex");
    fireEvent.click(screen.getByRole("button", { name: "New conversation" }));
    expect(onSwitchAgent).toHaveBeenLastCalledWith({
      agent: "codex",
      mode: "fresh",
      handoffFrom: undefined,
    });
  });

  it("shows an API retry in place of the working notice until the agent responds", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? snapshot({ items: [] }) : undefined)
    );
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    await screen.findByRole("textbox", { name: "Message Claude Code" });
    emit(3, { type: "status", status: { kind: "busy" } });
    emit(3, { type: "retry", retry: { attempt: 2, maxRetries: 10, reason: "overloaded" } });
    expect(screen.getByText("Claude Code is retrying (2/10) · overloaded…")).toBeInTheDocument();
    emit(3, { type: "retry", retry: { attempt: 3, maxRetries: 10, reason: null } });
    expect(screen.getByText("Claude Code is retrying (3/10)…")).toBeInTheDocument();
    emit(3, { type: "retry", retry: null });
    expect(screen.getByText("Claude Code is working…")).toBeInTheDocument();
    emit(3, { type: "retry", retry: { attempt: 1, maxRetries: 10, reason: null } });
    emit(3, { type: "status", status: { kind: "idle" } });
    emit(3, { type: "status", status: { kind: "busy" } });
    expect(screen.getByText("Claude Code is working…")).toBeInTheDocument();
  });

  it("shows a compaction in place of the working notice while it runs", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? snapshot({ items: [] }) : undefined)
    );
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    await screen.findByRole("textbox", { name: "Message Claude Code" });
    emit(3, { type: "status", status: { kind: "busy" } });
    emit(3, { type: "compacting", compacting: true });
    expect(screen.getByText("Claude Code is compacting the conversation…")).toBeInTheDocument();
    emit(3, { type: "compacting", compacting: false });
    expect(screen.getByText("Claude Code is working…")).toBeInTheDocument();
  });

  it("shows an API retry without a count when the agent does not report one", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? snapshot({ items: [] }) : undefined)
    );
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    await screen.findByRole("textbox", { name: "Message Codex" });
    emit(3, { type: "status", status: { kind: "busy" } });
    emit(3, {
      type: "retry",
      retry: { attempt: null, maxRetries: null, reason: "server overloaded" },
    });
    expect(screen.getByText("Codex is retrying · server overloaded…")).toBeInTheDocument();
    emit(3, { type: "retry", retry: { attempt: null, maxRetries: null, reason: null } });
    expect(screen.getByText("Codex is retrying…")).toBeInTheDocument();
  });

  it("switches an empty chat directly and refuses while the agent works", async () => {
    const onSwitchAgent = vi.fn();
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? snapshot({ items: [] }) : undefined)
    );
    render(
      <ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} onSwitchAgent={onSwitchAgent} />
    );
    await pickAgent("Claude Code");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(onSwitchAgent).toHaveBeenCalledWith({ agent: "claude", mode: "fresh" });

    onSwitchAgent.mockClear();
    emit(3, { type: "status", status: { kind: "busy" } });
    await pickAgent("Claude Code");
    expect(onSwitchAgent).not.toHaveBeenCalled();
    expect(screen.getByRole("alert")).toHaveTextContent("Wait for Codex to finish");
  });

  it("opens as the remounting switch asked, once", async () => {
    const takeOpenIntent = vi
      .fn()
      .mockReturnValueOnce({ agent: "codex", mode: "fresh", handoffFrom: "claude" })
      .mockReturnValue(null);
    render(
      <ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} takeOpenIntent={takeOpenIntent} />
    );
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith(
        "chat_open",
        expect.objectContaining({ agent: "codex", mode: "fresh", handoffFrom: "claude" })
      )
    );
  });

  it("shows carried messages read-only after the switch divider", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({
              items: [
                { id: "carried:s:u", kind: "user", text: "Earlier ask", origin: "claude" },
                {
                  id: "handoff:s",
                  kind: "handoff",
                  text: "Continued in Codex",
                  detail: "Earlier messages are from Claude Code.",
                },
                { id: "u", kind: "user", text: "Now this", checkpoint: "c1" },
              ],
            })
          : undefined
      )
    );
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    const carried = await screen.findByText("Earlier ask");
    expect(carried.closest("[data-origin]")).toHaveAttribute("data-origin", "claude");
    expect(screen.getByRole("separator", { name: "Continued in Codex" })).toHaveTextContent(
      "Earlier messages are from Claude Code."
    );
    expect(screen.getAllByRole("button", { name: "Rewind or fork" })).toHaveLength(1);
  });
});
