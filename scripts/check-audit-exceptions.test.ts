import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { spawnSync } from "node:child_process";

let directory: string;
const checker = resolve("scripts/check-audit-exceptions.sh");

beforeEach(() => {
  directory = mkdtempSync(join(tmpdir(), "wtm-audit-exceptions-"));
});
afterEach(() => rmSync(directory, { recursive: true, force: true }));

function check(auditConfig: string) {
  const workspace = join(directory, "pnpm-workspace.yaml");
  writeFileSync(
    workspace,
    `allowBuilds:\n  esbuild: true\n${auditConfig}minimumReleaseAgeExclude:\n  - knip@6.40.0\n`
  );
  return spawnSync("/bin/sh", [checker, workspace], {
    env: { ...process.env, AUDIT_EXCEPTIONS_TODAY: "2026-12-15" },
    encoding: "utf8",
  });
}

describe("audit exceptions check", () => {
  it("accepts an empty exception list", () => {
    expect(check("auditConfig:\n  ignoreGhsas: []\n").status).toBe(0);
  });

  it("accepts an exception whose review date has not passed", () => {
    const result = check(
      "auditConfig:\n  ignoreGhsas:\n    # Only reachable from build tooling, review by 2026-12-15\n    - GHSA-aaaa-bbbb-cccc\n"
    );
    expect(result.status).toBe(0);
  });

  it("rejects an exception whose review date has passed", () => {
    const result = check(
      "auditConfig:\n  ignoreGhsas:\n    # Only reachable from build tooling, review by 2026-12-14\n    - GHSA-aaaa-bbbb-cccc\n"
    );
    expect(result.status).toBe(1);
    expect(result.stdout).toContain("GHSA-aaaa-bbbb-cccc exception expired on 2026-12-14");
  });

  it("rejects an exception without a review date", () => {
    const result = check(
      "auditConfig:\n  ignoreGhsas:\n    # Only reachable from build tooling, review by 2027-01-31\n    - GHSA-aaaa-bbbb-cccc\n    - GHSA-dddd-eeee-ffff\n"
    );
    expect(result.status).toBe(1);
    expect(result.stdout).not.toContain("GHSA-aaaa-bbbb-cccc");
    expect(result.stdout).toContain("GHSA-dddd-eeee-ffff needs");
  });
});
