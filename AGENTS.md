# Agent guide

Bonsai is a native macOS Git client (Rust, GPUI, gpuicn). `README.md` has
the crate map and `CONTEXT.md` the domain terms.

## Commands

The toolchain is pinned in `rust-toolchain.toml`.

| To | Run |
| --- | --- |
| open the app (macOS) | `make run` |
| release notes exist for the version | `./script/release_notes.sh --check` |
| format check | `cargo fmt --all -- --check` |
| test the GPUI-free crates | `cargo test --locked -p bonsai-git -p bonsai-graph -p bonsai-providers -p bonsai-keychain` |
| run one file of `bonsai-git`'s or `bonsai-providers`' tests | `cargo test -p bonsai-git --test suite stash::` |
| test the app (macOS or Linux) | `cargo test --locked -p bonsai --features bonsai/runtime_shaders` |
| everything CI runs, on a Mac | `make check` |

Set `GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1` for tests, so your
own Git settings stay out of them. Linux needs the packages in
`karyalabs/.github` `actions/gpui-deps`. Keep GPUI out of the four crates
other than `crates/bonsai`.

Known failures on 2026-12-31:

- `frees_room_taken_by_old_pushed_lfs_files` fails with git-lfs 3.8.1:
  `parse_prune_dry_run` expects a `prune: ` prefix that this version does
  not print. The test skips where git-lfs is not installed.
- CI on `main` (17e53e3) fails three app tests on macOS:
  `shows_the_changed_words_of_a_rewrapped_paragraph`,
  `lists_what_is_only_on_this_mac_across_repositories` and
  `runs_a_git_alias_from_the_palette_and_shows_its_output`.

## Agent skills

### Issue tracker

Issues live in GitHub Issues. See `docs/agents/issue-tracker.md`.

### Triage labels

Use the five default triage labels. See `docs/agents/triage-labels.md`.

### Domain docs

Use the single-context layout. See `docs/agents/domain.md`.

### Releases

A version bump in `Cargo.toml` is a release, and it needs a section in
`CHANGELOG.md` with what's new and fixed, grouped by feature. That section
is the release's notes. See `docs/releasing.md`.
