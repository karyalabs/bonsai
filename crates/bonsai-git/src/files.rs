//! The files Git tracks, for the Files explorer.

use std::path::{Path, PathBuf};

use crate::{Error, Repository, Result};

/// A line that matched a search of the files' contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrepHit {
    pub path: PathBuf,
    /// 1-based.
    pub line: usize,
    pub text: String,
}

/// What to search the files' contents for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrepQuery {
    pub text: String,
    /// `text` is a regular expression rather than plain text: Perl's
    /// syntax where Git has it, else POSIX extended with `\d`, `\w`, `\s`
    /// and their capitals read as Perl reads them.
    pub regex: bool,
    /// Only matches that are whole words: not next to an ASCII letter,
    /// digit or underscore.
    pub whole_word: bool,
}

impl GrepQuery {
    /// Plain text, matched anywhere.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// Whether case is ignored: when the query has no capital letters. In
    /// a regular expression, an escape such as `\W` or `\S` doesn't count.
    #[must_use]
    pub fn ignores_case(&self) -> bool {
        let mut escaped = false;
        for c in self.text.chars() {
            if escaped {
                escaped = false;
                continue;
            }
            if self.regex && c == '\\' {
                escaped = true;
                continue;
            }
            if c.is_uppercase() {
                return false;
            }
        }
        true
    }
}

/// What a search of the files' contents found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrepResults {
    pub hits: Vec<GrepHit>,
    /// More lines matched than were kept.
    pub truncated: bool,
}

/// The longest stretch of a matching line kept, so minified files stay
/// readable.
const MAX_HIT_CHARS: usize = 400;

