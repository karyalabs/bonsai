//! Blame: every line of a file beside the commit that last changed it.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

use bonsai_git::{Blame, BlameCommit, BlameMoves, LineFate, LineRange, Oid};
use bonsai_providers::WebRepository;
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, px, uniform_list,
};

use crate::{
    activity_panel::ago,
    avatar::avatar,
    repository::{RepositoryEvent, RepositoryModel, UndoHints},
    ui::{
        CodeText as _,
        button::{Button, ButtonSize, ButtonVariant},
        switch::Switch,
        theme::{ThemeMode, UiTheme},
        toggle_group::{ToggleGroup, ToggleGroupItem},
        tooltip::text_tooltip,
    },
};

/// A row's height. Every row has one line, so the list can be uniform.
const ROW: f32 = 20.;
/// The annotation column: avatar, author, date and summary.
const ANNOTATION: f32 = 280.;

/// What a run's annotation shows besides the commit.
struct Links {
    /// The repository has a site to link to.
    web: bool,
    /// This run's link was just copied.
    copied: bool,
    /// The file the lines were moved or copied from, when Blame follows
    /// moved lines and they came from another file.
    moved_from: Option<String>,
    /// The pointer is over this commit's lines, so rarer actions show.
    hovered: bool,
}

pub enum BlameEvent {
    /// Show this commit in History.
    ShowCommit(Oid),
    /// Search History for this text: the history of a run of lines.
    SearchHistory(String),
    Close,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlameStatus {
    Loading,
    Ready,
    Failed(SharedString),
}

pub struct BlameView {
    model: Entity<RepositoryModel>,
    path: PathBuf,
    /// The commit blamed at, or `None` for the work tree.
    rev: Option<Oid>,
    status: BlameStatus,
    blame: Arc<Blame>,
    /// The commit under the pointer; its lines are highlighted.
    hovered: Option<usize>,
    scroll: UniformListScrollHandle,
    /// The header button that closes Blame.
    close_label: &'static str,
    /// Where Back returns to: each blame stepped back from, newest last.
    trail: Vec<(PathBuf, Option<Oid>)>,
    /// Counts loads, so a slow one can't replace a newer one.
    generation: u64,
    /// The repository's site, read each frame, for links to lines.
    web: Option<WebRepository>,
    /// The run whose link was just copied, by its first line.
    copied: Option<usize>,
    /// How far to look for where moved or copied lines came from.
    moves: BlameMoves,
    /// Passes over commits that only changed a line's spacing (`-w`).
    ignore_whitespace: bool,
    /// Reloads when the commits blame skips change.
    _skips: gpui_kit::Subscription,
    /// The line under the pointer, for its own actions.
    hovered_line: Option<usize>,
    /// What became of a line of this older version, once asked.
    fate: Option<(usize, FateState)>,
    /// The current commit the line was followed to, so a new one clears
    /// the answer.
    fate_head: Option<Oid>,
    /// Following the line; replaced, and so dropped, by the next ask.
    fate_task: Option<gpui_kit::Task<()>>,
}

/// Where following a line forward has got to.
#[derive(Clone, Debug, PartialEq, Eq)]
enum FateState {
    Looking,
    Found(LineFate),
    Failed(SharedString),
}

impl EventEmitter<BlameEvent> for BlameView {}

impl BlameView {
    pub fn new(
        model: &Entity<RepositoryModel>,
        path: PathBuf,
        rev: Option<Oid>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            model: model.clone(),
            path,
            rev,
            status: BlameStatus::Loading,
            blame: Arc::default(),
            hovered: None,
            scroll: UniformListScrollHandle::new(),
            close_label: "Show Diff",
            trail: Vec::new(),
            generation: 0,
            web: None,
            copied: None,
            moves: crate::settings::get(cx).blame_moves,
            ignore_whitespace: crate::settings::get(cx).blame_ignore_whitespace,
            hovered_line: None,
            fate: None,
            fate_head: None,
            fate_task: None,
            _skips: cx.subscribe(model, |this, model, event, cx| {
                // An answer about the old current commit no longer holds.
                if matches!(event, RepositoryEvent::SnapshotChanged)
                    && this.fate.is_some()
                    && head_oid(&model, cx) != this.fate_head
                {
                    this.fate = None;
                    this.fate_task = None;
                    cx.notify();
                }
                if let RepositoryEvent::OperationFinished {
                    name, error: None, ..
                } = event
                    && name.ends_with(SKIP_IN_BLAME)
                {
                    this.load(cx);
                }
            }),
        };
        view.load(cx);
        view
    }

