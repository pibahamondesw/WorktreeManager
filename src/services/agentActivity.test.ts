import { beforeAll, describe, expect, it, vi } from "vitest";
import { Task } from "../types";
import {
  AgentActivities,
  AgentActivity,
  AlertCategory,
  DEFAULT_AGENT_ALERTS,
  alertsFor,
  applyAgentEvent,
  chatActivityEvent,
  embeddedSurface,
  endStaleSessions,
  awaitsYou,
  markTaskSeen,
  needsAction,
  nextActivity,
  normalizeAgentAlerts,
  notificationFor,
  pruneActivities,
  strongestIndicator,
  taskForCwd,
  taskIndicator,
  pendingInputCount,
  settledAlerts,
  surfaceTurnInProgress,
} from "./agentActivity";
import { ChatInfo } from "./chat";
import { loadAgentCatalog } from "./agents";
import { invokeWithAgentCatalog } from "./agents.fixture";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (command: string) => invokeWithAgentCatalog(() => undefined, command),
}));

beforeAll(async () => {
  await loadAgentCatalog();
});

function task(id: string, paths: string[], extra: Partial<Task> = {}): Task {
  return {
    id,
    workspaceId: "w1",
    branchName: `branch-${id}`,
    createdAt: "2026-09-24T00:00:00Z",
    members: paths.map((path, i) => ({
      repoId: `r${i}`,
      repoName: `repo${i}`,
      localPath: `/repos/repo${i}`,
      path,
      branchName: `branch-${id}`,
    })),
    ...extra,
  };
}

const activity = (overrides: Partial<AgentActivity>): AgentActivity => ({
  state: "working",
  agent: "claude",
  surface: "terminal",
  unread: false,
  at: 1,
  ...overrides,
});

const event = (
  state: AgentActivity["state"],
  at: number,
  surface: AgentActivity["surface"] = "terminal"
) => ({
  state,
  agent: "claude" as const,
  surface,
  at,
});

describe("taskForCwd", () => {
  const tasks = [
    task("outer", ["/wt/app/feature"]),
    task("multi", ["/wt/api/multi", "/wt/web/multi"]),
    task("nested", ["/wt/app/feature/nested"]),
  ];

  it("matches any member worktree and its subdirectories", () => {
    expect(taskForCwd(tasks, "/wt/web/multi")?.id).toBe("multi");
    expect(taskForCwd(tasks, "/wt/api/multi/src/lib")?.id).toBe("multi");
  });

  it("prefers the deepest worktree and respects path boundaries", () => {
    expect(taskForCwd(tasks, "/wt/app/feature/nested/src")?.id).toBe("nested");
    expect(taskForCwd(tasks, "/wt/app/feature-2")).toBeUndefined();
    expect(taskForCwd(tasks, "/elsewhere")).toBeUndefined();
  });

  it("matches Windows paths whatever their separators or case", () => {
    const windows = [task("win", ["C:\\wt\\app/feature"])];
    expect(taskForCwd(windows, "C:\\wt\\app\\feature\\src")?.id).toBe("win");
    expect(taskForCwd(windows, "c:/WT/app/feature")?.id).toBe("win");
    expect(taskForCwd(windows, "C:\\wt\\app\\feature-2")).toBeUndefined();
  });
});