/// Reads `git grep -n -z` output; `rev` is stripped from the front of
/// paths, as Git prefixes them with it.
fn parse_grep(output: &[u8], rev: Option<&str>, limit: usize) -> GrepResults {
    let mut results = GrepResults::default();
    let prefix = rev.map(|rev| format!("{rev}:"));
    for record in output.split(|&b| b == b'\n') {
        let mut fields = record.splitn(3, |&b| b == 0);
        let (Some(path), Some(line), Some(text)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let Some(line) = std::str::from_utf8(line).ok().and_then(|l| l.parse().ok()) else {
            continue;
        };
        if results.hits.len() == limit {
            results.truncated = true;
            break;
        }
        let path = match &prefix {
            Some(prefix) => path.strip_prefix(prefix.as_bytes()).unwrap_or(path),
            None => path,
        };
        let text = String::from_utf8_lossy(text);
        let text = text.trim_end_matches('\r');
        results.hits.push(GrepHit {
            path: crate::purge::bytes_to_path(path),
            line,
            text: text.chars().take(MAX_HIT_CHARS).collect(),
        });
    }
    results
}

impl Repository {
    /// A file's text as `revision` has it, or `None` when that revision
    /// doesn't have it (or isn't there, such as a branch never fetched). A
    /// revision that starts with `-` is read as a revision, never an option.
    ///
    /// # Errors
    /// When Git can't be run.
    pub fn file_at(&self, revision: &str, path: &str) -> Result<Option<String>> {
        let git = self.git();
        let spec = format!("{revision}:{path}");
        let output = git.run_unchecked(
            &git.command(["cat-file", "blob", "--end-of-options", spec.as_str()])
                .cwd(self.root()),
        )?;
        Ok(output.status.success().then(|| output.stdout_lossy()))
    }

    /// The ID Git gives this version of a file: as `revision` has it, or
    /// as the work tree has it now, cleaned as `git add` would store it
    /// (line endings, LFS and other filters), so it matches the version a
    /// commit holds. For [`crate::LogFilter::object`].
    ///
    /// # Errors
    /// When the revision lacks the file, or the file can't be read.
    pub fn file_version_id(&self, revision: Option<&str>, path: &Path) -> Result<String> {
        let git = self.git();
        let relative = path.to_string_lossy();
        let output = if let Some(revision) = revision {
            git.run(
                &git.command([
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{revision}:{relative}"),
                ])
                .cwd(self.root()),
            )?
        } else {
            return self.work_tree_version_id(path);
        };
        Ok(output.stdout_lossy().trim().to_owned())
    }

    /// The work tree's version of `path`, as `git add` would store it.
    /// A tracked file with no changes, or one deleted, is the index's
    /// version: Git keeps that even where cleaning it again would differ
    /// (such as CRLF committed before autocrlf). A symlink is its target
    /// text, as Git stores links.
    fn work_tree_version_id(&self, path: &Path) -> Result<String> {
        let git = self.git();
        let text = |args: Vec<std::ffi::OsString>, stdin: Option<Vec<u8>>| -> Result<String> {
            let mut command = git.command(args).cwd(self.root());
            if let Some(stdin) = stdin {
                command = command.stdin(stdin);
            }
            Ok(git.run(&command)?.stdout_lossy().trim().to_owned())
        };
        let os = |items: &[&str]| -> Vec<std::ffi::OsString> {
            items.iter().map(std::ffi::OsString::from).collect()
        };
        let mut staged = os(&["ls-files", "--stage", "--"]);
        staged.push(path.as_os_str().to_owned());
        let staged = text(staged, None)?;
        let absolute = self.root().join(path);
        let on_disk = std::fs::symlink_metadata(&absolute).ok();
        if !staged.is_empty() {
            let mut unchanged = os(&["diff", "--quiet", "--"]);
            unchanged.push(path.as_os_str().to_owned());
            let unchanged = git.run(&git.command(unchanged).cwd(self.root())).is_ok();
            if unchanged || on_disk.is_none() {
                let mut index = std::ffi::OsString::from(":");
                index.push(path.as_os_str());
                let mut args = os(&["rev-parse", "--verify", "--end-of-options"]);
                args.push(index);
                return text(args, None);
            }
        }
        let Some(meta) = on_disk else {
            return Err(Error::Refused(format!(
                "{} isn't in the work tree.",
                path.display()
            )));
        };
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(&absolute).map_err(|source| Error::Io {
                path: absolute.clone(),
                source,
            })?;
            return text(
                os(&["hash-object", "-t", "blob", "--no-filters", "--stdin"]),
                Some(target.into_os_string().into_encoded_bytes()),
            );
        }
        if meta.is_dir() {
            return Err(Error::Refused(format!("{} is a folder.", path.display())));
        }
        let mut flag = std::ffi::OsString::from("--path=");
        flag.push(path.as_os_str());
        let mut args = vec![std::ffi::OsString::from("hash-object"), flag, "--".into()];
        args.push(absolute.into_os_string());
        text(args, None)
    }

    /// Every path in the index, sorted as Git sorts them. Paths deleted in
    /// the work tree but not yet staged are still listed.
    ///
    /// # Errors
    /// When `git ls-files` fails.
    pub fn tracked_files(&self) -> Result<Vec<PathBuf>> {
        self.files_at(None)
    }

    /// Every file in `rev`'s tree, or in the index for `None`.
    ///
    /// # Errors
    /// When Git can't list them, such as for an unknown revision.
    pub fn files_at(&self, rev: Option<&str>) -> Result<Vec<PathBuf>> {
        let args: Vec<&str> = match rev {
            Some(rev) => vec!["ls-tree", "-r", "-z", "--name-only", "--full-tree", rev],
            None => vec!["ls-files", "-z", "--full-name"],
        };
        let output = self.git().run(&self.git().command(args).cwd(self.root()))?;
        Ok(output
            .stdout
            .split(|&b| b == 0)
            .filter(|p| !p.is_empty())
            .map(crate::purge::bytes_to_path)
            .collect())
    }

    /// Lines of tracked files containing `query`, in the work tree or in
    /// `rev`'s tree. A query in lowercase matches any case. Binary files
    /// are skipped. Keeps the first `limit` lines.
    ///
    /// # Errors
    /// When Git can't search, such as for an unknown revision.
    pub fn grep(&self, query: &str, rev: Option<&str>, limit: usize) -> Result<GrepResults> {
        self.grep_for(&GrepQuery::text(query), rev, limit)
    }

    /// Lines of tracked files that match `query`, as [`Self::grep`] finds
    /// them, as plain text or a regular expression, and optionally only as
    /// whole words.
    ///
    /// # Errors
    /// When Git can't search, such as for an unknown revision or a pattern
    /// that isn't a valid regular expression.
    pub fn grep_for(
        &self,
        query: &GrepQuery,
        rev: Option<&str>,
        limit: usize,
    ) -> Result<GrepResults> {
        let perl = query.regex && self.git().supports_perl_regex(self.root());
        self.grep_with(query, perl, rev, limit)
    }

    /// [`Self::grep_for`], with Perl regular expressions or POSIX ones.
    #[doc(hidden)]
    pub fn grep_with(
        &self,
        query: &GrepQuery,
        perl: bool,
        rev: Option<&str>,
        limit: usize,
    ) -> Result<GrepResults> {
        if query.text.is_empty() {
            return Ok(GrepResults::default());
        }
        let pattern = if query.regex && !perl {
            posix_pattern(&query.text)
        } else {
            query.text.clone()
        };
        let mut args = vec!["grep", "-n", "-z", "-I", "--full-name"];
        args.push(match (query.regex, perl) {
            (false, _) => "--fixed-strings",
            (true, true) => "--perl-regexp",
            (true, false) => "--extended-regexp",
        });
        if query.whole_word {
            args.push("--word-regexp");
        }
        if query.ignores_case() {
            args.push("--ignore-case");
        }
        args.extend(["-e", pattern.as_str()]);
        if let Some(rev) = rev {
            args.push(rev);
        }
        args.push("--");
        let output = self
            .git()
            .run_unchecked(&self.git().command(args).cwd(self.root()))?;
        // 1: nothing matched.
        match output.status.code() {
            Some(0) => Ok(parse_grep(&output.stdout, rev, limit)),
            Some(1) => Ok(GrepResults::default()),
            _ => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let first = stderr.lines().next().unwrap_or_default();
                let first = first.trim().trim_start_matches("fatal: ");
                // Such as "-e option, '(': Unmatched ( or \(".
                let invalid = [
                    format!("-e option, '{pattern}': "),
                    format!("command line, '{pattern}': "),
                ]
                .into_iter()
                .find_map(|prefix| first.strip_prefix(&prefix).map(str::to_owned));
                Err(Error::Refused(match invalid {
                    Some(reason) if query.regex => {
                        format!("This isn't a valid regular expression: {reason}")
                    }
                    _ => format!("Git couldn't search: {first}"),
                }))
            }
        }
    }
}

