//! Compare Branch Versions: the current branch against itself before a
//! rebase, amend or reset, or against its diverged upstream, commit by
//! commit (CONTEXT.md: Branch version). The same dialog reviews a remote
//! branch since you last looked at it, or since an earlier fetch.

use std::time::{Duration, SystemTime};

use bonsai_git::{BranchVersion, Head, VersionChange, VersionCommit};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::Rgba;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled, Task,
    Window, div, px,
};

use crate::{
    activity_panel::ago,
    repository::RepositoryModel,
    sync_bar::main_base,
    ui::{
        CodeText as _,
        button::{Button, ButtonSize, ButtonVariant, style_button},
        dialog::{dialog_description, dialog_footer, dialog_title},
        menu::{Menu, MenuItem, MenuState},
        theme::UiTheme,
    },
};

pub enum BranchVersionsEvent {
    Done,
}

enum Status<T> {
    Loading,
    Ready(T),
    Failed(SharedString),
}

pub struct BranchVersionsDialog {
    model: Entity<RepositoryModel>,
    branch: Option<String>,
    /// Set when reviewing a remote branch (`branch` is then its name,
    /// such as `origin/feature`) rather than the current branch.
    remote: bool,
    /// What reading the remote branch's versions found.
    seen: Option<Seen>,
    /// A comparison has been shown, so Done can remember it as reviewed.
    shown: bool,
    /// Where both versions branched off, such as `origin/main`.
    onto: Option<String>,
    versions: Status<Vec<BranchVersion>>,
    chosen: usize,
    commits: Status<Vec<VersionCommit>>,
    /// The changed commit whose interdiff is open.
    expanded: Option<usize>,
    menu: Entity<MenuState>,
    load: Option<Task<()>>,
}

/// What reading a remote branch's versions found.
struct Seen {
    /// Its tip then: what the versions are compared with, and what Done
    /// remembers as looked at.
    tip: bonsai_git::Oid,
    /// You last looked at it where it is now.
    nothing_new: bool,
    /// You looked at it before, wherever it was.
    looked_before: bool,
}

impl EventEmitter<BranchVersionsEvent> for BranchVersionsDialog {}

/// `2 changed · 1 new · 1 dropped · 3 the same`.
#[must_use]
pub fn tally(commits: &[VersionCommit]) -> String {
    let count = |change| commits.iter().filter(|c| c.change == change).count();
    let parts: Vec<String> = [
        (VersionChange::Changed, "changed"),
        (VersionChange::Added, "new"),
        (VersionChange::Dropped, "dropped"),
        (VersionChange::Same, "the same"),
    ]
    .into_iter()
    .filter_map(|(change, word)| {
        let n = count(change);
        (n > 0).then(|| format!("{n} {word}"))
    })
    .collect();
    if parts.is_empty() {
        "No commits in either version".to_owned()
    } else {
        parts.join(" · ")
    }
}

