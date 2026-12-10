//! What's Only on This Mac: across open, pinned and recent repositories,
//! the commits no remote has, stashes and uncommitted changes, judged by
//! each one's last fetch. What a lost laptop would take with it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use bonsai_git::{CancelToken, Git, OnlyHere, Repository};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    px,
};

use crate::{
    activity_panel::ago,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        theme::UiTheme,
    },
};

/// At most this many repositories are read at once.
const AT_ONCE: usize = 4;

pub enum OnlyHereEvent {
    /// Open this repository in a tab.
    Open(PathBuf),
    /// The user dismissed the dialog.
    Done,
}

/// One repository's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepositoryCheck {
    Checked(OnlyHere),
    /// Why Git couldn't read it.
    Failed(String),
}

/// Reads each repository at `paths`, [`AT_ONCE`] at a time. Folders that
/// are gone, and ones sharing a Git folder with an earlier path, are left
/// out. Results are in the order given.
#[must_use]
pub fn check_repositories(
    git: &Git,
    paths: &[PathBuf],
    cancel: &CancelToken,
) -> Vec<(PathBuf, RepositoryCheck)> {
    let mut seen = HashSet::new();
    let mut claimed: Vec<(PathBuf, Result<Repository, String>)> = Vec::new();
    for path in paths {
        if !path.exists() {
            continue;
        }
        match Repository::open(git, path) {
            Ok(repository) => {
                let common = repository.common_dir();
                if seen.insert(std::fs::canonicalize(&common).unwrap_or(common)) {
                    claimed.push((path.clone(), Ok(repository)));
                }
            }
            Err(error) => claimed.push((path.clone(), Err(error.to_string()))),
        }
    }
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<RepositoryCheck>>> =
        claimed.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..AT_ONCE.min(claimed.len()) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some((_, claim)) = claimed.get(index) else {
                        return;
                    };
                    if cancel.is_cancelled() {
                        return;
                    }
                    let check = match claim {
                        Ok(repository) => match repository.only_here(Some(cancel)) {
                            Ok(found) => RepositoryCheck::Checked(found),
                            Err(error) => RepositoryCheck::Failed(error.to_string()),
                        },
                        Err(error) => RepositoryCheck::Failed(error.clone()),
                    };
                    if let Ok(mut slot) = results[index].lock() {
                        *slot = Some(check);
                    }
                }
            });
        }
    });
    claimed
        .into_iter()
        .zip(results)
        .filter_map(|((path, _), slot)| Some((path, slot.into_inner().ok().flatten()?)))
        .collect()
}

/// The lines saying what's only in one repository.
#[must_use]
pub fn describe(found: &OnlyHere) -> Vec<String> {
    let mut lines = Vec::new();
    if found.has_remote {
        for branch in &found.branches {
            let commits = match branch.commits {
                1 => "1 commit".to_owned(),
                n => format!("{n} commits"),
            };
            lines.push(if branch.no_upstream {
                format!("{}: {commits}, never pushed", branch.name)
            } else {
                format!("{}: {commits} not pushed", branch.name)
            });
        }
        if found.unchecked > 0 {
            lines.push(format!("{} more branches not checked", found.unchecked));
        }
    } else {
        lines.push("No remote: all of its history is only here.".to_owned());
    }
    match found.stashes {
        0 => {}
        1 => lines.push("1 stash".to_owned()),
        n => lines.push(format!("{n} stashes")),
    }
    let changes = match (found.changed, found.untracked) {
        (0, 0) => None,
        (1, 0) => Some("1 changed file".to_owned()),
        (n, 0) => Some(format!("{n} changed files")),
        (0, 1) => Some("1 new file".to_owned()),
        (0, u) => Some(format!("{u} new files")),
        (n, u) => Some(format!(
            "{n} changed {}, {u} new",
            if n == 1 { "file" } else { "files" }
        )),
    };
    lines.extend(changes.map(|changes| format!("{changes}, not committed")));
    lines
}

fn fetched_when(found: &OnlyHere) -> Option<String> {
    if !found.has_remote {
        return None;
    }
    Some(
        found
            .last_fetch
            .and_then(|secs| u64::try_from(secs).ok())
            .map_or_else(
                || "Never fetched".to_owned(),
                |secs| {
                    format!(
                        "Fetched {}",
                        ago(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
                    )
                },
            ),
    )
}

enum Status {
    Checking,
    Ready(Vec<(PathBuf, RepositoryCheck)>),
}

pub struct OnlyHereDialog {
    git: Git,
    paths: Vec<PathBuf>,
    status: Status,
    cancel: CancelToken,
}

impl EventEmitter<OnlyHereEvent> for OnlyHereDialog {}

impl Drop for OnlyHereDialog {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl OnlyHereDialog {
    pub fn new(git: Git, paths: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            git,
            paths,
            status: Status::Checking,
            cancel: CancelToken::new(),
        };
        this.check(cx);
        this
    }

    /// Reads every repository again.
    pub fn check(&mut self, cx: &mut Context<Self>) {
        self.cancel.cancel();
        self.cancel = CancelToken::new();
        self.status = Status::Checking;
        cx.notify();
        let (git, paths, cancel) = (self.git.clone(), self.paths.clone(), self.cancel.clone());
        let task = cx.background_spawn(async move { check_repositories(&git, &paths, &cancel) });
        let cancel = self.cancel.clone();
        cx.spawn(async move |this, cx| {
            let results = task.await;
            if cancel.is_cancelled() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.status = Status::Ready(results);
                cx.notify();
            });
        })
        .detach();
    }

    /// Every repository read, with what's only in it.
    #[must_use]
    pub fn results(&self) -> &[(PathBuf, RepositoryCheck)] {
        match &self.status {
            Status::Ready(results) => results,
            Status::Checking => &[],
        }
    }

    /// The repositories with something only here, or that couldn't be read.
    #[must_use]
    pub fn at_risk(&self) -> Vec<&(PathBuf, RepositoryCheck)> {
        self.results()
            .iter()
            .filter(|(_, check)| match check {
                RepositoryCheck::Checked(found) => !found.is_empty(),
                RepositoryCheck::Failed(_) => true,
            })
            .collect()
    }
}

fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn home_relative(path: &Path) -> String {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .and_then(|home| {
            path.strip_prefix(home)
                .ok()
                .map(|rest| format!("~/{}", rest.display()))
        })
        .unwrap_or_else(|| path.display().to_string())
}

impl Render for OnlyHereDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let muted = |text: String| {
            div()
                .text_sm()
                .text_color(c.muted_foreground)
                .child(text)
                .into_any_element()
        };
        let checking = matches!(self.status, Status::Checking);
        let body = if checking {
            muted(match self.paths.len() {
                1 => "Checking 1 repository…".to_owned(),
                n => format!("Checking {n} repositories…"),
            })
        } else {
            let at_risk: Vec<(PathBuf, RepositoryCheck)> =
                self.at_risk().into_iter().cloned().collect();
            let safe = self.results().len() - at_risk.len();
            let safe_line = match safe {
                0 => None,
                1 => Some("1 other repository has everything on a remote.".to_owned()),
                n => Some(format!(
                    "{n} other repositories have everything on a remote."
                )),
            };
            if at_risk.is_empty() {
                muted(if self.results().is_empty() {
                    "No repositories to check. Open, pin or clone one first.".to_owned()
                } else {
                    "Everything is on a remote: every branch is pushed, with no stashes or uncommitted changes.".to_owned()
                })
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("only-here.list")
                            .max_h(px(400.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .children(at_risk.into_iter().enumerate().map(|(i, (path, check))| {
                                let (lines, fetched, failed) = match &check {
                                    RepositoryCheck::Checked(found) => {
                                        (describe(found), fetched_when(found), false)
                                    }
                                    RepositoryCheck::Failed(error) => (
                                        vec![format!(
                                            "Couldn't check: {}",
                                            error.lines().next().unwrap_or_default()
                                        )],
                                        None,
                                        true,
                                    ),
                                };
                                let mut location = home_relative(&path);
                                if let Some(fetched) = fetched {
                                    location = format!("{location} · {fetched}");
                                }
                                let name = display_name(&path);
                                div()
                                    .flex()
                                    .items_start()
                                    .gap(px(10.))
                                    .py(px(10.))
                                    .border_b_1()
                                    .border_color(c.border)
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .truncate()
                                                    .child(name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .truncate()
                                                    .text_color(c.muted_foreground)
                                                    .child(location),
                                            )
                                            .children(lines.into_iter().map(|line| {
                                                div()
                                                    .text_xs()
                                                    .when(failed, |line| {
                                                        line.text_color(c.destructive)
                                                    })
                                                    .child(line)
                                            })),
                                    )
                                    .child(
                                        Button::new(("only-here.open", i))
                                            .variant(ButtonVariant::Outline)
                                            .size(ButtonSize::Sm)
                                            .label("Open")
                                            .aria_label(SharedString::from(format!("Open {name}")))
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(OnlyHereEvent::Open(path.clone()));
                                            })),
                                    )
                            })),
                    )
                    .when_some(safe_line, |column, line| {
                        column.child(div().text_xs().text_color(c.muted_foreground).child(line))
                    })
                    .into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(dialog_title("only-here.title", cx).child("What's Only on This Mac"))
            .child(dialog_description("only-here.description", cx).child(
                "Work in your open, pinned and recent repositories that no remote has: commits on no remote branch, stashes and uncommitted changes. It goes by what each repository last fetched, so fetch first for an up-to-date answer.",
            ))
            .child(body)
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("only-here.again")
                            .variant(ButtonVariant::Outline)
                            .label("Check Again")
                            .disabled(checking)
                            .on_click(cx.listener(|this, _, _, cx| this.check(cx))),
                    )
                    .child(
                        Button::new("only-here.close")
                            .label("Close")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(OnlyHereEvent::Done))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bonsai_git::UnpushedBranch;

    #[test]
    fn says_what_is_only_here() {
        let found = OnlyHere {
            has_remote: true,
            branches: vec![
                UnpushedBranch {
                    name: "idea".into(),
                    commits: 1,
                    no_upstream: true,
                },
                UnpushedBranch {
                    name: "main".into(),
                    commits: 3,
                    no_upstream: false,
                },
            ],
            stashes: 2,
            changed: 1,
            untracked: 4,
            ..OnlyHere::default()
        };
        assert_eq!(
            describe(&found),
            [
                "idea: 1 commit, never pushed",
                "main: 3 commits not pushed",
                "2 stashes",
                "1 changed file, 4 new, not committed",
            ]
        );
        let alone = OnlyHere {
            untracked: 1,
            ..OnlyHere::default()
        };
        assert_eq!(
            describe(&alone),
            [
                "No remote: all of its history is only here.",
                "1 new file, not committed"
            ]
        );
        assert_eq!(fetched_when(&found).as_deref(), Some("Never fetched"));
    }
}
