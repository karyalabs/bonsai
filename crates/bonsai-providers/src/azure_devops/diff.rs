//! The lines a pull request changes in each file. Azure DevOps lists the
//! files an iteration changes with no hunks, and has no API that answers
//! with a diff's text: each entry names the file's blob before (at the
//! commit the branches share) and after (at the source branch's head), so
//! both are read and the hunks made here.
//!
//! The hunks' line numbers are the files' own, which is how a thread says
//! where it is: `rightFileStart`/`rightFileEnd` count lines of the file
//! after, `leftFileStart`/`leftFileEnd` of the file before.

use std::{
    collections::HashMap,
    fmt::Write as _,
    sync::Mutex,
    time::{Duration, Instant},
};

use futures::StreamExt as _;

use super::{AzureDevOps, VERSION};
use crate::{HttpClient, Request, Result};

/// A file larger than this on either side shows without its lines.
const MAX_BLOB: usize = 1024 * 1024;
/// How many files' blobs are read at once.
const AT_ONCE: usize = 6;
/// How long a file's hunks may take to work out before a rougher diff of
/// it (still a true one) is settled for.
const DIFF_TIME: Duration = Duration::from_millis(750);
/// How many bytes of hunks are remembered at most.
const REMEMBERED: usize = 24 * 1024 * 1024;

/// The blobs of one changed file: before and after, by object id. `None`
/// for the side a file isn't on (added, or deleted).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Sides {
    pub(super) old: Option<String>,
    pub(super) new: Option<String>,
}

/// A file's hunks, and how many lines they add and take away.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Hunks {
    /// As `git diff` writes them, without the file's header.
    pub(super) text: String,
    pub(super) additions: u32,
    pub(super) deletions: u32,
}

/// What is known of a file's lines.
#[derive(Clone)]
enum Lines {
    Hunks(Hunks),
    /// None to show: binary, too large, or nothing differs.
    Unshown,
}

impl Lines {
    fn into_hunks(self) -> Option<Hunks> {
        match self {
            Self::Hunks(hunks) => Some(hunks),
            Self::Unshown => None,
        }
    }
}

/// Hunks already made, by server and the two blobs they are between. A
/// blob's id is its content's hash, so these never go stale; a provider
/// lives for one read, and the files are read again on every refresh.
#[derive(Default)]
struct Remembered {
    hunks: HashMap<(String, Sides), Lines>,
    bytes: usize,
}

static HUNKS: Mutex<Option<Remembered>> = Mutex::new(None);

fn remembered(key: &(String, Sides)) -> Option<Lines> {
    HUNKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()?
        .hunks
        .get(key)
        .cloned()
}

fn remember(key: (String, Sides), hunks: Option<&Hunks>) {
    let mut all = HUNKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let all = all.get_or_insert_with(Remembered::default);
    let size = hunks.map_or(0, |hunks| hunks.text.len()) + 128;
    let hunks = hunks.map_or(Lines::Unshown, |hunks| Lines::Hunks(hunks.clone()));
    if all.bytes + size > REMEMBERED {
        all.hunks.clear();
        all.bytes = 0;
    }
    if all.hunks.insert(key, hunks).is_none() {
        all.bytes += size;
    }
}

/// Whether `bytes` are a binary file's, as git tells: a NUL early on.
fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8000).any(|byte| *byte == 0)
}

/// A file's lines as git counts them: each ends at its `\n`, which it
/// keeps, and only the last can be without one. A `\r` alone ends none.
fn lines(bytes: &[u8]) -> Vec<&[u8]> {
    bytes.split_inclusive(|byte| *byte == b'\n').collect()
}

