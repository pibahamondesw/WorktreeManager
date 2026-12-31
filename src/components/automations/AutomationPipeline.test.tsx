// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { invoke } from "@tauri-apps/api/core";
import { AutomationPipeline } from "./AutomationPipeline";
import { AutomationDetail } from "./AutomationDetail";
import { OpenConversationContext } from "./openConversation";
import {
  AutomationItem,
  AutomationRun,
  AutomationSummary,
  PipelineStep,
  StepAttempt,
  StepReceipt,
} from "../../services/automations";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const STEPS: PipelineStep[] = [
  {
    id: "implement",
    label: "Implement",
    next: null,
    onFail: "fail",
    kind: {
      agent: {
        agent: { id: "claude", model: "opus", effort: "high" },
        skill: "implement",
        prompt: null,
        onReject: null,
      },
    },
  },
  {
    id: "verify",
    label: "verify",
    next: null,
    onFail: { goto: { step: "implement", max: { count: 3 } } },
    kind: { command: { command: ["scripts/verify", "--fast"], repo: "app" } },
  },
  { id: "checks", label: "checks", next: null, onFail: "block", kind: { wait: { signal: "ci" } } },
  {
    id: "approve",
    label: "approve",
    next: null,
    onFail: "fail",
    kind: { approval: { title: "Ship it?", detail: "Check the diff", onReject: "defer" } },
  },
  {
    id: "ship",
    label: "ship",
    next: null,
    onFail: "fail",
    kind: { publish: [{ effect: "git.push", repo: "app" }, { effect: "github.pr_create" }] },
  },
];

const attempt = (step: string, overrides: Partial<StepAttempt> = {}): StepAttempt => ({
  step,
  attempt: 1,
  status: "succeeded",
  process_end: null,
  exit_code: null,
  outcome: null,
  stage: null,
  verdict: null,
  cause: null,
  head: null,
  session_id: null,
  conversation_id: null,
  ...overrides,
});

const item = (id: string, overrides: Partial<AutomationItem> = {}): AutomationItem => ({
  id,
  title: null,
  status: "active",
  phase: null,
  steps: [],
  ...overrides,
});

const run = (id: string, overrides: Partial<AutomationRun> = {}): AutomationRun => ({
  id,
  trigger: { source: "manual", scheduled_for: null, test: false },
  status: "completed",
  skip_reason: null,
  failure_reason: null,
  outcome: "reported",
  claimed_at_ms: 1_000,
  ended_at_ms: 6_000,
  items: [],
  ...overrides,
});

const page = (...runs: AutomationRun[]) => ({ runs, next_before: null });

/** Answers the runs list with `runs` and every receipt read with `receipt`. */
const answer = (runs: ReturnType<typeof page>, receipt: StepReceipt | Error | null = null) =>
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command !== "automation_step_receipt") return runs;
    if (receipt instanceof Error) throw receipt.message;
    return receipt;
  });

const node = (label: string) => screen.getByRole("button", { name: new RegExp(`^${label}`) });

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});
beforeEach(() => vi.mocked(invoke).mockReset());

it("lists the permission requests the selected run captured", async () => {
  vi.mocked(invoke).mockResolvedValue(
    page(
      run("1761800000002-bbbbbbbb", {
        items: [item("routine", { steps: [attempt("implement")] })],
        permission_requests: [
          {
            step: "implement",
            attempt: 1,
            tool: "Bash",
            input: { command: "gh pr list" },
            resolution: "denied",
          },
          { step: "implement", attempt: 1, tool: "Allow?", input: "fetch", resolution: "allowed" },
          { step: "implement", attempt: 1, tool: "Ask", input: null, resolution: "denied" },
        ],
      })
    )
  );
  render(<AutomationPipeline name="babysitter" steps={STEPS} />);

  const section = await screen.findByRole("region", { name: "Permission requests" });
  expect(within(section).getByText('{"command":"gh pr list"}')).toHaveClass("font-mono");
  expect(within(section).getByText("fetch")).toBeInTheDocument();
  expect(within(section).getByText("—")).toBeInTheDocument();
  expect(within(section).getByText("allowed")).toBeInTheDocument();
});

