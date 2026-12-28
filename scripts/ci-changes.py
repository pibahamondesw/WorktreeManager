import argparse
import fnmatch
import json
import os
import posixpath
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
    ".github/actions/rust-linux-setup/*",
    "scripts/apt-install.sh",
    "scripts/rust-coverage.sh",
    "scripts/rust-coverage-report.py",
    "scripts/rust-coverage-uncovered.py",
    "scripts/coverage-requirements.txt",
    "scripts/macos-changes.py",
    "scripts/change_files.py",
    CI_WORKFLOW,
)
APP_CRATE = "worktree-manager"
# The app's tests read the whole vault kit. A Rust input that belongs to no crate affects all of them.
APP_SOURCES = ("src-tauri/src/*", "src-tauri/tests/*", "vault-kit/*")
CRATE_SOURCES = re.compile(r"src-tauri/crates/([^/]+)/src/")
EMBEDDED_FILE = re.compile(r'\binclude_(?:str|bytes)!\(\s*"([^"]+)"')
# These start no Rust job by themselves, but change how one runs.
RUST_SELECTION = ("scripts/ci-changes.py", ".github/workflows/macos.yml", ".circleci/config.yml")
PATH_DEPENDENCY = re.compile(r'\bpath\s*=\s*"([^"]+)"')
ALL_PACKAGES = "--workspace"
WINDOWS = ("src-tauri/*", "src/platform.ts", "src/platform.test.ts", "src/*.windows.*", CI_WORKFLOW)
SAST = ("src/*", "src-tauri/src/*", "src-tauri/crates/*", ".semgrep/*", CI_WORKFLOW)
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
    "src-tauri/crates/*/Cargo.toml",
    "src-tauri/Cargo.lock",
    ".github/workflows/release.yml",
    ".github/workflows/release-cache.yml",
)
# Frontend tests read these files from the Rust tree, where `vitest related` cannot trace them.
FRONTEND_IN_RUST = (
    "src-tauri/src/commands/code_server/*.js",
    "src-tauri/src/commands/code_server/*.cjs",
    "src-tauri/crates/automations/src/definition/fields.rs",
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
SCRIPT_TESTS = "scripts/*.test.ts"
ALL_TESTS = "all"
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


def script_tests():
    tracked = git("ls-files", "-z", "scripts").decode().split("\0")
    return [path for path in tracked if matches(path, (SCRIPT_TESTS,))]


def select_frontend_tests(event, base, paths):
    """Files whose dependent tests run, traced by `vitest related`, or ALL_TESTS."""
    if event != "pull_request" or publishes_release(base):
        return ALL_TESTS
    selected = set()
    for path in filter(affects_frontend, paths):
        if path.startswith("scripts/"):
            # These tests run the scripts instead of importing them.
            selected.update(script_tests())
        elif not path.startswith("src/"):
            return ALL_TESTS
        elif Path(path).is_file():
            selected.add(path)
        elif not matches(path, ("*.test.ts", "*.test.tsx")):
            # Nothing left imports a deleted file, so its dependents cannot be traced.
            return ALL_TESTS
    return json.dumps(sorted(selected))


def owning_crates(path):
    if matches(path, APP_SOURCES):
        return {APP_CRATE}
    source = CRATE_SOURCES.match(path)
    return {f"wtm-{source.group(1)}"} if source else set()


def embedding_crates():
    """Crates that embed each file, keyed by the file's path."""
    crates = {}
    for source in Path("src-tauri").glob("crates/*/src/**/*.rs"):
        for embedded in EMBEDDED_FILE.findall(source.read_text(errors="replace")):
            path = posixpath.normpath(posixpath.join(source.parent.as_posix(), embedded))
            crates.setdefault(path, set()).update(owning_crates(source.as_posix()))
    return crates


def crate_dependencies():
    manifests = {APP_CRATE: Path("src-tauri/Cargo.toml")}
    manifests |= {f"wtm-{path.parent.name}": path for path in Path("src-tauri/crates").glob("*/Cargo.toml")}
    return {
        crate: {f"wtm-{Path(path).name}" for path in PATH_DEPENDENCY.findall(manifest.read_text())}
        for crate, manifest in manifests.items()
    }


def with_dependents(crates, dependencies):
    selected = set(crates)
    while added := {crate for crate, uses in dependencies.items() if uses & selected} - selected:
        selected |= added
    return selected


def select_rust_packages(event, base, paths):
    """Cargo arguments with the changed crates and those that depend on them, or ALL_PACKAGES."""
    if event != "pull_request" or publishes_release(base):
        return ALL_PACKAGES
    embedded = embedding_crates()
    inputs = [path for path in paths if matches(path, (*RUST, *RUST_SELECTION))]
    crates = [owning_crates(path) | embedded.get(path, set()) for path in inputs]
    dependencies = crate_dependencies()
    changed = set().union(*crates)
    if not crates or not all(crates) or not changed <= dependencies.keys():
        return ALL_PACKAGES
    return " ".join(f"--package {crate}" for crate in sorted(with_dependents(changed, dependencies)))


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
    print(f"frontend_tests={select_frontend_tests(args.event, base, paths)}")
    print(f"rust_packages={select_rust_packages(args.event, base, paths)}")
    for name, value in outputs.items():
        print(f"{name}={str(value).lower()}")


if __name__ == "__main__":
    main()
