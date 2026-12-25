// @vitest-environment jsdom
import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { formatCost, TokenUsage } from "../../services/tokenUsage";
import { TokenUsageDialog } from "./TokenUsageDialog";

afterEach(cleanup);

const totals = {
  requests: 3,
  input: 1200,
  cacheRead: 2_500_000,
  cacheWrite: 0,
  output: 900,
  cost: 1.5,
  cacheSavings: 9.25,
};
const usage: TokenUsage = {
  totals,
  models: [
    { agent: "claude", model: "claude-opus-5-6", priced: true, ...totals },
    { agent: "codex", model: "codex-auto-review", priced: false, ...totals, cost: 0 },
  ],
  firstAt: 1,
  lastAt: 2,
  pricesAsOf: "2026-12-24",
};
const empty: TokenUsage = { ...usage, totals: { ...totals, requests: 0 }, models: [] };

it("shows the cost, the cache savings and the models left out of the cost", async () => {
  render(
    <TokenUsageDialog scopes={[{ label: "This run", load: async () => usage }]} onClose={vi.fn()} />
  );
  expect(screen.getByText("Loading usage…")).toBeInTheDocument();
  expect(await screen.findByText("$9.25")).toBeInTheDocument();
  expect(screen.getByRole("row", { name: /claude-opus-5-6 1.2K 2.5M 0 900 \$1.50/ })).toBeVisible();
  expect(screen.getByText(/without a known price: codex-auto-review/)).toBeInTheDocument();
  expect(screen.getByText(/API list prices of 2026-12-24/)).toBeInTheDocument();
  expect(screen.queryByRole("group", { name: "Usage of" })).toBeNull();
});

it("switches between the task and its issue", async () => {
  render(
    <TokenUsageDialog
      scopes={[
        { label: "This task", load: async () => empty },
        { label: "WOR-1", load: async () => usage },
      ]}
      onClose={vi.fn()}
    />
  );
  expect(await screen.findByText("No usage recorded")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "WOR-1" }));
  expect(await screen.findByText("$9.25")).toBeInTheDocument();
});

it.each([new Error("Damaged record"), "Damaged record"])("reports a failure", async (failure) => {
  render(
    <TokenUsageDialog
      scopes={[{ label: "This task", load: () => Promise.reject(failure) }]}
      onClose={vi.fn()}
    />
  );
  expect(await screen.findByRole("alert")).toHaveTextContent("Damaged record");
});

it("never rounds a small cost down to nothing", () => {
  expect([0, 0.004, 0.01].map(formatCost)).toEqual(["$0.00", "<$0.01", "$0.01"]);
});
