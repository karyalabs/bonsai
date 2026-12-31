//! Keeping message lines that start with the comment character, such as
//! `#123 Fix login`, when Git commits for a rebase, cherry-pick or revert.
//! Git reads those messages as edited ones and strips such lines. Run with
//! a comment character no message line starts with, it keeps them, and its
//! own comment lines still go.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use crate::{InProgress, Repository, commit::unused_comment_char};

/// The file in a rebase's folder that holds the comment character Bonsai
/// runs it with, so every later step uses the same one. Git removes the
/// folder when the rebase ends.
const RECORD: &str = "bonsai-comment-char";

/// What ends the first line of the conflict list Git appends to a stopped
/// commit's message, after the comment character.
const CONFLICTS: &[u8] = b" Conflicts:";

/// `args` for Git, run with `comment` as its comment character.
pub(crate) fn with_comment_char(mut args: Vec<OsString>, comment: Option<char>) -> Vec<OsString> {
    if let Some(comment) = comment {
        args.splice(
            0..0,
            ["-c".into(), format!("core.commentChar={comment}").into()],
        );
    }
    args
}

/// The comment character [`with_comment_char`] put in `args`.
fn comment_char_in(args: &[OsString]) -> Option<char> {
    let [first, second, ..] = args else {
        return None;
    };
    let mut value = second
        .to_str()
        .filter(|_| first == "-c")?
        .strip_prefix("core.commentChar=")?
        .chars();
    value.next().filter(|_| value.next().is_none())
}

/// A comment character no line of `text` starts with, when a line starts
/// with `prefix`, the one Git would use. `None` when no line does, or
/// every character Bonsai could use starts one.
fn unused_in(text: &str, prefix: &str) -> Option<char> {
    if !text.lines().any(|line| line.starts_with(prefix)) {
        return None;
    }
    Some(unused_comment_char(text)).filter(|unused| prefix != unused.to_string())
}

/// Where a message's conflict list starts, and the comment prefix it was
/// written with: a `<prefix> Conflicts:` line followed to the end by
/// lines of `<prefix>`, a tab and a path. The prefix is `configured` or
/// one character, as Bonsai runs Git with.
fn conflict_list<'a>(message: &'a [u8], configured: &[u8]) -> Option<(usize, &'a [u8])> {
    let mut at = 0;
    let mut found: Option<(usize, &[u8], usize)> = None;
    for line in message.split_inclusive(|&b| b == b'\n') {
        let text = line.strip_suffix(b"\n").unwrap_or(line);
        let path = |prefix: &[u8]| {
            text.strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with(b"\t"))
        };
        match &mut found {
            Some((_, prefix, paths)) if path(prefix) => *paths += 1,
            _ => {
                found = text
                    .strip_suffix(CONFLICTS)
                    .filter(|prefix| *prefix == configured || prefix.len() == 1)
                    .map(|prefix| (at, prefix, 0));
            }
        }
        at += line.len();
    }
    found
        .filter(|(_, _, paths)| *paths > 0)
        .map(|(at, prefix, _)| (at, prefix))
}

impl Repository {
    fn rebase_dir(&self) -> PathBuf {
        self.git_dir().join("rebase-merge")
    }

    /// The messages of the commits in `revisions`, one after another.
    fn messages_of(&self, revisions: &[&str]) -> Option<String> {
        let git = self.git();
        let mut args = vec!["log", "--no-show-signature", "--format=%B"];
        args.extend(revisions);
        args.push("--");
        let output = git.run(&git.command(args).cwd(self.root())).ok()?;
        Some(output.stdout_lossy())
    }

    /// The comment character to start a rebase that replays `revisions`
    /// with, so none of their message lines read as comments. `None` when
    /// the configured one already starts none of them.
    pub(crate) fn rebase_comment_char(&self, revisions: &[&str]) -> Option<char> {
        unused_in(&self.messages_of(revisions)?, &self.comment_prefix())
    }

    /// Notes the comment character in `args`, if any, for the next steps
    /// of the rebase it left in progress. Git's own lines in the message it
    /// stopped with go back to the configured prefix, which the composer
    /// and a terminal know them by.
    pub(crate) fn remember_comment_char(&self, args: &[OsString]) {
        let Some(comment) = comment_char_in(args) else {
            return;
        };
        let rebasing = self.rebase_dir().is_dir();
        if rebasing {
            let _ = std::fs::write(self.rebase_dir().join(RECORD), comment.to_string());
        }
        let comment = comment.to_string();
        for path in self.stopped_messages() {
            self.show_with_configured_prefix(&path, &comment, rebasing);
        }
    }