    /// Reads the blame for the current path and revision.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.status = BlameStatus::Loading;
        self.hovered = None;
        self.hovered_line = None;
        self.fate = None;
        self.fate_task = None;
        let repository = self.model.read(cx).repository().clone();
        let (path, rev, moves) = (self.path.clone(), self.rev.clone(), self.moves);
        let ignore_whitespace = self.ignore_whitespace;
        let task = cx.background_spawn(async move {
            repository
                .blame_with(
                    &path,
                    rev.as_ref().map(Oid::as_str),
                    moves,
                    ignore_whitespace,
                )
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match result {
                    Ok(blame) => {
                        this.blame = Arc::new(blame);
                        this.status = BlameStatus::Ready;
                    }
                    Err(error) => this.status = BlameStatus::Failed(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The lines of the run starting at line `index`, as the commit that
    /// last changed them has them, so their history can start there.
    #[must_use]
    pub fn run_lines(&self, index: usize) -> Option<LineRange> {
        let first = self.blame.lines.get(index)?;
        let commit = &self.blame.commits[first.commit];
        if commit.is_uncommitted() || commit.path.as_os_str().is_empty() {
            return None;
        }
        let run = self.blame.lines[index..]
            .iter()
            .enumerate()
            .take_while(|(offset, _)| *offset == 0 || !self.blame.starts_run(index + offset))
            .map(|(_, line)| line);
        let (start, end) = run.fold((u32::MAX, 0), |(lo, hi), line| {
            (lo.min(line.original_line), hi.max(line.original_line))
        });
        Some(LineRange {
            path: commit.path.clone(),
            start,
            end,
            // Short, as it shows in History's search field.
            revision: Some(commit.oid.as_str().chars().take(12).collect()),
        })
    }

    /// Where the function around line `index` starts its history: the
    /// line as this view shows it, in the revision shown, so newer edits to
    /// the rest of the function count too. The work tree's numbering may
    /// not be HEAD's, so there it starts from the commit that last changed
    /// the line instead.
    #[must_use]
    pub fn function_line(&self, index: usize) -> Option<LineRange> {
        let Some(rev) = &self.rev else {
            let first = self.blame.lines.get(index)?;
            let commit = &self.blame.commits[first.commit];
            if commit.is_uncommitted() || commit.path.as_os_str().is_empty() {
                return None;
            }
            return Some(LineRange {
                path: commit.path.clone(),
                start: first.original_line,
                end: first.original_line,
                revision: Some(commit.oid.as_str().chars().take(12).collect()),
            });
        };
        let line = u32::try_from(index + 1).ok()?;
        Some(LineRange {
            path: self.path.clone(),
            start: line,
            end: line,
            revision: Some(rev.as_str().chars().take(12).collect()),
        })
    }

    /// A link to the run starting at line `index` on the repository's
    /// site, in the file as the commit that last changed it has it.
    #[must_use]
    pub fn run_link(&self, index: usize) -> Option<String> {
        let web = self.web.as_ref()?;
        let range = self.run_lines(index)?;
        let oid = &self.blame.commits[self.blame.lines[index].commit].oid;
        Some(web.file_lines(
            oid.as_str(),
            &range.path.to_string_lossy(),
            Some((range.start, range.end)),
        ))
    }

    /// Blames the file as it was just before commit `index` (into the
    /// blame's commits) changed it, to see who wrote those lines before.
    pub fn blame_before(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some((oid, path)) = self
            .blame
            .commits
            .get(index)
            .and_then(|commit| commit.previous.clone())
        else {
            return;
        };
        let here = (
            std::mem::replace(&mut self.path, path),
            self.rev.replace(oid),
        );
        self.trail.push(here);
        self.load(cx);
    }

    /// Follows line `index` of this older version forward to the current
    /// commit, to find the commit that removed or rewrote it.
    pub fn find_removal(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(rev) = self.rev.clone() else {
            return;
        };
        let Ok(line) = u32::try_from(index + 1) else {
            return;
        };
        self.fate = Some((index, FateState::Looking));
        self.fate_head = head_oid(&self.model, cx);
        let generation = self.generation;
        let repository = self.model.read(cx).repository().clone();
        let path = self.path.clone();
        let ignore_whitespace = self.ignore_whitespace;
        let task = cx.background_spawn(async move {
            repository
                .line_fate_with(&path, rev.as_str(), line, ignore_whitespace)
                .map_err(|e| e.to_string())
        });
        self.fate_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation
                    || this.fate.as_ref().is_none_or(|(at, _)| *at != index)
                {
                    return;
                }
                let state = match result {
                    Ok(fate) => FateState::Found(fate),
                    Err(error) => FateState::Failed(error.into()),
                };
                this.fate = Some((index, state));
                cx.notify();
            });
        }));

