import { beforeEach, expect, it, vi } from "vitest";
import { DEFAULT_STATE } from "../types";
import { Operations } from "./operations";
import { dispatchCliBridge } from "./cliBridge";
import { InboxItem } from "./automationInbox";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("./store", () => ({ persist: vi.fn().mockResolvedValue(undefined) }));

const operations = new Operations(
  () => DEFAULT_STATE,
  vi.fn(),
  () => "cursor"
);
const entry = (key: string, marks: Partial<InboxItem> = {}) =>
  ({ key, read: false, archived: false, autoArchived: false, ...marks }) as InboxItem;
const inbox = {
  items: [
    entry("new"),
    entry("seen", { read: true }),
    entry("filed", { archived: true }),
    entry("noop", { archived: true, autoArchived: true }),
  ],
  unavailable: ["broken"],
  setRead: vi.fn<(keys: string[], read: boolean) => Promise<boolean>>(),
  setArchived: vi.fn<(keys: string[], archived: boolean) => Promise<boolean>>(),
};
beforeEach(() => {
  inbox.setRead.mockReset().mockResolvedValue(true);
  inbox.setArchived.mockReset().mockResolvedValue(true);
});

const call = (method: string, params: Record<string, unknown> = {}, ready = true) =>
  dispatchCliBridge(
    operations,
    { id: "r1", version: 1, method: `automation.${method}`, params },
    undefined,
    undefined,
    false,
    undefined,
    ready ? { inbox } : undefined
  );
const failure = (code: string) => ({ ok: false, error: { code } });

it("lists the entries, or the archived ones", async () => {
  expect(await call("inbox")).toMatchObject({
    data: { entries: [{ key: "new" }, { key: "seen" }], unavailable: ["broken"] },
  });
  expect(await call("inbox", { archived: true })).toMatchObject({
    data: { entries: [{ key: "filed" }, { key: "noop" }] },
  });
  expect(await call("inbox", {}, false)).toMatchObject(failure("app_not_ready"));
});

it("marks one entry read, unread, archived and unarchived", async () => {
  expect(await call("inbox-read", { key: "new" })).toMatchObject({
    ok: true,
    data: { key: "new", read: true },
  });
  await call("inbox-unread", { key: "seen" });
  expect(inbox.setRead.mock.calls).toEqual([
    [["new"], true],
    [["seen"], false],
  ]);
  await call("inbox-archive", { key: "new" });
  await call("inbox-unarchive", { key: "filed" });
  expect(inbox.setArchived.mock.calls).toEqual([
    [["new"], true],
    [["filed"], false],
  ]);
});

it("marks every unread entry not archived as read", async () => {
  expect(await call("inbox-read-all")).toMatchObject({ ok: true, data: { read: 1 } });
  expect(inbox.setRead).toHaveBeenCalledWith(["new"], true);
});

it("refuses unknown and automatically archived entries and reports a failed save", async () => {
  expect(await call("inbox-read", { key: "missing" })).toMatchObject(failure("not_found"));
  expect(await call("inbox-unarchive", { key: "noop" })).toMatchObject(failure("invalid_params"));
  inbox.setRead.mockResolvedValue(false);
  expect(await call("inbox-read", { key: "new" })).toMatchObject(failure("save_failed"));
});
