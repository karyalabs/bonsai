//! How far a review of a pull request has got: which changed files are
//! marked viewed, and the commit your last review was of.
//!
//! On GitHub the viewed marks are GitHub's own (the "Viewed" box on its
//! Files tab), read when the files load and sent as they change. Elsewhere
//! Bonsai keeps them on this Mac, beside the accounts file, with a hash of
//! each file's diff so a file that changes after it was viewed reads as not
//! viewed again, as on GitHub.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
};

use bonsai_providers::{ChangedFile, FileViews};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled, div, prelude::FluentBuilder as _, px,
};

use crate::{
    hosted::HostedView,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        theme::UiTheme,
    },
};

/// Files marked viewed in pull requests on hosts that don't keep them,
/// stored as `{"owner/name#7": ["path\u0000hash", …]}`.
#[derive(Debug, Default)]
struct LocalViews {
    path: PathBuf,
    marks: BTreeMap<String, BTreeSet<String>>,
}

impl LocalViews {
    fn load(path: PathBuf) -> Self {
        let marks = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { path, marks }
    }

    /// The file and its diff, so a changed diff reads as not viewed.
    /// Saved marks must keep matching, so this must not change.
    fn mark(file: &ChangedFile) -> String {
        // FNV-1a: stable across runs and builds, unlike std's hasher.
        let fnv = |bytes: &[u8]| {
            bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
            })
        };
        let hash = match &file.patch {
            Some(patch) => fnv(patch.as_bytes()),
            None => fnv(format!("{}+{}-{}", file.path, file.additions, file.deletions).as_bytes()),
        };
        format!("{}\u{0}{hash:016x}", file.path)
    }

    fn prefix(path: &str) -> String {
        format!("{path}\u{0}")
    }

    fn contains(&self, key: &str, mark: &str) -> bool {
        self.marks
            .get(key)
            .is_some_and(|marks| marks.contains(mark))
    }

    /// Marked viewed at an older diff than `mark`, the file's current one.
    fn changed_since(&self, key: &str, path: &str, mark: &str) -> bool {
        let Some(marks) = self.marks.get(key) else {
            return false;
        };
        let prefix = Self::prefix(path);
        !marks.contains(mark) && marks.iter().any(|mark| mark.starts_with(&prefix))
    }

    fn set(&mut self, key: &str, file: &ChangedFile, viewed: bool) {
        let marks = self.marks.entry(key.to_owned()).or_default();
        // Older marks for the same path are stale either way.
        let prefix = Self::prefix(&file.path);
        marks.retain(|mark| !mark.starts_with(&prefix));
        if viewed {
            marks.insert(Self::mark(file));
        }
        if marks.is_empty() {
            self.marks.remove(key);
        }
        if let Ok(json) = serde_json::to_vec(&self.marks) {
            let _ = std::fs::write(&self.path, json);
        }
    }
}

impl LocalViews {
    /// What a file's viewed time is kept under, beside the marks: no
    /// mark starts so, and a build from before the times leaves it be.
    fn time_prefix(path: &str) -> String {
        format!("\u{1}{path}\u{0}")
    }

    /// When the file at `path` was marked viewed here, in seconds since
    /// 1970: not known for one marked on the host's website.
    fn viewed_at(&self, key: &str, path: &str) -> Option<u64> {
        let prefix = Self::time_prefix(path);
        self.marks
            .get(key)?
            .iter()
            .find_map(|mark| mark.strip_prefix(&prefix)?.parse().ok())
    }

    fn set_viewed_at(&mut self, key: &str, path: &str, at: Option<u64>) {
        let prefix = Self::time_prefix(path);
        let had = self.viewed_at(key, path);
        if had == at {
            return;
        }
        let marks = self.marks.entry(key.to_owned()).or_default();
        marks.retain(|mark| !mark.starts_with(&prefix));
        if let Some(at) = at {
            marks.insert(format!("{prefix}{at}"));
        }
        if marks.is_empty() {
            self.marks.remove(key);
        }
        if let Ok(json) = serde_json::to_vec(&self.marks) {
            let _ = std::fs::write(&self.path, json);
        }
    }
}

/// One pull request's viewed files as the host keeps them, with the marks
/// sent from here since.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct HostViews {
    pull_id: String,
    viewed: BTreeSet<String>,
    changed: BTreeSet<String>,
}

/// What [`ReviewProgress::set`] leaves to do on the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostMark {
    pub pull_id: String,
    pub path: String,
    pub viewed: bool,
}

