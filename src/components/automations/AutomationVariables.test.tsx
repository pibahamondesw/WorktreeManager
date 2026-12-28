// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { invoke } from "@tauri-apps/api/core";
import { AutomationDetail } from "./AutomationDetail";
import { AutomationSummary, AutomationVariable } from "../../services/automations";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const variable = (name: string, overrides: Partial<AutomationVariable> = {}) => ({
  name,
  type: "integer" as const,
  default: 2,
  description: null,
  min: 1,
  max: 8,
  options: [],
  value: 2,
  changed: null,
  limits: [],
  ...overrides,
});
const changed = <T,>(value: T) => ({ value, by: "cli" as const, at: "2026-10-30T12:00:00Z" });

const summary = (
  variables: Record<string, { min: null; max: null }> = { parallel: { min: null, max: null } }
): AutomationSummary => ({
  entry: {
    name: "queue",
    path: "/automations/queue/AUTOMATION.md",
    definition: {
      name: "queue",
      description: null,
      trigger: { manual: true, schedule: null },
      steps: [],
      variables,
    },
    errors: [],
    warnings: [],
  },
  state: null,
  stateError: null,
  latestRun: null,
});

let listed: AutomationVariable[];
const set = vi.fn<(args: unknown) => Promise<AutomationVariable[]>>();
const onChanged = vi.fn();

beforeEach(() => {
  listed = [variable("parallel")];
  set.mockReset().mockImplementation(async () => listed);
  onChanged.mockReset();
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === "automation_variables") return listed;
    if (command === "automation_set_variable") return set(args);
    return { runs: [], next_before: null };
  });
});
afterEach(cleanup);

function open(view = summary()) {
  const rendered = render(
    <AutomationDetail summary={view} editorApp="cursor" onChanged={onChanged} />
  );
  fireEvent.click(screen.getByRole("tab", { name: "Variables" }));
  return rendered;
}

it("sets a variable and shows who changed it", async () => {
  listed = [
    variable("parallel", { description: "Entries at once", limits: ["concurrency.max_runs"] }),
  ];
  open();
  const input = await screen.findByLabelText("parallel");
  expect(screen.getByText("Entries at once")).toBeInTheDocument();
  expect(screen.getByText("Default 2 · used in concurrency.max_runs")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Reset" })).not.toBeInTheDocument();

  fireEvent.keyDown(input, { key: "Enter" });
  expect(set).not.toHaveBeenCalled();
  listed = [variable("parallel", { value: 4, changed: changed(4) })];
  fireEvent.change(input, { target: { value: "4" } });
  fireEvent.keyDown(input, { key: "Enter" });

  expect(await screen.findByText(/^Set by .+ on /)).toBeInTheDocument();
  expect(set).toHaveBeenCalledWith({ name: "queue", by: "user", variable: "parallel", value: "4" });
  expect(input).toHaveValue(4);
  expect(onChanged).toHaveBeenCalled();
});

it("resets a changed variable to its default", async () => {
  listed = [variable("parallel", { value: 4, changed: changed(4) })];
  open();
  const reset = await screen.findByRole("button", { name: "Reset" });
  listed = [variable("parallel")];
  fireEvent.click(reset);
  await waitFor(() => expect(screen.getByLabelText("parallel")).toHaveValue(2));
  expect(set).toHaveBeenCalledWith({
    name: "queue",
    by: "user",
    variable: "parallel",
    value: null,
  });
});

it("offers the accepted values and keeps the choice when setting it fails", async () => {
  listed = [
    variable("mode", { type: "string", options: ["", "fast"], default: "", value: "" }),
    variable("notify", { type: "boolean", default: true, value: true }),
  ];
  set.mockRejectedValue("state.json is locked");
  open();
  expect(await screen.findByRole("option", { name: "(empty)" })).toBeInTheDocument();
  expect(screen.getByText("Default (empty)")).toBeInTheDocument();
  expect(screen.getByLabelText("notify")).toHaveValue("true");

  fireEvent.change(screen.getByLabelText("mode"), { target: { value: "fast" } });
  fireEvent.click(screen.getByRole("button", { name: "Set" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("state.json is locked");
  expect(screen.getByLabelText("mode")).toHaveValue("fast");
  expect(onChanged).not.toHaveBeenCalled();
});

it("drops an unset edit with Escape and does not set an empty number", async () => {
  listed = [variable("parallel"), variable("label", { type: "string", default: "a", value: "a" })];
  open();
  const input = await screen.findByLabelText("parallel");
  fireEvent.change(input, { target: { value: "" } });
  expect(screen.queryByRole("button", { name: "Set" })).not.toBeInTheDocument();
  const label = screen.getByLabelText("label");
  fireEvent.change(label, { target: { value: "" } });
  expect(screen.getByRole("button", { name: "Set" })).toBeInTheDocument();
  fireEvent.keyDown(label, { key: "Escape" });
  expect(label).toHaveValue("a");
});

it("keeps the line breaks of a text and sets it with Cmd+Enter", async () => {
  listed = [variable("note", { type: "string", default: "a\nb", value: "a\nb" })];
  open();
  const note = await screen.findByLabelText("note");
  fireEvent.change(note, { target: { value: "a\nc" } });
  fireEvent.keyDown(note, { key: "Enter" });
  expect(set).not.toHaveBeenCalled();
  fireEvent.keyDown(note, { key: "Enter", metaKey: true });
  await waitFor(() =>
    expect(set).toHaveBeenCalledWith({
      name: "queue",
      by: "user",
      variable: "note",
      value: "a\nc",
    })
  );
});

it("says when the definition no longer accepts the value set", async () => {
  listed = [
    variable("parallel", { changed: changed(20) }),
    variable("label", { type: "string", default: "a", value: "a", changed: changed("") }),
  ];
  open();
  expect(await screen.findByText(/no longer accepts 20$/)).toBeInTheDocument();
  expect(screen.getByText(/no longer accepts \(empty\)$/)).toBeInTheDocument();
  expect(screen.getAllByRole("button", { name: "Reset" })).toHaveLength(2);
});

it("shows why the variables could not be loaded", async () => {
  vi.mocked(invoke).mockRejectedValue("definition is invalid");
  open();
  expect(await screen.findByRole("alert")).toHaveTextContent("definition is invalid");
});

it("has the tab only while the definition declares variables", () => {
  const { rerender } = open();
  rerender(<AutomationDetail summary={summary({})} editorApp="cursor" onChanged={onChanged} />);
  expect(screen.queryByRole("tab", { name: "Variables" })).not.toBeInTheDocument();
  expect(screen.getByRole("tab", { name: "Definition" })).toHaveAttribute("aria-selected", "true");
});
