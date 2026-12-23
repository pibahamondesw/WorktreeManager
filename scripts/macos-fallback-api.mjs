/** What the macOS fallback scripts ask GitHub, through the `gh` CLI. */
import { execFileSync } from "node:child_process";

const GITHUB_MACOS_JOB = "Rust (macOS on GitHub)";
const CIRCLECI_STATUS = "ci/circleci: rust-macos";

const repository = process.env.GITHUB_REPOSITORY;

export function request(method, path, fields = {}) {
  const flags = Object.entries(fields).flatMap(([name, value]) => ["-f", `${name}=${value}`]);
  const args = ["api", "--method", method, `repos/${repository}/${path}`, ...flags];
  return execFileSync("gh", args, { encoding: "utf8" });
}

export function get(path, query) {
  return JSON.parse(request("GET", path, query));
}

export function githubMacosJob(runId) {
  const { jobs } = get(`actions/runs/${runId}/jobs`, { per_page: 100 });
  return jobs.find(({ name }) => name === GITHUB_MACOS_JOB);
}

export function circleciState(sha) {
  const { statuses } = get(`commits/${sha}/status`);
  return statuses.find(({ context }) => context === CIRCLECI_STATUS)?.state;
}

/** Repeats `check` until it returns a result, or null after DEADLINE_MINUTES. */
export async function waitFor(check) {
  const { POLL_SECONDS: seconds = 60, DEADLINE_MINUTES: minutes = 60 } = process.env;
  const deadline = Date.now() + minutes * 60_000;
  for (;;) {
    try {
      const result = check();
      if (result) return result;
    } catch (error) {
      console.log(`Asking GitHub failed, retrying: ${error.message}`);
    }
    if (Date.now() >= deadline) return null;
    await new Promise((done) => setTimeout(done, seconds * 1000));
  }
}
