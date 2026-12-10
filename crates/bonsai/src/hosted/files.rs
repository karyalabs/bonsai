//! A pull request's changed files: reading them and their diffs, who owns
//! each, marking files viewed, comparing since the last review, and
//! drawing the Files section.

use std::collections::HashMap;

use bonsai_providers::{ChangedFile, FileChange, LineComment};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    review_progress::{HostMark, ReviewProgress},
    ui::{CodeText as _, checkbox::Checkbox, theme::UiTheme},
};

use super::{
    Availability, DetailSection, HostedEvent, HostedView,
    detail::DetailRow,
    fresh, line_text,
    lines::{FILE_CHUNK, FileFacts, PATCH_LINES, comment_rows, part_of},
    parse_time,
    rows::{Row, focused_of, hash_of},
};

/// How often the line comments would be read with all well: the first
/// read again after one failed waits twice this (40 s), and each further
/// failure doubles it (see [`super::watch::Watch::wait`]).
const REVIEW_RETRY: std::time::Duration = std::time::Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Files {
    Loading,
    Loaded(Vec<ChangedFile>),
    Failed(SharedString),
}

/// One line of a file's diff, before what it holds. Its code is drawn
/// as the file has it, with no ligatures or contextual forms: with them
/// Geist Mono draws `..=` over the letter before it.
fn diff_line(id: SharedString) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .px(px(10.))
        .whitespace_nowrap()
        .font_features(crate::ui::plain_features())
}

/// How the files shown of a pull request fall short of all it changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilesShort {
    /// It changes more files than the ones shown.
    pub more: bool,
    /// Why the files after the ones shown weren't read, when that is
    /// for a read that failed part-way.
    pub unread: Option<SharedString>,
    /// Why some of the files shown are without their lines, when those
    /// couldn't be read.
    pub lines_unread: Option<SharedString>,
}

impl FilesShort {
    fn of(listed: &bonsai_providers::ChangedFiles) -> Option<Self> {
        let short = Self {
            more: listed.more,
            unread: listed.unread.clone().map(Into::into),
            lines_unread: listed.lines_unread.clone().map(Into::into),
        };
        (short != Self::default()).then_some(short)
    }
}

/// What says that a pull request changes more files than the `shown`
/// ones that were read: for `unread`, when reading the rest failed.
fn more_files_note(shown: usize, unread: Option<&str>) -> String {
    let files = if shown == 1 { "file" } else { "files" };
    let shown = crate::ui::grouped(shown);
    match unread {
        Some(why) => format!(
            "Not all files shown. The files after the first {shown} couldn't be read. {why} Reload to try again."
        ),
        None => format!(
            "Not all files shown. This pull request changes more than the first {shown} {files}, which are here. Open in Browser to see the rest."
        ),
    }
}

/// What says that some files show without their lines, for `why`.
fn lines_unread_note(why: &str) -> String {
    format!("Not all lines shown. Some files' lines couldn't be read. {why} Reload to try again.")
}

fn file_icon(change: FileChange) -> LucideIcon {
    match change {
        FileChange::Added => LucideIcon::FilePlus,
        FileChange::Removed => LucideIcon::FileMinus,
        FileChange::Modified => LucideIcon::FilePen,
        FileChange::Renamed => LucideIcon::FileSymlink,
    }
}

impl HostedView {
    /// A pull request's changed files, if they have been asked for.
    #[must_use]
    pub fn files(&self, number: u64) -> Option<&Files> {
        self.files.get(&number)
    }

    /// Whether pull request `number` changes more files than the ones
    /// read, which are all that show.
    #[must_use]
    pub fn has_more_files(&self, number: u64) -> bool {
        self.files_short(number).is_some_and(|short| short.more)
    }

    /// How pull request `number`'s files shown fall short of all it
    /// changes, when they do: more files than were read, or files
    /// without their lines.
    #[must_use]
    pub fn files_short(&self, number: u64) -> Option<&FilesShort> {
        self.files_short.get(&number)
    }

