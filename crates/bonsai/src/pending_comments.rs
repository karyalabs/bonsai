//! Comments written but not sent yet, kept on this Mac so quitting or
//! closing a tab doesn't lose them: the comment being written on a pull
//! request or issue, and the line comments held back to send with a
//! review. They're kept beside the accounts file, by account, repository
//! and item, as `{"github.com/ada ada/engine pull#7": {...}}`, and go once
//! they're sent or discarded.
//!
//! Every change reads the file, changes one item and writes it back at
//! once, on the main thread, so the app's tabs and windows don't undo each
//! other's.

use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use bonsai_providers::DraftComment;
use serde::{Deserialize, Serialize};

/// The most items kept; the ones written longest ago go first.
const MOST_ITEMS: usize = 200;

/// The longest comment kept, in bytes. A longer one stays only while the
/// view is open.
const LONGEST_TEXT: usize = 64 * 1024;

/// The largest the file grows; the items written longest ago go first.
const LARGEST_FILE: usize = 1024 * 1024;

/// A line comment held back for a review, with the pull request's head
/// commit when it was written: once the head moves, the line it names may
/// hold something else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldComment {
    #[serde(flatten)]
    pub draft: DraftComment,
    #[serde(default)]
    pub head: Option<String>,
    /// The file's viewed mark when it was written (its path and a hash
    /// of its diff): while the file's diff is the same, a new head
    /// commit leaves the comment's line where it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    /// The line of the diff it is on, as the diff has it (with its `+`,
    /// `-` or space): in a diff that changed, the comment follows that
    /// line to where it is now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// What was around that line when it was written, to tell it from
    /// another line that reads the same once the diff has changed. One
    /// kept before this was has none, and follows no line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<LineContext>,
    /// Whether it was put on its line by following the line through a
    /// push, with what is around the line no longer all as it was: it
    /// isn't sent until its line is confirmed, or it is moved by hand.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub moved: bool,
    /// What tells it from every other held comment, whatever becomes of
    /// its line, its commit or its words: the one sent is the one taken
    /// out of the review, and the one picked is the one moved. One kept
    /// before comments had one is given one as it is read.
    #[serde(default = "new_id")]
    pub id: u64,
}

/// What is around a line of a diff: the lines of its hunk just above and
/// below it, as the diff has them (each with its `+`, `-` or space).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineContext {
    /// The lines above, nearest first: at most [`CONTEXT_LINES`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub above: Vec<String>,
    /// The lines below, nearest first: at most [`CONTEXT_LINES`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub below: Vec<String>,
    /// Whether no other line of the file's diff read the same then.
    #[serde(default)]
    pub unique: bool,
}

/// How many lines above and below a held comment's line are kept with it.
pub const CONTEXT_LINES: usize = 2;

/// A number no other held comment has: from the time, this process and
/// how many were made in it.
#[must_use]
pub fn new_id() -> u64 {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let mut hasher = DefaultHasher::new();
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos())
        .hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    MADE.fetch_add(1, Ordering::Relaxed).hash(&mut hasher);
    // Kept in a JSON file other tools may read: within what a double
    // holds exactly.
    hasher.finish() >> 11
}

impl HeldComment {
    /// `draft`, written on head commit `head`, tied to no line's text
    /// yet.
    #[must_use]
    pub fn new(draft: DraftComment, head: Option<String>) -> Self {
        Self {
            draft,
            head,
            mark: None,
            line: None,
            context: None,
            moved: false,
            id: new_id(),
        }
    }

    /// Whether it was written on another commit than `head`, the pull
    /// request's head now. One whose commit isn't known is taken as
    /// current.
    #[must_use]
    pub fn is_stale(&self, head: Option<&str>) -> bool {
        matches!((self.head.as_deref(), head), (Some(was), Some(now)) if was != now)
    }
}

/// What's unsent on one item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unsent {
    /// The comment being written.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    /// Line comments held back for a review.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drafts: Vec<HeldComment>,
    /// When it was last written, in seconds since 1970: the ones written
    /// longest ago are forgotten first.
    #[serde(default)]
    pub saved: u64,
}

