//! Patches for the diff pane: work tree, index, commits and ranges.

use std::{collections::HashMap, ffi::OsString, path::PathBuf};

use crate::{Error, Oid, Repository, Result};

/// What to compare.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffTarget {
    /// Work tree against the index, for tracked paths (all when empty).
    Unstaged(Vec<PathBuf>),
    /// Index against HEAD (or the empty tree before the first commit).
    Staged(Vec<PathBuf>),
    /// An untracked file against nothing.
    Untracked(PathBuf),
    /// A commit against its first parent (or the empty tree for a root).
    Commit(Oid),
    /// Everything between two commits, as `git diff from to`.
    Range { from: Oid, to: Oid },
    /// The work tree against a commit for these paths (all when empty), as
    /// `git diff from -- paths`.
    WorkTreeSince { from: Oid, paths: Vec<PathBuf> },
}

/// How whitespace changes are shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Whitespace {
    #[default]
    Show,
    /// `-b`: ignore changes in the amount of whitespace.
    IgnoreChanges,
    /// `-w`: ignore all whitespace.
    IgnoreAll,
}

/// How Git lines up the old and new lines of a file. Every choice gives a
/// correct patch; they differ in which lines they pair, so one can read far
/// better than another when code was added between similar blocks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DiffAlgorithm {
    /// Whatever `diff.algorithm` says, or Git's own Myers.
    #[default]
    Default,
    /// Lines up rare lines first, like patience, but faster. Usually
    /// the most readable for code.
    Histogram,
    /// Lines up lines that appear once on each side first.
    Patience,
    /// Myers, spending extra time to find the smallest diff.
    Minimal,
}

impl DiffAlgorithm {
    pub const ALL: [Self; 4] = [
        Self::Default,
        Self::Histogram,
        Self::Patience,
        Self::Minimal,
    ];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Git Default",
            Self::Histogram => "Histogram",
            Self::Patience => "Patience",
            Self::Minimal => "Minimal",
        }
    }

    #[must_use]
    pub fn description(self) -> &'static str {
        match self {
            Self::Default => "Uses diff.algorithm, or Myers when it isn't set",
            Self::Histogram => "Pairs up rare lines first; reads best for code",
            Self::Patience => "Pairs up lines that appear once on each side",
            Self::Minimal => "Myers, searching for the smallest diff",
        }
    }

    fn arg(self) -> Option<&'static str> {
        match self {
            Self::Default => None,
            Self::Histogram => Some("--diff-algorithm=histogram"),
            Self::Patience => Some("--diff-algorithm=patience"),
            Self::Minimal => Some("--diff-algorithm=minimal"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools, reason = "independent view options")]
pub struct DiffOptions {
    pub whitespace: Whitespace,
    /// How Git lines the two sides up.
    pub algorithm: DiffAlgorithm,
    /// Lines of context around each change.
    pub context: u32,
    /// Shows the whole function around each change (`--function-context`),
    /// finding functions with Git's own patterns for common languages.
    pub function_context: bool,
    /// For a merge commit: how its resolution differs from what Git's
    /// own merge made (`--remerge-diff`), so the patch shows how conflicts
    /// were settled and anything else changed by hand. Clean merges show
    /// nothing. Other targets ignore it.
    pub remerge: bool,
    /// Leaves out changes that only add or remove blank lines
    /// (`--ignore-blank-lines`).
    pub ignore_blank_lines: bool,
    /// Leaves out changes whose every line matches this extended regular
    /// expression (`-I`), such as version bumps or import lines.
    pub ignore_matching: Option<String>,
    /// Patches larger than this are not returned; `None` loads any size.
    pub max_bytes: Option<usize>,
    /// Shows files that have a text converter (a `diff` attribute whose
    /// driver sets `textconv`) as they are stored, not converted.
    pub no_textconv: bool,
    /// Changes as words within lines (`--word-diff=porcelain`): read it
    /// with [`crate::parse_word_diff`], not as a patch.
    pub word_diff: bool,
    /// Also finds files copied from any file in the commit, changed or not
    /// (`--find-copies-harder`). Slower on big changes.
    pub find_copies: bool,
    /// Finds renames however many files changed (`-l0`), where Git would
    /// otherwise give up past `diff.renameLimit` files.
    pub unlimited_renames: bool,
}

