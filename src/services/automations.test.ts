import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import {
  AutomationDefinition,
  AutomationEntry,
  AutomationRun,
  AutomationState,
  AutomationSummary,
  AutomationItem,
  automationStatus,
  itemActions,
  listInboxRuns,
  loadAutomationSummaries,
  needsAttention,
  toggleSummary,
  runDuration,
  runResult,
  runSource,
  runStartedAt,
  triggerSummary,
} from "./automations";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const entry: AutomationEntry = {
  name: "pr-babysitter",
  path: "/home/.worktreemanager/automations/pr-babysitter/AUTOMATION.md",
  definition: {
    name: "pr-babysitter",
    description: null,
    trigger: { manual: true, schedule: null },
    steps: [],
  },
  errors: [],
  warnings: [],
};
const enabled: AutomationState = {
  enabled: true,
  pause_reason: null,
  next_run_at: null,
  consecutive_failures: 0,
};
const run = (overrides: Partial<AutomationRun> = {}): AutomationRun => ({
  id: "1761800000000-abcdef12",
  trigger: { source: "manual", scheduled_for: null, test: false },
  status: "completed",
  skip_reason: null,
  failure_reason: null,
  outcome: "noop",
  claimed_at_ms: 1_000,
  ended_at_ms: 2_000,
  items: [],
  ...overrides,
});
const summary = (overrides: Partial<AutomationSummary> = {}): AutomationSummary => ({
  entry,
  state: enabled,
  stateError: null,
  latestRun: null,
  ...overrides,
});

describe("automationStatus", () => {
  it("derives every status in priority order", () => {
    const issue = { path: entry.path, field: "trigger", kind: "invalid", message: "bad" };
    expect(
      automationStatus(summary({ entry: { ...entry, definition: null, errors: [issue] } }))
    ).toBe("invalid");
    expect(automationStatus(summary({ latestRun: run({ status: "interrupted" }) }))).toBe(
      "running"
    );
    const queued = run({ status: "queued" });
    expect(automationStatus(summary({ latestRun: queued }))).toBe("running");
    expect(
      automationStatus(summary({ latestRun: queued, state: { ...enabled, enabled: false } }))
    ).toBe("paused");
    expect(automationStatus(summary({ state: { ...enabled, enabled: false } }))).toBe("paused");
    expect(automationStatus(summary({ state: null }))).toBe("paused");
    expect(automationStatus(summary({ state: { ...enabled, consecutive_failures: 2 } }))).toBe(
      "degraded"
    );
    expect(automationStatus(summary({ latestRun: run() }))).toBe("active");
  });
});

it("flags only invalid, failing or auto-paused automations as needing attention", () => {
  const issue = { path: entry.path, field: "trigger", kind: "invalid", message: "bad" };
  expect(needsAttention(summary())).toBe(false);
  expect(needsAttention(summary({ state: null }))).toBe(false);
  expect(
    needsAttention(summary({ state: { ...enabled, enabled: false, pause_reason: "new" } }))
  ).toBe(false);
  expect(needsAttention(summary({ entry: { ...entry, definition: null, errors: [issue] } }))).toBe(
    true
  );
  expect(needsAttention(summary({ state: { ...enabled, consecutive_failures: 1 } }))).toBe(true);
  expect(
    needsAttention(summary({ state: { ...enabled, enabled: false, pause_reason: "auto" } }))
  ).toBe(true);
});

it("says a new automation was never enabled", () => {
  expect(toggleSummary({ ...enabled, enabled: false, pause_reason: "new" })).toBe("Never enabled");
  expect(toggleSummary({ ...enabled, enabled: false, pause_reason: "auto" })).toBeNull();
  expect(toggleSummary(null)).toBeNull();
});