it("opens the conversation of a step's latest agent attempt in the run's task", async () => {
  vi.mocked(invoke).mockResolvedValue(
    page(
      run("1761800000002-bbbbbbbb", {
        task_id: "t1",
        items: [
          item("routine", {
            steps: [attempt("implement", { session_id: "s1", conversation_id: "c1" })],
          }),
        ],
      })
    )
  );
  const openConversation = vi.fn().mockReturnValueOnce(true).mockReturnValueOnce(false);
  render(
    <OpenConversationContext.Provider value={openConversation}>
      <AutomationPipeline name="babysitter" steps={STEPS} />
    </OpenConversationContext.Provider>
  );
  fireEvent.click(await screen.findByRole("button", { name: /^Implement/ }));
  const open = screen.getByRole("button", { name: "Open conversation" });

  fireEvent.click(open);
  expect(openConversation).toHaveBeenCalledWith({
    taskId: "t1",
    agent: "claude",
    conversationId: "c1",
  });
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  fireEvent.click(open);
  expect(screen.getByRole("alert")).toHaveTextContent("The task of this run no longer exists");

  fireEvent.click(node("verify"));
  expect(screen.queryByRole("button", { name: "Open conversation" })).not.toBeInTheDocument();
});

it("shows the reply of an agent step without a task instead of opening a conversation", async () => {
  const taskless: PipelineStep[] = [
    { ...STEPS[0], task: "none" },
    { ...STEPS[1], task: "none" },
  ];
  vi.mocked(invoke).mockResolvedValue(
    page(
      run("1761800000002-bbbbbbbb", {
        task_id: "t1",
        items: [
          item("routine", {
            steps: [
              attempt("implement", {
                session_id: "s1",
                conversation_id: "c1",
                reply: "Use app and api",
              }),
              attempt("verify"),
            ],
          }),
        ],
      })
    )
  );
  render(
    <OpenConversationContext.Provider value={vi.fn()}>
      <AutomationPipeline name="babysitter" steps={taskless} />
    </OpenConversationContext.Provider>
  );
  fireEvent.click(await screen.findByRole("button", { name: /^Implement/ }));

  expect(screen.queryByRole("button", { name: "Open conversation" })).not.toBeInTheDocument();
  expect(screen.getByText("Use app and api")).toBeInTheDocument();
  expect(screen.getByText("None: works in a scratch directory of the run")).toBeInTheDocument();

  fireEvent.click(node("verify"));
  expect(screen.queryByText("Repository")).not.toBeInTheDocument();
  expect(screen.queryByText("Reply")).not.toBeInTheDocument();
});

it("shows the definition graph when there are no runs", async () => {
  vi.mocked(invoke).mockResolvedValue(page());
  const { container } = render(<AutomationPipeline name="babysitter" steps={STEPS} />);
  expect(await screen.findByText("No runs yet: showing the definition")).toBeInTheDocument();
  expect(within(node("Implement")).getByText("not started")).toBeInTheDocument();
  expect(within(node("Implement")).getByText("claude · implement")).toBeInTheDocument();
  expect(
    container.querySelector('[data-edge="verify → implement on fail (max 3)"]')
  ).not.toHaveAttribute("data-taken");
  const jumps = screen.getByRole("list", { name: "Jumps" });
  expect(within(jumps).getByText("on fail")).toBeInTheDocument();
  expect(within(jumps).queryByText(/taken/)).not.toBeInTheDocument();
});

it("draws the path an item took, with each loop's rounds", async () => {
  vi.mocked(invoke).mockResolvedValue(
    page(
      run("1761800000002-bbbbbbbb", {
        status: "running",
        items: [
          item("pr-1", {
            phase: "checks",
            steps: [
              attempt("implement"),
              attempt("verify", { status: "failed" }),
              attempt("implement", { attempt: 2 }),
              attempt("verify", { attempt: 2 }),
              attempt("lint"),
              attempt("checks", { status: "waiting" }),
            ],
          }),
          item("pr-2", { steps: [attempt("implement", { status: "running" })] }),
        ],
      })
    )
  );
  const { container } = render(<AutomationPipeline name="babysitter" steps={STEPS} />);

  const jumps = await screen.findByRole("list", { name: "Jumps" });
  expect(within(jumps).getByText("verify → implement")).toHaveClass("text-text-primary");
  expect(within(jumps).getByText("max 3")).toBeInTheDocument();
  expect(within(jumps).getByText("taken ×1")).toBeInTheDocument();
  const loop = container.querySelector('[data-edge="verify → implement on fail (max 3)"]');
  expect(loop).toHaveAttribute("data-taken", "1");
  expect(within(node("checks")).getByText("waiting")).toBeInTheDocument();
  expect(node("checks")).toHaveAttribute("aria-current", "step");
  const connectors = container.querySelectorAll("[data-taken='true']");
  expect(connectors).toHaveLength(1);
  expect(screen.getByText("Also ran steps no longer in the definition: lint")).toBeInTheDocument();

  fireEvent.change(screen.getByRole("combobox", { name: "Item" }), { target: { value: "pr-2" } });
  expect(within(jumps).getByText("not taken")).toBeInTheDocument();
  expect(loop).toHaveClass("opacity-40");
  expect(container.querySelectorAll("[data-taken='true']")).toHaveLength(0);
  expect(screen.queryByText(/no longer in the definition/)).not.toBeInTheDocument();
});

