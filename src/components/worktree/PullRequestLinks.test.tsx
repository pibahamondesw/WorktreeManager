// @vitest-environment jsdom
import { beforeEach, afterEach, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { GithubPrStatus, PullRequestInfo } from "../../types";
import { refreshGithubPrs, resetGithubCache, setPrReadyPending } from "../../services/github";
import { PullRequestLinks } from "./PullRequestLinks";
import { DEFAULT_TASK_TAG_SETTINGS, saveTaskTagSettings } from "../../services/taskTags";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
const pr: PullRequestInfo = {
  repoSlug: "org/repo",
  number: 1,
  state: "draft",
  title: "One",
  url: "https://github.com/org/repo/pull/1",
};
const status: GithubPrStatus = {
  state: "open",
  isDraft: true,
  ci: "running",
  review: "changes_requested",
};

beforeEach(() => {
  resetGithubCache();
  vi.mocked(invoke).mockReset();
});
afterEach(cleanup);

it("shares verified CI and draft with both rendered views, without review while draft", async () => {
  vi.mocked(invoke).mockResolvedValue({ "org/repo#1": status });
  const onReady = vi.fn().mockResolvedValue(undefined);
  const parentClick = vi.fn();
  render(
    <div onClick={parentClick}>
      <PullRequestLinks prs={[pr]} onReady={onReady} />
      <PullRequestLinks prs={[pr]} />
    </div>
  );
  await act(() => refreshGithubPrs([pr]));
  expect(screen.getAllByRole("button", { name: "CI running" })).toHaveLength(2);
  expect(screen.queryByText("CI running")).not.toBeInTheDocument();
  expect(screen.queryByRole("img", { name: "Changes requested" })).not.toBeInTheDocument();
  expect(screen.queryByText("draft")).not.toBeInTheDocument();
  expect(document.querySelectorAll('[data-state="draft"]')).toHaveLength(2);
  expect(screen.queryByText("open")).not.toBeInTheDocument();
  const ready = screen.getByRole("button", { name: "Mark as ready" });
  expect(ready.previousElementSibling).toBe(
    screen.getAllByRole("button", { name: "CI running" })[0]
  );
  fireEvent.click(ready);
  expect(onReady).toHaveBeenCalledWith(pr);
  expect(parentClick).not.toHaveBeenCalled();
  act(() => setPrReadyPending(pr, true));
  expect(screen.getByRole("button", { name: "Marking ready…" })).toBeDisabled();
});

it("keeps existing links and hides ready when GitHub is unavailable", async () => {
  vi.mocked(invoke).mockRejectedValue(new Error("missing gh"));
  render(<PullRequestLinks prs={[pr]} onReady={vi.fn()} />);
  await act(() => refreshGithubPrs([pr]));
  expect(screen.queryByText("draft")).not.toBeInTheDocument();
  expect(screen.getByTitle("#1 (draft): One")).toBeInTheDocument();
  expect(screen.queryByText("Mark as ready")).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: /#1/ }));
  expect(openUrl).toHaveBeenCalledWith(pr.url);
});

it("omits CI when no checks exist and hides active chips for merged PRs", async () => {
  vi.mocked(invoke).mockResolvedValue({
    "org/repo#1": { ...status, ci: "none", isDraft: false },
    "org/repo#2": { ...status, state: "merged", isDraft: false },
  });
  render(
    <PullRequestLinks prs={[pr, { ...pr, number: 2, url: `${pr.url}2` }]} onReady={vi.fn()} />
  );
  await act(() => refreshGithubPrs([pr, { ...pr, number: 2 }]));
  expect(screen.queryByRole("button", { name: /^CI / })).not.toBeInTheDocument();
  expect(screen.getAllByRole("img", { name: "Changes requested" })).toHaveLength(1);
  expect(screen.queryByText("Mark as ready")).not.toBeInTheDocument();
});

it("shows CI as an icon with the share of finished checks while running", async () => {
  vi.mocked(invoke).mockResolvedValue({
    "org/repo#1": { ...status, isDraft: false, checksTotal: 4, checksDone: 1 },
    "org/repo#2": { ...status, isDraft: false, ci: "passing" },
    "org/repo#3": { ...status, isDraft: false, ci: "failing" },
    "org/repo#4": { ...status, isDraft: false, ci: "unknown" },
  });
  const prs = [1, 2, 3, 4].map((number) => ({ ...pr, number, url: `${pr.url}${number}` }));
  render(<PullRequestLinks prs={prs} />);
  await act(() => refreshGithubPrs(prs));
  const running = screen.getByRole("button", { name: "CI running (1 of 4 checks done)" });
  expect(running).toHaveAttribute("title", "CI running (1 of 4 checks done)");
  const arcs = running.querySelectorAll("circle");
  expect(arcs[1].getAttribute("stroke-dasharray")).toMatch(/^14\.13\d* 56\.5/);
  const passing = screen.getByRole("button", { name: "CI passing" }).querySelectorAll("circle");
  expect(passing[1].getAttribute("stroke-dasharray")).toMatch(/^56\.5\d* 56\.5/);
  for (const [name, state] of [
    ["CI passing", "passing"],
    ["CI failing", "failing"],
    ["CI unknown", "unknown"],
  ])
    expect(
      screen.getByRole("button", { name }).querySelector(`[data-state="${state}"]`)
    ).toBeInTheDocument();
});

it("shows failed checks as a red share of the ring", async () => {
  vi.mocked(invoke).mockResolvedValue({
    "org/repo#1": {
      ...status,
      isDraft: false,
      ci: "failing",
      checksTotal: 4,
      checksDone: 4,
      checksFailed: 1,
    },
    "org/repo#2": { ...status, isDraft: false, ci: "failing" },
  });
  const prs = [1, 2].map((number) => ({ ...pr, number, url: `${pr.url}${number}` }));
  render(<PullRequestLinks prs={prs} />);
  await act(() => refreshGithubPrs(prs));
  const [, passed, failed] = screen
    .getByRole("button", { name: "CI failing (1 of 4 checks failed)" })
    .querySelectorAll("circle");
  expect(passed.getAttribute("stroke-dasharray")).toMatch(/^42\.41\d* 56\.5/);
  expect(failed.getAttribute("stroke-dasharray")).toMatch(/^14\.13\d* 56\.5/);
  expect(failed.getAttribute("stroke-dashoffset")).toMatch(/^-42\.41/);
  const unmeasured = screen.getByRole("button", { name: "CI failing" }).querySelectorAll("circle");
  expect(unmeasured[2].getAttribute("stroke-dasharray")).toMatch(/^56\.5\d* 56\.5/);
});

it("shows each review state as its own icon", async () => {
  const reviews = ["changes_requested", "commented", "pending"] as const;
  vi.mocked(invoke).mockResolvedValue(
    Object.fromEntries(
      reviews.map((review, i) => [`org/repo#${i + 1}`, { ...status, isDraft: false, review }])
    )
  );
  const prs = reviews.map((_, i) => ({ ...pr, number: i + 1, url: `${pr.url}${i + 1}` }));
  render(<PullRequestLinks prs={prs} />);
  await act(() => refreshGithubPrs(prs));
  for (const name of ["Changes requested", "Commented", "Review pending"])
    expect(screen.getByRole("img", { name })).toHaveAttribute("title", name);
  expect(screen.queryByText("Review pending")).not.toBeInTheDocument();
});

it("marks comments left only by bots with a bot", async () => {
  vi.mocked(invoke).mockResolvedValue({
    "org/repo#1": { ...status, isDraft: false, review: "commented", reviewedBy: "bot" },
  });
  render(<PullRequestLinks prs={[pr]} />);
  await act(() => refreshGithubPrs([pr]));
  expect(
    screen.getByRole("img", { name: "Commented by a bot" }).querySelectorAll("svg")
  ).toHaveLength(2);
});

it("shows approvals as a check, with a bot when only bots approved", async () => {
  vi.mocked(invoke).mockResolvedValue({
    "org/repo#1": { ...status, isDraft: false, review: "approved", reviewedBy: "human" },
    "org/repo#2": { ...status, isDraft: false, review: "approved", reviewedBy: "bot" },
  });
  const prs = [1, 2].map((number) => ({ ...pr, number, url: `${pr.url}${number}` }));
  render(<PullRequestLinks prs={prs} />);
  await act(() => refreshGithubPrs(prs));
  expect(screen.getByRole("img", { name: "Approved" })).toHaveAttribute("title", "Approved");
  expect(
    screen.getByRole("img", { name: "Approved by a bot" }).querySelectorAll("svg")
  ).toHaveLength(2);
  expect(screen.queryByText("Approved")).not.toBeInTheDocument();
});

it("reports a ready failure without losing the draft", async () => {
  vi.mocked(invoke).mockResolvedValue({ "org/repo#1": status });
  const onOpenError = vi.fn();
  render(
    <PullRequestLinks
      prs={[pr]}
      onReady={vi.fn().mockRejectedValue(new Error("denied"))}
      onOpenError={onOpenError}
    />
  );
  await act(() => refreshGithubPrs([pr]));
  await act(async () => {
    fireEvent.click(screen.getByText("Mark as ready"));
  });
  expect(onOpenError).toHaveBeenCalledWith("Error: denied");
  expect(screen.getByTitle("#1 (draft): One")).toBeInTheDocument();
});

it("shows the state without badges when there is no GitHub data", () => {
  render(
    <PullRequestLinks
      prs={[
        { ...pr, state: "open" },
        { ...pr, number: 2, state: "closed", url: "https://github.com/org/repo/pull/2" },
        { ...pr, number: 3, state: "merged", url: "https://github.com/org/repo/pull/3" },
      ]}
    />
  );
  expect(screen.queryByText("open")).not.toBeInTheDocument();
  expect(screen.queryByText("closed")).not.toBeInTheDocument();
  expect(screen.queryByText("merged")).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "#1" })).toHaveClass("text-success");
  expect(screen.getByRole("button", { name: "#2" })).toHaveClass("text-danger");
  expect(screen.getByRole("button", { name: "#3" })).toHaveClass("text-merged");
});

