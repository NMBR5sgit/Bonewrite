#!/usr/bin/env bash
# Full verification gate on Linux/macOS: check, test, clippy -D warnings.
# Same steps and summary lines as scripts/gate.ps1.
# Usage: scripts/gate.sh
set -u
cd "$(dirname "$0")/.."
log="${TMPDIR:-/tmp}/bw_gate.log"
: > "$log"
summary=()
failed_steps=0
run() {
    local name=$1; shift
    local out code
    out=$(cargo "$@" 2>&1); code=$?
    printf '%s\n' "$out" >> "$log"
    summary+=("$(printf '%-7s exit=%s' "$name" "$code")")
    if [ "$code" -ne 0 ]; then
        failed_steps=$((failed_steps + 1))
        echo "---- $name output (errors/warnings) ----"
        printf '%s\n' "$out" | grep -E '^(error|warning)|-->|^\s+\|' | head -n 80
    fi
    if [ "$name" = test ]; then
        local passed failed
        passed=$(printf '%s\n' "$out" | sed -n 's/.*test result: ok\. \([0-9]*\) passed.*/\1/p' | awk '{s+=$1} END {print s+0}')
        failed=$(printf '%s\n' "$out" | grep -c 'test result: FAILED')
        summary+=("tests passed=$passed failed_suites=$failed")
        printf '%s\n' "$out" | grep -E 'FAILED|panicked' | head -n 20 | sed 's/^/  /'
    fi
}
run check check --workspace --all-targets
run test test --workspace --no-fail-fast
run clippy clippy --workspace --all-targets -- -D warnings
printf '%s\n' "${summary[@]}"
# Non-zero when any step failed (CI relies on it).
exit "$failed_steps"
