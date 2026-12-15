#!/bin/sh
# Fails when an auditConfig.ignoreGhsas entry lacks a "review by YYYY-MM-DD"
# comment on the line above it, or when that date has passed.
set -eu

workspace=${1:-pnpm-workspace.yaml}
today=${AUDIT_EXCEPTIONS_TODAY:-$(date -u +%Y-%m-%d)}

awk -v today="$today" '
  /^auditConfig:/ { in_audit = 1; next }
  in_audit && /^[^ #]/ { in_audit = 0 }
  !in_audit { next }
  /^[ ]*- *GHSA-/ {
    ghsa = $0
    sub(/^[ ]*- */, "", ghsa)
    if (review == "") {
      printf "::error::%s needs a \"# <reason>, review by YYYY-MM-DD\" comment above it\n", ghsa
      failed = 1
    } else if (review < today) {
      printf "::error::%s exception expired on %s; fix the advisory or renew the exception\n", ghsa, review
      failed = 1
    }
    review = ""
    next
  }
  /review by [0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]/ {
    match($0, /review by [0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]/)
    review = substr($0, RSTART + 10, 10)
    next
  }
  { review = "" }
  END { exit failed }
' "$workspace"