it("defaults to the newest run with items and shows each step's latest attempt", async () => {
  vi.mocked(invoke).mockResolvedValue(
    page(
      run("1761800000003-cccccccc", { status: "skipped", skip_reason: "paused" }),
      run("1761800000002-bbbbbbbb", {
        items: [
          item("pr-1", {
            title: "PR #1",
            phase: "verify",
            steps: [
              attempt("implement"),
              attempt("verify", { status: "failed", exit_code: 1 }),
              attempt("verify", { attempt: 2, status: "running" }),
            ],
          }),
          item("pr-2", {
            status: "completed",
            steps: [attempt("implement", { status: "rejected" })],
          }),
        ],
      })
    )
  );
  render(<AutomationPipeline name="babysitter" steps={STEPS} />);

  expect(await within(node("verify")).findByText("running")).toBeInTheDocument();
  expect(screen.getByRole("combobox", { name: "Run" })).toHaveValue("1761800000002-bbbbbbbb");
  expect(node("verify")).toHaveAttribute("aria-current", "step");
  expect(within(node("verify")).getByText("×2")).toBeInTheDocument();
  expect(within(node("Implement")).getByText("succeeded")).toBeInTheDocument();

  fireEvent.change(screen.getByRole("combobox", { name: "Item" }), { target: { value: "pr-2" } });
  expect(within(node("Implement")).getByText("rejected")).toBeInTheDocument();
  expect(within(node("verify")).getByText("not started")).toBeInTheDocument();

  fireEvent.change(screen.getByRole("combobox", { name: "Run" }), {
    target: { value: "1761800000003-cccccccc" },
  });
  expect(screen.queryByRole("combobox", { name: "Item" })).not.toBeInTheDocument();
  expect(within(node("Implement")).getByText("not started")).toBeInTheDocument();
});

it("names the item a step of the routine defined", async () => {
  vi.mocked(invoke).mockResolvedValue(
    page(
      run("1761800000002-bbbbbbbb", {
        items: [
          item("routine", {
            steps: [attempt("implement")],
            defined: { id: "unit-7", version: "3", title: "Fix unit" },
          }),
        ],
      }),
      run("1761800000001-aaaaaaaa", {
        items: [item("routine", { defined: { id: "unit-6", version: "2" } })],
      })
    )
  );
  render(<AutomationPipeline name="queue" steps={STEPS} />);

  expect(await screen.findByText("Item unit-7 · Fix unit")).toHaveAttribute("title", "Version 3");
  fireEvent.change(screen.getByRole("combobox", { name: "Run" }), {
    target: { value: "1761800000001-aaaaaaaa" },
  });
  expect(screen.getByText("Item unit-6")).toBeInTheDocument();
});

