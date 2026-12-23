#!/usr/bin/env node
/**
 * Rerun the jobs of a failed workflow run that GitHub never assigned a runner, when nothing else
 * failed in it. Run by .github/workflows/retry-unacquired-jobs.yml.
 *
 * Usage: GITHUB_REPOSITORY=<owner/repo> RUN_ID=<id> node scripts/retry-unacquired-run.mjs
 */
import { execFileSync } from "node:child_process";

const MAX_ATTEMPTS = 3;
const PASSING = new Set(["success", "skipped", "neutral"]);
// They fail whenever a job they wait for does, so those jobs tell why.
const REQUIRED_MACOS_CHECK = "Rust (macOS, clippy, coverage)";
const REQUIRED_CHECKS = new Set(["Rust (clippy, fmt, test)", REQUIRED_MACOS_CHECK]);
const GITHUB_MACOS_JOB = "Rust (macOS on GitHub)";
const NOT_ACQUIRED = /^The job was not acquired by Runner/;

const { GITHUB_REPOSITORY: repository, RUN_ID: runId } = process.env;

function gh(...args) {
  return execFileSync("gh", ["api", ...args], { encoding: "utf8" });
}

function get(path, query = {}) {
  const fields = Object.entries(query).flatMap(([name, value]) => ["-f", `${name}=${value}`]);
  return JSON.parse(gh("--method", "GET", `repos/${repository}/${path}`, ...fields));
}

function lackedRunner(job) {
  return (
    job.conclusion === "cancelled" &&
    get(`check-runs/${job.id}/annotations`).some(({ message }) => NOT_ACQUIRED.test(message))
  );
}

/**
 * Outside PRs each CI run checks its own commit in its own concurrency group. Any other run may
 * share its group with a newer one, which rerunning the older would cancel.
 */
function isReplaced(run) {
  if (run.name === "CI" && run.event !== "pull_request") return false;
  const { workflow_runs: runs } = get(`actions/workflows/${run.workflow_id}/runs`, {
    branch: run.head_branch,
    per_page: 1,
  });
  return runs[0]?.id !== run.id;
}

/** Once CircleCI passed the macOS checks, GitHub's macOS job no longer needs a runner. */
function needsRetry(job, jobs) {
  if (PASSING.has(job.conclusion) || REQUIRED_CHECKS.has(job.name)) return false;
  return !(
    job.name === GITHUB_MACOS_JOB &&
    jobs.some(({ name, conclusion }) => name === REQUIRED_MACOS_CHECK && conclusion === "success")
  );
}

function reasonNotToRetry(run) {
  if (run.conclusion !== "failure") return `it ended as ${run.conclusion}`;
  if (run.run_attempt >= MAX_ATTEMPTS) return `it already ran ${run.run_attempt} times`;
  const { jobs } = get(`actions/runs/${run.id}/jobs`, { per_page: 100 });
  const unsuccessful = jobs.filter((job) => needsRetry(job, jobs));
  const failed = unsuccessful.find((job) => !lackedRunner(job));
  if (failed) return `"${failed.name}" did not fail for lack of a runner`;
  if (unsuccessful.length === 0) return "none of its jobs failed";
  if (isReplaced(run)) return "a newer run replaced it";
  return null;
}

const run = get(`actions/runs/${runId}`);
const reason = reasonNotToRetry(run);
if (reason) {
  console.log(`Not retrying ${run.html_url}: ${reason}.`);
} else {
  gh("--method", "POST", `repos/${repository}/actions/runs/${run.id}/rerun-failed-jobs`);
  console.log(`Retrying the jobs of ${run.html_url} that got no runner.`);
}
