#!/usr/bin/env bash
set -euo pipefail

# Fast local verification tunnel:
#   1. aeon-llm spec checks (when aeon-llm binary is available)
#   2. BRC-to-statechart tag & doc reference check
#   3. UI quality check against .alignity/renders-screens/

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

rc=0

echo "==> [1/3] aeon-llm spec checks"
if command -v aeon-llm >/dev/null 2>&1; then
  if aeon-llm verify-brc --specs docs/specs/statecharts --brcs docs/bsva/brcs --json; then
    echo "    aeon-llm: PASS"
  else
    echo "    aeon-llm: FAIL"
    rc=1
  fi
else
  echo "    aeon-llm: skipped (binary not on PATH)"
fi

echo "==> [2/3] brc-statechart-report --check"
if node scripts/brc-statechart-report.mjs --check; then
  echo "    brc-statechart-report: PASS"
else
  echo "    brc-statechart-report: FAIL"
  rc=1
fi

echo "==> [3/3] ui-quality-check"
if node scripts/ui-quality-check.mjs --dir .alignity/renders-screens --group screens --skip-diff; then
  echo "    ui-quality-check: PASS"
else
  echo "    ui-quality-check: FAIL"
  rc=1
fi

exit "$rc"