        cx.notify();
    }

    /// The end of row `index`: the button that finds when the line was
    /// removed, on an older version, or what it found.
    fn render_fate(&self, index: usize, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        self.rev.as_ref()?;
        let c = UiTheme::read(cx).colors;
        let found = self
            .fate
            .as_ref()
            .filter(|(at, _)| *at == index)
            .map(|(_, state)| state.clone());
        let chip = || {
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.))
                .px(px(6.))
                .ml(px(12.))
                .mr(px(6.))
                .max_w(px(360.))
                .overflow_hidden()
                .whitespace_nowrap()
                .h(px(16.))
                .rounded(px(4.))
                .text_xs()
        };
        Some(match found {
            Some(FateState::Looking) => chip()
                .text_color(c.muted_foreground)
                .child("Following the line…")
                .into_any_element(),
            Some(FateState::Failed(error)) => chip()
                .id(("blame.fate.failed", index))
                .text_color(c.destructive)
                .child(error.clone())
                .tooltip(move |_, cx| text_tooltip(error.clone(), cx))
                .into_any_element(),
            Some(FateState::Found(LineFate::StillThere { line, path })) => {
                let text = if path == self.path {
                    format!("Still in the current commit, at line {line}")
                } else {
                    format!(
                        "Still in the current commit, at line {line} of {}",
                        path.display()
                    )
                };
                chip()
                    .bg(c.muted)
                    .text_color(c.muted_foreground)
                    .child(text)
                    .into_any_element()
            }
            Some(FateState::Found(LineFate::RemovedIn { commit, summary, .. })) => {
                let tip = format!("{summary}\nClick to show the commit in History");
                let oid = commit.clone();
                chip()
                    .id(("blame.fate.removed", index))
                    .cursor_pointer()
                    .bg(c.primary.opacity(0.12))
                    .text_color(c.primary)
                    .hover(|style| style.bg(c.primary.opacity(0.2)))
                    .child(lucide(LucideIcon::GitCommitHorizontal).size(px(12.)).text_color(c.primary))
                    .child(format!("Changed or removed in {}: {summary}", commit.short()))
                    .tooltip(move |_, cx| text_tooltip(tip.clone().into(), cx))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(BlameEvent::ShowCommit(oid.clone()));
                    }))
                    .into_any_element()
            }
            None if self.hovered_line == Some(index) => chip()
                .id(("blame.fate.find", index))
                .cursor_pointer()
                .text_color(c.muted_foreground)
                .hover(|style| style.bg(c.muted))
                .child(
                    lucide(LucideIcon::ArrowRightFromLine)
                        .size(px(12.))
                        .text_color(c.muted_foreground),
                )
                .child("Where did this line go?")
                .tooltip(|_, cx| {
                    text_tooltip(
                        "Follow this line forward to the current commit, to find the commit that changed or removed it".into(),
                        cx,
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| this.find_removal(index, cx)))
                .into_any_element(),
            None => return None,
        })
    }

    /// Returns to the blame before the last step back.
    pub fn back(&mut self, cx: &mut Context<Self>) {
        let Some((path, rev)) = self.trail.pop() else {
            return;
        };
        self.path = path;
        self.rev = rev;
        self.load(cx);
    }

    /// Looks for where moved or copied lines came from as far as `moves`
    /// says, remembering it for the next blame, and blames again.
    pub fn set_moves(&mut self, moves: BlameMoves, cx: &mut Context<Self>) {
        if self.moves == moves {
            return;
        }
        self.moves = moves;
        let _ = crate::settings::update(cx, |settings| settings.blame_moves = moves);
        self.load(cx);
    }

    #[must_use]
    pub fn moves(&self) -> BlameMoves {
        self.moves
    }

    /// Passes over commits that only changed spacing, or stops passing
    /// over them, remembering it for the next blame, and blames again.
    pub fn set_ignore_whitespace(&mut self, ignore: bool, cx: &mut Context<Self>) {
        if self.ignore_whitespace == ignore {
            return;
        }
        self.ignore_whitespace = ignore;
        let _ = crate::settings::update(cx, |settings| {
            settings.blame_ignore_whitespace = ignore;
        });
        self.load(cx);
    }

    #[must_use]
    pub fn ignores_whitespace(&self) -> bool {
        self.ignore_whitespace
    }

    /// Names the header button that closes Blame, "Show Diff" by default.
    #[must_use]
    pub fn close_label(mut self, label: &'static str) -> Self {
        self.close_label = label;
        self
    }

    #[must_use]
    pub fn status(&self) -> &BlameStatus {
        &self.status
    }

    #[must_use]
    pub fn blame(&self) -> &Blame {
        &self.blame
    }

    #[must_use]
    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    #[must_use]
    pub fn rev(&self) -> Option<&Oid> {
        self.rev.as_ref()
    }

    fn render_header(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::Div {
        let c = &theme.colors;
        let name = self
            .path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let at = match &self.rev {
            Some(oid) => format!("at {}", oid.as_str().chars().take(7).collect::<String>()),
            None => "in the work tree".to_owned(),
        };
        let authors = {
            let mut names: Vec<&str> = self
                .blame
                .commits
                .iter()
                .filter(|commit| !commit.is_uncommitted())
                .map(|commit| commit.author_name.as_str())
                .collect();
            names.sort_unstable();
            names.dedup();
            names.len()
        };
        // Wraps in a narrow pane, so its controls stay in view.
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(8.))
            .gap_y(px(6.))
            .min_h(px(40.))
            .py(px(6.))
            .px(px(12.))
            .border_b_1()
            .border_color(c.border)
            .child(
                lucide(LucideIcon::ScrollText)
                    .size(px(15.))
                    .flex_none()
                    .text_color(c.muted_foreground),
            )
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_sm()
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(format!("Blame · {name}")),
            )
            .child(div().text_xs().text_color(c.muted_foreground).child(at))
            .when(self.status == BlameStatus::Ready, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(format!(
                            "· {}, {}, {}",
                            plural(self.blame.lines.len(), "line"),
                            plural(self.blame.commit_count(), "commit"),
                            plural(authors, "author")
                        )),
                )
            })
            .when(
                self.status == BlameStatus::Ready && self.blame.ignored_revs > 0,
                |this| {
                    this.child(
                        div()
                            .id("blame.ignored-revs")
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(
                                lucide(LucideIcon::EyeOff)
                                    .size(px(12.))
                                    .text_color(c.muted_foreground),
                            )
                            .child(format!(
                                "Skips {}",
                                plural(self.blame.ignored_revs, "commit")
                            ))
                            .tooltip(|_, cx| {
                                text_tooltip(
                                    "Commits in .git-blame-ignore-revs, such as reformatting, are looked past: each line shows the commit before them, as on GitHub.".into(),
                                    cx,
                                )
                            }),
                    )
                },
            )
            .when(self.rev.is_some() && self.status == BlameStatus::Ready, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child("· Point at a line to see where it went"),
                )
            })
            // One group, pushed right, that wraps as a whole with each label
            // beside its control.
            .child(
                div()
                    .ml_auto()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_x(px(8.))
                    .gap_y(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id("blame.whitespace")
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .cursor_pointer()
                                    .tooltip(|_, cx| {
                                        text_tooltip(
                                            "Credit the commit that wrote each line, not one that only changed its indentation or spacing. Where did this line go? follows the same rule.".into(),
                                            cx,
                                        )
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_ignore_whitespace(!this.ignore_whitespace, cx);
                                    }))
                                    .child("Ignore whitespace"),
                            )
                            .child(
                                Switch::new("blame.ignore-whitespace")
                                    .checked(self.ignore_whitespace)
                                    .aria_label("Ignore whitespace")
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        this.set_ignore_whitespace(*checked, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id("blame.moves.label")
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child("Moved lines")
                                    .tooltip(|_, cx| {
                                        text_tooltip(
                                            "When code was moved or copied, credit the commit that first wrote it rather than the one that moved it. Across Files also looks in the other files each commit changed, which takes longer.".into(),
                                            cx,
                                        )
                                    }),
                            )
                            .child(
                                ToggleGroup::new("blame.moves")
                                    .aria_label("Moved lines")
                                    .segmented(true)
                                    .value([self.moves.key()])
                                    .item(ToggleGroupItem::new("blame.moves.off", "off").child("Off"))
                                    .item(
                                        ToggleGroupItem::new("blame.moves.file", "file")
                                            .child("In File"),
                                    )
                                    .item(
                                        ToggleGroupItem::new("blame.moves.files", "files")
                                            .child("Across Files"),
                                    )
                                    .on_change({
                                        let view = cx.entity().downgrade();
                                        move |values, _, cx| {
                                            if let Some(value) = values.first() {
                                                let moves = BlameMoves::from_key(value);
                                                let _ = view
                                                    .update(cx, |view, cx| view.set_moves(moves, cx));
                                            }
                                        }
                                    }),
                            ),
                    )
                    .when(!self.trail.is_empty(), |this| {
                        this.child(
                            Button::new("blame.back")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Back")
                                .on_click(cx.listener(|this, _, _, cx| this.back(cx))),
                        )
                    })
                    .child(
                        Button::new("blame.close")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .label(self.close_label)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(BlameEvent::Close))),
                    ),
            )
    }

    fn render_rows(
        &mut self,
        range: std::ops::Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui_kit::AnyElement> {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let dark = theme.mode == ThemeMode::Dark;
        let (oldest, newest) = self.blame.time_range();
        let span = (newest - oldest).max(1);
        let blame = self.blame.clone();
        let digits = u16::try_from(blame.lines.len().to_string().len()).unwrap_or(6);
        range
            .map(|index| {
                let line = &blame.lines[index];
                let commit = &blame.commits[line.commit];
                let first = blame.starts_run(index);
                // Every run of the commit lights up, whichever file it
                // gave the lines from.
                let hovered = self
                    .hovered
                    .and_then(|hovered| blame.commits.get(hovered))
                    .is_some_and(|hovered| hovered.oid == commit.oid);
                // Newer lines get a stronger bar, so recent work stands out.
                let heat = if commit.is_uncommitted() {
                    1.
                } else {
                    #[allow(clippy::cast_precision_loss)]
                    let age = (commit.author_time - oldest) as f32 / span as f32;
                    0.15 + 0.85 * age
                };
                let bar = if commit.is_uncommitted() {
                    c.warning
                } else {
                    c.primary.opacity(heat)
                };
                let commit_index = line.commit;
                div()
                    .id(("blame.row", index))
                    .h(px(ROW))
                    .flex()
                    .items_center()
                    .when(hovered, |this| this.bg(c.muted.opacity(0.6)))
                    .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                        if *over {
                            this.hovered_line = Some(index);
                        } else if this.hovered_line == Some(index) {
                            this.hovered_line = None;
                        }
                        let next = over.then_some(commit_index);
                        if *over || this.hovered == Some(commit_index) {
                            if this.hovered != next {
                                this.copied = None;
                            }
                            this.hovered = next;
                            cx.notify();
                        }
                    }))
                    .child(
                        div()
                            .w(px(ANNOTATION))
                            .h_full()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .px(px(8.))
                            .border_r_1()
                            .border_color(c.border)
                            .when(first && index > 0, |this| {
                                this.border_t_1().border_color(c.border)
                            })
                            .when(first, |this| {
                                this.child(Self::annotation(
                                    commit,
                                    commit_index,
                                    index,
                                    Links {
                                        web: self.web.is_some(),
                                        copied: self.copied == Some(index),
                                        moved_from: (self.moves == BlameMoves::AcrossFiles
                                            && !commit.path.as_os_str().is_empty()
                                            && commit.path != self.path)
                                            .then(|| commit.path.to_string_lossy().into_owned()),
                                        hovered,
                                    },
                                    dark,
                                    &theme,
                                    cx,
                                ))
                            }),
                    )
                    .child(div().w(px(3.)).h_full().flex_none().bg(bar))
                    .child(
                        div()
                            .w(px(8. * f32::from(digits) + 16.))
                            .flex_none()
                            .pr(px(8.))
                            .flex()
                            .justify_end()
                            .text_xs()
                            .font_family(theme.fonts.mono.clone())
                            .text_color(c.muted_foreground)
                            .child((index + 1).to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_xs()
                            .code_font(&theme.fonts.mono)
                            .child(line.text.replace('\t', "    ")),
                    )
                    .children(self.render_fate(index, cx))
                    .into_any_element()
            })
            .collect()
    }

    /// The first row of a run: who, when and why, linking to the commit.
    fn annotation(
        commit: &BlameCommit,
        index: usize,
        line: usize,
        links: Links,
        dark: bool,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        if commit.is_uncommitted() {
            return div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_xs()
                .text_color(c.warning)
                .child(
                    lucide(LucideIcon::Pencil)
                        .size(px(12.))
                        .text_color(c.warning),
                )
                .child("Not committed yet")
                .into_any_element();
        }
        let when = ago(UNIX_EPOCH + Duration::from_secs(commit.author_time.max(0).unsigned_abs()));
        let oid = commit.oid.clone();
        let from = links
            .moved_from
            .as_ref()
            .map_or_default(|path| format!("\nMoved here from {path}"));
        let tip = format!(
            "{}\n{} <{}>, {}{from}\nClick to show the commit in History",
            commit.summary, commit.author_name, commit.author_email, when
        );
        div()
            .id(SharedString::from(format!(
                "blame.commit.{}",
                commit.oid.as_str()
            )))
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            .tooltip(move |_, cx| text_tooltip(tip.clone().into(), cx))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(BlameEvent::ShowCommit(oid.clone()))))
            .child(avatar(
                &commit.author_name,
                &commit.author_email,
                px(14.),
                dark,
            ))
            .child(
                div()
                    .w(px(78.))
                    .flex_none()
                    .truncate()
                    .text_xs()
                    .child(commit.author_name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(commit.summary.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(short_ago(&when)),
            )
            .when_some(links.moved_from.clone(), |this, path| {
                let tip = format!("Moved here from {path}");
                this.child(
                    div()
                        .id(SharedString::from(format!("blame.moved.{line}")))
                        .flex_none()
                        .tooltip(move |_, cx| text_tooltip(tip.clone().into(), cx))
                        .child(
                            lucide(LucideIcon::FileSymlink)
                                .size(px(12.))
                                .text_color(c.primary),
                        ),
                )
            })
            .child(
                div()
                    .id(SharedString::from(format!(
                        "blame.lines.{}.{line}",
                        commit.oid.as_str()
                    )))
                    .flex_none()
                    .p(px(2.))
                    .rounded(px(4.))
                    .hover(|style| style.bg(c.muted))
                    .tooltip(|_, cx| text_tooltip("Show the history of these lines".into(), cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(range) = this.run_lines(line) {
                            cx.emit(BlameEvent::SearchHistory(crate::history::lines_search(
                                &range,
                            )));
                        }
                    }))
                    .child(
                        lucide(LucideIcon::ListTree)
                            .size(px(12.))
                            .text_color(c.muted_foreground),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!(
                        "blame.function.{}.{line}",
                        commit.oid.as_str()
                    )))
                    .flex_none()
                    .p(px(2.))
                    .rounded(px(4.))
                    .hover(|style| style.bg(c.muted))
                    .tooltip(|_, cx| {
                        text_tooltip("Show the history of the function these lines are in".into(), cx)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(range) = this.function_line(line) {
                            cx.emit(BlameEvent::SearchHistory(
                                crate::history::function_search(&range),
                            ));
                        }
                    }))
                    .child(
                        lucide(LucideIcon::Braces)
                            .size(px(12.))
                            .text_color(c.muted_foreground),
                    ),
            )
            .when(links.web, |this| {
                let (icon, tip) = if links.copied {
                    (LucideIcon::Check, "Link copied")
                } else {
                    (
                        LucideIcon::Link,
                        "Copy a link to these lines on the repository's site",
                    )
                };
                this.child(
                    div()
                        .id(SharedString::from(format!(
                            "blame.link.{}.{line}",
                            commit.oid.as_str()
                        )))
                        .flex_none()
                        .p(px(2.))
                        .rounded(px(4.))
                        .hover(|style| style.bg(c.muted))
                        .tooltip(move |_, cx| text_tooltip(tip.into(), cx))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(url) = this.run_link(line) {
                                cx.write_to_clipboard(ClipboardItem::new_string(url));
                                this.copied = Some(line);
                                cx.notify();
                            }
                        }))
                        .child(lucide(icon).size(px(12.)).text_color(if links.copied {
                            c.success
                        } else {
                            c.muted_foreground
                        })),
                )
            })
            .when(commit.previous.is_some(), |this| {
                this.child(
                    div()
                        .id(SharedString::from(format!(
                            "blame.before.{}",
                            commit.oid.as_str()
                        )))
                        .flex_none()
                        .p(px(2.))
                        .rounded(px(4.))
                        .hover(|style| style.bg(c.muted))
                        .tooltip(|_, cx| {
                            text_tooltip("Blame the version before this commit".into(), cx)
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.blame_before(index, cx);
                        }))
                        .child(
                            lucide(LucideIcon::SkipBack)
                                .size(px(12.))
                                .text_color(c.muted_foreground),
                        ),
                )
            })
            // Git can only look past a commit that changed lines an
            // earlier one wrote, and editing a tracked file is rare: show
            // it on hover.
            .when(links.hovered && commit.previous.is_some() && !commit.boundary, |this| {
                this.child(
                div()
                    .id(SharedString::from(format!(
                        "blame.skip.{}.{line}",
                        commit.oid.as_str()
                    )))
                    .flex_none()
                    .p(px(2.))
                    .rounded(px(4.))
                    .hover(|style| style.bg(c.muted))
                    .tooltip(|_, cx| {
                        text_tooltip(
                            "Skip in Blame: look past this commit, as for reformatting. Adds it to .git-blame-ignore-revs, which GitHub and GitLab read too.".into(),
                            cx,
                        )
                    })
                    .on_click({
                        let oid = commit.oid.clone();
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            skip_in_blame(&this.model, oid.clone(), cx);
                        })
                    })
                    .child(
                        lucide(LucideIcon::EyeOff)
                            .size(px(12.))
                            .text_color(c.muted_foreground),
                    ),
                )
            })
            .into_any_element()
    }
}

