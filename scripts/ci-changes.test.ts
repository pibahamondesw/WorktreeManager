import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";

const AREAS = [
  "frontend",
  "rust",
  "macos",
  "windows",
  "sast",
  "workflow_security",
  "workflow_lint",
];

let directory: string;
let base: string;

function git(...args: string[]) {
  const result = spawnSync("git", args, { cwd: directory, encoding: "utf8" });
  expect({ status: result.status, stderr: result.stderr }).toMatchObject({ status: 0 });
  return result.stdout.trim();
}

function commit(files: Record<string, string>, subject = "fixture") {
  for (const [path, content] of Object.entries(files)) {
    mkdirSync(dirname(join(directory, path)), { recursive: true });
    writeFileSync(join(directory, path), content);
  }
  git("add", "-A");
  git("commit", "-q", "-m", subject);
  return git("rev-parse", "HEAD");
}

function versionFiles(version: string, dependency = "1.0.0") {
  return {
    "package.json": `{\n  "version": "${version}"\n}\n`,
    "src-tauri/tauri.conf.json": `{\n  "version": "${version}",\n  "identifier": "app"\n}\n`,
    "src-tauri/Cargo.toml": `[package]\nname = "worktree-manager"\nversion = "${version}"\n\n[dependencies]\nserde = "${dependency}"\n`,
    "src-tauri/Cargo.lock": `[[package]]\nname = "serde"\nversion = "${dependency}"\n\n[[package]]\nname = "worktree-manager"\nversion = "${version}"\n`,
  };
}

function detect(event: string, from = base) {
  const result = spawnSync("python3", ["-B", resolve("scripts/ci-changes.py"), event, from], {
    cwd: directory,
    encoding: "utf8",
  });
  expect({ status: result.status, stderr: result.stderr }).toMatchObject({ status: 0 });
  return Object.fromEntries(
    result.stdout
      .trim()
      .split("\n")
      .map((line) => line.split("="))
  ) as Record<string, string>;
}

function areas(event: string, from = base) {
  const outputs = detect(event, from);
  return AREAS.filter((area) => outputs[area] === "true");
}

beforeEach(() => {
  directory = mkdtempSync(join(tmpdir(), "wtm-ci-changes-"));
  git("init", "-q", "-b", "main");
  git("config", "user.email", "ci@example.com");
  git("config", "user.name", "CI");
  git("config", "commit.gpgsign", "false");
  git("remote", "add", "origin", directory);
  base = commit({
    ...versionFiles("0.1.0"),
    "README.md": "readme\n",
    "src/App.tsx": "export {};\n",
    "src-tauri/src/lib.rs": "mod git;\n",
    "src-tauri/src/git.rs": "pub fn status() {}\n",
  });
});

afterEach(() => rmSync(directory, { recursive: true, force: true }));