impl BranchVersionsDialog {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let (branch, upstream, onto) = model
            .read(cx)
            .snapshot()
            .and_then(|snapshot| {
                let Head::Branch { name, .. } = &snapshot.head else {
                    return None;
                };
                let upstream = snapshot
                    .branches
                    .iter()
                    .find(|b| &b.name == name)
                    .and_then(|b| b.upstream.as_ref())
                    .filter(|u| !u.gone)
                    .map(|u| u.name.clone());
                Some((name.clone(), upstream, main_base(snapshot, name)))
            })
            .map_or((None, None, None), |(b, u, o)| (Some(b), u, o));
        let mut this = Self {
            model,
            branch,
            remote: false,
            seen: None,
            shown: false,
            onto,
            versions: Status::Loading,
            chosen: 0,
            commits: Status::Loading,
            expanded: None,
            menu: cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(320.))),
            load: None,
        };
        this.load_versions(upstream, cx);
        this
    }

    /// Reviews `remote_branch` (such as `origin/feature`) against where it
    /// was when you last looked, or an earlier fetch.
    pub fn for_remote(
        model: Entity<RepositoryModel>,
        remote_branch: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let onto = model.read(cx).snapshot().and_then(|snapshot| {
            let (remote, name) = snapshot
                .remote_branches
                .iter()
                .find(|r| format!("{}/{}", r.remote, r.name) == remote_branch)
                .map(|r| (r.remote.as_str(), r.name.as_str()))
                // Not in the snapshot yet: just fetched.
                .or_else(|| remote_branch.split_once('/'))?;
            // Without a local main, the remote's default branch.
            main_base(snapshot, name)
                .or_else(|| {
                    snapshot
                        .remote_heads
                        .get(remote)
                        .map(|head| format!("{remote}/{head}"))
                })
                .filter(|base| *base != remote_branch)
        });
        let mut this = Self {
            model,
            branch: Some(remote_branch),
            remote: true,
            seen: None,
            shown: false,
            onto,
            versions: Status::Loading,
            chosen: 0,
            commits: Status::Loading,
            expanded: None,
            menu: cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(320.))),
            load: None,
        };
        this.load_versions(None, cx);
        this
    }

    /// The remote branch being reviewed, such as `origin/feature`.
    #[must_use]
    pub fn remote_branch(&self) -> Option<&str> {
        self.branch.as_deref().filter(|_| self.remote)
    }

    /// Whether you last looked at the remote branch where it is now.
    #[must_use]
    pub fn nothing_new(&self) -> bool {
        self.seen.as_ref().is_some_and(|seen| seen.nothing_new)
    }

    /// The branch being compared, as a full ref.
    fn full_ref(&self) -> Option<String> {
        let branch = self.branch.as_ref()?;
        Some(if self.remote {
            self.seen.as_ref().map(|seen| &seen.tip).map_or_else(
                || format!("refs/remotes/{branch}"),
                |tip| tip.as_str().to_owned(),
            )
        } else {
            format!("refs/heads/{branch}")
        })
    }

    /// Closes the dialog; a reviewed remote branch is remembered as looked
    /// at where it was shown.
    pub fn done(&mut self, cx: &mut Context<Self>) {
        // Only what was actually shown counts as looked at.
        let shown = match &self.versions {
            Status::Ready(versions) => versions.is_empty() || self.nothing_new() || self.shown,
            _ => false,
        };
        if shown
            && let (Some(branch), Some(tip)) = (
                self.remote_branch(),
                self.seen.as_ref().map(|seen| seen.tip.clone()),
            )
        {
            let branch = branch.to_owned();
            let repository = self.model.read(cx).repository().clone();
            cx.background_spawn(async move {
                // Not remembering only means the next review starts from an
                // earlier fetch.
                let _ = repository.mark_looked(&branch, &tip);
            })
            .detach();
        }
        cx.emit(BranchVersionsEvent::Done);
    }

    fn load_versions(&mut self, upstream: Option<String>, cx: &mut Context<Self>) {
        let Some(branch) = self.branch.clone() else {
            self.versions = Status::Failed("Switch to a branch to compare its versions.".into());
            return;
        };
        let repository = self.model.read(cx).repository().clone();
        let remote = self.remote;
        let task = cx.background_spawn(async move {
            if remote {
                repository.remote_branch_versions(&branch).map(|found| {
                    let seen = Seen {
                        tip: found.tip,
                        nothing_new: found.nothing_new,
                        looked_before: found.looked_before,
                    };
                    (found.versions, Some(seen))
                })
            } else {
                repository
                    .branch_versions(&branch, upstream.as_deref())
                    .map(|versions| (versions, None))
            }
        });
        self.load = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((versions, seen)) => {
                        if seen.is_some() {
                            this.seen = seen;
                        }
                        this.versions = Status::Ready(versions);
                        this.rebuild_menu(cx);
                        if !this.nothing_new() {
                            this.choose(0, cx);
                        }
                    }
                    Err(error) => this.versions = Status::Failed(error.to_string().into()),
                }
                cx.notify();
            });
        }));
    }

    #[must_use]
    pub fn versions(&self) -> &[BranchVersion] {
        match &self.versions {
            Status::Ready(versions) => versions,
            _ => &[],
        }
    }

    #[must_use]
    pub fn commits(&self) -> &[VersionCommit] {
        match &self.commits {
            Status::Ready(commits) => commits,
            _ => &[],
        }
    }

    /// Compares the branch with its `index`th earlier version.
    pub fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(old), Some(new)) = (
            self.versions()
                .get(index)
                .map(|v| v.oid.as_str().to_owned()),
            self.full_ref(),
        ) else {
            return;
        };
        self.chosen = index;
        self.expanded = None;
        self.commits = Status::Loading;
        let onto = self.onto.clone();
        let repository = self.model.read(cx).repository().clone();
        let task =
            cx.background_spawn(
                async move { repository.compare_versions(&old, &new, onto.as_deref()) },
            );
        self.load = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.commits = match result {
                    Ok(commits) => {
                        this.shown = true;
                        // Open the first changed commit.
                        this.expanded = commits
                            .iter()
                            .position(|c| c.change == VersionChange::Changed);
                        Status::Ready(commits)
                    }
                    Err(error) => Status::Failed(error.to_string().into()),
                };
                cx.notify();
            });
        }));
        self.rebuild_menu(cx);
        cx.notify();
    }

    pub fn toggle(&mut self, index: usize, cx: &mut Context<Self>) {
        self.expanded = if self.expanded == Some(index) {
            None
        } else {
            Some(index)
        };
        cx.notify();
    }

    fn rebuild_menu(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let items: Vec<MenuItem> = self
            .versions()
            .iter()
            .enumerate()
            .map(|(index, version)| {
                let this = this.clone();
                MenuItem::new(("branch-versions.version", index), label(version))
                    .description(format!("{} · {}", version.oid.short(), when(version)))
                    .checked(index == self.chosen)
                    .on_click(move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| this.choose(index, cx));
                    })
            })
            .collect();
        self.menu.update(cx, |menu, cx| menu.set_items(items, cx));
    }

    fn render_commit(
        &self,
        index: usize,
        commit: &VersionCommit,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let (word, color): (&'static str, Rgba) = match commit.change {
            VersionChange::Same => ("Same", c.muted_foreground),
            VersionChange::Changed => ("Changed", c.warning),
            VersionChange::Added => ("New", c.success),
            VersionChange::Dropped => ("Dropped", c.destructive),
        };
        let changed = commit.change == VersionChange::Changed;
        let open = changed && self.expanded == Some(index);
        let ids = match (&commit.old, &commit.new) {
            (Some(old), Some(new)) if old == new => old.clone(),
            (Some(old), Some(new)) => format!("{old} → {new}"),
            (Some(old), None) => old.clone(),
            (None, Some(new)) => new.clone(),
            (None, None) => String::new(),
        };
        let row = div()
            .id(("branch-versions.commit", index))
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .py(px(6.))
            .rounded(px(6.))
            .when(changed, |row| {
                row.cursor_pointer()
                    .hover(|s| s.bg(c.accent))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(index, cx)))
            })
            .child(div().w(px(14.)).flex_shrink_0().when(changed, |d| {
                d.child(
                    lucide(if open {
                        LucideIcon::ChevronDown
                    } else {
                        LucideIcon::ChevronRight
                    })
                    .size(px(14.))
                    .text_color(c.muted_foreground),
                )
            }))
            .child(
                div().flex_shrink_0().w(px(64.)).flex().child(
                    div()
                        .px(px(6.))
                        .rounded(px(999.))
                        .bg(gpui_kit::Hsla::from(color).opacity(0.15))
                        .text_color(color)
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .child(word),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .when(commit.change == VersionChange::Dropped, |d| {
                        d.line_through().text_color(c.muted_foreground)
                    })
                    .child(commit.summary.clone()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .font_family(theme.fonts.mono.clone())
                    .text_color(c.muted_foreground)
                    .child(ids),
            );
        div()
            .flex()
            .flex_col()
            .child(row)
            .when(open, |d| d.child(interdiff(&commit.interdiff, &theme)))
    }
}