/// The unified diff's hunks between two versions of a file, three lines
/// of context around each change, as `git diff` writes them. `None` when
/// either is binary or too large, or nothing differs.
///
/// The lines are told apart by their bytes, so two that differ only in
/// bytes that aren't UTF-8 still show as changed; such bytes are written
/// as U+FFFD.
pub(super) fn hunks(old: &[u8], new: &[u8]) -> Option<Hunks> {
    if old.len() > MAX_BLOB || new.len() > MAX_BLOB || is_binary(old) || is_binary(new) {
        return None;
    }
    let (old, new) = (lines(old), lines(new));
    let ops = similar::capture_diff_slices_deadline(
        similar::Algorithm::Myers,
        &old,
        &new,
        Some(Instant::now() + DIFF_TIME),
    );
    let mut made = Hunks {
        text: String::new(),
        additions: 0,
        deletions: 0,
    };
    let text = &mut made.text;
    for hunk in similar::group_diff_ops(ops, 3) {
        let (Some(first), Some(last)) = (hunk.first(), hunk.last()) else {
            continue;
        };
        // Always with both counts, also for one line: `@@ -1,1 +1,1 @@`.
        let range = |start: usize, end: usize| {
            let count = end - start;
            // An empty side names the line before it, as git does.
            format!("{},{count}", if count == 0 { start } else { start + 1 })
        };
        let old_range = range(first.old_range().start, last.old_range().end);
        let new_range = range(first.new_range().start, last.new_range().end);
        if !text.is_empty() {
            text.push('\n');
        }
        let _ = write!(text, "@@ -{old_range} +{new_range} @@");
        for change in hunk.iter().flat_map(|op| op.iter_changes(&old, &new)) {
            text.push('\n');
            text.push(match change.tag() {
                similar::ChangeTag::Equal => ' ',
                similar::ChangeTag::Delete => {
                    made.deletions += 1;
                    '-'
                }
                similar::ChangeTag::Insert => {
                    made.additions += 1;
                    '+'
                }
            });
            let line: &[u8] = change.value();
            if let Some(line) = line.strip_suffix(b"\n") {
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                text.push_str(&String::from_utf8_lossy(line));
            } else {
                // Only a side's last line has no newline to end it.
                text.push_str(&String::from_utf8_lossy(line));
                text.push_str("\n\\ No newline at end of file");
            }
        }
    }
    (!made.text.is_empty()).then_some(made)
}

/// What asking for a blob came to.
enum Blob {
    Bytes(Vec<u8>),
    /// Longer than is shown. A blob's id is its content's hash, so it
    /// always will be.
    TooLarge,
    /// The server has none to give, or won't give it to this account:
    /// which may change, with the account's rights.
    Unread,
}

impl<C: HttpClient> AzureDevOps<C> {
    /// A blob's bytes, when the server gives them and they are few enough
    /// to show: the file otherwise shows without its lines. A server that
    /// didn't answer fails the read.
    async fn blob(&self, token: &str, full_name: &str, id: &str) -> Result<Blob> {
        let url = format!(
            "{}/blobs/{}?$format=octetStream&{VERSION}",
            self.repo_api(full_name)?,
            crate::percent_encode(id)
        );
        // The client stops reading a larger one, so a huge file is never
        // held in memory. And none is kept to ask about again: what is
        // made of a blob is remembered here, and its megabyte would push
        // the images comments show out of the client's cache.
        let request = Request::get(url)
            .at_most(MAX_BLOB as u64)
            .header("Cache-Control", "no-store");
        match self.send(request, token, "application/octet-stream").await {
            Ok(response) if response.body.len() > MAX_BLOB => Ok(Blob::TooLarge),
            Ok(response) => Ok(Blob::Bytes(response.body)),
            Err(error) if error.is_too_large() => Ok(Blob::TooLarge),
            Err(error) if error.is_no_answer() => Err(error),
            Err(_) => Ok(Blob::Unread),
        }
    }