impl DiffOptions {
    /// Whether some changes are left out, so the patch can't be applied
    /// back to the files line by line.
    #[must_use]
    pub fn hides_changes(&self) -> bool {
        self.whitespace != Whitespace::Show
            || self.ignore_blank_lines
            || self.ignore_matching.is_some()
    }
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            whitespace: Whitespace::Show,
            algorithm: DiffAlgorithm::Default,
            context: 3,
            function_context: false,
            remerge: false,
            ignore_blank_lines: false,
            ignore_matching: None,
            max_bytes: Some(4 * 1024 * 1024),
            no_textconv: false,
            word_diff: false,
            find_copies: false,
            unlimited_renames: false,
        }
    }
}

/// Git's built-in function patterns (`diff=<driver>`) for common file
/// types, which `--function-context` uses to find where functions begin.
/// Only languages whose pattern narrows the result: Markdown, HTML and
/// TeX patterns only match headings, so a change far from one would show
/// the whole file. These come ahead of the system-wide attributes too.
const FUNCTION_DRIVERS: &str = "\
*.c diff=cpp
*.h diff=cpp
*.cc diff=cpp
*.cpp diff=cpp
*.cxx diff=cpp
*.hh diff=cpp
*.hpp diff=cpp
*.hxx diff=cpp
*.c++ diff=cpp
*.h++ diff=cpp
*.m diff=objc
*.mm diff=objc
*.cs diff=csharp
*.css diff=css
*.scss diff=css
*.ex diff=elixir
*.exs diff=elixir
*.go diff=golang
*.java diff=java
*.kt diff=kotlin
*.kts diff=kotlin
*.pl diff=perl
*.pm diff=perl
*.php diff=php
*.py diff=python
*.pyi diff=python
*.rb diff=ruby
*.rake diff=ruby
*.rs diff=rust
*.sh diff=bash
*.bash diff=bash
*.zsh diff=bash
*.f90 diff=fortran
*.pas diff=pascal
*.adb diff=ada
*.ads diff=ada
*.scm diff=scheme
";

/// A loaded diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffOutput {
    /// A unified patch, possibly empty when nothing differs.
    Patch(String),
    /// The patch exceeds `max_bytes`; load again with `max_bytes: None`.
    TooLarge { bytes: usize },
}

/// Which version of a file to read with [`Repository::file_version`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileVersion {
    /// The file on disk.
    WorkTree,
    /// The staged file.
    Index,
    /// The file in a commit, or in `HEAD`.
    Commit(String),
}

impl Repository {
    /// The bytes of `path` as `version` has it, or `None` when it has no
    /// such file. For previews, such as images.
    pub fn file_version(
        &self,
        path: &std::path::Path,
        version: &FileVersion,
    ) -> Result<Option<Vec<u8>>> {
        let spec = match version {
            FileVersion::WorkTree => {
                return Ok(std::fs::read(self.root().join(path)).ok());
            }
            FileVersion::Index => format!(":{}", path.to_string_lossy()),
            FileVersion::Commit(rev) => format!("{rev}:{}", path.to_string_lossy()),
        };
        let output = self.git().run_unchecked(
            &self
                .git()
                .command(["cat-file", "blob", spec.as_str()])
                .cwd(self.root()),
        )?;
        Ok(output.status.success().then_some(output.stdout))
    }

