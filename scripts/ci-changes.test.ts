import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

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
    [
      "Rust read by frontend tests",
      ["src-tauri/src/commands/code_server/trust.js"],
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
    ["the CI workflow", [".github/workflows/ci.yml"], AREAS],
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