describe("CI areas of a PR", () => {
  it.each([
    ["documentation", ["README.md", "docs/guide.md", "homebrew/README.md"], []],
    ["frontend only", ["src/App.tsx"], ["frontend", "sast"]],
    ["a script", ["scripts/run-dev.sh"], ["frontend"]],
    ["JavaScript dependencies", ["pnpm-lock.yaml"], ["frontend"]],
    ["an unknown configuration file", ["new.config.js"], ["frontend"]],
    ["cross-platform Rust", ["src-tauri/src/git.rs"], ["rust", "windows", "sast"]],
    ["a workspace crate", ["src-tauri/crates/base/src/git.rs"], ["rust", "windows", "sast"]],
    [
      "Rust read by frontend tests",
      ["src-tauri/src/commands/code_server/trust.js"],
      ["frontend", "rust", "windows", "sast"],
    ],
    [
      "a workspace crate read by frontend tests",
      ["src-tauri/crates/automations/src/definition/fields.rs"],
      ["frontend", "rust", "windows", "sast"],
    ],
    ["platform code", ["src/platform.ts"], ["frontend", "windows", "sast"]],
    ["a file embedded in the app", ["vault-kit/README.md"], ["rust"]],
    ["the spec a Rust test validates", ["docs/automations.md"], ["rust"]],
    ["the Rust dependency policy", ["deny.toml"], ["rust"]],
    [
      "another workflow",
      [".github/workflows/release.yml"],
      ["frontend", "workflow_security", "workflow_lint"],
    ],
    ["the CI workflow", [".github/workflows/ci.yml"], AREAS.filter((area) => area !== "macos")],
    [
      "the macOS workflow",
      [".github/workflows/macos.yml"],
      ["frontend", "macos", "workflow_security", "workflow_lint"],
    ],
  ])("selects the areas of %s", (_, paths, expected) => {
    commit(Object.fromEntries(paths.map((path) => [path, "changed\n"])));
    expect(areas("pull_request")).toEqual(expected);
  });

  it("adds macOS for macOS code", () => {
    commit({ "src-tauri/src/git.rs": '#[cfg(target_os = "macos")]\nfn native() {}\n' });
    expect(areas("pull_request")).toEqual(["rust", "macos", "windows", "sast"]);
  });

  it("adds macOS for a Rust dependency change but not for a crate version bump", () => {
    const files = versionFiles("0.2.0");
    commit({
      "src-tauri/Cargo.toml": files["src-tauri/Cargo.toml"],
      "src-tauri/Cargo.lock": files["src-tauri/Cargo.lock"],
    });
    expect(areas("pull_request")).toEqual(["rust", "windows"]);
    commit({ "src-tauri/Cargo.lock": versionFiles("0.2.0", "1.0.1")["src-tauri/Cargo.lock"] });
    expect(areas("pull_request")).toEqual(["rust", "macos", "windows"]);
  });

  it("runs everything for a release and checks advisories only there", () => {
    commit({ "src-tauri/src/git.rs": "pub fn changed() {}\n" });
    expect(detect("pull_request").advisories).toBe("false");
    commit(versionFiles("0.2.0"));
    expect(areas("pull_request")).toEqual(AREAS);
    expect(detect("pull_request").advisories).toBe("true");
  });

  it("ignores what main changed when it checks a merge commit", () => {
    git("switch", "-q", "-c", "feature");
    commit({ "README.md": "changed\n" });
    git("switch", "-q", "main");
    const mainTip = commit({ "src-tauri/src/git.rs": "pub fn other() {}\n" });
    git("merge", "-q", "--no-ff", "-m", "merge", "feature");
    expect(areas("pull_request", "HEAD^1")).toEqual([]);
    expect(detect("pull_request", "HEAD^1").base).toBe(mainTip);
  });
});