describe("activity lifecycle", () => {
  it("keeps results unread until the task is seen, then keeps the agent as read idle", () => {
    let activities: AgentActivities = {};
    activities = applyAgentEvent(activities, "t1", event("working", 1), false);
    expect(activities.t1).toMatchObject({ state: "working", unread: false });

    activities = applyAgentEvent(activities, "t1", event("done", 2), false);
    activities = applyAgentEvent(activities, "t2", event("waiting", 2), false);
    expect(pendingInputCount(activities)).toBe(1);

    activities = markTaskSeen(activities, "t1");
    expect(activities.t1).toMatchObject({ state: "done", agent: "claude", unread: false });
    expect(taskIndicator(activities.t1, undefined)).toBeNull();
    expect(taskIndicator(activities.t1, { kind: "running" })).toBe("idle");
    expect(awaitsYou(activities.t1, undefined)).toBe(false);
    expect(markTaskSeen(activities, "t1")).toBe(activities);
    activities = markTaskSeen(activities, "t2");
    expect(activities.t2).toMatchObject({ state: "waiting", unread: false });
    expect(pendingInputCount(activities)).toBe(0);
    expect(markTaskSeen(activities, "t2")).toBe(activities);
  });

  it("clears a seen usage limit", () => {
    const limited = applyAgentEvent({}, "t1", { ...event("done", 1), limited: true }, true);
    expect(taskIndicator(limited.t1, undefined)).toBe("limited");
    const seen = markTaskSeen(limited, "t1");
    expect(seen.t1.limited).toBeUndefined();
    expect(taskIndicator(seen.t1, undefined)).toBeNull();
  });

  it("counts mid-turn agents on embedded surfaces other than chats as a turn in progress", () => {
    const turns = (...events: ReturnType<typeof event>[]) =>
      surfaceTurnInProgress(
        events.reduce<AgentActivities>(
          (activities, next, index) => applyAgentEvent(activities, `t${index}`, next, false),
          {}
        )
      );
    expect(turns()).toBe(false);
    expect(turns(event("working", 1))).toBe(true);
    expect(turns(event("waiting", 1, "opencode"))).toBe(true);
    expect(turns(event("done", 1), event("working", 1, "chat"))).toBe(false);
    expect(turns(event("working", 1, "external"))).toBe(false);
  });

  it("ignores events older than the one already applied", () => {
    const done = applyAgentEvent({}, "t1", event("done", 20), false);
    expect(applyAgentEvent(done, "t1", event("working", 10), false)).toBe(done);
    expect(applyAgentEvent(done, "t1", event("working", 30), false).t1.state).toBe("working");
  });

  it("keeps an async question waiting until the user replies, alerting once", () => {
    const asked = nextActivity(
      undefined,
      { ...event("waiting", 1, "external"), asyncQuestion: true },
      false
    )!;
    expect(asked).toMatchObject({ state: "waiting", openQuestion: true, unread: true });
    expect(alertsFor(undefined, asked)).toBe("waiting");

    const working = nextActivity(asked, event("working", 2, "external"), false)!;
    const finished = nextActivity(working, event("done", 3, "external"), false)!;
    expect(finished).toMatchObject({ state: "waiting", openQuestion: true, at: 3 });
    expect(alertsFor(working, finished)).toBeNull();

    const replied = nextActivity(
      finished,
      { ...event("working", 4, "external"), prompt: true },
      false
    )!;
    expect(replied).toEqual(expect.objectContaining({ state: "working", unread: false }));
    expect(replied.openQuestion).toBeUndefined();
    expect(alertsFor(finished, replied)).toBeNull();
    const done = nextActivity(replied, event("done", 5), false)!;
    expect(alertsFor(replied, done)).toBe("done");
    expect(alertsFor(done, nextActivity(done, event("done", 6), false))).toBeNull();
  });

  it("does not mark results unread for the task being viewed", () => {
    expect(applyAgentEvent({}, "t1", event("done", 1), true).t1.unread).toBe(false);
  });

  it("clears work of embedded sessions that are gone and forgets deleted tasks", () => {
    const activities: AgentActivities = {
      editor: activity({ surface: "editor" }),
      closedChat: activity({ surface: "chat", state: "waiting" }),
      exitedTerminal: activity({ surface: "terminal" }),
      unlistedTerminal: activity({ surface: "terminal" }),
      external: activity({ surface: "external" }),
      finished: activity({ surface: "editor", state: "done", unread: true }),
    };
    const next = endStaleSessions(activities, {
      editor: { kind: "running" },
      exitedTerminal: { kind: "exited", code: 0 },
    });
    expect(Object.keys(next).sort()).toEqual([
      "editor",
      "external",
      "finished",
      "unlistedTerminal",
    ]);
    expect(Object.keys(pruneActivities(next, [task("editor", [])]))).toEqual(["editor"]);
  });
});

describe("settledAlerts", () => {
  it("dismisses alerts once their task is read, working again, ended or deleted", () => {
    const previous: AgentActivities = {
      read: activity({ state: "waiting", unread: true }),
      resumed: activity({ state: "done", unread: true }),
      deleted: activity({ state: "done", unread: true }),
      stillWaiting: activity({ state: "waiting", unread: true }),
      neverAlerted: activity({ state: "working" }),
    };
    const next: AgentActivities = {
      read: activity({ state: "waiting", unread: false }),
      resumed: activity({ state: "working", at: 2 }),
      stillWaiting: activity({ state: "done", unread: true, at: 2 }),
    };
    expect(settledAlerts(previous, next).sort()).toEqual(["deleted", "read", "resumed"]);
    expect(settledAlerts(next, next)).toEqual([]);
  });
});

