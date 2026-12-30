import { expect, it } from "vitest";
import { ChatItem } from "../../services/chat";
import { chatEntries } from "./chatEntries";
import { joinTurnSummaries } from "./turnSummaries";

const item = (id: string, kind: ChatItem["kind"], extra: Partial<ChatItem> = {}): ChatItem => ({
  id,
  kind,
  text: id,
  ...extra,
});

const ids = (items: ChatItem[]) => items.map(({ id }) => id);

const continuedTurn = [
  item("u", "user"),
  item("c1", "command"),
  item("s1", "turnSummary", { durationMs: 3_000, costUsd: 1.5 }),
  item("s2", "turnSummary", { durationMs: 0 }),
  item("c2", "command"),
];

it("groups the steps of a turn the agent continued by itself and holds its summary back", () => {
  const rows = chatEntries(joinTurnSummaries(continuedTurn, true));
  expect(rows).toMatchObject([
    { kind: "item", id: "u" },
    { kind: "work", items: [{ id: "c1" }, { id: "c2" }] },
  ]);
});

it("closes a continued turn with the total of its summaries", () => {
  const joined = joinTurnSummaries(
    [...continuedTurn, item("s3", "turnSummary", { durationMs: 2_000, costUsd: 0.5 })],
    false
  );
  expect(ids(joined)).toEqual(["u", "c1", "c2", "s3"]);
  expect(joined.at(-1)).toMatchObject({ durationMs: 5_000, costUsd: 2 });
});

it("keeps the summary after the last step when the continuation ended without one", () => {
  expect(ids(joinTurnSummaries(continuedTurn, false))).toEqual(["u", "c1", "c2", "s2"]);
  expect(ids(joinTurnSummaries([...continuedTurn, item("u2", "user")], true))).toEqual([
    "u",
    "c1",
    "c2",
    "s2",
    "u2",
  ]);
});

it("keeps one summary per prompt", () => {
  const items = [
    item("u1", "user"),
    item("s1", "turnSummary", { durationMs: 1_000 }),
    item("u2", "user"),
    item("s2", "turnSummary", { durationMs: 2_000 }),
  ];
  expect(joinTurnSummaries(items, false)).toEqual(items);
});

it("leaves the summary in place until the agent takes a step", () => {
  const items = [
    item("u", "user"),
    item("s", "turnSummary", { durationMs: 1_000 }),
    item("n", "notice"),
    item("mine", "shell"),
  ];
  expect(joinTurnSummaries(items, true)).toEqual(items);
});

it("leaves out what no summary reported", () => {
  const [summary] = joinTurnSummaries(
    [item("s1", "turnSummary", { durationMs: 1_000 }), item("s2", "turnSummary")],
    false
  );
  expect(summary).toMatchObject({ durationMs: 1_000, costUsd: undefined });
});

it("does not split a continued turn at a queued message", () => {
  const items = [
    item("s1", "turnSummary", { durationMs: 1_000 }),
    item("q", "user", { status: "queued" }),
    item("c", "command"),
    item("s2", "turnSummary", { durationMs: 1_000 }),
  ];
  expect(ids(joinTurnSummaries(items, false))).toEqual(["q", "c", "s2"]);
});