    /// An attributes file that names Git's built-in function patterns for
    /// common languages, so `--function-context` finds functions such as
    /// indented methods, followed by the user's own global attributes,
    /// which win. A repository's `.gitattributes` still wins over both.
    /// `None` when it can't be written.
    fn function_attributes(&self) -> Option<std::path::PathBuf> {
        let output = self
            .git()
            .run_unchecked(
                &self
                    .git()
                    .command(["config", "--path", "--get", "core.attributesFile"])
                    .cwd(self.root()),
            )
            .ok()?;
        let mut configured = output.stdout;
        while configured
            .last()
            .is_some_and(|byte| *byte == b'\n' || *byte == b'\r')
        {
            configured.pop();
        }
        let configured = if configured.is_empty() {
            let base = std::env::var_os("XDG_CONFIG_HOME")
                .filter(|dir| !dir.is_empty())
                .map(std::path::PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(|home| std::path::PathBuf::from(home).join(".config"))
                })?;
            base.join("git").join("attributes")
        } else {
            // Git reads a relative path from the top of the work tree.
            self.root().join(bytes_to_path(configured))
        };
        let mut own = match std::fs::read(&configured) {
            Ok(own) => own,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            // Their attributes would be lost; show plain function context.
            Err(_) => return None,
        };
        // Git skips a byte-order mark only at the very start of a file.
        if own.starts_with(&[0xEF, 0xBB, 0xBF]) {
            own.drain(..3);
        }
        let mut text = FUNCTION_DRIVERS.as_bytes().to_vec();
        text.push(b'\n');
        text.extend_from_slice(&own);
        text.push(b'\n');
        // Kept in the repository's own git directory, which only its
        // owner can write, and rewritten whenever it differs.
        let path = self.git_dir().join("bonsai-function-context.gitattributes");
        if std::fs::read(&path).ok().as_deref() != Some(text.as_slice()) {
            // Written aside and moved in place, so a reader never sees
            // half of it.
            static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let write = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let partial = path.with_extension(format!("{}-{write}.tmp", std::process::id()));
            if std::fs::write(&partial, &text).is_err() || std::fs::rename(&partial, &path).is_err()
            {
                let _ = std::fs::remove_file(&partial);
                return None;
            }
        }
        Some(path)
    }

    /// Builds the patch for `target`. With `function_context`, a patch
    /// too large to show falls back to the usual few lines of context.
    pub fn diff(&self, target: &DiffTarget, options: DiffOptions) -> Result<DiffOutput> {
        self.diff_noting(target, options).map(|(output, _)| output)
    }

    /// [`Self::diff`], and whether Git skipped looking for renames (and
    /// copies) because too many files changed: load again with
    /// `unlimited_renames` to find them anyway.
    ///
    /// # Errors
    /// When Git can't make the diff.
    pub fn diff_noting(
        &self,
        target: &DiffTarget,
        mut options: DiffOptions,
    ) -> Result<(DiffOutput, bool)> {
        // Only a merge of two parents has resolutions to show: Git skips
        // octopus merges, and needs a temporary object folder even for
        // other commits, which a read-only repository can't make.
        if options.remerge {
            options.remerge = match target {
                DiffTarget::Commit(oid) => self.parent_count(oid) == Some(2),
                _ => false,
            };
        }
        let (mut output, mut skipped) = self.diff_once(target, &options)?;
        if options.function_context && matches!(output, DiffOutput::TooLarge { .. }) {
            (output, skipped) = self.diff_once(
                target,
                &DiffOptions {
                    function_context: false,
                    ..options.clone()
                },
            )?;
        }
        // Git still names a new, deleted or re-moded file whose every
        // change it left out; with nothing else to show, leave it out too.
        if (options.ignore_blank_lines || options.ignore_matching.is_some())
            && let DiffOutput::Patch(patch) = &mut output
        {
            *patch = without_empty_sections(patch);
        }
        Ok((output, skipped))
    }

    /// Checks `pattern` is a regular expression Git's `-I` takes (POSIX
    /// extended), so a mistake can be shown where it was typed.
    ///
    /// # Errors
    /// When Git refuses the pattern, with its message.
    pub fn check_ignore_pattern(&self, pattern: &str) -> Result<()> {
        let output = self.git().run_unchecked(
            &self
                .git()
                .command([
                    "diff",
                    "--no-index",
                    "--quiet",
                    &format!("--ignore-matching-lines={pattern}"),
                    "--",
                    "/dev/null",
                    "/dev/null",
                ])
                .cwd(self.root()),
        )?;
        if output.status.success() {
            return Ok(());
        }
        let message = String::from_utf8_lossy(&output.stderr);
        if message.contains("invalid regex") {
            return Err(crate::Error::Refused(
                "Git can't read this pattern. Check its brackets and parentheses: it's a POSIX extended regular expression, so \\d and (?i) don't work.".into(),
            ));
        }
        let message = message
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("Git can't read this pattern.")
            .trim_start_matches("error: ")
            .trim()
            .to_owned();
        Err(crate::Error::Refused(message))
    }

    /// How many parents `oid` has, if Git can tell.
    fn parent_count(&self, oid: &Oid) -> Option<usize> {
        let output = self
            .git()
            .run(
                &self
                    .git()
                    .command([
                        "rev-list",
                        "--parents",
                        "-n",
                        "1",
                        "--end-of-options",
                        oid.as_str(),
                    ])
                    .cwd(self.root()),
            )
            .ok()?;
        Some(
            output
                .stdout_lossy()
                .split_whitespace()
                .count()
                .saturating_sub(1),
        )
    }

    fn diff_once(&self, target: &DiffTarget, options: &DiffOptions) -> Result<(DiffOutput, bool)> {
        let mut args: Vec<OsString> = Vec::new();
        if options.function_context
            && let Some(attributes) = self.function_attributes()
        {
            args.push("-c".into());
            let mut setting = OsString::from("core.attributesFile=");
            setting.push(attributes.as_os_str());
            args.push(setting);
        }
        let push = |args: &mut Vec<OsString>, values: &[&str]| {
            args.extend(values.iter().map(OsString::from));
        };
        // The prefixes and submodule format are fixed so the patch parsers
        // read the same shape whatever `diff.noprefix`,
        // `diff.mnemonicPrefix` or `diff.submodule` say.
        // A pathspec limits copy sources too, so copies only show in the
        // diffs of whole commits and ranges.
        let find_copies = options.find_copies
            && matches!(target, DiffTarget::Commit(_) | DiffTarget::Range { .. });
        let common = |args: &mut Vec<OsString>| {
            push(
                args,
                &[
                    "--no-color",
                    "--no-ext-diff",
                    "--patch",
                    "--find-renames",
                    "--binary",
                    "--src-prefix=a/",
                    "--dst-prefix=b/",
                    "--submodule=short",
                ],
            );
            args.push(format!("--unified={}", options.context).into());
            if options.function_context {
                push(args, &["--function-context"]);
            }
            if options.no_textconv {
                push(args, &["--no-textconv"]);
            }
            if options.word_diff {
                push(args, &["--word-diff=porcelain"]);
                args.push(word_regex_arg());
            }
            if let Some(algorithm) = options.algorithm.arg() {
                push(args, &[algorithm]);
            }
            match options.whitespace {
                Whitespace::Show => {}
                Whitespace::IgnoreChanges => push(args, &["--ignore-space-change"]),
                Whitespace::IgnoreAll => push(args, &["--ignore-all-space"]),
            }
            if options.ignore_blank_lines {
                push(args, &["--ignore-blank-lines"]);
            }
            if find_copies {
                push(args, &["--find-copies-harder"]);
            }
            if options.unlimited_renames {
                push(args, &["-l0"]);
            }
            if let Some(pattern) = &options.ignore_matching {
                args.push(format!("--ignore-matching-lines={pattern}").into());
            }
        };
        let paths = |args: &mut Vec<OsString>, paths: &[PathBuf]| {
            args.push("--".into());
            args.extend(paths.iter().map(|p| p.as_os_str().to_owned()));
        };
        // `--no-index` exits 1 when files differ; other targets exit 0.
        let mut differ_exit_ok = false;
        match target {
            DiffTarget::Unstaged(list) => {
                push(&mut args, &["diff"]);
                common(&mut args);
                paths(&mut args, list);
            }
            DiffTarget::Staged(list) => {
                push(&mut args, &["diff", "--cached"]);
                common(&mut args);
                paths(&mut args, list);
            }
            DiffTarget::Untracked(path) => {
                push(&mut args, &["diff", "--no-index"]);
                common(&mut args);
                args.push("--".into());
                args.push("/dev/null".into());
                args.push(path.as_os_str().to_owned());
                differ_exit_ok = true;
            }
            DiffTarget::Commit(oid) => {
                let merges = if options.remerge && self.git().version() >= REMERGE_DIFF_SINCE {
                    "--remerge-diff"
                } else {
                    "--diff-merges=first-parent"
                };
                push(&mut args, &["show", "--format=", merges]);
                common(&mut args);
                args.push(oid.as_str().into());
            }
            DiffTarget::Range { from, to } => {
                push(&mut args, &["diff"]);
                common(&mut args);
                args.push(from.as_str().into());
                args.push(to.as_str().into());
            }
            DiffTarget::WorkTreeSince { from, paths: list } => {
                push(&mut args, &["diff"]);
                common(&mut args);
                args.push(from.as_str().into());
                paths(&mut args, list);
            }
        }
        let output = self
            .git()
            .run_unchecked(&self.git().command(args).cwd(self.root()))?;
        let ok = output.status.success() || (differ_exit_ok && output.status.code() == Some(1));
        if !ok {
            return Err(Error::Failed {
                record: Box::new(output.record),
            });
        }
        // Git's warning when it gave up on renames (`diff.renameLimit`).
        let skipped = String::from_utf8_lossy(&output.stderr).contains("diff.renameLimit");
        if let Some(limit) = options.max_bytes
            && output.stdout.len() > limit
        {
            return Ok((
                DiffOutput::TooLarge {
                    bytes: output.stdout.len(),
                },
                skipped,
            ));
        }
        let mut patch = String::from_utf8_lossy(&output.stdout).into_owned();
        if patch.contains("\nremerge ") || patch.starts_with("remerge ") {
            patch = without_remerge_headers(&patch);
        }
        Ok((DiffOutput::Patch(patch), skipped))
    }
}