impl Unsent {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.comment.trim().is_empty() && self.drafts.is_empty()
    }

    /// Whether it is small enough to keep.
    fn fits(&self) -> bool {
        self.comment.len() <= LONGEST_TEXT
            && self
                .drafts
                .iter()
                .all(|d| d.draft.body.len() <= LONGEST_TEXT)
    }
}

/// The file beside `accounts_path`.
#[must_use]
pub fn path(accounts_path: &Path) -> PathBuf {
    accounts_path.with_file_name("unsent-comments.json")
}

/// The items of one account's repository, such as
/// `github.com/ada ada/engine pull`: hosts don't tell case apart in names.
#[must_use]
pub fn scope(host: &str, username: &str, repository: &str, pulls: bool) -> String {
    let kind = if pulls { "pull" } else { "issue" };
    format!("{host}/{username} {repository} {kind}").to_lowercase()
}

fn key(scope: &str, number: u64) -> String {
    format!("{scope}#{number}")
}

fn read(path: &Path) -> BTreeMap<String, Unsent> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// What's unsent on every item of `scope`, by number.
#[must_use]
pub fn load(path: &Path, scope: &str) -> BTreeMap<u64, Unsent> {
    let prefix = format!("{scope}#");
    read(path)
        .into_iter()
        .filter_map(|(key, unsent)| {
            let number = key.strip_prefix(&prefix)?.parse().ok()?;
            Some((number, unsent))
        })
        .collect()
}

/// Keeps what's unsent on item `number` of `scope`, or forgets it when
/// there is none or it's too large to keep.
pub fn save(path: &Path, scope: &str, number: u64, unsent: &Unsent) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    save_at(path, scope, number, unsent, now);
}

fn save_at(path: &Path, scope: &str, number: u64, unsent: &Unsent, now: u64) {
    let mut all = read(path);
    let key = key(scope, number);
    let had = all.contains_key(&key);
    if unsent.is_empty() || !unsent.fits() {
        if !had {
            return;
        }
        all.remove(&key);
    } else {
        let mut kept = unsent.clone();
        kept.saved = now;
        all.insert(key, kept);
    }
    while all.len() > MOST_ITEMS {
        forget_oldest(&mut all);
    }
    let json = loop {
        let Ok(json) = serde_json::to_vec_pretty(&all) else {
            return;
        };
        if json.len() <= LARGEST_FILE || all.is_empty() {
            break json;
        }
        forget_oldest(&mut all);
    };
    write(path, &json);
}

fn forget_oldest(all: &mut BTreeMap<String, Unsent>) {
    if let Some(oldest) = all
        .iter()
        .min_by_key(|(_, unsent)| unsent.saved)
        .map(|(key, _)| key.clone())
    {
        all.remove(&oldest);
    }
}

/// Writes beside the file and renames over it, so a crash or another
/// Bonsai reading meanwhile never sees half of it. It holds what someone
/// wrote about private code, so only this user can read it.
fn write(path: &Path, json: &[u8]) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let written = (|| -> std::io::Result<()> {
        use std::io::Write as _;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&temp)?;
        file.write_all(json)?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
}

#[cfg(test)]
mod tests {
    use bonsai_providers::{DraftComment, LineTarget};

    use super::{
        HeldComment, LARGEST_FILE, LONGEST_TEXT, LineContext, MOST_ITEMS, Unsent, load, path, save,
        save_at, scope,
    };

    /// One kept before a comment's file mark and line were kept with it
    /// has neither, and still loads: as one without them is written.
    #[test]
    fn loads_a_held_comment_kept_without_its_mark_and_line() {
        let held = draft("Name this", Some("abc7"));
        let written = serde_json::to_string(&held).unwrap();
        assert!(
            !written.contains("\"mark\"") && !written.contains("\"line\""),
            "{written}"
        );
        assert_eq!(serde_json::from_str::<HeldComment>(&written).unwrap(), held);
        // With them, they are kept.
        let anchored = HeldComment {
            mark: Some("src/sync.rs\u{0}00ff".into()),
            line: Some("+let x = 1;".into()),
            context: Some(LineContext {
                above: vec![" fn a() {".into()],
                below: Vec::new(),
                unique: true,
            }),
            moved: true,
            ..held
        };
        let written = serde_json::to_string(&anchored).unwrap();
        assert_eq!(
            serde_json::from_str::<HeldComment>(&written).unwrap(),
            anchored
        );
    }