    /// Reads the selected pull request's changed files when they show, or
    /// when its reviewer menu has opened and `CODEOWNERS` needs them to
    /// say who should review; and, while they show, its line comments,
    /// viewed files and your last review.
    pub(super) fn load_files(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        if item.pull.is_none() {
            return;
        }
        let number = item.number;
        let stamp = self.stamp(item);
        // The files themselves are read again only for a new head
        // commit, another base branch or Reload.
        let files_stamp = self.files_stamp(item);
        let head = item.pull.as_ref().and_then(|p| p.head_sha.clone());
        if self.code_owners_for != Some(self.code_owners_reads) {
            // Read once for the repository (and again on Reload), off the
            // main thread; the files load again once it's in, in case the
            // rules ask for them.
            self.code_owners_for = Some(self.code_owners_reads);
            let repository = self.model.read(cx).repository().clone();
            let read = cx.background_spawn(async move { repository.code_owners() });
            let reading = self.code_owners_reads;
            self.tasks.push(cx.spawn(async move |this, cx| {
                let owners = read.await;
                let _ = this.update(cx, |this, cx| {
                    if this.code_owners_reads == reading {
                        this.code_owners = owners;
                        this.load_files(cx);
                        cx.notify();
                    }
                });
            }));
        }
        // With code owners, the files also say who should review, which
        // the reviewer menu shows once it has been opened here.
        let owned = self.owners_wanted == Some(number)
            && self.code_owners.as_ref().is_some_and(|o| !o.is_empty());
        let showing = self.section == DetailSection::Files;
        if !showing && !owned {
            return;
        }
        if !(self.files.contains_key(&number)
            && self.is_fresh(number, fresh::Part::Files, &files_stamp))
        {
            self.read_files(number, files_stamp, head.clone(), cx);
        }
        if showing && !self.is_fresh(number, fresh::Part::Review, &stamp) {
            self.read_file_review(number, stamp, head, cx);
        }
    }

