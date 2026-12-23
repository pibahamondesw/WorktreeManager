#!/usr/bin/env node
/**
 * Decide the required "Rust (macOS, clippy, coverage)" check: it passes when GitHub's macOS job
 * passes, or when CircleCI passes the same checks on the same commit while that job has no runner.
 * A failure on either side fails it. Run by .github/workflows/ci.yml.
 *
 * Usage: GITHUB_REPOSITORY=<owner/repo> RUN_ID=<id> RUN_ATTEMPT=<n> HEAD_SHA=<sha> node scripts/macos-required.mjs
 */
import {
  GITHUB_MACOS_JOB,
  circleciState,
  get,
  lackedRunner,
  numberFromEnv,
  sleep,
} from "./macos-fallback-api.mjs";

const { RUN_ID: runId, RUN_ATTEMPT: attempt, HEAD_SHA: sha } = process.env;
const pollSeconds = numberFromEnv("POLL_SECONDS", 30);
const deadlineMinutes = numberFromEnv("DEADLINE_MINUTES", 60);

const pass = (reason) => ({ passed: true, reason });
const fail = (reason) => ({ passed: false, reason });

function verdict() {
  const { jobs } = get(`actions/runs/${runId}/attempts/${attempt}/jobs`, { per_page: 100 });
  const job = jobs.find(({ name }) => name === GITHUB_MACOS_JOB);
  const circleci = circleciState(sha);
  if (job?.conclusion === "success") return pass("GitHub's macOS job passed");
  // Once GitHub's runner started, its result decides, so a real failure there still blocks.
  if (job?.status === "in_progress") return null;
  if (job?.status === "completed" && !lackedRunner(job))
    return fail(`GitHub's macOS job ended as ${job.conclusion}`);
  if (circleci === "success") return pass("CircleCI passed");
  // While GitHub may still find a runner, a CircleCI failure waits for it.
  if (job?.status !== "completed") return null;
  if (circleci === "failure" || circleci === "error") return fail(`CircleCI ended as ${circleci}`);
  if (!circleci) return fail("GitHub found no macOS runner and CircleCI did not start");
  return null;
}

function verdictOrWait() {
  try {
    return verdict();
  } catch (error) {
    const reason = error.message;
    console.log(`Asking GitHub failed, retrying: ${reason}`);
    return null;
  }
}

const deadline = Date.now() + deadlineMinutes * 60_000;
let result = verdictOrWait();
while (!result && Date.now() < deadline) {
  await sleep(pollSeconds);
  result = verdictOrWait();
}
result ??= fail(`Neither GitHub nor CircleCI answered within ${deadlineMinutes} minutes`);
console.log(`${result.reason}.`);
process.exitCode = result.passed ? 0 : 1;
