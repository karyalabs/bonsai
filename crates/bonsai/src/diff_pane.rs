//! The detail pane's diff: loads a patch in the background and shows it with
//! GPUI Kit's diff, unified or side by side.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use bonsai_git::{
    ApplyMode, CommitDetails, CommitReach, CommitSignatureCheck, DiffOptions, DiffOutput,
    DiffTarget, FileVersion, LfsPointer, LinePosition, LineSide, Oid, PatchHunks, SignatureStatus,
    SubmoduleCommit, SubmoduleMove, Whitespace, format_bytes, parse_lfs_patch,
    parse_submodule_patch, partial_patch,
};
use bonsai_providers::WebRepository;

/// A commit's signature check: the commit, the result once
/// `git verify-commit` is done, and whether Git's own words are shown.
type SignatureCheckState = (
    Oid,
    Option<Result<CommitSignatureCheck, SharedString>>,
    bool,
);
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, EventEmitter, Image, ImageFormat,
    InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled, StyledImage as _, Subscription, Task, Window,
    component::diff::{
        DiffDecoration, DiffEvent, DiffFile, DiffFileStatus, DiffLineRange, DiffMode, DiffSide,
        DiffState,
    },
    div, img,
    prelude::FluentBuilder as _,
    px,
};

use crate::{
    blame_view::{BlameEvent, BlameView},
    commit_pulls::CommitPulls,
    confirm::{self, Confirm},
    file_icon::file_icon,
    hosted::{
        Checks, HostedEnv, check_color, check_icon, checks_summary,
        watch::{Watch, epoch_now},
    },
    repository::{RepositoryEvent, RepositoryModel, UndoHints},
    ui::{
        CodeText as _,
        button::{Button, ButtonSize, ButtonVariant, style_button},
        dialog::{DialogHandle, dialog},
        diff::{DiffAction, DiffHunkSeparator, DiffHunks, DiffIntent, DiffView},
        input::{Input, InputEvent, InputState},
        menu::{Menu, MenuItem, MenuState},
        textarea::{Textarea, TextareaState},
        theme::UiTheme,
        toggle_group::{ToggleGroup, ToggleGroupItem},
        tooltip::text_tooltip,
    },
    workspace::title_bar::ghost_trigger,
};

/// The start of the operation that sets a commit's note, so the pane reads
/// the commit again when it finishes.
pub const NOTE_OPERATION: &str = "Note on ";

/// The fewest files a commit needs for its change map.
const MAP_MIN_FILES: usize = 4;

/// A change map share, by its folder (`None` for the rest).
#[derive(Clone, Debug, PartialEq, Eq)]
struct MapShare(Option<String>);

/// Names of the operations that turn readable diffs on or off, which
/// change how every diff shows.
pub const READABLE_OPERATION: &str = "Readable diffs: ";

/// Long word diffs stop here, with a note, rather than lay out every line.
const MAX_WORD_LINES: usize = 5000;

/// A Git LFS file's pointer on each side of a diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LfsDiff {
    pub path: SharedString,
    pub before: Option<LfsPointer>,
    pub after: Option<LfsPointer>,
    /// The size of a side kept whole in the repository, when the file
    /// moved into or out of Git LFS.
    pub plain_before: Option<u64>,
    pub plain_after: Option<u64>,
    /// Staged or in the work tree, not yet committed.
    pub uncommitted: bool,
}

impl LfsDiff {
    fn read(files: &[DiffFile], patch: &str) -> Option<Self> {
        let [file] = files else { return None };
        let (before, after) = parse_lfs_patch(patch)?;
        Some(Self {
            path: file.path().as_ref().to_owned().into(),
            before,
            after,
            plain_before: None,
            plain_after: None,
            uncommitted: false,
        })
    }

    /// The LFS view for a diff where one side is an LFS pointer, or a
    /// binary file moved into or out of Git LFS, with the size of a side
    /// kept whole. `target` says whether the new side is in the work tree.
    fn read_with(
        repository: &bonsai_git::Repository,
        target: &DiffTarget,
        files: &[DiffFile],
        patch: &str,
    ) -> Option<Self> {
        let [file] = files else { return None };
        let text = Self::read(files, patch);
        let binary = patch.contains("\nGIT binary patch");
        if text.is_none() && !binary {
            return None;
        }
        let in_work_tree = matches!(
            target,
            DiffTarget::Unstaged(_) | DiffTarget::Untracked(_) | DiffTarget::WorkTreeSince { .. }
        );
        let uncommitted = in_work_tree || matches!(target, DiffTarget::Staged(_));
        let (old, new) = index_oids(patch).unwrap_or(("0", "0"));
        let zero = |oid: &str| oid.bytes().all(|b| b == b'0');
        let mut sides = repository.blobs_lfs_pointers(&[old, new]).into_iter();
        let (mut old_side, mut new_side) = (sides.next().flatten(), sides.next().flatten());
        // A work-tree side isn't in the object database. Git compared the
        // file as cleaned, which is a pointer when Git LFS stores it.
        if new_side.is_none() && !zero(new) && in_work_tree {
            let file_path = std::path::Path::new(file.path().as_ref());
            new_side = match repository.lfs_pointer_for_file(file_path) {
                Some(pointer) => Some((pointer.size, Some(pointer))),
                None => std::fs::metadata(repository.root().join(file_path))
                    .ok()
                    .map(|meta| (meta.len(), None)),
            };
        }
        if zero(old) {
            old_side = None;
        }
        let mut lfs = text.unwrap_or(Self {
            path: file.path().as_ref().to_owned().into(),
            before: None,
            after: None,
            plain_before: None,
            plain_after: None,
            uncommitted,
        });
        lfs.uncommitted = uncommitted;
        if lfs.before.is_none() {
            lfs.before = old_side.as_ref().and_then(|(_, p)| p.clone());
            lfs.plain_before = old_side
                .as_ref()
                .filter(|(_, p)| p.is_none())
                .map(|(s, _)| *s);
        }
        if lfs.after.is_none() {
            lfs.after = new_side.as_ref().and_then(|(_, p)| p.clone());
            lfs.plain_after = new_side
                .as_ref()
                .filter(|(_, p)| p.is_none())
                .map(|(s, _)| *s);
        }
        (lfs.before.is_some() || lfs.after.is_some()).then_some(lfs)
    }
}

/// The two blob names on a patch's `index` line.
fn index_oids(patch: &str) -> Option<(&str, &str)> {
    let range = patch
        .lines()
        .find_map(|line| line.strip_prefix("index "))?
        .split(' ')
        .next()?;
    range.split_once("..")
}

/// The two sides of a changed image, for a preview instead of a patch.
#[derive(Clone, Default)]
pub struct ImagePreview {
    pub before: Option<Arc<Image>>,
    pub after: Option<Arc<Image>>,
}

/// The image format for `path`'s extension, if GPUI can draw it.
fn image_format(path: &std::path::Path) -> Option<ImageFormat> {
    let extension = path.extension()?.to_string_lossy().to_lowercase();
    Some(match extension.as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        "svg" => ImageFormat::Svg,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "ico" => ImageFormat::Ico,
        _ => return None,
    })
}

/// Why a commit's lines could not be reverted: the file no longer has them
/// as that commit left them.
const REVERT_CONFLICT: &str =
    "These lines have changed since that commit, so they can't be reverted on their own.";
const APPLY_CONFLICT: &str =
    "Your files differ around these lines, so they can't be applied on their own.";

/// The one file `target` shows, when it shows one.
fn single_path(target: &DiffTarget) -> Option<PathBuf> {
    match target {
        DiffTarget::Unstaged(paths) | DiffTarget::Staged(paths) if paths.len() == 1 => {
            Some(paths[0].clone())
        }
        DiffTarget::Untracked(path) => Some(path.clone()),
        _ => None,
    }
}

/// Opens a changed file in the diff tool from Settings: the work tree
/// against the index, or with `staged` the index against HEAD.
pub fn open_diff_tool(
    model: &Entity<RepositoryModel>,
    path: PathBuf,
    staged: bool,
    cx: &mut gpui_kit::App,
) {
    let tool = crate::settings::get(cx).merge_tool;
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    model.update(cx, |model, cx| {
        model.run(
            format!("Compare {name} in diff tool"),
            move |repository| repository.diff_tool(&path, staged, tool.as_deref()),
            cx,
        );
    });
}

/// Where the old and new sides of `target`'s files come from.
fn versions(target: &DiffTarget) -> (Option<FileVersion>, FileVersion) {
    match target {
        DiffTarget::Unstaged(_) => (Some(FileVersion::Index), FileVersion::WorkTree),
        DiffTarget::Staged(_) => (Some(FileVersion::Commit("HEAD".into())), FileVersion::Index),
        DiffTarget::Untracked(_) => (None, FileVersion::WorkTree),
        DiffTarget::Commit(oid) => (
            Some(FileVersion::Commit(format!("{}^", oid.as_str()))),
            FileVersion::Commit(oid.as_str().to_owned()),
        ),
        DiffTarget::Range { from, to } => (
            Some(FileVersion::Commit(from.as_str().to_owned())),
            FileVersion::Commit(to.as_str().to_owned()),
        ),
        DiffTarget::WorkTreeSince { from, .. } => (
            Some(FileVersion::Commit(from.as_str().to_owned())),
            FileVersion::WorkTree,
        ),
    }
}

/// The title of a conflict resolution review.
pub const RESOLUTION_TITLE: &str = "Your changes to Git's merge";

/// The whole-hunk ranges of every file in `patch`, for the gutter buttons.
/// One pass over the patch, however many files it has. A file whose type
/// changed is listed twice under one path, and its ranges are added once.
/// The lines `patch` moves without changing, as decorations still to be
/// given a color.
fn moved_decorations(patch: &str, ignore_indent: bool) -> Vec<DiffDecoration> {
    bonsai_git::moved_lines(patch, ignore_indent)
        .into_iter()
        .map(|run| {
            let side = match run.side {
                LineSide::Old => DiffSide::Original,
                LineSide::New => DiffSide::Modified,
            };
            DiffDecoration::new(DiffLineRange::new(run.path, side, run.start, run.end))
        })
        .collect()
}

fn hunk_ranges(patch: &str, files: &[DiffFile]) -> DiffHunks {
    let hunks = PatchHunks::new(patch);
    let side = |side: LineSide| match side {
        LineSide::Old => DiffSide::Original,
        LineSide::New => DiffSide::Modified,
    };
    let mut seen = HashSet::new();
    let files = files.iter().filter(|file| seen.insert(file.path().clone()));
    DiffHunks::new(files.flat_map(|file| {
        let file_path = file.path().clone();
        hunks.file(&file_path).iter().map(move |(first, last)| {
            DiffLineRange::new(file_path.clone(), side(first.side), first.line, last.line)
                .with_end_side(side(last.side))
        })
    }))
}

/// A small icon button for the diff toolbar; `active` marks a toggle that is on.
fn tool_button(
    id: &'static str,
    icon: LucideIcon,
    tip: impl Into<SharedString>,
    active: bool,
    theme: &UiTheme,
) -> Button {
    let tip: SharedString = tip.into();
    let style_theme = theme.clone();
    Button::new(id)
        .aria_label(tip.clone())
        .style_with(move |button| {
            let tip = tip.clone();
            style_button(
                button,
                false,
                if active {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                },
                ButtonSize::IconSm,
                &style_theme,
            )
            .tooltip(move |_, cx| text_tooltip(tip.clone(), cx))
        })
        .child(
            lucide(icon)
                .size(px(15.))
                .text_color(theme.colors.foreground),
        )
}

/// What the pane shows instead of a diff, or that a diff is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneStatus {
    Nothing,
    Loading,
    Ready,
    /// Nothing differs, for example after `-w` hid every change.
    Empty,
    TooLarge {
        bytes: usize,
    },
    Failed(SharedString),
}

#[allow(clippy::struct_excessive_bools, reason = "independent view options")]
pub struct DiffPane {
    model: Entity<RepositoryModel>,
    /// The shown diff is a conflict resolution against Git's own merge:
    /// it follows that merge as the operation moves on, and goes when it
    /// ends.
    resolution: bool,
    /// The algorithm the shown diff was lined up with.
    algorithm: bonsai_git::DiffAlgorithm,
    /// Whether the shown diff includes the whole function around each change.
    function_context: bool,
    /// For a merge commit: show how its conflicts were resolved (what
    /// changed against Git's own merge) instead of what it brought in.
    remerge: bool,
    /// Leaves out changes that only add or remove blank lines.
    hide_blank: bool,
    /// Looks for files copied from any file, changed or not.
    find_copies: bool,
    /// Git gave up on renames for this diff: too many files changed.
    renames_skipped: bool,
    /// Find renames anyway, for this diff only.
    unlimited_renames: bool,
    /// Leaves out changes whose every line matches this regular expression.
    hide_pattern: Option<String>,
    /// The field for the pattern to hide lines by, while it's open.
    pattern_editor: Option<(Entity<InputState>, Subscription)>,
    /// Why Git refused the pattern in the field.
    pattern_error: Option<SharedString>,
    /// Whether the patch on screen was asked for as resolutions.
    loaded_remerge: bool,
    state: Entity<DiffState>,
    target: Option<DiffTarget>,
    title: SharedString,
    status: PaneStatus,
    whitespace: Whitespace,
    /// The patch on screen, for building partial patches from a selection.
    patch: Option<String>,
    /// The diff was asked for whatever its size.
    any_size: bool,
    /// The next load leaves the pane as it is when it reads the same diff.
    keep_same: bool,
    /// What the last load read is on screen.
    loaded: bool,
    /// A file was edited while a load was reading: load once more.
    load_again: bool,
    /// The shown commit's message, people and signature.
    details: Option<CommitDetails>,
    discard: DialogHandle,
    /// The partial patch the open Discard Lines dialog will reverse.
    pending_discard: Option<String>,
    /// Why the last line action could not run.
    error: Option<SharedString>,
    /// The first and last changed line of every hunk on screen.
    hunks: DiffHunks,
    /// Code the shown diff moves without changing, marked when the
    /// setting is on.
    /// Built once per diff; the theme's color goes on as it renders.
    moved: Arc<Vec<DiffDecoration>>,
    /// Bumped by each search for moved lines, so only the latest lands.
    moved_generation: u64,
    /// The shown image's two sides, instead of a binary patch.
    preview: Option<ImagePreview>,
    /// A single file's change of mode, such as "Made executable", and
    /// whether that is all that changed. The pane hides a single file's
    /// header, where a mode change is named otherwise.
    mode_change: Option<(SharedString, bool)>,
    /// A single file's line endings before and after, when they are all
    /// that changed.
    endings_only: Option<(bonsai_git::LineEndings, bonsai_git::LineEndings)>,
    /// Whether the person asked to see the lines of an ending-only change,
    /// kept until another target is shown.
    show_ending_lines: bool,
    /// Files shown converted to text by a `textconv` driver, with its
    /// name: their lines can't be applied back.
    converted: Vec<(PathBuf, String)>,
    /// Shows converted files as stored instead.
    show_raw: bool,
    /// A binary file Bonsai could show as text with a tool from macOS,
    /// with the kind it is.
    readable: Option<(SharedString, &'static bonsai_git::ReadableKind)>,
    /// Why showing it as text failed.
    readable_error: Option<SharedString>,
    /// Takes the keyboard from a button that goes away when clicked.
    focus: gpui_kit::FocusHandle,
    /// The change map's share (by its folder, `None` for the rest) the
    /// commit's files narrow to; all files when `None`.
    map_folder: Option<MapShare>,
    /// The files the change map collapsed in the diff, to open again.
    map_collapsed: Vec<SharedString>,
    /// A diff driver failed, so the diff shows files as stored.
    converter_failed: bool,
    /// Shows the words that changed, in flowing lines, instead of the
    /// line diff: for prose, whose re-wrapped paragraphs otherwise show
    /// every line removed and added again.
    show_words: bool,
    /// The word diff while `show_words` is on.
    words: Option<Result<Vec<bonsai_git::WordFile>, SharedString>>,
    /// The commits a submodule moved across, instead of its one-line patch.
    submodule: Option<SubmoduleMove>,
    /// A Git LFS file's pointers, instead of their text.
    lfs: Option<LfsDiff>,
    /// Wraps long lines instead of scrolling sideways.
    wrap: bool,
    /// Shows every line of the file, not just the changes and their context.
    full_file: bool,
    more: Entity<MenuState>,
    /// Blame for one file, shown instead of the diff.
    blame: Option<(Entity<BlameView>, Subscription)>,
    /// Ignores results for a target that has since changed.
    generation: u64,
    /// Where accounts are, for reading a commit's CI checks.
    hosted: Option<HostedEnv>,
    /// CI checks by commit, and when they were read.
    checks: HashMap<String, (Checks, Instant)>,
    /// Lists each check under the summary.
    checks_open: bool,
    /// Checks being read, by commit.
    checks_tasks: HashMap<String, Task<()>>,
    /// Waits to read the shown commit's checks again while some are still
    /// running, or after a first read that failed.
    checks_poll: Option<Task<()>>,
    /// The commit whose checks are being read again: a read or the wait
    /// for one is under way, or reading again can't help.
    checks_watched: Option<String>,
    /// When they are read again: see [`Watch`].
    checks_watch: Watch,
    /// The commit whose wait is over: its checks are read as the pane
    /// next draws, so not while another screen, tab or Welcome hides it.
    checks_due: Option<String>,
    /// Why a commit's checks shown couldn't be read again, when they
    /// couldn't: they stay, as last read.
    checks_unread: HashMap<String, SharedString>,
    /// Commits whose checks couldn't be read at all yet, and may be
    /// later: the network's or the host's trouble, or a rate limit.
    checks_retry: std::collections::HashSet<String>,
    /// Starts a commit's failed checks again, then reads them.
    rerun_task: Option<Task<()>>,
    /// The commit whose failed checks are being started again, and why the
    /// last attempt failed.
    rerunning: Option<String>,
    rerun_error: Option<(String, SharedString)>,
    /// Commits whose checks are read again however fresh they are.
    checks_stale: std::collections::HashSet<String>,
    /// The commit whose checks were started again from here and aren't
    /// listed as running yet, and how many of the reads that follow them
    /// have gone out since the first.
    checks_restarted: Option<(String, usize)>,
    /// The shown commit's first release and the branches that contain it.
    reach: Option<(Oid, CommitReach)>,
    /// A commit's signature, checked on request: `None` inside while
    /// `git verify-commit` runs. With whether Git's own words are shown.
    signature_check: Option<SignatureCheckState>,
    /// The pull requests that hold each commit, shared with History.
    commit_pulls: Option<(Entity<CommitPulls>, Subscription)>,
    /// Whether lines can be taken out of the shown commit: one on the
    /// current branch with a single parent. Set as the pane draws.
    removable: bool,
    /// The note being written, and the commit it is for.
    pub(crate) note_editor: Option<(Oid, Entity<TextareaState>)>,
    /// The repository's site, read each frame, so a commit's lines can be
    /// linked there.
    web: Option<WebRepository>,
    /// A passing note under the toolbar, such as "Link copied".
    notice: Option<SharedString>,
    /// When the shown stash was saved, in seconds since the epoch.
    stash_time: Option<i64>,
    /// What the pane says with nothing to show, when the view it serves
    /// words it differently from the default.
    nothing: Option<Nothing>,
    _events: Subscription,
    _state_events: Subscription,
}

/// The title and hint the pane shows with nothing selected.
pub type Nothing = (&'static str, &'static str);

/// Recover Lost Commits' wording for an empty pane.
pub const NOTHING_IN_REFLOG: Nothing = (
    "No entry selected",
    "Choose an entry to see what it changed.",
);

/// The stash `target` shows, if it is one of `stashes`.
fn shown_stash<'a>(
    target: Option<&DiffTarget>,
    stashes: &'a [bonsai_git::Stash],
) -> Option<&'a bonsai_git::Stash> {
    let Some(DiffTarget::Range { from, to }) = target else {
        return None;
    };
    stashes
        .iter()
        .find(|stash| stash.oid == *to && from.as_str() == format!("{to}^1"))
}

/// Where and when a stash was saved: "Stashed on main · 2 days ago". Git
/// records the branch in the stash's message; one renamed by hand has none.
#[must_use]
pub fn stash_origin(message: &str, ago: Option<&str>) -> String {
    let detached = ["WIP on (no branch): ", "On (no branch): "]
        .iter()
        .any(|lead| message.starts_with(lead));
    let prefix = bonsai_git::stash_prefix(message);
    let mut origin = if detached {
        "Stashed on a detached HEAD".to_owned()
    } else if let Some(branch) = prefix
        .strip_prefix("On ")
        .and_then(|rest| rest.strip_suffix(": "))
    {
        format!("Stashed on {branch}")
    } else {
        "Stashed".to_owned()
    };
    if let Some(ago) = ago {
        origin.push_str(" · ");
        origin.push_str(ago);
    }
    origin
}

/// A commit's files as the change map reads them: path and lines changed.
fn map_input(files: &[DiffFile]) -> Vec<(String, usize)> {
    files
        .iter()
        .map(|file| (file.path().to_string(), file.additions() + file.deletions()))
        .collect()
}

fn any_running(checks: &[bonsai_providers::Check]) -> bool {
    checks
        .iter()
        .any(|c| c.state == bonsai_providers::CheckState::Pending)
}

/// How long after starting checks again they are read, so the host has
/// queued them by then.
const RERUN_SETTLE: Duration = Duration::from_secs(3);
/// How long to wait before reading running checks again.
const CHECKS_POLL: Duration = Duration::from_secs(20);

