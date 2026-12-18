#!/usr/bin/env bash
# Enforce docs/00-overview.md §6 legal and trademark constraints across shipped UI & packaging metadata.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

TARGETS=(
  packaging/lm-mail.desktop
  packaging/io.lambmail.LambMail.metainfo.xml
  apps/ui-next/src
)

fail=0
check_absent() {
  local pattern="$1" reason="$2"
  if grep -rnE -- "$pattern" "${TARGETS[@]}" 2>/dev/null; then
    echo "LEGAL CHECK FAILED ($reason): matched '$pattern'" >&2
    fail=1
  fi
}

check_absent "SF Pro|SF Symbols|New York" "Apple proprietary font names prohibited (00 §6.2)"
check_absent "Apple Mail Box|Mail for Linux" "Trademark-implying product naming prohibited (00 §6.4)"

if [ "$fail" -ne 0 ]; then
  exit 1
fi
echo "legal-check: 2 passed / 0 failed."
