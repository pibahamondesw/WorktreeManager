import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { spawnSync } from "node:child_process";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const LCOV = "SF:/repo/src-tauri/crates/base/src/lib.rs\nend_of_record\n";
const CRATE_TESTS = {
  app_lib: "unit tests",
  wtm_automations: "automations tests",
  wtm_base: "base tests",
  wtm_chat: "chat tests",
};
const TEST_TOOLS = [...Object.values(CRATE_TESTS), "menu"];

let directory: string;

function executable(name: string, source: string) {
  writeFileSync(join(directory, "bin", name), `#!${process.execPath}\n${source}`, {
    mode: 0o700,
  });
}

beforeEach(() => {
  directory = mkdtempSync(join(tmpdir(), "wtm-rust-coverage-"));
  mkdirSync(join(directory, "bin"));
  mkdirSync(join(directory, "scripts"));
  mkdirSync(join(directory, "src-tauri/crates/base"), { recursive: true });
  copyFileSync(resolve("scripts/rust-coverage.sh"), join(directory, "scripts/rust-coverage.sh"));
  copyFileSync(
    resolve("scripts/rust-coverage-report.py"),
    join(directory, "scripts/rust-coverage-report.py")
  );
  copyFileSync(
    resolve("scripts/rust-coverage-uncovered.py"),
    join(directory, "scripts/rust-coverage-uncovered.py")
  );
  executable(
    "git",
    `const fs = require("node:fs");
const args = process.argv.slice(2);
fs.appendFileSync(process.env.COVERAGE_LOG, JSON.stringify({tool:"git", args}) + "\\n");
if (args[0] === "merge-base") console.log("fixture-ancestor");
else if (args[0] === "ls-files" && process.env.TEST_UNTRACKED_FILE) process.stdout.write(process.env.TEST_UNTRACKED_FILE + "\\0");
else if (args.includes("--no-index")) { process.stdout.write("new source patch\\n"); process.exit(1); }
else if (args[0] === "diff") process.stdout.write("fixture patch\\n");`
  );
  executable("uname", 'console.log(process.env.TEST_PLATFORM || "Darwin");');
  executable(
    "rustup",
    `const fs = require("node:fs");
const path = require("node:path");
const args = process.argv.slice(2);
fs.appendFileSync(process.env.COVERAGE_LOG, JSON.stringify({
  tool: "rustup", args,
  target: process.env.CARGO_TARGET_DIR,
  flags: process.env.RUSTFLAGS,
}) + "\\n");
if (args.includes("--version")) {
  console.log(process.env.TEST_VERSION || "cargo-llvm-cov 0.9.1");
} else if (args.includes("rustc")) {
  console.log("rustc 1.93.1");
} else if (args.includes("show-env")) {
  console.log("export LLVM_PROFILE_FILE='" + process.env.CARGO_TARGET_DIR + "/test-%p.profraw'");
} else if (args[3] === "test") {
  if (process.env.BUILD_EXIT) process.exit(Number(process.env.BUILD_EXIT));
  console.log("non-JSON compiler output");
  for (const [name, kind, test] of [
    ["app_lib", ["rlib"], false],
    ["app_lib", ["rlib"], true],
    ["wtm_automations", ["lib"], true],
    ["wtm_base", ["lib"], true],
    ["wtm_chat", ["lib"], true],
    ["worktree-manager", ["bin"], false],
    ["menu", ["test"], false],
  ]) {
    if (name === process.env.MISSING_UNIT) continue;
    console.log(JSON.stringify({
      reason: "compiler-artifact", target: { name, kind }, profile: { test },
      executable: path.join(process.cwd(), "bin", test ? ${JSON.stringify(CRATE_TESTS)}[name] : name),
      fresh: process.env.FRESH === "1",
    }));
  }
  console.log(JSON.stringify({reason: "build-finished", success: true}));
} else if (args.includes("report")) {
  fs.writeFileSync(args[args.indexOf("--output-path") + 1], args.includes("--lcov") ? process.env.TEST_LCOV || ${JSON.stringify(LCOV)} : args.includes("--json") && !args.includes("--summary-only") ? '{"data":[{"functions":[]}]}' : "report");
}
`
  );
  for (const name of TEST_TOOLS) {
    executable(
      name,
      `const fs = require("node:fs");
const tool = ${JSON.stringify(name)};
const args = process.argv.slice(2);
fs.appendFileSync(process.env.COVERAGE_LOG, JSON.stringify({
  tool, args, cwd: process.cwd(), profile: process.env.LLVM_PROFILE_FILE,
}) + "\\n");
process.exit(Number(process.env[tool === "menu" ? "MENU_EXIT" : "UNIT_EXIT"] || "0"));
`
    );
  }
  executable(
    "diff-cover",
    `const fs = require("node:fs");
fs.appendFileSync(process.env.COVERAGE_LOG, JSON.stringify({tool: "diff-cover", args: process.argv.slice(2)}) + "\\n");
const report = process.argv.find((arg) => arg.startsWith("json:")).slice("json:".length);
fs.writeFileSync(report, JSON.stringify({src_stats: {"src-tauri/src/a.rs": {violation_lines: [4, 5]}}}));
process.exit(Number(process.env.DIFF_EXIT || "0"));
`
  );
});