impl DiffPane {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let state = cx.new(|cx| DiffState::new(Vec::new(), cx));
        let events = cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
            // Work tree diffs follow the files; commit diffs change only
            // when a shallow clone gains the parents they compare with.
            let reload = match event {
                RepositoryEvent::SnapshotChanged | RepositoryEvent::FilesEdited => matches!(
                    this.target,
                    Some(
                        DiffTarget::Unstaged(_)
                            | DiffTarget::Staged(_)
                            | DiffTarget::Untracked(_)
                            | DiffTarget::WorkTreeSince { .. }
                    )
                ),
                RepositoryEvent::OperationFinished {
                    name, error: None, ..
                } => {
                    (crate::history::fetched_history(name)
                        || name.starts_with(NOTE_OPERATION)
                        || name.starts_with(READABLE_OPERATION))
                        && this.target.is_some()
                }
                RepositoryEvent::OperationFinished {
                    name,
                    error: Some(error),
                    ..
                } if name.starts_with(READABLE_OPERATION) => {
                    this.readable_error = Some(error.clone());
                    cx.notify();
                    false
                }
                RepositoryEvent::OperationFinished { .. } => false,
            };
            if reload && matches!(event, RepositoryEvent::FilesEdited) && !this.loaded {
                // Let the load that's going finish, or a file that keeps
                // changing would keep the pane from showing anything.
                this.load_again = true;
            } else if reload {
                // Another file's edit leaves this diff, and what's selected
                // in it, alone.
                this.keep_same = matches!(event, RepositoryEvent::FilesEdited);
                this.load(this.any_size, cx);
            }
            if matches!(event, RepositoryEvent::SnapshotChanged) && this.resolution {
                this.follow_resolution(cx);
            }
            // Remotes are known once the first snapshot is read.
            if let (RepositoryEvent::SnapshotChanged, Some(DiffTarget::Commit(oid))) =
                (event, this.target.clone())
            {
                this.load_checks(&oid, cx);
            }
        });
        // A file the user opens or closes is theirs again, not the map's.
        let state_events = cx.subscribe(&state, |this, _, event: &DiffEvent, _| {
            if let DiffEvent::FileExpanded(path) | DiffEvent::FileCollapsed(path) = event {
                this.map_collapsed.retain(|collapsed| collapsed != path);
            }
        });
        Self {
            resolution: false,
            algorithm: crate::settings::get(cx).diff_algorithm,
            function_context: crate::settings::get(cx).diff_function_context,
            remerge: false,
            hide_blank: false,
            find_copies: false,
            renames_skipped: false,
            unlimited_renames: false,
            hide_pattern: None,
            pattern_editor: None,
            pattern_error: None,
            loaded_remerge: false,
            any_size: false,
            keep_same: false,
            loaded: false,
            load_again: false,
            model,
            state,
            target: None,
            title: SharedString::default(),
            status: PaneStatus::Nothing,
            whitespace: Whitespace::Show,
            patch: None,
            details: None,
            discard: DialogHandle::new(false),
            pending_discard: None,
            error: None,
            hunks: DiffHunks::default(),
            moved: Arc::default(),
            moved_generation: 0,
            preview: None,
            mode_change: None,
            endings_only: None,
            show_ending_lines: false,
            converted: Vec::new(),
            show_raw: false,
            readable: None,
            readable_error: None,
            focus: cx.focus_handle(),
            map_folder: None,
            map_collapsed: Vec::new(),
            converter_failed: false,
            show_words: false,
            words: None,
            submodule: None,
            lfs: None,
            wrap: false,
            full_file: false,
            more: cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(240.))),
            blame: None,
            generation: 0,
            hosted: None,
            checks: HashMap::new(),
            checks_open: false,
            checks_tasks: HashMap::new(),
            checks_poll: None,
            checks_watched: None,
            checks_watch: Watch::default(),
            checks_due: None,
            checks_unread: HashMap::new(),
            checks_retry: std::collections::HashSet::new(),
            rerun_task: None,
            rerunning: None,
            rerun_error: None,
            checks_stale: std::collections::HashSet::new(),
            checks_restarted: None,
            reach: None,
            signature_check: None,
            commit_pulls: None,
            removable: false,
            note_editor: None,
            web: None,
            notice: None,
            stash_time: None,
            nothing: None,
            _events: events,
            _state_events: state_events,
        }
    }

    /// Lets the pane read commits' CI checks from the repository's host.
    pub fn set_hosted_env(&mut self, env: HostedEnv) {
        self.hosted = Some(env);
    }

    /// Reads and shows the pull requests that hold the shown commit.
    pub fn set_commit_pulls(&mut self, pulls: Entity<CommitPulls>, cx: &mut Context<Self>) {
        let subscription = cx.observe(&pulls, |_, _, cx| cx.notify());
        self.commit_pulls = Some((pulls, subscription));
    }

    /// Asks for the pull requests that hold `oid`.
    fn load_pulls(&self, oid: &Oid, cx: &mut Context<Self>) {
        if let Some((pulls, _)) = &self.commit_pulls {
            pulls.update(cx, |pulls, cx| pulls.request(oid.as_str(), cx));
        }
    }

    /// A row naming the pull requests that hold the shown commit, each
    /// opening in Pull Requests.
    fn render_pulls(
        &self,
        oid: &Oid,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::Div> {
        let (pulls, _) = self.commit_pulls.as_ref()?;
        let found = pulls.read(cx).pulls(oid.as_str()).to_vec();
        if found.is_empty() {
            return None;
        }
        let c = &theme.colors;
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .text_xs()
                .text_color(c.muted_foreground)
                .child(if found.len() == 1 {
                    "Pull request"
                } else {
                    "Pull requests"
                })
                .children(found.into_iter().enumerate().map(|(i, pull)| {
                    let number = pull.number;
                    let color = crate::hosted::pull_state_color(pull.state, cx);
                    let state = crate::hosted::pull_state_label(pull.state);
                    div()
                        .id(("diff.commit.pull", i))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .min_w_0()
                        .max_w(px(360.))
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(c.muted)
                        .text_color(c.foreground)
                        .cursor_pointer()
                        .hover(|this| this.bg(c.accent))
                        .tooltip(move |_, cx| {
                            text_tooltip(format!("{state} · Show in Pull Requests").into(), cx)
                        })
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(DiffPaneEvent::ShowPullRequest(number));
                        }))
                        .child(
                            lucide(crate::hosted::pull_state_icon(pull.state))
                                .size(px(12.))
                                .flex_none()
                                .text_color(color),
                        )
                        .child(
                            div()
                                .flex_none()
                                .font_family(theme.fonts.mono.clone())
                                .child(format!("#{number}")),
                        )
                        .child(div().min_w_0().truncate().child(pull.title))
                })),
        )
    }

    /// A commit's CI checks, once read.
    #[must_use]
    pub fn commit_checks(&self, oid: &Oid) -> Option<&Checks> {
        self.checks.get(oid.as_str()).map(|(checks, _)| checks)
    }

    /// Why the checks shown for a commit couldn't be read again, when
    /// they couldn't: they stay, as they were last read.
    #[must_use]
    pub fn commit_checks_unread(&self, oid: &Oid) -> Option<&str> {
        self.checks_unread
            .get(oid.as_str())
            .map(SharedString::as_ref)
    }

    /// Reads the shown commit's CI checks the first time it is shown, and
    /// has them read again while some are still running or after a first
    /// read that may work later: every little while, as long as the pane
    /// shows (see [`Watch`]).
    fn load_checks(&mut self, oid: &Oid, cx: &mut Context<Self>) {
        let sha = oid.as_str().to_owned();
        if self.checks_tasks.contains_key(&sha) {
            // Shown again while its read is out: that read is the watch's.
            self.checks_watched = Some(sha);
            return;
        }
        // Another commit's checks, started again, are no longer followed.
        if self
            .checks_restarted
            .as_ref()
            .is_some_and(|(restarted, _)| *restarted != sha)
        {
            self.checks_restarted = None;
        }
        let now = cx.background_executor().now();
        // Started again by hand: read now, however fresh.
        let forced = self.checks_stale.remove(&sha);
        // How long until they're read, when they are to be.
        let wait = match self.checks.get(&sha) {
            _ if forced => Duration::ZERO,
            None => Duration::ZERO,
            Some((Checks::Loaded(checks), at)) if any_running(checks) => {
                CHECKS_POLL.saturating_sub(now.saturating_duration_since(*at))
            }
            Some((Checks::Failed(_), _)) if self.checks_retry.contains(&sha) => Duration::ZERO,
            // Checks that couldn't be read again, all finished or not:
            // the "Not updated" strip goes only with a read that works.
            Some(_) if self.checks_unread.contains_key(&sha) => Duration::ZERO,
            Some(_) => return,
        };
        let first = forced || !self.checks.contains_key(&sha);
        if !first {
            // Its read or the wait for one is under way; or the window
            // has long been behind others, and it's read as it comes back.
            if self.checks_watched.as_deref() == Some(&sha) || !self.checks_watch.reads() {
                return;
            }
            // Shown again after another commit, whose wait is over with
            // it. A read that failed said to wait: what's left of that.
            let wait = self
                .checks_watch
                .held(now)
                .map_or(wait, |left| left.max(wait));
            if !wait.is_zero() {
                self.poll_checks(sha, wait, cx);
                return;
            }
        }
        // Asked for anew: reads that failed before don't hold this one up.
        self.checks_watch.succeeded();
        self.checks_poll = None;
        self.checks_due = None;
        self.checks_watched = Some(sha.clone());
        self.fetch_checks(sha, cx);
    }

    /// Reads a commit's checks, and has them read again in a while as
    /// long as some are running and it is still the one shown.
    fn fetch_checks(&mut self, sha: String, cx: &mut Context<Self>) {
        let Some(env) = self.hosted.clone() else {
            self.checks_watched = None;
            return;
        };
        let Some((full_name, api, provider)) =
            crate::hosted::read_session(self.model.read(cx).snapshot(), &env)
        else {
            self.checks_watched = None;
            return;
        };
        let now = cx.background_executor().now();
        self.checks
            .entry(sha.clone())
            .or_insert((Checks::Loading, now));
        let task = cx.spawn({
            let sha = sha.clone();
            async move |this, cx| {
                let result = provider.checks(&api, &full_name, &sha).await;
                let _ = this.update(cx, |this, cx| {
                    this.checks_tasks.remove(&sha);
                    let now = cx.background_executor().now();
                    let watched = this.checks_watched.as_deref() == Some(&sha);
                    // Reading again helps after the network's or the
                    // host's trouble, later each time; not a sign-in that
                    // expired, nor a commit the host hasn't seen.
                    let again = match &result {
                        Ok(_) => {
                            if watched {
                                this.checks_watch.succeeded();
                            }
                            true
                        }
                        Err(error) => {
                            let again = matches!(
                                error,
                                bonsai_providers::Error::Network { .. }
                                    | bonsai_providers::Error::RateLimited(..)
                                    | bonsai_providers::Error::Status { .. }
                            );
                            if watched {
                                this.checks_watch.failed(error, CHECKS_POLL, epoch_now(), now);
                            }
                            again
                        }
                    };
                    // Checks already shown stay when reading them again
                    // fails, and say they weren't updated.
                    let shown = matches!(this.checks.get(&sha), Some((Checks::Loaded(_), _)));
                    match result {
                        Ok(checks) => {
                            this.checks_unread.remove(&sha);
                            this.checks_retry.remove(&sha);
                            this.checks
                                .insert(sha.clone(), (Checks::Loaded(checks), now));
                        }
                        Err(error) if shown => {
                            this.checks_unread
                                .insert(sha.clone(), error.to_string().into());
                            if let Some((_, at)) = this.checks.get_mut(&sha) {
                                *at = now;
                            }
                        }
                        // A commit the host hasn't seen has no checks to
                        // show.
                        Err(error) => {
                            if again {
                                this.checks_retry.insert(sha.clone());
                            } else {
                                this.checks_retry.remove(&sha);
                            }
                            this.checks.insert(
                                sha.clone(),
                                (Checks::Failed(error.to_string().into()), now),
                            );
                        }
                    }
                    cx.notify();
                    let target = matches!(&this.target, Some(DiffTarget::Commit(oid)) if oid.as_str() == sha);
                    // Started again by hand while this read was out: that
                    // read is asked for now, however this one went.
                    if target && this.checks_stale.contains(&sha) {
                        if let Some(DiffTarget::Commit(oid)) = this.target.clone() {
                            this.load_checks(&oid, cx);
                        }
                        return;
                    }
                    if !watched {
                        return;
                    }
                    let unsettled = match this.checks.get(&sha) {
                        Some((Checks::Loaded(checks), _)) => {
                            any_running(checks) || this.checks_unread.contains_key(&sha)
                        }
                        Some((Checks::Failed(_), _)) => true,
                        _ => false,
                    };
                    // Started again from here, and not listed as running
                    // yet: the host may queue them later than the first
                    // read, and checks of which none runs aren't read
                    // again by themselves.
                    let awaited = this
                        .checks_restarted
                        .as_ref()
                        .filter(|(restarted, _)| *restarted == sha)
                        .and_then(|(_, read)| crate::hosted::RERUN_AGAIN.get(*read).copied());
                    let running = matches!(
                        this.checks.get(&sha),
                        Some((Checks::Loaded(checks), _)) if any_running(checks)
                    );
                    if running || !target || awaited.is_none() {
                        this.forget_restarted(&sha);
                    }
                    if again && unsettled && target {
                        let wait = this.checks_watch.wait(CHECKS_POLL);
                        this.poll_checks(sha, wait, cx);
                    } else if again
                        && target
                        && let Some(wait) = awaited
                    {
                        if let Some((_, read)) = &mut this.checks_restarted {
                            *read += 1;
                        }
                        this.poll_checks(sha, wait, cx);
                    } else if again {
                        // Done, or another commit shows: read as it next
                        // shows.
                        this.checks_watched = None;
                    }
                });
            }
        });
        self.checks_tasks.insert(sha, task);
    }

    /// Has commit `sha`'s checks read in `after`, if it's still the one
    /// shown: as the pane next draws, so not behind another screen.
    fn poll_checks(&mut self, sha: String, after: Duration, cx: &mut Context<Self>) {
        self.checks_watched = Some(sha.clone());
        self.checks_due = None;
        self.checks_poll = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            let _ = this.update(cx, |this, cx| {
                if this.checks_watched.as_deref() != Some(&sha) {
                    return;
                }
                let target =
                    matches!(&this.target, Some(DiffTarget::Commit(oid)) if oid.as_str() == sha);
                if !target || !this.checks_watch.due(after) {
                    this.checks_watched = None;
                    this.forget_restarted(&sha);
                    return;
                }
                this.checks_due = Some(sha);
                cx.notify();
            });
        }));
    }

    /// Checks started again on commit `sha` are no longer followed until
    /// the host lists them as running.
    fn forget_restarted(&mut self, sha: &str) {
        self.checks_restarted = self
            .checks_restarted
            .take()
            .filter(|(restarted, _)| restarted != sha);
    }

    /// The pane is drawn: reads the shown commit's checks when their wait
    /// is over.
    fn read_due_checks(&mut self, cx: &mut Context<Self>) {
        let Some(sha) = self.checks_due.take() else {
            return;
        };
        if matches!(&self.target, Some(DiffTarget::Commit(oid)) if oid.as_str() == sha) {
            self.fetch_checks(sha, cx);
        } else if self.checks_watched.as_deref() == Some(&sha) {
            self.checks_watched = None;
            self.forget_restarted(&sha);
        }
    }

    /// The window came to the front or went behind others: checks that
    /// were running when reads stopped are read now.
    pub fn set_in_front(&mut self, in_front: bool, cx: &mut Context<Self>) {
        if self.checks_watch.set_in_front(in_front)
            && let Some(DiffTarget::Commit(oid)) = self.target.clone()
        {
            self.load_checks(&oid, cx);
        }
    }

    /// Starts a commit's failed checks again, then reads them once the
    /// host has had time to queue them, and a few times more until it
    /// lists some as running.
    pub(crate) fn rerun_failed_checks(&mut self, oid: &Oid, cx: &mut Context<Self>) {
        let sha = oid.as_str().to_owned();
        if self.rerunning.is_some() {
            return;
        }
        let Some(env) = self.hosted.clone() else {
            return;
        };
        let Some((full_name, api, provider)) =
            crate::hosted::read_session(self.model.read(cx).snapshot(), &env)
        else {
            return;
        };
        self.rerunning = Some(sha.clone());
        self.rerun_error = None;
        cx.notify();
        let shown = oid.clone();
        self.rerun_task = Some(cx.spawn(async move |this, cx| {
            let result = provider.rerun_failed_checks(&api, &full_name, &sha).await;
            // Some started and some didn't: the ones that did are read
            // as they start, under what stopped the rest.
            let ok = match &result {
                Ok(_) => true,
                Err(error) => error.runs_started() > 0,
            };
            let _ = this.update(cx, |this, cx| {
                this.rerunning = None;
                if let Err(error) = result {
                    this.rerun_error = Some((sha.clone(), error.to_string().into()));
                }
                cx.notify();
            });
            if !ok {
                return;
            }
            cx.background_executor().timer(RERUN_SETTLE).await;
            let _ = this.update(cx, |this, cx| {
                this.checks_stale.insert(sha.clone());
                if this.target == Some(DiffTarget::Commit(shown.clone())) {
                    this.checks_restarted = Some((sha, 0));
                    this.load_checks(&shown, cx);
                }
            });
        }));
    }

    /// Why starting a commit's failed checks again failed, if it did.
    #[must_use]
    pub fn rerun_error(&self, oid: &Oid) -> Option<&SharedString> {
        self.rerun_error
            .as_ref()
            .filter(|(sha, _)| sha == oid.as_str())
            .map(|(_, error)| error)
    }

    /// What the button that starts failed checks again says on the
    /// hosted remote: Bitbucket starts whole pipelines.
    #[must_use]
    pub fn rerun_checks_label(&self, cx: &gpui_kit::App) -> &'static str {
        self.hosted
            .as_ref()
            .and_then(|env| crate::hosted::read_session(self.model.read(cx).snapshot(), env))
            .map_or("Re-run Failed Jobs", |(_, _, provider)| {
                provider.rerun_checks_label()
            })
    }

    /// Whether the hosted remote can start failed checks again.
    fn can_rerun_checks(&self, cx: &gpui_kit::App) -> bool {
        self.hosted.as_ref().is_some_and(|env| {
            crate::hosted::read_session(self.model.read(cx).snapshot(), env)
                .is_some_and(|(_, _, provider)| provider.can_rerun_checks())
        })
    }

    #[must_use]
    pub fn status(&self) -> &PaneStatus {
        &self.status
    }

    #[must_use]
    pub fn state(&self) -> &Entity<DiffState> {
        &self.state
    }

    #[must_use]
    pub fn target(&self) -> Option<&DiffTarget> {
        self.target.as_ref()
    }

    /// Shows what was changed in resolving conflicts: the work tree
    /// against `tree`, Git's own merge for this stop.
    pub fn show_resolution(&mut self, tree: bonsai_git::Oid, cx: &mut Context<Self>) {
        self.show(
            Some(DiffTarget::WorkTreeSince {
                from: tree,
                paths: Vec::new(),
            }),
            RESOLUTION_TITLE.into(),
            cx,
        );
        self.resolution = true;
    }

    /// Moves a resolution review on to the merge for the next stop, or
    /// leaves it once nothing waits on conflicts.
    fn follow_resolution(&mut self, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.auto_merge() });
        cx.spawn(async move |this, cx| {
            let tree = task.await;
            let _ = this.update(cx, |this, cx| {
                if !this.resolution {
                    return;
                }
                let shown = match &this.target {
                    Some(DiffTarget::WorkTreeSince { from, .. }) => Some(from.clone()),
                    _ => None,
                };
                match tree {
                    Some(tree) if Some(&tree) == shown.as_ref() => {}
                    Some(tree) => this.show_resolution(tree, cx),
                    None => this.show(None, SharedString::default(), cx),
                }
            });
        })
        .detach();
    }

    /// Shows `target`, or the empty state for `None`.
    pub fn show(
        &mut self,
        target: Option<DiffTarget>,
        title: SharedString,
        cx: &mut Context<Self>,
    ) {
        self.show_with(target, title, None, cx);
    }

    /// Like [`Self::show`], with `nothing` as what the pane says when
    /// `target` is `None`.
    pub fn show_with(
        &mut self,
        target: Option<DiffTarget>,
        title: SharedString,
        nothing: Option<Nothing>,
        cx: &mut Context<Self>,
    ) {
        self.resolution = false;
        if self.nothing != nothing {
            self.nothing = nothing;
            cx.notify();
        }
        if self.target == target {
            return;
        }
        self.clear_map_filter(cx);
        self.blame = None;
        self.notice = None;
        self.pattern_editor = None;
        self.pattern_error = None;
        // The old stash's time would show under the new one until it loads.
        self.stash_time = None;
        self.show_ending_lines = false;
        self.show_raw = false;
        self.unlimited_renames = false;
        self.renames_skipped = false;
        // The last file's words would show under this one's title.
        self.words = None;
        self.target = target;
        self.title = title;
        // Another commit's checks are no longer watched: they're read
        // again as it next shows, whatever their last read said.
        self.checks_watched = None;
        self.checks_poll = None;
        self.checks_due = None;
        self.rebuild_more(cx);
        self.load(false, cx);
    }

    fn load(&mut self, any_size: bool, cx: &mut Context<Self>) {
        self.load_again = false;
        let loaded = std::mem::take(&mut self.loaded);
        let keep_same = std::mem::take(&mut self.keep_same) && loaded;
        self.any_size = any_size;
        self.generation += 1;
        let generation = self.generation;
        if let Some(DiffTarget::Commit(oid)) = self.target.clone() {
            self.load_checks(&oid, cx);
            self.load_pulls(&oid, cx);
            self.load_reach(oid, generation, cx);
        }
        let Some(target) = self.target.clone() else {
            self.status = PaneStatus::Nothing;
            self.state
                .update(cx, |state, cx| state.set_files(Vec::new(), cx));
            cx.notify();
            return;
        };
        if self.status != PaneStatus::Ready {
            self.status = PaneStatus::Loading;
        }
        let repository = self.model.read(cx).repository().clone();
        self.algorithm = crate::settings::get(cx).diff_algorithm;
        self.function_context = crate::settings::get(cx).diff_function_context;
        // The viewer folds unchanged lines past three of a change; whole
        // functions show every line git sends.
        let context = (!self.function_context).then_some(3);
        self.state
            .update(cx, |state, cx| state.set_context_lines(context, cx));
        let options = DiffOptions {
            whitespace: self.whitespace,
            algorithm: self.algorithm,
            function_context: self.function_context,
            remerge: self.remerge,
            ignore_blank_lines: self.hide_blank,
            ignore_matching: self.hide_pattern.clone(),
            no_textconv: self.show_raw,
            find_copies: self.find_copies,
            unlimited_renames: self.unlimited_renames,
            max_bytes: if any_size {
                None
            } else {
                DiffOptions::default().max_bytes
            },
            ..DiffOptions::default()
        };
        let word_options = self.show_words.then(|| DiffOptions {
            word_diff: true,
            ..options.clone()
        });
        let details_target = target.clone();
        let details_repository = repository.clone();
        let details = cx.background_spawn(async move {
            match details_target {
                DiffTarget::Commit(oid) => (details_repository.commit_details(&oid).ok(), None),
                // A stash: when it was saved, for the strip above its diff.
                DiffTarget::Range { from, to } if from.as_str() == format!("{to}^1") => (
                    None,
                    details_repository
                        .commit_details(&to)
                        .ok()
                        .map(|details| details.committer_time),
                ),
                _ => (None, None),
            }
        });
        if let Some(word_options) = word_options {
            self.load_words(&repository, target.clone(), word_options, generation, cx);
        } else {
            self.words = None;
        }
        let preview_repository = repository.clone();
        let preview_target = target.clone();
        let loaded_remerge = options.remerge;
        let mark_moved = crate::settings::get(cx).diff_mark_moved;
        let ignore_indent = self.whitespace != Whitespace::Show;
        self.moved_generation += 1;
        let skipped_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let renames_skipped = skipped_flag.clone();
        let raw_options = DiffOptions {
            no_textconv: true,
            ..options.clone()
        };
        let try_raw = !options.no_textconv;
        let work_tree_side = matches!(
            target,
            DiffTarget::Unstaged(_) | DiffTarget::Untracked(_) | DiffTarget::WorkTreeSince { .. }
        );
        let converter_failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let failed_flag = converter_failed.clone();
        let task = cx.background_spawn(async move {
            repository
                .diff_noting(&target, options)
                // A diff driver that fails stops the whole diff: show
                // files as stored instead, and say so.
                .or_else(|error| {
                    if try_raw && driver_failed(&error) {
                        let raw = repository.diff_noting(&target, raw_options);
                        if raw.is_ok() {
                            failed_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        raw
                    } else {
                        Err(error)
                    }
                })
                .map_err(|e| e.to_string())
                .map(|(output, skipped)| {
                    renames_skipped.store(skipped, std::sync::atomic::Ordering::Relaxed);
                    output
                })
                .and_then(|output| match output {
                    DiffOutput::Patch(patch) => DiffFile::parse(&patch)
                        .map(|files| Ok((files, patch)))
                        .map_err(|e| format!("Bonsai could not read this diff: {e:?}")),
                    DiffOutput::TooLarge { bytes } => Ok(Err(bytes)),
                })
                .map(|result| {
                    result.map(|(files, patch)| {
                        let preview =
                            Self::load_preview(&preview_repository, &preview_target, &files);
                        let submodule = Self::load_submodule(&preview_repository, &files, &patch);
                        let lfs = LfsDiff::read_with(
                            &preview_repository,
                            &preview_target,
                            &files,
                            &patch,
                        );
                        let hunks = hunk_ranges(&patch, &files);
                        let moved = if mark_moved {
                            moved_decorations(&patch, ignore_indent)
                        } else {
                            Vec::new()
                        };
                        // Git converts each side by its own path.
                        let mut seen = HashSet::new();
                        let paths: Vec<PathBuf> = files
                            .iter()
                            .flat_map(|file| {
                                std::iter::once(file.path()).chain(file.original_path())
                            })
                            .filter(|path| seen.insert(path.to_string()))
                            .map(|path| PathBuf::from(path.as_ref()))
                            .collect();
                        // Unsure means converted: a converted patch can't
                        // be applied back.
                        let converted =
                            preview_repository
                                .text_converters(&paths)
                                .unwrap_or_else(|_| {
                                    paths
                                        .iter()
                                        .take(1)
                                        .map(|path| (path.clone(), "an unknown driver".to_owned()))
                                        .collect()
                                });
                        // Bonsai's own converters pass text through as is,
                        // so those diffs can still be staged.
                        let mut converted = converted;
                        converted.retain(|(path, driver)| {
                            !(driver.starts_with("bonsai-")
                                && index_line(&patch, path).is_some_and(|index| {
                                    index.is_empty()
                                        || preview_repository.text_as_stored(
                                            path,
                                            &index,
                                            work_tree_side,
                                        )
                                }))
                        });
                        // A binary Mac file, when none is converted yet.
                        let readable = if converted.is_empty() {
                            files.iter().find_map(|file| {
                                let path = PathBuf::from(file.path().as_ref());
                                let kind = bonsai_git::readable_kind_for(&path)?;
                                (file.is_binary()
                                    && !preview_repository.readable_diff_on(kind.id)
                                    && preview_repository.can_show_as_text(&path, kind)
                                    && bonsai_git::tool_available(kind.tool))
                                .then(|| {
                                    let name = path.file_name().map_or_else(
                                        || path.display().to_string(),
                                        |name| name.to_string_lossy().into_owned(),
                                    );
                                    (SharedString::from(name), kind)
                                })
                            })
                        } else {
                            None
                        };
                        (
                            files,
                            patch,
                            (preview, submodule, lfs, hunks, moved, (converted, readable)),
                        )
                    })
                })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let (details, stash_time) = details.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loaded = true;
                if this.load_again {
                    this.keep_same = true;
                    let again = cx.weak_entity();
                    cx.defer(move |cx| {
                        let _ = again.update(cx, |this, cx| {
                            if this.generation == generation {
                                this.load(any_size, cx);
                            }
                        });
                    });
                }
                if keep_same
                    && this.status == PaneStatus::Ready
                    && let Ok(Ok((_, patch, (_, _, _, _, moved, _)))) = &result
                    && this.patch.as_ref() == Some(patch)
                {
                    // A search for these that was going ended with this load.
                    this.moved = Arc::new(moved.clone());
                    cx.notify();
                    return;
                }
                this.details = details;
                this.stash_time = stash_time;
                this.renames_skipped = skipped_flag.load(std::sync::atomic::Ordering::Relaxed);
                this.loaded_remerge = loaded_remerge;
                this.patch = None;
                this.hunks = DiffHunks::default();
                this.moved = Arc::default();
                this.preview = None;
                this.submodule = None;
                this.lfs = None;
                this.mode_change = None;
                this.endings_only = None;
                this.converted = Vec::new();
                this.readable = None;
                this.readable_error = None;
                this.converter_failed = converter_failed.load(std::sync::atomic::Ordering::Relaxed);
                this.status = match result {
                    Ok(Ok((files, _, _))) if files.is_empty() => {
                        this.clear_map_filter(cx);
                        this.state
                            .update(cx, |state, cx| state.set_files(Vec::new(), cx));
                        PaneStatus::Empty
                    }
                    Ok(Ok((
                        files,
                        patch,
                        (preview, submodule, lfs, hunks, moved, (converted, readable)),
                    ))) => {
                        // Shown as stored after all.
                        this.converted = if this.converter_failed {
                            Vec::new()
                        } else {
                            converted
                        };
                        this.readable = readable;
                        this.hunks = hunks;
                        this.moved = Arc::new(moved);
                        this.patch = Some(patch);
                        this.preview = preview;
                        this.submodule = submodule;
                        this.lfs = lfs;
                        this.mode_change = match files.as_slice() {
                            [file] if this.target.as_ref().and_then(single_path).is_some() => {
                                crate::ui::diff::mode_label(file.extended_headers())
                                    .map(|label| (label, mode_only(file)))
                            }
                            _ => None,
                        };
                        this.endings_only = match files.as_slice() {
                            // Hidden lines could leave only ending changes in view.
                            [file]
                                if this.target.as_ref().and_then(single_path).is_some()
                                    && file.status() == DiffFileStatus::Modified
                                    && !this.show_ending_lines
                                    && !this.hide_blank
                                    && this.hide_pattern.is_none() =>
                            {
                                bonsai_git::line_ending_only_change(
                                    this.patch.as_deref().unwrap_or_default(),
                                )
                            }
                            _ => None,
                        };
                        this.state
                            .update(cx, |state, cx| state.set_files(files, cx));
                        // Keep reading the same folder after a fetch or a toggle.
                        this.apply_map_filter(cx);
                        PaneStatus::Ready
                    }
                    Ok(Err(bytes)) => PaneStatus::TooLarge { bytes },
                    Err(error) => PaneStatus::Failed(error.into()),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Reads the word diff for Show Changed Words, beside the line diff
    /// that the rest of the pane still uses.
    fn load_words(
        &mut self,
        repository: &bonsai_git::Repository,
        target: DiffTarget,
        options: DiffOptions,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let repository = repository.clone();
        let task = cx.background_spawn(async move {
            let raw = DiffOptions {
                no_textconv: true,
                ..options.clone()
            };
            let words = repository.diff(&target, options).or_else(|error| {
                if driver_failed(&error) {
                    repository.diff(&target, raw)
                } else {
                    Err(error)
                }
            });
            match words {
                Ok(DiffOutput::Patch(text)) => Ok(bonsai_git::parse_word_diff(&text)),
                Ok(DiffOutput::TooLarge { .. }) => Err(SharedString::from(
                    "This diff is too large to show as words.",
                )),
                Err(error) => Err(SharedString::from(error.to_string())),
            }
        });
        cx.spawn(async move |this, cx| {
            let words = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation && this.show_words {
                    this.words = Some(words);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Whether the changed words are on screen: on, and the diff isn't
    /// shown some other way (a preview, a submodule's commits, LFS
    /// pointers, a mode or line-ending note).
    fn showing_words(&self) -> bool {
        self.show_words
            && self.status == PaneStatus::Ready
            && self.preview.is_none()
            && self.submodule.is_none()
            && self.lfs.is_none()
            && !self.mode_change.as_ref().is_some_and(|(_, only)| *only)
            && self.endings_only.is_none()
    }

    /// Shows the changed words instead of the line diff, or stops.
    pub fn set_show_words(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.show_words != show {
            self.show_words = show;
            self.words = None;
            self.load(false, cx);
        }
        self.rebuild_more(cx);
        cx.notify();
    }

    /// Reads which release and branches contain `oid`, apart from the
    /// diff since `--contains` walks every ref.
    fn load_reach(&mut self, oid: Oid, generation: u64, cx: &mut Context<Self>) {
        // A check of another commit is stale by the time it comes back
        // into view: keys may have been added since.
        if self
            .signature_check
            .as_ref()
            .is_some_and(|(shown, _, _)| *shown != oid)
        {
            self.signature_check = None;
        }
        if self.reach.as_ref().is_some_and(|(shown, _)| *shown == oid) {
            return;
        }
        self.reach = None;
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn({
            let oid = oid.clone();
            async move { repository.commit_reach(&oid).ok() }
        });
        cx.spawn(async move |this, cx| {
            let reach = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation
                    && let Some(reach) = reach
                {
                    this.reach = Some((oid, reach));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Checks the shown commit's signature, which runs GPG or ssh-keygen,
    /// or closes the check when it is already shown.
    fn check_signature(&mut self, oid: Oid, cx: &mut Context<Self>) {
        match &self.signature_check {
            Some((shown, None, _)) if *shown == oid => return,
            Some((shown, Some(_), _)) if *shown == oid => {
                self.signature_check = None;
                cx.notify();
                return;
            }
            _ => {}
        }
        self.signature_check = Some((oid.clone(), None, false));
        cx.notify();
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn({
            let oid = oid.clone();
            async move {
                repository
                    .check_commit_signature(&oid)
                    .map_err(|error| SharedString::from(error.to_string()))
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Some((shown, slot, open)) = &mut this.signature_check
                    && *shown == oid
                {
                    // When Git couldn't check it, its own words are the reason.
                    *open = matches!(&result, Ok(check) if check.signature.status == SignatureStatus::Unknown);
                    *slot = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The signature check under the commit's header, once asked for.
    fn render_signature_check(
        &self,
        details: &CommitDetails,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::Div> {
        let (oid, result, open) = self.signature_check.as_ref()?;
        if *oid != details.oid {
            return None;
        }
        let c = &theme.colors;
        let card = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(c.border)
            .text_xs();
        let Some(result) = result else {
            return Some(
                card.text_color(c.muted_foreground)
                    .child("Checking the signature…"),
            );
        };
        let check = match result {
            Ok(check) => check,
            Err(error) => {
                return Some(card.text_color(c.destructive).child(error.clone()));
            }
        };
        let signature = &check.signature;
        let (title, color) = match signature.status {
            SignatureStatus::Good => ("Verified signature", c.success),
            SignatureStatus::GoodUntrusted => ("Intact signature, not trusted", c.warning),
            SignatureStatus::Bad => ("Bad signature", c.destructive),
            SignatureStatus::Unknown => ("Unverified signature", c.muted_foreground),
            SignatureStatus::Unsigned => ("Not signed", c.muted_foreground),
        };
        let open = *open;
        let output = signature.output.clone();
        Some(
            card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(color)
                            .child(title),
                    )
                    .child(div().flex_1())
                    .when(
                        !output.is_empty() && signature.status != SignatureStatus::Unsigned,
                        |row| {
                            row.child(
                                div()
                                    .id("diff.signature.output")
                                    .cursor_pointer()
                                    .text_color(c.muted_foreground)
                                    .hover(|this| this.text_color(c.foreground))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some((_, _, open)) = &mut this.signature_check {
                                            *open = !*open;
                                            cx.notify();
                                        }
                                    }))
                                    .child(if open {
                                        "Hide Git's Words"
                                    } else {
                                        "Show Git's Words"
                                    }),
                            )
                        },
                    ),
            )
            .when_some(signature.signer.clone(), |card, signer| {
                card.child(format!(
                    "Key trusted for {signer} · committed by {}",
                    check.committer
                ))
            })
            .child(
                div()
                    .text_color(c.muted_foreground)
                    .child(signature.explanation.clone()),
            )
            .children(
                check
                    .notes
                    .iter()
                    .map(|note| div().text_color(c.warning).child(note.clone())),
            )
            .when(open, |card| {
                card.child(
                    div()
                        .mt(px(4.))
                        .p(px(6.))
                        .rounded(px(4.))
                        .bg(c.muted)
                        .font_family(theme.fonts.mono.clone())
                        .child(output),
                )
            }),
        )
    }

    /// The shown commit's reach, once read.
    #[must_use]
    pub fn reach(&self) -> Option<&CommitReach> {
        match (&self.reach, &self.target) {
            (Some((oid, reach)), Some(DiffTarget::Commit(target))) if oid == target => Some(reach),
            _ => None,
        }
    }

    /// The commit's first release and the branches that contain it.
    fn render_reach(&self, theme: &UiTheme, cx: &mut Context<Self>) -> Option<gpui_kit::Div> {
        let reach = self.reach()?;
        let c = &theme.colors;
        let (release, branches) = reach_text(reach);
        // The commit the first release's tag points at, to show in History.
        let release_commit = reach.first_tag.as_ref().and_then(|tag| {
            self.model
                .read(cx)
                .snapshot()?
                .tags
                .iter()
                .find(|t| &t.name == tag)
                .map(|t| t.target.clone())
        });
        let item = |icon: LucideIcon, text: String, color: gpui_kit::Rgba| {
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .min_w_0()
                .text_color(color)
                .child(lucide(icon).size(px(12.)).flex_none().text_color(color))
                .child(div().truncate().child(text))
        };
        let everything = reach
            .branches
            .iter()
            .chain(&reach.remote_branches)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .text_xs()
                .text_color(c.muted_foreground)
                .when_some(release, |this, (text, released)| {
                    this.child(
                        div()
                            .id("diff.commit.release")
                            .flex_none()
                            .child(item(
                                LucideIcon::Tag,
                                text,
                                if released {
                                    c.foreground
                                } else {
                                    c.muted_foreground
                                },
                            ))
                            .when_some(release_commit, |this, oid| {
                                this.cursor_pointer()
                                    .hover(gpui_kit::Styled::underline)
                                    .tooltip(|_, cx| text_tooltip("Show in History".into(), cx))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(DiffPaneEvent::ShowInHistory(oid.clone()));
                                    }))
                            }),
                    )
                })
                .when_some(reach.merged_in.clone(), |this, merged| {
                    let text =
                        format!("Merged into {} via {}", merged.branch, merged.merge.short());
                    let tooltip = if merged.summary.is_empty() {
                        "Show the merge in History".to_owned()
                    } else {
                        format!("{}\nShow the merge in History", merged.summary)
                    };
                    this.child(
                        div()
                            .id("diff.commit.merged-in")
                            .flex_none()
                            .cursor_pointer()
                            .hover(gpui_kit::Styled::underline)
                            .tooltip(move |_, cx| text_tooltip(tooltip.clone().into(), cx))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(DiffPaneEvent::ShowInHistory(merged.merge.clone()));
                            }))
                            .child(item(LucideIcon::GitMerge, text, c.foreground)),
                    )
                })
                .child(
                    div()
                        .id("diff.commit.reach")
                        .flex_1()
                        .min_w_0()
                        .when(!everything.is_empty(), |this| {
                            this.tooltip(move |_, cx| text_tooltip(everything.clone().into(), cx))
                        })
                        .child(item(
                            LucideIcon::GitBranch,
                            branches,
                            if reach.branches.is_empty() && reach.remote_branches.is_empty() {
                                c.warning
                            } else {
                                c.muted_foreground
                            },
                        )),
                ),
        )
    }

    fn set_whitespace(&mut self, whitespace: Whitespace, cx: &mut Context<Self>) {
        if self.whitespace != whitespace {
            self.whitespace = whitespace;
            self.load(false, cx);
        }
    }

    /// Both sides of a changed image, when `files` is one binary image.
    fn load_preview(
        repository: &bonsai_git::Repository,
        target: &DiffTarget,
        files: &[DiffFile],
    ) -> Option<ImagePreview> {
        let [file] = files else { return None };
        if !file.is_binary() {
            return None;
        }
        let path = PathBuf::from(file.path().as_ref());
        let format = image_format(&path)?;
        let original = file
            .original_path()
            .map_or_else(|| path.clone(), |p| PathBuf::from(p.as_ref()));
        let (before, after) = versions(target);
        let read = |path: &std::path::Path, version: &FileVersion| {
            repository
                .file_version(path, version)
                .ok()
                .flatten()
                .map(|bytes| Arc::new(Image::from_bytes(format, bytes)))
        };
        Some(ImagePreview {
            before: before.and_then(|version| read(&original, &version)),
            after: read(&path, &after),
        })
    }

    #[must_use]
    pub fn preview(&self) -> Option<&ImagePreview> {
        self.preview.as_ref()
    }

    /// The submodule move on screen, when the diff is one submodule.
    #[must_use]
    pub fn submodule(&self) -> Option<&SubmoduleMove> {
        self.submodule.as_ref()
    }

    /// Whether something other than a patch is on screen.
    fn has_preview(&self) -> bool {
        self.preview.is_some() || self.submodule.is_some() || self.lfs.is_some()
    }

    /// The Git LFS pointers on screen, when the diff is one LFS file.
    #[must_use]
    pub fn lfs(&self) -> Option<&LfsDiff> {
        self.lfs.as_ref()
    }

    /// The commits a submodule moved across, when `files` is one submodule.
    fn load_submodule(
        repository: &bonsai_git::Repository,
        files: &[DiffFile],
        patch: &str,
    ) -> Option<SubmoduleMove> {
        let [file] = files else { return None };
        let (from, to, dirty) = parse_submodule_patch(patch)?;
        let submodule = PathBuf::from(file.path().as_ref());
        Some(repository.submodule_move(&submodule, from, to, dirty))
    }

    #[must_use]
    pub fn hunks(&self) -> &[DiffLineRange] {
        self.hunks.ranges()
    }

    fn set_full_file(&mut self, full: bool, cx: &mut Context<Self>) {
        self.full_file = full;
        self.state.update(cx, |state, cx| {
            if full {
                state.expand_unchanged(cx);
            } else {
                state.collapse_unchanged(cx);
            }
        });
        cx.notify();
    }

    /// Shows who last changed each line of `path`, as `rev` has it or as
    /// the work tree has it, in place of the diff.
    pub fn open_blame(&mut self, path: PathBuf, rev: Option<Oid>, cx: &mut Context<Self>) {
        let model = self.model.clone();
        let view = cx.new(|cx| BlameView::new(&model, path, rev, cx));
        let events = cx.subscribe(&view, |this, _, event: &BlameEvent, cx| match event {
            BlameEvent::Close => this.close_blame(cx),
            BlameEvent::ShowCommit(oid) => cx.emit(DiffPaneEvent::ShowInHistory(oid.clone())),
            BlameEvent::SearchHistory(text) => cx.emit(DiffPaneEvent::SearchHistory(text.clone())),
        });
        self.blame = Some((view, events));
        cx.notify();
    }

    pub fn close_blame(&mut self, cx: &mut Context<Self>) {
        self.blame = None;
        cx.notify();
    }

    #[must_use]
    pub fn blame_view(&self) -> Option<&Entity<BlameView>> {
        self.blame.as_ref().map(|(view, _)| view)
    }

    /// The More menu: copy, reveal and open the shown file.
    fn rebuild_more(&mut self, cx: &mut Context<Self>) {
        let mut items = Vec::new();
        if let Some(path) = self.target.as_ref().and_then(single_path) {
            let absolute = self.model.read(cx).repository().root().join(&path);
            let copy = path.to_string_lossy().into_owned();
            let reveal = absolute.clone();
            items.push(
                MenuItem::new("diff.more.copy-path", "Copy Path")
                    .icon(LucideIcon::Copy)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                    }),
            );
            items.push(
                MenuItem::new("diff.more.reveal", "Show in Finder")
                    .icon(LucideIcon::FolderOpen)
                    .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
            );
            items.push(
                MenuItem::new("diff.more.open", "Open in Default App")
                    .icon(LucideIcon::ExternalLink)
                    .on_click(move |_, _, cx| cx.open_with_system(&absolute)),
            );
            let staged = match self.target {
                Some(DiffTarget::Unstaged(_)) => Some(false),
                Some(DiffTarget::Staged(_)) => Some(true),
                _ => None,
            };
            if let Some(staged) = staged {
                let model = self.model.clone();
                items.push(
                    MenuItem::new("diff.more.diff-tool", "Open in Diff Tool")
                        .icon(LucideIcon::SquareArrowUpRightExit)
                        .on_click(move |_, _, cx| {
                            open_diff_tool(&model, path.clone(), staged, cx);
                        }),
                );
            }
        }
        if !items.is_empty() {
            items.push(MenuItem::separator());
        }
        // What the next load uses, so the menu agrees with the diff even
        // when another window changed it.
        let current = crate::settings::get(cx).diff_algorithm;
        let pane = cx.entity().downgrade();
        items.push(MenuItem::submenu(
            "diff.more.algorithm",
            format!("Diff Algorithm: {}", current.label()),
            bonsai_git::DiffAlgorithm::ALL.map(|algorithm| {
                let pane = pane.clone();
                MenuItem::new(
                    SharedString::from(format!("diff.algorithm.{algorithm:?}")),
                    algorithm.label(),
                )
                .description(algorithm.description())
                .radio(algorithm == current)
                .on_click(move |_, _, cx| {
                    let _ = pane.update(cx, |pane, cx| pane.set_algorithm(algorithm, cx));
                })
            }),
        ));
        let whole = crate::settings::get(cx).diff_function_context;
        items.push(
            MenuItem::new("diff.more.function-context", "Show Whole Functions")
                .description("Each change's whole function")
                .checked(whole)
                .on_click(move |_, _, cx| {
                    let _ = pane.update(cx, |pane, cx| pane.set_function_context(!whole, cx));
                }),
        );
        let mark_moved = crate::settings::get(cx).diff_mark_moved;
        let pane = cx.entity().downgrade();
        items.push(
            MenuItem::new("diff.more.mark-moved", "Mark Moved Lines")
                .description("Tints code that only moved")
                .checked(mark_moved)
                .on_click(move |_, _, cx| {
                    let _ = pane.update(cx, |pane, cx| pane.set_mark_moved(!mark_moved, cx));
                }),
        );
        let show_words = self.show_words;
        let pane = cx.entity().downgrade();
        items.push(
            MenuItem::new("diff.more.words", "Show Changed Words")
                .description("For prose, even when lines re-wrap")
                .checked(show_words)
                .on_click(move |_, _, cx| {
                    let _ = pane.update(cx, |pane, cx| pane.set_show_words(!show_words, cx));
                }),
        );
        // Copies only show in whole commits and ranges: a single file's
        // diff can't name where it was copied from.
        if self.copies_apply() {
            let find_copies = self.find_copies;
            let pane = cx.entity().downgrade();
            items.push(
                MenuItem::new("diff.more.copies", "Find Copied Files")
                    .description("From any file, not only changed ones; slower")
                    .checked(find_copies)
                    .on_click(move |_, _, cx| {
                        let _ = pane.update(cx, |pane, cx| pane.set_find_copies(!find_copies, cx));
                    }),
            );
        }
        items.push(MenuItem::separator());
        let hide_blank = self.hide_blank;
        let pane = cx.entity().downgrade();
        items.push(
            MenuItem::new("diff.more.hide-blank", "Hide Blank Line Changes")
                .description("When every changed line is empty")
                .checked(hide_blank)
                .on_click(move |_, _, cx| {
                    let _ = pane.update(cx, |pane, cx| pane.set_hide_blank(!hide_blank, cx));
                }),
        );
        let pane = cx.entity().downgrade();
        let item = match &self.hide_pattern {
            Some(pattern) => MenuItem::new(
                "diff.more.hide-matching",
                format!("Hide Lines Matching {pattern}"),
            )
            .checked(true)
            .on_click(move |_, _, cx| {
                let _ = pane.update(cx, |pane, cx| pane.set_hide_pattern(None, cx));
            }),
            None => MenuItem::new("diff.more.hide-matching", "Hide Lines Matching…")
                .description("When every changed line matches")
                .on_click(move |_, window, cx| {
                    let _ = pane.update(cx, |pane, cx| pane.edit_hide_pattern(window, cx));
                }),
        };
        items.push(item);
        self.more.update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Whether some changes are left out, so the patch on screen can't be
    /// applied back line by line.
    fn hides_changes(&self) -> bool {
        self.whitespace != Whitespace::Show
            || self.hide_blank
            || self.hide_pattern.is_some()
            || (!self.converted.is_empty() && !self.show_raw)
    }

    /// Shows converted files as stored, or converted again.
    pub fn set_show_raw(&mut self, raw: bool, cx: &mut Context<Self>) {
        self.show_raw = raw;
        self.load(false, cx);
        cx.notify();
    }

    /// Shows files of `kind` as text from now on, in this clone. Every
    /// diff reloads once it's done.
    pub fn show_readable(
        &mut self,
        kind: &'static bonsai_git::ReadableKind,
        cx: &mut Context<Self>,
    ) {
        self.readable_error = None;
        self.model.update(cx, |model, cx| {
            model.run_read_only(
                format!(
                    "{READABLE_OPERATION}show {} as text",
                    kind.name.to_lowercase()
                ),
                move |repository| repository.set_readable_diff(kind.id, true),
                cx,
            );
        });
        cx.notify();
    }

    /// The strip about a text converter: what it does to the diff.
    fn converted_text(&self) -> Option<String> {
        let ((path, driver), more) = self.converted.split_first()?;
        let driver = if driver.starts_with("bonsai-") {
            "Readable Diffs"
        } else {
            driver.as_str()
        };
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        Some(match (self.show_raw, more.len()) {
            (false, 0) => format!(
                "{name} is shown converted to text by \u{201c}{driver}\u{201d}, so its lines can't be staged or applied."
            ),
            (false, n) => format!(
                "{name} and {n} more are shown converted to text by their diff drivers, so no lines in this diff can be staged or applied."
            ),
            (true, 0) => format!("Showing {name} as stored, without \u{201c}{driver}\u{201d}."),
            (true, _) => "Showing files as stored, without their diff drivers.".to_owned(),
        })
    }

    /// What is left out of the diff, such as "Whitespace changes".
    fn hidden_summary(&self) -> Option<String> {
        let mut sentences = Vec::new();
        if self.whitespace != Whitespace::Show {
            sentences.push("Whitespace changes are hidden.".to_owned());
        }
        if let Some(only) = self.hidden_lines() {
            sentences.push(format!("Changes made only of {only} are hidden."));
        }
        (!sentences.is_empty()).then(|| sentences.join(" "))
    }

    /// The lines whose changes are hidden, such as "blank lines or lines
    /// matching ^import": Git leaves out a change only when every line of
    /// it is one of them.
    fn hidden_lines(&self) -> Option<String> {
        match (self.hide_blank, &self.hide_pattern) {
            (false, None) => None,
            (true, None) => Some("blank lines".to_owned()),
            (false, Some(pattern)) => Some(format!("lines matching {pattern}")),
            (true, Some(pattern)) => Some(format!("blank lines or lines matching {pattern}")),
        }
    }

    /// Whether this target can show copies: a single file's diff can't
    /// name where it was copied from.
    fn copies_apply(&self) -> bool {
        matches!(
            self.target,
            Some(DiffTarget::Commit(_) | DiffTarget::Range { .. })
        )
    }

    /// Looks for copied files too, or stops.
    pub fn set_find_copies(&mut self, find: bool, cx: &mut Context<Self>) {
        if self.find_copies != find {
            self.find_copies = find;
            // Can take a while on a big repository: show it's working.
            self.status = PaneStatus::Loading;
            self.load(false, cx);
        }
        self.rebuild_more(cx);
        cx.notify();
    }

    /// Finds renames in this diff however many files changed.
    pub fn find_all_renames(&mut self, cx: &mut Context<Self>) {
        self.unlimited_renames = true;
        self.status = PaneStatus::Loading;
        self.load(false, cx);
        cx.notify();
    }

    /// Leaves out changes that only add or remove blank lines, or stops.
    pub fn set_hide_blank(&mut self, hide: bool, cx: &mut Context<Self>) {
        if self.hide_blank != hide {
            self.hide_blank = hide;
            self.load(false, cx);
        }
        self.rebuild_more(cx);
        cx.notify();
    }

    /// Leaves out changes whose every line matches `pattern`, or stops.
    pub fn set_hide_pattern(&mut self, pattern: Option<String>, cx: &mut Context<Self>) {
        let pattern = pattern.filter(|pattern| !pattern.trim().is_empty());
        if let Some(pattern) = &pattern {
            let remembered = pattern.clone();
            let _ = crate::settings::update(cx, |settings| settings.diff_hide_pattern = remembered);
        }
        self.pattern_editor = None;
        self.pattern_error = None;
        if self.hide_pattern != pattern {
            self.hide_pattern = pattern;
            self.load(false, cx);
        }
        self.rebuild_more(cx);
        cx.notify();
    }

    /// Hides by the pattern in the field once Git accepts it, or says
    /// why it doesn't there.
    fn apply_hide_pattern(&mut self, pattern: String, cx: &mut Context<Self>) {
        if pattern.trim().is_empty() {
            self.set_hide_pattern(None, cx);
            return;
        }
        let checked = self
            .model
            .read(cx)
            .repository()
            .check_ignore_pattern(&pattern);
        match checked {
            Ok(()) => self.set_hide_pattern(Some(pattern), cx),
            Err(error) => {
                self.pattern_error = Some(error.to_string().into());
                cx.notify();
            }
        }
    }

    /// Opens the field for a pattern to hide lines by, with the last one
    /// used in it.
    pub fn edit_hide_pattern(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last = crate::settings::get(cx).diff_hide_pattern.clone();
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder("An extended regular expression, such as ^import ");
            state.set_value(last, window, cx);
            state
        });
        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let pattern = input.read(cx).value().to_string();
                this.apply_hide_pattern(pattern, cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.pattern_editor = Some((input, subscription));
        cx.notify();
    }

    /// The strip under the toolbar while lines are hidden, or while the
    /// pattern to hide them by is being written.
    fn render_hide_strip(&self, theme: &UiTheme, cx: &mut Context<Self>) -> Option<gpui_kit::Div> {
        let c = &theme.colors;
        let strip = || {
            div()
                .min_h(px(40.))
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(12.))
                .py(px(4.))
                .border_b_1()
                .border_color(c.border)
        };
        self.target.as_ref()?;
        if let Some((input, _)) = &self.pattern_editor {
            let input = input.clone();
            let error = self.pattern_error.clone();
            return Some(
                strip()
                    .flex_wrap()
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child("Hide lines matching"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&input).aria_label("Pattern to hide lines by")),
                    )
                    .child(
                        Button::new("diff.hide-pattern.apply")
                            .size(ButtonSize::Sm)
                            .label("Hide")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let pattern = input.read(cx).value().to_string();
                                this.apply_hide_pattern(pattern, cx);
                            })),
                    )
                    .child(
                        Button::new("diff.hide-pattern.cancel")
                            .size(ButtonSize::Sm)
                            .variant(ButtonVariant::Ghost)
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pattern_editor = None;
                                this.pattern_error = None;
                                cx.notify();
                            })),
                    )
                    .when_some(error, |this, error| {
                        this.child(
                            div()
                                .w_full()
                                .text_xs()
                                .text_color(c.destructive)
                                .child(error),
                        )
                    }),
            );
        }
        let summary = format!("Hiding changes made only of {}", self.hidden_lines()?);
        let tip = summary.clone();
        Some(
            strip()
                .child(
                    lucide(LucideIcon::EyeOff)
                        .size(px(14.))
                        .text_color(c.muted_foreground),
                )
                .child(
                    div()
                        .id("diff.hide.summary")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .tooltip(move |_, cx| text_tooltip(tip.clone().into(), cx))
                        .child(summary),
                )
                .child(
                    Button::new("diff.hide.show-all")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Ghost)
                        .label("Show All")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.hide_blank = false;
                            this.hide_pattern = None;
                            this.load(false, cx);
                            this.rebuild_more(cx);
                        })),
                ),
        )
    }

    /// The moved lines, in the theme's info color over the red or green
    /// bar that still says which side each line is on.
    fn moved_decorations(&self, theme: &UiTheme) -> Vec<DiffDecoration> {
        let background = theme.colors.info.opacity(0.18);
        self.moved
            .iter()
            .map(|decoration| decoration.clone().with_background(background))
            .collect()
    }

    /// Marks code that moved without changing from now on, in every
    /// repository, or stops. The diff on screen is searched again, not
    /// loaded again.
    pub fn set_mark_moved(&mut self, mark: bool, cx: &mut Context<Self>) {
        let _ = crate::settings::update(cx, |settings| settings.diff_mark_moved = mark);
        self.moved_generation += 1;
        self.moved = Arc::default();
        if mark && let Some(patch) = self.patch.clone() {
            let generation = self.moved_generation;
            let ignore_indent = self.whitespace != Whitespace::Show;
            let task = cx.background_spawn(async move { moved_decorations(&patch, ignore_indent) });
            cx.spawn(async move |this, cx| {
                let moved = task.await;
                let _ = this.update(cx, |this, cx| {
                    if this.moved_generation == generation {
                        this.moved = Arc::new(moved);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.rebuild_more(cx);
        cx.notify();
    }

    /// Shows the whole function around each change from now on, in every
    /// repository, or goes back to a few lines, and shows this diff again.
    pub fn set_function_context(&mut self, whole: bool, cx: &mut Context<Self>) {
        let _ = crate::settings::update(cx, |settings| settings.diff_function_context = whole);
        if self.function_context != whole {
            self.load(false, cx);
        }
        self.rebuild_more(cx);
    }

    /// Lines up diffs with `algorithm` from now on, in every repository,
    /// and shows this one again with it.
    pub fn set_algorithm(&mut self, algorithm: bonsai_git::DiffAlgorithm, cx: &mut Context<Self>) {
        if self.algorithm == algorithm {
            return;
        }
        let _ = crate::settings::update(cx, |settings| settings.diff_algorithm = algorithm);
        self.load(false, cx);
        self.rebuild_more(cx);
    }

    /// The line actions the shown diff offers: none while whitespace or
    /// lines are hidden, or a converter shows the file (the patch would not
    /// apply).
    fn line_actions(&self) -> Vec<DiffAction> {
        if self.hides_changes() {
            return Vec::new();
        }
        let mut actions = match self.target {
            Some(DiffTarget::Unstaged(_)) => vec![
                DiffAction::new("stage", "Stage Lines").icon(LucideIcon::Plus),
                DiffAction::new("stash", "Stash Lines").icon(LucideIcon::Archive),
                DiffAction::new("discard", "Discard Lines…")
                    .icon(LucideIcon::Undo2)
                    .destructive(true),
            ],
            Some(DiffTarget::Staged(_)) => {
                vec![DiffAction::new("unstage", "Unstage Lines").icon(LucideIcon::Minus)]
            }
            // Part of a new file: the index gets it with only these lines.
            Some(DiffTarget::Untracked(_)) => {
                vec![DiffAction::new("stage", "Stage Lines").icon(LucideIcon::Plus)]
            }
            // Resolutions are against a merge Git never wrote down.
            Some(DiffTarget::Commit(_)) if self.maybe_resolutions() => Vec::new(),
            Some(DiffTarget::Commit(_)) => {
                let mut actions = vec![
                    DiffAction::new("apply", "Apply Lines").icon(LucideIcon::Cherry),
                    DiffAction::new("revert", "Revert Lines").icon(LucideIcon::Undo2),
                ];
                if self.removable {
                    actions.push(
                        DiffAction::new("remove", "Remove from Commit").icon(LucideIcon::Scissors),
                    );
                }
                actions
            }
            // A stash, or a comparison of two commits: bring its lines over.
            Some(DiffTarget::Range { .. }) => {
                vec![DiffAction::new("apply", "Apply Lines").icon(LucideIcon::Cherry)]
            }
            _ => Vec::new(),
        };
        // A new file has no history to search.
        if self.target.is_some() && !matches!(self.target, Some(DiffTarget::Untracked(_))) {
            actions.push(
                DiffAction::new("history", "Find Where This Changed").icon(LucideIcon::Clock),
            );
        }
        // Resolutions' removed lines number Git's own merge, not a commit.
        if self.web.is_some()
            && matches!(self.target, Some(DiffTarget::Commit(_)))
            && !self.maybe_resolutions()
        {
            actions.push(DiffAction::new("link", "Copy Link to Lines").icon(LucideIcon::Link));
        }
        actions
    }

    /// The first added or removed line in a selection, trimmed: what to
    /// search history for.
    fn selected_code(&self, range: &DiffLineRange) -> Option<String> {
        let partial = self.partial(range, ApplyMode::Stage)?;
        partial
            .lines()
            .filter(|line| !line.starts_with("+++") && !line.starts_with("---"))
            .find_map(|line| line.strip_prefix('+').or_else(|| line.strip_prefix('-')))
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    }

    /// The gutter button beside each hunk: Stage for unstaged changes,
    /// Unstage for staged ones, Revert for a commit's, Apply for a stash or
    /// comparison.
    fn hunk_action(&self) -> Option<DiffAction> {
        if self.hides_changes() {
            return None;
        }
        match self.target {
            // Part of a new file too.
            Some(DiffTarget::Unstaged(_) | DiffTarget::Untracked(_)) => {
                Some(DiffAction::new("stage", "Stage Hunk").icon(LucideIcon::Plus))
            }
            Some(DiffTarget::Staged(_)) => {
                Some(DiffAction::new("unstage", "Unstage Hunk").icon(LucideIcon::Minus))
            }
            Some(DiffTarget::Commit(_)) if self.maybe_resolutions() => None,
            Some(DiffTarget::Commit(_)) => {
                Some(DiffAction::new("revert", "Revert Hunk").icon(LucideIcon::Undo2))
            }
            Some(DiffTarget::Range { .. }) => {
                Some(DiffAction::new("apply", "Apply Hunk").icon(LucideIcon::Cherry))
            }
            _ => None,
        }
    }

    /// Stages, unstages or (after confirming) discards the selected lines.
    pub fn act(&mut self, intent: &DiffIntent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(range) = &intent.range else { return };
        self.notice = None;
        if intent.action.as_ref() == "link" {
            self.copy_link(range, cx);
            return;
        }
        if intent.action.as_ref() == "history" {
            match self.selected_code(range) {
                Some(code) => {
                    self.error = None;
                    cx.emit(DiffPaneEvent::SearchHistory(format!("code:{code}")));
                }
                None => {
                    self.error = Some("Select an added or removed line to search for.".into());
                }
            }
            cx.notify();
            return;
        }
        if intent.action.as_ref() == "stash" {
            self.stash_lines(range, cx);
            return;
        }
        let mode = match intent.action.as_ref() {
            "stage" => ApplyMode::Stage,
            "unstage" => ApplyMode::Unstage,
            "discard" | "revert" | "remove" => ApplyMode::Discard,
            "apply" => ApplyMode::Apply,
            _ => return,
        };
        // A new file's patch has no context for Git to check against, so
        // text the diff couldn't read as UTF-8 would be staged mangled.
        if let Some(DiffTarget::Untracked(path)) = &self.target {
            let root = self.model.read(cx).repository().root().to_path_buf();
            if std::fs::read(root.join(path))
                .is_ok_and(|bytes| std::str::from_utf8(&bytes).is_err())
            {
                self.error = Some(
                    "This file isn't UTF-8 text, so Bonsai can't stage part of it. Stage the whole file instead."
                        .into(),
                );
                cx.notify();
                return;
            }
        }
        let Some(partial) = self.partial(range, mode) else {
            let split = self
                .patch
                .as_deref()
                .is_some_and(|patch| ends_in_two_sections(patch, range, mode));
            self.error = Some(if split {
                "Select lines from one file at a time.".into()
            } else {
                "Select at least one added or removed line.".into()
            });
            cx.notify();
            return;
        };
        if self.refuse_unreadable(&partial, cx) {
            return;
        }
        self.error = None;
        if intent.action.as_ref() == "remove" {
            if let Some(DiffTarget::Commit(oid)) = self.target.clone() {
                self.remove_from_commit(oid, partial, cx);
            }
            return;
        }
        if matches!(intent.action.as_ref(), "revert" | "apply") {
            self.revert(partial, mode, PathBuf::from(range.path().as_ref()), cx);
            return;
        }
        if mode == ApplyMode::Discard {
            self.pending_discard = Some(partial);
            self.discard.open(window, cx);
            cx.notify();
            return;
        }
        self.apply(partial, mode, cx);
    }

    /// Copies a link to the selected lines on the repository's site, and
    /// says when the commit isn't on a remote branch yet.
    fn copy_link(&mut self, range: &DiffLineRange, cx: &mut Context<Self>) {
        let (Some(web), Some(DiffTarget::Commit(oid))) = (&self.web, &self.target) else {
            return;
        };
        let parent = self
            .details
            .as_ref()
            .filter(|details| &details.oid == oid)
            .and_then(|details| details.parents.first());
        let Some(url) = line_link(web, oid, parent, range) else {
            self.error = Some("These lines have no place on the site to link to.".into());
            cx.notify();
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        self.error = None;
        let unpushed = self
            .reach
            .as_ref()
            .is_some_and(|(reached, reach)| reached == oid && reach.remote_branches.is_empty());
        self.notice = Some(if unpushed {
            "Link copied. It opens once this commit is pushed.".into()
        } else {
            "Link copied.".into()
        });
        cx.notify();
    }

    fn partial(&self, range: &DiffLineRange, mode: ApplyMode) -> Option<String> {
        let (from, to) = selection_ends(range);
        partial_patch(self.patch.as_deref()?, range.path(), from, to, mode)
    }

    /// Text the diff couldn't read as UTF-8 shows as replacement characters,
    /// and a patch of them would write those into the file.
    fn refuse_unreadable(&mut self, partial: &str, cx: &mut Context<Self>) -> bool {
        let shows = |line: &str| line.contains(char::REPLACEMENT_CHARACTER);
        // A file that is UTF-8 on disk can hold that character itself.
        let paths = match &self.target {
            Some(DiffTarget::Unstaged(paths)) => paths.as_slice(),
            Some(DiffTarget::Untracked(path)) => std::slice::from_ref(path),
            _ => &[],
        };
        let root = self.model.read(cx).repository().root();
        let on_disk = !paths.is_empty()
            && paths.iter().all(|path| {
                std::fs::read(root.join(path))
                    .is_ok_and(|bytes| std::str::from_utf8(&bytes).is_ok())
            });
        let unreadable = partial
            .lines()
            .any(|line| (line.starts_with('-') || !on_disk) && shows(line));
        if unreadable {
            self.error = Some(
                "Some of these lines may not be UTF-8 text, so Bonsai can't take only them. Stage or discard the whole file instead."
                    .into(),
            );
            cx.notify();
        }
        unreadable
    }

    fn apply(&mut self, partial: String, mode: ApplyMode, cx: &mut Context<Self>) {
        let name = match mode {
            ApplyMode::Stage => "Stage lines",
            ApplyMode::Unstage => "Unstage lines",
            ApplyMode::Discard => "Discard lines",
            ApplyMode::Apply => "Apply lines",
        };
        // Discarding lines rewrites the file; save it so undo can restore it.
        let backup = match (&self.target, mode) {
            (Some(DiffTarget::Unstaged(paths)), ApplyMode::Discard) => paths.clone(),
            _ => Vec::new(),
        };
        let hints = UndoHints {
            backup,
            ..UndoHints::default()
        };
        self.model.update(cx, |model, cx| {
            model.run_with(
                name,
                hints,
                move |repository| repository.apply_patch(&partial, mode),
                cx,
            );
        });
    }

    /// Takes a commit's selected changes back out of the work tree, as a
    /// revert of just those lines would, or with [`ApplyMode::Apply`] brings
    /// them in, as a cherry-pick of them would. The file is saved first, so
    /// ⌘Z puts it back.
    /// Stashes the selected unstaged lines on their own and takes them out
    /// of the file.
    fn stash_lines(&mut self, range: &DiffLineRange, cx: &mut Context<Self>) {
        let (Some(stage), Some(discard)) = (
            self.partial(range, ApplyMode::Stage),
            self.partial(range, ApplyMode::Discard),
        ) else {
            let split = self
                .patch
                .as_deref()
                .is_some_and(|patch| ends_in_two_sections(patch, range, ApplyMode::Stage));
            self.error = Some(if split {
                "Select lines from one file at a time.".into()
            } else {
                "Select at least one added or removed line.".into()
            });
            cx.notify();
            return;
        };
        if self.refuse_unreadable(&stage, cx) {
            return;
        }
        self.error = None;
        let path = PathBuf::from(range.path().as_ref());
        let file = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let message = format!("Lines from {file}");
        // Undo writes the file back as it was and drops the new stash:
        // Git won't pop a stash into a file with other changes.
        let hints = UndoHints {
            backup: vec![path],
            ..UndoHints::default()
        };
        self.model.update(cx, |model, cx| {
            model.run_with(
                "Stash lines",
                hints,
                move |repository| repository.stash_lines(&message, &stage, &discard),
                cx,
            );
        });
    }

    /// Whether the shown commit is on the current branch and has one
    /// parent, so lines can be taken out of it by rewriting the branch.
    fn commit_on_current_branch(&self, cx: &gpui_kit::App) -> bool {
        let Some(DiffTarget::Commit(oid)) = &self.target else {
            return false;
        };
        let one_parent = self
            .details
            .as_ref()
            .is_some_and(|details| &details.oid == oid && details.parents.len() == 1);
        let Some(snapshot) = self.model.read(cx).snapshot() else {
            return false;
        };
        let bonsai_git::Head::Branch { name, .. } = &snapshot.head else {
            return false;
        };
        if snapshot.operation.is_some() {
            return false;
        }
        one_parent
            && self
                .reach()
                .is_some_and(|reach| reach.branches.contains(name))
    }

    /// Takes the selected lines out of `oid`, rewriting the commits after
    /// it, and leaves them in the work tree as uncommitted changes.
    fn remove_from_commit(&mut self, oid: Oid, partial: String, cx: &mut Context<Self>) {
        let name = format!("Remove lines from {}", oid.short());
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| {
                    repository
                        .remove_from_commit(oid.as_str(), &partial)
                        .map(drop)
                },
                cx,
            );
        });
    }

    fn revert(&mut self, partial: String, mode: ApplyMode, path: PathBuf, cx: &mut Context<Self>) {
        let hints = UndoHints {
            backup: vec![path],
            ..UndoHints::default()
        };
        let (name, conflict) = if mode == ApplyMode::Apply {
            ("Apply lines", APPLY_CONFLICT)
        } else {
            ("Revert lines", REVERT_CONFLICT)
        };
        self.model.update(cx, |model, cx| {
            model.run_with(
                name,
                hints,
                move |repository| {
                    repository
                        .apply_patch(&partial, mode)
                        .map_err(|error| match error {
                            bonsai_git::Error::Failed { .. } => {
                                bonsai_git::Error::Refused(conflict.into())
                            }
                            other => other,
                        })
                },
                cx,
            );
        });
    }

    fn render_discard(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let popup = confirm::popup(
            "diff.discard",
            "Discard these lines?",
            "The selected changes go back to the staged or committed version. You can undo this with ⌘Z.",
            cx,
        )
        .child(
            Confirm::new(
                "diff.discard",
                "Discard",
                |this: &mut Self, window, cx| {
                    this.pending_discard = None;
                    this.discard.close(window, cx);
                },
                |this, window, cx| {
                    this.discard.close(window, cx);
                    if let Some(partial) = this.pending_discard.take() {
                        this.apply(partial, ApplyMode::Discard, cx);
                    }
                },
            )
            .footer(cx),
        );
        let this = cx.entity().downgrade();
        dialog("diff.discard", &self.discard, popup, window, cx).on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |pane, cx| {
                pane.pending_discard = None;
                cx.notify();
            });
            true
        })
    }

    #[must_use]
    pub fn details(&self) -> Option<&CommitDetails> {
        self.details.as_ref()
    }

    /// Whether the pane shows a merge commit's conflict resolutions.
    #[must_use]
    pub fn showing_resolutions(&self) -> bool {
        self.remerge && self.details.as_ref().is_some_and(|d| d.parents.len() == 2)
    }

    /// Whether the patch may be a merge's resolutions, which apply to no
    /// real tree: true until the commit is known not to be a merge.
    fn maybe_resolutions(&self) -> bool {
        let Some(DiffTarget::Commit(oid)) = &self.target else {
            return false;
        };
        // Either the patch on screen or the one on its way.
        (self.remerge || self.loaded_remerge)
            && !self
                .details
                .as_ref()
                .is_some_and(|d| d.oid == *oid && d.parents.len() != 2)
    }

    /// Shows a merge commit's conflict resolutions, or what it brought in.
    pub fn set_remerge(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.remerge != on {
            self.remerge = on;
            self.load(false, cx);
        }
    }

    /// For a merge commit, when Git can tell: the choice between what the
    /// merge brought in and how its conflicts were resolved.
    fn render_merge_view(
        &self,
        details: &CommitDetails,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        // Git skips octopus merges.
        if details.parents.len() != 2
            || self.model.read(cx).repository().git().version() < bonsai_git::REMERGE_DIFF_SINCE
        {
            return None;
        }
        let c = &theme.colors;
        let views = [(false, "Brought In"), (true, "Conflict Resolutions")];
        let mut group = ToggleGroup::new("diff.merge-view")
            .aria_label("What the merge shows")
            .segmented(true)
            .value(Some(SharedString::from(if self.remerge {
                "1"
            } else {
                "0"
            })));
        for (i, (_, label)) in views.iter().enumerate() {
            group = group.item(
                ToggleGroupItem::new(
                    SharedString::from(format!("diff.merge-view.{i}")),
                    i.to_string(),
                )
                .aria_label(*label)
                .child(div().text_xs().child(*label)),
            );
        }
        let view = cx.entity().downgrade();
        let group = group.on_change(move |next, _, cx| {
            if let Some((on, _)) = next
                .first()
                .and_then(|i| i.parse::<usize>().ok())
                .and_then(|i| views.get(i))
            {
                let on = *on;
                let _ = view.update(cx, |view, cx| view.set_remerge(on, cx));
            }
        });
        let hint = if self.remerge {
            "What was changed by hand, against the merge Git would make on its own: how conflicts were settled, and any other edits."
        } else {
            "What the merge brought into the first parent."
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().flex().child(group))
                .child(div().text_xs().text_color(c.muted_foreground).child(hint))
                .into_any_element(),
        )
    }

    fn render_details(
        &self,
        details: &CommitDetails,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let c = &theme.colors;
        let when = |time: i64| {
            u64::try_from(time)
                .ok()
                .map(|s| std::time::UNIX_EPOCH + std::time::Duration::from_secs(s))
                .map_or_default(crate::activity_panel::ago)
        };
        // A check just made is newer than what History read.
        let checked = match &self.signature_check {
            Some((oid, Some(Ok(check)), _)) if *oid == details.oid => Some(check.signature.status),
            _ => None,
        };
        let card_shown = self
            .signature_check
            .as_ref()
            .is_some_and(|(oid, result, _)| *oid == details.oid && result.is_some());
        let (signature, signature_color, signature_icon) =
            match checked.unwrap_or(details.signature) {
                SignatureStatus::Unsigned => (None, c.muted_foreground, LucideIcon::Shield),
                SignatureStatus::Good => (Some("Verified"), c.success, LucideIcon::ShieldCheck),
                SignatureStatus::GoodUntrusted => (
                    Some("Untrusted key"),
                    c.warning,
                    LucideIcon::ShieldExclamationPoint,
                ),
                SignatureStatus::Bad => (Some("Bad signature"), c.destructive, LucideIcon::ShieldX),
                SignatureStatus::Unknown => {
                    (Some("Unverified"), c.muted_foreground, LucideIcon::Shield)
                }
            };
        let (summary, body) = details
            .message
            .split_once('\n')
            .map_or((details.message.as_str(), ""), |(s, b)| (s, b.trim()));
        let (prose, mut trailers) = split_trailers(body);
        // Co-authors are named in the byline already.
        trailers.retain(|trailer| !trailer.key.eq_ignore_ascii_case("co-authored-by"));
        let short = |oid: &bonsai_git::Oid| oid.as_str().chars().take(7).collect::<String>();
        let dark = theme.mode == crate::ui::theme::ThemeMode::Dark;
        let full_hash = details.oid.as_str().to_owned();
        let co_authors = co_authors(&details.message, &details.author_email);
        let mut byline = format!("authored {}", when(details.author_time));
        if details.committer_email != details.author_email {
            byline.push_str(" · committed by ");
            byline.push_str(&details.committer_name);
        }
        let pill = |text: String| {
            div()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(c.muted)
                .font_family(theme.fonts.mono.clone())
                .text_xs()
                .child(text)
        };
        let checks = self.render_checks(&details.oid, theme, cx);
        let reach = self.render_reach(theme, cx);
        let signature_check = self.render_signature_check(details, theme, cx);
        let pulls = self.render_pulls(&details.oid, theme, cx);
        let can_add_note = details.notes.is_none()
            && self
                .note_editor
                .as_ref()
                .is_none_or(|(oid, _)| *oid != details.oid);
        let add_note = can_add_note.then(|| {
            div()
                .id("diff.note.add")
                .flex()
                .items_center()
                .gap(px(4.))
                .px(px(6.))
                .py(px(2.))
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|this| this.bg(c.muted).text_color(c.foreground))
                .on_click(cx.listener(|this, _, window, cx| this.start_note(window, cx)))
                .child(
                    lucide(LucideIcon::StickyNote)
                        .size(px(12.))
                        .text_color(c.muted_foreground),
                )
                .child("Add Note")
        });
        let note = self.render_note(details, theme, cx);
        let files = self.state.read(cx).files().to_vec();
        let merge_view = self.render_merge_view(details, theme, cx);
        let map = crate::change_map::change_map(&map_input(&files), MAP_MIN_FILES);
        let selected = self
            .map_folder
            .as_ref()
            .and_then(|key| map.iter().position(|share| share.folder == key.0));
        let mut shown = vec![selected.is_none(); files.len()];
        if let Some(share) = selected.map(|ix| &map[ix]) {
            for &ix in &share.files {
                shown[ix] = true;
            }
        }
        let change_map =
            (!map.is_empty()).then(|| self.render_change_map(&map, selected, theme, cx));
        let (shown_count, shown_added, shown_removed) = files
            .iter()
            .zip(&shown)
            .filter(|(_, shown)| **shown)
            .fold((0, 0, 0), |(n, a, r), (f, _)| {
                (n + 1, a + f.additions(), r + f.deletions())
            });
        let file_rows = files
            .iter()
            .enumerate()
            .filter(|(ix, _)| shown[*ix])
            .map(|(ix, file)| {
                let path = file.path().clone();
                let (folder, name) = path
                    .rsplit_once('/')
                    .map_or((None, path.to_string()), |(f, n)| {
                        (Some(f.to_owned()), n.to_owned())
                    });
                let (letter, color) = match file.status() {
                    gpui_kit::component::diff::DiffFileStatus::Added => ('A', c.success),
                    gpui_kit::component::diff::DiffFileStatus::Deleted => ('D', c.destructive),
                    gpui_kit::component::diff::DiffFileStatus::Renamed => ('R', c.info),
                    gpui_kit::component::diff::DiffFileStatus::Copied => ('C', c.info),
                    _ => ('M', c.warning),
                };
                let target = path.clone();
                let blame_path = PathBuf::from(path.as_ref());
                let blame_rev = match &self.target {
                    Some(DiffTarget::Commit(oid)) => Some(oid.clone()),
                    _ => None,
                };
                let deleted = matches!(
                    file.status(),
                    gpui_kit::component::diff::DiffFileStatus::Deleted
                );
                div()
                    .id(("diff.commit.file", ix))
                    .group("commit-file")
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(8.))
                    .h(px(26.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|this| this.bg(c.muted))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state
                            .update(cx, |state, cx| state.scroll_to_file(&target, cx));
                    }))
                    .child(
                        lucide(file_icon(std::path::Path::new(path.as_ref())))
                            .size(px(14.))
                            .flex_shrink_0()
                            .text_color(c.muted_foreground),
                    )
                    .child(div().flex_shrink_0().text_sm().child(name))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .when_some(folder, gpui_kit::ParentElement::child),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(4.))
                            .text_xs()
                            .font_family(theme.fonts.mono.clone())
                            .when(file.additions() > 0, |this| {
                                this.child(
                                    div()
                                        .text_color(c.success)
                                        .child(format!("+{}", file.additions())),
                                )
                            })
                            .when(file.deletions() > 0, |this| {
                                this.child(
                                    div()
                                        .text_color(c.destructive)
                                        .child(format!("−{}", file.deletions())),
                                )
                            }),
                    )
                    .when(!deleted, |this| {
                        this.child(
                            div()
                                .id(("diff.commit.file.blame", ix))
                                .flex_shrink_0()
                                .size(px(18.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.))
                                .invisible()
                                .group_hover("commit-file", gpui_kit::Styled::visible)
                                .hover(|this| this.bg(c.accent))
                                .tooltip(|_, cx| text_tooltip("Blame at This Commit".into(), cx))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_blame(blame_path.clone(), blame_rev.clone(), cx);
                                }))
                                .child(
                                    lucide(LucideIcon::ScrollText)
                                        .size(px(12.))
                                        .text_color(c.muted_foreground),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(18.))
                            .h(px(18.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .bg(color.opacity(0.15))
                            .text_color(color)
                            .font_family(theme.fonts.mono.clone())
                            .text_xs()
                            .font_weight(gpui_kit::FontWeight::BOLD)
                            .child(letter.to_string()),
                    )
            });
        let (added, removed) = files
            .iter()
            .fold((0, 0), |(a, r), f| (a + f.additions(), r + f.deletions()));
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(14.))
            .py(px(12.))
            .border_b_1()
            .border_color(c.border)
            .child(
                div()
                    .text_base()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(summary.to_owned()),
            )
            .when(!prose.is_empty(), |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child(prose.to_owned()),
                )
            })
            .when(!trailers.is_empty(), |this| {
                this.child(
                    div()
                        .id("diff.commit.trailers")
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .text_xs()
                        .children(trailers.iter().enumerate().map(|(index, trailer)| {
                            let search = format!("message:{}", trailer.search);
                            div()
                                .id(("diff.commit.trailer", index))
                                .flex()
                                .gap(px(8.))
                                .px(px(4.))
                                .mx(px(-4.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(|row| row.bg(c.accent))
                                .tooltip(|_, cx| {
                                    text_tooltip("Find commits with this trailer".into(), cx)
                                })
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(DiffPaneEvent::SearchHistory(search.clone()));
                                }))
                                .child(
                                    div()
                                        .w(px(120.))
                                        .flex_shrink_0()
                                        .truncate()
                                        .text_color(c.muted_foreground)
                                        .child(trailer.key.clone()),
                                )
                                .child(div().flex_1().min_w_0().child(trailer.value.clone()))
                        })),
                )
            })
            .children(note)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .child(crate::avatar::avatar(
                                &details.author_name,
                                &details.author_email,
                                px(28.),
                                dark,
                            ))
                            .children(co_authors.iter().take(3).map(|(name, email)| {
                                crate::avatar::avatar(name, email, px(28.), dark)
                                    .ml(px(-8.))
                                    .border_2()
                                    .border_color(c.background)
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.))
                                    .text_sm()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .child(with_co_authors(
                                                &details.author_name,
                                                &co_authors,
                                            )),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(c.muted_foreground)
                                            .child(details.author_email.clone()),
                                    ),
                            )
                            .child(div().text_xs().text_color(c.muted_foreground).child(byline)),
                    )
                    .child(
                        div()
                            .id("diff.commit.hash")
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .border_1()
                            .border_color(c.border)
                            .cursor_pointer()
                            .hover(|this| this.bg(c.muted))
                            .tooltip(|_, cx| text_tooltip("Copy Full Hash".into(), cx))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(full_hash.clone()));
                            })
                            .child(
                                div()
                                    .font_family(theme.fonts.mono.clone())
                                    .text_xs()
                                    .child(short(&details.oid)),
                            )
                            .child(
                                lucide(LucideIcon::Copy)
                                    .size(px(12.))
                                    .text_color(c.muted_foreground),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(match details.parents.len() {
                        0 => "Root commit".to_owned(),
                        1 => "Parent".to_owned(),
                        _ => "Parents".to_owned(),
                    })
                    .children(details.parents.iter().enumerate().map(|(i, parent)| {
                        let oid = parent.clone();
                        pill(short(parent))
                            .id(("diff.commit.parent", i))
                            .cursor_pointer()
                            .hover(|this| this.bg(c.accent))
                            .tooltip(|_, cx| text_tooltip("Show in History".into(), cx))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(DiffPaneEvent::ShowInHistory(oid.clone()));
                            }))
                    }))
                    .when_some(signature, |this, signature| {
                        let oid = details.oid.clone();
                        this.child(
                            div()
                                .id("diff.commit.signature")
                                .cursor_pointer()
                                .px(px(4.))
                                .rounded(px(4.))
                                .hover(|this| this.bg(c.muted))
                                .tooltip(move |_, cx| {
                                    text_tooltip(
                                        if card_shown {
                                            "Hide Signature Check"
                                        } else {
                                            "Check Signature"
                                        }
                                        .into(),
                                        cx,
                                    )
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.check_signature(oid.clone(), cx);
                                }))
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .ml(px(6.))
                                .text_color(signature_color)
                                .child(
                                    lucide(signature_icon)
                                        .size(px(12.))
                                        .text_color(signature_color),
                                )
                                .child(signature),
                        )
                    })
                    .when_some(add_note, |this, add_note| {
                        this.child(div().flex_1()).child(add_note)
                    }),
            )
            .children(signature_check)
            .children(reach)
            .children(pulls)
            .children(checks)
            .children(merge_view)
            .when(files.len() > 1, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_xs()
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(c.muted_foreground)
                                .child(if selected.is_some() {
                                    format!("{shown_count} OF {} FILES CHANGED", files.len())
                                } else {
                                    format!("{} FILES CHANGED", files.len())
                                })
                                .child(div().text_color(c.success).child(format!(
                                    "+{}",
                                    if selected.is_some() {
                                        shown_added
                                    } else {
                                        added
                                    }
                                )))
                                .child(div().text_color(c.destructive).child(format!(
                                    "−{}",
                                    if selected.is_some() {
                                        shown_removed
                                    } else {
                                        removed
                                    }
                                ))),
                        )
                        .children(change_map)
                        .child(
                            div()
                                .id("diff.commit.files")
                                .max_h(px(182.))
                                .overflow_y_scroll()
                                .children(file_rows),
                        ),
                )
            })
    }

    /// Narrows the file list and the diff to the change map's share for
    /// `folder` (collapsing the other files), or opens it all again.
    fn set_map_filter(&mut self, folder: Option<MapShare>, cx: &mut Context<Self>) {
        self.map_folder = folder;
        if let Some(first) = self.apply_map_filter(cx) {
            self.state
                .update(cx, |state, cx| state.scroll_to_file(&first, cx));
        }
        cx.notify();
    }

    /// Collapses the files outside the selected share and opens the ones
    /// the map collapsed before that are now inside it (or all of them
    /// with no share, or when the share is gone). The share's first file.
    fn apply_map_filter(&mut self, cx: &mut Context<Self>) -> Option<SharedString> {
        let state = self.state.read(cx);
        let files = state.files();
        let map = crate::change_map::change_map(&map_input(files), MAP_MIN_FILES);
        let share = self
            .map_folder
            .as_ref()
            .and_then(|key| map.iter().find(|share| share.folder == key.0));
        let inside: HashSet<&SharedString> =
            share.map_or_default(|share| share.files.iter().map(|&ix| files[ix].path()).collect());
        let first = share
            .and_then(|share| share.files.first())
            .map(|&ix| files[ix].path().clone());
        let was: HashSet<SharedString> = self.map_collapsed.iter().cloned().collect();
        // Outside the share, and not a file the user collapsed themselves.
        let target: Vec<SharedString> = if share.is_some() {
            files
                .iter()
                .map(DiffFile::path)
                .filter(|path| {
                    !inside.contains(path)
                        && (was.contains(*path) || !state.is_file_collapsed(path))
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let found = share.is_some();
        let target_set: HashSet<&SharedString> = target.iter().collect();
        let open: Vec<SharedString> = self
            .map_collapsed
            .iter()
            .filter(|path| !target_set.contains(path))
            .cloned()
            .collect();
        let close: Vec<SharedString> = target
            .iter()
            .filter(|path| !was.contains(*path))
            .cloned()
            .collect();
        if !found {
            self.map_folder = None;
        }
        self.map_collapsed = target;
        if !open.is_empty() || !close.is_empty() {
            self.state.update(cx, |state, cx| {
                if !open.is_empty() {
                    state.set_files_collapsed(open, false, cx);
                }
                if !close.is_empty() {
                    state.set_files_collapsed(close, true, cx);
                }
            });
        }
        first
    }

    /// Ends the change map's narrowing: opens the files it collapsed.
    fn clear_map_filter(&mut self, cx: &mut Context<Self>) {
        self.map_folder = None;
        self.apply_map_filter(cx);
    }

    /// Where the commit's lines changed, by folder: a bar, and a chip per
    /// folder that narrows the files and the diff to it.
    fn render_change_map(
        &self,
        map: &[crate::change_map::FolderShare],
        selected: Option<usize>,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        let total: usize = map.iter().map(|share| share.weight).sum::<usize>().max(1);
        // One color, fading with each smaller share.
        let shades = [1.0, 0.68, 0.48, 0.34, 0.24, 0.17, 0.12];
        let color = |ix: usize| c.primary.opacity(shades[ix.min(shades.len() - 1)]);
        let percents = crate::change_map::percentages(
            &map.iter().map(|share| share.weight).collect::<Vec<_>>(),
        );
        let label = |share: &crate::change_map::FolderShare| match share.folder.as_deref() {
            None => "Other Folders".to_owned(),
            Some("") => "Top Level".to_owned(),
            // Beside one of its own subfolders: the files right in it.
            Some(folder)
                if map.iter().any(|other| {
                    other.folder.as_deref().is_some_and(|other| {
                        other
                            .strip_prefix(folder)
                            .is_some_and(|rest| rest.starts_with('/'))
                    })
                }) =>
            {
                format!("{folder}/ (files here)")
            }
            Some(folder) => format!("{folder}/"),
        };
        let toggle = |ix: usize| {
            let folder = (selected != Some(ix)).then(|| MapShare(map[ix].folder.clone()));
            cx.listener(move |this: &mut Self, _: &gpui_kit::ClickEvent, _, cx| {
                this.set_map_filter(folder.clone(), cx);
            })
        };
        #[allow(clippy::cast_precision_loss)]
        let fraction = |weight: usize| weight as f32 / total as f32;
        let files_text = |count: usize| {
            if count == 1 {
                "1 file".to_owned()
            } else {
                format!("{count} files")
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pb(px(4.))
            .child(
                div()
                    .flex()
                    .gap(px(1.))
                    .h(px(6.))
                    .w_full()
                    .rounded(px(3.))
                    .overflow_hidden()
                    .children(map.iter().enumerate().map(|(ix, share)| {
                        let tip: SharedString = format!(
                            "{} · {}% of lines changed · {}",
                            label(share),
                            percents[ix],
                            files_text(share.files.len())
                        )
                        .into();
                        div()
                            .id(("diff.change-map.bar", ix))
                            .h_full()
                            .flex_basis(gpui_kit::relative(fraction(share.weight)))
                            .min_w(px(2.))
                            .flex_shrink(1.)
                            .cursor_pointer()
                            .bg(color(ix))
                            .when(selected.is_some_and(|selected| selected != ix), |this| {
                                this.opacity(0.3)
                            })
                            .tooltip(move |_, cx| text_tooltip(tip.clone(), cx))
                            .on_click(toggle(ix))
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .children(map.iter().enumerate().map(|(ix, share)| {
                        let percent = if percents[ix] == 0 {
                            "<1%".to_owned()
                        } else {
                            format!("{}%", percents[ix])
                        };
                        let name = label(share);
                        let tip: SharedString = format!(
                            "{name} · {percent} of lines changed. Click to show only these files."
                        )
                        .into();
                        div()
                            .id(("diff.change-map", ix))
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .px(px(6.))
                            .py(px(2.))
                            .max_w(px(320.))
                            .rounded(px(4.))
                            .text_xs()
                            .cursor_pointer()
                            .when(selected == Some(ix), |this| this.bg(c.accent))
                            .hover(|this| this.bg(c.muted))
                            .tooltip(move |_, cx| text_tooltip(tip.clone(), cx))
                            .on_click(toggle(ix))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(8.))
                                    .rounded(px(2.))
                                    .bg(color(ix)),
                            )
                            .child(div().min_w_0().truncate().child(name))
                            .child(
                                div().flex_shrink_0().text_color(c.muted_foreground).child(
                                    format!("{percent} · {}", files_text(share.files.len())),
                                ),
                            )
                    })),
            )
            .into_any_element()
    }

    /// The commit's note, the editor for it, or nothing.
    fn render_note(
        &self,
        details: &CommitDetails,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let c = &theme.colors;
        let editor = self
            .note_editor
            .as_ref()
            .filter(|(oid, _)| *oid == details.oid)
            .map(|(_, editor)| editor.clone());
        if let Some(editor) = editor {
            return Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(Textarea::new(&editor).aria_label("Note"))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                Button::new("diff.note.cancel")
                                    .variant(ButtonVariant::Outline)
                                    .size(ButtonSize::Sm)
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _, _, cx| this.cancel_note(cx))),
                            )
                            .child(
                                Button::new("diff.note.save")
                                    .size(ButtonSize::Sm)
                                    .label("Save Note")
                                    .on_click(cx.listener(|this, _, _, cx| this.save_note(cx))),
                            ),
                    )
                    .into_any_element(),
            );
        }
        let notes = details.notes.clone()?;
        Some(
            div()
                .id("diff.note")
                .flex()
                .items_start()
                .gap(px(8.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(6.))
                .bg(c.warning.opacity(0.08))
                .border_1()
                .border_color(c.warning.opacity(0.3))
                .child(
                    lucide(LucideIcon::StickyNote)
                        .size(px(14.))
                        .mt(px(2.))
                        .text_color(c.warning),
                )
                .child(div().flex_1().min_w_0().text_sm().child(notes))
                .child(
                    div()
                        .id("diff.note.edit")
                        .flex_shrink_0()
                        .size(px(20.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|this| this.bg(c.muted))
                        .tooltip(|_, cx| text_tooltip("Edit Note".into(), cx))
                        .on_click(cx.listener(|this, _, window, cx| this.start_note(window, cx)))
                        .child(
                            lucide(LucideIcon::Pencil)
                                .size(px(12.))
                                .text_color(c.muted_foreground),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Opens the note editor for the shown commit, with its note in it.
    pub fn start_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(details) = &self.details else {
            return;
        };
        let oid = details.oid.clone();
        let existing = details.notes.clone().unwrap_or_default();
        let editor = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .rows(3)
                .placeholder("A note on this commit, kept apart from its message");
            state.set_value(existing, window, cx);
            state
        });
        editor.update(cx, |editor, cx| editor.focus(window, cx));
        self.note_editor = Some((oid, editor));
        cx.notify();
    }

    pub fn cancel_note(&mut self, cx: &mut Context<Self>) {
        self.note_editor = None;
        cx.notify();
    }

    /// The note being written, if the editor is open.
    #[must_use]
    pub fn note_draft(&self, cx: &gpui_kit::App) -> Option<String> {
        self.note_editor
            .as_ref()
            .map(|(_, editor)| editor.read(cx).value().to_string())
    }

    /// Saves the note, or removes it when it is empty.
    pub fn save_note(&mut self, cx: &mut Context<Self>) {
        let Some((oid, editor)) = self.note_editor.take() else {
            return;
        };
        let text = editor.read(cx).value().to_string();
        let short: String = oid.as_str().chars().take(7).collect();
        self.model.update(cx, |model, cx| {
            model.run(
                format!("{NOTE_OPERATION}{short}"),
                move |repository| repository.set_note(&oid, &text),
                cx,
            );
        });
        cx.notify();
    }

    /// The commit's CI checks: one line that says how they went, and each
    /// check under it when opened. Nothing while there are none to show.
    fn render_checks(
        &self,
        oid: &Oid,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::Div> {
        let c = &theme.colors;
        let Some(Checks::Loaded(checks)) = self.commit_checks(oid) else {
            return None;
        };
        if checks.is_empty() {
            return None;
        }
        let (state, summary) = checks_summary(checks);
        let open = self.checks_open;
        let sha = oid.as_str();
        let rerun = (state == bonsai_providers::CheckState::Failure && self.can_rerun_checks(cx))
            .then(|| {
                let rerunning = self.rerunning.as_deref() == Some(sha);
                let oid = oid.clone();
                Button::new("diff.commit.checks.rerun")
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .child(
                        lucide(LucideIcon::RotateCcw)
                            .size(px(12.))
                            .text_color(c.muted_foreground),
                    )
                    .label(if rerunning {
                        "Starting…"
                    } else {
                        self.rerun_checks_label(cx)
                    })
                    .disabled(rerunning)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.rerun_failed_checks(&oid, cx);
                    }))
            });
        let rerun_error = self
            .rerun_error
            .as_ref()
            .filter(|(failed, _)| failed == sha)
            .map(|(_, error)| error.clone());
        let header = div()
            .id("diff.commit.checks")
            .flex()
            .items_center()
            .gap(px(6.))
            .text_xs()
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| {
                this.checks_open = !this.checks_open;
                cx.notify();
            }))
            .child(
                lucide(check_icon(state))
                    .size(px(14.))
                    .text_color(check_color(state, cx)),
            )
            .child(
                div()
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(summary),
            )
            .child(div().text_color(c.muted_foreground).child(format!(
                "· {} {}",
                checks.len(),
                if checks.len() == 1 { "check" } else { "checks" }
            )))
            .child(
                lucide(if open {
                    LucideIcon::ChevronUp
                } else {
                    LucideIcon::ChevronDown
                })
                .size(px(12.))
                .text_color(c.muted_foreground),
            );
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(header)
            .children(rerun);
        let rows = checks.iter().enumerate().map(|(ix, check)| {
            let url = check.url.clone();
            div()
                .id(("diff.commit.check", ix))
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(6.))
                .h(px(24.))
                .rounded(px(4.))
                .text_xs()
                .when(url.is_some(), |this| {
                    this.cursor_pointer()
                        .hover(|this| this.bg(c.muted))
                        .tooltip(|_, cx| text_tooltip("Open in Browser".into(), cx))
                })
                .on_click(move |_, _, cx| {
                    if let Some(url) = &url {
                        cx.open_url(url);
                    }
                })
                .child(
                    lucide(check_icon(check.state))
                        .size(px(12.))
                        .flex_shrink_0()
                        .text_color(check_color(check.state, cx)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(check.name.clone()),
                )
                .when(check.url.is_some(), |this| {
                    this.child(
                        lucide(LucideIcon::ExternalLink)
                            .size(px(11.))
                            .flex_shrink_0()
                            .text_color(c.muted_foreground),
                    )
                })
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(header)
                .when_some(rerun_error, |this, error| {
                    this.child(div().text_xs().text_color(c.destructive).child(error))
                })
                // The checks are as they were last read.
                .when_some(
                    self.commit_checks_unread(oid).map(SharedString::new),
                    |this, why| {
                        this.child(
                            div()
                                .id("diff.commit.checks.stale")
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
                                .child(div().min_w_0().child(format!("Not updated. {why}"))),
                        )
                    },
                )
                .when(open, |this| {
                    this.child(
                        div()
                            .id("diff.commit.checks.list")
                            .flex()
                            .flex_col()
                            .max_h(px(170.))
                            .overflow_y_scroll()
                            .children(rows),
                    )
                }),
        )
    }

    /// The file (or commit) on the left; navigation, view options and the
    /// More menu on the right.
    fn render_toolbar(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::Div {
        let c = &theme.colors;
        let state = self.state.read(cx);
        let mode = state.mode();
        let (added, removed) = state
            .files()
            .iter()
            .fold((0, 0), |(a, r), f| (a + f.additions(), r + f.deletions()));
        let path = self.target.as_ref().and_then(single_path);
        let title = if let Some(path) = &path {
            {
                let text = path.to_string_lossy();
                let (folder, name) = text
                    .rsplit_once('/')
                    .map_or((None, text.as_ref()), |(f, n)| (Some(f.to_owned()), n));
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .child(
                        lucide(file_icon(path))
                            .size(px(15.))
                            .flex_shrink_0()
                            .text_color(c.muted_foreground),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(name.to_owned()),
                    )
                    .when_some(folder, |this, folder| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(folder),
                        )
                    })
            }
        } else {
            {
                // A commit's card shows its message, so the bar names the commit.
                let text: SharedString = match &self.target {
                    Some(DiffTarget::Commit(oid)) => format!(
                        "Commit {}",
                        oid.as_str().chars().take(7).collect::<String>()
                    )
                    .into(),
                    _ => self.title.clone(),
                };
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(matches!(self.target, Some(DiffTarget::Commit(_))), |this| {
                        this.child(
                            lucide(LucideIcon::GitCommitHorizontal)
                                .size(px(15.))
                                .flex_shrink_0()
                                .text_color(c.muted_foreground),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(text),
                    )
            }
        };
        let line_stats = (self.status == PaneStatus::Ready
            && !self.has_preview()
            && path.is_some())
        .then(|| {
            div()
                .flex()
                .flex_shrink_0()
                .gap(px(6.))
                .text_xs()
                .font_family(theme.fonts.mono.clone())
                .when(added > 0, |this| {
                    this.child(div().text_color(c.success).child(format!("+{added}")))
                })
                .when(removed > 0, |this| {
                    this.child(div().text_color(c.destructive).child(format!("−{removed}")))
                })
        });
        let diff_tools = self.status == PaneStatus::Ready && !self.has_preview();
        // Change navigation, the whole file, wrapping and the layout work
        // on the line diff only.
        let line_tools = diff_tools && !self.showing_words();
        let separator = || div().w(px(1.)).h(px(16.)).mx(px(2.)).bg(c.border);
        let whitespace_hidden = self.whitespace != Whitespace::Show;
        let tools = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(2.))
            .when(line_tools, |this| {
                this.child(
                    tool_button(
                        "diff.previous",
                        LucideIcon::ChevronUp,
                        "Previous Change",
                        false,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, DiffState::previous_change);
                    })),
                )
                .child(
                    tool_button(
                        "diff.next",
                        LucideIcon::ChevronDown,
                        "Next Change",
                        false,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, DiffState::next_change);
                    })),
                )
                .child(separator())
                .child(
                    tool_button(
                        "diff.full-file",
                        if self.full_file {
                            LucideIcon::ArrowsToAxisDashedHorizontal
                        } else {
                            LucideIcon::ArrowsFromAxisDashedHorizontal
                        },
                        if self.full_file {
                            "Show Changes Only"
                        } else {
                            "Show Entire File"
                        },
                        self.full_file,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_full_file(!this.full_file, cx);
                    })),
                )
                .child(
                    tool_button(
                        "diff.wrap",
                        LucideIcon::TextWrap,
                        if self.wrap {
                            "Don't Wrap Lines"
                        } else {
                            "Wrap Lines"
                        },
                        self.wrap,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.wrap = !this.wrap;
                        cx.notify();
                    })),
                )
            })
            .when(diff_tools || self.status == PaneStatus::Empty, |this| {
                this.child(
                    tool_button(
                        "diff.whitespace",
                        LucideIcon::Space,
                        if whitespace_hidden {
                            "Show Whitespace Changes"
                        } else {
                            "Hide Whitespace Changes"
                        },
                        whitespace_hidden,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let next = match this.whitespace {
                            Whitespace::Show => Whitespace::IgnoreAll,
                            Whitespace::IgnoreAll | Whitespace::IgnoreChanges => Whitespace::Show,
                        };
                        this.set_whitespace(next, cx);
                    })),
                )
            })
            .when(line_tools, |this| {
                let unified = mode != DiffMode::Split;
                this.child(separator())
                    .child(
                        tool_button(
                            "diff.layout.unified",
                            LucideIcon::Rows2,
                            "Unified",
                            unified,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state
                                .update(cx, |state, cx| state.set_mode(DiffMode::Unified, cx));
                            cx.notify();
                        })),
                    )
                    .child(
                        tool_button(
                            "diff.layout.split",
                            LucideIcon::Columns2,
                            "Side by Side",
                            !unified,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state
                                .update(cx, |state, cx| state.set_mode(DiffMode::Split, cx));
                            cx.notify();
                        })),
                    )
            })
            .when_some(
                path.clone()
                    .filter(|_| !matches!(self.target, Some(DiffTarget::Untracked(_)))),
                |this, path| {
                    this.child(separator()).child(
                        tool_button("diff.blame", LucideIcon::ScrollText, "Blame", false, theme)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_blame(path.clone(), None, cx);
                            })),
                    )
                },
            )
            // While a slow copy search loads, its toggle stays reachable.
            .when(path.is_some() || diff_tools || self.find_copies, |this| {
                this.child(
                    Menu::new(&self.more, "More")
                        .trigger_style_with(ghost_trigger(theme, ButtonSize::IconSm))
                        .trigger(
                            lucide(LucideIcon::Ellipsis)
                                .size(px(15.))
                                .text_color(c.foreground),
                        ),
                )
            });
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(40.))
            .px(px(12.))
            .border_b_1()
            .border_color(c.border)
            .child(title)
            .children(line_stats)
            .child(div().flex_1())
            .child(tools)
    }

    /// A Git LFS file: its size and content hash on each side.
    fn render_lfs(lfs: &LfsDiff, theme: &UiTheme) -> gpui_kit::Div {
        let c = &theme.colors;
        let mono = theme.fonts.mono.clone();
        let side =
            |label: &'static str, pointer: Option<&LfsPointer>, plain: Option<u64>, color| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(12.))
                    .py(px(10.))
                    .child(div().w(px(3.)).h(px(28.)).rounded(px(2.)).bg(color))
                    .child(
                        div()
                            .w(px(56.))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(label),
                    )
                    .child(match pointer {
                        Some(pointer) => div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .child(format_bytes(pointer.size)),
                            )
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child(format!("sha256 {}", pointer.short())),
                            ),
                        None => match plain {
                            Some(size) => div()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .child(format_bytes(size)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(c.muted_foreground)
                                        .child("In the repository, not Git LFS"),
                                ),
                            None => div()
                                .text_sm()
                                .text_color(c.muted_foreground)
                                .child("Not stored with LFS"),
                        },
                    })
            };
        let headline = match (&lfs.before, &lfs.after) {
            (Some(before), Some(after)) if after.size >= before.size => {
                format!("{} larger", format_bytes(after.size - before.size))
            }
            (Some(before), Some(after)) => {
                format!("{} smaller", format_bytes(before.size - after.size))
            }
            (None, Some(_)) if lfs.plain_before.is_some() && lfs.uncommitted => {
                "Moved into Git LFS; commit it to keep it out of the repository".to_owned()
            }
            (None, Some(_)) if lfs.plain_before.is_some() => "Moved into Git LFS".to_owned(),
            (None, Some(_)) => "Added to Git LFS".to_owned(),
            (Some(_), None) if lfs.plain_after.is_some() => {
                "Moved out of Git LFS, back into the repository".to_owned()
            }
            (Some(_), None) => "No longer in Git LFS".to_owned(),
            (None, None) => String::new(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(16.))
            .p(px(16.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        lucide(LucideIcon::HardDrive)
                            .size(px(20.))
                            .text_color(c.foreground),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .child(if lfs.after.is_some() {
                                        format!("{} is stored with Git LFS", lfs.path)
                                    } else {
                                        format!("{} is no longer stored with Git LFS", lfs.path)
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child(headline),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(c.border)
                    .child(side("Before", lfs.before.as_ref(), lfs.plain_before, c.destructive))
                    .child(
                        side("After", lfs.after.as_ref(), lfs.plain_after, c.success)
                            .border_t_1()
                            .border_color(c.border),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(
                        "Git keeps a small pointer in each commit; the contents live on the LFS server and download when you check them out.",
                    ),
            )
    }

    /// A submodule's new commit: where it moved and the commits on the way.
    fn render_submodule(
        moved: &SubmoduleMove,
        theme: &UiTheme,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let c = &theme.colors;
        let mono = theme.fonts.mono.clone();
        let short = |oid: &Option<Oid>| oid.as_ref().map_or_default(|o| o.short().to_string());
        let headline = match (&moved.from, &moved.to) {
            (Some(_), Some(_)) => {
                format!("Moved from {} to {}", short(&moved.from), short(&moved.to))
            }
            (None, Some(_)) => format!("Added at {}", short(&moved.to)),
            (Some(_), None) => format!("Removed, was at {}", short(&moved.from)),
            (None, None) => "Changed".to_owned(),
        };
        let commit_row = |commit: &SubmoduleCommit, color| {
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(10.))
                .py(px(6.))
                .border_b_1()
                .border_color(c.border)
                .text_sm()
                .child(div().w(px(3.)).h(px(16.)).rounded(px(2.)).bg(color))
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(mono.clone())
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(commit.oid.short().to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(commit.summary.clone()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(commit.author.clone()),
                )
        };
        let section = |title: String, commits: &[SubmoduleCommit], color| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(c.muted_foreground)
                        .child(title),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(c.border)
                        .overflow_hidden()
                        .children(commits.iter().map(|commit| commit_row(commit, color))),
                )
        };
        let count = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
        div()
            .id("diff.submodule")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(16.))
            .p(px(16.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        lucide(LucideIcon::Package)
                            .size(px(20.))
                            .text_color(c.foreground),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .child(format!("Submodule {}", moved.path.display())),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child(headline),
                            ),
                    ),
            )
            .when(moved.dirty, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(c.warning)
                        .child("The submodule also has uncommitted changes of its own."),
                )
            })
            .when(!moved.readable, |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child("Clone the submodule to see the commits in between."),
                )
            })
            .when(!moved.added.is_empty(), |this| {
                this.child(section(
                    count(moved.added.len(), "new commit"),
                    &moved.added,
                    c.success,
                ))
            })
            .when(!moved.removed.is_empty(), |this| {
                this.child(section(
                    format!(
                        "{} no longer included",
                        count(moved.removed.len(), "commit")
                    ),
                    &moved.removed,
                    c.destructive,
                ))
            })
    }

    /// A changed image: the old and new versions side by side.
    fn render_preview(preview: &ImagePreview, theme: &UiTheme) -> gpui_kit::Div {
        let c = &theme.colors;
        let byte_size = |image: &Arc<Image>| {
            let bytes = image.bytes.len();
            // Tenths of a unit, in integers: "4.5 KB".
            let tenths = |unit: usize| {
                let tenths = (bytes * 10).div_ceil(unit);
                format!("{}.{}", tenths / 10, tenths % 10)
            };
            if bytes < 1024 {
                format!("{bytes} B")
            } else if bytes < 1024 * 1024 {
                format!("{} KB", tenths(1024))
            } else {
                format!("{} MB", tenths(1024 * 1024))
            }
        };
        let side = |label: &'static str, image: Option<&Arc<Image>>, color| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .child(div().text_color(color).child(label))
                        .when_some(image, |this, image| {
                            this.child(div().text_color(c.muted_foreground).child(byte_size(image)))
                        }),
                )
                .child(
                    div()
                        .h(px(320.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .p(px(12.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(c.border)
                        .bg(c.muted.opacity(0.4))
                        .map(|this| match image {
                            Some(image) => this.child(
                                img(image.clone())
                                    .max_w_full()
                                    .max_h_full()
                                    .object_fit(ObjectFit::Contain),
                            ),
                            None => this.child(
                                div()
                                    .text_sm()
                                    .text_color(c.muted_foreground)
                                    .child("No image"),
                            ),
                        }),
                )
        };
        div()
            .size_full()
            .flex()
            .gap(px(16.))
            .p(px(16.))
            .when(preview.before.is_some(), |this| {
                this.child(side("Before", preview.before.as_ref(), c.destructive))
            })
            .child(side(
                if preview.before.is_some() {
                    "After"
                } else {
                    "Added"
                },
                preview.after.as_ref(),
                c.success,
            ))
    }

    /// Show Changed Words: each line in full, removed words struck
    /// through and added ones tinted, numbered as in the new text.
    fn render_words(&self, theme: &UiTheme) -> gpui_kit::AnyElement {
        use bonsai_git::WordKind;
        let c = &theme.colors;
        let files = match &self.words {
            None => {
                return div()
                    .p(px(16.))
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child("Finding the changed words…")
                    .into_any_element();
            }
            Some(Err(error)) => {
                return Self::render_message(
                    LucideIcon::FileDiff,
                    "Couldn't show the changed words",
                    Some(error.to_string()),
                    theme,
                )
                .into_any_element();
            }
            Some(Ok(files)) => files,
        };
        let removed = gpui_kit::HighlightStyle {
            color: Some(gpui_kit::Hsla::from(c.destructive)),
            background_color: Some(gpui_kit::Hsla::from(c.destructive).opacity(0.12)),
            strikethrough: Some(gpui_kit::StrikethroughStyle {
                thickness: px(1.),
                color: Some(gpui_kit::Hsla::from(c.destructive)),
            }),
            ..gpui_kit::HighlightStyle::default()
        };
        let added = gpui_kit::HighlightStyle {
            background_color: Some(gpui_kit::Hsla::from(c.success).opacity(0.22)),
            ..gpui_kit::HighlightStyle::default()
        };
        if !files
            .iter()
            .flat_map(|f| &f.hunks)
            .flat_map(|h| &h.lines)
            .any(bonsai_git::WordLine::changed)
            && !files.iter().any(|f| f.binary)
        {
            return Self::render_message(
                LucideIcon::FileDiff,
                "No words changed",
                Some("Only spacing, line breaks or the file's name or mode changed.".to_owned()),
                theme,
            )
            .into_any_element();
        }
        let several = files.len() > 1;
        let mut shown = 0usize;
        let mut truncated = false;
        let mut column = div()
            .id("diff.words")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .py(px(8.))
            .code_font(&theme.fonts.mono)
            .text_sm();
        'files: for file in files {
            if several {
                column = column.child(
                    div()
                        .px(px(12.))
                        .pt(px(10.))
                        .pb(px(4.))
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(c.muted_foreground)
                        .child(file.path.clone()),
                );
            }
            let note = if file.binary {
                Some("A binary file: no words to compare.")
            } else if file.hunks.is_empty() {
                Some("No words changed: renamed, or only its mode changed.")
            } else {
                None
            };
            if let Some(note) = note {
                column = column.child(
                    div()
                        .px(px(12.))
                        .py(px(4.))
                        .text_color(c.muted_foreground)
                        .child(note),
                );
                continue;
            }
            for (index, hunk) in file.hunks.iter().enumerate() {
                if index > 0 {
                    column = column.child(div().mx(px(12.)).my(px(6.)).h(px(1.)).bg(c.border));
                }
                for (line, number) in hunk.lines.iter().zip(hunk.new_numbers()) {
                    if shown == MAX_WORD_LINES {
                        truncated = true;
                        break 'files;
                    }
                    shown += 1;
                    let mut text = String::new();
                    let mut highlights = Vec::new();
                    for (kind, run) in &line.runs {
                        let start = text.len();
                        text.push_str(run);
                        match kind {
                            WordKind::Same => {}
                            WordKind::Removed => highlights.push((start..text.len(), removed)),
                            WordKind::Added => highlights.push((start..text.len(), added)),
                        }
                    }
                    column = column.child(
                        div()
                            .flex()
                            .w_full()
                            .min_w_0()
                            .when(line.changed(), |row| row.bg(c.muted.opacity(0.5)))
                            .child(
                                div()
                                    .w(px(48.))
                                    .flex_none()
                                    .pr(px(10.))
                                    .text_right()
                                    .text_color(c.muted_foreground)
                                    .child(number.map_or_default(|n| n.to_string())),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .pr(px(12.))
                                    .whitespace_normal()
                                    .child(
                                        gpui_kit::StyledText::new(text).with_highlights(highlights),
                                    ),
                            ),
                    );
                }
            }
        }
        if truncated {
            column = column.child(
                div()
                    .px(px(12.))
                    .py(px(8.))
                    .text_color(c.muted_foreground)
                    .child(format!("Showing the first {MAX_WORD_LINES} lines.")),
            );
        }
        column.into_any_element()
    }

    fn render_message(
        icon: LucideIcon,
        title: &str,
        detail: Option<String>,
        theme: &UiTheme,
    ) -> gpui_kit::Div {
        let c = &theme.colors;
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .p(px(24.))
            .child(lucide(icon).size(px(20.)).text_color(c.muted_foreground))
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(title.to_owned()),
            )
            .when_some(detail, |this, detail| {
                this.child(
                    div()
                        .max_w(px(420.))
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child(detail),
                )
            })
    }
}

