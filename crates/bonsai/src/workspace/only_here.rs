//! What's Only on This Mac: across open, pinned and recent repositories,
//! the commits no remote has, stashes and uncommitted changes, judged by
//! each one's last fetch. What a lost laptop would take with it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use bonsai_git::{CancelToken, Git, OnlyHere, Repository, Upstream};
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

/// What [`check_repositories`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checked {
    /// Each repository read, in the order given.
    pub results: Vec<(PathBuf, RepositoryCheck)>,
    /// Folders that are gone, such as on a drive not connected.
    pub missing: Vec<PathBuf>,
}

/// Reads each repository at `paths`, [`AT_ONCE`] at a time. Ones sharing a
/// Git folder with an earlier path are left out, since every worktree is
/// read with its repository.
#[must_use]
pub fn check_repositories(git: &Git, paths: &[PathBuf], cancel: &CancelToken) -> Checked {
    let mut seen = HashSet::new();
    let mut missing = Vec::new();
    let mut claimed: Vec<(PathBuf, Result<Repository, String>)> = Vec::new();
    for path in paths {
        if cancel.is_cancelled() {
            break;
        }
        if !path.exists() {
            if !missing.contains(path) {
                missing.push(path.clone());
            }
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
    let results = claimed
        .into_iter()
        .zip(results)
        .filter_map(|((path, _), slot)| Some((path, slot.into_inner().ok().flatten()?)))
        .collect();
    Checked { results, missing }
}

/// The lines saying what's only in one repository. `root` is the path it
/// was opened at, which needs no name of its own among its worktrees.
#[must_use]
pub fn describe(found: &OnlyHere, root: &Path) -> Vec<String> {
    let commits = |n: usize| match n {
        1 => "1 commit".to_owned(),
        n => format!("{n} commits"),
    };
    let mut lines = Vec::new();
    if found.has_remote {
        for branch in &found.branches {
            let n = commits(branch.commits);
            lines.push(match branch.upstream {
                Upstream::Tracking => format!("{}: {n} not pushed", branch.name),
                Upstream::None => format!("{}: {n}, no remote branch", branch.name),
                Upstream::Gone => format!("{}: {n}, its remote branch was deleted", branch.name),
            });
        }
        match found.unchecked {
            0 => {}
            1 => lines.push("1 older branch not checked".to_owned()),
            n => lines.push(format!("{n} older branches not checked")),
        }
        if !found.unfetched.is_empty() {
            lines.push(format!(
                "Can't tell what {} has: none of its branches were fetched here",
                found.unfetched.join(" or ")
            ));
        }
        if found.tagged > 0 {
            lines.push(format!("{} only tags point to", commits(found.tagged)));
        }
    } else if found.local_remotes.is_empty() {
        lines.push("No remote: all of its history is only here".to_owned());
    } else {
        lines.push(format!(
            "Its only {}, not a server: all of its history is only here",
            match found.local_remotes.as_slice() {
                [one] => format!("remote, {one}, is a folder"),
                _ => "remotes are folders".to_owned(),
            }
        ));
    }
    match found.stashes {
        0 => {}
        1 => lines.push("1 stash".to_owned()),
        n => lines.push(format!("{n} stashes")),
    }
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    for work in &found.worktrees {
        let path = std::fs::canonicalize(&work.path).unwrap_or_else(|_| work.path.clone());
        let label = |line: String| {
            if path == root {
                line
            } else {
                format!("Worktree {}: {line}", home_relative(&work.path))
            }
        };
        if let Some(error) = &work.error {
            lines.push(label(format!("Couldn't check its changes: {error}")));
            continue;
        }
        let mut parts = Vec::new();
        if work.detached > 0 {
            parts.push(format!("{} on no branch", commits(work.detached)));
        }
        match work.changed {
            0 => {}
            1 => parts.push("1 changed file".to_owned()),
            n => parts.push(format!("{n} changed files")),
        }
        match work.untracked {
            0 => {}
            1 => parts.push("1 new file or folder".to_owned()),
            n => parts.push(format!("{n} new files or folders")),
        }
        let mut line = parts.join(", ");
        if work.detached == 0 {
            line.push_str(", not committed");
        }
        lines.push(label(line));
    }
    lines
}

fn updated_when(found: &OnlyHere) -> Option<String> {
    if !found.has_remote {
        return None;
    }
    Some(
        found
            .last_update
            .and_then(|secs| u64::try_from(secs).ok())
            .map_or_else(
                || "Never fetched".to_owned(),
                |secs| {
                    format!(
                        "Remote branches updated {}",
                        ago(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
                    )
                },
            ),
    )
}

enum Status {
    Checking,
    Ready(Checked),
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
            Status::Ready(checked) => &checked.results,
            Status::Checking => &[],
        }
    }

    /// Folders that are gone.
    #[must_use]
    pub fn missing(&self) -> &[PathBuf] {
        match &self.status {
            Status::Ready(checked) => &checked.missing,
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

pub(crate) fn home_relative(path: &Path) -> String {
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
                0 => "Checking…".to_owned(),
                1 => "Checking 1 repository…".to_owned(),
                n => format!("Checking {n} repositories…"),
            })
        } else {
            let at_risk: Vec<(PathBuf, RepositoryCheck)> =
                self.at_risk().into_iter().cloned().collect();
            let safe = self.results().len() - at_risk.len();
            let failed = at_risk
                .iter()
                .filter(|(_, check)| matches!(check, RepositoryCheck::Failed(_)))
                .count();
            let with_work = at_risk.len() - failed;
            let mut notes: Vec<String> = Vec::new();
            if !at_risk.is_empty() {
                match safe {
                    0 => {}
                    1 => notes.push("1 other repository has nothing only here.".to_owned()),
                    n => notes.push(format!("{n} other repositories have nothing only here.")),
                }
            }
            match self.missing() {
                [] => {}
                [one] => notes.push(format!("Couldn't find {}.", home_relative(one))),
                many => notes.push(format!(
                    "Couldn't find {} repositories, such as ones on a drive that isn't connected.",
                    many.len()
                )),
            }
            let unchecked_note = "Ignored files, local settings and hooks aren't checked.";
            if at_risk.is_empty() {
                muted(match self.results().len() {
                    0 if self.missing().is_empty() => {
                        "No repositories to check. Open, pin or clone one first.".to_owned()
                    }
                    0 => notes.join(" "),
                    n => format!(
                        "No unpushed commits, stashes or uncommitted changes in {}. {}",
                        if n == 1 {
                            "1 repository".to_owned()
                        } else {
                            format!("{n} repositories")
                        },
                        notes
                            .iter()
                            .map(String::as_str)
                            .chain([unchecked_note])
                            .collect::<Vec<_>>()
                            .join(" ")
                    ),
                })
            } else {
                notes.push(unchecked_note.to_owned());
                let mut headline = match with_work {
                    0 => String::new(),
                    1 => "1 repository has work only on this Mac.".to_owned(),
                    n => format!("{n} repositories have work only on this Mac."),
                };
                if failed > 0 {
                    headline = format!("{headline} {failed} couldn't be checked.");
                }
                let headline = headline.trim().to_owned();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(headline),
                    )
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
                                        (describe(found, &path), updated_when(found), false)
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
                                            .aria_label(SharedString::from(format!(
                                                "Open {name} at {}",
                                                path.display()
                                            )))
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(OnlyHereEvent::Open(path.clone()));
                                            })),
                                    )
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(notes.join(" ")),
                    )
                    .into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(dialog_title("only-here.title", cx).child("What's Only on This Mac"))
            .child(dialog_description("only-here.description", cx).child(
                "Work in your open, pinned and recent repositories that no remote has: commits on no remote branch, stashes and uncommitted changes in every worktree. It goes by what each repository last fetched, so fetch first for an up-to-date answer.",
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
    use bonsai_git::{UnpushedBranch, WorktreeWork};

    #[test]
    fn says_what_is_only_here() {
        let root = PathBuf::from("/nowhere/mill");
        let found = OnlyHere {
            has_remote: true,
            branches: vec![
                UnpushedBranch {
                    name: "idea".into(),
                    commits: 1,
                    upstream: Upstream::None,
                },
                UnpushedBranch {
                    name: "main".into(),
                    commits: 3,
                    upstream: Upstream::Tracking,
                },
                UnpushedBranch {
                    name: "fix".into(),
                    commits: 2,
                    upstream: Upstream::Gone,
                },
            ],
            unchecked: 4,
            tagged: 1,
            stashes: 2,
            worktrees: vec![
                WorktreeWork {
                    path: root.clone(),
                    detached: 0,
                    changed: 1,
                    untracked: 4,
                    error: None,
                },
                WorktreeWork {
                    path: PathBuf::from("/nowhere/mill-review"),
                    detached: 2,
                    changed: 0,
                    untracked: 0,
                    error: None,
                },
            ],
            last_update: None,
            local_remotes: Vec::new(),
            unfetched: vec!["upstream".into()],
        };
        assert_eq!(
            describe(&found, &root),
            [
                "idea: 1 commit, no remote branch",
                "main: 3 commits not pushed",
                "fix: 2 commits, its remote branch was deleted",
                "4 older branches not checked",
                "Can't tell what upstream has: none of its branches were fetched here",
                "1 commit only tags point to",
                "2 stashes",
                "1 changed file, 4 new files or folders, not committed",
                "Worktree /nowhere/mill-review: 2 commits on no branch",
            ]
        );
        assert_eq!(updated_when(&found).as_deref(), Some("Never fetched"));
        let alone = OnlyHere {
            local_remotes: vec!["backup".into()],
            ..OnlyHere::default()
        };
        assert_eq!(
            describe(&alone, &root),
            ["Its only remote, backup, is a folder, not a server: all of its history is only here"]
        );
        assert_eq!(updated_when(&alone), None);
    }

    #[test]
    fn checks_each_repository_once_and_notes_missing_ones() {
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let mill = dir.path().join("mill");
        git.run(&git.command(["init", "-q", mill.to_str().unwrap()]))
            .unwrap();
        let gone = dir.path().join("gone");
        let checked = check_repositories(
            &git,
            &[mill.clone(), gone.clone(), mill.clone()],
            &CancelToken::new(),
        );
        assert_eq!(checked.missing, [gone]);
        assert_eq!(checked.results.len(), 1);
        assert_eq!(checked.results[0].0, mill);
    }
}
