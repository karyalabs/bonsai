//! Reads `git diff --word-diff=porcelain`: changes as words within lines,
//! so a re-wrapped paragraph shows the words that changed rather than
//! every line removed and added again.

/// What a run of words did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WordKind {
    Same,
    Removed,
    Added,
}

/// One line of the new text (or of the old, for a removed line), as runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WordLine {
    pub runs: Vec<(WordKind, String)>,
}

impl WordLine {
    /// Whether any word on the line changed.
    #[must_use]
    pub fn changed(&self) -> bool {
        self.runs.iter().any(|(kind, _)| *kind != WordKind::Same)
    }
}

/// A run of nearby changes, starting at `new_start` in the new text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WordHunk {
    pub new_start: u32,
    /// How many lines of the new text it covers.
    pub new_count: u32,
    pub lines: Vec<WordLine>,
}

impl WordHunk {
    /// Each line's number in the new text, `None` for a line only in the
    /// old. Porcelain writes a removed blank line just as an added one, so
    /// when the hunk's blank lines can't all be in the new text, numbering
    /// stops at the first one rather than guess.
    #[must_use]
    pub fn new_numbers(&self) -> Vec<Option<u32>> {
        let in_new = |line: &WordLine| line.runs.iter().any(|(kind, _)| *kind != WordKind::Removed);
        let blank = self.lines.iter().filter(|l| l.runs.is_empty()).count();
        let written = self.lines.iter().filter(|l| in_new(l)).count();
        let unsure = u32::try_from(blank + written).unwrap_or(u32::MAX) > self.new_count;
        let mut next = self.new_start;
        let mut stopped = false;
        self.lines
            .iter()
            .map(|line| {
                if line.runs.is_empty() && unsure {
                    stopped = true;
                }
                (!stopped && (line.runs.is_empty() || in_new(line))).then(|| {
                    next += 1;
                    next - 1
                })
            })
            .collect()
    }
}

/// One file's word changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WordFile {
    /// The new path, or the old one for a deleted file.
    pub path: String,
    /// Git found no text to compare (a binary file).
    pub binary: bool,
    pub hunks: Vec<WordHunk>,
}