pub enum DiffPaneEvent {
    /// Blame asked to show this commit in History.
    ShowInHistory(Oid),
    /// Apply the shown stash, and drop it too when `drop` is set.
    ApplyStash {
        stash: bonsai_git::Stash,
        drop: bool,
    },
    /// Search History for this text, such as `code:` and the selected
    /// line, or `lines:` and a run of blamed lines.
    SearchHistory(String),
    /// Show this pull request, which holds the shown commit, in Pull
    /// Requests.
    ShowPullRequest(u64),
}

impl EventEmitter<DiffPaneEvent> for DiffPane {}

impl DiffPane {
    /// The stash on screen, if the pane shows one.
    fn stash(&self, cx: &gpui_kit::App) -> Option<bonsai_git::Stash> {
        let snapshot = self.model.read(cx).snapshot()?;
        shown_stash(self.target.as_ref(), &snapshot.stashes).cloned()
    }

    /// Where the shown stash came from, and Apply and Apply and Drop, so
    /// a stash being looked at can be brought back from right here.
    fn render_stash_strip(&self, theme: &UiTheme, cx: &mut Context<Self>) -> Option<gpui_kit::Div> {
        let stash = self.stash(cx)?;
        let c = &theme.colors;
        let ago = self
            .stash_time
            .and_then(|time| u64::try_from(time).ok())
            .map(|s| crate::activity_panel::ago(std::time::UNIX_EPOCH + Duration::from_secs(s)));
        let button = |id: &'static str, drop: bool| {
            let stash = stash.clone();
            Button::new(id)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(DiffPaneEvent::ApplyStash {
                        stash: stash.clone(),
                        drop,
                    });
                }))
        };
        let tip = |id: &'static str, text: &'static str, button: Button| {
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .child(button)
                .tooltip(move |_, cx| text_tooltip(text.into(), cx))
        };
        Some(
            div()
                .h(px(40.))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(12.))
                .border_b_1()
                .border_color(c.border)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(stash_origin(&stash.message, ago.as_deref())),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(tip(
                            "diff.stash.apply",
                            "Bring these changes back and keep the stash",
                            button("diff.stash.apply.button", false)
                                .variant(ButtonVariant::Outline)
                                .child(
                                    lucide(LucideIcon::ArchiveRestore)
                                        .size(px(14.))
                                        .text_color(c.foreground),
                                )
                                .label("Apply"),
                        ))
                        .child(tip(
                            "diff.stash.pop",
                            "Bring these changes back and delete the stash",
                            button("diff.stash.pop.button", true)
                                .variant(ButtonVariant::Ghost)
                                .label("Apply and Drop"),
                        )),
                ),
        )
    }
}

