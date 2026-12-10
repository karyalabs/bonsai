//! How Git merges a file, set per path with the `merge` attribute in the
//! repository's `.gitattributes`: a changelog that keeps both sides' lines,
//! or a generated file whose lines are never merged.

use std::{ffi::OsString, path::Path};

use crate::{Error, Repository, Result};

/// A way of merging a file other than Git's usual line by line merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeRule {
    /// `merge=union`: lines both sides added are all kept, one side's
    /// after the other's, with no conflict. For changelogs and lists.
    Union,
    /// `merge=binary`: lines are never merged; a change on both sides is a
    /// conflict to settle by picking a whole side. For generated files.
    WholeFile,
}

impl MergeRule {
    fn attribute(self) -> &'static str {
        match self {
            Self::Union => "union",
            Self::WholeFile => "binary",
        }
    }
}

/// How a file merges now, as its attributes say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeSetting {
    /// Git's usual line by line merge.
    Usual,
    Rule(MergeRule),
    /// A merge driver of the repository's own, which Bonsai doesn't name.
    Other,
}

impl MergeSetting {
    fn from_attribute(value: &str) -> Self {
        match value {
            "unspecified" | "set" | "text" => Self::Usual,
            "union" => Self::Rule(MergeRule::Union),
            // `-merge`, or the `binary` macro: merged as a whole file.
            "binary" | "unset" => Self::Rule(MergeRule::WholeFile),
            _ => Self::Other,
        }
    }
}

/// `path` as a `.gitattributes` pattern for that one file: anchored at
/// the root, and quoted (Git 2.11+) when it has a space or quote.
fn pattern(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    let text = if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.to_owned()
    };
    if text.is_empty() || text.chars().any(char::is_control) {
        return None;
    }
    let mut escaped = String::new();
    for ch in text.chars() {
        if matches!(ch, '*' | '?' | '[' | ']' | '\\' | '!' | '#') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    let anchored = format!("/{escaped}");
    Some(
        if anchored.contains(|ch: char| ch == '"' || ch.is_whitespace()) {
            let mut quoted = String::from("\"");
            for ch in anchored.chars() {
                if matches!(ch, '"' | '\\') {
                    quoted.push('\\');
                }
                quoted.push(ch);
            }
            quoted.push('"');
            quoted
        } else {
            anchored
        },
    )
}

/// Whitespace as `.gitattributes` lines split on it.
fn is_blank(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n')
}

/// A `.gitattributes` line's pattern, as written (quotes included), and
/// the rest of the line.
fn split_line(line: &str) -> (&str, &str) {
    let line = line.trim_start_matches(is_blank);
    let end = if line.starts_with('"') {
        let mut escaped = false;
        line.char_indices()
            .skip(1)
            .find(|&(_, ch)| {
                let close = ch == '"' && !escaped;
                escaped = ch == '\\' && !escaped;
                close
            })
            .map_or(line.len(), |(at, _)| at + 1)
    } else {
        line.find(is_blank).unwrap_or(line.len())
    };
    line.split_at(end)
}

/// `old` without lines that only set the merge rule of `pattern`, keeping
/// every other line and its line ending as it was.
fn without_rule(old: &str, pattern: &str) -> String {
    let mut text = String::new();
    for (index, line) in old.split_inclusive('\n').enumerate() {
        let bare = line.trim_end_matches(['\n', '\r']);
        let bare = if index == 0 {
            bare.trim_start_matches('\u{feff}')
        } else {
            bare
        };
        let (first, rest) = split_line(bare);
        let mut words = rest.split(is_blank).filter(|word| !word.is_empty());
        let mine = first == pattern
            && words.clone().count() == 1
            && words.all(|word| word.starts_with("merge=") || word == "-merge" || word == "merge");
        if !mine {
            text.push_str(line);
        }
    }
    text
}

/// `text` with `line` added at the end, in the file's own line endings.
fn with_line(mut text: String, line: &str) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    if !text.is_empty() && !text.ends_with('\n') {
        text.push_str(newline);
    }
    text.push_str(line);
    text.push_str(newline);
    text
}