describe("frontend tests of a PR", () => {
  const selected = (event = "pull_request") => detect(event).frontend_tests;

  beforeEach(() => {
    base = commit({
      "src/utils.ts": "export {};\n",
      "src/utils.test.ts": "export {};\n",
      "scripts/run.sh": "true\n",
      "scripts/run.test.ts": "export {};\n",
      "scripts/tests/editor.test.ts": "export {};\n",
    });
  });

  it("traces the tests of a shared module", () => {
    commit({ "src/utils.ts": "export const shared = 1;\n", "README.md": "changed\n" });
    expect(selected()).toBe('["src/utils.ts"]');
  });

  it("has Vitest run the selected tests and those that import a module indirectly", () => {
    const passing = 'import { it } from "vitest"; it("runs", () => {});\n';
    commit({
      "src/feature.ts": 'export * from "./utils";\n',
      "src/feature.test.ts": `import "./feature"; ${passing}`,
      "src/other.test.ts": passing,
      "scripts/run.test.ts": passing,
    });
    symlinkSync(resolve("node_modules"), join(directory, "node_modules"), "dir");
    const result = spawnSync(
      process.execPath,
      [
        resolve("node_modules/vitest/vitest.mjs"),
        ...["related", "--run", "--reporter=json", "src/utils.ts", "scripts/run.test.ts"],
      ],
      { cwd: directory, encoding: "utf8" }
    );
    const report = JSON.parse(result.stdout) as { testResults: { name: string }[] };
    expect(report.testResults.map(({ name }) => basename(name)).sort()).toEqual([
      "feature.test.ts",
      "run.test.ts",
    ]);
  });

  it("adds every script test when a script changes", () => {
    commit({ "src/App.tsx": "export const app = 1;\n", "scripts/run.sh": "false\n" });
    expect(selected()).toBe(
      '["scripts/run.test.ts", "scripts/tests/editor.test.ts", "src/App.tsx"]'
    );
  });

  it.each([
    "package.json",
    "pnpm-lock.yaml",
    "vitest.config.ts",
    "new.config.js",
    ".github/workflows/ci.yml",
    "src-tauri/src/commands/code_server/trust.js",
  ])("runs every test when %s changes", (path) => {
    commit({ [path]: "changed\n", "src/utils.ts": "export const shared = 1;\n" });
    expect(selected()).toBe("all");
  });

  it("runs every test when a module is deleted or renamed", () => {
    git("mv", "src/utils.ts", "src/helpers.ts");
    commit({});
    expect(selected()).toBe("all");
  });

  it("runs the remaining tests when only a test is deleted", () => {
    git("rm", "-q", "src/utils.test.ts");
    commit({ "src/App.tsx": "export const app = 1;\n" });
    expect(selected()).toBe('["src/App.tsx"]');
  });

  it("runs every test in a release and on main", () => {
    commit({ "src/utils.ts": "export const shared = 1;\n" });
    expect(selected("push")).toBe("all");
    commit({ "src-tauri/tauri.conf.json": versionFiles("0.2.0")["src-tauri/tauri.conf.json"] });
    expect(selected()).toBe("all");
  });
});

describe("Rust packages of a PR", () => {
  const selected = (event = "pull_request") => detect(event).rust_packages;
  const packages = (...names: string[]) => names.map((name) => `--package ${name}`).join(" ");

  beforeEach(() => {
    base = commit({
      "src-tauri/Cargo.toml": `${versionFiles("0.1.0")["src-tauri/Cargo.toml"]}wtm-chat = { path = "crates/chat" }\nwtm-automations = { path = "crates/automations" }\n`,
      "src-tauri/crates/base/Cargo.toml": '[package]\nname = "wtm-base"\n',
      "src-tauri/crates/chat/Cargo.toml": '[dependencies]\nwtm-base = { path = "../base" }\n',
      "src-tauri/crates/automations/Cargo.toml":
        '[dependencies.wtm-base]\nversion = "0.0.0"\npath = "../base"\n',
      "src-tauri/crates/automations/src/definition/tests.rs":
        'const SPEC: &str = include_str!("../../../../../docs/automations.md");\nconst GUIDE: &str =\n    include_str!(\n        "../../../../../vault-kit/guide.md"\n    );\n',
    });
  });

  it.each([
    ["the app", ["src-tauri/src/git.rs"], ["worktree-manager"]],
    ["a file embedded in the app", ["vault-kit/README.md"], ["worktree-manager"]],
    ["chat", ["src-tauri/crates/chat/src/lib.rs"], ["worktree-manager", "wtm-chat"]],
    ["a file automations embeds", ["docs/automations.md"], ["worktree-manager", "wtm-automations"]],
    [
      "a file of the vault kit automations embeds",
      ["vault-kit/guide.md"],
      ["worktree-manager", "wtm-automations"],
    ],
    [
      "chat and automations",
      ["src-tauri/crates/chat/src/lib.rs", "src-tauri/crates/automations/src/call/mod.rs"],
      ["worktree-manager", "wtm-automations", "wtm-chat"],
    ],
    [
      "the crate every other one uses",
      ["src-tauri/crates/base/src/git.rs"],
      ["worktree-manager", "wtm-automations", "wtm-base", "wtm-chat"],
    ],
    [
      "a crate and files of other areas",
      ["src-tauri/crates/chat/src/lib.rs", "src/App.tsx", "README.md"],
      ["worktree-manager", "wtm-chat"],
    ],
  ])("selects %s and the crates that depend on it", (_, paths, expected) => {
    commit(Object.fromEntries(paths.map((path) => [path, "changed\n"])));
    expect(selected()).toBe(packages(...expected));
  });

  it.each([
    "src-tauri/Cargo.lock",
    "src-tauri/crates/chat/Cargo.toml",
    "src-tauri/build.rs",
    "scripts/rust-coverage.sh",
    ".github/workflows/ci.yml",
    ".github/workflows/macos.yml",
    ".circleci/config.yml",
    "scripts/ci-changes.py",
  ])("selects every crate when %s changes", (path) => {
    commit({ [path]: "changed\n", "src-tauri/crates/chat/src/lib.rs": "pub fn changed() {}\n" });
    expect(selected()).toBe("--workspace");
  });

  it("selects the crate of a deleted file", () => {
    base = commit({ "src-tauri/crates/chat/src/old.rs": "pub fn old() {}\n" });
    git("rm", "-q", "src-tauri/crates/chat/src/old.rs");
    commit({});
    expect(selected()).toBe(packages("worktree-manager", "wtm-chat"));
  });

  it("selects every crate in a release, on main and every night", () => {
    commit({ "src-tauri/crates/chat/src/lib.rs": "pub fn changed() {}\n" });
    expect(selected("push")).toBe("--workspace");
    expect(selected("schedule")).toBe("--workspace");
    commit({ "src-tauri/tauri.conf.json": versionFiles("0.2.0")["src-tauri/tauri.conf.json"] });
    expect(selected()).toBe("--workspace");
  });
});

