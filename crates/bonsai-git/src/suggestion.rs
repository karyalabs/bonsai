//! A reviewer's suggested change, applied to a file in the work tree.

use std::path::Path;

use crate::{Error, Repository, Result};

impl Repository {
    /// Replaces lines `start` to `end` (from 1, inclusive) of `path` in the
    /// work tree with `replacement`, as a reviewer suggested on `revision`.
    /// The lines must still read as they did at `revision`, so a
    /// suggestion never lands on code that has moved or changed since.
    ///
    /// # Errors
    /// When `revision` doesn't have the file or those lines, the work
    /// tree's lines differ from them, or the file can't be written.
    pub fn apply_suggestion(
        &self,
        revision: &str,
        path: &str,
        start: u32,
        end: u32,
        replacement: &str,
    ) -> Result<()> {
        let git = self.git();
        let reviewed = git
            .run(
                &git.command(["show", &format!("{revision}:{path}")])
                    .cwd(self.root()),
            )?
            .stdout_lossy();
        let file = self.root().join(Path::new(path));
        let current = std::fs::read_to_string(&file).map_err(|source| Error::Io {
            path: file.clone(),
            source,
        })?;
        let updated = suggested(&reviewed, &current, start, end, replacement)?;
        std::fs::write(&file, updated).map_err(|source| Error::Io { path: file, source })
    }
}

/// `current` with lines `start..=end` replaced, when they match the same
/// lines of `reviewed`.
fn suggested(
    reviewed: &str,
    current: &str,
    start: u32,
    end: u32,
    replacement: &str,
) -> Result<String> {
    let range = |text: &str| -> Option<Vec<String>> {
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let from = usize::try_from(start).ok()?.checked_sub(1)?;
        let to = usize::try_from(end).ok()?;
        (from < to && to <= lines.len()).then(|| {
            lines[from..to]
                .iter()
                .map(|l| l.trim_end_matches(['\n', '\r']).to_owned())
                .collect()
        })
    };
    let Some(expected) = range(reviewed) else {
        return Err(Error::Refused(
            "The suggestion is for lines the reviewed version doesn't have.".into(),
        ));
    };
    if range(current).as_ref() != Some(&expected) {
        return Err(Error::Refused(
            "Those lines have changed since the review. Apply the suggestion by hand.".into(),
        ));
    }
    let lines: Vec<&str> = current.split_inclusive('\n').collect();
    let from = start as usize - 1;
    let to = end as usize;
    let ending = if lines[to - 1].ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut out: String = lines[..from].concat();
    for line in replacement.lines() {
        out.push_str(line);
        out.push_str(ending);
    }
    // The last replaced line had no newline only at the end of the file.
    if !lines[to - 1].ends_with('\n') && !replacement.is_empty() {
        out.truncate(out.len() - ending.len());
    }
    out.push_str(&lines[to..].concat());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::suggested;

    #[test]
    fn replaces_lines_that_still_match() {
        let reviewed = "a\nb\nc\nd\n";
        assert_eq!(
            suggested(reviewed, reviewed, 2, 3, "B\nC2\nC3").unwrap(),
            "a\nB\nC2\nC3\nd\n"
        );
        // Removing lines.
        assert_eq!(
            suggested(reviewed, reviewed, 2, 2, "").unwrap(),
            "a\nc\nd\n"
        );
        // The file's last line, without a newline, keeps none.
        assert_eq!(suggested("x\ny", "x\ny", 2, 2, "z").unwrap(), "x\nz");
        // Windows line endings stay.
        assert_eq!(
            suggested("a\r\nb\r\n", "a\r\nb\r\n", 1, 1, "A").unwrap(),
            "A\r\nb\r\n"
        );
    }

    #[test]
    fn refuses_lines_that_changed_or_are_missing() {
        assert!(suggested("a\nb\n", "a\nB\n", 2, 2, "x").is_err());
        assert!(suggested("a\n", "a\n", 2, 2, "x").is_err());
        assert!(suggested("a\n", "a\n", 0, 1, "x").is_err());
    }
}