/// Parses `git diff --word-diff=porcelain` output.
#[must_use]
pub fn parse_word_diff(text: &str) -> Vec<WordFile> {
    let mut files: Vec<WordFile> = Vec::new();
    let mut line = WordLine::default();
    let mut in_hunk = false;
    for raw in text.lines() {
        if raw.starts_with("diff --git ") {
            in_hunk = false;
            line = WordLine::default();
            files.push(WordFile {
                path: git_path_from_header(raw),
                ..WordFile::default()
            });
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if let Some(header) = raw.strip_prefix("@@ ") {
            in_hunk = true;
            line = WordLine::default();
            let (new_start, new_count) = new_range(header).unwrap_or((1, 0));
            file.hunks.push(WordHunk {
                new_start,
                new_count,
                lines: Vec::new(),
            });
            continue;
        }
        if !in_hunk {
            if let Some(path) = raw.strip_prefix("+++ ") {
                // Git ends a path with spaces with a tab.
                let path = path.trim_end_matches('\t');
                if path != "/dev/null" {
                    let path = crate::patch::unquote(path);
                    path.strip_prefix("b/")
                        .unwrap_or(&path)
                        .clone_into(&mut file.path);
                }
            } else if raw.starts_with("Binary files ") || raw == "GIT binary patch" {
                file.binary = true;
            }
            continue;
        }
        let Some(hunk) = file.hunks.last_mut() else {
            continue;
        };
        let kind = match raw.as_bytes().first() {
            Some(b'~') => {
                hunk.lines.push(std::mem::take(&mut line));
                continue;
            }
            Some(b' ') => WordKind::Same,
            Some(b'-') => WordKind::Removed,
            Some(b'+') => WordKind::Added,
            // `\ No newline at end of file`.
            _ => continue,
        };
        let words = &raw[1..];
        if words.is_empty() {
            continue;
        }
        match line.runs.last_mut() {
            Some((last, text)) if *last == kind => text.push_str(words),
            _ => line.runs.push((kind, words.to_owned())),
        }
    }
    files
}

/// `+c,d` from a hunk header's `-a,b +c,d @@`; `+c` alone means one line.
fn new_range(header: &str) -> Option<(u32, u32)> {
    let new = header
        .split_whitespace()
        .find(|part| part.starts_with('+'))?;
    let mut parts = new[1..].split(',');
    let start = parts.next()?.parse().ok()?;
    let count = match parts.next() {
        Some(count) => count.parse().ok()?,
        None => 1,
    };
    Some((start, count))
}

/// The `b/` path of `diff --git a/x b/y`, for files whose `+++` line
/// doesn't name one (a rename or mode change without content changes).
fn git_path_from_header(header: &str) -> String {
    let rest = header.trim_start_matches("diff --git ");
    if let Some(at) = rest.rfind(" \"b/") {
        let path = crate::patch::unquote(&rest[at + 1..]);
        return path.strip_prefix("b/").unwrap_or(&path).to_owned();
    }
    match rest.rfind(" b/") {
        Some(at) => rest[at + 3..].to_owned(),
        None => rest.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_words_across_a_rewrapped_paragraph() {
        let text = "diff --git a/a.md b/a.md\nindex 16d037e..488ca35 100644\n--- a/a.md\n+++ b/a.md\n\
@@ -1,5 +1,6 @@\n Bonsai is a \n+native\n  git client for \n-the Mac\n+macOS\n~\n \
that makes history easy to \n-read.\n+read and fix.\n~\n~\n+New paragraph here.\n~\n \n~\n \
It is fast.\n~\n-Last line.\n~\n\\ No newline at end of file\n";
        let files = parse_word_diff(text);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "a.md");
        let hunk = &files[0].hunks[0];
        assert_eq!((hunk.new_start, hunk.new_count), (1, 6));
        assert_eq!(hunk.lines.len(), 7);
        // The removed last line has no number.
        assert_eq!(
            hunk.new_numbers(),
            [Some(1), Some(2), Some(3), Some(4), Some(5), Some(6), None]
        );
        assert_eq!(
            hunk.lines[0].runs,
            [
                (WordKind::Same, "Bonsai is a ".into()),
                (WordKind::Added, "native".into()),
                (WordKind::Same, " git client for ".into()),
                (WordKind::Removed, "the Mac".into()),
                (WordKind::Added, "macOS".into()),
            ]
        );
        // A blank line, kept as one.
        assert_eq!(hunk.lines[2], WordLine::default());
        assert!(!hunk.lines[4].changed());
        assert_eq!(
            hunk.lines[6].runs,
            [(WordKind::Removed, "Last line.".into())]
        );
    }

    #[test]
    fn numbers_stop_at_the_hunks_count_after_a_removed_blank_line() {
        // `a`, blank, `b` to `a`, `b`: the removed blank is a bare `~`.
        let text = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,3 +1,2 @@\n a\n~\n~\n b\n~\n";
        let hunk = &parse_word_diff(text)[0].hunks[0];
        assert_eq!(hunk.new_numbers(), [Some(1), None, None]);
    }

    #[test]
    fn reads_quoted_and_spaced_paths() {
        let text = "diff --git \"a/tab\\there\" \"b/tab\\there\"\nnew file mode 100644\n\
diff --git a/b/b.txt b/b/b.txt\n--- a/b/b.txt\n+++ b/b/b.txt\n\
diff --git a/my file b/my file\n--- a/my file\t\n+++ b/my file\t\n";
        let files = parse_word_diff(text);
        assert_eq!(files[0].path, "tab\there");
        assert_eq!(files[1].path, "b/b.txt");
        assert_eq!(files[2].path, "my file");
    }

    #[test]
    fn names_new_deleted_and_binary_files() {
        let text = "diff --git a/old.txt b/old.txt\ndeleted file mode 100644\n--- a/old.txt\n+++ /dev/null\n\
@@ -1 +0,0 @@\n-gone\n~\ndiff --git a/logo.png b/logo.png\nBinary files a/logo.png and b/logo.png differ\n";
        let files = parse_word_diff(text);
        assert_eq!(files[0].path, "old.txt");
        assert_eq!(files[0].hunks[0].new_start, 0);
        assert_eq!(files[0].hunks[0].new_numbers(), [None]);
        assert!(files[1].binary);
        assert_eq!(files[1].path, "logo.png");
    }
}