/// A changed commit's diff of diffs: lines its new version adds are
/// green, ones it no longer has red, the rest muted.
fn interdiff(text: &str, theme: &UiTheme) -> impl IntoElement + use<> {
    let c = &theme.colors;
    let lines: Vec<(String, Rgba)> = text
        .lines()
        .map(|line| {
            let color = if line.starts_with("@@") || line.starts_with("##") {
                c.info
            } else if line.starts_with('+') {
                c.success
            } else if line.starts_with('-') {
                c.destructive
            } else {
                c.muted_foreground
            };
            (line.to_owned(), color)
        })
        .collect();
    div()
        .id("branch-versions.interdiff")
        .ml(px(30.))
        .mr(px(8.))
        .mb(px(6.))
        .p(px(8.))
        .max_h(px(220.))
        .overflow_y_scroll()
        .rounded(px(6.))
        .bg(c.muted)
        .code_font(&theme.fonts.mono)
        .text_xs()
        .children(
            lines
                .into_iter()
                .map(|(line, color)| div().text_color(color).child(line)),
        )
}

fn label(version: &BranchVersion) -> String {
    match version.time {
        None => format!("On {}", version.label),
        Some(_) => version.label.clone(),
    }
}

fn when(version: &BranchVersion) -> String {
    version
        .time
        .and_then(|t| u64::try_from(t).ok())
        .map_or_else(
            || "its upstream".to_owned(),
            |secs| ago(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)),
        )
}

