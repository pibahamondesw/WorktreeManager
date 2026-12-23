import { afterEach, beforeEach, expect, it } from "vitest";
import {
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
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";

const script = resolve("scripts/bump-version.mjs");
const PR_URL = "https://github.com/example/app/pull/7";

const SKILL = "# Demo\n";
const EDITED_SKILL = "# Demo\n\nEdited\n";
const entry = (contents: string, path: string) =>
  `${createHash("sha256").update(contents).digest("hex")}  ${path}\n`;

let directory: string;
let origin: string;
let work: string;
let bin: string;
let env: NodeJS.ProcessEnv;

function fakeCommand(name: string, output = "") {
  writeFileSync(
    join(bin, name),
    `#!${process.execPath}
const { appendFileSync } = require("node:fs");
appendFileSync(${JSON.stringify(join(directory, `${name}.log`))}, JSON.stringify({ args: process.argv.slice(2), cwd: process.cwd() }) + "\\n");
process.stdout.write(${JSON.stringify(output)});
`,
    { mode: 0o700 }
  );
}

type Call = { args: string[]; cwd: string };

function calls(name: string): Call[] {
  const log = join(directory, `${name}.log`);
  if (!existsSync(log)) return [];
  return readFileSync(log, "utf8")
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line) as Call);
}

function git(cwd: string, ...args: string[]) {
  return execFileSync("git", args, { cwd, env, encoding: "utf8" }).trim();
}

function writeVersionFiles(version: string) {
  mkdirSync(join(work, "src-tauri"), { recursive: true });
  writeFileSync(join(work, "package.json"), `{\n  "name": "app",\n  "version": "${version}"\n}\n`);
  writeFileSync(join(work, "src-tauri", "tauri.conf.json"), `{\n  "version": "${version}"\n}\n`);
  writeFileSync(
    join(work, "src-tauri", "Cargo.toml"),
    `[package]\nname = "worktree-manager"\nversion = "${version}"\n\n[dependencies]\nserde = { version = "1.0.0" }\n`
  );
}

function release(...args: string[]) {
  return spawnSync(process.execPath, [script, ...args], { cwd: work, env, encoding: "utf8" });
}

function readVersions() {
  return [
    readFileSync(join(work, "package.json"), "utf8"),
    readFileSync(join(work, "src-tauri", "tauri.conf.json"), "utf8"),
    readFileSync(join(work, "src-tauri", "Cargo.toml"), "utf8"),
  ].join("\n");
}

beforeEach(() => {
  directory = mkdtempSync(join(tmpdir(), "wtm-release-"));
  origin = join(directory, "origin.git");
  work = join(directory, "work");
  bin = join(directory, "bin");
  mkdirSync(bin);
  const gitConfig = join(directory, "gitconfig");
  writeFileSync(gitConfig, "[user]\n\tname = Release Test\n\temail = release@example.com\n");
  env = {
    ...process.env,
    PATH: `${bin}:${process.env.PATH}`,
    GIT_CONFIG_GLOBAL: gitConfig,
    GIT_CONFIG_NOSYSTEM: "1",
  };
  fakeCommand("cargo");
  fakeCommand("gh", `${PR_URL}\n`);

  git(directory, "init", "--quiet", "--bare", "-b", "main", origin);
  git(directory, "init", "--quiet", "-b", "main", work);
  git(work, "remote", "add", "origin", origin);
  writeVersionFiles("0.1.0");
  mkdirSync(join(work, "vault-kit", "scripts"), { recursive: true });
  mkdirSync(join(work, "vault-kit", "skills", "demo"), { recursive: true });
  writeFileSync(join(work, "vault-kit", "scripts", "new.sh"), "echo new\n");
  writeFileSync(join(work, "vault-kit", "skills", "demo", "SKILL.md"), SKILL);
  writeFileSync(
    join(work, "vault-kit", "released-files.sha256"),
    entry("echo new\n", "scripts/new.sh") + entry(SKILL, "skills/demo/SKILL.md")
  );
  git(work, "add", ".");
  git(work, "commit", "--quiet", "-m", "Initial commit");
  git(work, "tag", "v0.1.0");
});
afterEach(() => rmSync(directory, { recursive: true, force: true }));

function landOnMain(subject: string) {
  writeFileSync(join(work, "changes.txt"), subject);
  git(work, "add", ".");
  git(work, "commit", "--quiet", "-m", subject);
}

function publishMain() {
  git(work, "push", "--quiet", "origin", "main", "--tags");
}

