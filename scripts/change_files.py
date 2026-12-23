import re
import subprocess
from pathlib import Path

TAURI_CONFIG = "src-tauri/tauri.conf.json"
APP_VERSION = {
    TAURI_CONFIG: re.compile(r'("version":\s*")([^"]+)(")'),
    "src-tauri/Cargo.toml": re.compile(r'^(version\s*=\s*")([^"]+)(")', re.MULTILINE),
    "src-tauri/Cargo.lock": re.compile(r'^(name = "worktree-manager"\nversion = ")([^"]+)(")', re.MULTILINE),
}


def git(*args):
    return subprocess.run(["git", *args], stdout=subprocess.PIPE, check=True).stdout


def changed_paths(ancestor):
    tracked = git("diff", "--no-renames", "--name-only", "-z", ancestor)
    untracked = git("ls-files", "--others", "--exclude-standard", "-z")
    return sorted({name for name in (tracked + untracked).decode().split("\0") if name})


def base_content(ancestor, path):
    result = subprocess.run(
        ["git", "show", f"{ancestor}:{path}"],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    return result.stdout.decode(errors="replace") if result.returncode == 0 else ""


def current_content(path):
    file = Path(path)
    return file.read_text(errors="replace") if file.is_file() else ""


def app_version(path, content):
    match = APP_VERSION[path].search(content)
    return match.group(2) if match else None


def without_app_version(path, content):
    return APP_VERSION[path].sub(r"\1\3", content, count=1)


def only_app_version_changed(ancestor, path):
    if path not in APP_VERSION:
        return False
    before, after = base_content(ancestor, path), current_content(path)
    return bool(before and after) and without_app_version(path, before) == without_app_version(path, after)
