// @vitest-environment jsdom
import { beforeEach, expect, it, vi } from "vitest";
import {
  DEFAULT_TASK_TAG_SETTINGS,
  normalizeTaskTagSettings,
  TaskTagSettings,
  tagColorStyle,
  visibleTags,
} from "./taskTags";

const settings = (linear: Partial<TaskTagSettings["linear"]>, github = {}): TaskTagSettings => ({
  linear: { mode: "none", pattern: "", ...linear },
  github: { mode: "none", pattern: "", ...github },
});

beforeEach(() => {
  localStorage.clear();
  vi.resetModules();
});

const labels = (...names: string[]) => names.map((name) => ({ name }));
const linear = (filter: Partial<TaskTagSettings["linear"]>) => settings(filter).linear;

it("hides every tag by default", () => {
  expect(visibleTags(labels("Bug"), DEFAULT_TASK_TAG_SETTINGS.linear)).toEqual([]);
});

it("shows all tags", () => {
  expect(visibleTags(labels("Bug", "UI"), linear({ mode: "all" }))).toEqual(labels("Bug", "UI"));
});

it("shows only tags matching the case-insensitive pattern", () => {
  expect(
    visibleTags(labels("Risk:Low", "ready"), linear({ mode: "matching", pattern: "^risk:" }))
  ).toEqual(labels("Risk:Low"));
});

it("shows no tags for an invalid pattern", () => {
  expect(visibleTags(labels("Bug"), linear({ mode: "matching", pattern: "(" }))).toEqual([]);
});

it("shows no tags until a pattern is written", () => {
  expect(visibleTags(labels("Bug"), linear({ mode: "matching", pattern: "" }))).toEqual([]);
});

it("tints a tag with its label's hex color, leaning its text toward the theme's, and ignores anything else", () => {
  expect(tagColorStyle("#d73a4a")).toEqual({
    color: "color-mix(in srgb, #d73a4a 65%, var(--color-text-primary))",
    backgroundColor: "#d73a4a26",
  });
  expect(tagColorStyle("#")).toBeUndefined();
  expect(tagColorStyle("red; background: url(x)")).toBeUndefined();
  expect(tagColorStyle(undefined)).toBeUndefined();
});

it("normalizes unknown stored values to hidden sources", () => {
  expect(normalizeTaskTagSettings({ linear: { mode: "some", pattern: 3 } })).toEqual(
    DEFAULT_TASK_TAG_SETTINGS
  );
  expect(normalizeTaskTagSettings(null)).toEqual(DEFAULT_TASK_TAG_SETTINGS);
});

it("keeps saved settings across reloads", async () => {
  const first = await import("./taskTags");
  first.saveTaskTagSettings(settings({ mode: "all" }));
  vi.resetModules();
  const reloaded = await import("./taskTags");
  expect(reloaded.readTaskTagSettings().linear.mode).toBe("all");
});

it("falls back to hidden tags when the stored value is not JSON", async () => {
  localStorage.setItem("worktreemanager.taskTags", "{");
  const reloaded = await import("./taskTags");
  expect(reloaded.readTaskTagSettings()).toEqual(DEFAULT_TASK_TAG_SETTINGS);
});