/// How the operation that adds a commit to the ones blame skips ends its
/// name, so Blame can reload after it, its Undo and its Redo.
const SKIP_IN_BLAME: &str = " in Blame";

/// Adds `oid` to the commits blame looks past, with Undo restoring the
/// file as it was.
pub(crate) fn skip_in_blame(model: &Entity<RepositoryModel>, oid: Oid, cx: &mut gpui_kit::App) {
    model.update(cx, |model, cx| {
        let backup = model
            .repository()
            .ignore_revs_path()
            .map_or_default(|path| vec![path]);
        let hints = UndoHints {
            backup,
            reset: None,
            irreversible: false,
        };
        model.run_with(
            format!("Skip {}{SKIP_IN_BLAME}", oid.short()),
            hints,
            move |repository| {
                if repository.skip_in_blame(oid.as_str())? {
                    Ok(())
                } else {
                    Err(bonsai_git::Error::Refused(
                        "Blame already skips this commit.".into(),
                    ))
                }
            },
            cx,
        );
    });
}

/// "1 line", "2 lines".
fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// "3 weeks ago" as "3w": the annotation column is narrow.
pub(crate) fn short_ago(text: &str) -> String {
    let mut parts = text.split(' ');
    match (parts.next(), parts.next()) {
        (Some("just"), _) => "now".to_owned(),
        (Some("yesterday"), _) => "1d".to_owned(),
        (Some("a"), Some("year")) => "1y".to_owned(),
        (Some(n), Some(unit)) => {
            let unit = match unit {
                "s" => "s",
                "min" => "m",
                "h" => "h",
                "days" => "d",
                "weeks" => "w",
                "months" => "mo",
                _ => "y",
            };
            format!("{n}{unit}")
        }
        _ => text.to_owned(),
    }
}