impl Repository {
    /// How `path` merges now, from its `merge` attribute.
    ///
    /// # Errors
    /// When Git can't read the attributes.
    pub fn merge_rule(&self, path: &Path) -> Result<MergeSetting> {
        let output = self.git().run(
            &self
                .git()
                .command([
                    OsString::from("check-attr"),
                    "-z".into(),
                    "merge".into(),
                    "--".into(),
                    path.as_os_str().to_owned(),
                ])
                .cwd(self.root()),
        )?;
        let text = output.stdout_lossy();
        // `path NUL merge NUL value NUL`
        let value = text.split('\0').nth(2).unwrap_or("unspecified");
        if value != "unspecified" {
            return Ok(MergeSetting::from_attribute(value));
        }
        // With no attribute, `merge.default` names the driver.
        let git = self.git();
        let default = git.run_unchecked(
            &git.command(["config", "--get", "merge.default"])
                .cwd(self.root()),
        )?;
        let default = default.stdout_lossy();
        Ok(match default.trim() {
            "" => MergeSetting::Usual,
            driver => MergeSetting::from_attribute(driver),
        })
    }

    /// Makes `path` merge by `rule` from now on (`None`: Git's usual way),
    /// with a line for it in the root `.gitattributes`, to commit so
    /// everyone merges it the same way. A line written for exactly this
    /// file's merge rule is replaced. When the file is in conflict now, it's
    /// merged again by the new rule, and marked resolved when keeping both
    /// sides' lines settles it.
    ///
    /// # Errors
    /// When the path can't be written as a pattern, another attributes
    /// file overrides the line (nothing is changed then), a file can't be
    /// read or written, or Git fails.
    pub fn set_merge_rule(&self, path: &Path, rule: Option<MergeRule>) -> Result<()> {
        let Some(pattern) = pattern(path) else {
            return Err(Error::Refused(format!(
                "{} can't be named in .gitattributes.",
                path.display()
            )));
        };
        let Some(root) = self.work_dir() else {
            return Err(Error::Refused(
                "A repository without files has no .gitattributes.".to_owned(),
            ));
        };
        let conflicted = self.unmerged_stages(path)?;
        if conflicted
            .iter()
            .any(|(mode, _, _)| !matches!(mode.as_str(), "100644" | "100755"))
        {
            return Err(Error::Refused(format!(
                "{} isn't a plain file on every side (a link or a submodule), so it \
                 can't be merged by line. Pick a side.",
                path.display()
            )));
        }
        let file = root.join(".gitattributes");
        let io = |source| Error::Io {
            path: file.clone(),
            source,
        };
        let old = match std::fs::read_to_string(&file) {
            Ok(text) => Some(text),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => None,
            Err(source) => return Err(io(source)),
        };
        let wanted = rule.map_or(MergeSetting::Usual, MergeSetting::Rule);
        let mut text = without_rule(old.as_deref().unwrap_or_default(), &pattern);
        if let Some(rule) = rule {
            text = with_line(text, &format!("{pattern} merge={}", rule.attribute()));
        }
        let write = |text: &str| std::fs::write(&file, text).map_err(io);
        let restore = || match &old {
            Some(old) => write(old),
            None => std::fs::remove_file(&file).map_err(io),
        };
        write(&text)?;
        let applied = (|| {
            let mut now = self.merge_rule(path)?;
            if now != wanted && rule.is_none() {
                // A wider pattern, such as `*.lock merge=binary`, or
                // `merge.default` still applies: name Git's usual merge
                // for this one file.
                write(&with_line(text.clone(), &format!("{pattern} merge")))?;
                now = self.merge_rule(path)?;
            }
            Ok(now == wanted)
        })();
        match applied {
            Ok(true) => {}
            Ok(false) => {
                restore()?;
                return Err(Error::Refused(format!(
                    "Another attributes file, such as a .gitattributes in a folder or \
                     .git/info/attributes, decides how {} merges, so a rule here wouldn't apply.",
                    path.display()
                )));
            }
            Err(error) => {
                let _ = restore();
                return Err(error);
            }
        }
        if !conflicted.is_empty() {
            self.merge_again(path, rule, &conflicted)?;
        }
        Ok(())
    }

    fn literal(&self, args: impl IntoIterator<Item = OsString>) -> crate::GitCommand {
        let mut all = vec![OsString::from("--literal-pathspecs")];
        all.extend(args);
        self.git().command(all).cwd(self.root())
    }

    /// The file's conflict stages, as `(mode, oid, stage)`; empty when
    /// it isn't conflicted.
    fn unmerged_stages(&self, path: &Path) -> Result<Vec<(String, String, String)>> {
        let output = self.git().run(&self.literal([
            "ls-files".into(),
            "--unmerged".into(),
            "-z".into(),
            "--".into(),
            path.as_os_str().to_owned(),
        ]))?;
        Ok(output
            .stdout_lossy()
            .split('\0')
            .filter_map(|entry| {
                let (info, _) = entry.split_once('\t')?;
                let mut words = info.split(' ');
                Some((
                    words.next()?.to_owned(),
                    words.next()?.to_owned(),
                    words.next()?.to_owned(),
                ))
            })
            .collect())
    }