/// Viewed files and last-review commits for one repository's pull requests.
#[derive(Debug, Default)]
pub struct ReviewProgress {
    local: LocalViews,
    /// Pull requests whose viewed files the host keeps, by number.
    host: HashMap<u64, HostViews>,
    /// The commit your newest review of each pull request was of, by
    /// number, when it and the head are both in the local repository and
    /// differ.
    since_review: HashMap<u64, String>,
    /// When you sent your newest review of each pull request, by number,
    /// when the host says.
    reviewed_at: HashMap<u64, std::time::SystemTime>,
    /// The pull request a viewed mark failed to reach the host for, and
    /// why.
    error: Option<(u64, SharedString)>,
    /// Files with a mark on its way to the host, by pull request and path,
    /// and whether each read as changed since viewed before it. A file's
    /// marks go one at a time, so they can't arrive out of order.
    sending: HashMap<(u64, String), bool>,
    /// When each file whose mark the host keeps was marked viewed from
    /// here, by pull request and path, in seconds since 1970.
    host_viewed_at: HashMap<(u64, String), u64>,
}

impl ReviewProgress {
    /// Reads the marks kept on this Mac from `path`.
    #[must_use]
    pub fn load(path: PathBuf) -> Self {
        Self {
            local: LocalViews::load(path),
            ..Self::default()
        }
    }

    /// The key a pull request's local marks are kept under.
    #[must_use]
    pub fn key(full_name: &str, number: u64) -> String {
        format!("{full_name}#{number}")
    }

    /// Takes the host's record of pull request `number`'s viewed files:
    /// from now on its marks are the host's.
    pub fn set_host(&mut self, number: u64, views: FileViews) {
        let mut new = HostViews {
            pull_id: views.pull_id,
            viewed: views.viewed.into_iter().collect(),
            changed: views.changed.into_iter().collect(),
        };
        // A file with a mark still on its way keeps what was clicked: the
        // host may have answered from before it.
        if let Some(old) = self.host.get(&number) {
            for (_, path) in self.sending.keys().filter(|(n, _)| *n == number) {
                new.changed.remove(path);
                if old.viewed.contains(path) {
                    new.viewed.insert(path.clone());
                } else {
                    new.viewed.remove(path);
                }
            }
        }
        self.host.insert(number, new);
    }

    /// Whether the host keeps pull request `number`'s viewed files.
    #[must_use]
    pub fn on_host(&self, number: u64) -> bool {
        self.host.contains_key(&number)
    }

    /// Whether `file` of pull request `number` (kept locally under `key`)
    /// is marked viewed, at its current diff.
    #[must_use]
    pub fn is_viewed(&self, key: &str, number: u64, file: &ChangedFile) -> bool {
        self.is_viewed_at(key, number, &file.path, &Self::mark(file))
    }

    /// Whether `file` was marked viewed but has changed since.
    #[must_use]
    pub fn changed_since_viewed(&self, key: &str, number: u64, file: &ChangedFile) -> bool {
        self.changed_since_viewed_at(key, number, &file.path, &Self::mark(file))
    }

    /// When the file at `path` of the pull request `key` names was marked
    /// viewed from here, in seconds since 1970.
    #[must_use]
    pub fn viewed_at(&self, key: &str, number: u64, path: &str) -> Option<u64> {
        if self.host.contains_key(&number) {
            self.host_viewed_at.get(&(number, path.to_owned())).copied()
        } else {
            self.local.viewed_at(key, path)
        }
    }

    /// Keeps when the file at `path` was marked viewed from here; `None`
    /// forgets it. Beside the mark where this Mac keeps that; only while
    /// the app runs where the host does, which keeps nothing here.
    pub fn set_viewed_at(&mut self, key: &str, number: u64, path: &str, at: Option<u64>) {
        if self.host.contains_key(&number) {
            match at {
                Some(at) => self.host_viewed_at.insert((number, path.to_owned()), at),
                None => self.host_viewed_at.remove(&(number, path.to_owned())),
            };
        } else {
            self.local.set_viewed_at(key, path, at);
        }
    }

    /// A file's local viewed mark: its path and a hash of its diff. Hashing
    /// a big diff takes a while, so views work it out once per file and ask
    /// with [`Self::is_viewed_at`].
    #[must_use]
    pub fn mark(file: &ChangedFile) -> String {
        LocalViews::mark(file)
    }

    /// [`Self::is_viewed`] for the file at `path` whose [`Self::mark`] is
    /// `mark`.
    #[must_use]
    pub fn is_viewed_at(&self, key: &str, number: u64, path: &str, mark: &str) -> bool {
        match self.host.get(&number) {
            Some(host) => host.viewed.contains(path),
            None => self.local.contains(key, mark),
        }
    }