/// `pattern` with Perl's `\d`, `\w`, `\s` and their capitals spelled as
/// POSIX classes, which every Git's extended regular expressions read
/// (macOS's don't know the Perl escapes).
fn posix_pattern(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    // Inside `[...]`, and whether its first character is still to come
    // (where `]` and `^` are literal or negate).
    let mut class = false;
    let mut class_start = false;
    while let Some(c) = chars.next() {
        let starting = std::mem::take(&mut class_start);
        match c {
            '\\' => {
                let Some(next) = chars.next() else {
                    out.push(c);
                    break;
                };
                let (outside, inside) = match next {
                    'd' => ("[[:digit:]]", Some("[:digit:]")),
                    'D' => ("[^[:digit:]]", None),
                    'w' => ("[[:alnum:]_]", Some("[:alnum:]_")),
                    'W' => ("[^[:alnum:]_]", None),
                    's' => ("[[:space:]]", Some("[:space:]")),
                    'S' => ("[^[:space:]]", None),
                    _ => {
                        out.push(c);
                        out.push(next);
                        continue;
                    }
                };
                match (class, inside) {
                    (false, _) => out.push_str(outside),
                    (true, Some(inside)) => out.push_str(inside),
                    (true, None) => {
                        out.push(c);
                        out.push(next);
                    }
                }
            }
            '[' if !class => {
                class = true;
                class_start = true;
                out.push(c);
                if chars.peek() == Some(&'^') {
                    out.push('^');
                    chars.next();
                }
            }
            '[' if chars.peek() == Some(&':') => {
                // A `[:name:]` inside a class, copied whole.
                out.push(c);
                for inner in chars.by_ref() {
                    out.push(inner);
                    if inner == ']' {
                        break;
                    }
                }
            }
            ']' if class && !starting => {
                class = false;
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spells_perl_classes_the_posix_way() {
        assert_eq!(posix_pattern(r"todo\W"), "todo[^[:alnum:]_]");
        assert_eq!(
            posix_pattern(r"\d+\s\w"),
            "[[:digit:]]+[[:space:]][[:alnum:]_]"
        );
        assert_eq!(posix_pattern(r"[\d.]"), "[[:digit:].]");
        assert_eq!(posix_pattern(r"[]\d]"), "[][:digit:]]");
        assert_eq!(posix_pattern(r"[[:alpha:]\s]x"), "[[:alpha:][:space:]]x");
        assert_eq!(posix_pattern(r"\.\(\\d"), r"\.\(\\d");
        assert_eq!(posix_pattern(r"end\"), r"end\");
    }

    #[test]
    fn ignores_case_only_without_capitals() {
        let regex = |text: &str| GrepQuery {
            text: text.into(),
            regex: true,
            whole_word: false,
        };
        assert!(regex(r"todo\W\S").ignores_case());
        assert!(!regex(r"\\Foo").ignores_case());
        assert!(!regex("[A-Z]").ignores_case());
        assert!(!GrepQuery::text(r"\W").ignores_case(), "plain text");
    }

    #[test]
    fn reads_grep_output_with_and_without_a_revision() {
        let output = b"src/main.rs\x002\x00    println!(\"Hello\");\nREADME.md\x0010\x00Hello\r\n";
        let results = parse_grep(output, None, 10);
        assert_eq!(results.hits.len(), 2);
        assert_eq!(results.hits[0].path, PathBuf::from("src/main.rs"));
        assert_eq!(results.hits[0].line, 2);
        assert_eq!(results.hits[1].text, "Hello");
        assert!(!results.truncated);

        let at_rev = parse_grep(
            b"HEAD:a.txt\x001\x00x\nHEAD:b.txt\x001\x00x\n",
            Some("HEAD"),
            1,
        );
        assert_eq!(at_rev.hits[0].path, PathBuf::from("a.txt"));
        assert!(at_rev.truncated);
    }
}