/// The first Git with `--remerge-diff`.
pub const REMERGE_DIFF_SINCE: crate::GitVersion = crate::GitVersion::new(2, 36, 0);

/// `patch` without the `remerge CONFLICT …` lines `--remerge-diff` adds to
/// file headers, which patch readers don't know. A line of a hunk starts
/// with a space, `+`, `-` or `\`, so none is mistaken for one.
fn without_remerge_headers(patch: &str) -> String {
    patch
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("remerge "))
        .collect()
}

/// Lines added and removed in one file; `None` for a binary file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LineCount {
    pub added: u32,
    pub removed: u32,
    pub binary: bool,
}

/// Line counts for the work tree: staged (index against HEAD) and unstaged
/// (work tree against the index), keyed by the path Git reports (the new
/// path for a rename).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineCounts {
    pub staged: HashMap<PathBuf, LineCount>,
    pub unstaged: HashMap<PathBuf, LineCount>,
}

/// Reads `git diff --numstat -z` output.
#[must_use]
pub fn parse_numstat(output: &[u8]) -> HashMap<PathBuf, LineCount> {
    let mut counts = HashMap::new();
    let mut fields = output.split(|b| *b == 0).peekable();
    while let Some(record) = fields.next() {
        if record.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(record);
        let mut parts = text.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let binary = added == "-" || removed == "-";
        let count = LineCount {
            added: added.parse().unwrap_or(0),
            removed: removed.parse().unwrap_or(0),
            binary,
        };
        // A rename has an empty path here, then the old and new paths.
        let path = if path.is_empty() {
            let _old = fields.next();
            match fields.next() {
                Some(new) => String::from_utf8_lossy(new).into_owned(),
                None => continue,
            }
        } else {
            path.to_owned()
        };
        counts.insert(PathBuf::from(path), count);
    }
    counts
}