describe("CI areas of main", () => {
  function squashRelease(subject: string, extra: Record<string, string> = {}) {
    git("switch", "-q", "-c", "release");
    const head = commit(versionFiles("0.2.0"));
    git("update-ref", "refs/pull/7/head", head);
    git("switch", "-q", "main");
    commit({ ...versionFiles("0.2.0"), ...extra }, subject);
  }

  it("always runs Windows and leaves macOS to the nightly run", () => {
    commit({ "src-tauri/src/git.rs": '#[cfg(target_os = "macos")]\nfn native() {}\n' });
    expect(areas("push")).toEqual(["rust", "windows", "sast"]);
    const documented = git("rev-parse", "HEAD");
    commit({ "README.md": "changed\n" });
    expect(areas("push", documented)).toEqual(["windows"]);
  });

  it("runs only macOS every night, with nothing to compare", () => {
    expect(areas("schedule", "HEAD")).toEqual(["macos"]);
    expect(detect("schedule", "HEAD").base).toBe(base);
  });

  it("skips a release whose content is identical to its PR", () => {
    squashRelease("Release v0.2.0 (#7)");
    expect(areas("push")).toEqual([]);
  });

  it("runs a release whose content differs from its PR", () => {
    squashRelease("Release v0.2.0 (#7)", { "src/App.tsx": "export const other = 1;\n" });
    expect(areas("push")).toEqual(["frontend", "rust", "windows", "sast"]);
  });

  it.each(["Release v0.2.0", "Release v0.2.0 (#8)"])(
    "runs a release whose PR cannot be found (%s)",
    (subject) => {
      squashRelease(subject);
      const result = spawnSync("python3", ["-B", resolve("scripts/ci-changes.py"), "push", base], {
        cwd: directory,
        encoding: "utf8",
      });
      expect(result.status).toBe(0);
      expect(result.stdout).toContain("rust=true");
    }
  );

  it("runs an ordinary change identical to its PR", () => {
    const head = commit({ "src/App.tsx": "export const other = 1;\n" }, "Change (#7)");
    git("update-ref", "refs/pull/7/head", head);
    expect(areas("push")).toEqual(["frontend", "windows", "sast"]);
  });

  it("warms the release cache for dependencies but not for a version bump", () => {
    commit(versionFiles("0.2.0"));
    expect(detect("push").release_build).toBe("false");
    commit(versionFiles("0.2.0", "1.0.1"));
    expect(detect("push").release_build).toBe("true");
  });
});
