import { afterEach, beforeEach, expect, it } from "vitest";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { spawnSync } from "node:child_process";

const run = {
  id: 7,
  status: "in_progress",
  conclusion: null as string | null,
  head_sha: "abc",
  pull_requests: [{ number: 12 }],
  html_url: "https://github.com/example/app/actions/runs/7",
};
const minutesAgo = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();
const waiting = { status: "queued", created_at: minutesAgo(6) };

let directory: string;
beforeEach(() => {
  directory = mkdtempSync(join(tmpdir(), "wtm-macos-fallback-"));
});
afterEach(() => rmSync(directory, { recursive: true, force: true }));

interface GitHub {
  run?: Partial<typeof run>;
  job?: { status: string; created_at: string } | null;
  circleci?: string;
  labels?: string[];
}

function fallback({ run: changed, job = waiting, circleci, labels = [] }: GitHub) {
  const jobs = job ? [{ id: 3, name: "Rust (macOS on GitHub)", ...job }] : [];
  const statuses = circleci ? [{ context: "ci/circleci: rust-macos", state: circleci }] : [];
  const responses = {
    "repos/example/app/actions/runs/7": { ...run, ...changed },
    "repos/example/app/actions/runs/7/jobs": {
      jobs: [{ id: 1, name: "Detect changed areas", status: "completed" }, ...jobs],
    },
    "repos/example/app/commits/abc/status": { statuses },
    "repos/example/app/issues/12/labels": labels.map((name) => ({ name })),
  };
  const writes = join(directory, "writes");
  writeFileSync(
    join(directory, "gh"),
    `#!${process.execPath}
const [method, path, ...fields] = process.argv.slice(4);
if (method === "GET") process.stdout.write(JSON.stringify(${JSON.stringify(responses)}[path]));
else require("node:fs").appendFileSync(${JSON.stringify(writes)}, [method, path, ...fields].join(" ") + "\\n");
`,
    { mode: 0o700 }
  );
  const result = spawnSync(process.execPath, [resolve("scripts/macos-fallback.mjs")], {
    env: {
      ...process.env,
      PATH: `${directory}:${process.env.PATH}`,
      GITHUB_REPOSITORY: "example/app",
      RUN_ID: "7",
      POLL_SECONDS: "0",
      DEADLINE_MINUTES: "0",
    },
    encoding: "utf8",
  });
  expect(result.stderr).toBe("");
  expect(result.status).toBe(0);
  return { output: result.stdout, writes: existsSync(writes) ? readFileSync(writes, "utf8") : "" };
}

const ADD_LABEL = "POST repos/example/app/issues/12/labels -f labels[]=run-ci\n";

it("adds the label CircleCI starts on when the macOS job waits too long for a runner", () => {
  const { output, writes } = fallback({});
  expect(output).toContain("CircleCI checks PR #12");
  expect(writes).toBe(ADD_LABEL);
});

it("re-adds a label an earlier commit left, so CircleCI starts again", () => {
  expect(fallback({ labels: ["bug", "run-ci"] }).writes).toBe(
    `DELETE repos/example/app/issues/12/labels/run-ci\n${ADD_LABEL}`
  );
});

it.each<[string, GitHub, string]>([
  [
    "the macOS job got a runner",
    { job: { status: "in_progress", created_at: minutesAgo(6) } },
    "got a runner or was skipped",
  ],
  [
    "a new push canceled the run",
    { run: { status: "completed", conclusion: "cancelled" } },
    "the run ended as cancelled",
  ],
  [
    "CircleCI already checked the commit",
    { circleci: "failure" },
    "CircleCI already checked this commit",
  ],
  [
    "the run has no PR",
    { run: { pull_requests: [] } },
    "the run belongs to no PR of this repository",
  ],
  [
    "the macOS job waited less than 5 minutes",
    { job: { status: "queued", created_at: minutesAgo(1) } },
    "Stopped watching",
  ],
  ["the macOS job does not exist yet", { job: null }, "Stopped watching"],
])("leaves CircleCI alone when %s", (_, github, reason) => {
  const { output, writes } = fallback(github);
  expect(output).toContain(reason);
  expect(writes).toBe("");
});