it("moves between steps with the keyboard and opens what each kind has", async () => {
  answer(
    page(
      run("1761800000001-aaaaaaaa", {
        items: [
          item("only", {
            steps: [
              attempt("implement", { session_id: "s-1", conversation_id: "c-1" }),
              attempt("verify", { status: "failed", exit_code: 2, cause: "timeout" }),
              attempt("ship", {
                effects: [
                  {
                    effect: "git.push",
                    status: "staged",
                    detail: "Push wtm/x of app to origin",
                    reference: null,
                    warnings: [],
                  },
                  {
                    effect: "github.pr_create",
                    status: "executed",
                    detail: "Opened #7",
                    reference: "https://github.com/o/r/pull/7",
                    warnings: ["archive_note did not complete"],
                  },
                ],
              }),
            ],
          }),
        ],
      })
    )
  );
  render(
    <AutomationPipeline name="babysitter" steps={STEPS} repos={[{ id: "app", name: "web-app" }]} />
  );
  await within(node("verify")).findByText("failed");
  expect(screen.queryByRole("combobox", { name: "Item" })).not.toBeInTheDocument();

  const first = node("Implement");
  expect(first).toHaveAttribute("tabindex", "0");
  fireEvent.click(first);
  let detail = screen.getByRole("region", { name: "Step Implement" });
  expect(within(detail).getByText("claude · opus · high")).toBeInTheDocument();
  expect(within(detail).getByText("s-1")).toBeInTheDocument();
  expect(within(detail).getByText("c-1")).toBeInTheDocument();
  fireEvent.click(first);
  expect(screen.queryByRole("region")).not.toBeInTheDocument();

  first.focus();
  fireEvent.keyDown(first, { key: "ArrowUp" });
  expect(first).toHaveFocus();
  fireEvent.keyDown(first, { key: "ArrowDown" });
  expect(node("verify")).toHaveFocus();
  expect(node("verify")).toHaveAttribute("tabindex", "0");
  fireEvent.click(node("verify"));
  detail = screen.getByRole("region", { name: "Step verify" });
  expect(within(detail).getByText("scripts/verify --fast")).toBeInTheDocument();
  expect(within(detail).getByText("web-app")).toBeInTheDocument();
  expect(await within(detail).findByText("Log and receipt")).toBeInTheDocument();
  expect(within(detail).getByText("Not recorded for this run yet")).toBeInTheDocument();
  expect(within(detail).getByText("failed · attempt 1")).toBeInTheDocument();
  expect(within(detail).getByText("2")).toBeInTheDocument();
  expect(within(detail).getByText("timeout")).toBeInTheDocument();
  expect(within(detail).getByText("goto implement (max 3)")).toBeInTheDocument();

  fireEvent.keyDown(node("verify"), { key: "End" });
  expect(node("ship")).toHaveFocus();
  fireEvent.click(node("ship"));
  detail = screen.getByRole("region", { name: "Step ship" });
  expect(within(detail).getByText("git.push, github.pr_create")).toBeInTheDocument();
  expect(within(detail).getByText("1. git.push")).toBeInTheDocument();
  expect(within(detail).getByText("staged · Push wtm/x of app to origin")).toBeInTheDocument();
  expect(
    within(detail).getByText(
      "executed · Opened #7 · https://github.com/o/r/pull/7 · warning: archive_note did not complete"
    )
  ).toBeInTheDocument();
  fireEvent.keyDown(node("ship"), { key: "ArrowDown" });
  expect(node("ship")).toHaveFocus();
  fireEvent.keyDown(node("ship"), { key: "ArrowUp" });
  expect(node("approve")).toHaveFocus();
  fireEvent.click(node("approve"));
  detail = screen.getByRole("region", { name: "Step approve" });
  expect(within(detail).getByText("Check the diff")).toBeInTheDocument();
  expect(within(detail).getByText("Inbox entry")).toBeInTheDocument();
  expect(within(detail).getByText("defer")).toBeInTheDocument();

  fireEvent.keyDown(node("approve"), { key: "ArrowUp" });
  fireEvent.click(node("checks"));
  detail = screen.getByRole("region", { name: "Step checks" });
  expect(within(detail).getByText("Signal ci")).toBeInTheDocument();
  fireEvent.keyDown(node("checks"), { key: "Home" });
  expect(node("Implement")).toHaveFocus();
  fireEvent.keyDown(node("Implement"), { key: "a" });
  expect(node("Implement")).toHaveFocus();
});

const RECEIPT: StepReceipt = {
  receipt: {
    attempt: 1,
    process_end: "exited",
    exit_code: 1,
    duration_ms: 2_400,
    fingerprint: null,
  },
  reused: false,
  log: "1 offense detected\n",
  log_truncated: false,
};

const commandRun = (...steps: StepAttempt[]) =>
  page(run("1761800000001-aaaaaaaa", { items: [item("pr-1", { steps })] }));