    /// One kept before held comments had an id is given one as it is
    /// read, its own; one kept with an id keeps it.
    #[test]
    fn a_held_comment_kept_without_an_id_is_given_one() {
        let old = r#"{"target":{"path":"src/sync.rs","old_path":null,"old_line":null,"new_line":3,"start":null},"body":"Name this","head":"abc7"}"#;
        let (a, b): (HeldComment, HeldComment) = (
            serde_json::from_str(old).unwrap(),
            serde_json::from_str(old).unwrap(),
        );
        assert_ne!(a.id, b.id);
        assert!(!a.moved && a.context.is_none());
        let written = serde_json::to_string(&a).unwrap();
        assert_eq!(serde_json::from_str::<HeldComment>(&written).unwrap(), a);
        assert!(a.id < 1 << 53);
    }

    fn draft(body: &str, head: Option<&str>) -> HeldComment {
        HeldComment::new(
            DraftComment {
                target: LineTarget {
                    path: "src/sync.rs".into(),
                    old_path: None,
                    old_line: None,
                    new_line: Some(3),
                    start: None,
                },
                body: body.into(),
            },
            head.map(Into::into),
        )
    }

    #[test]
    fn keeps_each_items_comments_by_account_and_repository() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(&dir.path().join("accounts.json"));
        let ada = scope("github.com", "ada", "Ada/Engine", true);
        let unsent = Unsent {
            comment: "Half a thought".into(),
            drafts: vec![draft("Name this", Some("abc7"))],
            saved: 0,
        };
        save(&file, &ada, 7, &unsent);
        let loaded = load(&file, &scope("github.com", "ada", "ada/engine", true));
        assert_eq!(loaded[&7].comment, "Half a thought");
        assert_eq!(loaded[&7].drafts, unsent.drafts);
        assert!(load(&file, &scope("github.com", "grace", "ada/engine", true)).is_empty());
        assert!(load(&file, &scope("github.com", "ada", "ada/engine", false)).is_empty());
        // Sent: it goes, and so does the file's entry.
        save(&file, &ada, 7, &Unsent::default());
        assert!(load(&file, &ada).is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["unsent-comments.json".to_owned()]);
    }

    #[test]
    fn a_draft_is_stale_once_the_head_moves() {
        assert!(!draft("a", Some("abc")).is_stale(Some("abc")));
        assert!(draft("a", Some("abc")).is_stale(Some("def")));
        assert!(!draft("a", None).is_stale(Some("def")));
        assert!(!draft("a", Some("abc")).is_stale(None));
    }

    #[test]
    fn forgets_the_oldest_and_keeps_no_huge_comment() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(&dir.path().join("accounts.json"));
        let s = scope("github.com", "ada", "ada/engine", true);
        let note = |text: &str| Unsent {
            comment: text.into(),
            ..Unsent::default()
        };
        for n in 0..=MOST_ITEMS as u64 {
            save_at(&file, &s, n, &note("x"), n + 1);
        }
        let loaded = load(&file, &s);
        assert_eq!(loaded.len(), MOST_ITEMS);
        assert!(!loaded.contains_key(&0), "the oldest goes first");
        save_at(
            &file,
            &s,
            9_000,
            &note(&"y".repeat(LONGEST_TEXT + 1)),
            9_000,
        );
        assert!(!load(&file, &s).contains_key(&9_000));
        assert!(std::fs::metadata(&file).unwrap().len() <= LARGEST_FILE as u64);
    }

    #[test]
    fn starts_over_from_a_file_it_cannot_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(&dir.path().join("accounts.json"));
        std::fs::write(&file, b"{\"a\": [1, 2").unwrap();
        let s = scope("github.com", "ada", "ada/engine", true);
        assert!(load(&file, &s).is_empty());
        save(
            &file,
            &s,
            7,
            &Unsent {
                comment: "Hi".into(),
                ..Unsent::default()
            },
        );
        assert_eq!(load(&file, &s)[&7].comment, "Hi");
    }
}
