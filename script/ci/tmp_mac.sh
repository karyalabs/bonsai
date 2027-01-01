#!/bin/bash
# Temporary: what slows the Git tests on the Mac. Removed after one run.
set -uo pipefail
real=$(xcrun --find git); echo "MEASURE shim $(command -v git) real $real $(git --version) ncpu $(sysctl -n hw.ncpu)"
loop() { local s=$(python3 -c 'import time;print(time.time())'); for _ in $(seq 100); do "$1" --version >/dev/null; done; python3 -c "import time;print('MEASURE 100x $1 %.2fs' % (time.time()-$s))"; }
loop /usr/bin/git; loop "$real"; loop /usr/bin/git; loop "$real"
s=$(date +%s); cargo test --workspace --locked --no-run --features bonsai/runtime_shaders >"$RUNNER_TEMP/b" 2>&1 || { tail -20 "$RUNNER_TEMP/b"; exit 1; }
echo "MEASURE build $(( $(date +%s) - s ))s"
exe() { sed 's/\x1b\[[0-9;]*m//g' "$RUNNER_TEMP/b" | grep "Executable $1" | sed 's/.*(\(.*\))/\1/' | grep "$2" | head -1; }
suite="$PWD/$(exe 'tests/suite/main.rs' 'bonsai-git/.*/suite-')"; app="$PWD/$(exe 'unittests src/lib.rs' 'build/bonsai/.*/bonsai-')"
shimdir="$(dirname "$real")"
echo "MEASURE suite $suite app $app"
run() { # name, dir, program, env..., -- filters
  local name=$1 dir=$2 prog=$3; shift 3; local e=(); while [ "$1" != -- ]; do e+=("$1"); shift; done; shift
  local s=$(date +%s); (cd "$dir" && env "${e[@]}" "$prog" "$@") >"$RUNNER_TEMP/o" 2>&1
  echo "MEASURE $name $(( $(date +%s) - s ))s $(grep 'test result' "$RUNNER_TEMP/o" | cut -c1-60) $(uptime | sed 's/.*load/load/')"; grep "FAILED$" "$RUNNER_TEMP/o"
}
sub=(stash:: undo:: rebase:: worktrees:: bisect:: purge:: sync:: submodules::)
git=crates/bonsai-git
for _ in 1 2; do
  run git-base $git "$suite" A=1 -- "${sub[@]}"
  run git-real $git "$suite" "PATH=$shimdir:$PATH" -- "${sub[@]}"
  run git-nosync $git "$suite" GIT_TEST_FSYNC=0 -- "${sub[@]}"
  run git-both $git "$suite" "PATH=$shimdir:$PATH" GIT_TEST_FSYNC=0 -- "${sub[@]}"
done
run app-base crates/bonsai "$app" A=1 --
run app-both crates/bonsai "$app" "PATH=$shimdir:$PATH" GIT_TEST_FSYNC=0 --
exit 1
