import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

/** What GitHub answers to each GET path. A missing path makes `gh` fail. */
export type Answers = Record<string, unknown>;

/**
 * Runs a script with a `gh` that answers its n-th poll from `polls[n]` (the last one repeats) and
 * records its writes. A poll starts when `firstPath` is requested.
 */
export function runWithFakeGh(
  script: string,
  firstPath: string,
  polls: Answers[],
  env: Record<string, string>
) {
  const directory = mkdtempSync(join(tmpdir(), "wtm-fake-gh-"));
  try {
    const poll = join(directory, "poll");
    const writes = join(directory, "writes");
    writeFileSync(poll, "0");
    writeFileSync(
      join(directory, "gh"),
      `#!${process.execPath}
const fs = require("node:fs");
const { firstPath, polls, poll, writes } = ${JSON.stringify({ firstPath, polls, poll, writes })};
const [method, path, ...fields] = process.argv.slice(4);
const route = path.replace("repos/example/app/", "");
if (method !== "GET") {
  fs.appendFileSync(writes, [method, route, ...fields].join(" ") + "\\n");
  process.exit(0);
}
const current = Number(fs.readFileSync(poll, "utf8")) + (route === firstPath ? 1 : 0);
fs.writeFileSync(poll, String(current));
const answer = polls[Math.min(current, polls.length) - 1][route];
if (answer === undefined) process.exit(1);
process.stdout.write(JSON.stringify(answer));
`,
      { mode: 0o700 }
    );
    const result = spawnSync(process.execPath, [resolve(script)], {
      env: {
        ...process.env,
        PATH: `${directory}:${process.env.PATH}`,
        GITHUB_REPOSITORY: "example/app",
        POLL_SECONDS: "0",
        // One poll reaches the deadline; several need time to reach the last one.
        DEADLINE_MINUTES: polls.length > 1 ? "1" : "0",
        ...env,
      },
      encoding: "utf8",
    });
    return {
      status: result.status,
      stderr: result.stderr,
      output: result.stdout,
      writes: existsSync(writes) ? readFileSync(writes, "utf8").trim().split("\n") : [],
    };
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}