    /// The hunks of each of `files`, in their order: see [`hunks`]. The
    /// first read that isn't answered ends the others, so a server that
    /// is down or limiting requests isn't asked for every blob: the
    /// files before it keep their hunks, the ones from it on have none,
    /// and why comes with them. A sign-in that's refused fails the read,
    /// and so does a first file's that isn't answered: nothing was read
    /// to show.
    pub(super) async fn file_hunks(
        &self,
        token: &str,
        full_name: &str,
        files: Vec<Sides>,
    ) -> Result<(Vec<Option<Hunks>>, Option<String>)> {
        let base = &self.instance.base;
        let reads = files.into_iter().map(|sides| async move {
            // The same blob on both sides: a rename alone.
            if sides.old == sides.new {
                return Ok(None);
            }
            let key = (base.clone(), sides);
            if let Some(known) = remembered(&key) {
                return Ok(known.into_hunks());
            }
            let side = |id: Option<String>| async move {
                match id {
                    Some(id) => self.blob(token, full_name, &id).await,
                    None => Ok(Blob::Bytes(Vec::new())),
                }
            };
            let sides = key.1.clone();
            let made = match futures::try_join!(side(sides.old), side(sides.new))? {
                (Blob::Bytes(old), Blob::Bytes(new)) => hunks(&old, &new),
                // Never to be shown, whatever the other side is.
                (Blob::TooLarge, _) | (_, Blob::TooLarge) => None,
                // Not remembered: it may be given another time.
                (Blob::Unread, _) | (_, Blob::Unread) => return Ok(None),
            };
            remember(key, made.as_ref());
            Ok(made)
        });
        let count = reads.len();
        let mut reads = std::pin::pin!(futures::stream::iter(reads).buffered(AT_ONCE));
        let mut made = Vec::with_capacity(count);
        while let Some(read) = reads.next().await {
            match read {
                Ok(hunks) => made.push(hunks),
                Err(error) => {
                    let why = crate::http::later_page_unread(error, !made.is_empty())?;
                    made.resize(count, None);
                    return Ok((made, Some(why)));
                }
            }
        }
        Ok((made, None))
    }
}

#[cfg(test)]
mod tests {
    /// The hunks' text alone.
    fn hunks(old: &[u8], new: &[u8]) -> Option<String> {
        super::hunks(old, new).map(|hunks| hunks.text)
    }

    #[test]
    fn makes_hunks_as_git_writes_them() {
        assert_eq!(
            hunks(b"one\ntwo\nthree\n", b"one\n2\nthree\n").as_deref(),
            Some("@@ -1,3 +1,3 @@\n one\n-two\n+2\n three")
        );
        // An added file, and a deleted one.
        assert_eq!(
            hunks(b"", b"a\nb\n").as_deref(),
            Some("@@ -0,0 +1,2 @@\n+a\n+b")
        );
        assert_eq!(hunks(b"a\n", b"").as_deref(), Some("@@ -1,1 +0,0 @@\n-a"));
        // Nothing to show.
        assert_eq!(hunks(b"same\n", b"same\n"), None);
        assert_eq!(hunks(b"", b""), None);
        assert_eq!(hunks(b"a\0b", b"text\n"), None);
    }

    #[test]
    fn keeps_three_lines_around_a_change_and_splits_far_ones() {
        let lines: Vec<String> = (1..=30).map(|n| format!("l{n}\n")).collect();
        let old = lines.concat();
        let new = old.replace("l5\n", "five\n").replace("l25\n", "");
        assert_eq!(
            hunks(old.as_bytes(), new.as_bytes()).as_deref(),
            Some(
                "@@ -2,7 +2,7 @@\n l2\n l3\n l4\n-l5\n+five\n l6\n l7\n l8\n@@ -22,7 +22,6 @@\n l22\n l23\n l24\n-l25\n l26\n l27\n l28"
            )
        );
    }