describe("indicators", () => {
  it("shows input, working, idle live sessions and ended ones", () => {
    const running = { kind: "running" } as const;
    expect(taskIndicator(activity({ state: "waiting" }), running)).toBe("input");
    expect(taskIndicator(activity({ state: "working" }), running)).toBe("working");
    expect(taskIndicator(activity({ state: "done", unread: true }), undefined)).toBe("idle");
    expect(taskIndicator(undefined, running)).toBe("idle");
    expect(taskIndicator(undefined, { kind: "exited", code: 0 })).toBe("ended");
    expect(taskIndicator(undefined, undefined)).toBeNull();
  });

  it.each(["waiting", "working", "done"] as const)(
    "prioritizes session errors over %s activity",
    (state) => {
      expect(taskIndicator(activity({ state }), { kind: "running", hasError: true })).toBe("error");
      expect(taskIndicator(activity({ state }), { kind: "exited", code: 1 })).toBe("error");
      expect(
        taskIndicator(activity({ state }), { kind: "exited", code: null, hasError: true })
      ).toBe("error");
    }
  );

  it("keeps intentional stops neutral and errors above all workspace indicators", () => {
    expect(taskIndicator(undefined, { kind: "exited", code: null })).toBe("ended");
    expect(strongestIndicator(["working", "input", "idle", "error"])).toBe("error");
    expect(strongestIndicator(["error", "input", "working", "idle"])).toBe("error");
  });

  it("tells approvals from questions, here and in the workspace rollup", () => {
    const approval = nextActivity(undefined, { ...event("waiting", 1), approval: true }, false);
    expect(approval).toMatchObject({ state: "waiting", approval: true });
    expect(taskIndicator(approval!, undefined)).toBe("approval");
    expect(
      nextActivity(approval!, { ...event("working", 2), approval: true }, false)
    ).not.toHaveProperty("approval");
    const asking = nextActivity(undefined, event("waiting", 3), false);
    const prompted = nextActivity(asking!, { ...event("waiting", 4), approval: true }, false);
    expect(taskIndicator(prompted!, undefined)).toBe("input");
    expect(strongestIndicator(["working", "approval", "idle"])).toBe("approval");
    expect(strongestIndicator(["approval", "error"])).toBe("error");
  });

  it("needs action for errors, pending requests and unread results, not for work or seen idle", () => {
    const running = { kind: "running" } as const;
    expect(awaitsYou(undefined, { kind: "exited", code: 1 })).toBe(false);
    expect(awaitsYou(activity({ state: "done", unread: true, limited: true }), undefined)).toBe(
      false
    );
    expect(
      awaitsYou(activity({ state: "done", unread: true }), { kind: "running", hasError: true })
    ).toBe(false);
    expect(awaitsYou(activity({ state: "waiting" }), running)).toBe(true);
    expect(needsAction(activity({ state: "waiting", approval: true }), running)).toBe(true);
    expect(needsAction(activity({ state: "waiting" }), running)).toBe(true);
    expect(needsAction(activity({ state: "done", unread: true }), undefined)).toBe(true);
    expect(needsAction(undefined, { kind: "exited", code: 1 })).toBe(true);
    expect(needsAction(activity({ state: "working" }), running)).toBe(false);
    expect(needsAction(undefined, running)).toBe(false);
    expect(needsAction(undefined, undefined)).toBe(false);
  });

  it("shows usage limits from hooks and chats, above everything but errors", () => {
    const limited = nextActivity(undefined, { ...event("done", 1), limited: true }, false);
    expect(limited).toMatchObject({ state: "done", limited: true, unread: true });
    expect(taskIndicator(limited!, undefined)).toBe("limited");
    expect(taskIndicator(undefined, { kind: "running", hasError: true, limited: true })).toBe(
      "limited"
    );
    expect(
      nextActivity(undefined, { ...event("working", 2), limited: true }, false)
    ).not.toHaveProperty("limited");
    expect(strongestIndicator(["working", "limited"])).toBe("limited");
    expect(strongestIndicator(["limited", "error"])).toBe("error");
  });

  it("shows setup and background work like work, which needs no action", () => {
    const running = { kind: "running" } as const;
    const background = nextActivity(undefined, { ...event("working", 1), background: true }, false);
    expect(background).toMatchObject({ state: "working", background: true, unread: false });
    expect(taskIndicator(background!, running)).toBe("background");
    expect(
      nextActivity(undefined, { ...event("done", 2), background: true }, false)
    ).not.toHaveProperty("background");
    expect(taskIndicator(undefined, running, true)).toBe("preparing");
    expect(taskIndicator(activity({ state: "waiting" }), running, true)).toBe("input");
    expect(needsAction(background!, running)).toBe(false);
    expect(needsAction(undefined, { kind: "running", hasError: true, limited: true })).toBe(true);
    expect(strongestIndicator(["idle", "preparing"])).toBe("preparing");
    expect(strongestIndicator(["idle", "background"])).toBe("background");
  });

  it("rolls up to input, then working, then idle", () => {
    expect(strongestIndicator(["working", "idle", null])).toBe("working");
    expect(strongestIndicator(["idle", "input", "working"])).toBe("input");
    expect(strongestIndicator(["ended", "working"])).toBe("working");
    expect(strongestIndicator([])).toBeNull();
  });
});