impl Render for DiffPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.read_due_checks(cx);
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let body = match &self.status {
            PaneStatus::Nothing => {
                let (title, hint) = self.nothing.unwrap_or((
                    "Nothing selected",
                    "Select a change or a commit to see its diff.",
                ));
                Self::render_message(LucideIcon::FileDiff, title, Some(hint.into()), &theme)
                    .into_any_element()
            }
            .into_any_element(),
            PaneStatus::Loading => div()
                .p(px(16.))
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Loading the diff…")
                .into_any_element(),
            PaneStatus::Empty if self.showing_resolutions() && !self.hides_changes() => Self::render_message(
                LucideIcon::GitMerge,
                "Merged cleanly",
                Some(
                    "Nothing was changed by hand: the result is the merge Git makes on its own."
                        .to_owned(),
                ),
                &theme,
            )
            .into_any_element(),
            PaneStatus::Empty => Self::render_message(
                LucideIcon::Equal,
                "No differences",
                self.hidden_summary(),
                &theme,
            )
            .into_any_element(),
            PaneStatus::TooLarge { bytes } => Self::render_message(
                LucideIcon::TriangleExclamationPoint,
                "This diff is large",
                Some(format!(
                    "It is {} MB. Showing it may take a moment.",
                    bytes.div_ceil(1_048_576)
                )),
                &theme,
            )
            .child(
                Button::new("diff.load-anyway")
                    .variant(ButtonVariant::Outline)
                    .label("Show Anyway")
                    .on_click(cx.listener(|this, _, _, cx| this.load(true, cx))),
            )
            .into_any_element(),
            PaneStatus::Failed(error) => Self::render_message(
                LucideIcon::TriangleExclamationPoint,
                "Bonsai could not load this diff",
                Some(error.to_string()),
                &theme,
            )
            .into_any_element(),
            PaneStatus::Ready if self.submodule.is_some() => {
                Self::render_submodule(self.submodule.as_ref().expect("checked above"), &theme)
                    .into_any_element()
            }
            PaneStatus::Ready if self.lfs.is_some() => {
                Self::render_lfs(self.lfs.as_ref().expect("checked above"), &theme)
                    .into_any_element()
            }
            PaneStatus::Ready if self.mode_change.as_ref().is_some_and(|(_, only)| *only) => {
                let (label, _) = self.mode_change.clone().expect("checked above");
                Self::render_message(
                    LucideIcon::SquareTerminal,
                    &label,
                    Some("Only its permissions changed. The contents are the same.".to_owned()),
                    &theme,
                )
                .into_any_element()
            }
            PaneStatus::Ready if self.endings_only.is_some() => {
                let (before, after) = self.endings_only.expect("checked above");
                Self::render_message(
                    LucideIcon::CornerDownLeft,
                    "Only line endings changed",
                    Some(format!(
                        "Line endings changed from {} to {}.{} Nothing else changed.",
                        endings_name(before),
                        endings_name(after),
                        self.mode_change
                            .as_ref()
                            .map_or_default(|(label, _)| format!(" {label}.")),
                    )),
                    &theme,
                )
                .child(
                    Button::new("diff.show-ending-lines")
                        .variant(ButtonVariant::Outline)
                        .label("Show Changed Lines")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.endings_only = None;
                            this.show_ending_lines = true;
                            cx.notify();
                        })),
                )
                .into_any_element()
            }
            PaneStatus::Ready if self.preview.is_some() => {
                Self::render_preview(self.preview.as_ref().expect("checked above"), &theme)
                    .into_any_element()
            }
            PaneStatus::Ready if self.show_words => {
                // Links to the host, as the line diff sets them.
                self.web = self
                    .model
                    .read(cx)
                    .snapshot()
                    .and_then(|s| crate::web::repository_web(s, cx));
                self.render_words(&theme).into_any_element()
            }
            PaneStatus::Ready => {
                self.web = self
                    .model
                    .read(cx)
                    .snapshot()
                    .and_then(|s| crate::web::repository_web(s, cx));
                self.removable = self.commit_on_current_branch(cx);
                let actions = self.line_actions();
                let view = cx.entity().downgrade();
                let single = self.target.as_ref().and_then(single_path).is_some();
                DiffView::new("diff.view", &self.state)
                    .read_only(actions.is_empty())
                    .selection_actions(actions)
                    .when_some(self.hunk_action(), |view, action| {
                        view.hunk_action(action, self.hunks.clone())
                    })
                    .header_visible(!single)
                    .decorations(self.moved_decorations(&theme))
                    // Line numbers already say where a hunk is; a raw `@@`
                    // header only adds noise.
                    .hunk_separator(DiffHunkSeparator::Simple)
                    .soft_wrap(self.wrap)
                    .on_intent(move |intent, window, cx| {
                        let _ = view.update(cx, |pane, cx| pane.act(intent, window, cx));
                    })
                    .into_any_element()
            }
        };
        if let Some((blame, _)) = &self.blame {
            return div()
                .size_full()
                .child(blame.clone())
                .child(self.render_discard(window, cx));
        }
        let toolbar = self.render_toolbar(&theme, cx);
        div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .when(self.target.is_some(), |this| this.child(toolbar))
            .when_some(self.render_stash_strip(&theme, cx), |this, strip| {
                this.child(strip)
            })
            .when_some(self.render_hide_strip(&theme, cx), |this, strip| {
                this.child(strip)
            })
            .when_some(
                self.details
                    .as_ref()
                    .filter(|_| matches!(self.target, Some(DiffTarget::Commit(_)))),
                |this, details| this.child(self.render_details(details, &theme, cx)),
            )
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .px(px(12.))
                        .py(px(6.))
                        .text_sm()
                        .text_color(c.destructive)
                        .child(error),
                )
            })
            .when_some(
                self.mode_change
                    .clone()
                    .filter(|(_, only)| !only && matches!(self.status, PaneStatus::Ready)),
                |this, (label, _)| {
                    this.child(
                        div()
                            .px(px(12.))
                            .py(px(6.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_sm()
                            .text_color(c.muted_foreground)
                            .child(
                                lucide(LucideIcon::SquareTerminal)
                                    .size(px(14.))
                                    .text_color(c.muted_foreground),
                            )
                            .child(label),
                    )
                },
            )
            .when(
                self.renames_skipped
                    && !self.unlimited_renames
                    && matches!(self.status, PaneStatus::Ready),
                |this| {
                    this.child(
                        div()
                            .px(px(12.))
                            .py(px(6.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_sm()
                            .text_color(c.muted_foreground)
                            .child(
                                lucide(LucideIcon::FileSearch)
                                    .size(px(14.))
                                    .flex_none()
                                    .text_color(c.muted_foreground),
                            )
                            .child(div().flex_1().min_w_0().child(if self.find_copies && self.copies_apply() {
                                "So many files that Git didn't look everywhere for renamed and copied files."
                            } else {
                                "So many files changed that Git didn't look for renamed files: they show as deleted and added."
                            }))
                            .child(
                                Button::new("diff.renames")
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Sm)
                                    .label(if self.find_copies && self.copies_apply() { "Find All" } else { "Find Renames" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.find_all_renames(cx);
                                    })),
                            ),
                    )
                },
            )
            .when(
                self.converter_failed && matches!(self.status, PaneStatus::Ready),
                |this| {
                    this.child(
                        div()
                            .px(px(12.))
                            .py(px(6.))
                            .text_sm()
                            .text_color(c.muted_foreground)
                            .child("A diff driver couldn't convert a file here, so files are shown as stored."),
                    )
                },
            )
            .when_some(
                self.readable
                    .clone()
                    .filter(|_| matches!(self.status, PaneStatus::Ready)),
                |this, (name, kind)| {
                    let error = self.readable_error.clone();
                    this.child(
                        div()
                            .px(px(12.))
                            .py(px(6.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_sm()
                            .text_color(c.muted_foreground)
                            .child(
                                lucide(LucideIcon::FileText)
                                    .size(px(14.))
                                    .flex_none()
                                    .text_color(c.muted_foreground),
                            )
                            .child(div().flex_1().min_w_0().child(match error {
                                Some(error) => format!("Couldn't show {name} as text: {error}"),
                                None => format!(
                                    "{name} is binary. Show {} as text in this copy of the repository? You can change it in Readable Diffs.",
                                    kind.name.to_lowercase()
                                ),
                            }))
                            .child(
                                Button::new("diff.readable")
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Sm)
                                    .label("Show as Text")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        // The button goes, and with it the
                                        // keyboard unless the pane takes it.
                                        window.focus(&this.focus, cx);
                                        this.show_readable(kind, cx);
                                    })),
                            ),
                    )
                },
            )
            .when_some(
                self.converted_text()
                    .filter(|_| matches!(self.status, PaneStatus::Ready)),
                |this, text| {
                    let raw = self.show_raw;
                    this.child(
                        div()
                            .px(px(12.))
                            .py(px(6.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_sm()
                            .text_color(c.muted_foreground)
                            .child(
                                lucide(LucideIcon::FileType)
                                    .size(px(14.))
                                    .flex_none()
                                    .text_color(c.muted_foreground),
                            )
                            .child(div().flex_1().min_w_0().child(text))
                            .child(
                                Button::new("diff.textconv")
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Sm)
                                    .label(if raw {
                                        "Show Converted"
                                    } else {
                                        "Show as Stored"
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.set_show_raw(!raw, cx);
                                    })),
                            ),
                    )
                },
            )
            .when(self.showing_words(), |this| {
                this.child(
                    div()
                        .px(px(12.))
                        .py(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child(
                            lucide(LucideIcon::WholeWord)
                                .size(px(14.))
                                .flex_none()
                                .text_color(c.muted_foreground),
                        )
                        .child(div().flex_1().min_w_0().child(
                            if matches!(
                                self.target,
                                Some(
                                    DiffTarget::Unstaged(_)
                                        | DiffTarget::Staged(_)
                                        | DiffTarget::Untracked(_)
                                )
                            ) {
                                "Showing changed words. Stage and discard lines \
                                             from the line view."
                            } else {
                                "Showing changed words."
                            },
                        ))
                        .child(
                            Button::new("diff.words.off")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Show Lines")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_show_words(false, cx);
                                })),
                        ),
                )
            })
            .when_some(self.notice.clone(), |this, notice| {
                this.child(
                    div()
                        .px(px(12.))
                        .py(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child(
                            lucide(LucideIcon::Check)
                                .size(px(14.))
                                .text_color(c.success),
                        )
                        .child(notice),
                )
            })
            .child(div().flex_1().min_h_0().child(body))
            .child(self.render_discard(window, cx))
    }
}