it("summarizes triggers", () => {
  const schedule = { cron: "*/15 * * * *", tz: "UTC", catchUp: "latest" as const };
  const definition = entry.definition!;
  expect(triggerSummary(definition)).toBe("Manual only");
  expect(triggerSummary({ ...definition, trigger: { manual: false, schedule: null } })).toBe(
    "No trigger"
  );
  expect(triggerSummary({ ...definition, trigger: { manual: true, schedule } })).toBe(
    "Schedule */15 * * * * (UTC) · manual"
  );
  expect(triggerSummary({ ...definition, trigger: { manual: false, schedule } })).toBe(
    "Schedule */15 * * * * (UTC)"
  );
  expect(
    triggerSummary({ ...definition, trigger: { manual: false, schedule: null, cli: true } })
  ).toBe("CLI");
  expect(triggerSummary({ ...definition, trigger: { manual: true, schedule, cli: true } })).toBe(
    "Schedule */15 * * * * (UTC) · manual · CLI"
  );
  expect(
    triggerSummary({ ...definition, trigger: { manual: true, schedule, capacity: true } })
  ).toBe("Schedule */15 * * * * (UTC) · manual · freed slots");
  expect(
    triggerSummary({ ...definition, trigger: { manual: true, schedule: null, capacity: true } })
  ).toBe("Manual · freed slots");
});

const eventsOnly = (events: Partial<AutomationDefinition["trigger"]>) => ({
  ...entry.definition!,
  trigger: { manual: false, schedule: null, ...events },
});

it("summarizes an automation triggered only by events", () => {
  expect(triggerSummary(eventsOnly({ events: [{ type: "pr.merged" }] }))).toBe("App pr.merged");
});

it("groups events by source and names each type once", () => {
  const definition = eventsOnly({
    linearEvents: [
      { type: "issue.created" },
      { type: "issue.state_changed" },
      { type: "issue.created" },
    ],
    slackEvents: [{ type: "reaction.added" }],
  });
  expect(triggerSummary(definition)).toBe(
    "Linear issue.created, issue.state_changed · Slack reaction.added"
  );
});

it("lists events after the schedule and before manual", () => {
  const schedule = { cron: "0 9 * * *", tz: "UTC", catchUp: "latest" as const };
  const definition = eventsOnly({
    manual: true,
    schedule,
    githubEvents: [{ type: "pr.review_requested" }],
    circleciEvents: [{ type: "workflow.failed" }],
  });
  expect(triggerSummary(definition)).toBe(
    "Schedule 0 9 * * * (UTC) · GitHub pr.review_requested · CircleCI workflow.failed · manual"
  );
});

it("ignores empty event lists", () => {
  expect(triggerSummary(eventsOnly({ events: [], slackEvents: [] }))).toBe("No trigger");
});

it("describes run results, start and duration", () => {
  expect(runResult(run({ outcome: "needs_attention" }))).toBe("Completed: needs attention");
  expect(runResult(run({ outcome: null }))).toBe("Completed");
  expect(runResult(run({ status: "skipped", skip_reason: "already_running" }))).toBe(
    "Skipped: already running"
  );
  expect(runResult(run({ status: "skipped" }))).toBe("Skipped");
  const waiting = { status: "queued", skip_reason: "already_running" } as const;
  expect(runResult(run({ ...waiting, concurrency_key: "acme/api:pr:2" }))).toBe(
    "Queued: already running (acme/api:pr:2)"
  );
  expect(runResult(run({ status: "queued", skip_reason: "capped" }))).toBe("Queued: capped");
  expect(runResult(run({ status: "queued" }))).toBe("Queued");
  expect(runResult(run({ status: "failed", failure_reason: "step_failed" }))).toBe(
    "Failed: step failed"
  );
  expect(runResult(run({ status: "failed" }))).toBe("Failed");
  expect(runResult(run({ status: "running" }))).toBe("Running");

  expect(runSource(run())).toBe("manual");
  expect(runSource(run({ trigger: null }))).toBe("unknown");
  const called_by = {
    automation: "campaign",
    run_id: "1761800000000-12345678",
    item: "a",
    step: "implement",
    attempt: 1,
  };
  const trigger = { source: "call", scheduled_for: null, test: true };
  expect(runSource(run({ trigger, called_by }))).toBe("call from campaign run 12345678 · test");
  expect(runSource(run({ trigger, called_by: { ...called_by, run_id: "r1" } }))).toBe(
    "call from campaign run r1 · test"
  );

  expect(runStartedAt(run()).getTime()).toBe(1_000);
  expect(runStartedAt(run({ claimed_at_ms: null })).getTime()).toBe(1761800000000);

  expect(runDuration(run({ ended_at_ms: null }))).toBeNull();
  expect(runDuration(run({ ended_at_ms: 1_200 }))).toBe("<1s");
  expect(runDuration(run())).toBe("1s");
  expect(runDuration(run({ ended_at_ms: 1_000 + 125_000 }))).toBe("2m 5s");
  expect(runDuration(run({ ended_at_ms: 1_000 + 3_780_000 }))).toBe("1h 3m");
});