it("opens an auto-merging release PR for the next minor version", () => {
  landOnMain("Add a feature (#1)");
  landOnMain("Fix a bug (#2)");
  publishMain();

  const result = release();

  expect(result.stderr).toBe("");
  expect(result.status).toBe(0);
  expect(result.stdout).toContain(PR_URL);
  expect(readVersions()).toContain('"version": "0.2.0"');
  expect(readVersions()).toContain('version = "0.2.0"');
  expect(readVersions()).toContain('serde = { version = "1.0.0" }');
  expect(readVersions()).not.toContain("0.1.0");
  expect(git(work, "branch", "--show-current")).toBe("release/v0.2.0");
  expect(git(origin, "log", "-1", "--format=%s", "release/v0.2.0")).toBe("Release v0.2.0");
  expect(git(work, "status", "--porcelain")).toBe("");
  expect(calls("cargo")).toEqual([
    {
      args: ["update", "--offline", "-p", "worktree-manager", "--precise", "0.2.0"],
      cwd: realpathSync(join(work, "src-tauri")),
    },
  ]);
  const [create, merge] = calls("gh").map((call) => call.args);
  expect(create.slice(0, 4)).toEqual(["pr", "create", "--title", "Release v0.2.0"]);
  expect(create[5]).toContain("Publica la versión 0.2.0 con los cambios desde v0.1.0:");
  expect(create[5]).toContain("- Fix a bug (#2)\n- Add a feature (#1)");
  expect(create[5]).toContain("el workflow Release crea el tag v0.2.0 sobre main");
  expect(merge).toEqual(["pr", "merge", PR_URL, "--auto", "--squash"]);
});

it("uses the requested version", () => {
  landOnMain("Add a feature (#1)");
  publishMain();

  const result = release("1.0.0-rc.1");

  expect(result.status).toBe(0);
  expect(readVersions()).toContain('"version": "1.0.0-rc.1"');
  expect(git(origin, "log", "-1", "--format=%s", "release/v1.0.0-rc.1")).toBe(
    "Release v1.0.0-rc.1"
  );
});

it("refuses when main has no changes since the last tag", () => {
  publishMain();

  const result = release();

  expect(result.status).toBe(1);
  expect(result.stderr).toContain("No changes on main since v0.1.0.");
  expect(calls("gh")).toEqual([]);
});

it("refuses a version whose tag already exists", () => {
  landOnMain("Add a feature (#1)");
  publishMain();

  const result = release("0.1.0");

  expect(result.status).toBe(1);
  expect(result.stderr).toContain("Tag v0.1.0 already exists.");
  expect(git(work, "branch", "--show-current")).toBe("main");
});

it("refuses with uncommitted changes", () => {
  landOnMain("Add a feature (#1)");
  publishMain();
  writeFileSync(join(work, "draft.txt"), "draft");

  const result = release();

  expect(result.status).toBe(1);
  expect(result.stderr).toContain("Commit or stash your changes before releasing.");
  expect(calls("cargo")).toEqual([]);
});

it("rejects a version that is not semver", () => {
  const result = release("next");

  expect(result.status).toBe(1);
  expect(result.stderr).toContain("must be semver");
});

const registry = () => readFileSync(join(work, "vault-kit", "released-files.sha256"), "utf8");
const editSkill = () =>
  writeFileSync(join(work, "vault-kit", "skills", "demo", "SKILL.md"), EDITED_SKILL);
const checkRegistry = () =>
  spawnSync(process.execPath, [resolve("scripts/released-support-files.mjs"), "check"], {
    cwd: work,
    env,
    encoding: "utf8",
  });

it("registers only the vault support files changed since the last release", () => {
  const before = registry();
  editSkill();
  landOnMain("Edit a skill (#1)");
  publishMain();
  expect(checkRegistry().status).toBe(1);

  expect(release().status).toBe(0);

  expect(registry()).toBe(before + entry(EDITED_SKILL, "skills/demo/SKILL.md"));
  expect(git(work, "status", "--porcelain")).toBe("");
  expect(checkRegistry().status).toBe(0);
});

it("names the unregistered vault support files that block publishing", () => {
  editSkill();

  const result = checkRegistry();

  expect(result.status).toBe(1);
  expect(result.stderr).toContain(entry(EDITED_SKILL, "skills/demo/SKILL.md").trim());
  expect(result.stderr).not.toContain("scripts/new.sh");
});
