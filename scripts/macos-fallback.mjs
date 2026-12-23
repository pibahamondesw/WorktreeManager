#!/usr/bin/env node
/**
 * Start CircleCI's macOS checks for a PR whose GitHub macOS job waited too long for a runner, by
 * adding the "run-ci" label CircleCI listens to. Run by .github/workflows/macos-fallback.yml.
 *
 * Usage: GITHUB_REPOSITORY=<owner/repo> RUN_ID=<id> node scripts/macos-fallback.mjs
 */
import {
  GITHUB_MACOS_JOB,
  circleciState,
  get,
  gh,
  numberFromEnv,
  sleep,
} from "./macos-fallback-api.mjs";

const LABEL = "run-ci";
const { GITHUB_REPOSITORY: repository, RUN_ID: runId } = process.env;
const pollSeconds = numberFromEnv("POLL_SECONDS", 30);
const queueMinutes = numberFromEnv("QUEUE_MINUTES", 5);
const deadlineMinutes = numberFromEnv("DEADLINE_MINUTES", 15);

function reasonToStop(run, job) {
  if (run.status === "completed") return `the run ended as ${run.conclusion}`;
  if (job && job.status !== "queued") return "GitHub's macOS job got a runner or was skipped";
  return null;
}

function queuedTooLong(job) {
  return (
    job?.status === "queued" && Date.now() - Date.parse(job.created_at) >= queueMinutes * 60_000
  );
}

function startCircleci(run) {
  if (circleciState(run.head_sha)) return "CircleCI already checked this commit";
  const pr = run.pull_requests[0]?.number;
  if (!pr) return "the run belongs to no PR of this repository";
  // CircleCI starts on the label being added, so a label left by an earlier commit goes first.
  if (get(`issues/${pr}/labels`).some(({ name }) => name === LABEL))
    gh("--method", "DELETE", `repos/${repository}/issues/${pr}/labels/${LABEL}`);
  gh("--method", "POST", `repos/${repository}/issues/${pr}/labels`, "-f", `labels[]=${LABEL}`);
  return `GitHub's macOS job waited ${queueMinutes} minutes for a runner, so CircleCI checks PR #${pr}`;
}

async function outcome() {
  const deadline = Date.now() + deadlineMinutes * 60_000;
  for (;;) {
    const run = get(`actions/runs/${runId}`);
    const { jobs } = get(`actions/runs/${runId}/jobs`, { per_page: 100 });
    const job = jobs.find(({ name }) => name === GITHUB_MACOS_JOB);
    const reason = reasonToStop(run, job);
    if (reason) return `Not starting CircleCI for ${run.html_url}: ${reason}`;
    if (queuedTooLong(job)) return startCircleci(run);
    if (Date.now() >= deadline)
      return `Stopped watching ${run.html_url} after ${deadlineMinutes} minutes`;
    await sleep(pollSeconds);
  }
}

console.log(`${await outcome()}.`);