it("shows a distinct state icon for draft, open, merged, closed and conflicting PRs", async () => {
  const numbers = [1, 2, 3, 4, 5];
  const prs = numbers.map((number) => ({ ...pr, number, url: `${pr.url}/${number}` }));
  vi.mocked(invoke).mockResolvedValue({
    "org/repo#1": status,
    "org/repo#2": { ...status, isDraft: false },
    "org/repo#3": { ...status, isDraft: false, state: "merged" },
    "org/repo#4": { ...status, isDraft: false, state: "closed" },
    "org/repo#5": { ...status, isDraft: false, hasConflicts: true },
  });
  render(<PullRequestLinks prs={prs} numbersOnly />);
  await act(() => refreshGithubPrs(prs));
  const titles = numbers.map((number) =>
    screen.getByRole("button", { name: `#${number}` }).getAttribute("title")
  );
  expect(titles).toEqual([
    "#1 (draft): One",
    "#2: One",
    "#3 (merged): One",
    "#4 (closed): One",
    "#5 (conflicts): One",
  ]);
  const colors = ["text-text-muted", "text-success", "text-merged", "text-danger", "text-success"];
  numbers.forEach((number, i) =>
    expect(screen.getByRole("button", { name: `#${number}` })).toHaveClass(colors[i])
  );
  const icons = numbers.map(
    (number) => screen.getByRole("button", { name: `#${number}` }).querySelector("path")!.outerHTML
  );
  expect(new Set(icons).size).toBe(5);
});

