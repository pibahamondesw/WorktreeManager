import argparse
import fnmatch
import os
import re
import subprocess
import sys
from pathlib import Path

from change_files import (
    TAURI_CONFIG,
    app_version,
    base_content,
    changed_paths,
    current_content,
    git,
    only_app_version_changed,
)

CI_WORKFLOW = ".github/workflows/ci.yml"
RUST = (
    "src-tauri/*",
    "vault-kit/*",
    "deny.toml",
    # A Rust test validates the examples of the spec.
    "docs/automations.md",
    ".github/actions/tauri-system-deps/*",
    "scripts/apt-install.sh",
    "scripts/rust-coverage.sh",
    "scripts/rust-coverage-report.py",
    "scripts/coverage-requirements.txt",
    "scripts/macos-changes.py",
    "scripts/change_files.py",
    CI_WORKFLOW,
)
WINDOWS = ("src-tauri/*", "src/platform.ts", "src/platform.test.ts", "src/*.windows.*", CI_WORKFLOW)
SAST = ("src/*", "src-tauri/src/*", ".semgrep/*", CI_WORKFLOW)
WORKFLOW_SECURITY = (".github/workflows/*", ".github/actions/*", ".zizmor/*")
WORKFLOW_LINT = (
    ".github/workflows/*",
    ".github/actions/*",
    ".github/actionlint.yaml",
    ".actionlint/*",
    "scripts/apt-install.sh",
)
RELEASE_BUILD = (
    "src-tauri/Cargo.toml",
    "src-tauri/Cargo.lock",
    ".github/workflows/release.yml",
    ".github/workflows/release-cache.yml",
)
# Frontend tests read these files from the Rust tree.
FRONTEND_IN_RUST = (
    "src-tauri/src/commands/code_server/*.js",
    "src-tauri/src/commands/code_server/*.cjs",
    "src-tauri/src/commands/automations/definition/fields.rs",
)
FRONTEND_SOURCES = ("src/*", "scripts/*", *FRONTEND_IN_RUST)
# Any other path runs Frontend, so new configuration files are never missed.
NOT_FRONTEND = (
    "*.md",
    "docs/*",
    "src-tauri/*",
    "vault-kit/*",
    "homebrew/*",
    "assets/*",
    "deny.toml",
    ".semgrep/*",
    ".zizmor/*",
    ".actionlint/*",
    ".vscode/*",
)
AREAS = ("frontend", "rust", "macos", "windows", "sast", "workflow_security", "workflow_lint")
PR_NUMBER = re.compile(r"\(#(\d+)\)$")


def matches(path, patterns):
    return any(fnmatch.fnmatchcase(path, pattern) for pattern in patterns)


def affects_frontend(path):
    return matches(path, FRONTEND_SOURCES) or not matches(path, NOT_FRONTEND)


def has_macos_changes(base):
    detector = Path(__file__).with_name("macos-changes.py")
    return bool(subprocess.run([sys.executable, detector, base], stdout=subprocess.PIPE, check=True).stdout)


def publishes_release(base):
    before = app_version(TAURI_CONFIG, base_content(base, TAURI_CONFIG))
    return before != app_version(TAURI_CONFIG, current_content(TAURI_CONFIG))


def matches_merged_pr():
    number = PR_NUMBER.search(git("log", "-1", "--format=%s").decode().strip())
    if not number:
        return False
    fetched = subprocess.run(
        ["git", "fetch", "--quiet", "origin", f"refs/pull/{number.group(1)}/head"], check=False
    )
    return fetched.returncode == 0 and git("rev-parse", "FETCH_HEAD^{tree}") == git("rev-parse", "HEAD^{tree}")


def path_areas(paths):
    return {
        "frontend": any(affects_frontend(path) for path in paths),
        "rust": any(matches(path, RUST) for path in paths),
        "windows": any(matches(path, WINDOWS) for path in paths),
        "sast": any(matches(path, SAST) for path in paths),
        "workflow_security": any(matches(path, WORKFLOW_SECURITY) for path in paths),
        "workflow_lint": any(matches(path, WORKFLOW_LINT) for path in paths),
    }


def select_areas(event, base, paths):
    if event == "schedule":
        return dict.fromkeys(AREAS, False) | {"macos": True}
    release = publishes_release(base)
    if event == "pull_request":
        if release:
            return dict.fromkeys(AREAS, True)
        return path_areas(paths) | {"macos": has_macos_changes(base)}
    if release and matches_merged_pr():
        return dict.fromkeys(AREAS, False)
    return path_areas(paths) | {"macos": False, "windows": True}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("event", choices=("pull_request", "push", "schedule"))
    parser.add_argument("base")
    args = parser.parse_args()
    os.chdir(git("rev-parse", "--show-toplevel").decode().strip())
    base = git("merge-base", args.base, "HEAD").decode().strip()
    paths = changed_paths(base)
    outputs = select_areas(args.event, base, paths) | {
        "advisories": args.event == "pull_request" and publishes_release(base),
        "release_build": any(
            matches(path, RELEASE_BUILD) and not only_app_version_changed(base, path) for path in paths
        ),
    }
    print(f"base={base}")
    for name, value in outputs.items():
        print(f"{name}={str(value).lower()}")


if __name__ == "__main__":
    main()