afterEach(() => rmSync(directory, { recursive: true, force: true }));

function run(env: NodeJS.ProcessEnv = {}) {
  return spawnSync("/bin/sh", [join(directory, "scripts/rust-coverage.sh")], {
    env: {
      ...process.env,
      PATH: `${join(directory, "bin")}:${process.env.PATH}`,
      CARGO_TARGET_DIR: join(directory, "target"),
      CARGO_LLVM_COV_TARGET_DIR: "",
      RUSTFLAGS: "",
      COVERAGE_BASE: "fixture-base",
      COVERAGE_LOG: join(directory, "calls.jsonl"),
      GITHUB_ACTIONS: "",
      GITHUB_STEP_SUMMARY: join(directory, "summary.md"),
      ...env,
    },
    encoding: "utf8",
    timeout: 15_000,
  });
}

type RecordedCommand = {
  tool: string;
  args: string[];
  target?: string;
  flags?: string;
  cwd?: string;
  profile?: string;
};

function calls(): RecordedCommand[] {
  return readFileSync(join(directory, "calls.jsonl"), "utf8")
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line) as RecordedCommand);
}

describe("Rust coverage pipeline", () => {
  it.each([{ FRESH: "0" }, { FRESH: "1" }])(
    "builds once and runs every compiled test, including cached artifacts (%j)",
    (env) => {
      const result = run(env);
      expect(result.status).toBe(0);
      const commands = calls();
      const builds = commands.filter((call) => call.tool === "rustup" && call.args[3] === "test");
      expect(builds).toHaveLength(1);
      expect(builds[0].args).toEqual([
        "run",
        "1.93.1",
        "cargo",
        "test",
        "--locked",
        "--manifest-path",
        "src-tauri/Cargo.toml",
        "--workspace",
        "--tests",
        "--no-run",
        "--message-format=json-render-diagnostics",
      ]);
      expect(commands.find((call) => call.tool === "unit tests")?.args).toEqual([]);
      expect(commands.find((call) => call.tool === "menu")?.args).toEqual([]);
      const tests = commands.filter((call) => TEST_TOOLS.includes(call.tool));
      expect(tests).toHaveLength(TEST_TOOLS.length);
      expect(tests.every((call) => call.cwd === realpathSync(join(directory, "src-tauri")))).toBe(
        true
      );
      expect(tests.every((call) => call.profile?.endsWith("/test-%p.profraw"))).toBe(true);
      expect(commands.at(-1)?.args).toContain("--fail-under=100");
      expect(commands.at(-1)?.args).toEqual(
        expect.arrayContaining(["--exclude", "*src-tauri/src/lib.rs"])
      );
      expect(commands.at(-1)?.args).toContain("--compare-branch=fixture-base");
      expect(commands.at(-1)?.args).toContain("--diff-file=coverage/rust/macos/changes.diff");
      expect(readFileSync(join(directory, "coverage/rust/macos/changes.diff"), "utf8")).toBe(
        "fixture patch\n"
      );
      expect(readFileSync(join(directory, "coverage/rust/macos/diff-lcov.info"), "utf8")).toBe(
        LCOV
      );
      expect(
        commands.find((call) => call.tool === "git" && call.args[0] === "merge-base")?.args
      ).toEqual(["merge-base", "fixture-base", "HEAD"]);
      expect(commands.find((call) => call.tool === "git" && call.args[0] === "diff")?.args).toEqual(
        ["diff", "fixture-ancestor", "--", "src-tauri/src", "src-tauri/crates"]
      );
      expect(readFileSync(join(directory, "coverage/rust/macos/lcov.info"), "utf8")).toBe(LCOV);
      expect(readFileSync(join(directory, "coverage/rust/macos/summary.json"), "utf8")).toBe(
        "report"
      );
    }
  );

  it("cleans only the instrumented workspace and preserves configured compiler flags", () => {
    const flags = "-C debuginfo=line-tables-only";
    const target = join(directory, "custom coverage target");
    expect(run({ RUSTFLAGS: flags, CARGO_LLVM_COV_TARGET_DIR: target }).status).toBe(0);
    const commands = calls().filter((call) => call.tool === "rustup");
    expect(commands.every((call) => call.target === target && call.flags === flags)).toBe(true);
    expect(commands.find((call) => call.args.includes("clean"))?.args).toContain("--workspace");
  });

  it.each([{ UNIT_EXIT: "7" }, { MENU_EXIT: "8" }])(
    "reports coverage and runs every target even when a test target fails (%j)",
    (env) => {
      expect(run(env).status).toBe(Number(env.UNIT_EXIT || env.MENU_EXIT));
      expect(calls().filter((call) => TEST_TOOLS.includes(call.tool))).toHaveLength(
        TEST_TOOLS.length
      );
      expect(calls().at(-1)?.tool).toBe("diff-cover");
    }
  );

  it("fails the diff coverage gate", () => {
    expect(run({ DIFF_EXIT: "1" }).status).toBe(1);
  });

  it.each([
    ["Darwin", "macOS"],
    ["Linux", "Linux"],
  ])("annotates the uncovered lines of a %s job on GitHub", (platform, name) => {
    writeFileSync(join(directory, "scripts/macos-changes.py"), "");
    const result = run({ DIFF_EXIT: "1", GITHUB_ACTIONS: "true", TEST_PLATFORM: platform });
    expect(result.status).toBe(1);
    expect(result.stdout).toContain(
      `::error file=src-tauri/src/a.rs,line=4,endLine=5,title=Rust lines not covered on ${name}::`
    );
    expect(result.stdout).not.toContain("Tests also failed");
    expect(readFileSync(join(directory, "summary.md"), "utf8")).toContain(
      "- `src-tauri/src/a.rs`: 4-5"
    );
  });

  it("keeps the test failure when coverage is also incomplete", () => {
    const result = run({ DIFF_EXIT: "1", GITHUB_ACTIONS: "true", UNIT_EXIT: "7" });
    expect(result.status).toBe(7);
    expect(result.stdout).toContain("Tests also failed");
  });

  it("does not print GitHub annotations locally", () => {
    const result = run({ DIFF_EXIT: "1" });
    expect(result.status).toBe(1);
    expect(result.stdout).not.toContain("::error");
    expect(existsSync(join(directory, "summary.md"))).toBe(false);
  });

  it("includes untracked Rust source files in the current diff without staging them", () => {
    const name = "src-tauri/src/new file.rs";
    expect(run({ TEST_UNTRACKED_FILE: name }).status).toBe(0);
    expect(
      calls().find((call) => call.tool === "git" && call.args.includes("--no-index"))?.args
    ).toEqual(["diff", "--no-index", "--", "/dev/null", name]);
    expect(readFileSync(join(directory, "coverage/rust/macos/changes.diff"), "utf8")).toBe(
      "fixture patch\nnew source patch\n"
    );
  });

  it.each(Object.keys(CRATE_TESTS))("rejects a build without the %s unit tests", (name) => {
    const result = run({ MISSING_UNIT: name });
    expect(result.status).toBe(1);
    expect(result.stderr).toContain(`Expected the unit test executables of ${name}`);
    expect(calls().some((call) => TEST_TOOLS.includes(call.tool))).toBe(false);
  });

  it("compiles and requires only the selected crates", () => {
    const result = run({
      RUST_PACKAGES: "--package worktree-manager --package wtm-chat",
      MISSING_UNIT: "wtm_automations",
    });
    expect(result.status).toBe(0);
    const build = calls().find((call) => call.tool === "rustup" && call.args[3] === "test");
    expect(build?.args.slice(7, 12)).toEqual([
      "--package",
      "worktree-manager",
      "--package",
      "wtm-chat",
      "--tests",
    ]);
  });

  it("rejects a build without the unit tests of a selected crate", () => {
    const result = run({
      RUST_PACKAGES: "--package worktree-manager --package wtm-chat",
      MISSING_UNIT: "wtm_chat",
    });
    expect(result.status).toBe(1);
    expect(result.stderr).toContain("Expected the unit test executables of wtm_chat");
  });

  it("reports every workspace crate", () => {
    expect(run().status).toBe(0);
    const reports = calls().filter((call) => call.args.includes("report"));
    expect(reports).toHaveLength(3);
    expect(reports.every((call) => call.args.includes("--workspace"))).toBe(true);
  });

  it("rejects a report that leaves out a workspace crate", () => {
    const result = run({ TEST_LCOV: "SF:/repo/src-tauri/src/lib.rs\nend_of_record\n" });
    expect(result.status).toBe(1);
    expect(result.stderr).toContain("does not include src-tauri/crates/base/");
    expect(calls().some((call) => call.tool === "diff-cover")).toBe(false);
  });

  it("does not run tests after a compilation failure", () => {
    expect(run({ BUILD_EXIT: "9" }).status).toBe(9);
    expect(calls().some((call) => TEST_TOOLS.includes(call.tool))).toBe(false);
  });

  it("rejects an unexpected coverage tool version", () => {
    const result = run({ TEST_VERSION: "cargo-llvm-cov 0.8.0" });
    expect(result.status).toBe(1);
    expect(result.stderr).toContain("Expected cargo-llvm-cov 0.9.1");
    expect(calls()).toHaveLength(1);
  });

  it("runs every test on Linux and leaves macOS changes to the macOS gate", () => {
    writeFileSync(
      join(directory, "scripts/macos-changes.py"),
      `import sys
assert sys.argv[1:] == ["fixture-base"]
print("src-tauri/src/menu.rs")
print("src-tauri/src/commands/new module.rs")
`
    );
    const result = run({ TEST_PLATFORM: "Linux" });
    expect(result.status).toBe(0);
    const commands = calls();
    expect(
      commands.find((call) => call.tool === "rustup" && call.args[3] === "test")?.args
    ).toEqual([
      "run",
      "1.93.1",
      "cargo",
      "test",
      "--locked",
      "--manifest-path",
      "src-tauri/Cargo.toml",
      "--workspace",
      "--tests",
      "--no-run",
      "--message-format=json-render-diagnostics",
    ]);
    expect(commands.find((call) => call.tool === "unit tests")?.args).toEqual([]);
    expect(commands.filter((call) => call.tool === "menu")).toHaveLength(1);
    const diffCover = commands.at(-1)?.args ?? [];
    const excluded = diffCover.slice(
      diffCover.indexOf("--exclude") + 1,
      diffCover.indexOf("--fail-under=100")
    );
    expect(excluded).toEqual([
      "*src-tauri/src/lib.rs",
      "*src-tauri/src/menu.rs",
      "*src-tauri/src/commands/new module.rs",
    ]);
    expect(diffCover).toContain("--diff-file=coverage/rust/linux/changes.diff");
    expect(readFileSync(join(directory, "coverage/rust/linux/lcov.info"), "utf8")).toBe(LCOV);
  });

  it("requires macOS or Linux", () => {
    const result = run({ TEST_PLATFORM: "FreeBSD" });
    expect(result.status).toBe(1);
    expect(result.stderr).toContain("requires macOS or Linux");
  });
});