    /// [`Self::changed_since_viewed`] for the file at `path` whose
    /// [`Self::mark`] is `mark`.
    #[must_use]
    pub fn changed_since_viewed_at(&self, key: &str, number: u64, path: &str, mark: &str) -> bool {
        match self.host.get(&number) {
            Some(host) => host.changed.contains(path),
            None => self.local.changed_since(key, path, mark),
        }
    }

    /// Marks `file` viewed or not. On a host that keeps the marks, returns
    /// the mark to send there, unless one for the same file is still on its
    /// way: then [`Self::settled`] returns it once that one is answered.
    /// The mark shows at once, and comes off again if the host refuses it.
    pub fn set(
        &mut self,
        key: &str,
        number: u64,
        file: &ChangedFile,
        viewed: bool,
    ) -> Option<HostMark> {
        if self.error.as_ref().is_some_and(|(n, _)| *n == number) {
            self.error = None;
        }
        let Some(host) = self.host.get_mut(&number) else {
            self.local.set(key, file, viewed);
            return None;
        };
        let was_changed = host.changed.remove(&file.path);
        if viewed {
            host.viewed.insert(file.path.clone());
        } else {
            host.viewed.remove(&file.path);
        }
        let sending = (number, file.path.clone());
        if self.sending.contains_key(&sending) {
            return None;
        }
        self.sending.insert(sending, was_changed);
        Some(HostMark {
            pull_id: host.pull_id.clone(),
            path: file.path.clone(),
            viewed,
        })
    }

    /// The host answered `mark` on pull request `number`, with `error` when
    /// it refused. A refused mark is put back, unless the file was clicked
    /// again meanwhile and already reads as the host has it. Returns the
    /// next mark to send, when the file was clicked again and no longer
    /// reads as the host now has it.
    pub fn settled(
        &mut self,
        number: u64,
        mark: &HostMark,
        error: Option<SharedString>,
    ) -> Option<HostMark> {
        let sending = (number, mark.path.clone());
        let was_changed = self.sending.remove(&sending)?;
        let host = self.host.get_mut(&number)?;
        let wanted = host.viewed.contains(&mark.path);
        let Some(error) = error else {
            if wanted == mark.viewed {
                return None;
            }
            self.sending.insert(sending, false);
            return Some(HostMark {
                pull_id: host.pull_id.clone(),
                path: mark.path.clone(),
                viewed: wanted,
            });
        };
        if wanted == mark.viewed {
            if mark.viewed {
                host.viewed.remove(&mark.path);
            } else {
                host.viewed.insert(mark.path.clone());
            }
            self.error = Some((number, error));
        }
        if was_changed && !host.viewed.contains(&mark.path) {
            host.changed.insert(mark.path.clone());
        }
        None
    }

    /// Why the last viewed mark on pull request `number` failed.
    #[must_use]
    pub fn error(&self, number: u64) -> Option<&SharedString> {
        self.error
            .as_ref()
            .filter(|(n, _)| *n == number)
            .map(|(_, e)| e)
    }

    /// Records the commit your last review of pull request `number` was
    /// of, or forgets it.
    pub fn set_since_review(&mut self, number: u64, commit: Option<String>) {
        match commit {
            Some(commit) => self.since_review.insert(number, commit),
            None => self.since_review.remove(&number),
        };
    }

    /// Records when you sent your last review of pull request `number`.
    pub fn set_reviewed_at(&mut self, number: u64, at: Option<std::time::SystemTime>) {
        match at {
            Some(at) => self.reviewed_at.insert(number, at),
            None => self.reviewed_at.remove(&number),
        };
    }

    /// When you sent your last review of pull request `number`.
    #[must_use]
    pub fn reviewed_at(&self, number: u64) -> Option<std::time::SystemTime> {
        self.reviewed_at.get(&number).copied()
    }

    /// The commit your last review of pull request `number` was of, when
    /// there are local changes since it to compare.
    #[must_use]
    pub fn since_review(&self, number: u64) -> Option<&str> {
        self.since_review.get(&number).map(String::as_str)
    }
}