describe("chatActivityEvent", () => {
  const chat = (
    status: ChatInfo["status"],
    waiting = false,
    backgroundAgents = false
  ): ChatInfo => ({
    sessionId: "s1",
    taskId: "t1",
    agent: "codex",
    origin: "user",
    status,
    waiting,
    backgroundAgents,
  });

  it("turns chat status changes into working, waiting and done", () => {
    const idle = chat({ kind: "idle" });
    const busy = chat({ kind: "busy" });
    const asking = chat({ kind: "busy" }, true);
    expect(chatActivityEvent(idle, busy, 5)).toMatchObject({ state: "working", at: 5 });
    expect(chatActivityEvent(busy, busy, 6)).toBeNull();
    expect(chatActivityEvent(busy, asking, 7)).toMatchObject({ state: "waiting" });
    expect(chatActivityEvent(asking, asking, 8)).toBeNull();
    expect(chatActivityEvent(asking, busy, 9)).toMatchObject({ state: "working" });
    expect(chatActivityEvent(busy, idle, 10)).toMatchObject({ state: "done", surface: "chat" });
    expect(chatActivityEvent(undefined, idle, 11)).toBeNull();
    expect(chatActivityEvent(busy, chat({ kind: "exited", code: 0 }), 12)).toBe("end");
  });

  it("works in the background while commands outlive the turn, and finishes without them", () => {
    const busy = chat({ kind: "busy" });
    const serving = { ...chat({ kind: "idle" }), backgroundWork: true };
    const idle = chat({ kind: "idle" });
    expect(chatActivityEvent(busy, serving, 1)).toMatchObject({
      state: "working",
      background: true,
    });
    expect(chatActivityEvent(serving, serving, 2)).toBeNull();
    expect(chatActivityEvent(serving, busy, 3)).toMatchObject({
      state: "working",
      background: false,
    });
    expect(chatActivityEvent(serving, idle, 4)).toMatchObject({ state: "done", limited: false });
    const subagents = { ...chat({ kind: "idle" }, false, true), backgroundWork: true };
    expect(chatActivityEvent(busy, subagents, 5)).toBeNull();
  });

  it("finishes limited when the usage limit ended the turn", () => {
    const limited = { ...chat({ kind: "idle" }), hasError: true, limitResetsAt: 1_790_900_000 };
    expect(chatActivityEvent(chat({ kind: "busy" }), limited, 1)).toMatchObject({
      state: "done",
      limited: true,
    });
  });

  it("reports whether a chat waits for an approval or an answer", () => {
    const busy = chat({ kind: "busy" });
    const approving = { ...chat({ kind: "busy" }, true), approval: true };
    expect(chatActivityEvent(busy, approving, 1)).toMatchObject({
      state: "waiting",
      approval: true,
    });
    expect(chatActivityEvent(busy, chat({ kind: "busy" }, true), 2)).toMatchObject({
      state: "waiting",
      approval: false,
    });
  });

  it("ignores idle compactions the app starts until the user starts a turn", () => {
    const idle = chat({ kind: "idle" });
    const compacting = { ...chat({ kind: "busy" }), idleCompaction: true };
    const compacted = { ...idle, idleCompaction: true };
    expect(chatActivityEvent(idle, compacting, 5)).toBeNull();
    expect(chatActivityEvent(compacting, compacted, 6)).toBeNull();
    expect(chatActivityEvent(compacted, chat({ kind: "busy" }), 7)).toMatchObject({
      state: "working",
    });
  });

  it("keeps working while background subagents run past the end of the turn", () => {
    const busy = chat({ kind: "busy" });
    const idle = chat({ kind: "idle" });
    const busyWithAgents = chat({ kind: "busy" }, false, true);
    const idleWithAgents = chat({ kind: "idle" }, false, true);
    expect(chatActivityEvent(busy, busyWithAgents, 1)).toBeNull();
    expect(chatActivityEvent(busyWithAgents, idleWithAgents, 2)).toBeNull();
    expect(chatActivityEvent(idleWithAgents, busyWithAgents, 3)).toBeNull();
    expect(chatActivityEvent(busyWithAgents, idleWithAgents, 4)).toBeNull();
    expect(chatActivityEvent(idleWithAgents, idle, 5)).toMatchObject({ state: "done", at: 5 });
    expect(chatActivityEvent(undefined, idleWithAgents, 6)).toMatchObject({ state: "working" });
    expect(chatActivityEvent(idle, idleWithAgents, 7)).toMatchObject({ state: "working" });
  });

  it("alerts once when a notification-driven turn ends with no subagents left", () => {
    const busy = chat({ kind: "busy" });
    const idleWithAgents = chat({ kind: "idle" }, false, true);
    const idle = chat({ kind: "idle" });
    let activity: AgentActivity | undefined;
    const alerts: (AlertCategory | null)[] = [];
    const steps: [ChatInfo | undefined, ChatInfo][] = [
      [undefined, busy],
      [busy, idleWithAgents],
      [idleWithAgents, idle],
    ];
    steps.forEach(([previous, next], at) => {
      const event = chatActivityEvent(previous, next, at);
      if (!event || event === "end") return;
      const updated = nextActivity(activity, event, false);
      alerts.push(alertsFor(activity, updated));
      activity = updated ?? activity;
    });
    expect(alerts).toEqual([null, "done"]);
    expect(activity).toMatchObject({ state: "done", unread: true });
  });
});