impl Render for BlameView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.web = self
            .model
            .read(cx)
            .snapshot()
            .and_then(|s| crate::web::repository_web(s, cx));
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let header = self.render_header(&theme, cx);
        let body = match &self.status {
            BlameStatus::Loading => div()
                .p(px(16.))
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Reading the file's history…")
                .into_any_element(),
            BlameStatus::Failed(error) => div()
                .p(px(16.))
                .flex()
                .items_center()
                .gap(px(8.))
                .text_sm()
                .text_color(c.destructive)
                .child(
                    lucide(LucideIcon::TriangleExclamationPoint)
                        .size(px(14.))
                        .flex_none()
                        .text_color(c.destructive),
                )
                .child(error.clone())
                .into_any_element(),
            BlameStatus::Ready => uniform_list(
                "blame.lines",
                self.blame.lines.len(),
                cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::short_ago;

    #[test]
    fn shortens_relative_dates() {
        assert_eq!(short_ago("just now"), "now");
        assert_eq!(short_ago("5 min ago"), "5m");
        assert_eq!(short_ago("yesterday"), "1d");
        assert_eq!(short_ago("3 weeks ago"), "3w");
        assert_eq!(short_ago("2 months ago"), "2mo");
        assert_eq!(short_ago("a year ago"), "1y");
        assert_eq!(short_ago("4 years ago"), "4y");
    }
}

#[cfg(test)]
mod view_tests {
    use bonsai_git::{Git, Repository};
    use gpui_kit::TestAppContext;

    use super::*;

    #[gpui_kit::test]
    fn steps_back_past_a_lines_commit_and_returns(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
            full.extend_from_slice(args);
            git.run(&git.command(full).cwd(dir.path())).unwrap();
        };
        std::fs::write(dir.path().join("notes.txt"), "one\ntwo\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "Start"]);
        std::fs::write(dir.path().join("notes.txt"), "one\nTWO\n").unwrap();
        run(&["commit", "-qam", "Shout"]);

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let view = cx.new(|cx| BlameView::new(&model, "notes.txt".into(), None, cx));
        cx.run_until_parked();
        let shout = view.read_with(cx, |view, _| {
            assert_eq!(view.blame().commit_of(1).unwrap().summary, "Shout");
            // A run's history starts at its commit, with its lines there.
            let range = view.run_lines(1).unwrap();
            assert_eq!((range.start, range.end), (2, 2));
            assert_eq!(range.path, std::path::Path::new("notes.txt"));
            assert_eq!(
                range.revision.as_deref(),
                Some(&view.blame().commit_of(1).unwrap().oid.as_str()[..12])
            );
            view.blame().lines[1].commit
        });

        view.update(cx, |view, _| {
            assert_eq!(view.run_link(1), None, "no site to link to");
            view.web = WebRepository::from_remote("git@github.com:ada/notes.git", None);
            let oid = view.blame().commit_of(1).unwrap().oid.clone();
            assert_eq!(
                view.run_link(1),
                Some(format!(
                    "https://github.com/ada/notes/blob/{oid}/notes.txt#L2"
                ))
            );
        });

        view.update(cx, |view, cx| view.blame_before(shout, cx));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert!(view.rev().is_some());
            assert_eq!(view.blame().lines[1].text, "two");
            assert_eq!(view.blame().commit_of(1).unwrap().summary, "Start");
        });

        view.update(cx, BlameView::back);
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.rev(), None);
            assert_eq!(view.blame().lines[1].text, "TWO");
        });
    }

    #[gpui_kit::test]
    fn follows_lines_moved_from_another_file(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |name: &str, args: &[&str]| {
            let user = format!("user.name={name}");
            let mut full = vec!["-c", &user, "-c", "user.email=dev@example.com"];
            full.extend_from_slice(args);
            git.run(&git.command(full).cwd(dir.path())).unwrap();
        };
        let helper = "fn checksum_of_every_record(records: &[Record]) -> u64 {\n    records.iter().map(|record| record.checksum_value()).sum()\n}\n";
        std::fs::write(dir.path().join("store.rs"), format!("// store\n{helper}")).unwrap();
        std::fs::write(dir.path().join("checksum.rs"), "// checksums\n").unwrap();
        run("Ada", &["add", "."]);
        run("Ada", &["commit", "-qm", "Start"]);
        std::fs::write(dir.path().join("store.rs"), "// store\n").unwrap();
        std::fs::write(
            dir.path().join("checksum.rs"),
            format!("// checksums\n{helper}"),
        )
        .unwrap();
        run("Grace", &["commit", "-qam", "Move checksums"]);

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let view = cx.new(|cx| BlameView::new(&model, "checksum.rs".into(), None, cx));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.moves(), BlameMoves::Off);
            assert_eq!(view.blame().commit_of(1).unwrap().author_name, "Grace");
        });

        view.update(cx, |view, cx| view.set_moves(BlameMoves::AcrossFiles, cx));
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.blame().commit_of(1).unwrap().author_name, "Ada");
            assert_eq!(view.blame().commit_count(), 1, "one commit, two files");
            // The lines' history starts where they were written.
            let range = view.run_lines(1).unwrap();
            assert_eq!(range.path, std::path::Path::new("store.rs"));
            assert_eq!((range.start, range.end), (2, 4));
            assert_eq!(
                crate::settings::get(cx).blame_moves,
                BlameMoves::AcrossFiles,
                "remembered for the next blame"
            );
        });
    }
}

/// The current commit, as the repository's latest snapshot has it.
fn head_oid(model: &Entity<RepositoryModel>, cx: &gpui_kit::App) -> Option<Oid> {
    match &model.read(cx).snapshot()?.head {
        bonsai_git::Head::Branch { oid, .. } => oid.clone(),
        bonsai_git::Head::Detached { oid } => Some(oid.clone()),
    }
}
