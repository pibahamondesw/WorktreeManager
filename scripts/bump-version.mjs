#!/usr/bin/env node
/**
 * Open the release PR for the next version and let it merge itself once CI
 * passes. Merging it publishes the release (.github/workflows/release.yml).
 *
 * Usage:
 *   pnpm run release            # next minor version
 *   pnpm run release 0.2.0      # explicit version, e.g. 0.2.0 or 0.2.0-rc.1
 *
 * Version sources kept in lockstep: package.json, src-tauri/tauri.conf.json,
 * src-tauri/Cargo.toml and src-tauri/Cargo.lock. The release also registers the vault support
 * files it installs (scripts/released-support-files.mjs).
 */
import { readFileSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { join } from "node:path";

const SEMVER = /^\d+\.\d+\.\d+(-[\w.]+)?$/;

function run(command, args, options = {}) {
  return execFileSync(command, args, { encoding: "utf8", ...options }).trim();
}

function git(...args) {
  return run("git", args);
}

function fail(message) {
  console.error(message);
  process.exit(1);
}

function nextMinorVersion(tag) {
  const [major, minor] = tag.replace(/^v/, "").split(".").map(Number);
  return `${major}.${minor + 1}.0`;
}

function rewriteVersion(path, pattern, version) {
  const contents = readFileSync(path, "utf8");
  writeFileSync(path, contents.replace(pattern, `$1${version}$2`));
}

function bumpVersionFiles(root, version) {
  const jsonVersion = /("version":\s*")[^"]+(")/;
  rewriteVersion(join(root, "package.json"), jsonVersion, version);
  rewriteVersion(join(root, "src-tauri", "tauri.conf.json"), jsonVersion, version);
  rewriteVersion(join(root, "src-tauri", "Cargo.toml"), /^(version\s*=\s*")[^"]+(")/m, version);
  run("cargo", ["update", "--offline", "-p", "worktree-manager", "--precise", version], {
    cwd: join(root, "src-tauri"),
  });
}

function releasePrBody(version, lastTag, changes) {
  const changeList = changes
    .split("\n")
    .map((subject) => `- ${subject}`)
    .join("\n");
  return [
    `Publica la versión ${version} con los cambios desde ${lastTag}:`,
    changeList,
    `Sincroniza las versiones de frontend, Tauri y Cargo, incluido Cargo.lock. Al hacer merge, el workflow Release crea el tag v${version} sobre main y publica los artefactos firmados del actualizador.`,
  ].join("\n\n");
}

const requestedVersion = process.argv[2];
if (requestedVersion && !SEMVER.test(requestedVersion)) {
  fail("Usage: pnpm run release [version]\n  <version> must be semver, e.g. 0.2.0 or 0.2.0-rc.1");
}
if (git("status", "--porcelain")) fail("Commit or stash your changes before releasing.");

const root = git("rev-parse", "--show-toplevel");
git("fetch", "--quiet", "--tags", "origin", "main");
const lastTag = git("describe", "--tags", "--abbrev=0", "--match", "v*", "origin/main");
const changes = git("log", "--format=%s", `${lastTag}..origin/main`);
if (!changes) fail(`No changes on main since ${lastTag}.`);

const version = requestedVersion ?? nextMinorVersion(lastTag);
const tag = `v${version}`;
if (git("tag", "--list", tag)) fail(`Tag ${tag} already exists.`);

git("switch", "--quiet", "--no-track", "-c", `release/${tag}`, "origin/main");
bumpVersionFiles(root, version);
run(process.execPath, [
  fileURLToPath(new URL("released-support-files.mjs", import.meta.url)),
  "add",
]);
git("commit", "--quiet", "-am", `Release ${tag}`);
git("push", "--quiet", "-u", "origin", "HEAD");
const prUrl = run("gh", [
  "pr",
  "create",
  "--title",
  `Release ${tag}`,
  "--body",
  releasePrBody(version, lastTag, changes),
]);
run("gh", ["pr", "merge", prUrl, "--auto", "--squash"]);
console.log(
  `${prUrl}\nMerges itself when CI passes; the Release workflow then tags ${tag} and publishes it.`
);