it("shows a command attempt's receipt and the end of its log", async () => {
  answer(commandRun(attempt("verify", { status: "failed", exit_code: 1 })), RECEIPT);
  render(<AutomationPipeline name="babysitter" steps={STEPS} />);
  fireEvent.click(await screen.findByRole("button", { name: /^verify/ }));
  const detail = screen.getByRole("region", { name: "Step verify" });

  const log = await within(detail).findByLabelText("Command log");
  expect(log).toHaveTextContent("1 offense detected");
  expect(log).toHaveClass("font-mono", "select-text", "overflow-auto", "max-h-64");
  expect(within(detail).getByText("Log")).toBeInTheDocument();
  expect(within(detail).getByText("exit 1 · 2s")).toBeInTheDocument();
  expect(within(detail).getByText("Not bound")).toBeInTheDocument();
  expect(within(detail).getByText("No")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("automation_step_receipt", {
    name: "babysitter",
    runId: "1761800000001-aaaaaaaa",
    item: "pr-1",
    step: "verify",
    attempt: 1,
  });
});

it("shows a reused receipt's fingerprint and a truncated log", async () => {
  answer(commandRun(attempt("verify", { attempt: 3, status: "skipped" })), {
    receipt: {
      ...RECEIPT.receipt,
      process_end: "timed_out",
      exit_code: null,
      fingerprint: {
        head: "0123456789abcdef",
        branch: "wtm/pr-1",
        index: "i",
        worktree: "fedcba9876543210",
      },
    },
    reused: true,
    log: "",
    log_truncated: true,
  });
  render(<AutomationPipeline name="babysitter" steps={STEPS} />);
  fireEvent.click(await screen.findByRole("button", { name: /^verify/ }));
  const detail = screen.getByRole("region", { name: "Step verify" });

  expect(await within(detail).findByText("Log (last 64 KB)")).toBeInTheDocument();
  expect(within(detail).getByLabelText("Command log")).toHaveTextContent("No output");
  expect(within(detail).getByText("timed out · 2s")).toBeInTheDocument();
  expect(within(detail).getByText("wtm/pr-1 · 0123456 · fedcba98")).toBeInTheDocument();
  expect(within(detail).getByText("Yes, from attempt 1")).toBeInTheDocument();
});

it("shows why a receipt could not be read", async () => {
  answer(
    commandRun(attempt("verify", { status: "failed" })),
    new Error("receipts/x.json is outside the run directory")
  );
  render(<AutomationPipeline name="babysitter" steps={STEPS} />);
  fireEvent.click(await screen.findByRole("button", { name: /^verify/ }));
  const detail = screen.getByRole("region", { name: "Step verify" });

  expect(
    await within(detail).findByText("receipts/x.json is outside the run directory")
  ).toHaveClass("text-danger");
  expect(within(detail).queryByLabelText("Command log")).not.toBeInTheDocument();
});

it("shows an approval's title as the run rendered it", async () => {
  answer(
    commandRun(attempt("approve", { status: "waiting", wait: { title: "Ship babysitter?" } }))
  );
  render(<AutomationPipeline name="babysitter" steps={STEPS} />);
  fireEvent.click(await screen.findByRole("button", { name: /^approve/ }));
  const detail = screen.getByRole("region", { name: "Step approve" });

  expect(within(detail).getByText("Ship babysitter?")).toBeInTheDocument();
  expect(within(detail).queryByText("Ship it?")).not.toBeInTheDocument();
  expect(invoke).not.toHaveBeenCalledWith("automation_step_receipt", expect.anything());
});

it("shows the automation a call step runs, its inputs and the run it started", async () => {
  const call: PipelineStep = {
    id: "delegate",
    label: "delegate",
    next: null,
    onFail: "block",
    kind: { call: { automation: "implement-issue", inputs: { issue: "{item.data.issue}" } } },
  };
  const called = { automation: "implement-issue", run_id: "1761800000002-bbbbbbbb" };
  answer(commandRun(attempt("delegate", { status: "waiting", wait: { call: called } })));
  render(<AutomationPipeline name="babysitter" steps={[...STEPS, call]} />);
  const delegate = await screen.findByRole("button", { name: /^delegate/ });

  expect(delegate).toHaveTextContent("implement-issue run bbbbbbbb");
  fireEvent.click(delegate);
  const detail = screen.getByRole("region", { name: "Step delegate" });
  expect(within(detail).getByText("Input issue")).toBeInTheDocument();
  expect(within(detail).getByText("{item.data.issue}")).toBeInTheDocument();
  expect(within(detail).getByText("implement-issue run bbbbbbbb")).toBeInTheDocument();
});

it("shows the queue a select step takes its item from", async () => {
  const take = (id: string, exclusiveOn: string[]): PipelineStep => ({
    id,
    label: id,
    next: null,
    onFail: "fail",
    kind: { select: { source: { kind: "github" }, exclusiveOn } },
  });
  answer(page());
  render(
    <AutomationPipeline
      name="babysitter"
      steps={[take("take", ["files", "area"]), take("pick", [])]}
    />
  );
  const step = await screen.findByRole("button", { name: /^take/ });

  expect(step).toHaveTextContent("GitHub search");
  fireEvent.click(step);
  const detail = screen.getByRole("region", { name: "Step take" });
  expect(within(detail).getByText("Queue")).toBeInTheDocument();
  expect(within(detail).getByText("files, area")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: /^pick/ }));
  const other = screen.getByRole("region", { name: "Step pick" });
  expect(within(other).queryByText("Exclusive on")).not.toBeInTheDocument();
});

