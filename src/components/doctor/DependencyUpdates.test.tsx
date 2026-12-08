// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { DoctorModal } from "./DoctorModal";
import { DependencyCheck, DoctorReport } from "../../services/doctor";
import { resetAgentUpdatesForTests, ToolUpdate } from "../../services/toolUpdates";

const mocks = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));
vi.mock("../editor/EditorInstallation", () => ({ EditorInstallation: () => null }));

beforeEach(() => {
  mocks.invoke.mockReset();
  resetAgentUpdatesForTests();
});
afterEach(cleanup);

const cli = (name: string, label: string, status: DependencyCheck["status"] = "ok") => ({
  id: `cli:${name}`,
  label,
  scope: "app" as const,
  status,
  severity: status === "ok" ? ("ok" as const) : ("warning" as const),
  reason: "Used by the app.",
  detail: null,
});

const report: DoctorReport = {
  errors: 0,
  warnings: 1,
  checks: [cli("gh", "GitHub CLI (gh)"), cli("git", "git"), cli("doppler", "Doppler", "missing")],
};

const update = (overrides: Partial<ToolUpdate>): ToolUpdate => ({
  name: "gh",
  installed: "2.1.0",
  latest: "2.2.0",
  command: "brew upgrade gh",
  available: true,
  ...overrides,
});

function renderModal(onRecheck = vi.fn()) {
  render(
    <DoctorModal
      open
      onClose={vi.fn()}
      report={report}
      running={false}
      onRecheck={onRecheck}
      onRepairVaultAgents={vi.fn()}
    />
  );
  return onRecheck;
}

describe("Dependency updates", () => {
  it("checks installed tools and updates one in place", async () => {
    mocks.invoke.mockImplementation((command: string) => {
      if (command === "tool_updates_check") {
        return Promise.resolve([
          update({}),
          update({ name: "git", latest: null, command: null, available: false }),
        ]);
      }
      return Promise.resolve(update({ installed: "2.2.0", available: false }));
    });
    const onRecheck = renderModal();

    fireEvent.click(screen.getByRole("button", { name: "Check for updates" }));
    expect(await screen.findByText("Update available: 2.1.0 → 2.2.0")).toBeInTheDocument();
    expect(mocks.invoke).toHaveBeenCalledWith("tool_updates_check", { clis: ["gh", "git"] });
    expect(screen.getByText(/Can't check for updates/)).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Update GitHub CLI (gh)" }));
    expect(await screen.findByText("Up to date")).toBeInTheDocument();
    expect(mocks.invoke).toHaveBeenCalledWith("tool_update", { name: "gh" });
    expect(onRecheck).toHaveBeenCalledOnce();
  });

  it("shows a failed update on its own tool and keeps the offer", async () => {
    mocks.invoke.mockImplementation((command: string) =>
      command === "tool_updates_check"
        ? Promise.resolve([update({}), update({ name: "git", latest: null, available: false })])
        : Promise.reject("Permission denied")
    );
    renderModal();

    fireEvent.click(screen.getByRole("button", { name: "Check for updates" }));
    expect(await screen.findByText("Could not read the latest version.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Update GitHub CLI (gh)" }));
    expect(await screen.findByText("Permission denied")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Update GitHub CLI (gh)" })).toBeEnabled();
  });

  it("reports a failed check", async () => {
    mocks.invoke.mockRejectedValue("offline");
    renderModal();
    fireEvent.click(screen.getByRole("button", { name: "Check for updates" }));
    expect(await screen.findByText("offline")).toBeInTheDocument();
  });
});
