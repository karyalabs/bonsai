#!/bin/bash
# Runs the whole test suite on a Mac. Takes cargo test's arguments.
#
# The tests start Git thousands of times, and macOS makes each start and
# each write dear:
# - /usr/bin/git only looks up Xcode's Git and starts that, which takes more
#   than twice as long as starting Xcode's Git itself. It is the same Git.
# - Git forces what it writes to the disk. The tests' repositories are
#   thrown away, so GIT_TEST_FSYNC=0, Git's own switch for its tests, skips
#   that and nothing else.
set -euo pipefail

# Build with the usual PATH: Xcode's folder also holds compilers that need
# their wrappers in /usr/bin.
cargo test --no-run "$@"

if [[ "$(command -v git)" == /usr/bin/git ]]; then
  PATH="$(dirname "$(xcrun --find git)"):$PATH"
fi
command -v git
git --version
GIT_TEST_FSYNC=0 cargo test --no-fail-fast "$@"