it("says when a noop attempt completes the item", async () => {
  const pick: PipelineStep = {
    id: "pick",
    label: "pick",
    next: null,
    onFail: "fail",
    onNoop: "complete",
    kind: { command: { command: ["scripts/pick.sh"], repo: "rails" } },
  };
  answer(page());
  render(<AutomationPipeline name="babysitter" steps={[pick]} />);
  fireEvent.click(await screen.findByRole("button", { name: /^pick/ }));

  const detail = screen.getByRole("region", { name: "Step pick" });
  expect(within(detail).getByText("On noop")).toBeInTheDocument();
  expect(within(detail).getByText("complete the item")).toBeInTheDocument();
});

it("says when a call step has not started its run yet", async () => {
  const call: PipelineStep = {
    id: "delegate",
    label: "delegate",
    next: null,
    onFail: "fail",
    kind: { call: { automation: "implement-issue", inputs: {} } },
  };
  answer(page());
  render(<AutomationPipeline name="babysitter" steps={[call]} />);
  const delegate = await screen.findByRole("button", { name: /^delegate/ });

  expect(delegate).toHaveTextContent("implement-issue");
  fireEvent.click(delegate);
  const detail = screen.getByRole("region", { name: "Step delegate" });
  expect(within(detail).getByText("Not recorded for this run yet")).toBeInTheDocument();
});

it("refreshes while the run is active and stops once it ends", async () => {
  vi.useFakeTimers();
  const live = run("1761800000001-aaaaaaaa", {
    status: "running",
    items: [
      item("only", { phase: "implement", steps: [attempt("implement", { status: "running" })] }),
    ],
  });
  const ended = {
    ...live,
    status: "completed" as const,
    items: [item("only", { status: "completed", steps: [attempt("implement")] })],
  };
  const pages = [page(live), page(ended)];
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === "automation_runs_list" ? pages.shift() : null
  );
  render(<AutomationPipeline name="babysitter" steps={STEPS} />);
  await act(async () => {});
  expect(screen.getByText("Live")).toBeInTheDocument();

  await act(async () => void vi.advanceTimersByTime(2000));
  expect(within(node("Implement")).getByText("succeeded")).toBeInTheDocument();
  expect(screen.queryByText("Live")).not.toBeInTheDocument();
  await act(async () => void vi.advanceTimersByTime(4000));
  const reads = vi.mocked(invoke).mock.calls.filter(([command]) => command !== "token_usage_run");
  expect(reads).toHaveLength(2);
});

it("shows load errors", async () => {
  vi.mocked(invoke).mockRejectedValueOnce("runs: permission denied");
  render(<AutomationPipeline name="babysitter" steps={STEPS} />);
  expect(await screen.findByText("runs: permission denied")).toHaveClass("select-text");
});

const summary = (definition: boolean): AutomationSummary => ({
  entry: {
    name: "babysitter",
    path: "/automations/babysitter/AUTOMATION.md",
    definition: definition
      ? {
          name: "babysitter",
          description: null,
          trigger: { manual: true, schedule: null },
          steps: STEPS,
        }
      : null,
    errors: definition
      ? []
      : [{ path: "/x", field: "steps", kind: "missing", message: "required" }],
    warnings: [],
  },
  state: null,
  stateError: null,
  latestRun: null,
});

it("is a tab of the automation detail", async () => {
  vi.mocked(invoke).mockResolvedValue(page());
  render(<AutomationDetail summary={summary(true)} editorApp="cursor" onChanged={() => {}} />);
  fireEvent.click(screen.getByRole("tab", { name: "Pipeline" }));
  expect(await screen.findByText("No runs yet: showing the definition")).toBeInTheDocument();
  expect(node("Implement")).toBeInTheDocument();

  cleanup();
  render(<AutomationDetail summary={summary(false)} editorApp="cursor" onChanged={() => {}} />);
  fireEvent.click(screen.getByRole("tab", { name: "Pipeline" }));
  expect(screen.getByText("Unavailable until the definition is valid")).toBeInTheDocument();
});