impl Repository {
    /// Which of `paths` Git shows converted to text in a diff, each with
    /// its converter's name: a `diff` attribute naming a driver that sets
    /// `diff.<driver>.textconv`. Such a diff can't be applied back, so
    /// its lines can't be staged.
    ///
    /// # Errors
    /// When Git can't be run.
    pub fn text_converters(&self, paths: &[PathBuf]) -> Result<Vec<(PathBuf, String)>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let git = self.git();
        let drivers = git
            .run_unchecked(
                &git.command(["config", "--get-regexp", r"^diff\..*\.textconv$"])
                    .cwd(self.root()),
            )?
            .stdout_lossy();
        let drivers: Vec<String> = drivers
            .lines()
            .filter_map(|line| {
                let key = line.split_whitespace().next()?;
                let driver = key.strip_prefix("diff.")?.strip_suffix(".textconv")?;
                Some(driver.to_owned())
            })
            .collect();
        if drivers.is_empty() {
            return Ok(Vec::new());
        }
        let mut input = Vec::new();
        for path in paths {
            input.extend_from_slice(&path_bytes(path));
            input.push(0);
        }
        let output = git.run(
            &git.command(["check-attr", "-z", "--stdin", "diff"])
                .stdin(input)
                .cwd(self.root()),
        )?;
        let fields: Vec<&[u8]> = output.stdout.split(|b| *b == 0).collect();
        Ok(fields
            .as_chunks::<3>()
            .0
            .iter()
            .filter_map(|chunk| {
                let value = String::from_utf8_lossy(chunk[2]);
                // Git's words for no driver.
                if matches!(value.as_ref(), "set" | "unset" | "unspecified") {
                    return None;
                }
                drivers
                    .iter()
                    .find(|driver| **driver == value)
                    .map(|driver| (bytes_to_path(chunk[0].to_vec()), driver.clone()))
            })
            .collect())
    }

    /// Counts the lines each changed file adds and removes, staged and
    /// unstaged, lined up by `algorithm` so the counts match the diffs.
    /// Untracked files are not counted.
    pub fn line_counts(&self, algorithm: DiffAlgorithm) -> Result<LineCounts> {
        let read = |cached: bool| -> Result<HashMap<PathBuf, LineCount>> {
            let mut args = vec![
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--numstat",
                "-z",
                "--find-renames",
            ];
            args.extend(algorithm.arg());
            if cached {
                args.insert(1, "--cached");
            }
            let output = self.git().run(&self.git().command(args).cwd(self.root()))?;
            Ok(parse_numstat(&output.stdout))
        };
        Ok(LineCounts {
            staged: read(true)?,
            unstaged: read(false)?,
        })
    }
}