it("loads checks only when the CI popover opens and opens their links", async () => {
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === "github_pr_checks"
      ? {
          checks: [
            { name: "test", state: "failing", url: "https://ci/test" },
            { name: "docs", state: "skipped" },
          ],
          total: 2,
        }
      : { "org/repo#1": { ...status, isDraft: false, ci: "failing" } }
  );
  const parentClick = vi.fn();
  render(
    <div onClick={parentClick}>
      <PullRequestLinks prs={[pr]} />
    </div>
  );
  await act(() => refreshGithubPrs([pr]));
  expect(invoke).not.toHaveBeenCalledWith("github_pr_checks", expect.anything());
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "CI failing" }));
  });
  expect(invoke).toHaveBeenCalledWith("github_pr_checks", { repoSlug: "org/repo", prNumber: 1 });
  const dialog = screen.getByRole("dialog", { name: "Checks for #1" });
  expect(dialog).toHaveTextContent("docs");
  expect(dialog).not.toHaveTextContent("Showing");
  fireEvent.click(screen.getByRole("button", { name: "test" }));
  expect(openUrl).toHaveBeenCalledWith("https://ci/test");
  expect(screen.queryByRole("button", { name: "docs" })).not.toBeInTheDocument();
  expect(parentClick).not.toHaveBeenCalled();
  fireEvent.keyDown(dialog, { key: "Escape" });
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

