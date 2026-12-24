import { expect, it } from "vitest";
import { type Answers, runWithFakeGh } from "./tests/fakeGh";

const RUN = "actions/runs/7";
const minutesAgo = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();

interface GitHub {
  run?: { status?: string; conclusion?: string | null; pull_requests?: { number: number }[] };
  job?: { status: string; conclusion?: string; created_at?: string; runner_name?: string } | null;
  circleci?: string;
  labels?: string[];
}

const waiting = { status: "queued", created_at: minutesAgo(6) };
const withoutRunner = { status: "completed", conclusion: "cancelled", runner_name: "" };
const gaveUp = { run: { status: "completed", conclusion: "failure" }, job: withoutRunner };
const canceled = { run: { status: "completed", conclusion: "cancelled" }, job: withoutRunner };

function answersFor({ run, job = waiting, circleci, labels = [] }: GitHub): Answers {
  const statuses = circleci ? [{ context: "ci/circleci: rust-macos", state: circleci }] : [];
  return {
    [RUN]: { status: "queued", head_sha: "abc", pull_requests: [{ number: 12 }], ...run },
    [`${RUN}/jobs`]: { jobs: job ? [{ name: "Rust (macOS on GitHub)", ...job }] : [] },
    "commits/abc/status": { statuses },
    "issues/12/labels": labels.map((name) => ({ name })),
  };
}

function fallback(...polls: GitHub[]) {
  const answers = polls.map(answersFor);
  const result = runWithFakeGh("scripts/macos-fallback.mjs", RUN, answers, { RUN_ID: "7" });
  expect(result.stderr).toBe("");
  expect(result.status).toBe(0);
  return result;
}

const ADD_LABEL = "POST issues/12/labels -f labels[]=run-ci";
const CANCEL_RUN = `POST ${RUN}/cancel`;
const DELETE_RUN = `DELETE ${RUN}`;

it("has CircleCI check a PR without a runner and removes the run it replaces", () => {
  const { output, writes } = fallback(
    {},
    { circleci: "pending" },
    { circleci: "success" },
    { ...canceled, circleci: "success" }
  );
  expect(writes).toEqual([ADD_LABEL, CANCEL_RUN, DELETE_RUN]);
  expect(output).toContain("GitHub's run without a runner was removed");
});

it("removes a run GitHub already gave up on without canceling it", () => {
  expect(fallback({ ...gaveUp, circleci: "success" }).writes).toEqual([DELETE_RUN]);
});

it("starts CircleCI once, however long it takes to report", () => {
  expect(fallback({}, {}, gaveUp, { circleci: "failure" }).writes).toEqual([ADD_LABEL]);
});

it("re-adds a label an earlier commit left, so CircleCI starts again", () => {
  expect(fallback({ labels: ["bug", "run-ci"] }).writes).toEqual([
    "DELETE issues/12/labels/run-ci",
    ADD_LABEL,
  ]);
});

it("removes the run it canceled even if a runner took the job meanwhile", () => {
  const { writes } = fallback(
    { circleci: "success" },
    { job: { status: "in_progress", runner_name: "Mac 1" }, circleci: "success" },
    { ...canceled, job: { ...withoutRunner, runner_name: "Mac 1" }, circleci: "success" }
  );
  expect(writes).toEqual([CANCEL_RUN, DELETE_RUN]);
});

it("keeps the run when its job finished before the cancellation reached it", () => {
  const { output, writes } = fallback(
    { circleci: "success" },
    {
      job: { status: "completed", conclusion: "failure", runner_name: "Mac 1" },
      circleci: "success",
    }
  );
  expect(writes).toEqual([CANCEL_RUN]);
  expect(output).toContain("got a runner");
});

it.each<[string, GitHub, string]>([
  [
    "the macOS job is running, even if CircleCI passed",
    { job: { status: "in_progress", runner_name: "Mac 1" }, circleci: "success" },
    "got a runner or was skipped",
  ],
  [
    "the macOS job really failed, even if CircleCI passed",
    {
      job: { status: "completed", conclusion: "failure", runner_name: "Mac 1" },
      circleci: "success",
    },
    "got a runner or was skipped",
  ],
  [
    "the PR has no macOS changes",
    { job: { status: "completed", conclusion: "skipped" } },
    "got a runner or was skipped",
  ],
  ["a new push canceled the run", canceled, "the run was canceled"],
  [
    "someone canceled the macOS job while it ran, even if CircleCI passed",
    { ...canceled, job: { ...withoutRunner, runner_name: "Mac 1" }, circleci: "success" },
    "got a runner or was skipped",
  ],
  [
    "a new push canceled the run before its macOS job",
    { ...canceled, job: null },
    "the run ended before its macOS job",
  ],
  ["CircleCI failed", { ...gaveUp, circleci: "failure" }, "CircleCI ended as failure"],
  ["the run has no PR", { run: { pull_requests: [] } }, "belongs to no open PR"],
  [
    "the macOS job waited less than 5 minutes",
    { job: { status: "queued", created_at: minutesAgo(1) } },
    "answered in time",
  ],
  ["the macOS job does not exist yet", { job: null, circleci: "success" }, "answered in time"],
])("changes nothing when %s", (_, github, reason) => {
  const { output, writes } = fallback(github);
  expect(output).toContain(reason);
  expect(writes).toEqual([]);
});
