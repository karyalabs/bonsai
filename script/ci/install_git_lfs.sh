#!/bin/bash
# Puts a pinned Git LFS on PATH for the rest of a CI job. The self-hosted
# runners have none, and the tests that need it return early without it, so
# they passed without running. Does nothing where Git LFS is installed.
set -euo pipefail

if git lfs version 2>/dev/null; then
  exit 0
fi

version=3.8.1
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64)
    file=git-lfs-linux-amd64-v$version.tar.gz
    sha=e72cf723a4a660438862282e8aecf3885fc8123e88bfcad534cf6b941a354b75
    ;;
  Darwin-arm64)
    file=git-lfs-darwin-arm64-v$version.zip
    sha=0ba10e897e0496412cd86eacaed4ed554c97ddc29bc5c709d28faa5eaaa2222c
    ;;
  *)
    echo "::error::No pinned Git LFS for $(uname -s) $(uname -m)."
    exit 1
    ;;
esac

folder="${RUNNER_TEMP:?}/git-lfs"
rm -rf "$folder"
mkdir -p "$folder"
curl --fail --silent --show-error --location --retry 3 --output "$folder/$file" \
  "https://github.com/git-lfs/git-lfs/releases/download/v$version/$file"
echo "$sha  $folder/$file" | shasum -a 256 --check
case "$file" in
  *.zip) unzip -q "$folder/$file" -d "$folder" ;;
  *) tar -xzf "$folder/$file" -C "$folder" ;;
esac
bin="$folder/git-lfs-$version"
echo "$bin" >>"$GITHUB_PATH"
PATH="$bin:$PATH" git lfs version
