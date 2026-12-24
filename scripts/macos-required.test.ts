import { expect, it } from "vitest";
import { type Answers, runWithFakeGh } from "./tests/fakeGh";

const RUNS = "actions/workflows/macos.yml/runs";

interface GitHub {
  job?: { status: string; conclusion?: string; runner_name?: string };
  circleci?: string;
  attempt?: number;
}

function answersFor({ job, circleci, attempt = 1 }: GitHub): Answers {
  const statuses = circleci ? [{ context: "ci/circleci: rust-macos", state: circleci }] : [];
  return {
    [RUNS]: { workflow_runs: job ? [{ id: 7, run_attempt: attempt }] : [] },
    "actions/runs/7/jobs": {
      jobs: [
        { name: "Detect macOS changes", status: "completed", conclusion: "success" },
        { name: "Rust (macOS on GitHub)", ...job },
      ],
    },
    "commits/abc/status": { statuses: [{ context: "ci/other", state: "success" }, ...statuses] },
  };
}

function decide(...polls: Answers[]) {
  const result = runWithFakeGh("scripts/macos-required.mjs", RUNS, polls, { HEAD_SHA: "abc" });
  expect(result.stderr).toBe("");
  return { passed: result.status === 0, output: result.output };
}

const queued = { status: "queued" };
const running = { status: "in_progress", runner_name: "Mac 1" };
const ranAs = (conclusion: string) => ({ status: "completed", conclusion, runner_name: "Mac 1" });
const withoutRunner = { status: "completed", conclusion: "cancelled", runner_name: "" };

it.each<[string, GitHub, string]>([
  ["GitHub's macOS job passes", { job: ranAs("success") }, "GitHub's macOS job passed"],
  [
    "CircleCI passes while GitHub has no runner yet",
    { job: queued, circleci: "success" },
    "CircleCI passed",
  ],
  [
    "CircleCI passes and GitHub's job ended without a runner",
    { job: withoutRunner, circleci: "success" },
    "CircleCI passed",
  ],
  [
    "CircleCI passes and the fallback canceled a job that had just got a runner",
    { job: ranAs("cancelled"), circleci: "success" },
    "CircleCI passed",
  ],
  ["CircleCI passes and GitHub's run was removed", { circleci: "success" }, "CircleCI passed"],
])("passes when %s", (_, github, reason) => {
  const { passed, output } = decide(answersFor(github));
  expect(output).toContain(reason);
  expect(passed).toBe(true);
});

it.each<[string, GitHub, string]>([
  [
    "GitHub's macOS job really fails, even if CircleCI passed",
    { job: ranAs("failure"), circleci: "success" },
    "GitHub's macOS job ended as failure",
  ],
  [
    "CircleCI fails and GitHub gave up on a runner for good",
    { job: withoutRunner, circleci: "failure", attempt: 3 },
    "CircleCI ended as failure",
  ],
  [
    "CircleCI cannot run and GitHub gave up on a runner for good",
    { job: withoutRunner, circleci: "error", attempt: 3 },
    "CircleCI ended as error",
  ],
  ["CircleCI does not answer in time", { job: queued, circleci: "pending" }, "answered in time"],
  ["CircleCI never starts", { job: withoutRunner }, "answered in time"],
  [
    "GitHub's runner does not finish in time, even if CircleCI passed",
    { job: running, circleci: "success" },
    "answered in time",
  ],
])("fails when %s", (_, github, reason) => {
  const { passed, output } = decide(answersFor(github));
  expect(output).toContain(reason);
  expect(passed).toBe(false);
});

it.each<[string, GitHub]>([
  ["CircleCI failed while GitHub waited for a runner", { job: queued, circleci: "failure" }],
  ["GitHub gave up on a runner once", { job: withoutRunner }],
  [
    "CircleCI failed and GitHub gave up on a runner once",
    { job: withoutRunner, circleci: "failure" },
  ],
])("passes when GitHub's job passes after %s", (_, first) => {
  const { passed, output } = decide(
    answersFor(first),
    answersFor({ ...first, job: ranAs("success") })
  );
  expect(output).toContain("GitHub's macOS job passed");
  expect(passed).toBe(true);
});

it("keeps waiting when asking GitHub fails", () => {
  const { passed, output } = decide({}, answersFor({ job: queued, circleci: "success" }));
  expect(output).toContain("Asking GitHub failed, retrying");
  expect(passed).toBe(true);
});