    #[test]
    fn says_when_a_file_ends_without_a_newline() {
        assert_eq!(
            hunks(b"a\nb", b"a\nc\n").as_deref(),
            Some("@@ -1,2 +1,2 @@\n a\n-b\n\\ No newline at end of file\n+c")
        );
        // On both sides, and on the new one alone.
        assert_eq!(
            hunks(b"a\nb", b"a\nc").as_deref(),
            Some(
                "@@ -1,2 +1,2 @@\n a\n-b\n\\ No newline at end of file\n+c\n\\ No newline at end of file"
            )
        );
        assert_eq!(
            hunks(b"a\nb\n", b"a\nb").as_deref(),
            Some("@@ -1,2 +1,2 @@\n a\n-b\n+b\n\\ No newline at end of file")
        );
        // A last line that didn't change says so once.
        assert_eq!(
            hunks(b"a\nb", b"c\nb").as_deref(),
            Some("@@ -1,2 +1,2 @@\n-a\n+c\n b\n\\ No newline at end of file")
        );
        // Windows line ends don't show as a stray character.
        assert_eq!(
            hunks(b"a\r\nb\r\n", b"a\r\nc\r\n").as_deref(),
            Some("@@ -1,2 +1,2 @@\n a\n-b\n+c")
        );
    }

    /// Git ends a line at `\n` alone, and a thread says where it is by
    /// the file's lines as git counts them. Before, a `\r` alone ended a
    /// line too: every line after it was numbered one too high, and the
    /// line before it was said to have no newline in the middle of a file.
    #[test]
    fn a_carriage_return_alone_ends_no_line() {
        assert_eq!(
            hunks(b"a\rb\nc\n", b"a\rb\nd\n").as_deref(),
            Some("@@ -1,2 +1,2 @@\n a\rb\n-c\n+d")
        );
        // One taken out changes the one line it was in.
        assert_eq!(
            hunks(b"a\rb\nc\n", b"ab\nc\n").as_deref(),
            Some("@@ -1,2 +1,2 @@\n-a\rb\n+ab\n c")
        );
        // A file of old Mac line ends is one line, with no newline.
        assert_eq!(
            hunks(b"a\rb\r", b"a\rc\r").as_deref(),
            Some(
                "@@ -1,1 +1,1 @@\n-a\rb\r\n\\ No newline at end of file\n+a\rc\r\n\\ No newline at end of file"
            )
        );
    }

    /// Windows line ends made Unix ones change every line, though each
    /// reads the same.
    #[test]
    fn a_line_whose_ending_changed_shows_as_changed() {
        let made = super::hunks(b"a\r\nb\r\n", b"a\nb\n").expect("the lines differ");
        assert_eq!(made.text, "@@ -1,2 +1,2 @@\n-a\n-b\n+a\n+b");
        assert_eq!((made.additions, made.deletions), (2, 2));
        // One line of the two.
        assert_eq!(
            hunks(b"a\r\nb\r\n", b"a\r\nb\n").as_deref(),
            Some("@@ -1,2 +1,2 @@\n a\n-b\n+b")
        );
    }

    /// Lines are told apart by their bytes. Before, they were by their
    /// text with U+FFFD for what isn't UTF-8, so a Latin-1 `é` made `è`
    /// was no change at all.
    #[test]
    fn lines_that_are_not_utf8_still_differ() {
        assert_eq!(
            hunks(b"caf\xe9\nx\n", b"caf\xe8\nx\n").as_deref(),
            Some("@@ -1,2 +1,2 @@\n-caf\u{fffd}\n+caf\u{fffd}\n x")
        );
        // The same bytes are no change, and UTF-8 reads as it is.
        assert_eq!(hunks(b"caf\xe9\n", b"caf\xe9\n"), None);
        assert_eq!(
            hunks("café\n".as_bytes(), "cafè\n".as_bytes()).as_deref(),
            Some("@@ -1,1 +1,1 @@\n-café\n+cafè")
        );
    }

    /// The lines are counted as they are made: the hunks have no file
    /// header, so a line that starts `--` or `++` is a line.
    #[test]
    fn counts_lines_that_start_like_a_file_header() {
        let made = super::hunks(b"-- note\nkeep\n", b"++ more\n++i;\nkeep\n").expect("differ");
        assert_eq!(
            made.text,
            "@@ -1,2 +1,3 @@\n--- note\n+++ more\n+++i;\n keep"
        );
        assert_eq!((made.additions, made.deletions), (2, 1));
    }
}
