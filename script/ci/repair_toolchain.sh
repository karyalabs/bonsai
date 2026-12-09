#!/bin/bash
# Checks that the Rust toolchain picked by karyalabs/.github's
# rust-toolchain action really works, and repairs it when it doesn't.
#
# Jobs on one self-hosted Mac share rustup's home. The action only
# serializes installs with flock, which macOS lacks, so two jobs
# installing at once can leave a toolchain that rustup reports as
# complete while rustfmt or clippy is missing ("not applicable to the
# toolchain") or a component half-renamed ("could not rename component …
# Directory not empty"). Every later job on that machine then fails at
# setup until someone repairs it by hand. This does that repair, holding
# a lock that works on macOS (mkdir is atomic everywhere).
set -euo pipefail

toolchain=${1:-${RUSTUP_TOOLCHAIN:?pass the toolchain or set RUSTUP_TOOLCHAIN}}
components=(rustfmt clippy)
rustup_home=${RUSTUP_HOME:-$HOME/.rustup}
lock="$rustup_home/.karya-repair.lock.d"

works() {
  RUSTUP_TOOLCHAIN="$toolchain" rustc --version >/dev/null 2>&1 &&
    RUSTUP_TOOLCHAIN="$toolchain" cargo fmt --version >/dev/null 2>&1 &&
    RUSTUP_TOOLCHAIN="$toolchain" cargo clippy --version >/dev/null 2>&1
}

if works; then
  exit 0
fi
# Another job may be installing it right now (the action takes no lock on
# macOS), which looks broken for a moment. Give that a chance to finish.
sleep 20
if works; then
  exit 0
fi
echo "::warning::Rust $toolchain is broken on this runner; repairing it."

# Wait up to 10 minutes for another job's repair, and take over a lock
# left behind by a job that was killed mid-repair (older than 15 minutes).
# Taking over renames the lock first, so only one waiter can win it.
acquired=
for _ in $(seq 120); do
  if mkdir "$lock" 2>/dev/null; then
    acquired=1
    break
  fi
  if [ -n "$(find "$lock" -maxdepth 0 -mmin +15 2>/dev/null)" ] &&
    mv "$lock" "$lock.stale.$$" 2>/dev/null; then
    rm -rf "$lock.stale.$$"
    continue
  fi
  sleep 5
done
if [ -z "$acquired" ]; then
  echo "::error::Timed out waiting for another job's toolchain repair."
  exit 1
fi
trap 'rm -rf "$lock"' EXIT

# Another job may have repaired it while this one waited.
if works; then
  exit 0
fi

component_args=()
for c in "${components[@]}"; do component_args+=(--component "$c"); done

echo "Reinstalling ${components[*]} for $toolchain"
rustup component remove --toolchain "$toolchain" "${components[@]}" || true
rustup component add --toolchain "$toolchain" "${components[@]}" || true
if works; then
  exit 0
fi

# Leftovers of an interrupted install make the next rename fail ("could
# not rename component … Directory not empty").
rm -rf "$rustup_home/tmp" "$rustup_home/downloads"
echo "Reinstalling $toolchain"
rustup toolchain uninstall "$toolchain" || rm -rf "$rustup_home/toolchains/$toolchain-"*
rustup toolchain install "$toolchain" --profile minimal --no-self-update "${component_args[@]}"
if works; then
  exit 0
fi
echo "::error::Rust $toolchain still doesn't work after reinstalling it."
exit 1