    /// Reads pull request `number`'s changed files for `stamp`.
    fn read_files(
        &mut self,
        number: u64,
        stamp: fresh::Stamp,
        head: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.files.insert(number, Files::Failed(error));
                return;
            }
        };
        self.reading(number, fresh::Part::Files, stamp.clone());
        // Files already shown stay until the new ones are in.
        if !matches!(self.files.get(&number), Some(Files::Loaded(_))) {
            self.files.insert(number, Files::Loading);
        }
        self.tasks.push(cx.spawn(async move |this, cx| {
            // All of the read is off the main thread, which this is
            // polled on: what a host answers is read there, and Azure
            // DevOps's hunks are made from each file's two blobs, a diff
            // of up to a megabyte a side. Hashing a large pull request's
            // diffs takes milliseconds too.
            let (result, facts) = cx
                .background_spawn(async move {
                    let result = provider
                        .changed_file_list(&api, &target.full_name, number)
                        .await;
                    let facts = result.as_ref().map_or_default(|listed| {
                        listed.files.iter().map(FileFacts::new).collect::<Vec<_>>()
                    });
                    (result, facts)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.is_fresh(number, fresh::Part::Files, &stamp) {
                    return;
                }
                // Files that couldn't be read are tried again once the
                // list is: they aren't read for every list any more.
                if result.is_err() {
                    this.files_failed.insert(number);
                } else {
                    this.files_failed.remove(&number);
                }
                if result.is_err() && matches!(this.files.get(&number), Some(Files::Loaded(_))) {
                    return;
                }
                if result.is_ok() {
                    this.files_head.insert(number, head);
                }
                this.file_facts.insert(number, facts);
                let files = match result {
                    Ok(listed) => {
                        match FilesShort::of(&listed) {
                            Some(short) => this.files_short.insert(number, short),
                            None => this.files_short.remove(&number),
                        };
                        Files::Loaded(listed.files)
                    }
                    Err(error) => Files::Failed(error.to_string().into()),
                };
                this.files.insert(number, files);
                cx.notify();
            });
        }));
    }

    /// Reads what the Files tab shows beside the files, all at once: the
    /// line comments, the host's viewed files and your last review.
    fn read_file_review(
        &mut self,
        number: u64,
        stamp: fresh::Stamp,
        head: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        self.reading(number, fresh::Part::Review, stamp.clone());
        let edits = self.edits;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let repo = target.full_name.as_str();
            let username = target.connected.account.username.as_str();
            // Without the host's viewed files, they're kept on this Mac.
            let views = async {
                if provider.can_sync_viewed() {
                    provider.viewed_files(&api, repo, number).await.ok()
                } else {
                    None
                }
            };
            let (comments, views, review) = futures::join!(
                provider.line_comments(&api, repo, number),
                views,
                provider.last_review(&api, repo, number, username),
            );
            let _ = this.update(cx, |this, cx| {
                if !this.is_fresh(number, fresh::Part::Review, &stamp) {
                    return;
                }
                if this.edits != edits {
                    // Asked before a line comment was sent or changed
                    // here, so it may lack it: read again.
                    this.invalidate(number, fresh::Part::Review);
                    cx.notify();
                    return;
                }
                if let Some(views) = views {
                    this.progress.set_host(number, views);
                }
                // A review that couldn't be read leaves what was known
                // of the last one.
                if let Ok(review) = review {
                    let reviewed_at = review
                        .as_ref()
                        .and_then(|r| r.submitted_at.as_deref())
                        .and_then(parse_time);
                    this.progress.set_reviewed_at(number, reviewed_at);
                    this.load_since_review(number, review.map(|r| r.commit), head, cx);
                }
                match comments {
                    Ok(comments) => {
                        this.line_comments.insert(number, comments);
                        this.review_stale.remove(&number);
                        // Only this pull request's: another's read
                        // again still waits for its own.
                        this.review_watch.remove(&number);
                        this.review_retry.remove(&number);
                    }
                    // The files still show, with the line comments as
                    // they were last read and a line saying so. Before,
                    // a read that failed took every thread off the
                    // diff, as if none had been written.
                    Err(error) => this.line_comments_failed(number, &error, cx),
                }
                cx.notify();
            });
        }));
    }

    /// Reading pull request `number`'s line comments failed with
    /// `error`: says so over its files, and reads them again by itself
    /// when that may work (the network's trouble, the host's, or a rate
    /// limit), later each time: at once if its files show when the wait
    /// is over, otherwise as they next show.
    fn line_comments_failed(
        &mut self,
        number: u64,
        error: &bonsai_providers::Error,
        cx: &mut Context<Self>,
    ) {
        self.review_stale.insert(number, error.to_string().into());
        let now = cx.background_executor().now();
        let watch = self.review_watch.entry(number).or_default();
        let again = watch.failed(error, REVIEW_RETRY, super::watch::epoch_now(), now);
        if !again {
            self.review_retry.remove(&number);
            return;
        }
        let wait = watch.wait(REVIEW_RETRY);
        let retry = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                // Not if they were read since.
                if !this.review_stale.contains_key(&number) {
                    return;
                }
                // Read again as they next show, if they don't now: before,
                // a pull request left meanwhile kept its line for good.
                this.invalidate(number, fresh::Part::Review);
                if this.shown
                    && this.selected == Some(number)
                    && this.section == DetailSection::Files
                {
                    this.load_files(cx);
                }
                cx.notify();
            });
        });
        self.review_retry.insert(number, retry);
    }

    /// Why pull request `number`'s line comments are as they were last
    /// read, when reading them again failed.
    #[must_use]
    pub fn line_comments_stale(&self, number: u64) -> Option<&str> {
        self.review_stale.get(&number).map(SharedString::as_ref)
    }

    /// A pull request's line comments, once its files have loaded.
    #[must_use]
    pub fn line_comments(&self, number: u64) -> &[LineComment] {
        self.line_comments.get(&number).map_or(&[], Vec::as_slice)
    }

    /// Who `CODEOWNERS` says owns `path`, joined for showing.
    #[must_use]
    pub fn file_owners(&self, path: &str) -> Option<String> {
        let owners = self.code_owners.as_ref()?.owners(path);
        (!owners.is_empty()).then(|| owners.join(" "))
    }

    fn viewed_key(&self, number: u64) -> Option<String> {
        match &self.availability {
            Availability::Ready(target) => Some(ReviewProgress::key(&target.full_name, number)),
            _ => None,
        }
    }

    /// Whether `file` of pull request `number` is marked viewed, at its
    /// current diff: on GitHub, as GitHub has it.
    #[must_use]
    pub fn is_viewed(&self, number: u64, file: &ChangedFile) -> bool {
        let Some(key) = self.viewed_key(number) else {
            return false;
        };
        self.progress.is_viewed(&key, number, file)
    }

    /// Whether `file` of pull request `number` was marked viewed but has
    /// changed since.
    #[must_use]
    pub fn changed_since_viewed(&self, number: u64, file: &ChangedFile) -> bool {
        let Some(key) = self.viewed_key(number) else {
            return false;
        };
        self.progress.changed_since_viewed(&key, number, file)
    }

    /// Whether the host keeps which of pull request `number`'s files are
    /// viewed, rather than this Mac.
    #[must_use]
    pub fn viewed_on_host(&self, number: u64) -> bool {
        self.progress.on_host(number)
    }

    /// Why the last viewed mark on pull request `number` didn't reach the
    /// host.
    #[must_use]
    pub fn viewed_error(&self, number: u64) -> Option<&SharedString> {
        self.progress.error(number)
    }

    /// Marks a file of pull request `number` viewed, which folds its diff,
    /// or not viewed. On GitHub the mark is sent there too.
    pub fn set_viewed(
        &mut self,
        number: u64,
        file: &ChangedFile,
        viewed: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.viewed_key(number) else {
            return;
        };
        if let Some(mark) = self.progress.set(&key, number, file, viewed) {
            self.send_viewed(number, mark, cx);
        }
        cx.notify();
    }

    /// Sends a viewed mark to the host. Marks of one file go one at a time,
    /// so a quick second click can't arrive before the first: once this one
    /// is answered, whatever the file has become since is sent after it.
    fn send_viewed(&mut self, number: u64, mark: HostMark, cx: &mut Context<Self>) {
        match self.session() {
            Ok((_, api, provider)) => {
                self.tasks.push(cx.spawn(async move |this, cx| {
                    let error = provider
                        .set_file_viewed(&api, &mark.pull_id, &mark.path, mark.viewed)
                        .await
                        .err()
                        .map(|error| SharedString::from(error.to_string()));
                    let _ = this.update(cx, |this, cx| {
                        if let Some(next) = this.progress.settled(number, &mark, error) {
                            this.send_viewed(number, next, cx);
                        }
                        cx.notify();
                    });
                }));
            }
            Err(error) => {
                self.progress.settled(number, &mark, Some(error));
            }
        }
    }

    /// Keeps `reviewed`, the commit your last review of pull request
    /// `number` was of, when the local repository has it in `head`'s
    /// history, so Files can compare them. After a force-push it isn't:
    /// Compare would show everything since the two split, not what changed
    /// since the review.
    fn load_since_review(
        &mut self,
        number: u64,
        reviewed: Option<String>,
        head: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (Some(reviewed), Some(head)) = (reviewed, head) else {
            self.progress.set_since_review(number, None);
            return;
        };
        if reviewed == head {
            self.progress.set_since_review(number, None);
            return;
        }
        let repository = self.model.read(cx).repository().clone();
        let check = cx.background_spawn(async move {
            repository.is_ancestor(&reviewed, &head).then_some(reviewed)
        });
        self.tasks.push(cx.spawn(async move |this, cx| {
            let found = check.await;
            let _ = this.update(cx, |this, cx| {
                this.progress.set_since_review(number, found);
                cx.notify();
            });
        }));
    }

    /// The commit your last review of pull request `number` was of and its
    /// head, when the local repository has both, they differ, and the head
    /// builds on the reviewed commit.
    #[must_use]
    pub fn since_last_review(&self, number: u64) -> Option<(String, String)> {
        let base = self.progress.since_review(number)?;
        let head = self
            .items
            .iter()
            .find(|item| item.number == number)?
            .pull
            .as_ref()?
            .head_sha
            .clone()?;
        Some((base.to_owned(), head))
    }

    /// Opens Compare with what changed on pull request `number` since your
    /// last review.
    pub fn compare_since_review(
        &mut self,
        number: u64,
        base: String,
        head: String,
        cx: &mut Context<Self>,
    ) {
        let short = |sha: String| sha.chars().take(12).collect::<String>();
        cx.emit(HostedEvent::CompareSinceReview {
            number,
            base: short(base),
            head: short(head),
            reviewed_at: self.progress.reviewed_at(number),
        });
    }

    /// What leads the Files section: the review bar and how many files
    /// are viewed, or that the files are loading, failed or none. Each
    /// file is its own row of the detail pane: see [`Self::render_file`].
    pub(super) fn render_files_head(view: &Entity<Self>, number: u64, cx: &App) -> AnyElement {
        let this = view.read(cx);
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let files = match this.files(number) {
            None | Some(Files::Loading) => {
                return div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("Loading files…")
                    .into_any_element();
            }
            Some(Files::Failed(error)) => {
                return div()
                    .text_sm()
                    .text_color(c.destructive)
                    .child(error.clone())
                    .into_any_element();
            }
            Some(Files::Loaded(files)) => files,
        };
        let mut list = div()
            .id("hosted.files")
            .flex()
            .flex_col()
            .gap(px(10.))
            .children(Self::render_review_bar(view, number, &theme, cx))
            // The line comments below are as they were last read.
            .when_some(this.line_comments_stale(number), |list, why| {
                list.child(
                    div()
                        .id("hosted.files.comments.stale")
                        .debug_selector(|| "hosted.files.comments.stale".into())
                        .flex()
                        .items_start()
                        .gap(px(6.))
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(
                            div().pt(px(1.)).child(
                                lucide(LucideIcon::TriangleExclamationPoint)
                                    .size(px(12.))
                                    .text_color(c.warning),
                            ),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .child(format!("Line comments not updated. {why}")),
                        ),
                )
            });
        if files.is_empty() {
            return list
                .child(
                    div()
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child("No changed files."),
                )
                .into_any_element();
        }
        let key = this.viewed_key(number);
        let viewed_count = key.as_ref().map_or(0, |key| {
            let worked_out;
            let facts = match this.file_facts.get(&number) {
                Some(facts) if facts.len() == files.len() => facts.as_slice(),
                _ => {
                    worked_out = files.iter().map(FileFacts::new).collect::<Vec<_>>();
                    worked_out.as_slice()
                }
            };
            files
                .iter()
                .zip(facts)
                .filter(|(file, facts)| {
                    this.progress
                        .is_viewed_at(key, number, &file.path, &facts.mark)
                })
                .count()
        });
        list = list.child(crate::review_progress::render_summary(
            view,
            number,
            viewed_count,
            files.len(),
            cx,
        ));
        // The files below aren't all the pull request changes, or
        // haven't all their lines.
        if let Some(short) = this.files_short(number) {
            if short.more {
                list = list.child(super::stale_note(
                    "hosted.files.more",
                    more_files_note(files.len(), short.unread.as_deref()),
                    cx,
                ));
            }
            if let Some(why) = &short.lines_unread {
                list = list.child(super::stale_note(
                    "hosted.files.lines-unread",
                    lines_unread_note(why),
                    cx,
                ));
            }
        }
        list.into_any_element()
    }

    /// The rows of the detail pane the changed files of pull request
    /// `number` take: one for a viewed file or one with no diff, else
    /// one for every [`FILE_CHUNK`] lines shown. Each is the file's by
    /// its path, is measured again when what's under its lines changes,
    /// and holds the comment box that's open in it.
    pub(super) fn file_rows(&self, number: u64, window: &Window, cx: &App) -> Vec<Row<DetailRow>> {
        let Some(Files::Loaded(files)) = self.files(number) else {
            return Vec::new();
        };
        let key = self.viewed_key(number);
        let worked_out;
        let facts = match self.file_facts.get(&number) {
            Some(facts) if facts.len() == files.len() => facts.as_slice(),
            _ => {
                worked_out = files.iter().map(FileFacts::new).collect::<Vec<_>>();
                worked_out.as_slice()
            }
        };
        let parts: Vec<usize> = files
            .iter()
            .zip(facts)
            .map(|(file, facts)| {
                let viewed = key.as_ref().is_some_and(|key| {
                    self.progress
                        .is_viewed_at(key, number, &file.path, &facts.mark)
                });
                if viewed || file.patch.is_none() {
                    1
                } else {
                    facts.numbers.len().div_ceil(FILE_CHUNK).max(1)
                }
            })
            .collect();
        // What a file's comments add to its height: how many, how long,
        // how many folded as resolved.
        let mut commented: HashMap<&str, (usize, usize, usize)> = HashMap::new();
        for comment in self.line_comments(number) {
            let (count, length, resolved) = commented.entry(comment.path.as_str()).or_default();
            *count += 1;
            *length += comment.comment.body.len();
            *resolved += usize::from(comment.resolved);
        }
        // What's open under the lines, wherever it is: boxes come and go
        // with it, in rows that are on screen or soon measured anyway.
        let open = hash_of((
            self.line_target.as_ref().filter(|(n, _)| *n == number),
            self.reply_thread.as_ref().filter(|(n, _)| *n == number),
            self.comment_edit.as_ref().map(|(_, id, _)| id),
            self.confirm_delete_comment.as_ref(),
            self.expanded_threads.len(),
            self.drafts(number).len(),
            self.picking_lines,
        ));
        let inputs = self.file_inputs(number, files, facts, &parts, cx);
        let mut rows = Vec::with_capacity(parts.iter().sum());
        for (i, ((file, facts), &parts)) in files.iter().zip(facts).zip(&parts).enumerate() {
            let id = hash_of(&file.path);
            let stamp = hash_of((
                &facts.mark,
                facts.lines,
                commented.get(file.path.as_str()),
                open,
            ));
            for part in 0..parts {
                let held = inputs
                    .iter()
                    .filter(|(file, at, _)| (*file, *at) == (i, part))
                    .map(|(_, _, input)| input.clone());
                rows.push(
                    Row::new(DetailRow::File(i, part), ("file", id, part))
                        .stamped(stamp)
                        .focusable(focused_of(held, window)),
                );
            }
        }
        rows
    }

    /// The inputs open under the lines of pull request `number`'s files,
    /// each with the file and the part of it that holds it: the box for
    /// a new line comment or a reply, and a line comment being edited.
    fn file_inputs(
        &self,
        number: u64,
        files: &[ChangedFile],
        facts: &[FileFacts],
        parts: &[usize],
        cx: &App,
    ) -> Vec<(usize, usize, FocusHandle)> {
        let mut inputs = Vec::new();
        let file_at = |path: &str| files.iter().position(|file| file.path == path);
        // The part of its file a line comment shows in.
        let comment_at = |found: &dyn Fn(&LineComment) -> bool| {
            let comment = self.line_comments(number).iter().find(|c| found(c))?;
            let i = file_at(&comment.path)?;
            let on_file: Vec<&LineComment> = self
                .line_comments(number)
                .iter()
                .filter(|c| c.path == comment.path)
                .collect();
            let at = on_file.iter().position(|c| std::ptr::eq(*c, comment))?;
            let row = comment_rows(files[i].patch.as_deref()?, &facts[i].numbers, &on_file)[at];
            Some((i, part_of(row, parts[i])))
        };
        if let Some(composer) = &self.line_composer {
            let under_line = self
                .line_target
                .as_ref()
                .filter(|(n, _)| *n == number)
                .and_then(|(_, target)| {
                    let i = file_at(&target.path)?;
                    let row = facts[i]
                        .numbers
                        .iter()
                        .position(|at| *at == (target.old_line, target.new_line))?;
                    Some((i, part_of(Some(row), parts[i])))
                });
            let under_thread = self
                .reply_thread
                .as_ref()
                .filter(|(n, _)| *n == number)
                .and_then(|(_, thread)| comment_at(&|c| c.thread == *thread));
            if let Some((i, part)) = under_line.or(under_thread) {
                inputs.push((i, part, composer.focus_handle(cx)));
            }
        }
        if let Some((n, id, editor)) = &self.comment_edit
            && *n == number
            && let Some((i, part)) = comment_at(&|c| c.comment.id == *id)
        {
            inputs.push((i, part, editor.focus_handle(cx)));
        }
        inputs
    }

    /// Part `part` of the changed file at `i` of pull request `number`:
    /// the first is its header and, unless it's viewed, the first
    /// [`FILE_CHUNK`] lines of its diff; each later one the next lines,
    /// with the comments on them. Each is a row of the detail pane, so
    /// lines off screen aren't built at all.
    pub(super) fn render_file(
        view: &Entity<Self>,
        number: u64,
        i: usize,
        part: usize,
        cx: &App,
    ) -> Option<AnyElement> {
        let this = view.read(cx);
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let Some(Files::Loaded(files)) = this.files(number) else {
            return None;
        };
        let file = files.get(i)?;
        let worked_out;
        let facts = match this.file_facts.get(&number) {
            Some(facts) if facts.len() == files.len() => &facts[i],
            _ => {
                worked_out = FileFacts::new(file);
                &worked_out
            }
        };
        let key = this.viewed_key(number);
        let viewed = key.as_ref().is_some_and(|key| {
            this.progress
                .is_viewed_at(key, number, &file.path, &facts.mark)
        });
        let parts = if viewed || file.patch.is_none() {
            1
        } else {
            facts.numbers.len().div_ceil(FILE_CHUNK).max(1)
        };
        // The last part draws whatever is left, so no line goes missing
        // should the pane have counted fewer parts.
        let (first, last) = (part == 0, part + 1 >= parts);
        let drawn = part * FILE_CHUNK..if last {
            usize::MAX
        } else {
            (part + 1) * FILE_CHUNK
        };
        let changed_since = !viewed
            && key.as_ref().is_some_and(|key| {
                this.progress
                    .changed_since_viewed_at(key, number, &file.path, &facts.mark)
            });
        let mark = view.clone();
        let marked = file.path.clone();
        let shown_path = match &file.old_path {
            Some(old) => format!("{old} → {}", file.path),
            None => file.path.clone(),
        };
        let header = first.then(|| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(10.))
                .py(px(6.))
                .bg(c.muted)
                .text_xs()
                .child(
                    lucide(file_icon(file.change))
                        .size(px(14.))
                        .text_color(c.muted_foreground),
                )
                .child(
                    // A path is drawn as it is written: with ligatures
                    // Geist Mono draws `--` and `->` in a name as other
                    // characters.
                    div()
                        .flex_1()
                        .min_w_0()
                        .code_font(&theme.fonts.mono)
                        .child(shown_path),
                )
                .when_some(this.file_owners(&file.path), |header, owners| {
                    header.child(
                        div()
                            .id(("hosted.file-owners", i))
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .max_w(px(180.))
                            .overflow_hidden()
                            .text_color(c.muted_foreground)
                            .child(
                                lucide(LucideIcon::ShieldCheck)
                                    .size(px(12.))
                                    .flex_shrink_0()
                                    .text_color(c.muted_foreground),
                            )
                            .child(div().truncate().child(owners.clone()))
                            .tooltip(move |_, cx| {
                                crate::ui::tooltip::text_tooltip(
                                    format!("Code owners: {owners}").into(),
                                    cx,
                                )
                            }),
                    )
                })
                .when(changed_since, |header| {
                    header.child(
                        div()
                            .text_color(c.warning)
                            .child("Changed since you viewed it"),
                    )
                })
                .child(
                    div()
                        .text_color(c.success)
                        .child(format!("+{}", file.additions)),
                )
                .child(
                    div()
                        .text_color(c.destructive)
                        .child(format!("−{}", file.deletions)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .pl(px(6.))
                        .child(
                            Checkbox::new(("hosted.viewed", i))
                                .checked(viewed)
                                .aria_label("Viewed")
                                .on_change(move |checked: &bool, _, cx| {
                                    let checked = *checked;
                                    mark.update(cx, |this, cx| {
                                        let Some(Files::Loaded(files)) = this.files(number) else {
                                            return;
                                        };
                                        let Some(file) =
                                            files.get(i).filter(|f| f.path == marked).cloned()
                                        else {
                                            return;
                                        };
                                        this.set_viewed(number, &file, checked, cx);
                                    });
                                }),
                        )
                        .child("Viewed"),
                )
        });
        if viewed {
            return Some(
                div()
                    .id(("hosted.file", i))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(c.border)
                    .overflow_hidden()
                    .opacity(0.7)
                    .children(header)
                    .into_any_element(),
            );
        }
        let comments: Vec<&LineComment> = this
            .line_comments(number)
            .iter()
            .filter(|comment| comment.path == file.path)
            .collect();
        // Where each comment shows is worked out over the whole diff, so
        // that every part agrees and each comment shows once.
        let placed = file.patch.as_deref().map_or_else(
            || vec![None; comments.len()],
            |patch| comment_rows(patch, &facts.numbers, &comments),
        );
        let body = match &file.patch {
            Some(patch) => {
                let mut lines = div()
                    .flex()
                    .flex_col()
                    .when(first, |lines| lines.pt(px(4.)))
                    .when(last, |lines| lines.pb(px(4.)))
                    .font_family(theme.fonts.mono.clone())
                    .text_xs();
                let total = facts.lines;
                let numbers = facts.numbers.iter().copied();
                let picked = this.selected_rows(number, &file.path);
                // Only this part's lines are walked.
                let rows = patch
                    .lines()
                    .zip(numbers)
                    .take(PATCH_LINES)
                    .enumerate()
                    .skip(drawn.start)
                    .take_while(|(row, _)| *row < drawn.end);
                for (row, (line, (old, new))) in rows {
                    // Hunk headers read as noise: like History's diff,
                    // a hairline between hunks stands in for them.
                    if line.starts_with("@@") {
                        if row > 0 {
                            lines = lines.child(div().my(px(4.)).h(px(1.)).w_full().bg(c.border));
                        }
                        continue;
                    }
                    let here: Vec<&LineComment> = comments
                        .iter()
                        .zip(&placed)
                        .filter(|(_, at)| **at == Some(row))
                        .map(|(comment, _)| *comment)
                        .collect();
                    let commentable = old.is_some() || new.is_some();
                    let open_here = this.line_target.as_ref().is_some_and(|(n, t)| {
                        *n == number
                            && t.path == file.path
                            && (t.old_line, t.new_line) == (old, new)
                    });
                    let is_picked = picked.is_some_and(|(a, b)| (a..=b).contains(&row));
                    let row_element = diff_line(SharedString::from(format!(
                        "hosted.line.{i}.{}.{}",
                        old.unwrap_or(0),
                        new.unwrap_or(0)
                    )))
                    .when(commentable, |element| {
                        Self::pickable_line(element, view, &file.path, row, picked, &theme)
                    });
                    let (bar, row) = if is_picked {
                        (
                            None,
                            row_element.bg(gpui_kit::Hsla::from(c.primary).opacity(0.24)),
                        )
                    } else if line.starts_with('+') {
                        (
                            Some(c.success),
                            row_element.bg(gpui_kit::Hsla::from(c.success).opacity(0.12)),
                        )
                    } else if line.starts_with('-') {
                        (
                            Some(c.destructive),
                            row_element.bg(gpui_kit::Hsla::from(c.destructive).opacity(0.12)),
                        )
                    } else {
                        (None, row_element)
                    };
                    // The leading +, - or space is the bar's job now.
                    let text = line_text(line);
                    let line_number = |n: Option<u32>| {
                        div()
                            .w(px(36.))
                            .flex_shrink_0()
                            .pr(px(6.))
                            .flex()
                            .justify_end()
                            .text_color(c.muted_foreground)
                            .child(n.map_or_else(String::new, |n| n.to_string()))
                    };
                    lines = lines.child(
                        row.flex()
                            .child(line_number(old))
                            .child(line_number(new))
                            .child(
                                div()
                                    .w(px(3.))
                                    .flex_shrink_0()
                                    .mr(px(8.))
                                    .when_some(bar, gpui_kit::Styled::bg),
                            )
                            .child(if text.is_empty() {
                                " ".to_owned()
                            } else {
                                text.to_owned()
                            }),
                    );
                    lines = lines.children(Self::render_threads(view, &here, &theme, cx));
                    if old.is_some() || new.is_some() {
                        lines = lines.children(Self::render_drafts(
                            view,
                            number,
                            &file.path,
                            (old, new),
                            &theme,
                            cx,
                        ));
                    }
                    // While lines are being picked the box waits, so
                    // the lines under the pointer stay put.
                    if open_here && !this.picking_lines {
                        lines = lines.children(Self::render_line_composer(view, &theme, cx));
                    }
                }
                if total > PATCH_LINES && last {
                    lines = lines.child(
                        div()
                            .px(px(10.))
                            .py(px(4.))
                            .text_color(c.muted_foreground)
                            .child(format!(
                                "{} more lines. Open in Browser to see them.",
                                total - PATCH_LINES
                            )),
                    );
                }
                lines.into_any_element()
            }
            None => div()
                .px(px(10.))
                .py(px(6.))
                .text_xs()
                .text_color(c.muted_foreground)
                .child("No diff here. Open in Browser to see this file.")
                .into_any_element(),
        };
        let unplaced: Vec<&LineComment> = comments
            .iter()
            .zip(&placed)
            .filter(|(_, at)| at.is_none())
            .map(|(c, _)| *c)
            .collect();
        // Comments on lines the diff shown doesn't hold go under it.
        let leftovers = (last && !unplaced.is_empty()).then(|| {
            let mut rest = div()
                .flex()
                .flex_col()
                .py(px(4.))
                .border_t_1()
                .border_color(c.border);
            rest = rest.children(Self::render_threads(view, &unplaced, &theme, cx));
            rest
        });
        // The parts of a file join into one bordered box.
        Some(
            div()
                .id(SharedString::from(format!("hosted.file.{i}.{part}")))
                .flex()
                .flex_col()
                .border_l_1()
                .border_r_1()
                .when(first, |this| this.border_t_1().rounded_t(px(8.)))
                .when(last, |this| this.border_b_1().rounded_b(px(8.)))
                .border_color(c.border)
                .overflow_hidden()
                .children(header)
                .child(body)
                .children(leftovers)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::Styled as _;

    /// Code in a pull request's diff is drawn as the file has it: Geist
    /// Mono's ligatures would draw `..=` over the letter before it.
    #[test]
    fn a_line_of_a_diff_is_drawn_without_ligatures() {
        let mut line = super::diff_line("line".into());
        let features = line.style().text.font_features.clone();
        let features = features.expect("a line sets its font features");
        for off in ["calt", "liga", "dlig"] {
            assert!(
                features.0.iter().any(|(tag, on)| tag == off && *on == 0),
                "{off} is off: {:?}",
                features.0
            );
        }
    }
}