    /// Merges a conflicted file again from its three versions, by the rule
    /// its attributes now give. Keeping both sides' lines is marked
    /// resolved when Git could merge the versions by line.
    fn merge_again(
        &self,
        path: &Path,
        rule: Option<MergeRule>,
        stages: &[(String, String, String)],
    ) -> Result<()> {
        let merged = self.git().run_unchecked(&self.literal([
            "checkout".into(),
            "--merge".into(),
            "--".into(),
            path.as_os_str().to_owned(),
        ]))?;
        if !merged.status.success() {
            return Err(Error::Refused(format!(
                "The rule is saved, but {} can't be merged again by line: one side \
                 deleted or renamed it. Pick a side.",
                path.display()
            )));
        }
        if rule == Some(MergeRule::Union) && self.merges_cleanly(stages)? {
            self.git().run(&self.literal([
                "add".into(),
                "--".into(),
                path.as_os_str().to_owned(),
            ]))?;
        }
        Ok(())
    }

    /// Whether Git merges the file's three versions by line, keeping both
    /// sides' lines, without falling back to one whole side, as it does
    /// for binary content. The versions are written to a folder in the Git
    /// directory, never the work tree.
    fn merges_cleanly(&self, stages: &[(String, String, String)]) -> Result<bool> {
        let blob = |stage: &str| {
            stages
                .iter()
                .find(|(_, _, number)| number == stage)
                .map(|(_, oid, _)| oid.as_str())
        };
        let (Some(ours), Some(theirs)) = (blob("2"), blob("3")) else {
            return Ok(false);
        };
        let folder = self
            .git_dir()
            .join(format!("bonsai-merge-{}", std::process::id()));
        let result = self.merge_file_union(&folder, blob("1"), ours, theirs);
        let _ = std::fs::remove_dir_all(&folder);
        result
    }

    fn merge_file_union(
        &self,
        folder: &Path,
        base: Option<&str>,
        ours: &str,
        theirs: &str,
    ) -> Result<bool> {
        let git = self.git();
        let io = |path: &Path| {
            let path = path.to_path_buf();
            move |source| Error::Io { path, source }
        };
        std::fs::create_dir_all(folder).map_err(io(folder))?;
        let mut files = Vec::new();
        for (name, oid) in [
            ("base", base),
            ("ours", Some(ours)),
            ("theirs", Some(theirs)),
        ] {
            let bytes = match oid {
                Some(oid) => {
                    git.run(&git.command(["cat-file", "blob", oid]).cwd(self.root()))?
                        .stdout
                }
                None => Vec::new(),
            };
            let file = folder.join(name);
            std::fs::write(&file, bytes).map_err(io(&file))?;
            files.push(file);
        }
        let output = git.run_unchecked(
            &git.command([
                OsString::from("merge-file"),
                "-p".into(),
                "--union".into(),
                files[1].clone().into(),
                files[0].clone().into(),
                files[2].clone().into(),
            ])
            .cwd(self.root()),
        )?;
        Ok(output.status.success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_one_file_as_a_pattern() {
        assert_eq!(pattern(Path::new("CHANGELOG.md")).unwrap(), "/CHANGELOG.md");
        assert_eq!(pattern(Path::new("docs/a*b.md")).unwrap(), "/docs/a\\*b.md");
        assert_eq!(
            pattern(Path::new("my notes.md")).unwrap(),
            "\"/my notes.md\""
        );
        assert!(pattern(Path::new("a\nb")).is_none());
    }

    #[test]
    fn replaces_only_this_files_rule_keeping_line_endings() {
        let old =
            "\u{feff}\"/my notes.md\" merge=union\r\n*.png binary\r\n/a merge=binary diff\r\n";
        let text = without_rule(old, "\"/my notes.md\"");
        assert_eq!(text, "*.png binary\r\n/a merge=binary diff\r\n");
        assert_eq!(
            with_line(text, "/b merge=union"),
            "*.png binary\r\n/a merge=binary diff\r\n/b merge=union\r\n"
        );
        assert_eq!(with_line("x".to_owned(), "y"), "x\ny\n");
        assert_eq!(without_rule("/a merge\n/ab -merge\n", "/a"), "/ab -merge\n");
    }
}
