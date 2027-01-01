#!/bin/bash
# Temporary: old, new, old, back to back on one machine. Removed after one run.
set -uo pipefail
main() {
new=$(git rev-parse HEAD); old=bf18570740da2ab48359ea6c8e19732e6a886d1e
git fetch -q --depth 1 origin "$old"
uname -s; getconf _NPROCESSORS_ONLN; uptime
for turn in old new old new; do
  commit=${!turn}
  git checkout -q -f "$commit" || exit 1
  for crates in "$@"; do
    s=$(date +%s); cargo test --locked --no-run $crates >/dev/null 2>&1 || { echo "build failed"; exit 1; }
    b=$(date +%s); cargo test --locked --no-fail-fast $crates >"$RUNNER_TEMP/out" 2>&1; rc=$?
    e=$(date +%s)
    echo "MEASURE $turn [$crates] build $((b - s))s tests $((e - b))s rc $rc passed $(sed -nE 's/.*test result.* ([0-9]+) passed.*/\1/p' "$RUNNER_TEMP/out" | awk '{n+=$1} END {print n}') $(uptime | sed 's/.*load/load/')"
    [ "$rc" = 0 ] || grep "FAILED" "$RUNNER_TEMP/out"
  done
done
git checkout -q -f "$new"
exit 1
}
main "$@"