it("says when the popover lists only some of the checks", async () => {
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === "github_pr_checks"
      ? { checks: [{ name: "test", state: "passing" }], total: 130 }
      : { "org/repo#1": { ...status, isDraft: false, ci: "failing" } }
  );
  render(<PullRequestLinks prs={[pr]} />);
  await act(() => refreshGithubPrs([pr]));
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "CI failing" }));
  });
  expect(screen.getByRole("dialog")).toHaveTextContent("Showing 1 of 130 checks");
});

it("shows the checks error inside the popover", async () => {
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === "github_pr_checks") throw "GitHub command timed out";
    return { "org/repo#1": { ...status, isDraft: false, ci: "passing" } };
  });
  render(<PullRequestLinks prs={[pr]} />);
  await act(() => refreshGithubPrs([pr]));
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "CI passing" }));
  });
  expect(screen.getByRole("dialog")).toHaveTextContent("GitHub command timed out");
});

it("keeps popover interactions away from the card and closes when focus leaves", async () => {
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === "github_pr_checks"
      ? { checks: [{ name: "test", state: "failing", url: "https://ci/test" }], total: 1 }
      : { "org/repo#1": { ...status, isDraft: false, ci: "failing" } }
  );
  const parentMouseDown = vi.fn();
  render(
    <div onMouseDown={parentMouseDown}>
      <PullRequestLinks prs={[pr]} />
      <button type="button">elsewhere</button>
    </div>
  );
  await act(() => refreshGithubPrs([pr]));
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "CI failing" }));
  });
  const dialog = screen.getByRole("dialog");
  expect(dialog).toHaveFocus();
  fireEvent.mouseDown(screen.getByRole("button", { name: "test" }));
  expect(parentMouseDown).not.toHaveBeenCalled();
  act(() => screen.getByRole("button", { name: "test" }).focus());
  expect(screen.getByRole("dialog")).toBeInTheDocument();
  act(() => screen.getByRole("button", { name: "elsewhere" }).focus());
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

it("ignores checks from a previous opening of the popover", async () => {
  const pending: ((checks: unknown) => void)[] = [];
  vi.mocked(invoke).mockImplementation((command) =>
    command === "github_pr_checks"
      ? new Promise((resolve) => pending.push(resolve))
      : Promise.resolve({ "org/repo#1": { ...status, isDraft: false, ci: "failing" } })
  );
  render(<PullRequestLinks prs={[pr]} />);
  await act(() => refreshGithubPrs([pr]));
  const trigger = screen.getByRole("button", { name: "CI failing" });
  fireEvent.click(trigger);
  fireEvent.pointerDown(document.body);
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  fireEvent.click(trigger);
  await act(async () => pending[1]({ checks: [{ name: "fresh", state: "passing" }], total: 1 }));
  await act(async () => pending[0]({ checks: [{ name: "stale", state: "failing" }], total: 1 }));
  expect(screen.getByRole("dialog")).toHaveTextContent("fresh");
  expect(screen.getByRole("dialog")).not.toHaveTextContent("stale");
});

it("shows each pull request's labels next to it, but not in the numbers-only view", async () => {
  saveTaskTagSettings({ ...DEFAULT_TASK_TAG_SETTINGS, github: { mode: "all", pattern: "" } });
  vi.mocked(invoke).mockResolvedValue({
    "org/repo#1": { ...status, labels: [{ name: "risk:low", color: "#0e8a16" }] },
  });
  const { rerender } = render(<PullRequestLinks prs={[pr]} />);
  await act(() => refreshGithubPrs([pr]));
  expect(screen.getByText("risk:low")).toBeInTheDocument();
  rerender(<PullRequestLinks prs={[pr]} numbersOnly />);
  expect(screen.queryByText("risk:low")).not.toBeInTheDocument();
  saveTaskTagSettings(DEFAULT_TASK_TAG_SETTINGS);
});