/// Words (letters, digits, `_`, and any multi-byte character) and single
/// punctuation marks, so "garden." to "garden or allotment." adds two
/// words rather than swapping one. The multi-byte part is spelled in raw
/// bytes: Git runs in whatever locale the app has, and in the C locale
/// `[^[:space:]]` alone would split "é" into two halves of nothing.
#[cfg(unix)]
fn word_regex_arg() -> OsString {
    use std::os::unix::ffi::OsStringExt as _;
    let mut arg = b"--word-diff-regex=([[:alnum:]_]|[".to_vec();
    arg.extend_from_slice(&[0xc0, b'-', 0xff, b']', b'[', 0x80, b'-', 0xbf]);
    arg.extend_from_slice(b"]+)+|[^[:space:]]");
    OsString::from_vec(arg)
}

#[cfg(not(unix))]
fn word_regex_arg() -> OsString {
    OsString::from("--word-diff-regex=[[:alnum:]_]+|[^[:space:]]")
}

#[cfg(unix)]
pub(crate) fn path_bytes(path: &std::path::Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
pub(crate) fn path_bytes(path: &std::path::Path) -> Vec<u8> {
    path.to_string_lossy().as_bytes().to_vec()
}

#[cfg(unix)]
fn bytes_to_path(bytes: Vec<u8>) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStringExt as _;
    std::path::PathBuf::from(OsString::from_vec(bytes))
}

#[cfg(not(unix))]
fn bytes_to_path(bytes: Vec<u8>) -> std::path::PathBuf {
    std::path::PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())
}

/// `patch` without the sections for files that have no hunks, no binary
/// change and no rename or copy: what's left when every change was ignored.
fn without_empty_sections(patch: &str) -> String {
    let mut out = String::with_capacity(patch.len());
    let mut start = 0;
    let keep = |section: &str, out: &mut String| {
        let shows_something = section.lines().any(|line| {
            line.starts_with("@@")
                || line.starts_with("Binary files")
                || line.starts_with("GIT binary patch")
                || line.starts_with("rename from")
                || line.starts_with("copy from")
                || line.starts_with("Submodule ")
        });
        if shows_something {
            out.push_str(section);
        }
    };
    for (index, _) in patch.match_indices("\ndiff --git ") {
        keep(&patch[start..=index], &mut out);
        start = index + 1;
    }
    keep(&patch[start..], &mut out);
    out
}

#[cfg(test)]
mod numstat_tests {
    use super::*;

    #[test]
    fn reads_counts_binaries_and_renames() {
        let output = b"3\t1\tsrc/a.rs\0-\t-\tlogo.png\x002\t0\t\0old.rs\0new.rs\0";
        let counts = parse_numstat(output);
        assert_eq!(
            counts[&PathBuf::from("src/a.rs")],
            LineCount {
                added: 3,
                removed: 1,
                binary: false
            }
        );
        assert!(counts[&PathBuf::from("logo.png")].binary);
        assert_eq!(counts[&PathBuf::from("new.rs")].added, 2);
        assert_eq!(counts.len(), 3);
    }
}
