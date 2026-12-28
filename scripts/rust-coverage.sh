#!/bin/sh
set -eu

cd "$(dirname "$0")/.."

case "$(uname -s)" in
  Darwin) platform=macos ;;
  Linux) platform=linux ;;
  *) echo "The Rust coverage pilot requires macOS or Linux" >&2; exit 1 ;;
esac

toolchain=1.93.1
report_dir=coverage/rust/$platform
packages="${RUST_PACKAGES:---workspace}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/worktreemanager-target}"
export CARGO_LLVM_COV_TARGET_DIR="${CARGO_LLVM_COV_TARGET_DIR:-$CARGO_TARGET_DIR/llvm-cov-pilot}"
export CARGO_TARGET_DIR="$CARGO_LLVM_COV_TARGET_DIR"

rm -rf "$report_dir"
version=$(rustup run "$toolchain" cargo llvm-cov --version)
if [ "$version" != 'cargo-llvm-cov 0.9.1' ]; then
  echo "Expected cargo-llvm-cov 0.9.1, got $version" >&2
  exit 1
fi

mkdir -p "$report_dir"
rustup run "$toolchain" rustc -Vv > "$report_dir/toolchain.txt"
echo "$version" >> "$report_dir/toolchain.txt"

rustup run "$toolchain" cargo llvm-cov clean --workspace --manifest-path src-tauri/Cargo.toml
coverage_env=$(rustup run "$toolchain" cargo llvm-cov show-env --sh --manifest-path src-tauri/Cargo.toml)
test_status=0
(
  eval "$coverage_env"
  /usr/bin/time -p -o "$report_dir/instrumented-build.txt" \
    rustup run "$toolchain" cargo test --locked --manifest-path src-tauri/Cargo.toml \
      $packages --tests --no-run --message-format=json-render-diagnostics \
      > "$report_dir/build.jsonl" || exit $?
  /usr/bin/time -p -o "$report_dir/instrumented-test.txt" \
    python3 - "$report_dir/build.jsonl" $packages <<'PY'
import json
import subprocess
import sys

UNIT_TESTS = {
    "worktree-manager": "app_lib",
    "wtm-automations": "wtm_automations",
    "wtm-base": "wtm_base",
    "wtm-chat": "wtm_chat",
}
packages = UNIT_TESTS if "--workspace" in sys.argv else [name for name in sys.argv[2:] if name != "--package"]
executables = {}
with open(sys.argv[1]) as messages:
    for line in messages:
        if not line.startswith("{"):
            continue
        message = json.loads(line)
        if message.get("reason") != "compiler-artifact" or not message.get("executable"):
            continue
        target = message["target"]
        if message["profile"]["test"] or target["kind"] == ["test"]:
            executables[target["name"]] = message["executable"]

missing = {UNIT_TESTS[package] for package in packages} - executables.keys()
if missing:
    sys.exit(f"Expected the unit test executables of {', '.join(sorted(missing))}")

statuses = [subprocess.run([executable], cwd="src-tauri").returncode for executable in executables.values()]
sys.exit(next((status if status > 0 else 1 for status in statuses if status), 0))
PY
) || test_status=$?

rustup run "$toolchain" cargo llvm-cov report --workspace --manifest-path src-tauri/Cargo.toml \
  --lcov --output-path "$report_dir/lcov.info"
for crate in src-tauri/crates/*/; do
  if ! grep -q "^SF:.*$crate" "$report_dir/lcov.info"; then
    echo "The coverage report does not include $crate" >&2
    exit 1
  fi
done
rustup run "$toolchain" cargo llvm-cov report --workspace --manifest-path src-tauri/Cargo.toml \
  --json --summary-only --output-path "$report_dir/summary.json"
rustup run "$toolchain" cargo llvm-cov report --workspace --manifest-path src-tauri/Cargo.toml \
  --json --output-path "$report_dir/raw.json"
python3 scripts/rust-coverage-report.py "$report_dir" "${COVERAGE_BASE:-origin/main}"

set -- '*src-tauri/src/lib.rs'
if [ "$platform" = linux ]; then
  macos_changes=$(python3 scripts/macos-changes.py "${COVERAGE_BASE:-origin/main}")
  while IFS= read -r path; do
    if [ -n "$path" ]; then
      set -- "$@" "*$path"
    fi
  done <<EOF
$macos_changes
EOF
fi

coverage_status=0
diff-cover "$report_dir/diff-lcov.info" --compare-branch="${COVERAGE_BASE:-origin/main}" \
  --diff-file="$report_dir/changes.diff" \
  --include 'src-tauri/src/**' 'src-tauri/crates/**' --exclude "$@" --fail-under=100 \
  --format "json:$report_dir/diff-coverage.json" || coverage_status=$?

if [ "$coverage_status" -ne 0 ] && [ "${GITHUB_ACTIONS:-}" = true ]; then
  set --
  if [ "$test_status" -ne 0 ]; then
    set -- --tests-failed
  fi
  python3 scripts/rust-coverage-uncovered.py "$report_dir/diff-coverage.json" "$platform" "$@"
fi

if [ "$test_status" -ne 0 ]; then
  exit "$test_status"
fi
exit "$coverage_status"