/// Line endings as the diff pane names them, with the systems that use them.
fn endings_name(endings: bonsai_git::LineEndings) -> &'static str {
    match endings {
        bonsai_git::LineEndings::Lf => "LF (macOS, Linux)",
        bonsai_git::LineEndings::Crlf => "CRLF (Windows)",
        bonsai_git::LineEndings::Mixed => "a mix of LF and CRLF",
    }
}

/// Whether a file's change is its mode alone. Git names the blobs on an
/// `index` line only when the contents differ, which also holds when hidden
/// whitespace leaves no lines to show.
fn mode_only(file: &DiffFile) -> bool {
    !file
        .extended_headers()
        .iter()
        .any(|line| line.starts_with("index "))
        && file.additions() == 0
        && file.deletions() == 0
        && !file.is_binary()
        && file.status() == DiffFileStatus::Modified
}

/// A link to lines of `oid`'s diff on the repository's site: added and
/// kept lines in the commit's file, removed ones in its parent's. A
/// selection across both sides links its added or kept end.
#[must_use]
pub fn line_link(
    web: &WebRepository,
    oid: &Oid,
    parent: Option<&Oid>,
    range: &DiffLineRange,
) -> Option<String> {
    let line = |n: usize| u32::try_from(n).ok();
    let (revision, lines) = if range.side() == range.end_side() {
        let revision = match range.side() {
            DiffSide::Modified => oid.to_string(),
            DiffSide::Original => parent?.to_string(),
        };
        (revision, (line(range.start())?, line(range.end())?))
    } else {
        let n = if range.side() == DiffSide::Modified {
            range.start()
        } else {
            range.end()
        };
        (oid.to_string(), (line(n)?, line(n)?))
    };
    Some(web.file_lines(&revision, range.path(), Some(lines)))
}