impl Render for BranchVersionsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let muted = |text: SharedString| {
            div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child(text)
                .into_any_element()
        };
        let body = match (&self.versions, &self.commits) {
            (Status::Failed(error), _) | (Status::Ready(_), Status::Failed(error)) => div()
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone())
                .into_any_element(),
            (Status::Loading, _) => muted("Reading the branch's reflog…".into()),
            (Status::Ready(_), _) if self.nothing_new() => muted(
                format!(
                    "Nothing new on {} since you last looked.",
                    self.branch.as_deref().unwrap_or_default()
                )
                .into(),
            ),
            (Status::Ready(versions), _) if versions.is_empty() && self.seen.as_ref().is_some_and(|seen| seen.looked_before) => muted(
                format!(
                    "{} was rewritten or cleaned up since you last looked, so there's nothing left to compare with. Choose Done to start from here.",
                    self.branch.as_deref().unwrap_or_default()
                )
                .into(),
            ),
            (Status::Ready(versions), _) if versions.is_empty() && self.remote => muted(
                format!(
                    "There's no earlier version of {} to compare with yet. Choose Done to start from here, and next time you'll see what changed since.",
                    self.branch.as_deref().unwrap_or_default()
                )
                .into(),
            ),
            (Status::Ready(versions), _) if versions.is_empty() => muted(
                "This branch hasn't been rebased, amended or reset, and matches its upstream, so there's no other version to compare.".into(),
            ),
            (Status::Ready(_), Status::Loading) => muted("Comparing…".into()),
            (Status::Ready(_), Status::Ready(commits)) => {
                let rows: Vec<_> = commits
                    .iter()
                    .enumerate()
                    .map(|(i, commit)| self.render_commit(i, commit, cx).into_any_element())
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(tally(commits)),
                    )
                    .child(
                        div()
                            .id("branch-versions.list")
                            .max_h(px(380.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .children(rows),
                    )
                    .into_any_element()
            }
        };
        let version = self
            .versions()
            .get(self.chosen)
            .filter(|_| !self.nothing_new());
        let picker = version.map(|version| {
            let style = theme.clone();
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_sm()
                .child(div().text_color(c.muted_foreground).child(format!(
                    "{} now, compared with",
                    self.branch.as_deref().unwrap_or_default()
                )))
                .child(
                    Menu::new(&self.menu, "Earlier version")
                        .trigger_style_with(move |button| {
                            style_button(
                                button,
                                false,
                                ButtonVariant::Outline,
                                ButtonSize::Sm,
                                &style,
                            )
                        })
                        .trigger(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(label(version))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(c.muted_foreground)
                                        .child(when(version)),
                                )
                                .child(
                                    lucide(LucideIcon::ChevronDown)
                                        .size(px(12.))
                                        .text_color(c.muted_foreground),
                                ),
                        ),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(dialog_title("branch-versions.title", cx).child(if self.remote {
                "Review Since Last Look"
            } else {
                "Compare Branch Versions"
            }))
            .child(dialog_description("branch-versions.description", cx).child(if self.remote {
                "What's new or rewritten on this branch since you last looked, or since an earlier fetch. Open a changed commit to see what's different in it. Done remembers this version as reviewed."
            } else {
                "How each commit changed since a rebase, amend or reset, or against the branch's upstream after a force-push. Open a changed commit to see what's different in it."
            }))
            .when_some(picker, gpui_kit::ParentElement::child)
            .child(body)
            .child(
                dialog_footer(cx).child(
                    Button::new("branch-versions.done")
                        .label("Done")
                        .on_click(cx.listener(|this, _, _, cx| this.done(cx))),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tallies_how_commits_changed() {
        let commit = |change| VersionCommit {
            change,
            old: None,
            new: None,
            summary: String::new(),
            interdiff: String::new(),
        };
        assert_eq!(
            tally(&[
                commit(VersionChange::Same),
                commit(VersionChange::Changed),
                commit(VersionChange::Same),
                commit(VersionChange::Dropped),
            ]),
            "1 changed · 1 dropped · 2 the same"
        );
        assert_eq!(tally(&[]), "No commits in either version");
    }
}