/// The line above a pull request's files: how many are viewed, with a bar,
/// and a way to see only what changed since your last review.
pub fn render_summary(
    view: &Entity<HostedView>,
    number: u64,
    viewed: usize,
    total: usize,
    cx: &App,
) -> AnyElement {
    let this = view.read(cx);
    let theme = UiTheme::read(cx);
    let c = &theme.colors;
    let fraction = if total == 0 {
        0.
    } else {
        #[allow(clippy::cast_precision_loss)]
        let f = viewed as f32 / total as f32;
        f
    };
    let since = this.since_last_review(number);
    let error = this.viewed_error(number).cloned();
    let compare = view.clone();
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .text_xs()
                .text_color(c.muted_foreground)
                .child(format!("{viewed} of {total} files viewed"))
                .child(
                    div()
                        .w(px(120.))
                        .h(px(4.))
                        .rounded(px(2.))
                        .bg(c.muted)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(px(120. * fraction))
                                .rounded(px(2.))
                                .bg(c.success),
                        ),
                )
                .child(div().flex_1())
                .when_some(since, |row, (base, head)| {
                    let short = base.chars().take(7).collect::<String>();
                    let tip: SharedString = format!(
                        "Compare {short}, the commit you last reviewed, with the latest push"
                    )
                    .into();
                    row.child(
                        div()
                            .id("hosted.since-review.tip")
                            .tooltip(move |_, cx| crate::ui::tooltip::text_tooltip(tip.clone(), cx))
                            .child(
                                Button::new("hosted.since-review")
                                    .variant(ButtonVariant::Outline)
                                    .size(ButtonSize::Sm)
                                    .child(
                                        lucide(LucideIcon::GitCompare)
                                            .size(px(13.))
                                            .text_color(c.muted_foreground),
                                    )
                                    .label("Since Your Review")
                                    .on_click(move |_, _, cx| {
                                        let (base, head) = (base.clone(), head.clone());
                                        compare.update(cx, |this, cx| {
                                            this.compare_since_review(number, base, head, cx);
                                        });
                                    }),
                            ),
                    )
                }),
        )
        .when_some(error, |col, error| {
            col.child(
                div()
                    .text_xs()
                    .text_color(c.destructive)
                    .child(format!("GitHub didn't save that: {error}")),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use bonsai_providers::FileChange;

    use super::*;

    fn file(name: &str, diff: &str) -> ChangedFile {
        ChangedFile {
            path: name.into(),
            old_path: None,
            change: FileChange::Modified,
            additions: 1,
            deletions: 1,
            patch: Some(diff.into()),
        }
    }

    #[test]
    fn keeps_local_marks_per_pull_request_until_the_diff_changes() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("viewed-files.json");
        let key = ReviewProgress::key("team/engine", 4);
        let other = ReviewProgress::key("team/engine", 5);
        let a = file("src/a.rs", "@@ -1 +1 @@\n-a\n+b");
        let mut progress = ReviewProgress::load(store.clone());
        assert_eq!(progress.set(&key, 4, &a, true), None, "nothing to send");
        assert!(progress.is_viewed(&key, 4, &a));
        assert!(!progress.is_viewed(&other, 5, &a));
        assert!(!progress.changed_since_viewed(&key, 4, &a));

        // Read back from disk, as after a relaunch.
        let progress = ReviewProgress::load(store.clone());
        assert!(progress.is_viewed(&key, 4, &a));
        let changed = file("src/a.rs", "@@ -1 +1 @@\n-a\n+c");
        assert!(!progress.is_viewed(&key, 4, &changed));
        assert!(progress.changed_since_viewed(&key, 4, &changed));

        // Viewing it again replaces the stale mark.
        let mut progress = progress;
        progress.set(&key, 4, &changed, true);
        assert!(progress.is_viewed(&key, 4, &changed));
        assert!(!progress.is_viewed(&key, 4, &a));
        progress.set(&key, 4, &changed, false);
        assert!(!progress.changed_since_viewed(&key, 4, &changed));
        let saved = std::fs::read_to_string(&store).unwrap();
        assert_eq!(saved, "{}", "an empty pull request leaves nothing");
    }

    #[test]
    fn a_file_without_a_patch_is_marked_by_its_counts() {
        let dir = tempfile::tempdir().unwrap();
        let key = ReviewProgress::key("team/engine", 4);
        let mut binary = file("logo.png", "");
        binary.patch = None;
        let mut progress = ReviewProgress::load(dir.path().join("viewed-files.json"));
        progress.set(&key, 4, &binary, true);
        assert!(progress.is_viewed(&key, 4, &binary));
        binary.additions = 2;
        assert!(!progress.is_viewed(&key, 4, &binary));
    }

    #[test]
    fn the_hosts_marks_win_and_a_refused_mark_comes_off() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("viewed-files.json");
        let key = ReviewProgress::key("ada/engine", 7);
        let a = file("src/a.rs", "@@ -1 +1 @@\n-a\n+b");
        let b = file("src/b.rs", "@@ -1 +1 @@\n-a\n+b");
        let mut progress = ReviewProgress::load(store.clone());
        // A local mark from before doesn't count once the host answers.
        progress.set(&key, 7, &b, true);
        progress.set_host(
            7,
            FileViews {
                pull_id: "PR_7".into(),
                viewed: vec!["src/a.rs".into()],
                changed: vec!["src/b.rs".into()],
            },
        );
        assert!(progress.on_host(7));
        assert!(progress.is_viewed(&key, 7, &a));
        assert!(!progress.is_viewed(&key, 7, &b));
        assert!(progress.changed_since_viewed(&key, 7, &b));

        let mark = progress.set(&key, 7, &b, true).expect("sent to the host");
        assert_eq!(
            mark,
            HostMark {
                pull_id: "PR_7".into(),
                path: "src/b.rs".into(),
                viewed: true
            }
        );
        assert!(progress.is_viewed(&key, 7, &b), "shows at once");
        assert!(!progress.changed_since_viewed(&key, 7, &b));
        assert_eq!(progress.settled(7, &mark, Some("offline".into())), None);
        assert!(!progress.is_viewed(&key, 7, &b));
        assert!(
            progress.changed_since_viewed(&key, 7, &b),
            "back as GitHub has it"
        );
        assert_eq!(progress.error(7).map(SharedString::as_ref), Some("offline"));
        assert_eq!(progress.error(8), None);

        let unmark = progress.set(&key, 7, &a, false).unwrap();
        assert_eq!(progress.error(7), None, "a new mark clears the error");
        assert_eq!(progress.settled(7, &unmark, Some("offline".into())), None);
        assert!(progress.is_viewed(&key, 7, &a), "an unmark is put back too");
        // Nothing went to the local store for the host's pull request.
        let saved = std::fs::read_to_string(&store).unwrap();
        assert!(!saved.contains("src/a.rs"), "{saved}");
    }

    #[test]
    fn marks_of_one_file_go_to_the_host_one_at_a_time() {
        let key = ReviewProgress::key("ada/engine", 7);
        let a = file("src/a.rs", "@@ -1 +1 @@\n-a\n+b");
        let b = file("src/b.rs", "@@ -1 +1 @@\n-a\n+b");
        let mut progress = ReviewProgress::default();
        let views = FileViews {
            pull_id: "PR_7".into(),
            ..FileViews::default()
        };
        progress.set_host(7, views.clone());

        // Clicked twice before the host answers: the second waits.
        let mark = progress.set(&key, 7, &a, true).expect("sent");
        assert_eq!(progress.set(&key, 7, &a, false), None, "waits its turn");
        assert!(progress.set(&key, 7, &b, true).is_some(), "another file");
        assert!(!progress.is_viewed(&key, 7, &a), "shows at once");
        let unmark = progress.settled(7, &mark, None).expect("sent after");
        assert!(!unmark.viewed);
        assert_eq!(unmark.path, "src/a.rs");
        assert_eq!(progress.settled(7, &unmark, None), None);
        assert!(!progress.is_viewed(&key, 7, &a));

        // Three clicks end where the first did: nothing more to send.
        let mark = progress.set(&key, 7, &a, true).unwrap();
        assert_eq!(progress.set(&key, 7, &a, false), None);
        assert_eq!(progress.set(&key, 7, &a, true), None);
        assert_eq!(progress.settled(7, &mark, None), None);
        assert!(progress.is_viewed(&key, 7, &a));
        let unmark = progress.set(&key, 7, &a, false).expect("free again");

        // Refused, but clicked back meanwhile: it already reads as the
        // host has it, so there's nothing to undo or report.
        assert_eq!(progress.set(&key, 7, &a, true), None);
        assert_eq!(progress.settled(7, &unmark, Some("offline".into())), None);
        assert!(progress.is_viewed(&key, 7, &a));
        assert_eq!(progress.error(7), None);

        // The host's list read while a mark is on its way doesn't undo it.
        let mark = progress.set(&key, 7, &a, false).unwrap();
        progress.set_host(
            7,
            FileViews {
                viewed: vec!["src/a.rs".into(), "src/b.rs".into()],
                ..views
            },
        );
        assert!(!progress.is_viewed(&key, 7, &a));
        assert!(progress.is_viewed(&key, 7, &b));
        assert_eq!(progress.settled(7, &mark, None), None);
        assert!(!progress.is_viewed(&key, 7, &a));
    }

    #[test]
    fn remembers_the_commit_of_the_last_review() {
        let mut progress = ReviewProgress::default();
        assert_eq!(progress.since_review(7), None);
        progress.set_since_review(7, Some("abc".into()));
        assert_eq!(progress.since_review(7), Some("abc"));
        progress.set_since_review(7, None);
        assert_eq!(progress.since_review(7), None);
    }
}