describe("alert settings", () => {
  it("fills defaults, keeps silenced categories and rejects unknown sounds", () => {
    expect(normalizeAgentAlerts(undefined)).toEqual(DEFAULT_AGENT_ALERTS);
    expect(DEFAULT_AGENT_ALERTS.notifications).toEqual({ done: true, waiting: true });
    expect(
      normalizeAgentAlerts({
        sounds: { done: null, waiting: "rm -rf" },
        notifications: { done: true, waiting: "yes" },
      })
    ).toEqual({
      sounds: { done: null, waiting: "Ping" },
      notifications: { done: true, waiting: true },
    });
  });

  it("describes the task and targets the agent's surface", () => {
    expect(
      notificationFor(
        task("t1", [], { linearIssueIdentifier: "WOR-64", linearIssueTitle: "Hooks" }),
        { state: "waiting", agent: "codex", surface: "chat" }
      )
    ).toEqual({
      title: "Codex needs your input",
      body: "WOR-64 · Hooks",
      target: { taskId: "t1", surface: "chat", agent: "codex" },
    });
    expect(
      notificationFor(task("t2", []), { state: "done", agent: "claude", surface: "external" })
    ).toMatchObject({ title: "Claude Code finished", body: "branch-t2" });
    expect(
      notificationFor(task("t3", []), {
        state: "waiting",
        agent: "claude",
        surface: "external",
        approval: true,
      })
    ).toMatchObject({ title: "Claude Code needs your approval" });
    expect(
      notificationFor(task("t4", []), {
        state: "done",
        agent: "codex",
        surface: "chat",
        limited: true,
      })
    ).toMatchObject({ title: "Codex reached its usage limit" });
  });

  it("maps notification targets back to embedded surfaces", () => {
    const target = { taskId: "t1", agent: "codex" as const };
    expect(embeddedSurface({ ...target, surface: "chat" })).toEqual({
      kind: "chat",
      agent: "codex",
    });
    expect(embeddedSurface({ ...target, surface: "terminal" })).toEqual({
      kind: "terminal",
      agent: "codex",
    });
    expect(embeddedSurface({ ...target, surface: "editor" })).toEqual({ kind: "editor" });
    expect(embeddedSurface({ ...target, surface: "external" })).toBeNull();
  });

  it("names OpenCode in its alerts and reopens its embedded surface", () => {
    const notification = notificationFor(task("t1", []), {
      state: "waiting",
      agent: "opencode",
      surface: "opencode",
    });
    expect(notification).toMatchObject({
      title: "OpenCode needs your input",
      target: { taskId: "t1", surface: "opencode", agent: "opencode" },
    });
    expect(embeddedSurface(notification.target)).toEqual({ kind: "opencode" });
  });

  it("reopens the chat or terminal of an agent that shares the embedded OpenCode id", () => {
    const target = { taskId: "t1", agent: "opencode" };
    expect(embeddedSurface({ ...target, surface: "chat" })).toEqual({
      kind: "chat",
      agent: "opencode",
    });
    expect(embeddedSurface({ ...target, surface: "terminal" })).toEqual({
      kind: "terminal",
      agent: "opencode",
    });
  });
});
