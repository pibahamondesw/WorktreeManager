/** GitHub API calls shared by the macOS fallback scripts, through the `gh` CLI. */
import { execFileSync } from "node:child_process";

export const GITHUB_MACOS_JOB = "Rust (macOS on GitHub)";
const CIRCLECI_STATUS = "ci/circleci: rust-macos";
const NOT_ACQUIRED = /^The job was not acquired by Runner/;

const repository = process.env.GITHUB_REPOSITORY;

export function gh(...args) {
  return execFileSync("gh", ["api", ...args], { encoding: "utf8" });
}

export function get(path, query = {}) {
  const fields = Object.entries(query).flatMap(([name, value]) => ["-f", `${name}=${value}`]);
  return JSON.parse(gh("--method", "GET", `repos/${repository}/${path}`, ...fields));
}

export function circleciState(sha) {
  const { statuses } = get(`commits/${sha}/status`);
  return statuses.find(({ context }) => context === CIRCLECI_STATUS)?.state;
}

export function lackedRunner(job) {
  return (
    job.conclusion === "cancelled" &&
    get(`check-runs/${job.id}/annotations`).some(({ message }) => NOT_ACQUIRED.test(message))
  );
}

export function numberFromEnv(name, fallback) {
  return Number(process.env[name] ?? fallback);
}

export function sleep(seconds) {
  return new Promise((done) => setTimeout(done, seconds * 1000));
}
