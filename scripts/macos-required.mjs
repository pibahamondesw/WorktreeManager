#!/usr/bin/env node
/**
 * Decide the required "Rust (macOS, clippy, coverage)" check of a PR: it passes when GitHub's
 * macOS job passes, or when CircleCI passes the same checks on the same commit while that job has
 * no runner. Run by .github/workflows/ci.yml.
 *
 * Usage: GITHUB_REPOSITORY=<owner/repo> HEAD_SHA=<sha> node scripts/macos-required.mjs
 */
import { circleciState, get, githubMacosJob, waitFor } from "./macos-fallback-api.mjs";

// As many as scripts/retry-unacquired-run.mjs gives a run without a runner.
const MAX_ATTEMPTS = 3;
const { HEAD_SHA: sha } = process.env;

const pass = (reason) => ({ passed: true, reason });
const fail = (reason) => ({ passed: false, reason });

function newestMacosRun() {
  const { workflow_runs: runs } = get("actions/workflows/macos.yml/runs", {
    event: "pull_request",
    head_sha: sha,
    per_page: 1,
  });
  return runs[0];
}

function verdict() {
  const run = newestMacosRun();
  const job = run && githubMacosJob(run.id);
  if (job?.status === "in_progress") return null;
  if (job?.conclusion === "success") return pass("GitHub's macOS job passed");
  // GitHub cancels a job it finds no runner for, so a canceled one says nothing about the code.
  const canceled = job?.conclusion === "cancelled";
  if (job?.status === "completed" && !canceled)
    return fail(`GitHub's macOS job ended as ${job.conclusion}`);
  const circleci = circleciState(sha);
  if (circleci === "success") return pass("CircleCI passed");
  // While GitHub may still find a runner, a CircleCI failure waits for it.
  const lastAttempt = canceled && run.run_attempt >= MAX_ATTEMPTS;
  if (lastAttempt && ["failure", "error"].includes(circleci))
    return fail(`CircleCI ended as ${circleci}`);
  return null;
}

const { passed, reason } =
  (await waitFor(verdict)) ?? fail("Neither GitHub nor CircleCI answered in time");
console.log(`${reason}.`);
process.exitCode = passed ? 0 : 1;
