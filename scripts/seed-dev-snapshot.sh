#!/bin/sh
set -eu

source_id=com.worktreemanager.dev
snapshot_id=com.worktreemanager.dev.snapshot
account=linear-api-keys
shared_account=automation-tokens
app_support="${WTM_APP_SUPPORT_DIR:-$HOME/Library/Application Support}"

if [ ! -f "$app_support/$source_id/store.json" ]; then
  echo "No installed-app state found at $app_support/$source_id/store.json." >&2
  exit 1
fi
mkdir -p "$app_support/$snapshot_id"
cp "$app_support/$source_id/store.json" "$app_support/$snapshot_id/store.json"

read_secret() {
  security find-generic-password -s "$source_id" -a "$1" -w 2>/dev/null
}

shared_linear_keys() {
  read_secret "$shared_account" | node -e '
    const saved = JSON.parse(require("node:fs").readFileSync(0, "utf8") || "{}");
    process.stdout.write(saved[process.argv[1]] ?? "");
  ' "$account" 2>/dev/null
}

secret_hex=$(shared_linear_keys | xxd -p | tr -d '\n')
if [ -z "$secret_hex" ]; then
  secret_hex=$(read_secret "$account" | tr -d '\n' | xxd -p | tr -d '\n')
fi

if [ -n "$secret_hex" ]; then
  # The app copies the Linear keys from their own item only while the shared one lacks them.
  security delete-generic-password -s "$snapshot_id" -a "$shared_account" >/dev/null 2>&1 || true
  printf 'add-generic-password -U -s %s -a %s -X %s\n' "$snapshot_id" "$account" "$secret_hex" | security -i >/dev/null
else
  echo "No Linear credentials found for $source_id; the snapshot starts without them." >&2
fi

exec "$@"
