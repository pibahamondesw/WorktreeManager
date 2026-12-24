import { afterEach, beforeEach, expect, it } from "vitest";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { spawnSync } from "node:child_process";

const NOT_ACQUIRED =
  "The job was not acquired by Runner of type hosted even after multiple attempts";

const run = {
  id: 7,
  name: "CI",
  workflow_id: 3,
  conclusion: "failure",
  run_attempt: 1,
  head_branch: "feature",
  event: "pull_request",
  html_url: "https://github.com/example/app/actions/runs/7",
};
const passed = { id: 1, name: "Lint", conclusion: "success" };
const skipped = { id: 2, name: "Docs", conclusion: "skipped" };
const noRunner = { id: 3, name: "macOS", conclusion: "cancelled" };
const broken = { id: 4, name: "Tests", conclusion: "failure" };
const requiredChecks = [
  "Rust (clippy, fmt, test)",
  "Frontend (lint, typecheck, test)",
  "Rust (macOS, clippy, coverage)",
].map((name, index) => ({ id: 5 + index, name, conclusion: "failure" }));

let directory: string;
beforeEach(() => {
  directory = mkdtempSync(join(tmpdir(), "wtm-retry-run-"));
});
afterEach(() => rmSync(directory, { recursive: true, force: true }));

interface GitHub {
  run?: Partial<typeof run>;
  jobs?: { id: number; name: string; conclusion: string }[];
  annotations?: Record<number, string[]>;
  newestRun?: number;
}

function retry({
  run: changed,
  jobs = [passed, skipped, noRunner],
  annotations = { [noRunner.id]: ["Longer queue times", NOT_ACQUIRED] },
  newestRun = run.id,
}: GitHub) {
  const responses: Record<string, unknown> = {
    "repos/example/app/actions/runs/7": { ...run, ...changed },
    "repos/example/app/actions/runs/7/jobs": { jobs },
    "repos/example/app/actions/workflows/3/runs": { workflow_runs: [{ id: newestRun }] },
  };
  for (const { id } of jobs) {
    const messages = annotations[id] ?? [];
    responses[`repos/example/app/check-runs/${id}/annotations`] = messages.map((message) => ({
      message,
    }));
  }
  const reruns = join(directory, "reruns");
  writeFileSync(
    join(directory, "gh"),
    `#!${process.execPath}
const [, , method, path] = process.argv.slice(2);
if (method === "POST") require("node:fs").appendFileSync(${JSON.stringify(reruns)}, path + "\\n");
else if (process.argv.some((arg) => arg.startsWith("event="))) process.stdout.write(${JSON.stringify(JSON.stringify({ workflow_runs: [{ id: run.id }] }))});
else process.stdout.write(JSON.stringify(${JSON.stringify(responses)}[path]));
`,
    { mode: 0o700 }
  );
  const result = spawnSync(process.execPath, [resolve("scripts/retry-unacquired-run.mjs")], {
    env: {
      ...process.env,
      PATH: `${directory}:${process.env.PATH}`,
      GITHUB_REPOSITORY: "example/app",
      RUN_ID: "7",
    },
    encoding: "utf8",
  });
  expect(result.stderr).toBe("");
  expect(result.status).toBe(0);
  return { output: result.stdout, rerun: existsSync(reruns) ? readFileSync(reruns, "utf8") : "" };
}

it("reruns the failed jobs when they only lacked a runner", () => {
  expect(retry({}).rerun).toBe("repos/example/app/actions/runs/7/rerun-failed-jobs\n");
});

it("reruns them when the required checks failed only because of them", () => {
  expect(retry({ jobs: [noRunner, ...requiredChecks] }).rerun).not.toBe("");
});

it("reruns a CI run on main even when a newer commit has its own", () => {
  expect(retry({ run: { event: "push" }, newestRun: 8 }).rerun).not.toBe("");
});

it.each<[string, GitHub, string]>([
  ["a real failure", { jobs: [passed, broken] }, '"Tests" did not fail for lack of a runner'],
  [
    "a real failure next to a job without a runner",
    { jobs: [broken, noRunner] },
    '"Tests" did not fail for lack of a runner',
  ],
  [
    "a real failure the required checks repeat",
    { jobs: [broken, noRunner, ...requiredChecks] },
    '"Tests" did not fail for lack of a runner',
  ],
  [
    "a job canceled for another reason",
    { annotations: { [noRunner.id]: ["The operation was canceled."] } },
    '"macOS" did not fail for lack of a runner',
  ],
  ["a run a new push canceled", { run: { conclusion: "cancelled" } }, "it ended as cancelled"],
  ["a run out of attempts", { run: { run_attempt: 3 } }, "it already ran 3 times"],
  ["a run a newer one of any event replaced", { newestRun: 8 }, "a newer run replaced it"],
  [
    "a release a newer one replaced",
    { run: { name: "Release", event: "push" }, newestRun: 8 },
    "a newer run replaced it",
  ],
  ["a run without failed jobs", { jobs: [passed] }, "none of its jobs failed"],
])("leaves %s alone", (_, github, reason) => {
  const { output, rerun } = retry(github);
  expect(output).toContain(reason);
  expect(rerun).toBe("");
});
