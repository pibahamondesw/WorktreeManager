#!/usr/bin/env node
/**
 * Keep vault-kit/released-files.sha256, the versions of the vault support files some release
 * installed. The app updates a vault file only while it matches one of them.
 *
 * Usage:
 *   node scripts/released-support-files.mjs add     # register the current versions
 *   node scripts/released-support-files.mjs check   # fail when a current version is missing
 */
import { createHash } from "node:crypto";
import { appendFileSync, readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { join } from "node:path";

const SUPPORT_FOLDERS = ["scripts", "skills"];
const mode = process.argv[2];
if (mode !== "add" && mode !== "check") {
  console.error("Usage: node scripts/released-support-files.mjs add|check");
  process.exit(1);
}

const root = execFileSync("git", ["rev-parse", "--show-toplevel"], { encoding: "utf8" }).trim();
const kit = join(root, "vault-kit");
const registry = join(kit, "released-files.sha256");

function currentEntries() {
  const listed = execFileSync("git", ["ls-files", "-z", ...SUPPORT_FOLDERS], {
    cwd: kit,
    encoding: "utf8",
  });
  return listed
    .split("\0")
    .filter(Boolean)
    .map((path) => {
      const sha256 = createHash("sha256")
        .update(readFileSync(join(kit, path)))
        .digest("hex");
      return `${sha256}  ${path}`;
    });
}

const registered = new Set(readFileSync(registry, "utf8").split("\n"));
const missing = currentEntries().filter((entry) => !registered.has(entry));

if (mode === "add") {
  appendFileSync(registry, missing.map((entry) => `${entry}\n`).join(""));
} else if (missing.length > 0) {
  console.error(
    `::error::This version changes vault support files it does not register:%0A${missing.join("%0A")}%0ARelease a newer one with \`pnpm run release <version>\`, which registers them.`
  );
  process.exit(1);
}
