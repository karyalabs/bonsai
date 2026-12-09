//! A pull request's changed files: reading them and their diffs, who owns
//! each, marking files viewed, comparing since the last review, and
//! drawing the Files section.

use bonsai_providers::{ChangedFile, FileChange, LineComment};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    review_progress::{HostMark, ReviewProgress},
    ui::{checkbox::Checkbox, menu::Menu, theme::UiTheme},
};

use super::{
    Availability, DetailSection, HostedEvent, HostedView, fresh, line_text,
    lines::{FileFacts, PATCH_LINES},
    parse_time,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Files {
    Loading,
    Loaded(Vec<ChangedFile>),
    Failed(SharedString),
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
        if !(self.files.contains_key(&number) && self.is_fresh(number, fresh::Part::Files, &stamp))
        {
            self.read_files(number, stamp.clone(), head.clone(), cx);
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
            let result = provider
                .changed_files(&api, &target.full_name, number)
                .await;
            // Hashing a large pull request's diffs takes milliseconds, so
            // off the main thread.
            let (result, facts) = cx
                .background_spawn(async move {
                    let facts = result.as_ref().map_or_default(|files| {
                        files.iter().map(FileFacts::new).collect::<Vec<_>>()
                    });
                    (result, facts)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.is_fresh(number, fresh::Part::Files, &stamp) {
                    return;
                }
                if result.is_err() && matches!(this.files.get(&number), Some(Files::Loaded(_))) {
                    return;
                }
                if result.is_ok() {
                    this.files_head.insert(number, head);
                }
                this.file_facts.insert(number, facts);
                let files = match result {
                    Ok(files) => Files::Loaded(files),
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
            // Without line comments the files still show.
            let comments = comments.unwrap_or_default();
            let review = review.ok().flatten();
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
                let reviewed_at = review
                    .as_ref()
                    .and_then(|r| r.submitted_at.as_deref())
                    .and_then(parse_time);
                this.progress.set_reviewed_at(number, reviewed_at);
                this.load_since_review(number, review.map(|r| r.commit), head, cx);
                this.line_comments.insert(number, comments);
                cx.notify();
            });
        }));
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

    pub(super) fn render_files(view: &Entity<Self>, number: u64, cx: &App) -> AnyElement {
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
        let worked_out;
        let facts = match this.file_facts.get(&number) {
            Some(facts) if facts.len() == files.len() => facts.as_slice(),
            _ => {
                worked_out = files.iter().map(FileFacts::new).collect::<Vec<_>>();
                worked_out.as_slice()
            }
        };
        let key = this.viewed_key(number);
        let is_viewed = |(file, facts): (&ChangedFile, &FileFacts)| {
            key.as_ref().is_some_and(|key| {
                this.progress
                    .is_viewed_at(key, number, &file.path, &facts.mark)
            })
        };
        let mut comments_by_path: std::collections::HashMap<&str, Vec<&LineComment>> =
            std::collections::HashMap::new();
        for comment in this.line_comments(number) {
            comments_by_path
                .entry(comment.path.as_str())
                .or_default()
                .push(comment);
        }
        let release = view.clone();
        let release_out = view.clone();
        let mut list = div()
            .id("hosted.files")
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_mouse_up(MouseButton::Left, move |_, _, cx| {
                release.update(cx, |this, cx| {
                    if this.picking_lines {
                        this.picking_lines = false;
                        cx.notify();
                    }
                });
            })
            // A drag let go of outside the files ends the picking too, or
            // the comment box would stay hidden.
            .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
                release_out.update(cx, |this, cx| {
                    if this.picking_lines {
                        this.picking_lines = false;
                        cx.notify();
                    }
                });
            })
            // Where the menu a right click on diff lines opens is drawn.
            .child(
                div()
                    .absolute()
                    .size_0()
                    .child(Menu::new(&this.line_menu, "Line actions").context_area(div())),
            )
            .children(Self::render_review_bar(view, number, &theme, cx));
        let viewed_count = files
            .iter()
            .zip(facts)
            .filter(|pair| is_viewed(*pair))
            .count();
        if !files.is_empty() {
            list = list.child(crate::review_progress::render_summary(
                view,
                number,
                viewed_count,
                files.len(),
                cx,
            ));
        }
        for (i, (file, facts)) in files.iter().zip(facts).enumerate() {
            let viewed = is_viewed((file, facts));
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
            let header = div()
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
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(theme.fonts.mono.clone())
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
                );
            if viewed {
                list = list.child(
                    div()
                        .id(("hosted.file", i))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(c.border)
                        .overflow_hidden()
                        .opacity(0.7)
                        .child(header),
                );
                continue;
            }
            let comments = comments_by_path
                .get(file.path.as_str())
                .cloned()
                .unwrap_or_default();
            let mut placed = vec![false; comments.len()];
            let body = match &file.patch {
                Some(patch) => {
                    let mut lines = div()
                        .flex()
                        .flex_col()
                        .py(px(4.))
                        .font_family(theme.fonts.mono.clone())
                        .text_xs();
                    let total = facts.lines;
                    let numbers = facts.numbers.iter().copied();
                    let picked = this.selected_rows(number, &file.path);
                    let rows = patch.lines().zip(numbers).take(PATCH_LINES).enumerate();
                    for (row, (line, (old, new))) in rows {
                        // Hunk headers read as noise: like History's diff,
                        // a hairline between hunks stands in for them.
                        if line.starts_with("@@") {
                            if row > 0 {
                                lines =
                                    lines.child(div().my(px(4.)).h(px(1.)).w_full().bg(c.border));
                            }
                            continue;
                        }
                        let mut here = Vec::new();
                        for (k, comment) in comments.iter().enumerate() {
                            let matches = match (comment.line, comment.old_line) {
                                (Some(n), _) => new == Some(n) && !line.starts_with('-'),
                                (None, Some(n)) => old == Some(n) && line.starts_with('-'),
                                (None, None) => false,
                            };
                            if matches && !placed[k] {
                                placed[k] = true;
                                here.push(*comment);
                            }
                        }
                        let commentable = old.is_some() || new.is_some();
                        let open_here = this.line_target.as_ref().is_some_and(|(n, t)| {
                            *n == number
                                && t.path == file.path
                                && (t.old_line, t.new_line) == (old, new)
                        });
                        let is_picked = picked.is_some_and(|(a, b)| (a..=b).contains(&row));
                        let row_element = div()
                            .id(SharedString::from(format!(
                                "hosted.line.{i}.{}.{}",
                                old.unwrap_or(0),
                                new.unwrap_or(0)
                            )))
                            .px(px(10.))
                            .whitespace_nowrap()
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
                    if total > PATCH_LINES {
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
                .filter(|(_, placed)| !**placed)
                .map(|(c, _)| *c)
                .collect();
            let leftovers = (!unplaced.is_empty()).then(|| {
                let mut rest = div()
                    .flex()
                    .flex_col()
                    .py(px(4.))
                    .border_t_1()
                    .border_color(c.border);
                rest = rest.children(Self::render_threads(view, &unplaced, &theme, cx));
                rest
            });
            list = list.child(
                div()
                    .id(("hosted.file", i))
                    .flex()
                    .flex_col()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(c.border)
                    .overflow_hidden()
                    .child(header)
                    .child(body)
                    .children(leftovers),
            );
        }
        if files.is_empty() {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("No changed files."),
            );
        }
        list.into_any_element()
    }
}
