// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { invoke } from "@tauri-apps/api/core";
import { AutomationMigration } from "./AutomationMigration";
import { AutomationDefinition, AutomationEntry } from "../../services/automations";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const definition: AutomationDefinition = {
  name: "lint-sweep",
  description: null,
  trigger: { manual: true, schedule: null },
  steps: [],
};
const entry: AutomationEntry = {
  name: "lint-sweep",
  path: "/automations/lint-sweep/AUTOMATION.md",
  definition,
  errors: [],
  warnings: [],
};
const campaign = { ...entry, definition: { ...definition, selector: { maxNewItems: null } } };
const routine = { ...entry, wasCampaign: true };
const READY = {
  status: "ready",
  hash: "h1",
  before: "selector: {}\n",
  after: "steps: []\n",
  notes: ["Each run takes one item"],
};
const onChanged = vi.fn();

afterEach(cleanup);
beforeEach(() => {
  vi.mocked(invoke).mockReset();
  onChanged.mockReset();
});

const show = (shown: AutomationEntry) =>
  render(<AutomationMigration entry={shown} onChanged={onChanged} />);
const press = (name: string) => fireEvent.click(screen.getByRole("button", { name }));

it("applies the migration only after showing it, and says where the campaign is kept", async () => {
  vi.mocked(invoke).mockResolvedValueOnce(READY);
  show(campaign);
  press("Migrate to routine");

  expect(await screen.findByText("-selector: {}")).toBeInTheDocument();
  expect(screen.getByText("+steps: []")).toBeInTheDocument();
  expect(screen.getByText("Each run takes one item")).toBeInTheDocument();
  expect(invoke).toHaveBeenCalledTimes(1);
  expect(invoke).toHaveBeenCalledWith("automation_migration_preview", { name: "lint-sweep" });

  vi.mocked(invoke).mockResolvedValueOnce({ status: "applied", kept: "/a/AUTOMATION.campaign.md" });
  press("Migrate to routine");
  expect(await screen.findByText(/kept in \/a\/AUTOMATION.campaign.md/)).toHaveClass("select-text");
  expect(invoke).toHaveBeenLastCalledWith("automation_migration_apply", {
    name: "lint-sweep",
    hash: "h1",
  });
  expect(onChanged).toHaveBeenCalledTimes(1);
});

it("changes nothing when the owner keeps the campaign", async () => {
  vi.mocked(invoke).mockResolvedValueOnce(READY);
  show(campaign);
  press("Migrate to routine");
  await screen.findByText("-selector: {}");
  press("Keep the campaign");

  expect(screen.queryByText("-selector: {}")).not.toBeInTheDocument();
  expect(invoke).toHaveBeenCalledTimes(1);
  expect(onChanged).not.toHaveBeenCalled();
});

it("explains what has no translation", async () => {
  const problems = ["completion.max_runs counts selection passes", "Another reason"];
  vi.mocked(invoke).mockResolvedValueOnce({ status: "blocked", problems });
  show(campaign);
  press("Migrate to routine");

  expect(await screen.findByText("Nothing was changed:")).toBeInTheDocument();
  expect(screen.getAllByRole("listitem").map((item) => item.textContent)).toEqual(problems);
  expect(onChanged).not.toHaveBeenCalled();
});

it("asks for a new preview when the file changed since it was shown", async () => {
  vi.mocked(invoke).mockResolvedValueOnce(READY).mockRejectedValueOnce("preview it again");
  show(campaign);
  press("Migrate to routine");
  await screen.findByText("-selector: {}");
  press("Migrate to routine");

  expect(await screen.findByText("preview it again")).toHaveClass("select-text");
  expect(screen.queryByText("-selector: {}")).not.toBeInTheDocument();
  expect(onChanged).not.toHaveBeenCalled();
});

it("goes back to the campaign once confirmed, and explains why it cannot yet", async () => {
  show(routine);
  press("Go back to campaign");
  press("Keep the routine");
  expect(invoke).not.toHaveBeenCalled();

  vi.mocked(invoke).mockResolvedValueOnce({ status: "blocked", problems: ["Let its runs end"] });
  press("Go back to campaign");
  press("Go back to campaign");
  expect(await screen.findByText("Let its runs end")).toBeInTheDocument();
  expect(onChanged).not.toHaveBeenCalled();

  vi.mocked(invoke).mockResolvedValueOnce({ status: "applied", kept: "/a/AUTOMATION.routine.md" });
  press("Go back to campaign");
  press("Go back to campaign");
  expect(await screen.findByText(/routine is kept in/)).toBeInTheDocument();
  expect(invoke).toHaveBeenLastCalledWith("automation_migration_undo", { name: "lint-sweep" });
  expect(onChanged).toHaveBeenCalledTimes(1);
});

it("offers nothing to a routine that never was a campaign, nor to an archived campaign", () => {
  const { container, rerender } = show(entry);
  expect(container).toBeEmptyDOMElement();
  const archived = { by: "user" as const, at: "2026-10-30T12:00:00Z" };
  rerender(<AutomationMigration entry={{ ...campaign, archived }} onChanged={onChanged} />);
  expect(container).toBeEmptyDOMElement();
});