    /// The files that hold the message Git stopped with. Newer versions of
    /// Git commit a rebase's from its own folder, conflict list and all.
    fn stopped_messages(&self) -> [PathBuf; 2] {
        [
            self.git_dir().join("MERGE_MSG"),
            self.rebase_dir().join("message"),
        ]
    }

    /// Writes Git's own lines in the message at `path`, which start with
    /// `comment`, with the configured prefix.
    fn show_with_configured_prefix(&self, path: &Path, comment: &str, rebasing: bool) {
        let Ok(message) = std::fs::read(path) else {
            return;
        };
        // No line of a message in the rebase starts with the character. The
        // next message of a cherry-pick may have one, so only its conflict
        // list, and the line that cuts it off, are Git's.
        let from = if rebasing {
            Some(0)
        } else {
            scissors_line(&message, comment.as_bytes()).or_else(|| {
                conflict_list(&message, comment.as_bytes())
                    .filter(|(_, with)| *with == comment.as_bytes())
                    .map(|(at, _)| at)
            })
        };
        let Some(from) = from else {
            return;
        };
        let prefix = self.comment_prefix();
        let mut shown = message[..from].to_vec();
        for line in message[from..].split_inclusive(|&b| b == b'\n') {
            if let Some(rest) = line.strip_prefix(comment.as_bytes()) {
                shown.extend_from_slice(prefix.as_bytes());
                shown.extend_from_slice(rest);
            } else {
                shown.extend_from_slice(line);
            }
        }
        if shown != message {
            let _ = std::fs::write(path, shown);
        }
    }

    /// Takes the conflict list Git appended out of the message it stopped
    /// with: written with one comment character, it wouldn't be stripped
    /// with another.
    fn drop_conflict_list(&self) -> Option<()> {
        for path in self.stopped_messages() {
            let Ok(message) = std::fs::read(&path) else {
                continue;
            };
            let prefix = self.comment_prefix();
            // With `commit.cleanup=scissors` the list follows a line that
            // cuts the message there.
            let cut = scissors_line(&message, prefix.as_bytes())
                .or_else(|| conflict_list(&message, prefix.as_bytes()).map(|(at, _)| at));
            if let Some(at) = cut {
                let mut kept = message[..at].trim_ascii_end().to_vec();
                kept.push(b'\n');
                std::fs::write(&path, kept).ok()?;
            }
        }
        Some(())
    }

    /// The comment character to continue or skip `operation` with.
    pub(crate) fn continue_comment_char(&self, operation: InProgress) -> Option<char> {
        match operation {
            InProgress::Rebase => self.paused_rebase_comment_char(),
            InProgress::CherryPick | InProgress::Revert => self.stopped_pick_comment_char(),
            _ => None,
        }
    }