it("takes over an item's agent step, opens its conversation and hands it back with a note", async () => {
  let current = run("1761800000002-bbbbbbbb", {
    task_id: "t1",
    status: "running",
    outcome: null,
    items: [
      item("routine", {
        phase: "implement",
        steps: [attempt("implement", { status: "running", session_id: "s1" })],
      }),
    ],
  });
  const control = { automation: "babysitter", run_id: current.id, item: "routine" };
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === "automation_take_over") {
      current = {
        ...current,
        status: "completed",
        items: [{ ...current.items[0], status: "paused", cause: "human_takeover" }],
      };
      return {
        ...control,
        status: "paused",
        step: "implement",
        task_id: "t1",
        conversation_id: "c1",
      };
    }
    if (command === "automation_hand_back") return { ...control, status: "queued" };
    return page(current);
  });
  const openConversation = vi.fn().mockReturnValue(true);
  render(
    <OpenConversationContext.Provider value={openConversation}>
      <AutomationPipeline name="babysitter" steps={STEPS} />
    </OpenConversationContext.Provider>
  );

  fireEvent.click(await screen.findByRole("button", { name: "Take over" }));
  expect(await screen.findByText("Taken over")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("automation_take_over", {
    target: { name: "babysitter", runId: current.id, item: "routine", by: "user" },
  });
  expect(openConversation).toHaveBeenCalledWith({
    taskId: "t1",
    agent: "claude",
    conversationId: "c1",
  });
  expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
  fireEvent.change(screen.getByRole("textbox", { name: "Note for the next step" }), {
    target: { value: " Keep it small " },
  });
  fireEvent.click(screen.getByRole("button", { name: "Hand back" }));

  await act(async () => undefined);
  expect(invoke).toHaveBeenCalledWith("automation_hand_back", {
    target: { name: "babysitter", runId: current.id, item: "routine", by: "user" },
    note: "Keep it small",
  });
  expect(screen.getByRole("textbox", { name: "Note for the next step" })).toHaveValue("");
});

it("retries a failed item on the definition chosen and shows why an action was refused", async () => {
  const failed = run("1761800000002-bbbbbbbb", {
    task_id: "t1",
    status: "failed",
    outcome: null,
    items: [item("routine", { status: "failed", phase: "verify", steps: [attempt("verify")] })],
  });
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === "automation_retry") throw "The chosen definition has no step verify";
    if (command === "automation_take_over") return { status: "active" };
    return page(failed);
  });
  render(<AutomationPipeline name="babysitter" steps={STEPS} />);

  fireEvent.change(await screen.findByRole("combobox", { name: "Definition to retry with" }), {
    target: { value: "original" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));

  expect(await screen.findByText("The chosen definition has no step verify")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("automation_retry", {
    target: { name: "babysitter", runId: failed.id, item: "routine", by: "user" },
    definition: "original",
  });
  expect(screen.queryByRole("button", { name: "Take over" })).not.toBeInTheDocument();
});

it("says when a step taken over is still stopping", async () => {
  const blocked = run("1761800000002-bbbbbbbb", {
    task_id: "t1",
    outcome: "needs_attention",
    items: [item("routine", { status: "blocked", phase: "implement", steps: [] })],
  });
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === "automation_take_over" ? { status: "active" } : page(blocked)
  );
  render(<AutomationPipeline name="babysitter" steps={STEPS} />);

  fireEvent.click(await screen.findByRole("button", { name: "Take over" }));

  expect(
    await screen.findByText("The step is still stopping; it pauses once its turn ends")
  ).toBeInTheDocument();
});

