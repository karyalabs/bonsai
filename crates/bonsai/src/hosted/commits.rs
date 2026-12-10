//! A pull request's commits: reading them, opening one, and drawing the
//! Commits section.

use bonsai_providers::PullCommit;
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled, div,
    prelude::FluentBuilder as _, px,
};

use crate::ui::theme::UiTheme;

use super::{DetailSection, HostedView, display::when, fresh};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Commits {
    Loading,
    Loaded(Vec<PullCommit>),
    Failed(SharedString),
}

impl HostedView {
    /// A pull request's commits, if they have been asked for.
    #[must_use]
    pub fn commits(&self, number: u64) -> Option<&Commits> {
        self.commits.get(&number)
    }

    /// Whether pull request `number` has more commits than the ones
    /// read, which are all that show.
    #[must_use]
    pub fn has_more_commits(&self, number: u64) -> bool {
        self.commits_more.contains(&number)
    }

    pub(super) fn load_commits(&mut self, cx: &mut Context<Self>) {
        if self.section != DetailSection::Commits {
            return;
        }
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        let stamp = self.stamp(item);
        if item.pull.is_none()
            || (self.commits.contains_key(&number)
                && self.is_fresh(number, fresh::Part::Commits, &stamp))
        {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.commits.insert(number, Commits::Failed(error));
                return;
            }
        };
        self.reading(number, fresh::Part::Commits, stamp.clone());
        // Commits already shown stay until the new ones are in.
        if !matches!(self.commits.get(&number), Some(Commits::Loaded(_))) {
            self.commits.insert(number, Commits::Loading);
        }
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .pull_commit_list(&api, &target.full_name, number)
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.is_fresh(number, fresh::Part::Commits, &stamp) {
                    return;
                }
                if result.is_err() && matches!(this.commits.get(&number), Some(Commits::Loaded(_)))
                {
                    return;
                }
                this.commits.insert(
                    number,
                    match result {
                        Ok(listed) => {
                            if listed.more {
                                this.commits_more.insert(number);
                            } else {
                                this.commits_more.remove(&number);
                            }
                            Commits::Loaded(listed.commits)
                        }
                        Err(error) => Commits::Failed(error.to_string().into()),
                    },
                );
                cx.notify();
            });
        }));
    }

    /// Shows a pull request's commit in History when the repository has
    /// it, or on the host when it doesn't.
    pub fn open_commit(&mut self, commit: &PullCommit, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let commit = commit.clone();
        self.opening_commit += 1;
        let opening = self.opening_commit;
        let selected = self.selected;
        // Asking Git runs a process, so not on the main thread. A commit
        // no branch reaches shows in History by way of the pull
        // request's head, when that was fetched.
        let has = cx.background_spawn({
            let sha = commit.sha.clone();
            async move {
                repository.has_commit(&sha).then(|| {
                    selected.and_then(|number| {
                        super::local_head::history_start(&repository, number, &sha)
                    })
                })
            }
        });
        self.tasks.push(cx.spawn(async move |this, cx| {
            let has = has.await;
            let _ = this.update(cx, |this, cx| {
                if this.opening_commit != opening
                    || this.selected != selected
                    || this.section != DetailSection::Commits
                {
                    return;
                }
                match has {
                    Some(from) => this.show_commit(commit.sha, from, cx),
                    // Its pull request is being fetched: it opens once
                    // that is over, here if it came.
                    None if selected.is_some_and(|number| this.wait_for_head(number, &commit)) => {}
                    None => {
                        if let Some(url) = &commit.web_url {
                            cx.open_url(url);
                        }
                    }
                }
            });
        }));
    }

    /// A pull request's commits, oldest first. A commit the repository has
    /// opens in History; one it doesn't opens on the host.
    pub(super) fn render_commits(view: &Entity<Self>, number: u64, cx: &App) -> AnyElement {
        let theme = UiTheme::read(cx);
        let c = &theme.colors;
        let this = view.read(cx);
        let commits = match this.commits(number) {
            None | Some(Commits::Loading) => {
                return div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("Loading commits…")
                    .into_any_element();
            }
            Some(Commits::Failed(error)) => {
                return div()
                    .text_sm()
                    .text_color(c.destructive)
                    .child(error.clone())
                    .into_any_element();
            }
            Some(Commits::Loaded(commits)) if commits.is_empty() => {
                return div()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("No commits.")
                    .into_any_element();
            }
            Some(Commits::Loaded(commits)) => commits,
        };
        let mut list = div()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(c.border)
            .flex_shrink_0()
            .overflow_hidden();
        for (i, commit) in commits.iter().enumerate() {
            let short: String = commit.sha.chars().take(7).collect();
            let meta = if commit.created_at.is_empty() {
                commit.author.clone()
            } else {
                format!("{} · {}", commit.author, when(&commit.created_at))
            };
            let on_open = view.clone();
            let target = commit.clone();
            list = list.child(
                div()
                    .id(("hosted.commit", i))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(12.))
                    .py(px(8.))
                    .when(i > 0, |row| row.border_t_1().border_color(c.border))
                    .cursor_pointer()
                    .hover(|row| row.bg(c.accent))
                    .on_click(move |_, _, cx| {
                        on_open.update(cx, |this, cx| this.open_commit(&target, cx));
                    })
                    .child(
                        lucide(LucideIcon::GitCommitHorizontal)
                            .size(px(14.))
                            .text_color(c.muted_foreground),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().truncate().child(commit.title.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .truncate()
                                    .child(meta),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(theme.fonts.mono.clone())
                            .text_color(c.muted_foreground)
                            .child(short),
                    ),
            );
        }
        // The commits above aren't all the pull request has: as the
        // files say when they aren't all it changes.
        if !this.has_more_commits(number) {
            return list.into_any_element();
        }
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(8.))
            .child(super::stale_note(
                "hosted.commits.more",
                more_commits_note(commits.len()),
                cx,
            ))
            .child(list)
            .into_any_element()
    }
}

/// What says that a pull request has more commits than the `shown` ones
/// that were read.
fn more_commits_note(shown: usize) -> String {
    let commits = if shown == 1 { "commit" } else { "commits" };
    format!(
        "Not all commits shown. This pull request has more than the {} {commits} here. Open in Browser to see the rest.",
        crate::ui::grouped(shown)
    )
}
