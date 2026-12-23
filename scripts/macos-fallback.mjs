#!/usr/bin/env node
/**
 * Have CircleCI run a PR's macOS checks when GitHub's job waits too long for a runner, by adding
 * the "run-ci" label CircleCI listens to. Once CircleCI passes, remove GitHub's run if it never got
 * a runner: it would end as cancelled and show the PR as failed. Run by
 * .github/workflows/macos-fallback.yml.
 *
 * Usage: GITHUB_REPOSITORY=<owner/repo> RUN_ID=<id> node scripts/macos-fallback.mjs
 */
import { circleciState, get, githubMacosJob, request, waitFor } from "./macos-fallback-api.mjs";

const LABEL = "run-ci";
const QUEUE_MINUTES = 5;
const { RUN_ID: runId } = process.env;

let circleciRequested = false;
let cancelRequested = false;

/** GitHub gave up on finding a runner, or this script canceled the job. */
function endedWithoutResult(job) {
  return job.conclusion === "cancelled" && (!job.runner_name || cancelRequested);
}

function waitedTooLong(job) {
  return (
    job.status === "completed" || Date.now() - Date.parse(job.created_at) >= QUEUE_MINUTES * 60_000
  );
}

function requestCircleci(pr) {
  // CircleCI starts on the label being added, so a label left by an earlier commit goes first.
  if (get(`issues/${pr}/labels`).some(({ name }) => name === LABEL))
    request("DELETE", `issues/${pr}/labels/${LABEL}`);
  request("POST", `issues/${pr}/labels`, { "labels[]": LABEL });
  circleciRequested = true;
  console.log(`GitHub has no macOS runner, so CircleCI checks PR #${pr}.`);
}

function step() {
  const run = get(`actions/runs/${runId}`);
  const job = githubMacosJob(runId);
  const ended = run.status === "completed";
  if (!job) return ended ? "the run ended before its macOS job" : null;
  // A runner can take the job right before the cancellation reaches it.
  if (job.status === "in_progress" && cancelRequested) return null;
  if (job.status !== "queued" && !endedWithoutResult(job))
    return "GitHub's macOS job got a runner or was skipped";

  const circleci = circleciState(run.head_sha);
  if (circleci === "success" && ended) {
    request("DELETE", `actions/runs/${runId}`);
    return "CircleCI passed, so GitHub's run without a runner was removed";
  }
  if (circleci === "success") {
    request("POST", `actions/runs/${runId}/cancel`);
    cancelRequested = true;
    return null;
  }
  if (run.conclusion === "cancelled") return "the run was canceled";
  if (circleci === "failure" || circleci === "error") return `CircleCI ended as ${circleci}`;
  if (circleci || circleciRequested || !waitedTooLong(job)) return null;
  const pr = run.pull_requests[0]?.number;
  if (!pr) return "the run belongs to no open PR of this repository";
  requestCircleci(pr);
  return null;
}

const reason = (await waitFor(step)) ?? "neither GitHub nor CircleCI answered in time";
console.log(`Stopped watching run ${runId}: ${reason}.`);