    /// The comment character the paused rebase runs with: the one noted
    /// when Bonsai gave it one. A rebase started elsewhere gets one now
    /// if a message needs it and nothing it wrote so far depends on the
    /// configured one.
    fn paused_rebase_comment_char(&self) -> Option<char> {
        let dir = self.rebase_dir();
        if !dir.is_dir() {
            return None;
        }
        if let Ok(noted) = std::fs::read_to_string(dir.join(RECORD)) {
            let mut noted = noted.trim().chars();
            let comment = noted.next().filter(|_| noted.next().is_none())?;
            self.drop_conflict_list()?;
            return Some(comment);
        }
        let prefix = self.comment_prefix();
        let read = |name: &str| {
            std::fs::read(dir.join(name))
                .map_or_default(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        };
        // Comments in the todo list and a squash's message so far were
        // written with the configured one.
        if ["git-rebase-todo", "message-squash", "message-fixup"]
            .iter()
            .any(|name| read(name).lines().any(|line| line.starts_with(&prefix)))
        {
            return None;
        }
        let (onto, orig) = (read("onto"), read("orig-head"));
        let range = format!("{}..{}", onto.trim(), orig.trim());
        let mut messages = self.messages_of(&[&range])?;
        messages.push_str(&self.messages_of(&["-1", "HEAD"])?);
        messages.push('\n');
        messages.push_str(&read("message"));
        let comment = unused_in(&messages, &prefix)?;
        self.drop_conflict_list()?;
        std::fs::write(dir.join(RECORD), comment.to_string()).ok()?;
        Some(comment)
    }

    /// The comment character to commit a stopped cherry-pick or revert
    /// with. Git wrote the conflict list into the message with the
    /// comment character of that time, which wouldn't be stripped with
    /// another, so the list is taken out of the message here.
    fn stopped_pick_comment_char(&self) -> Option<char> {
        let path = self.git_dir().join("MERGE_MSG");
        let mut message = std::fs::read(&path).ok()?;
        let prefix = self.comment_prefix();
        // With `commit.cleanup=scissors` the conflict list follows a line
        // that cuts the message, which Git heeds only with an editor open.
        // Without one it strips comments as ever, so the cut is made here.
        let cut = scissors_line(&message, prefix.as_bytes());
        if let Some(at) = cut {
            message.truncate(at);
        }
        let list = conflict_list(&message, prefix.as_bytes());
        let body = &message[..list.map_or(message.len(), |(at, _)| at)];
        let comment = unused_in(&String::from_utf8_lossy(body), &prefix);
        let foreign = list.is_some_and(|(_, with)| with != prefix.as_bytes());
        if (list.is_some() || cut.is_some()) && (comment.is_some() || foreign) {
            let mut kept = body.trim_ascii_end().to_vec();
            kept.push(b'\n');
            std::fs::write(&path, kept).ok()?;
        }
        comment
    }
}

/// The line `commit.cleanup=scissors` cuts a message at, without its
/// comment character.
const SCISSORS: &[u8] = b" ------------------------ >8 ------------------------";

/// Where the line that cuts `message`, written with `prefix`, starts.
fn scissors_line(message: &[u8], prefix: &[u8]) -> Option<usize> {
    let scissors = [prefix, SCISSORS].concat();
    message
        .split_inclusive(|&b| b == b'\n')
        .scan(0, |at, line| {
            let start = *at;
            *at += line.len();
            Some((start, line))
        })
        .find(|(_, line)| line.trim_ascii_end() == scissors)
        .map(|(at, _)| at)
}

#[cfg(test)]
mod tests {
    use super::{comment_char_in, conflict_list, unused_in, with_comment_char};

    #[test]
    fn finds_a_character_only_when_a_line_needs_it() {
        assert_eq!(unused_in("Fix login\n\nSee #123\n", "#"), None);
        assert_eq!(unused_in("#123 Fix login\n", "#"), Some(';'));
        assert_eq!(unused_in("#123 Fix\n; and this\n", "#"), Some('!'));
        assert_eq!(unused_in("; a note\n", ";"), Some('#'));
    }

    #[test]
    fn reads_back_the_character_it_adds() {
        let args = with_comment_char(vec!["rebase".into(), "main".into()], Some(';'));
        assert_eq!(args.len(), 4);
        assert_eq!(comment_char_in(&args), Some(';'));
        assert_eq!(
            comment_char_in(&with_comment_char(args[2..].to_vec(), None)),
            None
        );
    }

    #[test]
    fn finds_the_conflict_list_git_appended() {
        let message =
            b"#123 Fix login\n\n# Background\ntext\n\n# Conflicts:\n#\tone.txt\n#\ttwo.txt\n";
        let (at, prefix) = conflict_list(message, b"#").unwrap();
        assert_eq!(&message[..at], b"#123 Fix login\n\n# Background\ntext\n\n");
        assert_eq!(prefix, b"#");
        assert_eq!(
            conflict_list(b"Fix\n\n; Conflicts:\n;\tone.txt\n", b"#").map(|found| found.1),
            Some(&b";"[..])
        );
        // The message's own lines, not Git's list.
        assert_eq!(
            conflict_list(b"# Conflicts:\n#\tone.txt\nmore text\n", b"#"),
            None
        );
        assert_eq!(conflict_list(b"Fix\n\n# Conflicts:\n", b"#"), None);
        assert_eq!(
            conflict_list(b"Fix\n\nKnown Conflicts:\nKnown\tones\n", b"#"),
            None
        );
    }
}