/// A trailer as commit details show it, and the text that finds the
/// commits that have it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trailer {
    pub key: String,
    pub value: String,
    pub search: String,
}

/// A commit description split into its prose and the trailers that end
/// it (`Reviewed-by: …`), as (key, value). Trailers count only as a last
/// paragraph of nothing else; as Git reads them, a line starting with
/// whitespace continues the one before, and `cherry-pick -x`'s
/// `(cherry picked from commit …)` line belongs.
#[must_use]
pub fn split_trailers(body: &str) -> (&str, Vec<Trailer>) {
    let body = body.trim_end();
    let lines: Vec<&str> = body.lines().collect();
    let belongs = |line: &&str| {
        crate::composer::is_trailer(line)
            || (line.starts_with([' ', '\t']) && !line.trim().is_empty())
            || line.starts_with("(cherry picked from commit ")
    };
    let count = lines.iter().rev().take_while(|line| belongs(line)).count();
    let start = lines.len() - count;
    let starts_paragraph = start == 0 || lines[start - 1].trim().is_empty();
    let mut trailers: Vec<Trailer> = Vec::new();
    for line in &lines[start..] {
        if let Some((key, value)) = crate::composer::trailer_key(line.trim_end()) {
            trailers.push(Trailer {
                key: key.to_owned(),
                value: value.to_owned(),
                search: line.trim().to_owned(),
            });
        } else if let Some(oid) = line.strip_prefix("(cherry picked from commit ") {
            let oid = oid.trim_end_matches(')').trim();
            trailers.push(Trailer {
                key: "Cherry picked from".to_owned(),
                value: oid.to_owned(),
                search: format!("cherry picked from commit {oid}"),
            });
        } else if let Some(trailer) = trailers.last_mut() {
            // Git matches line by line: the search keeps the first line.
            trailer.value.push(' ');
            trailer.value.push_str(line.trim());
        } else {
            // A continuation with nothing to continue: not a trailer block.
            return (body, Vec::new());
        }
    }
    if trailers.is_empty() || !starts_paragraph {
        return (body, Vec::new());
    }
    let prose = body
        .split_inclusive('\n')
        .take(start)
        .map(str::len)
        .sum::<usize>();
    (body[..prose].trim_end(), trailers)
}

