import { afterEach, beforeEach, expect, it } from "vitest";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { spawnSync } from "node:child_process";

const NOT_ACQUIRED =
  "The job was not acquired by Runner of type hosted even after multiple attempts";
const MACOS_JOB = { id: 3, name: "Rust (macOS on GitHub)" };

let directory: string;
beforeEach(() => {
  directory = mkdtempSync(join(tmpdir(), "wtm-macos-required-"));
});
afterEach(() => rmSync(directory, { recursive: true, force: true }));

interface GitHub {
  job: { status: string; conclusion?: string | null };
  annotations?: string[];
  circleci?: string;
}

function responsesFor({ job, annotations = [], circleci }: GitHub) {
  const statuses = circleci ? [{ context: "ci/circleci: rust-macos", state: circleci }] : [];
  return {
    "repos/example/app/actions/runs/7/attempts/2/jobs": { jobs: [{ ...MACOS_JOB, ...job }] },
    "repos/example/app/commits/abc/status": {
      statuses: [{ context: "ci/other", state: "success" }, ...statuses],
    },
    [`repos/example/app/check-runs/${MACOS_JOB.id}/annotations`]: annotations.map((message) => ({
      message,
    })),
  };
}

/** Answers the first poll from `first` ("unreachable" fails it) and later ones from `later`. */
function decide(first: GitHub | "unreachable", later?: GitHub) {
  const polls = join(directory, "polls");
  const answers = [first === "unreachable" ? null : responsesFor(first)];
  if (later) answers.push(responsesFor(later));
  writeFileSync(
    join(directory, "gh"),
    `#!${process.execPath}
const fs = require("node:fs");
const path = process.argv[5];
const answers = ${JSON.stringify(answers)};
let poll = fs.existsSync(${JSON.stringify(polls)}) ? Number(fs.readFileSync(${JSON.stringify(polls)}, "utf8")) : 0;
if (path.endsWith("/jobs")) fs.writeFileSync(${JSON.stringify(polls)}, String(++poll));
const answer = answers[Math.min(poll, answers.length) - 1];
if (!answer) process.exit(1);
process.stdout.write(JSON.stringify(answer[path]));
`,
    { mode: 0o700 }
  );
  const result = spawnSync(process.execPath, [resolve("scripts/macos-required.mjs")], {
    env: {
      ...process.env,
      PATH: `${directory}:${process.env.PATH}`,
      GITHUB_REPOSITORY: "example/app",
      RUN_ID: "7",
      RUN_ATTEMPT: "2",
      HEAD_SHA: "abc",
      POLL_SECONDS: "0",
      DEADLINE_MINUTES: later ? "1" : "0",
    },
    encoding: "utf8",
  });
  expect(result.stderr).toBe("");
  return { passed: result.status === 0, output: result.stdout };
}

const queued = { status: "queued", conclusion: null };
const running = { status: "in_progress", conclusion: null };
const noRunner = {
  job: { status: "completed", conclusion: "cancelled" },
  annotations: [NOT_ACQUIRED],
};

it.each<[string, GitHub, string]>([
  [
    "GitHub's macOS job passes",
    { job: { status: "completed", conclusion: "success" } },
    "GitHub's macOS job passed",
  ],
  [
    "CircleCI passes while GitHub has no runner yet",
    { job: queued, circleci: "success" },
    "CircleCI passed",
  ],
  [
    "CircleCI passes after GitHub gave up on a runner",
    { ...noRunner, circleci: "success" },
    "CircleCI passed",
  ],
])("passes when %s", (_, github, reason) => {
  const { passed, output } = decide(github);
  expect(output).toContain(reason);
  expect(passed).toBe(true);
});

it.each<[string, GitHub, string]>([
  [
    "GitHub's macOS job really fails, even if CircleCI passed",
    { job: { status: "completed", conclusion: "failure" }, circleci: "success" },
    "GitHub's macOS job ended as failure",
  ],
  [
    "a new push cancels GitHub's macOS job",
    {
      job: { status: "completed", conclusion: "cancelled" },
      annotations: ["The operation was canceled."],
    },
    "GitHub's macOS job ended as cancelled",
  ],
  [
    "CircleCI fails and GitHub gives up on a runner",
    { ...noRunner, circleci: "failure" },
    "CircleCI ended as failure",
  ],
  [
    "CircleCI fails and GitHub never finds a runner in time",
    { job: queued, circleci: "failure" },
    "Neither GitHub nor CircleCI answered",
  ],
  ["CircleCI cannot run", { ...noRunner, circleci: "error" }, "CircleCI ended as error"],
  ["GitHub gives up on a runner and CircleCI never started", noRunner, "CircleCI did not start"],
  [
    "CircleCI does not answer in time",
    { job: queued, circleci: "pending" },
    "Neither GitHub nor CircleCI answered within 0 minutes",
  ],
  [
    "CircleCI passed but GitHub's runner started and has not finished in time",
    { job: running, circleci: "success" },
    "Neither GitHub nor CircleCI answered",
  ],
])("fails when %s", (_, github, reason) => {
  const { passed, output } = decide(github);
  expect(output).toContain(reason);
  expect(passed).toBe(false);
});

it("passes when GitHub's runner passes after CircleCI failed", () => {
  const { passed, output } = decide(
    { job: running, circleci: "failure" },
    { job: { status: "completed", conclusion: "success" }, circleci: "failure" }
  );
  expect(output).toContain("GitHub's macOS job passed");
  expect(passed).toBe(true);
});

it("keeps waiting when asking GitHub fails", () => {
  const { passed, output } = decide("unreachable", { job: queued, circleci: "success" });
  expect(output).toContain("Asking GitHub failed, retrying");
  expect(output).toContain("CircleCI passed");
  expect(passed).toBe(true);
});
