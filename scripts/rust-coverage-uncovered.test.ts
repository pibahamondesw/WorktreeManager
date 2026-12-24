import { afterEach, beforeEach, expect, it } from "vitest";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

let directory: string;

beforeEach(() => {
  directory = mkdtempSync(join(tmpdir(), "wtm-coverage-uncovered-"));
});

afterEach(() => rmSync(directory, { recursive: true, force: true }));

function annotate(uncovered: Record<string, number[]>) {
  const report = join(directory, "diff-coverage.json");
  const summary = join(directory, "summary.md");
  const stats = Object.fromEntries(
    Object.entries(uncovered).map(([path, lines]) => [path, { violation_lines: lines }])
  );
  writeFileSync(report, JSON.stringify({ src_stats: stats }));
  const result = spawnSync(
    "python3",
    [resolve("scripts/rust-coverage-uncovered.py"), report, "linux"],
    { env: { ...process.env, GITHUB_STEP_SUMMARY: summary }, encoding: "utf8", timeout: 15_000 }
  );
  expect(result.stderr).toBe("");
  expect(result.status).toBe(0);
  return {
    annotations: result.stdout.split("\n").filter(Boolean),
    summary: existsSync(summary) ? readFileSync(summary, "utf8") : "",
  };
}

const annotation = (path: string, start: number, end: number, message: string) =>
  `::error file=${path},line=${start},endLine=${end},title=Rust lines not covered on Linux::${message}`;

it("reports nothing without uncovered lines", () => {
  expect(annotate({ "src/a.rs": [] })).toEqual({ annotations: [], summary: "" });
});

it("groups contiguous lines and covers several files", () => {
  const { annotations, summary } = annotate({ "src/b.rs": [7], "src/a.rs": [3, 4, 5, 9] });
  expect(annotations).toEqual([
    annotation("src/a.rs", 3, 5, "No test covers src/a.rs:3-5."),
    annotation("src/a.rs", 9, 9, "No test covers src/a.rs:9."),
    annotation("src/b.rs", 7, 7, "No test covers src/b.rs:7."),
  ]);
  expect(summary).toContain("- `src/a.rs`: 3-5, 9\n- `src/b.rs`: 7\n");
});

it("annotates each range up to the limit", () => {
  const { annotations } = annotate({ "src/a.rs": [1, 3, 5, 7, 9, 11, 13, 15, 17] });
  expect(annotations).toHaveLength(9);
  expect(annotations[8]).toBe(annotation("src/a.rs", 17, 17, "No test covers src/a.rs:17."));
});

it("lists the ranges over the limit in the last annotation and all of them in the summary", () => {
  const { annotations, summary } = annotate({
    "src/a.rs": [1, 3, 5, 7, 9, 11, 13, 15, 17],
    "src/b.rs": [2, 3],
  });
  expect(annotations).toHaveLength(9);
  expect(annotations[8]).toBe(
    annotation("src/a.rs", 17, 17, "2 more uncovered ranges:%0Asrc/a.rs: 17%0Asrc/b.rs: 2-3")
  );
  expect(summary).toContain("- `src/a.rs`: 1, 3, 5, 7, 9, 11, 13, 15, 17\n- `src/b.rs`: 2-3\n");
});

it("escapes paths for workflow commands", () => {
  expect(annotate({ "src/a,b:100%.rs": [1] }).annotations).toEqual([
    annotation("src/a%2Cb%3A100%25.rs", 1, 1, "No test covers src/a,b:100%25.rs:1."),
  ]);
});
