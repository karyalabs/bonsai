//! The lines a pull request changes in each file. Azure DevOps lists the
//! files an iteration changes with no hunks, and has no API that answers
//! with a diff's text: each entry names the file's blob before (at the
//! commit the branches share) and after (at the source branch's head), so
//! both are read and the hunks made here.
//!
//! The hunks' line numbers are the files' own, which is how a thread says
//! where it is: `rightFileStart`/`rightFileEnd` count lines of the file
//! after, `leftFileStart`/`leftFileEnd` of the file before.

use std::{collections::HashMap, fmt::Write as _, sync::Mutex, time::Duration};

use futures::StreamExt as _;

use super::{AzureDevOps, VERSION};
use crate::{Error, HttpClient, Request, Result};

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

/// What is known of a file's lines.
#[derive(Clone)]
enum Lines {
    Hunks(String),
    /// None to show: binary, too large, or nothing differs.
    Unshown,
}

impl Lines {
    fn into_hunks(self) -> Option<String> {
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

fn remember(key: (String, Sides), hunks: Option<&str>) {
    let mut all = HUNKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let all = all.get_or_insert_with(Remembered::default);
    let size = hunks.map_or(0, str::len) + 128;
    let hunks = hunks.map_or(Lines::Unshown, |hunks| Lines::Hunks(hunks.to_owned()));
    if all.bytes + size > REMEMBERED {
        all.hunks.clear();
        all.bytes = 0;
    }
    if all.hunks.insert(key, hunks).is_none() {
        all.bytes += size;
    }
}

/// Whether `error` is the client giving up on an answer longer than was
/// asked for ([`Request::at_most`]): in its own words, or curl's for an
/// answer whose headers say how long it is.
fn too_large(error: &Error) -> bool {
    matches!(error, Error::Network { message, .. } if {
        let message = message.to_ascii_lowercase();
        message.contains("too large") || message.contains("file size")
    })
}

/// Whether `bytes` are a binary file's, as git tells: a NUL early on.
fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8000).any(|byte| *byte == 0)
}

/// The unified diff's hunks between two versions of a file, three lines
/// of context around each change, as `git diff` writes them. `None` when
/// either is binary or too large, or nothing differs.
pub(super) fn hunks(old: &[u8], new: &[u8]) -> Option<String> {
    if old.len() > MAX_BLOB || new.len() > MAX_BLOB || is_binary(old) || is_binary(new) {
        return None;
    }
    let old = String::from_utf8_lossy(old);
    let new = String::from_utf8_lossy(new);
    let diff = similar::TextDiff::configure()
        .timeout(DIFF_TIME)
        .diff_lines(old.as_ref(), new.as_ref());
    let mut text = String::new();
    for hunk in diff.unified_diff().context_radius(3).iter_hunks() {
        // Always with both counts, also for one line: `@@ -1,1 +1,1 @@`.
        let ops = hunk.ops();
        let (Some(first), Some(last)) = (ops.first(), ops.last()) else {
            continue;
        };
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
        for change in hunk.iter_changes() {
            text.push('\n');
            text.push(match change.tag() {
                similar::ChangeTag::Equal => ' ',
                similar::ChangeTag::Delete => '-',
                similar::ChangeTag::Insert => '+',
            });
            let line = change.value();
            if let Some(line) = line.strip_suffix('\n') {
                text.push_str(line.strip_suffix('\r').unwrap_or(line));
            } else {
                text.push_str(line);
                text.push_str("\n\\ No newline at end of file");
            }
        }
    }
    (!text.is_empty()).then_some(text)
}

impl<C: HttpClient> AzureDevOps<C> {
    /// A blob's bytes. `None` when the server has no such blob to give,
    /// won't give it, or it is larger than is shown: the file then shows
    /// without its lines. A server that didn't answer fails the read.
    async fn blob(&self, token: &str, full_name: &str, id: &str) -> Result<Option<Vec<u8>>> {
        let url = format!(
            "{}/blobs/{}?$format=octetStream&{VERSION}",
            self.repo_api(full_name)?,
            crate::percent_encode(id)
        );
        // The client stops reading a larger one, so a huge file is never
        // held in memory.
        let request = Request::get(url).at_most(MAX_BLOB as u64);
        match self.send(request, token, "application/octet-stream").await {
            Ok(response) => Ok(Some(response.body)),
            Err(error) if too_large(&error) => Ok(None),
            Err(error) if error.is_no_answer() => Err(error),
            Err(_) => Ok(None),
        }
    }

    /// The hunks of each of `files`, in their order: see [`hunks`].
    pub(super) async fn file_hunks(
        &self,
        token: &str,
        full_name: &str,
        files: Vec<Sides>,
    ) -> Result<Vec<Option<String>>> {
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
                    None => Ok(Some(Vec::new())),
                }
            };
            let sides = key.1.clone();
            let (old, new) = futures::join!(side(sides.old), side(sides.new));
            let (Some(old), Some(new)) = (old?, new?) else {
                return Ok(None);
            };
            let made = hunks(&old, &new);
            remember(key, made.as_deref());
            Ok(made)
        });
        futures::stream::iter(reads)
            .buffered(AT_ONCE)
            .collect::<Vec<Result<Option<String>>>>()
            .await
            .into_iter()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::hunks;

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
        // Windows line ends don't show as a stray character.
        assert_eq!(
            hunks(b"a\r\nb\r\n", b"a\r\nc\r\n").as_deref(),
            Some("@@ -1,2 +1,2 @@\n a\n-b\n+c")
        );
    }
}
