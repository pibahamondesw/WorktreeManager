// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { emit, mocks, snapshot } from "../../test/chatPane";
import { ChatPane } from "./ChatPane";

describe("ChatPane requests and changes", () => {
  it("keeps elicitation validation errors in the original form and removes it on external resolution", async () => {
    const response = { elicitation: { action: "accept", content: { download: false } } };
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open")
        return Promise.resolve(
          snapshot({
            status: { kind: "busy" },
            pending: [
              {
                id: "elicitation:1",
                title: "MCP · browser",
                kind: "elicitation",
                format: "text",
                serverName: "browser",
                mode: "form",
                detail: "Choose a download",
                requestedSchema: {
                  type: "object",
                  required: ["download"],
                  properties: { download: { type: "boolean", title: "Download" } },
                },
              },
            ],
          })
        );
      if (command === "chat_respond")
        return Promise.reject("Form does not satisfy the requested schema");
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    fireEvent.change(await screen.findByRole("combobox", { name: "Download" }), {
      target: { value: "false" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Accept" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Form does not satisfy the requested schema"
    );
    expect(screen.getByRole("combobox", { name: "Download" })).toHaveValue("false");
    expect(mocks.invoke).toHaveBeenCalledWith("chat_respond", {
      taskId: "t1",
      agent: "codex",
      requestId: "elicitation:1",
      generation: 3,
      response,
    });
    expect(mocks.invoke).not.toHaveBeenCalledWith("chat_send", expect.anything());
    emit(3, { type: "resolved", id: "elicitation:1" });
    expect(screen.queryByRole("button", { name: "Accept" })).not.toBeInTheDocument();
  });

  it("answers approvals and questions through chat_respond", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      command === "chat_open"
        ? Promise.resolve(
            snapshot({
              status: { kind: "busy" },
              pending: [
                {
                  id: "r1",
                  title: "Run command",
                  detail: "$ rm -rf build",
                  format: "text",
                  kind: "approval",
                  decisions: [
                    { id: "accept", label: "Approve" },
                    { id: "decline", label: "Reject" },
                  ],
                },
                {
                  id: "q1",
                  title: "Codex has a question",
                  format: "text",
                  kind: "question",
                  questions: [
                    {
                      id: "db",
                      header: "DB",
                      question: "Which database?",
                      options: [{ label: "Postgres" }],
                      allowOther: true,
                      multiSelect: false,
                      secret: false,
                    },
                  ],
                },
              ],
            })
          )
        : Promise.resolve(undefined)
    );
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    await screen.findByText("$ rm -rf build");
    fireEvent.click(screen.getByRole("button", { name: /Reject$/ }));
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_respond", {
        generation: 3,
        taskId: "t1",
        agent: "codex",
        requestId: "r1",
        response: { decision: "decline" },
      })
    );

    const answer = screen.getByRole("button", { name: "Answer" });
    expect(answer).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Postgres" }));
    fireEvent.change(screen.getByRole("textbox", { name: "Answer: Which database?" }), {
      target: { value: "with pgvector" },
    });
    fireEvent.click(answer);
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_respond", {
        generation: 3,
        taskId: "t1",
        agent: "codex",
        requestId: "q1",
        response: { answers: { db: ["Postgres", "with pgvector"] } },
      })
    );
  });

  it("answers the focused approval from the keyboard", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      command === "chat_open"
        ? Promise.resolve(
            snapshot({
              status: { kind: "busy" },
              pending: [
                {
                  id: "r1",
                  title: "Run command",
                  detail: "$ ls",
                  format: "text",
                  kind: "approval",
                  decisions: [
                    { id: "accept", label: "Approve" },
                    { id: "acceptForSession", label: "Approve for session" },
                    { id: "decline", label: "Reject" },
                  ],
                },
              ],
            })
          )
        : Promise.resolve(undefined)
    );
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);
    const card = await screen.findByRole("region", { name: "Run command" });
    await waitFor(() => expect(card).toHaveFocus());
    fireEvent.keyDown(card, { key: "Escape" });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_respond", {
        generation: 3,
        taskId: "t1",
        agent: "codex",
        requestId: "r1",
        response: { decision: "decline" },
      })
    );
  });

  it("closes a turn with its summary below its change summary", async () => {
    const turn = {
      before: "b1",
      after: "a1",
      files: [
        {
          folder: "/wt/a",
          path: "x.ts",
          status: "modified",
          additions: 1,
          deletions: 1,
          binary: false,
        },
      ],
    };
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open")
        return Promise.resolve(
          snapshot({
            items: [
              { id: "u", kind: "user", text: "Fix the bug" },
              { id: "a", kind: "assistant", text: "Fixed" },
              { id: "s", kind: "turnSummary", text: "", durationMs: 2_000 },
            ],
          })
        );
      if (command === "chat_changes")
        return Promise.resolve({
          turns: [{ items: ["u"], changes: turn, branch: null }],
          conversation: turn,
        });
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);

    const card = await screen.findByRole("button", { name: /Review 1 changed file/ });
    expect(card.compareDocumentPosition(screen.getByText("Worked for 2s"))).toBe(
      Node.DOCUMENT_POSITION_FOLLOWING
    );
  });

  it("shows the work of a turn the agent continued by itself in one line", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(
        command === "chat_open"
          ? snapshot({
              items: [
                { id: "u", kind: "user", text: "Fix the bug" },
                { id: "c1", kind: "command", text: "sleep 1", status: "completed" },
                { id: "s1", kind: "turnSummary", text: "", durationMs: 3_000 },
                { id: "s2", kind: "turnSummary", text: "", durationMs: 0 },
                { id: "c2", kind: "command", text: "ls", status: "completed" },
                { id: "s3", kind: "turnSummary", text: "", durationMs: 2_000 },
              ],
            })
          : undefined
      )
    );
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);

    expect(await screen.findByText("Ran 2 commands")).toBeInTheDocument();
    expect(screen.getAllByText(/^Worked for/).map((line) => line.textContent)).toEqual([
      "Worked for 5s",
    ]);
  });

  it("summarizes each turn per repository and reviews the conversation's changes", async () => {
    const file = (folder: string, path: string, additions: number, deletions: number) => ({
      folder,
      path,
      status: "modified",
      additions,
      deletions,
      binary: false,
    });
    const turn = {
      before: "b1",
      after: "a1",
      files: [file("/wt/a", "src/x.ts", 1, 1), file("/wt/b", "y.rb", 2, 0)],
    };
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open")
        return Promise.resolve(
          snapshot({
            items: [
              { id: "u", kind: "user", text: "Fix the bug" },
              { id: "a", kind: "assistant", text: "Fixed" },
              { id: "u2", kind: "user", text: "Explain it" },
              { id: "a2", kind: "assistant", text: "Sure" },
            ],
          })
        );
      if (command === "chat_changes")
        return Promise.resolve({
          turns: [
            { items: ["u"], changes: turn, branch: null },
            {
              items: ["u2"],
              changes: { before: "a1", after: "a1", files: [] },
              branch: { before: "base", after: "a1", files: [file("/wt/a", "z.ts", 5, 0)] },
            },
          ],
          conversation: { ...turn, files: [file("/wt/a", "src/x.ts", 3, 1)] },
        });
      if (command === "chat_file_diff")
        return Promise.resolve({
          before: { kind: "text", text: "const a = 1;\n" },
          after: { kind: "text", text: "const a = 2;\n" },
        });
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a", "/wt/b"]} />);

    const card = await screen.findByRole("button", { name: /Review 2 changed files/ });
    expect(card).toHaveTextContent("a · 1 file changed+1 −1");
    expect(card).toHaveTextContent("b · 1 file changed+2 −0");
    expect(screen.getAllByRole("button", { name: /Review/ })).toHaveLength(1);
    expect(screen.getByText("Fixed").compareDocumentPosition(card)).toBe(
      Node.DOCUMENT_POSITION_FOLLOWING
    );

    fireEvent.click(screen.getByRole("button", { name: "Changes +3 −1" }));
    const panel = screen.getByRole("region", { name: "Changes" });
    expect(within(panel).getByLabelText("Changes scope")).toHaveValue("conversation");
    await within(panel).findByText("2", { selector: ".diff-changed" });
    expect(mocks.invoke).toHaveBeenCalledWith("chat_file_diff", {
      taskId: "t1",
      agent: "codex",
      before: "b1",
      after: "a1",
      folder: "/wt/a",
      path: "src/x.ts",
      previousPath: null,
    });

    fireEvent.change(within(panel).getByLabelText("Changes scope"), { target: { value: "0" } });
    const files = within(panel).getByRole("navigation", { name: "Changed files" });
    expect(files).toHaveTextContent("a+1 −1src+1 −1Mx.ts+1 −1b+2 −0My.rb+2 −0");
    fireEvent.click(within(files).getByRole("button", { name: /y\.rb/ }));
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith(
        "chat_file_diff",
        expect.objectContaining({ folder: "/wt/b", path: "y.rb" })
      )
    );

    fireEvent.click(within(panel).getByRole("button", { name: "Branch" }));
    expect(panel).toHaveTextContent("No file changes.");
    fireEvent.change(within(panel).getByLabelText("Changes scope"), {
      target: { value: "conversation" },
    });
    expect(within(panel).getByRole("navigation", { name: "Changed files" })).toHaveTextContent(
      "Mz.ts+5 −0"
    );
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith(
        "chat_file_diff",
        expect.objectContaining({ before: "base", after: "a1", path: "z.ts" })
      )
    );

    fireEvent.keyDown(document, { key: "Escape" });
    expect(screen.queryByRole("region", { name: "Changes" })).toBeNull();
  });

  it("opens a changed file in the code preview at the chosen line", async () => {
    Element.prototype.scrollIntoView = vi.fn();
    const file = (path: string, status: string) => ({
      folder: "/wt/a",
      path,
      status,
      additions: 1,
      deletions: 1,
      binary: false,
    });
    const set = {
      before: "b1",
      after: "a1",
      files: [file("src/x.ts", "modified"), file("gone.ts", "deleted")],
    };
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open")
        return Promise.resolve(
          snapshot({
            items: [
              { id: "u", kind: "user", text: "Edit" },
              { id: "a", kind: "assistant", text: "Done" },
            ],
          })
        );
      if (command === "chat_changes")
        return Promise.resolve({
          turns: [{ items: ["u"], changes: set, branch: null }],
          conversation: set,
        });
      if (command === "chat_file_diff")
        return Promise.resolve({
          before: { kind: "text", text: "a\nb\n" },
          after: { kind: "text", text: "a\nc\n" },
        });
      if (command === "chat_read_file")
        return Promise.resolve({
          path: "/wt/a/src/x.ts",
          content: { kind: "text", text: "a\nc\n" },
        });
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);

    fireEvent.click(await screen.findByRole("button", { name: /^Changes / }));
    const changes = screen.getByRole("region", { name: "Changes" });
    fireEvent.click(await within(changes).findByRole("button", { name: "Open file at line 2" }));

    const preview = await screen.findByRole("region", { name: "Preview of x.ts" });
    expect(mocks.invoke).toHaveBeenCalledWith("chat_read_file", {
      folders: ["/wt/a"],
      base: null,
      path: "/wt/a/src/x.ts",
    });
    await waitFor(() => expect(preview.querySelector(".diff-selected")).toHaveTextContent("2c"));
    expect(
      within(changes).queryByRole("button", { name: /Open file at line 1$/ })
    ).toBeInTheDocument();

    fireEvent.keyDown(document, { key: "Escape" });
    expect(screen.queryByRole("region", { name: "Preview of x.ts" })).toBeNull();
    expect(screen.getByRole("region", { name: "Changes" })).toBeInTheDocument();

    fireEvent.click(within(changes).getByRole("button", { name: "Open file" }));
    expect(await screen.findByRole("region", { name: "Preview of x.ts" })).toBeInTheDocument();
    fireEvent.keyDown(document, { key: "Escape" });

    fireEvent.click(within(changes).getByRole("button", { name: /gone\.ts/ }));
    await waitFor(() =>
      expect(within(changes).queryByRole("button", { name: /^Open file/ })).toBeNull()
    );
  });

  it("marks files reviewed until a later turn changes them", async () => {
    const file = (path: string, content: string) => ({
      folder: "/wt/a",
      path,
      status: "modified",
      additions: 1,
      deletions: 0,
      binary: false,
      content,
    });
    const first = { before: "b1", after: "a1", files: [file("x.ts", "x1"), file("y.ts", "y1")] };
    const second = { before: "a1", after: "a2", files: [file("x.ts", "x2")] };
    let reviewed = ["/wt/a\ny.ts\ny1"];
    let failNextMark = true;
    mocks.invoke.mockImplementation((command: string, args?: Record<string, unknown>) => {
      if (command === "chat_open")
        return Promise.resolve(
          snapshot({
            items: [
              { id: "u", kind: "user", text: "Edit" },
              { id: "a", kind: "assistant", text: "Done" },
              { id: "u2", kind: "user", text: "Again" },
              { id: "a2", kind: "assistant", text: "Done again" },
            ],
          })
        );
      if (command === "chat_changes")
        return Promise.resolve({
          turns: [
            { items: ["u"], changes: first, branch: null },
            { items: ["u2"], changes: second, branch: null },
          ],
          conversation: {
            before: "b1",
            after: "a2",
            files: [file("x.ts", "x2"), file("y.ts", "y1")],
          },
        });
      if (command === "chat_reviewed_files") return Promise.resolve(reviewed);
      if (command === "chat_set_file_reviewed") {
        if (failNextMark) {
          failNextMark = false;
          return Promise.reject("disk full");
        }
        reviewed = args!.reviewed
          ? [...reviewed, args!.key as string]
          : reviewed.filter((key) => key !== args!.key);
        return Promise.resolve(reviewed);
      }
      if (command === "chat_file_diff")
        return Promise.resolve({
          before: { kind: "text", text: "a\n" },
          after: { kind: "text", text: "b\n" },
        });
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);

    fireEvent.click(await screen.findByRole("button", { name: /^Changes / }));
    const panel = screen.getByRole("region", { name: "Changes" });
    const files = within(panel).getByRole("navigation", { name: "Changed files" });
    await waitFor(() =>
      expect(within(files).getByRole("button", { name: /y\.ts/ })).toHaveTextContent("Reviewed")
    );
    const checkbox = within(panel).getByRole("checkbox", { name: "Reviewed" });
    expect(checkbox).not.toBeChecked();

    fireEvent.click(checkbox);
    expect(await within(panel).findByRole("alert")).toHaveTextContent("disk full");
    fireEvent.click(checkbox);
    await waitFor(() => expect(checkbox).toBeChecked());
    expect(within(files).getByRole("button", { name: /x\.ts/ })).toHaveTextContent("Reviewed");
    expect(within(panel).queryByRole("alert")).toBeNull();

    fireEvent.change(within(panel).getByLabelText("Changes scope"), { target: { value: "0" } });
    expect(within(files).getByRole("button", { name: /x\.ts/ })).not.toHaveTextContent("Reviewed");
    fireEvent.click(within(panel).getByRole("checkbox", { name: "Reviewed" }));
    await waitFor(() =>
      expect(within(files).getByRole("button", { name: /x\.ts/ })).toHaveTextContent("Reviewed")
    );
    fireEvent.click(within(panel).getByRole("checkbox", { name: "Reviewed" }));
    await waitFor(() =>
      expect(within(files).getByRole("button", { name: /x\.ts/ })).not.toHaveTextContent("Reviewed")
    );
  });

  it("keeps diff comments across panel reopenings and sends them as one message", async () => {
    const turn = {
      before: "b1",
      after: "a1",
      files: [
        {
          folder: "/wt/a",
          path: "x.ts",
          status: "modified",
          additions: 1,
          deletions: 1,
          binary: false,
        },
      ],
    };
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(snapshot());
      if (command === "chat_changes")
        return Promise.resolve({ turns: [{ items: ["u"], changes: turn }], conversation: turn });
      if (command === "chat_file_diff")
        return Promise.resolve({
          before: { kind: "text", text: "const a = 1;\n" },
          after: { kind: "text", text: "const a = 2;\n" },
        });
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="codex" folders={["/wt/a"]} />);

    const openPanel = async () => {
      fireEvent.click(await screen.findByRole("button", { name: "Changes +1 −1" }));
      return screen.getByRole("region", { name: "Changes" });
    };
    let panel = await openPanel();
    fireEvent.click(await within(panel).findByRole("button", { name: "Comment on line 1" }));
    fireEvent.change(within(panel).getByRole("textbox", { name: "Comment" }), {
      target: { value: "Use a constant" },
    });
    fireEvent.click(within(panel).getByRole("button", { name: "Comment" }));
    fireEvent.keyDown(document, { key: "Escape" });

    panel = await openPanel();
    expect(await within(panel).findByText("Use a constant")).toBeInTheDocument();
    fireEvent.click(within(panel).getByRole("button", { name: "Send 1 comment" }));

    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_send", {
        taskId: "t1",
        agent: "codex",
        text: "Review comments on your changes:\n\n/wt/a/x.ts:1\n\n```diff\n+const a = 2;\n```\n\nUse a constant",
        images: [],
      })
    );
    await waitFor(() => expect(screen.queryByRole("region", { name: "Changes" })).toBeNull());
  });

  it("keeps diff comments after remounting and lists those whose diff is gone", async () => {
    const file = {
      folder: "/wt/a",
      path: "x.ts",
      status: "modified",
      additions: 1,
      deletions: 1,
      binary: false,
    };
    let after = "a1";
    mocks.invoke.mockImplementation((command: string) => {
      const turn = { before: "b1", after, files: [file] };
      if (command === "chat_open") return Promise.resolve(snapshot());
      if (command === "chat_changes")
        return Promise.resolve({ turns: [{ items: ["u"], changes: turn }], conversation: turn });
      if (command === "chat_file_diff")
        return Promise.resolve({
          before: { kind: "text", text: "const a = 1;\n" },
          after: { kind: "text", text: "const a = 2;\n" },
        });
      return Promise.resolve(undefined);
    });
    const openPanel = async () => {
      fireEvent.click(await screen.findByRole("button", { name: "Changes +1 −1" }));
      return screen.getByRole("region", { name: "Changes" });
    };
    const first = render(<ChatPane taskId="t-remount" agent="codex" folders={["/wt/a"]} />);
    let panel = await openPanel();
    fireEvent.click(await within(panel).findByRole("button", { name: "Comment on line 1" }));
    fireEvent.change(within(panel).getByRole("textbox", { name: "Comment" }), {
      target: { value: "Use a constant" },
    });
    fireEvent.click(within(panel).getByRole("button", { name: "Comment" }));
    first.unmount();

    after = "a2";
    render(<ChatPane taskId="t-remount" agent="codex" folders={["/wt/a"]} />);
    panel = await openPanel();
    const outdated = within(panel).getByRole("region", { name: "Comments on outdated changes" });
    expect(outdated).toHaveTextContent("/wt/a/x.ts:1 · Use a constant");
    fireEvent.click(within(outdated).getByRole("button", { name: "Discard" }));

    expect(within(panel).queryByRole("button", { name: /Send/ })).toBeNull();
  });
});