describe("loadAutomationSummaries", () => {
  beforeEach(() => {
    vi.mocked(invoke).mockReset();
  });

  it("joins each definition with its state and latest run, keeping partial failures", async () => {
    const broken = { ...entry, name: "broken" };
    vi.mocked(invoke).mockImplementation((command, args) => {
      const name = (args as { name?: string } | undefined)?.name;
      if (command === "automations_list") return Promise.resolve([entry, broken]);
      if (command === "automation_state")
        return name === "broken" ? Promise.reject("state.json: bad") : Promise.resolve(enabled);
      if (command === "automation_runs_list")
        return name === "broken"
          ? Promise.reject("runs: bad")
          : Promise.resolve({ runs: [run()], next_before: null });
      return Promise.reject(new Error(`unexpected ${command}`));
    });

    const [ok, failed] = await loadAutomationSummaries();
    expect(ok).toEqual({ entry, state: enabled, stateError: null, latestRun: run() });
    expect(failed).toEqual({
      entry: broken,
      state: null,
      stateError: "state.json: bad",
      latestRun: null,
    });
    expect(invoke).toHaveBeenCalledWith("automation_runs_list", {
      name: "pr-babysitter",
      before: null,
      limit: 1,
    });
  });
});

it("asks for the newest runs and the earlier ones waiting for the owner", async () => {
  vi.mocked(invoke).mockReset().mockResolvedValue([run()]);
  expect(await listInboxRuns("pr-babysitter", 50)).toEqual([run()]);
  expect(invoke).toHaveBeenCalledWith("automation_inbox_runs", {
    name: "pr-babysitter",
    limit: 50,
  });
});

describe("itemActions", () => {
  const steps = [
    {
      id: "fix",
      label: "fix",
      next: null,
      onFail: "fail" as const,
      kind: {
        agent: {
          agent: { id: "claude", model: "opus", effort: null },
          skill: null,
          prompt: null,
          onReject: null,
        },
      },
    },
    {
      id: "check",
      label: "check",
      next: null,
      onFail: "fail" as const,
      kind: { command: { command: ["make", "check"], repo: "app" } },
    },
  ];
  const item = (status: string, phase: string | null, cause?: string): AutomationItem => ({
    id: "routine",
    title: null,
    status,
    phase,
    cause,
    steps: [],
  });
  const failedRun = { ...run({}), status: "failed" as const, task_id: "t1" };

  it("offers taking over an agent step it runs or is blocked on, and handing it back", () => {
    expect(itemActions(item("active", "fix"), steps, null)).toEqual(["take_over"]);
    expect(itemActions(item("blocked", "fix"), steps, null)).toEqual(["take_over", "retry"]);
    expect(itemActions(item("active", "check"), steps, null)).toEqual([]);
    expect(itemActions(item("paused", "fix", "human_takeover"), steps, null)).toEqual([
      "hand_back",
      "retry",
    ]);
    expect(itemActions(item("paused", "fix"), steps, null)).toEqual([]);
  });

  it("offers retrying failed and blocked items, and those a routine's failed run left open", () => {
    expect(itemActions(item("failed", "check"), steps, null)).toEqual(["retry"]);
    expect(itemActions(item("blocked", "check"), steps, null)).toEqual(["retry"]);
    expect(itemActions(item("active", "check"), steps, failedRun)).toEqual(["retry"]);
    expect(itemActions(item("completed", "check"), steps, failedRun)).toEqual([]);
    const withoutTask = { ...failedRun, task_id: null };
    expect(itemActions(item("active", "check"), steps, withoutTask)).toEqual([]);
  });

  it("retries what a taskless routine's failed run left open, but never takes it over", () => {
    const taskless = steps.map((step) => ({ ...step, task: "none" as const }));
    const failed = { ...run({}), status: "failed" as const, task_id: null };
    expect(itemActions(item("active", "check"), taskless, failed)).toEqual(["retry"]);
    expect(itemActions(item("blocked", "fix"), taskless, null)).toEqual(["retry"]);
  });
});