/// The people a commit message credits with `Co-authored-by` trailers, as
/// (name, email), without the author and each person once.
#[must_use]
pub fn co_authors(message: &str, author_email: &str) -> Vec<(String, String)> {
    let mut people: Vec<(String, String)> = Vec::new();
    for line in message.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("co-authored-by") {
            continue;
        }
        let value = value.trim();
        let (name, email) = match value.rsplit_once('<') {
            Some((name, email)) => (name.trim(), email.trim_end_matches('>').trim()),
            None => (value, ""),
        };
        if name.is_empty()
            || (!email.is_empty() && email.eq_ignore_ascii_case(author_email))
            || people
                .iter()
                .any(|(n, e)| (!email.is_empty() && e.eq_ignore_ascii_case(email)) || n == name)
        {
            continue;
        }
        people.push((name.to_owned(), email.to_owned()));
    }
    people
}

/// `Ada`, `Ada and Grace`, `Ada, Grace and Alan`, `Ada and 3 others`.
#[must_use]
pub fn with_co_authors(author: &str, co_authors: &[(String, String)]) -> String {
    match co_authors {
        [] => author.to_owned(),
        [one] => format!("{author} and {}", one.0),
        [one, two] => format!("{author}, {} and {}", one.0, two.0),
        more => format!("{author} and {} others", more.len()),
    }
}

/// Branch names that are usually the main line.
const MAIN_BRANCHES: [&str; 4] = ["main", "master", "trunk", "develop"];

/// How many branches a commit's reach names before `and N more`.
const SHOWN_BRANCHES: usize = 3;

/// The words for a commit's reach: its release (and whether it has one),
/// when the repository has tags, and the branches that contain it.
#[must_use]
pub fn reach_text(reach: &CommitReach) -> (Option<(String, bool)>, String) {
    let release = match &reach.first_tag {
        Some(tag) => Some((format!("Released in {tag}"), true)),
        None if reach.has_tags => Some(("Not released yet".to_owned(), false)),
        None => None,
    };
    // Local branches first; a remote one only adds news when no local
    // branch has the same name.
    let mut names: Vec<&str> = reach.branches.iter().map(String::as_str).collect();
    // The main line says the most, so it comes first.
    names.sort_by_key(|name| !MAIN_BRANCHES.contains(name));
    for remote in &reach.remote_branches {
        let short = remote.split_once('/').map_or(remote.as_str(), |(_, b)| b);
        if !reach.branches.iter().any(|b| b == short) {
            names.push(remote);
        }
    }
    let branches = match names.len() {
        0 => "On no branch".to_owned(),
        n if n <= SHOWN_BRANCHES => format!("On {}", names.join(", ")),
        n => format!(
            "On {} and {} more",
            names[..SHOWN_BRANCHES].join(", "),
            n - SHOWN_BRANCHES
        ),
    };
    (release, branches)
}

/// The selection's first and last lines, as the patch names them.
fn selection_ends(range: &DiffLineRange) -> (LinePosition, LinePosition) {
    let side = |side: DiffSide| match side {
        DiffSide::Original => LineSide::Old,
        DiffSide::Modified => LineSide::New,
    };
    (
        LinePosition::new(side(range.side()), range.start()),
        LinePosition::new(side(range.end_side()), range.end()),
    )
}

/// Whether the selection's ends are each a changed line of `patch` but of
/// different sections: the removal and the addition of a file whose type
/// changed, which can't be applied as one patch.
fn ends_in_two_sections(patch: &str, range: &DiffLineRange, mode: ApplyMode) -> bool {
    let (from, to) = selection_ends(range);
    [from, to]
        .into_iter()
        .all(|end| partial_patch(patch, range.path(), end, end, mode).is_some())
}

/// The `index <old>..<new>` of `file`'s part of the patch `text` (as
/// the new or the old name): empty for a part with no content change,
/// such as a pure rename.
/// Whether a diff failed because a diff driver couldn't convert a file.
fn driver_failed(error: &bonsai_git::Error) -> bool {
    let text = error.to_string();
    text.contains("unable to read files to diff") || text.contains("textconv")
}

fn index_line(text: &str, file: &std::path::Path) -> Option<String> {
    let name = file.to_string_lossy();
    let (old, new) = (format!("a/{name} "), format!(" b/{name}"));
    let mut inside = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if inside {
                // A rename or mode change with no content.
                return Some(String::new());
            }
            inside = rest.starts_with(old.as_str()) || rest.ends_with(new.as_str());
            continue;
        }
        if inside {
            if let Some(index) = line.strip_prefix("index ") {
                return Some(index.split(' ').next().unwrap_or(index).to_owned());
            }
            if line.starts_with("@@") || line.starts_with("--- ") || line.starts_with("GIT binary")
            {
                return Some(String::new());
            }
        }
    }
    inside.then(String::new)
}

#[cfg(test)]
mod tests {
    use bonsai_git::{Git, Repository};
    use gpui_kit::TestAppContext;

    #[test]
    fn links_a_commits_lines_on_its_site() {
        use bonsai_providers::WebRepository;
        use gpui_kit::component::diff::{DiffLineRange, DiffSide};

        let web = WebRepository::from_remote("git@github.com:ada/engine.git", None).unwrap();
        let oid = bonsai_git::Oid::new("a".repeat(40));
        let parent = bonsai_git::Oid::new("b".repeat(40));
        let home = "https://github.com/ada/engine/blob";
        let added = DiffLineRange::new("src/a.rs", DiffSide::Modified, 3, 5);
        assert_eq!(
            super::line_link(&web, &oid, Some(&parent), &added).as_deref(),
            Some(format!("{home}/{oid}/src/a.rs#L3-L5").as_str())
        );
        let removed = DiffLineRange::new("src/a.rs", DiffSide::Original, 8, 8);
        assert_eq!(
            super::line_link(&web, &oid, Some(&parent), &removed).as_deref(),
            Some(format!("{home}/{parent}/src/a.rs#L8").as_str())
        );
        assert_eq!(super::line_link(&web, &oid, None, &removed), None);
        let both = DiffLineRange::new("src/a.rs", DiffSide::Original, 8, 9)
            .with_end_side(DiffSide::Modified);
        assert_eq!(
            super::line_link(&web, &oid, Some(&parent), &both).as_deref(),
            Some(format!("{home}/{oid}/src/a.rs#L9").as_str())
        );
    }

    #[test]
    fn tells_a_selection_across_a_type_change_apart() {
        use bonsai_git::ApplyMode;
        use gpui_kit::component::diff::{DiffLineRange, DiffSide};

        let patch = "\
diff --git a/f b/f
deleted file mode 100644
index 1111111..0000000
--- a/f
+++ /dev/null
@@ -1,2 +0,0 @@
-1
-2
diff --git a/f b/f
new file mode 120000
index 0000000..2222222
--- /dev/null
+++ b/f
@@ -0,0 +1 @@
+target
\\ No newline at end of file
";
        let across =
            DiffLineRange::new("f", DiffSide::Original, 2, 1).with_end_side(DiffSide::Modified);
        assert!(super::ends_in_two_sections(
            patch,
            &across,
            ApplyMode::Stage
        ));
        let removal = DiffLineRange::new("f", DiffSide::Original, 1, 2);
        assert!(super::ends_in_two_sections(
            patch,
            &removal,
            ApplyMode::Stage
        ));
        let elsewhere = DiffLineRange::new("g", DiffSide::Original, 1, 2);
        assert!(!super::ends_in_two_sections(
            patch,
            &elsewhere,
            ApplyMode::Stage
        ));
    }

    #[test]
    fn splits_the_trailers_off_a_description() {
        let owned = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let split = |body| {
            let (prose, trailers) = super::split_trailers(body);
            let pairs: Vec<(String, String)> =
                trailers.into_iter().map(|t| (t.key, t.value)).collect();
            (prose, pairs)
        };
        assert_eq!(
            split("Why.\n\nReviewed-by: Grace\nFixes: #4\n"),
            ("Why.", owned(&[("Reviewed-by", "Grace"), ("Fixes", "#4")]))
        );
        assert_eq!(
            split("Reviewed-by: Grace"),
            ("", owned(&[("Reviewed-by", "Grace")]))
        );
        assert_eq!(
            split(
                "Why.\n\nSigned-off-by: Ada\nLink: https://example.com/a\n  /long\n(cherry picked from commit abc123)"
            ),
            (
                "Why.",
                owned(&[
                    ("Signed-off-by", "Ada"),
                    ("Link", "https://example.com/a /long"),
                    ("Cherry picked from", "abc123")
                ])
            )
        );
        // A line like a trailer at the end of prose stays prose.
        assert_eq!(
            split("It works.\nNote: mostly"),
            ("It works.\nNote: mostly", vec![])
        );
        assert_eq!(split(""), ("", vec![]));
        let (_, trailers) =
            super::split_trailers("x\n\nLink: a\n  b\n(cherry picked from commit abc)");
        let searches: Vec<&str> = trailers.iter().map(|t| t.search.as_str()).collect();
        assert_eq!(searches, ["Link: a", "cherry picked from commit abc"]);
    }

    #[test]
    fn reads_co_authors_from_trailers() {
        let message = "Plant the orchard\n\nBody text: not a trailer.\n\nCo-authored-by: Grace Hopper <grace@example.com>\nco-authored-by: Ada <ADA@example.com>\nCo-Authored-By: Grace Hopper <grace@example.com>\nCo-authored-by: Alan\n";
        let people = super::co_authors(message, "ada@example.com");
        assert_eq!(
            people,
            [
                ("Grace Hopper".to_owned(), "grace@example.com".to_owned()),
                ("Alan".to_owned(), String::new()),
            ]
        );
        assert_eq!(super::with_co_authors("Ada", &[]), "Ada");
        assert_eq!(
            super::with_co_authors("Ada", &people),
            "Ada, Grace Hopper and Alan"
        );
        assert_eq!(
            super::with_co_authors("Ada", &people[..1]),
            "Ada and Grace Hopper"
        );
        let many = vec![people[0].clone(); 3];
        assert_eq!(super::with_co_authors("Ada", &many), "Ada and 3 others");
    }

    use super::*;

    #[test]
    fn reads_an_lfs_files_pointers_from_its_patch() {
        let patch = "diff --git a/cover.psd b/cover.psd\nindex 80d7d50..9a95d3b 100644\n--- a/cover.psd\n+++ b/cover.psd\n@@ -1,3 +1,3 @@\n version https://git-lfs.github.com/spec/v1\n-oid sha256:aaaa\n-size 2048\n+oid sha256:bbbb\n+size 4096\n";
        let files = DiffFile::parse(patch).unwrap();
        let lfs = LfsDiff::read(&files, patch).expect("an LFS file");
        assert_eq!(lfs.path.as_ref(), "cover.psd");
        assert_eq!(lfs.before.unwrap().size, 2048);
        assert_eq!(lfs.after.unwrap().size, 4096);
    }

    #[test]
    fn finds_the_blobs_of_a_binary_patch() {
        let patch = "diff --git a/a.psd b/a.psd\nindex 50d8073..26e3e2a 100644\nGIT binary patch\nliteral 3\n";
        assert_eq!(index_oids(patch), Some(("50d8073", "26e3e2a")));
        assert_eq!(index_oids("@@ -1 +1 @@\n"), None);
    }