describe("Markdown previews", () => {
  const plan =
    "# Ship previews\n\nCards first.\n\n## Steps\n\n1. Build\n2. Test\n3. Ship\n4. Celebrate\n\n## Risks\n\nNone.";

  it("shows a card for referenced Markdown files and opens the rich preview over the chat", async () => {
    mocks.invoke.mockImplementation((command: string, args: { path?: string }) => {
      if (command === "chat_open")
        return Promise.resolve(
          snapshot({
            items: [
              {
                id: "a",
                kind: "assistant",
                text: "Wrote [the plan](docs/plan.md); `missing.md` is next.",
              },
            ],
          })
        );
      if (command === "chat_read_markdown")
        return args.path === "docs/plan.md"
          ? Promise.resolve({ path: "/wt/a/docs/plan.md", text: plan })
          : Promise.reject("File not found: missing.md");
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);

    const card = await screen.findByRole("button", { name: "Preview Ship previews" });
    expect(card).toHaveTextContent("docs/plan.md");
    expect(card).toHaveTextContent("Cards first.Steps1. Build2. Test3. Ship");
    expect(card).not.toHaveTextContent("Celebrate");
    expect(mocks.invoke).toHaveBeenCalledWith("chat_read_markdown", {
      folders: ["/wt/a"],
      base: null,
      path: "missing.md",
    });
    expect(screen.getAllByRole("button", { name: /^Preview / })).toHaveLength(1);

    fireEvent.click(card);
    const panel = await screen.findByRole("region", { name: "Preview of Ship previews" });
    expect(within(panel).getByRole("heading", { level: 2, name: "Steps" })).toBeInTheDocument();
    expect(within(panel).getByRole("navigation", { name: "Outline" })).toHaveTextContent(
      "Ship previewsStepsRisks"
    );

    fireEvent.keyDown(document, { key: "Escape" });
    expect(screen.queryByRole("region", { name: /Preview of/ })).toBeNull();

    fireEvent.click(screen.getByRole("link", { name: "the plan" }));
    expect(await screen.findByRole("region", { name: "Preview of Ship previews" })).toBeVisible();
  });

  it("opens linked source files in a highlighted preview scrolled to the cited line", async () => {
    const scrollIntoView = vi.fn();
    Element.prototype.scrollIntoView = scrollIntoView;
    mocks.invoke.mockImplementation((command: string, args: { path?: string }) => {
      if (command === "chat_open")
        return Promise.resolve(
          snapshot({
            items: [
              {
                id: "a",
                kind: "assistant",
                text: "See [main.ts:2](src/main.ts:2) and [gone](src/gone.ts).",
              },
            ],
          })
        );
      if (command === "chat_read_file")
        return args.path === "src/main.ts"
          ? Promise.resolve({
              path: "/wt/a/src/main.ts",
              content: { kind: "text", text: "const a = 1;\nexport default a;" },
            })
          : Promise.reject("File not found: src/gone.ts");
      return Promise.resolve(undefined);
    });
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);

    fireEvent.click(await screen.findByRole("link", { name: "src/main.ts:2" }));
    const panel = await screen.findByRole("region", { name: "Preview of main.ts" });
    await waitFor(() => expect(panel).toHaveTextContent("1const a = 1;2export default a;"));
    expect(panel).toHaveTextContent("src/main.ts");
    expect(mocks.invoke).toHaveBeenCalledWith("chat_read_file", {
      folders: ["/wt/a"],
      base: null,
      path: "src/main.ts",
    });
    expect(panel.querySelector(".diff-selected")).toHaveTextContent("2export default a;");
    expect(scrollIntoView).toHaveBeenCalledWith({ block: "center" });

    fireEvent.keyDown(document, { key: "Escape" });
    fireEvent.click(screen.getByRole("link", { name: "gone" }));
    const missing = await screen.findByRole("region", { name: "Preview of gone.ts" });
    expect(await within(missing).findByRole("alert")).toHaveTextContent("File not found");
  });

  it("brings back an unsaved file edit when the chat is shown again", async () => {
    Element.prototype.scrollIntoView = vi.fn();
    let onDisk = "const a = 1;\n";
    mocks.invoke.mockImplementation(
      (command: string, args: { original?: string; text?: string }) => {
        if (command === "chat_open")
          return Promise.resolve(
            snapshot({
              items: [{ id: "a", kind: "assistant", text: "See [main.ts](src/main.ts)." }],
            })
          );
        if (command === "chat_read_file")
          return Promise.resolve({
            path: "/wt/a/src/main.ts",
            content: { kind: "text", text: onDisk },
          });
        if (command === "chat_write_file") {
          onDisk = args.text!;
          return Promise.resolve({
            path: "/wt/a/src/main.ts",
            content: { kind: "text", text: onDisk },
          });
        }
        return Promise.resolve(undefined);
      }
    );
    const pane = (tab?: string) => (
      <ChatPane taskId="kept-edit" agent="claude" tab={tab} folders={["/wt/a"]} />
    );
    const first = render(pane());
    fireEvent.click(await screen.findByRole("link", { name: "src/main.ts" }));
    const panel = await screen.findByRole("region", { name: "Preview of main.ts" });
    fireEvent.click(await within(panel).findByRole("button", { name: "Edit file" }));
    fireEvent.change(within(panel).getByRole("textbox", { name: "File contents" }), {
      target: { value: "const a = 2;\n" },
    });
    first.unmount();

    const otherTab = render(pane("other"));
    await screen.findByRole("link", { name: "src/main.ts" });
    expect(screen.queryByRole("region", { name: /Preview of/ })).toBeNull();
    otherTab.unmount();

    const second = render(pane());
    const kept = await screen.findByRole("region", { name: "Preview of main.ts" });
    expect(within(kept).getByRole("textbox", { name: "File contents" })).toHaveValue(
      "const a = 2;\n"
    );
    fireEvent.click(await within(kept).findByRole("button", { name: "Save" }));
    await waitFor(() => expect(onDisk).toBe("const a = 2;\n"));
    expect(mocks.invoke).toHaveBeenCalledWith(
      "chat_write_file",
      expect.objectContaining({ original: "const a = 1;\n", text: "const a = 2;\n" })
    );
    second.unmount();

    render(pane());
    await screen.findByRole("link", { name: "src/main.ts" });
    expect(screen.queryByRole("region", { name: /Preview of/ })).toBeNull();
  });

  it("forgets an unsaved file edit once it is discarded", async () => {
    Element.prototype.scrollIntoView = vi.fn();
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open")
        return Promise.resolve(
          snapshot({
            items: [{ id: "a", kind: "assistant", text: "See [main.ts](src/main.ts)." }],
          })
        );
      if (command === "chat_read_file")
        return Promise.resolve({
          path: "/wt/a/src/main.ts",
          content: { kind: "text", text: "const a = 1;\n" },
        });
      return Promise.resolve(undefined);
    });
    const pane = () => <ChatPane taskId="discarded-edit" agent="claude" folders={["/wt/a"]} />;
    const first = render(pane());
    fireEvent.click(await screen.findByRole("link", { name: "src/main.ts" }));
    const panel = await screen.findByRole("region", { name: "Preview of main.ts" });
    fireEvent.click(await within(panel).findByRole("button", { name: "Edit file" }));
    fireEvent.change(within(panel).getByRole("textbox", { name: "File contents" }), {
      target: { value: "const a = 2;\n" },
    });
    fireEvent.click(within(panel).getByRole("button", { name: "Close preview" }));
    fireEvent.click(within(panel).getByRole("button", { name: "Discard" }));
    first.unmount();

    render(pane());
    await screen.findByRole("link", { name: "src/main.ts" });
    expect(screen.queryByRole("region", { name: /Preview of/ })).toBeNull();
  });

  it("previews a pending plan and approves it from the preview", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      command === "chat_open"
        ? Promise.resolve(
            snapshot({
              items: [{ id: "p", kind: "notice", title: "Plan", text: plan }],
              pending: [
                {
                  id: "r1",
                  title: "Claude's plan is ready",
                  detail: plan,
                  format: "markdown",
                  kind: "approval",
                  decisions: [
                    { id: "allow", label: "Approve plan" },
                    { id: "deny", label: "Keep planning" },
                  ],
                },
              ],
            })
          )
        : Promise.resolve(undefined)
    );
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);

    const cards = await screen.findAllByRole("button", { name: "Preview Ship previews" });
    expect(cards).toHaveLength(1);
    fireEvent.click(cards[0]);
    const panel = screen.getByRole("region", { name: "Preview of Ship previews" });
    fireEvent.click(within(panel).getByRole("button", { name: "Approve plan" }));

    await waitFor(() => expect(screen.queryByRole("region", { name: /Preview of/ })).toBeNull());
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_respond", {
        generation: 3,
        taskId: "t1",
        agent: "claude",
        requestId: "r1",
        response: { decision: "allow" },
      })
    );
  });

  const pendingPlan = () =>
    snapshot({
      status: { kind: "busy" },
      items: [{ id: "p", kind: "notice", title: "Plan", text: plan }],
      pending: [
        {
          id: "r1",
          title: "Claude's plan is ready",
          detail: plan,
          format: "markdown",
          kind: "approval",
          feedback: true,
          editablePlan: true,
          decisions: [
            { id: "allow", label: "Approve plan" },
            { id: "deny", label: "Keep planning" },
          ],
        },
      ],
    });

  const openPendingPlan = async () => {
    render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a", "/wt/b"]} />);
    fireEvent.click(await screen.findByRole("button", { name: "Preview Ship previews" }));
    return screen.getByRole("region", { name: "Preview of Ship previews" });
  };

  it("keeps edited markdown after closing the preview and approves it from the card", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? pendingPlan() : undefined)
    );
    const panel = await openPendingPlan();
    fireEvent.click(within(panel).getByRole("button", { name: "Edit plan" }));
    const edited = "# Revised plan\n\n1. Test first";
    fireEvent.change(within(panel).getByRole("textbox", { name: "Plan markdown" }), {
      target: { value: edited },
    });
    fireEvent.click(within(panel).getByRole("button", { name: "Preview plan" }));
    expect(within(panel).getByRole("heading", { name: "Revised plan", level: 1 })).toBeVisible();
    fireEvent.click(within(panel).getByRole("button", { name: "Close preview" }));
    fireEvent.click(screen.getByRole("button", { name: "Preview Revised plan" }));
    expect(screen.getByRole("region", { name: "Preview of Revised plan" })).toHaveTextContent(
      "Test first"
    );
    fireEvent.keyDown(document, { key: "Escape" });
    fireEvent.keyDown(screen.getByRole("region", { name: "Claude's plan is ready" }), {
      key: "Enter",
    });
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_respond", {
        generation: 3,
        taskId: "t1",
        agent: "claude",
        requestId: "r1",
        response: { decision: "allow", plan: edited },
      })
    );
  });

  it("rejects a plan with feedback without approving the edited input", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? pendingPlan() : undefined)
    );
    const panel = await openPendingPlan();
    fireEvent.change(
      within(panel).getByRole("textbox", { name: "Rejection feedback (optional)" }),
      { target: { value: "Include rollback steps" } }
    );
    fireEvent.click(within(panel).getByRole("button", { name: "Keep planning" }));
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_respond", {
        generation: 3,
        taskId: "t1",
        agent: "claude",
        requestId: "r1",
        response: { decision: "deny", message: "Include rollback steps" },
      })
    );
  });

  it("blocks approving an empty plan while allowing feedback", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      Promise.resolve(command === "chat_open" ? pendingPlan() : undefined)
    );
    const panel = await openPendingPlan();
    fireEvent.click(within(panel).getByRole("button", { name: "Edit plan" }));
    fireEvent.change(within(panel).getByRole("textbox", { name: "Plan markdown" }), {
      target: { value: " " },
    });
    expect(within(panel).getByRole("button", { name: "Approve plan" })).toBeDisabled();
    expect(
      within(panel).getByRole("button", { name: "Approve in new conversation" })
    ).toBeDisabled();
    expect(within(panel).getByRole("button", { name: "Keep planning" })).toBeEnabled();
  });

  it("opens a fresh conversation with the edited plan as its first message", async () => {
    mocks.invoke.mockImplementation((command: string, args: { mode?: string }) => {
      if (command === "chat_open")
        return Promise.resolve(
          args.mode === "fresh" ? snapshot({ generation: 4, items: [] }) : pendingPlan()
        );
      return Promise.resolve(undefined);
    });
    const panel = await openPendingPlan();
    fireEvent.click(within(panel).getByRole("button", { name: "Edit plan" }));
    fireEvent.change(within(panel).getByRole("textbox", { name: "Plan markdown" }), {
      target: { value: "# Approved\n\nTest first" },
    });
    fireEvent.click(within(panel).getByRole("button", { name: "Approve in new conversation" }));
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("chat_send", {
        taskId: "t1",
        agent: "claude",
        text: "Implement the following approved plan:\n\n# Approved\n\nTest first",
        images: [],
      })
    );
    expect(mocks.invoke).toHaveBeenCalledWith(
      "chat_open",
      expect.objectContaining({
        mode: "fresh",
        folders: ["/wt/a", "/wt/b"],
        conversation: undefined,
        handoffFrom: undefined,
      })
    );
    expect(mocks.invoke).not.toHaveBeenCalledWith("chat_respond", expect.anything());
    expect(screen.queryByRole("region", { name: /Preview of/ })).toBeNull();
  });

  it("keeps the preview and feedback available when responding fails", async () => {
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "chat_open") return Promise.resolve(pendingPlan());
      if (command === "chat_respond") return Promise.reject("Could not send response");
      return Promise.resolve(undefined);
    });
    const panel = await openPendingPlan();
    fireEvent.change(
      within(panel).getByRole("textbox", { name: "Rejection feedback (optional)" }),
      { target: { value: "Include rollback steps" } }
    );
    fireEvent.click(within(panel).getByRole("button", { name: "Keep planning" }));
    expect(await within(panel).findByRole("alert")).toHaveTextContent("Could not send response");
    expect(
      within(panel).getByRole("textbox", { name: "Rejection feedback (optional)" })
    ).toHaveValue("Include rollback steps");
    expect(within(panel).getByRole("button", { name: "Keep planning" })).toBeEnabled();
  });

  it("retains the approved markdown and shows an error if the first message fails", async () => {
    mocks.invoke.mockImplementation((command: string, args: { mode?: string }) => {
      if (command === "chat_open")
        return Promise.resolve(
          args.mode === "fresh" ? snapshot({ generation: 4, items: [] }) : pendingPlan()
        );
      if (command === "chat_send") return Promise.reject("Could not send approved plan");
      return Promise.resolve(undefined);
    });
    const panel = await openPendingPlan();
    fireEvent.click(within(panel).getByRole("button", { name: "Edit plan" }));
    fireEvent.change(within(panel).getByRole("textbox", { name: "Plan markdown" }), {
      target: { value: "# Revised\n\nPreserve the data" },
    });
    fireEvent.click(within(panel).getByRole("button", { name: "Approve in new conversation" }));
    const retained = await screen.findByRole("region", { name: "Preview of Revised" });
    expect(await within(retained).findByRole("alert")).toHaveTextContent(
      "Could not send approved plan"
    );
    expect(within(retained).getByText("Preserve the data")).toBeVisible();
    expect(mocks.invoke).not.toHaveBeenCalledWith("chat_respond", expect.anything());
  });

  it("does not send the plan after leaving the pane during a fresh launch", async () => {
    let finishOpen: (value: ReturnType<typeof snapshot>) => void = () => undefined;
    mocks.invoke.mockImplementation((command: string, args: { mode?: string }) => {
      if (command === "chat_open")
        return args.mode === "fresh"
          ? new Promise((resolve) => {
              finishOpen = resolve;
            })
          : Promise.resolve(pendingPlan());
      return Promise.resolve(undefined);
    });
    const view = render(<ChatPane taskId="t1" agent="claude" folders={["/wt/a"]} />);
    fireEvent.click(await screen.findByRole("button", { name: "Approve in new conversation" }));
    view.unmount();
    await act(async () => finishOpen(snapshot({ generation: 4, items: [] })));
    expect(mocks.invoke).not.toHaveBeenCalledWith("chat_send", expect.anything());
  });

  it("does not send the plan if opening the new conversation fails", async () => {
    mocks.invoke.mockImplementation((command: string, args: { mode?: string }) => {
      if (command === "chat_open")
        return args.mode === "fresh"
          ? Promise.reject("Could not launch Claude")
          : Promise.resolve(pendingPlan());
      return Promise.resolve(undefined);
    });
    const panel = await openPendingPlan();
    fireEvent.click(within(panel).getByRole("button", { name: "Approve in new conversation" }));
    expect(await screen.findByRole("region", { name: "Preview of Ship previews" })).toBeVisible();
    await waitFor(() =>
      expect(
        within(screen.getByRole("region", { name: "Preview of Ship previews" })).getByRole("alert")
      ).toHaveTextContent("Could not launch Claude")
    );
    expect(mocks.invoke).not.toHaveBeenCalledWith("chat_send", expect.anything());
    expect(mocks.invoke).not.toHaveBeenCalledWith("chat_respond", expect.anything());
  });
});