it("offers to cancel an event queued for a slot", async () => {
  const queued = run("1761800000004-dddddddd", {
    status: "queued",
    skip_reason: "capped",
    outcome: null,
    items: [],
  });
  vi.mocked(invoke).mockResolvedValue(page(queued));

  render(<AutomationPipeline name="babysitter" steps={STEPS} />);

  expect(await screen.findByText(/Queued: capped/)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Cancel run" })).toBeInTheDocument();
  expect(screen.queryByText("Live")).not.toBeInTheDocument();
});

it("cancels an active run once the owner confirms and shows why a cancel was refused", async () => {
  let current = run("1761800000003-cccccccc", {
    status: "running",
    outcome: null,
    items: [item("routine", { phase: "checks", status: "waiting" })],
  });
  let refusal: string | null = "Run 1761800000003-cccccccc is completed";
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command !== "automation_cancel") return page(current);
    if (refusal) throw refusal;
    current = {
      ...current,
      status: "canceled",
      items: [{ ...current.items[0], status: "canceled" }],
    };
    return { automation: "babysitter", run_id: current.id, status: "canceled", items: ["routine"] };
  });
  render(<AutomationPipeline name="babysitter" steps={STEPS} />);

  const cancelRun = await screen.findByRole("button", { name: "Cancel run" });
  cancelRun.focus();
  fireEvent.click(cancelRun);
  fireEvent.click(screen.getByRole("button", { name: "Keep run" }));
  expect(cancelRun).toHaveFocus();
  expect(invoke).not.toHaveBeenCalledWith("automation_cancel", expect.anything());

  fireEvent.click(screen.getByRole("button", { name: "Cancel run" }));
  const confirm = screen.getByLabelText("Confirm cancel run");
  fireEvent.click(within(confirm).getByRole("button", { name: "Cancel run" }));
  expect(await screen.findByText(refusal)).toHaveClass("select-text");

  refusal = null;
  fireEvent.click(within(confirm).getByRole("button", { name: "Cancel run" }));
  await act(async () => undefined);
  expect(invoke).toHaveBeenCalledWith("automation_cancel", {
    target: { name: "babysitter", runId: current.id, by: "user" },
  });
  expect(screen.queryByRole("button", { name: "Cancel run" })).not.toBeInTheDocument();
  expect(screen.queryByText("Live")).not.toBeInTheDocument();
});

it("shows the token usage of the run on screen", async () => {
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === "token_usage_run") throw "Damaged record";
    return page(run("r1"));
  });
  render(<AutomationPipeline name="babysitter" steps={STEPS} />);

  fireEvent.click(await screen.findByRole("button", { name: "Token usage" }));

  expect(await screen.findByText("Damaged record")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledWith("token_usage_run", { name: "babysitter", runId: "r1" });
  fireEvent.keyDown(document, { key: "Escape" });
  expect(screen.queryByRole("dialog", { name: "Token usage" })).toBeNull();
});

it("shows the variables a run started with changed", async () => {
  vi.mocked(invoke).mockResolvedValue({
    runs: [run("1761800000001-aaaaaaaa", { variables: { parallel: 3, notify: false } })],
    next_before: null,
  });
  render(<AutomationPipeline name="demo" steps={STEPS} onChanged={vi.fn()} />);
  expect(
    await screen.findByText("Variables set when it started parallel=3, notify=false")
  ).toBeInTheDocument();
});

it("shows what the run spent, its limit and the times it was continued", async () => {
  const usage = (cost: number, priced: boolean) => ({
    totals: { cost },
    models: [{ model: "opus", priced }],
  });
  let spent = usage(6.12, true);
  const live = (overrides: Partial<AutomationItem>) =>
    run("r1", { status: "running", items: [item("routine", overrides)] });
  let current = live({ cost_resets: 1 });
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === "token_usage_run" ? spent : page(current)
  );
  vi.useFakeTimers({ shouldAdvanceTime: true });
  render(<AutomationPipeline name="babysitter" steps={STEPS} costLimit={5} />);
  expect(await screen.findByText("$6.12 spent · $5.00 limit · continued once")).toBeInTheDocument();

  spent = usage(7, false);
  current = live({ cost_resets: 2 });
  await act(() => vi.advanceTimersByTimeAsync(60_000));

  const shown = screen.getByText("At least $7.00 spent · $5.00 limit · continued 2 times");
  expect(shown).toHaveAttribute(
    "title",
    "Estimated cost, without models that have no known price: opus"
  );
});

it("shows what each item of a campaign's run may cost, while any still works", async () => {
  let cost = 1;
  let items = [item("a", { status: "completed" }), item("b", { status: "active" })];
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === "token_usage_run"
      ? { totals: { cost }, models: [] }
      : page(run("r1", { status: "completed", outcome: "dispatched", items }))
  );
  vi.useFakeTimers({ shouldAdvanceTime: true });
  render(<AutomationPipeline name="babysitter" steps={STEPS} costLimit={5} />);
  expect(await screen.findByText("$1.00 spent · $5.00 limit per item")).toBeInTheDocument();

  cost = 2;
  items = [items[0], item("b", { status: "completed", cost_resets: 1 })];
  await act(() => vi.advanceTimersByTimeAsync(3_000));
  expect(
    screen.getByText("$2.00 spent · $5.00 limit per item · continued once")
  ).toBeInTheDocument();
});