    #[gpui_kit::test]
    fn loads_work_tree_diffs_and_follows_the_files(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        std::fs::write(dir.path().join("notes.md"), "# Notes\n").unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let pane = cx.new(|cx| DiffPane::new(model.clone(), cx));
        cx.run_until_parked();

        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Untracked("notes.md".into())),
                "notes.md".into(),
                cx,
            );
        });
        cx.run_until_parked();
        pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.status(), &PaneStatus::Ready);
            let state = pane.state().read(cx);
            assert_eq!(state.files().len(), 1);
            assert_eq!(state.files()[0].additions(), 1);
        });

        // Part of a new file can be staged, a line or a hunk at a time.
        pane.read_with(cx, |pane, _| {
            let actions = pane.line_actions();
            assert_eq!(actions.len(), 1);
            assert_eq!(actions[0].id.as_ref(), "stage");
            assert!(pane.hunk_action().is_some());
        });

        // Staging the file empties the untracked diff on the next snapshot.
        model.update(cx, |model, cx| {
            model.run("Stage", |r| r.stage(&["notes.md".into()]), cx);
        });
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| assert_eq!(pane.status(), &PaneStatus::Ready));

        pane.update(cx, |pane, cx| pane.show(None, SharedString::default(), cx));
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.status(), &PaneStatus::Nothing);
        });
    }

    #[gpui_kit::test]
    fn lines_that_are_not_utf8_are_never_written_by_part(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
            full.extend_from_slice(args);
            git.run(&git.command(full).cwd(dir.path()))
                .unwrap()
                .stdout_lossy()
        };
        let path = dir.path().join("latin1.txt");
        std::fs::write(&path, b"one\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "Start"]);
        let text = b"one\ncaf\xe9\n";
        std::fs::write(&path, text).unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let pane = cx.new(|cx| DiffPane::new(model.clone(), cx));
        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Unstaged(vec!["latin1.txt".into()])),
                "latin1.txt".into(),
                cx,
            );
        });
        cx.run_until_parked();
        let cx = cx.add_empty_window();
        for action in ["stage", "stash"] {
            cx.update(|window, cx| {
                pane.update(cx, |pane, cx| {
                    let range = DiffLineRange::new("latin1.txt", DiffSide::Modified, 2, 2);
                    pane.error = None;
                    pane.act(
                        &DiffIntent {
                            action: action.into(),
                            path: "latin1.txt".into(),
                            range: Some(range),
                        },
                        window,
                        cx,
                    );
                    assert!(
                        pane.error.as_ref().is_some_and(|e| e.contains("UTF-8")),
                        "{action}: {:?}",
                        pane.error
                    );
                });
            });
            cx.run_until_parked();
            assert_eq!(std::fs::read(&path).unwrap(), text);
            assert_eq!(run(&["diff", "--cached", "--name-only"]), "");
            assert_eq!(run(&["stash", "list"]), "");
        }
    }

    #[gpui_kit::test]
    fn shows_how_a_merge_resolved_its_conflicts(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = Git::locate(None).unwrap();
        if git.version() < bonsai_git::REMERGE_DIFF_SINCE {
            return;
        }
        let repository = Repository::init(&git, root, Some("main")).unwrap();
        let run = |args: &[&str]| {
            let mut full = vec![
                "-c",
                "user.name=B",
                "-c",
                "user.email=b@e",
                "-c",
                "commit.gpgsign=false",
            ];
            full.extend_from_slice(args);
            git.run_unchecked(&git.command(full).cwd(root)).unwrap()
        };
        std::fs::write(root.join("f.txt"), "a\nb\nc\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "base"]);
        run(&["switch", "-qc", "topic"]);
        std::fs::write(root.join("f.txt"), "a\nT\nc\n").unwrap();
        run(&["commit", "-qam", "topic"]);
        run(&["switch", "-q", "main"]);
        std::fs::write(root.join("f.txt"), "a\nM\nc\n").unwrap();
        run(&["commit", "-qam", "main"]);
        run(&["merge", "-q", "topic"]);
        std::fs::write(root.join("f.txt"), "a\nM+T\nc\n").unwrap();
        run(&["commit", "-qam", "merged"]);
        let merge = Oid::new(run(&["rev-parse", "HEAD"]).stdout_lossy().trim());

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let pane = cx.new(|cx| DiffPane::new(model.clone(), cx));
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            pane.show(Some(DiffTarget::Commit(merge)), "merged".into(), cx);
        });
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert!(!pane.showing_resolutions());
            assert!(
                !pane
                    .patch
                    .as_deref()
                    .unwrap_or_default()
                    .contains("<<<<<<<")
            );
        });
        pane.update(cx, |pane, cx| pane.set_remerge(true, cx));
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert!(pane.showing_resolutions());
            let patch = pane.patch.as_deref().unwrap_or_default();
            assert!(patch.contains("-<<<<<<<"), "{patch}");
            assert!(patch.contains("+M+T"), "{patch}");
            assert_eq!(pane.line_actions().len(), 1, "only Find Where This Changed");
            assert!(pane.hunk_action().is_none());
        });
    }

    #[gpui_kit::test]
    fn shows_diffs_with_the_chosen_algorithm(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
            full.extend_from_slice(args);
            git.run(&git.command(full).cwd(dir.path())).unwrap();
        };
        // Myers pairs `frob`'s lines with `fib`'s; patience keeps `frob`
        // whole and adds `fib` above it.
        let frob = "#include <stdio.h>\n\n// Frobs foo heartily\nint frobnitz(int foo)\n{\n    int i;\n    for(i = 0; i < 10; i++)\n    {\n        printf(\"Your answer is: \");\n        printf(\"%d\\n\", foo);\n    }\n}\n\nint fact(int n)\n{\n    if(n > 1)\n    {\n        return fact(n-1) * n;\n    }\n    return 1;\n}\n\nint main(int argc, char **argv)\n{\n    frobnitz(fact(10));\n}\n";
        let fib = "#include <stdio.h>\n\nint fib(int n)\n{\n    if(n > 2)\n    {\n        return fib(n-1) + fib(n-2);\n    }\n    return 1;\n}\n\n// Frobs foo heartily\nint frobnitz(int foo)\n{\n    int i;\n    for(i = 0; i < 10; i++)\n    {\n        printf(\"%d\\n\", foo);\n    }\n}\n\nint main(int argc, char **argv)\n{\n    frobnitz(fib(10));\n}\n";
        std::fs::write(dir.path().join("a.rs"), frob).unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "Start"]);
        std::fs::write(dir.path().join("a.rs"), fib).unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let pane = cx.new(|cx| DiffPane::new(model.clone(), cx));
        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Unstaged(vec!["a.rs".into()])),
                "a.rs".into(),
                cx,
            );
        });
        cx.run_until_parked();
        let frob_moved = |pane: &DiffPane| {
            pane.patch
                .as_deref()
                .unwrap()
                .contains("-// Frobs foo heartily")
        };
        pane.read_with(cx, |pane, _| assert!(frob_moved(pane)));

        pane.update(cx, |pane, cx| {
            pane.set_algorithm(bonsai_git::DiffAlgorithm::Patience, cx);
        });
        cx.run_until_parked();
        pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.status(), &PaneStatus::Ready);
            assert!(!frob_moved(pane), "{:?}", pane.patch);
            assert_eq!(
                crate::settings::get(cx).diff_algorithm,
                bonsai_git::DiffAlgorithm::Patience,
                "remembered for every diff"
            );
        });
    }

    #[gpui_kit::test]
    fn shows_the_changed_words_of_a_rewrapped_paragraph(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
            full.extend_from_slice(args);
            git.run(&git.command(full).cwd(dir.path())).unwrap();
        };
        let path = dir.path().join("a.md");
        std::fs::write(&path, "Prune in late winter, before the buds\nopen.\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "Start"]);
        std::fs::write(&path, "Prune in late winter,\nbefore the buds break.\n").unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let pane = cx.new(|cx| DiffPane::new(model.clone(), cx));
        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Unstaged(vec!["a.md".into()])),
                "a.md".into(),
                cx,
            );
        });
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| assert!(pane.words.is_none()));

        pane.update(cx, |pane, cx| pane.set_show_words(true, cx));
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            let Some(Ok(files)) = &pane.words else {
                panic!("{:?}", pane.words);
            };
            let changed: Vec<(bonsai_git::WordKind, String)> = files[0].hunks[0]
                .lines
                .iter()
                .flat_map(|line| line.runs.clone())
                .filter(|(kind, _)| *kind != bonsai_git::WordKind::Same)
                .collect();
            // Only the swapped word, though both lines changed.
            assert_eq!(
                changed,
                [
                    (bonsai_git::WordKind::Removed, "open".to_owned()),
                    (bonsai_git::WordKind::Added, "break".to_owned()),
                ]
            );
        });

        // Turning it off drops them.
        pane.update(cx, |pane, cx| pane.set_show_words(false, cx));
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| assert!(pane.words.is_none()));
    }

    #[gpui_kit::test]
    fn change_map_narrows_the_diff_and_keeps_it_on_reload(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            let mut full = vec![
                "-c",
                "user.name=Ada",
                "-c",
                "user.email=ada@example.com",
                "-c",
                "commit.gpgsign=false",
            ];
            full.extend_from_slice(args);
            git.run(&git.command(full).cwd(dir.path())).unwrap()
        };
        for folder in ["a", "b"] {
            std::fs::create_dir(dir.path().join(folder)).unwrap();
            for name in ["1", "2"] {
                std::fs::write(dir.path().join(folder).join(name), "x\n").unwrap();
            }
        }
        run(&["add", "."]);
        run(&["commit", "-qm", "Start"]);
        let commit = Oid::new(run(&["rev-parse", "HEAD"]).record.stdout.trim());
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let pane = cx.new(|cx| DiffPane::new(model.clone(), cx));
        pane.update(cx, |pane, cx| {
            pane.show(Some(DiffTarget::Commit(commit.clone())), "Start".into(), cx);
        });
        cx.run_until_parked();
        let collapsed = |pane: &DiffPane, cx: &gpui_kit::App| -> Vec<String> {
            let state = pane.state.read(cx);
            state
                .files()
                .iter()
                .filter(|file| state.is_file_collapsed(file.path()))
                .map(|file| file.path().to_string())
                .collect()
        };
        let a = Some(MapShare(Some("a".into())));
        let b = Some(MapShare(Some("b".into())));
        pane.update(cx, |pane, cx| {
            pane.set_map_filter(a.clone(), cx);
            assert_eq!(collapsed(pane, cx), vec!["b/1", "b/2"]);
            assert_eq!(pane.map_folder, a);
            // Another folder swaps which files are closed.
            pane.set_map_filter(b.clone(), cx);
            assert_eq!(collapsed(pane, cx), vec!["a/1", "a/2"]);
            // Clicking it again shows everything.
            pane.set_map_filter(None, cx);
            assert_eq!(collapsed(pane, cx).len(), 0);
            // A file the user closed stays closed.
            pane.state
                .update(cx, |state, cx| state.set_file_collapsed("b/1", true, cx));
            pane.set_map_filter(a.clone(), cx);
            pane.set_map_filter(None, cx);
            assert_eq!(collapsed(pane, cx), vec!["b/1"]);
            pane.state
                .update(cx, |state, cx| state.set_file_collapsed("b/1", false, cx));
            pane.set_map_filter(b.clone(), cx);
            pane.load(false, cx);
        });
        cx.run_until_parked();
        // A reload of the same commit keeps the narrowing.
        pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.map_folder, b);
            assert_eq!(collapsed(pane, cx), vec!["a/1", "a/2"]);
        });
        // Another commit lets go of it.
        pane.update(cx, |pane, cx| {
            pane.show(None, "".into(), cx);
            assert_eq!(pane.map_folder, None);
        });
    }

    #[gpui_kit::test]
    fn readable_diffs_keep_text_files_stageable_and_survive_a_failing_driver(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
            full.extend_from_slice(args);
            git.run(&git.command(full).cwd(dir.path())).unwrap();
        };
        std::fs::write(
            dir.path().join("Info.plist"),
            "<plist>\n<key>a</key>\n</plist>\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("f.bin"), b"A\0\x01one\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "Start"]);
        repository.set_readable_diff("plist", true).unwrap();
        std::fs::write(
            dir.path().join("Info.plist"),
            "<plist>\n<key>b</key>\n</plist>\n",
        )
        .unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let pane = cx.new(|cx| DiffPane::new(model.clone(), cx));
        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Unstaged(vec!["Info.plist".into()])),
                "Info.plist".into(),
                cx,
            );
        });
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert!(pane.converted.is_empty(), "{:?}", pane.converted);
            assert_ne!(pane.line_actions().len(), 0);
        });

        // A driver that fails: the diff shows as stored, and says why.
        std::fs::write(
            dir.path().join(".git/info/attributes"),
            "*.bin diff=broken\n",
        )
        .unwrap();
        run(&["config", "diff.broken.textconv", "false"]);
        std::fs::write(dir.path().join("f.bin"), b"A\0\x01two\n").unwrap();
        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Unstaged(vec!["f.bin".into()])),
                "f.bin".into(),
                cx,
            );
        });
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert!(matches!(pane.status, PaneStatus::Ready));
            assert!(pane.converter_failed);
            assert!(pane.patch.as_deref().unwrap().contains("GIT binary patch"));
        });
    }

    #[gpui_kit::test]
    fn converted_files_offer_no_line_actions_until_shown_as_stored(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
            full.extend_from_slice(args);
            git.run(&git.command(full).cwd(dir.path())).unwrap();
        };
        std::fs::write(dir.path().join(".gitattributes"), "*.bin diff=hexy\n").unwrap();
        std::fs::write(dir.path().join("f.bin"), b"A\0\x01one\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "Start"]);
        run(&["config", "diff.hexy.textconv", "od -c"]);
        std::fs::write(dir.path().join("f.bin"), b"A\0\x01two\n").unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let pane = cx.new(|cx| DiffPane::new(model.clone(), cx));
        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Unstaged(vec!["f.bin".into()])),
                "f.bin".into(),
                cx,
            );
        });
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.converted.len(), 1, "{:?}", pane.converted);
            assert_eq!(pane.line_actions().len(), 0);
            assert!(pane.hunk_action().is_none());
            assert!(pane.converted_text().unwrap().contains("hexy"));
        });

        pane.update(cx, |pane, cx| pane.set_show_raw(true, cx));
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert!(pane.patch.as_deref().unwrap().contains("GIT binary patch"));
            assert!(
                pane.converted_text()
                    .unwrap()
                    .starts_with("Showing f.bin as stored")
            );
        });
    }

    #[gpui_kit::test]
    fn shows_whole_functions_when_asked(cx: &mut TestAppContext) {
        use std::fmt::Write as _;
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
            full.extend_from_slice(args);
            git.run(&git.command(full).cwd(dir.path())).unwrap();
        };
        let body = |n: &str| {
            let mut text = String::from("struct Counter;\n\nimpl Counter {\n");
            for name in ["first", "second", "third"] {
                let _ = writeln!(text, "    fn {name}(&self) -> u32 {{");
                for i in 0..8 {
                    let _ = writeln!(text, "        let v{i} = {i};");
                }
                let value = if name == "second" { n } else { "1" };
                let _ = write!(text, "        {value}\n    }}\n\n");
            }
            text.push_str("}\n");
            text
        };
        std::fs::write(dir.path().join("a.rs"), body("1")).unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "Start"]);
        std::fs::write(dir.path().join("a.rs"), body("2")).unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let pane = cx.new(|cx| DiffPane::new(model.clone(), cx));
        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Unstaged(vec!["a.rs".into()])),
                "a.rs".into(),
                cx,
            );
        });
        cx.run_until_parked();
        let shows = |pane: &DiffPane, line: &str| pane.patch.as_deref().unwrap().contains(line);
        pane.read_with(cx, |pane, _| {
            assert!(!shows(pane, " fn second(&self)"), "{:?}", pane.patch);
        });

        pane.update(cx, |pane, cx| pane.set_function_context(true, cx));
        cx.run_until_parked();
        pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.status(), &PaneStatus::Ready);
            assert!(shows(pane, " fn second(&self)"), "{:?}", pane.patch);
            let patch = pane.patch.as_deref().unwrap();
            assert_eq!(patch.matches("let v0 = 0;").count(), 1, "{patch}");
            assert!(crate::settings::get(cx).diff_function_context);
            assert_eq!(pane.state.read(cx).context_lines(), None, "nothing folded");
        });
    }

    #[gpui_kit::test]
    fn marks_code_that_moved(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            let mut full = vec!["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
            full.extend_from_slice(args);
            git.run(&git.command(full).cwd(dir.path())).unwrap();
        };
        let helper = "fn helper() -> u32 {\n    compute_the_answer(42)\n}\n";
        let main = "fn main() {\n    run();\n}\n";
        std::fs::write(dir.path().join("a.rs"), format!("{helper}{main}")).unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "Start"]);
        std::fs::write(dir.path().join("a.rs"), format!("{main}{helper}")).unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let pane = cx.new(|cx| DiffPane::new(model.clone(), cx));
        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Unstaged(vec!["a.rs".into()])),
                "a.rs".into(),
                cx,
            );
        });
        cx.run_until_parked();
        pane.read_with(cx, |pane, cx| {
            let theme = crate::ui::theme::UiTheme::read(cx).clone();
            let marks: Vec<_> = pane
                .moved_decorations(&theme)
                .iter()
                .map(|mark| {
                    let range = mark.range();
                    (
                        range.path().to_string(),
                        range.side(),
                        range.start(),
                        range.end(),
                    )
                })
                .collect();
            assert_eq!(
                marks,
                [
                    ("a.rs".to_owned(), DiffSide::Original, 1, 3),
                    ("a.rs".to_owned(), DiffSide::Modified, 4, 6)
                ]
            );
        });

        pane.update(cx, |pane, cx| pane.set_mark_moved(false, cx));
        cx.run_until_parked();
        pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.moved.len(), 0);
            assert!(!crate::settings::get(cx).diff_mark_moved);
        });
    }

    #[gpui_kit::test]
    fn stages_and_discards_selected_lines(cx: &mut TestAppContext) {
        use crate::ui::diff::DiffIntent;
        use gpui_kit::component::diff::{DiffLineRange, DiffSide};

        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            git.run(&git.command(args.iter().copied()).cwd(dir.path()))
                .unwrap()
                .stdout_lossy()
        };
        run(&["config", "user.name", "Ada"]);
        run(&["config", "user.email", "ada@example.com"]);
        std::fs::write(dir.path().join("f.txt"), "a\nb\nc\n").unwrap();
        run(&["add", "."]);
        run(&["-c", "commit.gpgsign=false", "commit", "-qm", "base"]);
        std::fs::write(dir.path().join("f.txt"), "a\nX\nb\nY\nc\n").unwrap();

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (pane, cx) = cx.add_window_view(|_, cx| DiffPane::new(model.clone(), cx));
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            pane.show(Some(DiffTarget::Unstaged(Vec::new())), "f.txt".into(), cx);
        });
        cx.run_until_parked();
        let intent = |action: &str, line: usize| DiffIntent {
            action: action.into(),
            path: "f.txt".into(),
            range: Some(DiffLineRange::new("f.txt", DiffSide::Modified, line, line)),
        };

        // Find Where This Changed asks History for the selected line's text.
        let searched = std::rc::Rc::new(std::cell::RefCell::new(None));
        let _events = cx.update({
            let searched = searched.clone();
            |_, cx| {
                cx.subscribe(&pane, move |_, event: &DiffPaneEvent, _| {
                    if let DiffPaneEvent::SearchHistory(code) = event {
                        *searched.borrow_mut() = Some(code.clone());
                    }
                })
            }
        });
        pane.update_in(cx, |pane, window, cx| {
            pane.act(&intent("history", 4), window, cx);
        });
        assert_eq!(searched.borrow().as_deref(), Some("code:Y"));

        pane.update_in(cx, |pane, window, cx| {
            assert_eq!(
                pane.line_actions().len(),
                4,
                "Stage, Stash, Discard and Find"
            );
            assert_eq!(pane.hunks().len(), 1, "X and Y share a hunk");
            assert!(pane.hunk_action().is_some());
            pane.act(&intent("stage", 2), window, cx);
        });
        cx.run_until_parked();
        assert_eq!(run(&["show", ":f.txt"]), "a\nX\nb\nc\n");

        // Discarding asks first, then reverts only the chosen line.
        pane.update_in(cx, |pane, window, cx| {
            pane.act(&intent("discard", 4), window, cx);
            assert!(pane.pending_discard.is_some());
            assert!(pane.discard.is_open());
            let partial = pane.pending_discard.take().unwrap();
            pane.apply(partial, ApplyMode::Discard, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("f.txt")).unwrap(),
            "a\nX\nb\nc\n"
        );

        // A staged diff offers Unstage Lines only.
        pane.update(cx, |pane, cx| {
            pane.show(Some(DiffTarget::Staged(Vec::new())), "f.txt".into(), cx);
        });
        cx.run_until_parked();
        pane.update_in(cx, |pane, window, cx| {
            assert_eq!(pane.line_actions().len(), 2);
            pane.act(&intent("unstage", 2), window, cx);
        });
        cx.run_until_parked();
        assert_eq!(run(&["show", ":f.txt"]), "a\nb\nc\n");
    }

    #[gpui_kit::test]
    fn reverts_chosen_lines_of_a_commit(cx: &mut TestAppContext) {
        use crate::ui::diff::DiffIntent;
        use gpui_kit::component::diff::{DiffLineRange, DiffSide};

        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            git.run(&git.command(args.iter().copied()).cwd(dir.path()))
                .unwrap()
                .stdout_lossy()
        };
        run(&["config", "user.name", "Ada"]);
        run(&["config", "user.email", "ada@example.com"]);
        let file = dir.path().join("f.txt");
        std::fs::write(&file, "a\nb\nc\n").unwrap();
        run(&["add", "."]);
        run(&["-c", "commit.gpgsign=false", "commit", "-qm", "base"]);
        std::fs::write(&file, "a\nX\nb\nY\nc\n").unwrap();
        run(&[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qam",
            "add X and Y",
        ]);
        let added = Oid::new(run(&["rev-parse", "HEAD"]).trim());
        // A later commit, so the revert lands on a file that moved on.
        std::fs::write(&file, "a\nX\nb\nY\nc\nd\n").unwrap();
        run(&["-c", "commit.gpgsign=false", "commit", "-qam", "add d"]);

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (pane, cx) = cx.add_window_view(|_, cx| DiffPane::new(model.clone(), cx));
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            pane.show(Some(DiffTarget::Commit(added)), "add X and Y".into(), cx);
        });
        cx.run_until_parked();
        let intent = |line: usize| DiffIntent {
            action: "revert".into(),
            path: "f.txt".into(),
            range: Some(DiffLineRange::new("f.txt", DiffSide::Modified, line, line)),
        };
        pane.update_in(cx, |pane, window, cx| {
            assert_eq!(
                pane.line_actions().len(),
                4,
                "Apply, Revert Lines, Remove from Commit and Find"
            );
            assert!(pane.hunk_action().is_some());
            pane.act(&intent(4), window, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "a\nX\nb\nc\nd\n",
            "only Y goes, and the later d stays"
        );
        assert_eq!(
            run(&["show", ":f.txt"]),
            "a\nX\nb\nY\nc\nd\n",
            "the index is untouched"
        );

        // Y is gone now, so reverting it again explains why it can't.
        let error = std::rc::Rc::new(std::cell::RefCell::new(None));
        let _events = cx.update({
            let error = error.clone();
            |_, cx| {
                cx.subscribe(&model, move |_, event: &RepositoryEvent, _| {
                    if let RepositoryEvent::OperationFinished { error: Some(e), .. } = event {
                        *error.borrow_mut() = Some(e.to_string());
                    }
                })
            }
        });
        pane.update_in(cx, |pane, window, cx| pane.act(&intent(4), window, cx));
        cx.run_until_parked();
        assert_eq!(error.borrow().as_deref(), Some(REVERT_CONFLICT));
    }

    #[gpui_kit::test]
    fn follows_a_changed_file_as_it_is_edited_and_staged_again(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            git.run(&git.command(args.iter().copied()).cwd(dir.path()))
                .unwrap();
        };
        run(&["config", "user.name", "Ada"]);
        run(&["config", "user.email", "ada@example.com"]);
        run(&["config", "commit.gpgsign", "false"]);
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write("f.txt", "a\n");
        write("g.txt", "a\n");
        run(&["add", "."]);
        run(&["commit", "-qm", "base"]);
        write("f.txt", "a\nfirst\n");
        write("g.txt", "a\nfirst\n");
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (pane, cx) = cx.add_window_view(|_, cx| DiffPane::new(model.clone(), cx));
        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Unstaged(vec!["f.txt".into()])),
                "f.txt".into(),
                cx,
            );
        });
        cx.run_until_parked();
        let refresh = |cx: &mut gpui_kit::VisualTestContext| {
            model.update(cx, RepositoryModel::refresh);
            cx.run_until_parked();
            pane.read_with(cx, |pane, _| pane.patch.clone().unwrap_or_default())
        };
        assert!(refresh(cx).contains("+first"));

        // Still one modified file, so the status is the same.
        write("f.txt", "a\nsecond try\n");
        assert!(refresh(cx).contains("+second try"));

        // Another file's edit leaves the files on screen as they are.
        let state = pane.read_with(cx, |pane, _| pane.state.clone());
        let loads = std::rc::Rc::new(std::cell::Cell::new(0));
        let _sets = cx.update({
            let loads = loads.clone();
            |_, cx| cx.observe(&state, move |_, _| loads.set(loads.get() + 1))
        });
        write("g.txt", "a\nsecond try\n");
        let patch = refresh(cx);
        assert!(patch.contains("+second try") && !patch.contains("g.txt"));
        assert_eq!(loads.get(), 0);

        // Staged, edited, staged again: each time only the index differs.
        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Staged(vec!["f.txt".into()])),
                "f.txt".into(),
                cx,
            );
        });
        run(&["add", "f.txt"]);
        assert!(refresh(cx).contains("+second try"));
        write("f.txt", "a\nthird\n");
        run(&["add", "f.txt"]);
        assert!(refresh(cx).contains("+third"));
    }

    /// Each edit used to start the load over, so a file written to without
    /// a pause was never shown.
    #[gpui_kit::test]
    fn shows_a_file_that_keeps_changing(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let file = dir.path().join("f.txt");
        std::fs::write(&file, "a\n").unwrap();
        git.run(&git.command(["add", "."]).cwd(dir.path())).unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (pane, cx) = cx.add_window_view(|_, cx| DiffPane::new(model.clone(), cx));
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Unstaged(vec!["f.txt".into()])),
                "f.txt".into(),
                cx,
            );
        });
        let mut shown = false;
        for n in 0..50 {
            std::fs::write(&file, format!("a\nedit {n}\n")).unwrap();
            model.update(cx, |_, cx| cx.emit(RepositoryEvent::FilesEdited));
            cx.executor().tick();
            shown |= pane.read_with(cx, |pane, _| pane.patch.is_some());
        }
        assert!(shown);
        // And ends with the last edit.
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert!(pane.patch.as_ref().unwrap().contains("+edit 49"));
        });
    }

    #[gpui_kit::test]
    fn applies_chosen_lines_of_another_branchs_commit(cx: &mut TestAppContext) {
        use crate::ui::diff::DiffIntent;
        use gpui_kit::component::diff::{DiffLineRange, DiffSide};

        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            git.run(&git.command(args.iter().copied()).cwd(dir.path()))
                .unwrap()
                .stdout_lossy()
        };
        run(&["config", "user.name", "Ada"]);
        run(&["config", "user.email", "ada@example.com"]);
        run(&["config", "commit.gpgsign", "false"]);
        let file = dir.path().join("f.txt");
        std::fs::write(&file, "a\nb\nc\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "base"]);
        run(&["switch", "-qc", "feature"]);
        std::fs::write(&file, "a\nX\nb\nY\nc\n").unwrap();
        run(&["commit", "-qam", "add X and Y"]);
        let added = Oid::new(run(&["rev-parse", "HEAD"]).trim());
        run(&["switch", "-q", "main"]);
        std::fs::write(&file, "a\nb\nc\nd\n").unwrap();
        run(&["commit", "-qam", "add d"]);

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (pane, cx) = cx.add_window_view(|_, cx| DiffPane::new(model.clone(), cx));
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            pane.show(Some(DiffTarget::Commit(added)), "add X and Y".into(), cx);
        });
        cx.run_until_parked();
        pane.update_in(cx, |pane, window, cx| {
            let intent = DiffIntent {
                action: "apply".into(),
                path: "f.txt".into(),
                range: Some(DiffLineRange::new("f.txt", DiffSide::Modified, 4, 4)),
            };
            pane.act(&intent, window, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "a\nb\nY\nc\nd\n",
            "only Y comes over, onto main's own d"
        );
        assert_eq!(
            run(&["show", ":f.txt"]),
            "a\nb\nc\nd\n",
            "the index is untouched"
        );
    }

    #[gpui_kit::test]
    fn applies_part_of_a_stash(cx: &mut TestAppContext) {
        use crate::ui::diff::DiffIntent;
        use gpui_kit::component::diff::{DiffLineRange, DiffSide};

        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            git.run(&git.command(args.iter().copied()).cwd(dir.path()))
                .unwrap()
                .stdout_lossy()
        };
        run(&["config", "user.name", "Ada"]);
        run(&["config", "user.email", "ada@example.com"]);
        run(&["config", "commit.gpgsign", "false"]);
        let file = dir.path().join("f.txt");
        std::fs::write(&file, "a\nb\nc\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "base"]);
        std::fs::write(&file, "a\nX\nb\nY\nc\n").unwrap();
        run(&["stash", "push", "-q", "-m", "ideas"]);
        let stash = Oid::new(run(&["rev-parse", "stash@{0}"]).trim());

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (pane, cx) = cx.add_window_view(|_, cx| DiffPane::new(model.clone(), cx));
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            pane.show(Some(bonsai_git::stash_diff(&stash)), "ideas".into(), cx);
        });
        cx.run_until_parked();
        pane.update_in(cx, |pane, window, cx| {
            assert_eq!(pane.line_actions().len(), 2, "Apply Lines and Find");
            assert!(pane.hunk_action().is_some());
            let intent = DiffIntent {
                action: "apply".into(),
                path: "f.txt".into(),
                range: Some(DiffLineRange::new("f.txt", DiffSide::Modified, 2, 2)),
            };
            pane.act(&intent, window, cx);
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "a\nX\nb\nc\n");
        assert_eq!(
            run(&["stash", "list"]).lines().count(),
            1,
            "the stash stays"
        );
    }

    #[test]
    fn says_where_a_stash_came_from() {
        assert_eq!(
            stash_origin("On main: tidy up", Some("2 days ago")),
            "Stashed on main · 2 days ago"
        );
        assert_eq!(
            stash_origin("WIP on fix/age: 1a2b3c Fix", None),
            "Stashed on fix/age"
        );
        assert_eq!(
            stash_origin("WIP on (no branch): 1a2b3c Fix", Some("just now")),
            "Stashed on a detached HEAD · just now"
        );
        assert_eq!(
            stash_origin("renamed by hand", Some("yesterday")),
            "Stashed · yesterday"
        );
    }

    #[gpui_kit::test]
    fn a_stash_offers_apply_and_apply_and_drop(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            git.run(&git.command(args.iter().copied()).cwd(dir.path()))
                .unwrap()
                .stdout_lossy()
        };
        run(&["config", "user.name", "Ada"]);
        run(&["config", "user.email", "ada@example.com"]);
        run(&["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("f.txt"), "a\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "base"]);
        std::fs::write(dir.path().join("f.txt"), "b\n").unwrap();
        run(&["stash", "push", "-q", "-m", "ideas"]);
        let stash = Oid::new(run(&["rev-parse", "stash@{0}"]).trim());

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (pane, cx) = cx.add_window_view(|_, cx| DiffPane::new(model.clone(), cx));
        cx.run_until_parked();
        let applied = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _events = cx.update({
            let applied = applied.clone();
            |_, cx| {
                cx.subscribe(&pane, move |_, event: &DiffPaneEvent, _| {
                    if let DiffPaneEvent::ApplyStash { stash, drop } = event {
                        applied.borrow_mut().push((stash.oid.clone(), *drop));
                    }
                })
            }
        });

        // A commit's diff has no strip.
        let head = Oid::new(run(&["rev-parse", "HEAD"]).trim());
        pane.update(cx, |pane, cx| {
            pane.show(Some(DiffTarget::Commit(head.clone())), "base".into(), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("diff.stash.apply").is_none());

        pane.update(cx, |pane, cx| {
            pane.show(Some(bonsai_git::stash_diff(&stash)), "ideas".into(), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        for (selector, drop) in [("diff.stash.apply", false), ("diff.stash.pop", true)] {
            let bounds = cx.debug_bounds(selector).expect("the stash strip is drawn");
            cx.simulate_click(bounds.center(), gpui_kit::Modifiers::default());
            cx.run_until_parked();
            assert_eq!(applied.borrow().last(), Some(&(stash.clone(), drop)));
        }
        assert_eq!(applied.borrow().len(), 2);
        pane.read_with(cx, |pane, _| assert!(pane.stash_time.is_some()));

        // Moving to another diff forgets the stash's time at once, rather
        // than showing it under the next stash until that one loads.
        pane.update(cx, |pane, cx| {
            pane.show(Some(DiffTarget::Commit(head.clone())), "base".into(), cx);
            assert_eq!(pane.stash_time, None);
        });
    }

    #[gpui_kit::test]
    fn the_reflog_words_an_empty_pane_its_own_way(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), dir.path(), Some("main")).unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (pane, cx) = cx.add_window_view(|_, cx| DiffPane::new(model.clone(), cx));
        pane.update(cx, |pane, cx| {
            pane.show_with(None, SharedString::default(), Some(NOTHING_IN_REFLOG), cx);
            assert_eq!(pane.nothing, Some(NOTHING_IN_REFLOG));
            // Another view showing nothing brings the usual words back.
            pane.show(None, SharedString::default(), cx);
            assert_eq!(pane.nothing, None);
        });
    }

    #[gpui_kit::test]
    fn blames_a_file_and_asks_history_for_its_commit(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            git.run(&git.command(args.iter().copied()).cwd(dir.path()))
                .unwrap()
                .stdout_lossy()
        };
        run(&["config", "user.name", "Ada"]);
        run(&["config", "user.email", "ada@example.com"]);
        std::fs::write(dir.path().join("f.txt"), "one\ntwo\n").unwrap();
        run(&["add", "."]);
        run(&["-c", "commit.gpgsign=false", "commit", "-qm", "base"]);
        std::fs::write(dir.path().join("f.txt"), "one\ntwo\nthree\n").unwrap();
        let head = run(&["rev-parse", "HEAD"]).trim().to_owned();

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (pane, cx) = cx.add_window_view(|_, cx| DiffPane::new(model.clone(), cx));
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Unstaged(vec!["f.txt".into()])),
                "f.txt".into(),
                cx,
            );
            pane.open_blame("f.txt".into(), None, cx);
        });
        cx.run_until_parked();
        let view = pane.read_with(cx, |pane, _| pane.blame_view().cloned().unwrap());
        view.read_with(cx, |view, _| {
            assert_eq!(view.status(), &crate::blame_view::BlameStatus::Ready);
            assert_eq!(view.blame().lines.len(), 3);
            assert_eq!(view.blame().commit_of(0).unwrap().oid.as_str(), head);
            assert!(view.blame().commit_of(2).unwrap().is_uncommitted());
        });

        let shown = std::rc::Rc::new(std::cell::RefCell::new(None));
        let _events = cx.update({
            let shown = shown.clone();
            |_, cx| {
                cx.subscribe(&pane, move |_, event: &DiffPaneEvent, _| {
                    if let DiffPaneEvent::ShowInHistory(oid) = event {
                        *shown.borrow_mut() = Some(oid.clone());
                    }
                })
            }
        });
        view.update(cx, |_, cx| {
            cx.emit(BlameEvent::ShowCommit(Oid::new(head.clone())));
        });
        assert_eq!(
            shown.borrow().as_ref().map(Oid::as_str),
            Some(head.as_str())
        );

        // Close returns to the diff; a new target also leaves blame.
        view.update(cx, |_, cx| cx.emit(BlameEvent::Close));
        pane.read_with(cx, |pane, _| assert!(pane.blame_view().is_none()));
        pane.update(cx, |pane, cx| {
            pane.open_blame("f.txt".into(), Some(Oid::new(head)), cx);
        });
        pane.update(cx, |pane, cx| pane.show(None, SharedString::default(), cx));
        pane.read_with(cx, |pane, _| assert!(pane.blame_view().is_none()));
    }

    #[gpui_kit::test]
    fn previews_a_changed_image_and_stages_whole_hunks(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None).unwrap();
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let run = |args: &[&str]| {
            git.run(&git.command(args.iter().copied()).cwd(dir.path()))
                .unwrap()
                .stdout_lossy()
        };
        run(&["config", "user.name", "Ada"]);
        run(&["config", "user.email", "ada@example.com"]);
        let lines: String = (1..=20).map(|n| n.to_string() + "\n").collect();
        std::fs::write(dir.path().join("f.txt"), &lines).unwrap();
        std::fs::write(dir.path().join("logo.png"), [0x89_u8, b'P', 0, 1]).unwrap();
        run(&["add", "."]);
        run(&["-c", "commit.gpgsign=false", "commit", "-qm", "base"]);
        std::fs::write(dir.path().join("logo.png"), [0x89_u8, b'P', 0, 2, 3]).unwrap();
        let edited = lines
            .replacen("2\n", "two\n", 1)
            .replace("19\n", "nineteen\n");
        std::fs::write(dir.path().join("f.txt"), &edited).unwrap();

        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (pane, cx) = cx.add_window_view(|_, cx| DiffPane::new(model.clone(), cx));
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Unstaged(vec!["logo.png".into()])),
                "logo.png".into(),
                cx,
            );
        });
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            let preview = pane.preview().expect("a changed image is previewed");
            assert_eq!(preview.before.as_ref().unwrap().bytes, [0x89, b'P', 0, 1]);
            assert_eq!(preview.after.as_ref().unwrap().bytes, [0x89, b'P', 0, 2, 3]);
        });

        pane.update(cx, |pane, cx| {
            pane.show(
                Some(DiffTarget::Unstaged(vec!["f.txt".into()])),
                "f.txt".into(),
                cx,
            );
        });
        cx.run_until_parked();
        let hunk = pane.read_with(cx, |pane, _| {
            assert!(pane.preview().is_none());
            assert_eq!(pane.hunks().len(), 2);
            pane.hunks()[1].clone()
        });
        pane.update_in(cx, |pane, window, cx| {
            let intent = DiffIntent {
                action: "stage".into(),
                path: "f.txt".into(),
                range: Some(hunk),
            };
            pane.act(&intent, window, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            run(&["show", ":f.txt"]),
            lines.replace("19\n", "nineteen\n")
        );
    }

    #[test]
    fn says_where_a_commit_has_got_to() {
        use super::reach_text;
        use bonsai_git::CommitReach;
        let reach = |tag: Option<&str>, has_tags, local: &[&str], remote: &[&str]| CommitReach {
            first_tag: tag.map(str::to_owned),
            has_tags,
            branches: local.iter().map(|b| (*b).to_owned()).collect(),
            remote_branches: remote.iter().map(|b| (*b).to_owned()).collect(),
            merged_in: None,
        };
        assert_eq!(
            reach_text(&reach(Some("v1.2.0"), true, &["main"], &["origin/main"])),
            (Some(("Released in v1.2.0".into(), true)), "On main".into())
        );
        assert_eq!(
            reach_text(&reach(None, true, &["feature"], &["origin/fix"])),
            (
                Some(("Not released yet".into(), false)),
                "On feature, origin/fix".into()
            )
        );
        assert_eq!(
            reach_text(&reach(None, false, &[], &[])),
            (None, "On no branch".into())
        );
        assert_eq!(
            reach_text(&reach(None, false, &["a", "b", "c", "main", "e"], &[])).1,
            "On main, a, b and 2 more"
        );
    }
}
