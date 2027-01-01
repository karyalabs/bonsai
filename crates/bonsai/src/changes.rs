//! The Changes view: conflicted, staged, unstaged and untracked files, with
//! staging, discarding and ignoring (CONTEXT.md: Change).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
};

use bonsai_git::{
    Change, ChangeKind, DiffTarget, EntryStatus, IgnoreRule, InProgress, LineCount, LineCounts,
    LineEndings, NestedRepository, OperationAction, Side, Snapshot, sensitive_name,
};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, ElementId, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, Task, WeakEntity, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    composer::CommitComposer,
    confirm::{self, Confirm},
    file_icon::file_icon,
    repository::{RepositoryEvent, RepositoryModel, UndoHints},
    ui::{
        button::{Button, ButtonSize, ButtonVariant, style_button},
        context_menu::context_menu,
        dialog::{DialogHandle, dialog},
        input::{Input, InputEvent, InputState},
        menu::{Menu, MenuItem, MenuState},
        theme::UiTheme,
        toggle_group::{ToggleGroup, ToggleGroupItem},
        tooltip::text_tooltip,
        tree::{Tree, TreeEvent, TreeNode, TreeRow, TreeRowKind, TreeState},
        virtual_list::{
            ListItem, ListRow, ListSelectionMode, VirtualList, VirtualListEvent, VirtualListState,
        },
    },
};

/// The groups of the Changes list, in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    Conflicted,
    Staged,
    Unstaged,
    Untracked,
}

impl Group {
    const ORDER: [Self; 4] = [
        Self::Conflicted,
        Self::Staged,
        Self::Unstaged,
        Self::Untracked,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Conflicted => "Conflicts",
            Self::Staged => "Staged",
            Self::Unstaged => "Unstaged",
            Self::Untracked => "Untracked",
        }
    }

    /// The heading's plain-words line on what the group means for the next
    /// commit.
    fn hint(self) -> &'static str {
        match self {
            Self::Conflicted => "resolve before committing",
            Self::Staged => "in the next commit",
            Self::Unstaged => "not in the next commit yet",
            Self::Untracked => "new files Git isn't tracking yet",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Conflicted => "conflicted",
            Self::Staged => "staged",
            Self::Unstaged => "unstaged",
            Self::Untracked => "untracked",
        }
    }
}

/// Whether a change not yet staged looks like a secrets file, by the names the
/// purge scanner looks for. Staged rows are left alone: that choice is made.
/// `.key` and `.pem` aren't warned about here, though the scanner looks for
/// them: `.key` is also a Keynote deck, and a `.pem` is often a public
/// certificate, so a warning on every such row would mostly be wrong.
fn looks_secret(group: Group, path: &Path) -> bool {
    let often_not_secret = path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("key") || extension.eq_ignore_ascii_case("pem")
    });
    matches!(group, Group::Unstaged | Group::Untracked)
        && !often_not_secret
        && sensitive_name(path.as_os_str().as_encoded_bytes())
}

/// What the shield on a secrets row says. A tracked file can't be ignored
/// away, so for one it points at Purge from History in the row's menu.
fn secret_tip(group: Group) -> &'static str {
    if group == Group::Untracked {
        "Looks like a secrets file. Ignore it rather than commit it."
    } else {
        "Looks like a secrets file that Git already tracks. Purge it from history if it was ever pushed: right-click it and choose Purge from History."
    }
}

/// One row: a group heading or a change within a group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeRow {
    pub id: SharedString,
    pub group: Group,
    /// `None` for a heading.
    pub change: Option<Change>,
    /// Changes in the group, for headings.
    pub count: usize,
}

impl ChangeRow {
    /// The status letter for this row's side of the change.
    #[must_use]
    pub fn status(&self) -> Option<char> {
        let change = self.change.as_ref()?;
        Some(match (self.group, change.kind) {
            (Group::Conflicted, _) => 'U',
            (Group::Untracked, _) => '?',
            (Group::Staged, ChangeKind::Tracked { index: Some(s), .. })
            | (
                Group::Unstaged,
                ChangeKind::Tracked {
                    work_tree: Some(s), ..
                },
            ) => letter(s),
            _ => ' ',
        })
    }
}

fn letter(status: EntryStatus) -> char {
    match status {
        EntryStatus::Modified => 'M',
        EntryStatus::TypeChanged => 'T',
        EntryStatus::Added => 'A',
        EntryStatus::Deleted => 'D',
        EntryStatus::Renamed => 'R',
        EntryStatus::Copied => 'C',
    }
}

/// Groups `changes` into heading and change rows. A file with both staged and
/// unstaged changes appears in both groups; empty groups are left out.
#[must_use]
pub fn group_rows(changes: &[Change]) -> Vec<ChangeRow> {
    let mut rows = Vec::with_capacity(changes.len() + 4);
    for group in Group::ORDER {
        let members: Vec<&Change> = changes
            .iter()
            .filter(|change| match (group, change.kind) {
                (Group::Conflicted, ChangeKind::Conflicted(_))
                | (Group::Untracked, ChangeKind::Untracked) => true,
                (Group::Staged, _) => change.is_staged(),
                (Group::Unstaged, _) => change.is_unstaged(),
                _ => false,
            })
            .collect();
        if members.is_empty() {
            continue;
        }
        rows.push(ChangeRow {
            id: format!("{}:", group.key()).into(),
            group,
            change: None,
            count: members.len(),
        });
        for change in members {
            rows.push(ChangeRow {
                id: format!("{}:{}", group.key(), change.path.to_string_lossy()).into(),
                group,
                change: Some(change.clone()),
                count: 0,
            });
        }
    }
    rows
}

/// The Changes tree: a folder per group, then the folders of each path.
/// Leaves keep their row's id; a folder is `group:dir/`, so a folder id is a
/// prefix of every row under it.
#[must_use]
pub fn tree_nodes(rows: &[ChangeRow]) -> Vec<TreeNode> {
    #[derive(Default)]
    struct Dir<'a> {
        dirs: BTreeMap<&'a str, Dir<'a>>,
        files: Vec<(&'a str, &'a ChangeRow)>,
    }
    fn nodes(prefix: &str, dir: Dir<'_>) -> Vec<TreeNode> {
        let mut out: Vec<TreeNode> = dir
            .dirs
            .into_iter()
            .map(|(name, child)| {
                let id = format!("{prefix}{name}/");
                let children = nodes(&id, child);
                TreeNode::folder(id, name.to_owned(), children)
            })
            .collect();
        out.extend(
            dir.files
                .into_iter()
                .map(|(name, row)| TreeNode::leaf(row.id.clone(), name.to_owned())),
        );
        out
    }
    let mut groups = Vec::new();
    for heading in rows.iter().filter(|row| row.change.is_none()) {
        let mut root = Dir::default();
        let paths: Vec<(String, &ChangeRow)> = rows
            .iter()
            .filter(|row| row.group == heading.group)
            .filter_map(|row| {
                let path = row.change.as_ref()?.path.to_string_lossy().into_owned();
                Some((path, row))
            })
            .collect();
        for (path, row) in &paths {
            let mut parts: Vec<&str> = path.split('/').collect();
            let name = parts.pop().unwrap_or_default();
            let mut dir = &mut root;
            for part in parts {
                dir = dir.dirs.entry(part).or_default();
            }
            dir.files.push((name, row));
        }
        let children = nodes(&heading.id, root);
        groups.push(TreeNode::folder(
            heading.id.clone(),
            format!("{} ({})", heading.group.title(), heading.count),
            children,
        ));
    }
    groups
}

/// Whether the row with `row_id` is `selected_id` or sits in that folder.
/// Whether `row_id`, or a folder or group that holds it, is in `selected`:
fn is_covered(selected: &HashSet<SharedString>, row_id: &str) -> bool {
    selected.contains(row_id)
        || row_id
            .char_indices()
            .filter(|(_, c)| *c == '/' || *c == ':')
            .any(|(i, _)| selected.contains(&row_id[..=i]))
}

/// Every folder id in `nodes`.
fn folder_ids(nodes: &[TreeNode], out: &mut Vec<SharedString>) {
    for node in nodes {
        if let crate::ui::tree::TreeChildren::Loaded(children) = &node.children {
            out.push(node.id.clone());
            folder_ids(children, out);
        }
    }
}

/// What a selection of rows can do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Targets {
    /// Paths in the Staged group.
    pub staged: Vec<PathBuf>,
    /// Paths with unstaged changes to tracked files.
    pub unstaged: Vec<PathBuf>,
    pub untracked: Vec<PathBuf>,
    pub conflicted: Vec<PathBuf>,
}

impl Targets {
    #[must_use]
    pub fn from_rows<'a>(rows: impl IntoIterator<Item = &'a ChangeRow>) -> Self {
        let mut targets = Self::default();
        // Each list once per path, without scanning the list per row, which
        // took a second for a selection of 10,000 changes.
        let mut seen: HashSet<(Group, &Path)> = HashSet::new();
        for row in rows {
            let Some(change) = &row.change else { continue };
            if !seen.insert((row.group, change.path.as_path())) {
                continue;
            }
            let list = match row.group {
                Group::Staged => &mut targets.staged,
                Group::Unstaged => &mut targets.unstaged,
                Group::Untracked => &mut targets.untracked,
                Group::Conflicted => &mut targets.conflicted,
            };
            list.push(change.path.clone());
        }
        targets
    }

    /// Paths that staging would add to the index.
    #[must_use]
    pub fn stageable(&self) -> Vec<PathBuf> {
        let mut paths = self.unstaged.clone();
        paths.extend(self.untracked.iter().cloned());
        paths.extend(self.conflicted.iter().cloned());
        paths
    }

    /// Whether anything can be discarded (unstaged or untracked).
    #[must_use]
    pub fn discardable(&self) -> usize {
        self.unstaged.len() + self.untracked.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.staged.is_empty()
            && self.unstaged.is_empty()
            && self.untracked.is_empty()
            && self.conflicted.is_empty()
    }

    /// The one selected path, when exactly one file is selected.
    fn single(&self) -> Option<&Path> {
        let mut all = self
            .staged
            .iter()
            .chain(&self.unstaged)
            .chain(&self.untracked)
            .chain(&self.conflicted);
        let first = all.next()?;
        all.all(|p| p == first).then_some(first.as_path())
    }
}

/// What the Changes view tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangesEvent {
    /// The active row changed: show this diff, titled by its path.
    Focused(Option<DiffTarget>, SharedString),
    /// Purge from History was chosen for this path.
    Purge(PathBuf),
    /// Stash was chosen for these paths.
    Stash(Vec<PathBuf>),
    /// The active row is this conflicted file: show the resolver.
    Conflict(PathBuf, bonsai_git::ConflictKind),
    /// Why It Conflicts was chosen: show this search in History.
    SearchHistory(String),
    /// Steps… was chosen on a paused rebase: change what it does next.
    EditRemainingSteps(Entity<RepositoryModel>),
    /// The operation by this name may leave a line to add to its notice.
    NoteAfter(crate::conflict_view::NoteAfter),
}

impl ChangeRow {
    /// The diff that shows this row's side of the change.
    #[must_use]
    pub fn diff_target(&self) -> Option<DiffTarget> {
        let path = self.change.as_ref()?.path.clone();
        Some(match self.group {
            Group::Staged => DiffTarget::Staged(vec![path]),
            Group::Unstaged | Group::Conflicted => DiffTarget::Unstaged(vec![path]),
            Group::Untracked => DiffTarget::Untracked(path),
        })
    }
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "independent facts about a paused operation"
)]
pub struct ChangesView {
    model: Entity<RepositoryModel>,
    /// Shared with each frame's row builder, which would otherwise copy
    /// every row (10,000 of them in a large work tree) on every render.
    rows: Rc<Vec<ChangeRow>>,
    /// Each row's position in `rows`, by id, for the tree's rows.
    row_index: Rc<HashMap<SharedString, usize>>,
    list: VirtualListState,
    tree: TreeState,
    /// Shows folders (gpuicn Tree) instead of a flat list per group.
    tree_mode: bool,
    /// Folders the person closed; every other folder opens.
    collapsed: HashSet<SharedString>,
    menu: Entity<MenuState>,
    /// Lists the files whose changes Git skips, to track them again.
    skipped_menu: Entity<MenuState>,
    discard: DialogHandle,
    /// What the open Discard dialog will throw away.
    pending_discard: Targets,
    /// Built on first render, which has the window its inputs need.
    composer: Option<Entity<CommitComposer>>,
    /// Handed to the commit box, which offers open issues to close.
    hosted: Option<crate::hosted::HostedEnv>,
    /// Lines added and removed per file, read after each snapshot.
    counts: Rc<LineCounts>,
    counts_task: Option<Task<()>>,
    counting: bool,
    /// A file was edited while lines were being counted.
    count_again: bool,
    /// The filter field, built on first render.
    filter: Option<(Entity<InputState>, Subscription)>,
    /// Shows only paths containing this text (case-insensitive).
    filter_text: String,
    /// Whether a rebase stopped at an `edit` step, checked once per
    /// snapshot rather than on every frame.
    stopped_to_edit: bool,
    /// A paused rebase has commits left whose steps can be changed.
    has_plan: bool,
    /// A rebase stopped because the command it runs after each commit
    /// failed, and whether it set uncommitted changes aside to do so.
    stopped_on_command: Option<bool>,
    /// A rebase that keeps merges stopped while making one again.
    stopped_at_merge: bool,
    /// Repositories inside this one, which staging leaves out; read after
    /// each snapshot.
    nested: Rc<Vec<NestedRepository>>,
    nested_task: Option<Task<()>>,
    _events: Subscription,
}

/// More changes than this skip line counts, which would cost a second
/// full diff of the work tree.
const MAX_COUNTED_CHANGES: usize = 5_000;

/// What a row's or heading's hover button does.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RowAction {
    Stage(Vec<PathBuf>),
    Unstage(Vec<PathBuf>),
    Discard(Targets),
    StageGroup(Group),
    UnstageAll,
    DiscardGroup(Group),
}

fn nested_at<'a>(nested: &'a [NestedRepository], path: &Path) -> Option<&'a NestedRepository> {
    let text = path.as_os_str().to_string_lossy();
    let path = Path::new(text.trim_end_matches('/'));
    nested.iter().find(|nested| nested.path == path)
}

/// Whether a repository inside this one can be recorded as a submodule:
/// one with a commit and a remote others can reach.
fn can_be_submodule(nested: &NestedRepository) -> bool {
    nested.present && !nested.unborn && nested.url.is_some()
}

/// What the Changes banner says about a repository inside this one, and
/// how many more there are.
fn nested_detail(nested: &NestedRepository, more: usize) -> String {
    let path = nested.path.display();
    let mut detail = if nested.staged {
        format!(
            "{path} is a repository of its own, staged as just its current commit: anyone who clones gets an empty folder."
        )
    } else {
        format!("{path} is a repository of its own, so staging leaves it out.")
    };
    let next = if !nested.present {
        " Its folder has no repository in it any more: unstage it.".to_owned()
    } else if nested.unborn {
        " It has no commits yet, so it can't be a submodule.".to_owned()
    } else if let Some(url) = &nested.url {
        let mut next = format!(" Add it as a submodule to record where it comes from: {url}.");
        if nested.unpushed {
            next.push_str(" Push its current commit first, or others can't fetch it.");
        }
        next
    } else if nested.staged {
        " It has no remote others can reach: unstage it, then add it to .gitignore, or push it somewhere and add it as a submodule.".to_owned()
    } else {
        " It has no remote others can reach: add it to .gitignore, or push it somewhere and add it as a submodule.".to_owned()
    };
    detail.push_str(&next);
    match more {
        0 => {}
        1 => detail.push_str(" 1 more repository is inside this one."),
        n => detail = format!("{detail} {n} more repositories are inside this one."),
    }
    detail
}

/// The line counts for a row's side of its change.
fn row_count(counts: &LineCounts, row: &ChangeRow) -> Option<LineCount> {
    let path = &row.change.as_ref()?.path;
    match row.group {
        Group::Staged => counts.staged.get(path).copied(),
        Group::Unstaged | Group::Conflicted => counts.unstaged.get(path).copied(),
        Group::Untracked => None,
    }
}

impl EventEmitter<ChangesEvent> for ChangesView {}

impl ChangesView {
    /// The row the list's focus is on, if it is a change.
    #[must_use]
    pub fn focused_row(&self) -> Option<&ChangeRow> {
        let focused = if self.tree_mode {
            // Before any click the tree has a selection but no focus.
            self.tree
                .focused()
                .or_else(|| self.tree.selected().into_iter().next())?
        } else {
            match self.list.focused()? {
                ElementId::Name(name) => name,
                _ => return None,
            }
        };
        self.rows
            .iter()
            .find(|row| row.id == focused)
            .filter(|row| row.change.is_some())
    }

    #[must_use]
    pub fn tree(&self) -> &TreeState {
        &self.tree
    }

    #[must_use]
    pub fn tree_mode(&self) -> bool {
        self.tree_mode
    }

    /// Switches between the flat list and the folder tree, keeping what is
    /// selected, and remembers the choice in Settings.
    pub fn set_tree_mode(&mut self, tree_mode: bool, cx: &mut Context<Self>) {
        if self.tree_mode == tree_mode {
            return;
        }
        let selected: Vec<SharedString> = self.selected_rows().map(|row| row.id.clone()).collect();
        self.tree_mode = tree_mode;
        if tree_mode {
            self.tree.set_selected(selected);
        } else {
            self.list
                .set_selected(selected.into_iter().map(ElementId::Name));
        }
        let _ = crate::settings::update(cx, |s| s.changes_tree = tree_mode);
        self.rebuild_menu(cx);
        self.emit_focus(cx);
        cx.notify();
    }

    /// Shows the focused change in the diff pane again, such as after the
    /// History view had it.
    pub fn refocus(&mut self, cx: &mut Context<Self>) {
        self.emit_focus(cx);
    }

    fn emit_focus(&mut self, cx: &mut Context<Self>) {
        if let Some((path, kind)) = self.focused_row().and_then(|row| {
            let change = row.change.as_ref()?;
            match (row.group, change.kind) {
                (Group::Conflicted, ChangeKind::Conflicted(kind)) => {
                    Some((change.path.clone(), kind))
                }
                _ => None,
            }
        }) {
            cx.emit(ChangesEvent::Conflict(path, kind));
            return;
        }
        let (target, title) = self
            .focused_row()
            .map_or((None, SharedString::default()), |row| {
                let path = row
                    .change
                    .as_ref()
                    .map_or_default(|c| c.path.to_string_lossy().into_owned());
                (
                    row.diff_target(),
                    format!("{path} · {}", row.group.title()).into(),
                )
            });
        cx.emit(ChangesEvent::Focused(target, title));
    }

    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let list = VirtualListState::new(Vec::new()).expect("an empty list has no duplicates");
        list.set_selection_mode(ListSelectionMode::Multiple);
        let tree = TreeState::new(Vec::new(), []).expect("an empty tree has no duplicates");
        tree.set_selection_mode(ListSelectionMode::Multiple);
        let tree_mode = crate::settings::get(cx).changes_tree;
        let menu = cx.new(|cx| MenuState::new(Vec::new(), cx));
        let skipped_menu = cx.new(|cx| MenuState::new(Vec::new(), cx));
        let events = cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
            if matches!(event, RepositoryEvent::SnapshotChanged) {
                this.read_stopped_to_edit(cx);
                this.load_nested(cx);
                this.sync(cx);
            } else if matches!(event, RepositoryEvent::FilesEdited) {
                this.recount(cx);
            }
        });
        let mut this = Self {
            model,
            rows: Rc::default(),
            row_index: Rc::default(),
            list,
            tree,
            tree_mode,
            collapsed: HashSet::new(),
            menu,
            skipped_menu,
            discard: DialogHandle::new(false),
            pending_discard: Targets::default(),
            composer: None,
            hosted: None,
            counts: Rc::default(),
            counts_task: None,
            counting: false,
            count_again: false,
            filter: None,
            filter_text: String::new(),
            stopped_to_edit: false,
            has_plan: false,
            stopped_on_command: None,
            stopped_at_merge: false,
            nested: Rc::default(),
            nested_task: None,
            _events: events,
        };
        this.read_stopped_to_edit(cx);
        this.load_nested(cx);
        this.sync(cx);
        this
    }

    fn read_stopped_to_edit(&mut self, cx: &gpui_kit::App) {
        let model = self.model.read(cx);
        self.stopped_to_edit = model
            .snapshot()
            .is_some_and(|s| s.operation == Some(InProgress::Rebase))
            && model.repository().rebase_stopped_to_edit();
        let rebasing = model
            .snapshot()
            .is_some_and(|s| s.operation == Some(InProgress::Rebase));
        let repository = model.repository();
        self.stopped_on_command = (rebasing && repository.rebase_stopped_on_command()).then(|| {
            repository
                .git_dir()
                .join("rebase-merge")
                .join("autostash")
                .exists()
        });
        self.stopped_at_merge = rebasing && repository.rebase_stopped_at_merge();
        self.has_plan = rebasing && repository.rebase_has_plan();
    }

    /// Commits with the composer's message, as Cmd+Enter does.
    pub fn commit(&mut self, cx: &mut Context<Self>) {
        if let Some(composer) = &self.composer {
            composer.update(cx, CommitComposer::commit);
        }
    }

    /// Commits, then pushes, as Shift+Cmd+Enter does.
    pub fn commit_and_push(&mut self, cx: &mut Context<Self>) {
        if let Some(composer) = &self.composer {
            composer.update(cx, CommitComposer::commit_and_push);
        }
    }

    /// Shows where Absorb would put the staged changes.
    pub fn plan_absorb(&mut self, cx: &mut Context<Self>) {
        if let Some(composer) = &self.composer {
            composer.update(cx, CommitComposer::plan_absorb);
        }
    }

    #[must_use]
    pub fn rows(&self) -> &[ChangeRow] {
        &self.rows
    }

    #[must_use]
    pub fn list(&self) -> &VirtualListState {
        &self.list
    }

    /// Puts the keyboard in the filter box, its text selected. Returns
    /// whether there is one: not without changes to filter.
    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self
            .model
            .read(cx)
            .snapshot()
            .is_none_or(|s| s.changes.is_empty())
        {
            return false;
        }
        let input = self.ensure_filter(window, cx);
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        true
    }

    /// Whether a filter narrows what's listed.
    #[must_use]
    pub fn is_filtered(&self) -> bool {
        !self.filter_text.trim().is_empty()
    }

    /// Lists every change again.
    pub fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter_text.is_empty() {
            return;
        }
        if let Some((input, _)) = &self.filter {
            let input = input.clone();
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.set_filter("", cx);
    }

    fn ensure_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some((input, _)) = &self.filter {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter changed files"));
        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let text = input.read(cx).value().to_string();
                this.set_filter(&text, cx);
            }
        });
        self.filter = Some((input.clone(), subscription));
        input
    }

    /// Line counts for this row's side of the change.
    #[must_use]
    pub fn line_count(&self, row: &ChangeRow) -> Option<LineCount> {
        row_count(&self.counts, row)
    }

    /// Shows only the paths that contain `text`.
    pub fn set_filter(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.filter_text != text {
            text.clone_into(&mut self.filter_text);
            self.sync(cx);
        }
    }

    /// Finds repositories inside this one among the untracked and newly
    /// staged changes, in the background since it reads their settings.
    fn load_nested(&mut self, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let Some(snapshot) = model.snapshot() else {
            return;
        };
        let candidates: Vec<Change> = snapshot
            .changes
            .iter()
            .filter(|c| {
                c.kind == ChangeKind::Untracked
                    && c.path.as_os_str().to_string_lossy().ends_with('/')
                    || c.submodule
            })
            .cloned()
            .collect();
        if candidates.is_empty() {
            // An earlier read still running mustn't bring them back.
            self.nested_task = None;
            if !self.nested.is_empty() {
                self.nested = Rc::default();
                self.rebuild_menu(cx);
                cx.notify();
            }
            return;
        }
        let repository = model.repository().clone();
        let task = cx.background_spawn(async move { repository.nested_repositories(&candidates) });
        self.nested_task = Some(cx.spawn(async move |this, cx| {
            let nested = task.await;
            let _ = this.update(cx, |this, cx| {
                this.nested = Rc::new(nested);
                this.rebuild_menu(cx);
                cx.notify();
            });
        }));
    }

    /// The repository inside this one at `path`, if it is one.
    #[must_use]
    pub fn nested_at(&self, path: &Path) -> Option<&NestedRepository> {
        nested_at(&self.nested, path)
    }

    /// Records a repository inside this one as a submodule, where it is.
    pub fn add_nested_as_submodule(&mut self, nested: NestedRepository, cx: &mut Context<Self>) {
        let Some(url) = nested.url.clone() else {
            return;
        };
        let name = format!("Add {} as a submodule", nested.path.display());
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.add_nested_as_submodule(&nested.path, &url),
                cx,
            );
        });
    }

    fn render_nested(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let first = self.nested.first()?.clone();
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let more = self.nested.len() - 1;
        let detail = nested_detail(&first, more);
        let mut buttons = div().flex().gap(px(4.)).flex_none();
        if first.staged {
            let unstage = first.path.clone();
            buttons = buttons.child(
                Button::new("changes.nested.unstage")
                    .variant(ButtonVariant::Outline)
                    .label("Unstage")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.unstage(vec![unstage.clone()], cx);
                    })),
            );
        } else {
            let ignore = first.path.clone();
            buttons = buttons.child(
                Button::new("changes.nested.ignore")
                    .variant(ButtonVariant::Outline)
                    .label("Add to .gitignore")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ignore(IgnoreRule::Path(ignore.clone()), cx);
                    })),
            );
        }
        if can_be_submodule(&first) {
            let nested = first.clone();
            buttons = buttons.child(
                Button::new("changes.nested.submodule")
                    .label("Add as Submodule")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.add_nested_as_submodule(nested.clone(), cx);
                    })),
            );
        }
        Some(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(12.))
                .py(px(8.))
                .bg(c.muted)
                .border_b_1()
                .border_color(c.border)
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .flex_1()
                        .min_w_0()
                        .child(
                            lucide(LucideIcon::FolderGit2)
                                .size(px(15.))
                                .flex_shrink_0()
                                .mt(px(2.))
                                .text_color(if first.staged {
                                    c.warning
                                } else {
                                    c.muted_foreground
                                }),
                        )
                        .child(div().flex_1().min_w_0().text_sm().child(detail)),
                )
                .child(buttons),
        )
    }

    /// Counts again after an edit, once any count that's going is done: a
    /// file that keeps changing mustn't hold every count back.
    fn recount(&mut self, cx: &mut Context<Self>) {
        if self.counting {
            self.count_again = true;
        } else {
            self.load_counts(cx);
        }
    }

    fn load_counts(&mut self, cx: &mut Context<Self>) {
        self.counting = false;
        self.count_again = false;
        let model = self.model.read(cx);
        let Some(snapshot) = model.snapshot() else {
            return;
        };
        let tracked = snapshot
            .changes
            .iter()
            .filter(|c| !matches!(c.kind, ChangeKind::Untracked))
            .count();
        if tracked == 0 || snapshot.changes.len() > MAX_COUNTED_CHANGES {
            self.counts = Rc::default();
            return;
        }
        let repository = model.repository().clone();
        self.counting = true;
        let algorithm = crate::settings::get(cx).diff_algorithm;
        let task = cx.background_spawn(async move { repository.line_counts(algorithm) });
        self.counts_task = Some(cx.spawn(async move |this, cx| {
            let counts = task.await;
            let _ = this.update(cx, |this, cx| {
                this.counting = false;
                if let Ok(counts) = counts {
                    this.counts = Rc::new(counts);
                    cx.notify();
                }
                if this.count_again {
                    this.load_counts(cx);
                }
            });
        }));
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        self.rebuild_skipped_menu(cx);
        let filter = self.filter_text.trim().to_lowercase();
        let rows = self
            .model
            .read(cx)
            .snapshot()
            .map_or_default(|snapshot: &Snapshot| {
                if filter.is_empty() {
                    group_rows(&snapshot.changes)
                } else {
                    let matching: Vec<Change> = snapshot
                        .changes
                        .iter()
                        .filter(|c| c.path.to_string_lossy().to_lowercase().contains(&filter))
                        .cloned()
                        .collect();
                    group_rows(&matching)
                }
            });
        let items = rows
            .iter()
            .map(|row| {
                let label = match &row.change {
                    None => format!("{} ({})", row.group.title(), row.count),
                    Some(change) => {
                        format!("{} {}", change.path.to_string_lossy(), row.group.title())
                    }
                };
                ListItem::new(ElementId::Name(row.id.clone()), label).disabled(row.change.is_none())
            })
            .collect();
        // IDs are unique by construction: group key plus path.
        let _ = self.list.replace_items(items);
        let nodes = tree_nodes(&rows);
        let mut folders = Vec::new();
        folder_ids(&nodes, &mut folders);
        // Folder ids end in '/' or ':', which no path does, so they are unique.
        let _ = self.tree.replace_nodes(nodes);
        self.tree.expand_folders(
            folders
                .into_iter()
                .filter(|folder| !self.collapsed.contains(folder)),
        );
        // Nothing focused yet: show the first change, so the diff pane
        // never sits empty while there is something to look at.
        if let Some(first) = rows.iter().find(|row| row.change.is_some()) {
            if self.tree_mode {
                if self.tree.focused().is_none() && self.tree.selected().is_empty() {
                    self.tree.set_selected([first.id.clone()]);
                }
            } else if self.list.focused().is_none() {
                self.list.select(
                    &ElementId::Name(first.id.clone()),
                    crate::ui::virtual_list::ListSelectionGesture::Replace,
                );
            }
        }
        self.row_index = Rc::new(
            rows.iter()
                .enumerate()
                .map(|(i, row)| (row.id.clone(), i))
                .collect(),
        );
        self.rows = Rc::new(rows);
        self.load_counts(cx);
        self.rebuild_menu(cx);
        self.emit_focus(cx);
        cx.notify();
    }

    /// The selected change rows.
    #[must_use]
    pub fn selection(&self) -> Targets {
        Targets::from_rows(self.selected_rows())
    }

    /// Ids of the selected change rows, for rendering.
    fn selected_ids(&self) -> Rc<std::collections::HashSet<SharedString>> {
        Rc::new(self.selected_rows().map(|row| row.id.clone()).collect())
    }

    /// The selected change rows; in the tree, a selected folder stands for
    /// every change under it.
    fn selected_rows(&self) -> impl Iterator<Item = &ChangeRow> {
        // The list holds no folders, so each row asks it about itself rather
        // than reading and sorting the whole selection. The tree's selection
        // goes in a set, so selecting all 10,000 changes isn't 10,000 ×
        // 10,000 comparisons: each row looks up itself and its folders.
        let tree: Option<HashSet<SharedString>> = self
            .tree_mode
            .then(|| self.tree.selected().into_iter().collect());
        self.rows.iter().filter(move |row| {
            row.change.is_some()
                && match &tree {
                    Some(selected) => is_covered(selected, &row.id),
                    None => self.list.is_selected(&ElementId::Name(row.id.clone())),
                }
        })
    }

    /// Stages the selection, or unstages it when everything selected is
    /// already staged.
    pub fn toggle_selection(&mut self, cx: &mut Context<Self>) {
        let targets = self.selection();
        let stageable = targets.stageable();
        if !stageable.is_empty() {
            self.stage(stageable, cx);
        } else if !targets.staged.is_empty() {
            self.unstage(targets.staged, cx);
        }
    }

    pub fn stage(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let name = describe("Stage", &paths);
        self.model.update(cx, |model, cx| {
            model.run(name, move |repository| repository.stage(&paths), cx);
        });
    }

    pub fn unstage(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let name = describe("Unstage", &paths);
        self.model.update(cx, |model, cx| {
            model.run(name, move |repository| repository.unstage(&paths), cx);
        });
    }

    pub fn stage_all(&mut self, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.run("Stage all", bonsai_git::Repository::stage_all, cx);
        });
    }

    /// Stages every unstaged and untracked change listed, as the groups'
    /// own Stage All do: never a conflict. Returns whether there were any.
    pub fn stage_listed(&mut self, cx: &mut Context<Self>) -> bool {
        let mut paths = self.group_paths(Group::Unstaged);
        paths.extend(self.group_paths(Group::Untracked));
        let any = !paths.is_empty();
        if any {
            self.stage(paths, cx);
        }
        any
    }

    /// Asks before discarding every unstaged and untracked change listed.
    /// Returns whether there were any.
    pub fn ask_discard_listed(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let targets = Targets::from_rows(
            self.rows
                .iter()
                .filter(|r| matches!(r.group, Group::Unstaged | Group::Untracked)),
        );
        let any = targets.discardable() > 0;
        self.ask_discard_targets(targets, window, cx);
        any
    }

    pub fn unstage_all(&mut self, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.run("Unstage all", bonsai_git::Repository::unstage_all, cx);
        });
    }

    /// Stores files matching `pattern` with Git LFS from now on.
    pub fn store_with_lfs(&mut self, pattern: String, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.run(
                format!("Store {pattern} with Git LFS"),
                move |repository| {
                    let before: std::collections::HashSet<_> =
                        repository.lfs_not_stored()?.into_iter().collect();
                    repository.lfs_track(&pattern)?;
                    // Files the new pattern covers that were committed
                    // before now would otherwise show as changed; stage
                    // them as pointers too.
                    let covered: Vec<_> = repository
                        .lfs_not_stored()?
                        .into_iter()
                        .filter(|path| !before.contains(path))
                        .collect();
                    repository.lfs_store_committed(&covered)
                },
                cx,
            );
        });
    }

    /// Discards without asking; the UI asks first through [`Self::ask_discard`].
    /// Puts the conflict back in files marked resolved. Their resolution
    /// is saved first, so undo brings its text back (to mark resolved).
    pub fn resolve_again(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let name = describe("Resolve again", &paths);
        self.model.update(cx, |model, cx| {
            model.run_with(
                name,
                UndoHints {
                    backup: paths.clone(),
                    ..UndoHints::default()
                },
                move |repository| repository.resolve_again(&paths),
                cx,
            );
        });
    }

    pub fn discard(&mut self, targets: Targets, cx: &mut Context<Self>) {
        if targets.discardable() == 0 {
            return;
        }
        let Targets {
            unstaged,
            untracked,
            ..
        } = targets;
        let paths = [unstaged.clone(), untracked.clone()].concat();
        let name = describe("Discard", &paths);
        self.model.update(cx, |model, cx| {
            model.run_with(
                name,
                UndoHints {
                    backup: paths,
                    ..UndoHints::default()
                },
                move |repository| repository.discard_all(&unstaged, &untracked),
                cx,
            );
        });
    }

    #[cfg(test)]
    pub(crate) fn is_asking_to_discard(&self) -> bool {
        self.discard.is_open()
    }

    fn ask_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let targets = self.selection();
        self.ask_discard_targets(targets, window, cx);
    }

    /// Asks before discarding `targets`.
    pub fn ask_discard_targets(
        &mut self,
        targets: Targets,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if targets.discardable() == 0 {
            return;
        }
        self.pending_discard = targets;
        self.discard.open(window, cx);
        cx.notify();
    }

    /// Makes Git skip, or stop skipping, the changes to tracked `paths`
    /// (CONTEXT.md: Skipped file).
    pub fn set_skipped(&mut self, paths: Vec<PathBuf>, skip: bool, cx: &mut Context<Self>) {
        let name = describe(
            if skip {
                "Skip changes to"
            } else {
                "Track changes to"
            },
            &paths,
        );
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.set_skipped(&paths, skip),
                cx,
            );
        });
    }

    /// Sets or clears the executable bit of files: `staged` ones in the
    /// index too, so the staged version matches, `rest` on disk only.
    fn set_executable(
        &mut self,
        staged: Vec<PathBuf>,
        rest: Vec<PathBuf>,
        executable: bool,
        cx: &mut Context<Self>,
    ) {
        let all = [staged.as_slice(), rest.as_slice()].concat();
        let name = describe(
            if executable {
                "Make executable:"
            } else {
                "Make not executable:"
            },
            &all,
        );
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| {
                    if !staged.is_empty() {
                        repository.set_executable(&staged, executable, true)?;
                    }
                    if !rest.is_empty() {
                        repository.set_executable(&rest, executable, false)?;
                    }
                    Ok(())
                },
                cx,
            );
        });
    }

    /// The selected regular files whose executable bit would change: whether
    /// the item removes the bit (every file has it) or adds it (to those
    /// without), then the staged files and the others. A staged file goes by
    /// its index mode, an unstaged one by its mode as Git sees it, an
    /// untracked one by its mode on disk. `None` when none fits, or the
    /// selection is too large to check on each menu.
    fn mode_targets(
        &self,
        targets: &Targets,
        cx: &gpui_kit::App,
    ) -> Option<(bool, Vec<PathBuf>, Vec<PathBuf>)> {
        const MOST: usize = 100;
        let candidates = targets.staged.len() + targets.unstaged.len() + targets.untracked.len();
        if candidates == 0 || candidates > MOST {
            return None;
        }
        let model = self.model.read(cx);
        let snapshot = model.snapshot()?;
        let root = model.repository().root();
        let file_modes: HashMap<&Path, bonsai_git::FileModes> = snapshot
            .changes
            .iter()
            .filter(|change| !change.submodule)
            .filter_map(|change| Some((change.path.as_path(), change.modes?)))
            .collect();
        let executable = |mode: u32| match mode {
            bonsai_git::FileModes::EXECUTABLE => Some(true),
            bonsai_git::FileModes::REGULAR => Some(false),
            _ => None,
        };
        let mut staged = Vec::new();
        let mut rest = Vec::new();
        // Each file with whether it has the bit now.
        let mut found: Vec<(bool, bool, &PathBuf)> = Vec::new();
        for path in &targets.staged {
            if let Some(now) = file_modes
                .get(path.as_path())
                .and_then(|m| executable(m.index))
            {
                found.push((true, now, path));
            }
        }
        for path in &targets.unstaged {
            if targets.staged.contains(path) {
                continue;
            }
            if let Some(now) = file_modes
                .get(path.as_path())
                .and_then(|m| executable(m.work_tree))
            {
                found.push((false, now, path));
            }
        }
        // Without Unix permissions there is no bit on disk to read or set.
        if cfg!(unix) {
            for path in &targets.untracked {
                if let Some(now) = bonsai_git::file_is_executable(&root.join(path)) {
                    found.push((false, now, path));
                }
            }
        }
        if found.is_empty() {
            return None;
        }
        let remove = found.iter().all(|(_, now, _)| *now);
        for (in_index, now, path) in found {
            if now != remove {
                continue;
            }
            if in_index {
                staged.push(path.clone());
            } else {
                rest.push(path.clone());
            }
        }
        Some((remove, staged, rest))
    }

    /// Rewrites `files` on disk with `to` line endings.
    fn set_line_endings(&mut self, files: Vec<PathBuf>, to: LineEndings, cx: &mut Context<Self>) {
        let name = describe(&format!("Convert to {} line endings:", to.name()), &files);
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.set_line_endings(&files, to).map(|_| ()),
                cx,
            );
        });
    }

    /// The selected files whose line endings could be converted: on disk
    /// and not submodules. Reading them waits for the conversion itself, off
    /// the main thread, which skips any that don't need it.
    fn ending_targets(&self, targets: &Targets, cx: &gpui_kit::App) -> Vec<PathBuf> {
        let Some(snapshot) = self.model.read(cx).snapshot() else {
            return Vec::new();
        };
        let gone: HashSet<&Path> = snapshot
            .changes
            .iter()
            .filter(|change| {
                change.submodule
                    || matches!(
                        change.kind,
                        ChangeKind::Tracked {
                            work_tree: Some(EntryStatus::Deleted),
                            ..
                        }
                    )
            })
            .map(|change| change.path.as_path())
            .collect();
        let mut paths: Vec<PathBuf> = targets
            .staged
            .iter()
            .chain(&targets.unstaged)
            .chain(&targets.untracked)
            .filter(|path| !gone.contains(path.as_path()))
            .cloned()
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }

    /// The selected files Git can skip: tracked, edited only in the work
    /// tree, and not submodules.
    fn skippable(&self, targets: &Targets, cx: &gpui_kit::App) -> Vec<PathBuf> {
        let Some(snapshot) = self.model.read(cx).snapshot() else {
            return Vec::new();
        };
        skippable(&snapshot.changes, &targets.unstaged)
    }

    /// Lists the skipped files in their menu, each to track again.
    fn rebuild_skipped_menu(&mut self, cx: &mut Context<Self>) {
        let skipped = self
            .model
            .read(cx)
            .snapshot()
            .map_or_default(|s| s.skipped.clone());
        let this = cx.entity().downgrade();
        let track = |id: SharedString, label: String, paths: Vec<PathBuf>| {
            let this = this.clone();
            MenuItem::new(id, label).on_click(move |_, _, cx| {
                let paths = paths.clone();
                let _ = this.update(cx, |view, cx| view.set_skipped(paths, false, cx));
            })
        };
        let mut items: Vec<MenuItem> = skipped
            .iter()
            .enumerate()
            .map(|(index, path)| {
                track(
                    format!("changes.skipped.{index}").into(),
                    path.to_string_lossy().into_owned(),
                    vec![path.clone()],
                )
                .icon(LucideIcon::Eye)
                .description("Track changes again")
            })
            .collect();
        if skipped.len() > 1 {
            items.push(MenuItem::separator());
            items.push(
                track(
                    "changes.skipped.all".into(),
                    "Track All Again".to_owned(),
                    skipped,
                )
                .icon(LucideIcon::Eye),
            );
        }
        self.skipped_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// A bar under the list naming how many files Git skips, with a menu to
    /// track them again.
    fn render_skipped(&self, theme: &UiTheme, cx: &Context<Self>) -> Option<impl IntoElement> {
        let count = self
            .model
            .read(cx)
            .snapshot()
            .map_or(0, |s| s.skipped.len());
        if count == 0 {
            return None;
        }
        let c = &theme.colors;
        let label = if count == 1 {
            "1 skipped file".to_owned()
        } else {
            format!("{count} skipped files")
        };
        let style = theme.clone();
        Some(
            div()
                .flex()
                .items_center()
                .px(px(8.))
                .py(px(2.))
                .border_t_1()
                .border_color(c.border)
                .child(
                    Menu::new(&self.skipped_menu, "Skipped files")
                        .trigger_style_with(move |button| {
                            style_button(
                                button,
                                false,
                                ButtonVariant::Ghost,
                                ButtonSize::Sm,
                                &style,
                            )
                        })
                        .trigger(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(
                                    lucide(LucideIcon::EyeOff)
                                        .size(px(13.))
                                        .text_color(c.muted_foreground),
                                )
                                .child(label),
                        ),
                ),
        )
    }

    pub fn ignore(&mut self, rule: IgnoreRule, cx: &mut Context<Self>) {
        let name = format!("Ignore {}", rule.pattern());
        self.model.update(cx, |model, cx| {
            model.run(name, move |repository| repository.ignore(&rule), cx);
        });
    }

    /// Ignores `rule` in this repository's `info/exclude`: on this
    /// computer only, never committed.
    pub fn ignore_locally(&mut self, rule: IgnoreRule, cx: &mut Context<Self>) {
        let name = format!("Ignore {} just for you", rule.pattern());
        self.model.update(cx, |model, cx| {
            model.run(name, move |repository| repository.ignore_locally(&rule), cx);
        });
    }

    /// Sets how `path` merges from now on, in `.gitattributes`, and
    /// merges it again by that rule when it's conflicted. Undo brings back
    /// both files.
    pub fn set_merge_rule(
        &mut self,
        path: PathBuf,
        rule: Option<bonsai_git::MergeRule>,
        cx: &mut Context<Self>,
    ) {
        let name = format!(
            "{} {}",
            match rule {
                Some(bonsai_git::MergeRule::Union) => "Keep both sides' lines of",
                Some(bonsai_git::MergeRule::WholeFile) => "Never merge lines of",
                None => "Merge lines of",
            },
            path.to_string_lossy()
        );
        self.model.update(cx, |model, cx| {
            model.run_with(
                name,
                UndoHints {
                    backup: vec![path.clone(), PathBuf::from(".gitattributes")],
                    settles: true,
                    ..UndoHints::default()
                },
                move |repository| repository.set_merge_rule(&path, rule),
                cx,
            );
        });
    }

    fn resolve_with(&mut self, paths: Vec<PathBuf>, side: Side, cx: &mut Context<Self>) {
        let name = describe(
            if side == Side::Ours {
                "Keep our version of"
            } else {
                "Keep their version of"
            },
            &paths,
        );
        let note = crate::conflict_view::NoteAfter::new(&name);
        let slot = note.slot.clone();
        cx.emit(ChangesEvent::NoteAfter(note));
        self.model.update(cx, |model, cx| {
            model.run_with(
                name,
                UndoHints {
                    backup: resolution_backup(model.repository(), &paths),
                    settles: true,
                    ..UndoHints::default()
                },
                move |repository| {
                    let notes = repository.resolve_with_notes(&paths, side)?;
                    if !notes.is_empty()
                        && let Ok(mut line) = slot.lock()
                    {
                        *line = Some(notes.join(" "));
                    }
                    Ok(())
                },
                cx,
            );
        });
    }

    /// Whether `action` is offered for `operation`, now in progress.
    fn offers(&self, action: OperationAction, operation: InProgress) -> bool {
        // Skipping after a failed command throws away whatever the
        // command left in the work tree, and skipping a merge drops
        // everything it brought in, so it isn't offered there.
        action.applies_to(operation)
            && !(action == OperationAction::Skip
                && (self.stopped_on_command.is_some() || self.stopped_at_merge))
    }

    /// Whether `action` can be taken now: Continue waits for the conflicts
    /// to be resolved, and each waits for the one before it to finish. A
    /// bisect has its own bar and commands.
    #[must_use]
    pub fn can_resolve(&self, action: OperationAction, cx: &gpui_kit::App) -> bool {
        let Some(snapshot) = self.model.read(cx).snapshot() else {
            return false;
        };
        snapshot
            .operation
            .is_some_and(|o| o != InProgress::Bisect && self.offers(action, o))
            && !self.is_resolving(cx)
            && !(action == OperationAction::Continue
                && snapshot
                    .changes
                    .iter()
                    .any(|c| matches!(c.kind, ChangeKind::Conflicted(_))))
    }

    /// Whether a Continue, Skip or Abort is running or about to.
    fn is_resolving(&self, cx: &gpui_kit::App) -> bool {
        let model = self.model.read(cx);
        ["Continue", "Skip", "Abort"]
            .iter()
            .any(|name| model.is_pending(name))
    }

    /// Continues, skips or aborts the merge, rebase or pick in progress.
    /// Not while an earlier one runs: a second Skip would drop the next
    /// commit before anyone saw it.
    pub fn resolve_operation(&mut self, action: OperationAction, cx: &mut Context<Self>) {
        if self.is_resolving(cx) {
            return;
        }
        let name = match action {
            OperationAction::Continue => "Continue",
            OperationAction::Skip => "Skip",
            OperationAction::Abort => "Abort",
        };
        self.model.update(cx, |model, cx| {
            model.run_with(
                name,
                UndoHints {
                    aborts: action == OperationAction::Abort,
                    ..UndoHints::default()
                },
                move |repository| repository.resolve_operation(action).map(|_| ()),
                cx,
            );
        });
    }

    fn render_operation(
        &self,
        operation: InProgress,
        conflicts: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let name = match operation {
            InProgress::Merge => "Merge",
            InProgress::Rebase => "Rebase",
            InProgress::ApplyMailbox => "Applying patches",
            InProgress::CherryPick => "Cherry-pick",
            InProgress::Revert => "Revert",
            InProgress::Bisect => "Bisect",
        };
        let detail = if conflicts > 0 {
            format!(
                "{name} stopped: resolve {conflicts} conflicted file{}, then continue.",
                if conflicts == 1 { "" } else { "s" }
            )
        } else if operation == InProgress::Bisect {
            "Bisect in progress.".to_owned()
        } else if let (InProgress::Rebase, Some(set_aside)) = (operation, self.stopped_on_command) {
            format!(
                "Rebase paused: the command failed on the last commit. Continue goes on with \
                 the rest.{}",
                if set_aside {
                    " Your uncommitted changes come back when the rebase finishes or is aborted."
                } else {
                    ""
                }
            )
        } else if operation == InProgress::Rebase && self.stopped_to_edit {
            "Rebase paused. Commit the parts, then continue.".to_owned()
        } else if operation == InProgress::Merge {
            "Merge ready to commit: nothing left to resolve. Commit it, or Continue to use the \
             prepared message."
                .to_owned()
        } else {
            format!("{name} in progress. Every conflict is resolved.")
        };
        let mut buttons = div().flex().gap(px(4.));
        if operation == InProgress::Rebase && self.has_plan {
            let model = self.model.clone();
            buttons = buttons.child(
                Button::new("changes.op.steps")
                    .variant(ButtonVariant::Ghost)
                    .label("Steps…")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(ChangesEvent::EditRemainingSteps(model.clone()));
                    })),
            );
        }
        for (action, label, id) in [
            (OperationAction::Abort, "Abort", "changes.op.abort"),
            (OperationAction::Skip, "Skip", "changes.op.skip"),
            (OperationAction::Continue, "Continue", "changes.op.continue"),
        ] {
            if !self.offers(action, operation) {
                continue;
            }
            // Continue can't act with conflicts left: inactive, saying why.
            let blocker = (action == OperationAction::Continue && conflicts > 0).then(|| {
                SharedString::from(if conflicts == 1 {
                    "Resolve 1 conflicted file first".to_owned()
                } else {
                    format!("Resolve {conflicts} conflicted files first")
                })
            });
            let inactive = blocker.is_some();
            let button_theme = theme.clone();
            buttons = buttons.child(
                div()
                    .id(SharedString::from(format!("{id}.tip")))
                    .when_some(blocker, |this, blocker| {
                        this.tooltip(move |_, cx| text_tooltip(blocker.clone(), cx))
                    })
                    .child(
                        Button::new(id)
                            .variant(if action == OperationAction::Continue {
                                ButtonVariant::Default
                            } else {
                                ButtonVariant::Outline
                            })
                            .when(inactive, |button| {
                                button.style_with(move |button| {
                                    crate::ui::inactive_primary(
                                        button,
                                        ButtonSize::Default,
                                        &button_theme,
                                    )
                                })
                            })
                            .label(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !inactive {
                                    this.resolve_operation(action, cx);
                                }
                            })),
                    ),
            );
        }
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .px(px(12.))
            .py(px(8.))
            .bg(c.muted)
            .border_b_1()
            .border_color(c.border)
            // The text wraps, so the buttons always fit.
            .child(div().flex_1().min_w_0().text_sm().child(detail))
            .child(buttons.flex_none())
    }

    fn absolute(&self, path: &Path, cx: &gpui_kit::App) -> PathBuf {
        self.model.read(cx).repository().root().join(path)
    }

    /// "Merge This File": how Git merges a conflicted file from now on.
    /// The current rule is ticked; a driver Bonsai doesn't name ticks nothing.
    fn merge_rule_menu(&self, path: &Path, cx: &mut Context<Self>) -> MenuItem {
        use bonsai_git::{MergeRule, MergeSetting};
        let this = cx.entity().downgrade();
        let current = self.model.read(cx).repository().merge_rule(path).ok();
        let choices = [
            (
                "changes.merge-rule.union",
                "Keep Lines from Both Sides",
                "Settles conflicts by keeping every side's lines. For changelogs and lists",
                Some(MergeRule::Union),
            ),
            (
                "changes.merge-rule.whole",
                "Never Merge Its Lines",
                "You pick one side's whole file. For generated and lock files",
                Some(MergeRule::WholeFile),
            ),
            (
                "changes.merge-rule.usual",
                "Merge Lines as Usual",
                "Git's usual line by line merge",
                None,
            ),
        ];
        let items: Vec<MenuItem> = choices
            .into_iter()
            .map(|(id, label, description, rule)| {
                let path = path.to_path_buf();
                let this = this.clone();
                let ticked = current == Some(rule.map_or(MergeSetting::Usual, MergeSetting::Rule));
                MenuItem::new(id, label)
                    .description(description)
                    .checked(ticked)
                    .on_click(move |_, _, cx| {
                        if ticked {
                            return;
                        }
                        let path = path.clone();
                        let _ = this.update(cx, |view, cx| view.set_merge_rule(path, rule, cx));
                    })
            })
            .collect();
        MenuItem::submenu("changes.merge-rule", "Merge This File", items).icon(LucideIcon::GitMerge)
    }

    /// Rebuilds the context menu for the current selection.
    fn rebuild_menu(&mut self, cx: &mut Context<Self>) {
        let targets = self.selection();
        let this = cx.entity().downgrade();
        let action = |this: &WeakEntity<Self>,
                      f: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let this = this.clone();
            move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut gpui_kit::App| {
                let _ = this.update(cx, |view, cx| f(view, window, cx));
            }
        };
        let mut items = Vec::new();
        // A repository inside this one: keep it as a submodule.
        if let Some(path) = targets.single()
            && let Some(nested) = self
                .nested_at(path)
                .filter(|n| can_be_submodule(n))
                .cloned()
        {
            items.push(
                MenuItem::new("changes.nested.add-submodule", "Add as Submodule")
                    .icon(LucideIcon::FolderGit2)
                    .description("Keeps it in place, with a link to where it comes from")
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let nested = nested.clone();
                            let _ = this
                                .update(cx, |view, cx| view.add_nested_as_submodule(nested, cx));
                        }
                    }),
            );
            items.push(MenuItem::separator());
        }
        // A secrets file's first choice is to keep it out of Git. Only for an
        // untracked file: ignoring a tracked one doesn't stop tracking it.
        if let [path] = targets.untracked.as_slice()
            && targets.single().is_some()
            && looks_secret(Group::Untracked, path)
        {
            let path = path.clone();
            items.push(
                MenuItem::new("changes.ignore.secret", "Add to .gitignore")
                    .icon(LucideIcon::EyeOff)
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let _ = this.update(cx, |view, cx| {
                                view.ignore(IgnoreRule::Path(path.clone()), cx);
                            });
                        }
                    }),
            );
            items.push(MenuItem::separator());
        }
        // Staged files whose conflict was marked resolved, to bring back.
        let again: Vec<PathBuf> = self.model.read(cx).snapshot().map_or_default(|s| {
            targets
                .staged
                .iter()
                .filter(|path| s.resolved_conflicts.contains(path))
                .cloned()
                .collect()
        });
        if !again.is_empty() {
            items.push(
                MenuItem::new("changes.resolve-again", "Resolve Again")
                    .icon(LucideIcon::Undo2)
                    .description("Brings the conflict back, to resolve it another way")
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let paths = again.clone();
                            let _ = this.update(cx, |view, cx| view.resolve_again(paths, cx));
                        }
                    }),
            );
            items.push(MenuItem::separator());
        }
        if !targets.conflicted.is_empty() {
            let operation = self.model.read(cx).snapshot().and_then(|s| s.operation);
            for side in [Side::Ours, Side::Theirs] {
                let paths = targets.conflicted.clone();
                items.push(
                    MenuItem::new(
                        if side == Side::Ours {
                            "changes.ours"
                        } else {
                            "changes.theirs"
                        },
                        side.label(operation),
                    )
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let paths = paths.clone();
                            let _ = this.update(cx, |view, cx| view.resolve_with(paths, side, cx));
                        }
                    }),
                );
            }
            let paths = targets.conflicted.clone();
            items.push(
                MenuItem::new("changes.mark-resolved", "Mark Resolved")
                    .icon(LucideIcon::Check)
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let paths = paths.clone();
                            let _ = this.update(cx, |view, cx| view.stage(paths, cx));
                        }
                    }),
            );
            // Only operations with a commit coming in, not a stash's.
            let incoming = matches!(
                operation,
                Some(
                    InProgress::Merge
                        | InProgress::Rebase
                        | InProgress::CherryPick
                        | InProgress::Revert
                )
            );
            if let [path] = targets.conflicted.as_slice()
                && incoming
            {
                let search = format!("conflict:{}", path.to_string_lossy());
                items.push(
                    MenuItem::new("changes.why-conflict", "Why It Conflicts")
                        .icon(LucideIcon::GitCompareArrows)
                        .description("The commits on each side that changed this file")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(ChangesEvent::SearchHistory(search.clone()));
                        })),
                );
            }
            if let [path] = targets.conflicted.as_slice() {
                items.push(self.merge_rule_menu(path, cx));
            }
            if let [path] = targets.conflicted.as_slice() {
                let path = path.clone();
                items.push(
                    MenuItem::new("changes.open-editor", "Open in Editor")
                        .icon(LucideIcon::SquarePen)
                        .on_click({
                            let this = this.clone();
                            move |_, _, cx| {
                                if let Ok(path) =
                                    this.read_with(cx, |view, cx| view.absolute(&path, cx))
                                {
                                    crate::settings::open_in_editor(&path, cx);
                                }
                            }
                        }),
                );
            }
            items.push(MenuItem::separator());
        }
        let stageable = targets.stageable().len();
        items.push(
            MenuItem::new("changes.stage", "Stage")
                .icon(LucideIcon::Plus)
                .shortcut("Space")
                .disabled(stageable == 0)
                .on_click(action(&this, |view, _, cx| {
                    let paths = view.selection().stageable();
                    view.stage(paths, cx);
                })),
        );
        items.push(
            MenuItem::new("changes.unstage", "Unstage")
                .icon(LucideIcon::Minus)
                .disabled(targets.staged.is_empty())
                .on_click(action(&this, |view, _, cx| {
                    let paths = view.selection().staged;
                    view.unstage(paths, cx);
                })),
        );
        items.push(MenuItem::separator());
        let stash: Vec<PathBuf> = [
            targets.staged.clone(),
            targets.unstaged.clone(),
            targets.untracked.clone(),
        ]
        .concat()
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
        items.push(
            MenuItem::new(
                "changes.stash",
                if stash.len() == 1 {
                    "Stash This File…".to_owned()
                } else {
                    format!("Stash {} Files…", stash.len())
                },
            )
            .icon(LucideIcon::Archive)
            .disabled(stash.is_empty() || !targets.conflicted.is_empty())
            .on_click({
                let this = this.clone();
                move |_, _, cx| {
                    let _ = this.update(cx, |_, cx| cx.emit(ChangesEvent::Stash(stash.clone())));
                }
            }),
        );
        items.push(
            MenuItem::new("changes.discard", "Discard Changes…")
                .icon(LucideIcon::Undo2)
                .disabled(targets.discardable() == 0)
                .on_click(action(&this, Self::ask_discard)),
        );
        // Only an untracked file: ignoring a tracked one changes nothing.
        if let Some(path) = targets.single().filter(|_| targets.untracked.len() == 1) {
            let mut ignore = vec![
                MenuItem::new(
                    "changes.ignore.path",
                    format!("Ignore “{}”", path.to_string_lossy()),
                )
                .on_click({
                    let this = this.clone();
                    let path = path.to_path_buf();
                    move |_, _, cx| {
                        let _ = this.update(cx, |view, cx| {
                            view.ignore(IgnoreRule::Path(path.clone()), cx);
                        });
                    }
                }),
            ];
            if let Some(extension) = path.extension().map(|e| e.to_string_lossy().into_owned()) {
                ignore.push(
                    MenuItem::new(
                        "changes.ignore.extension",
                        format!("Ignore All .{extension} Files"),
                    )
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let _ = this.update(cx, |view, cx| {
                                view.ignore(IgnoreRule::Extension(extension.clone()), cx);
                            });
                        }
                    }),
                );
            }
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                let parent = parent.to_path_buf();
                ignore.push(
                    MenuItem::new(
                        "changes.ignore.folder",
                        format!("Ignore Folder “{}/”", parent.to_string_lossy()),
                    )
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let _ = this.update(cx, |view, cx| {
                                view.ignore(IgnoreRule::Folder(parent.clone()), cx);
                            });
                        }
                    }),
                );
            }
            ignore.extend([
                MenuItem::separator(),
                MenuItem::new(
                    "changes.ignore.local",
                    format!("Ignore “{}” Just for Me", path.to_string_lossy()),
                )
                .description("Not shared: only on this computer, never committed")
                .on_click({
                    let this = this.clone();
                    let path = path.to_path_buf();
                    move |_, _, cx| {
                        let _ = this.update(cx, |view, cx| {
                            view.ignore_locally(IgnoreRule::Path(path.clone()), cx);
                        });
                    }
                }),
            ]);
            items.push(
                MenuItem::submenu("changes.ignore", "Ignore", ignore).icon(LucideIcon::EyeOff),
            );
        }
        if let Some((remove, staged, rest)) = self.mode_targets(&targets, cx) {
            let count = staged.len() + rest.len();
            let label = match (remove, count) {
                (true, 1) => "Make Not Executable".to_owned(),
                (false, 1) => "Make Executable".to_owned(),
                (true, count) => format!("Make {count} Files Not Executable"),
                (false, count) => format!("Make {count} Files Executable"),
            };
            let description = match (remove, count) {
                (true, 1) => "Stops it running as a program",
                (true, _) => "Stops them running as programs",
                (false, 1) => "Lets it run as a program, such as a script",
                (false, _) => "Lets them run as programs, such as scripts",
            };
            items.push(
                MenuItem::new("changes.executable", label)
                    .icon(LucideIcon::SquareTerminal)
                    .description(description)
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let (staged, rest) = (staged.clone(), rest.clone());
                            let _ = this.update(cx, |view, cx| {
                                view.set_executable(staged, rest, !remove, cx);
                            });
                        }
                    }),
            );
        }
        let ending_files = self.ending_targets(&targets, cx);
        if !ending_files.is_empty() {
            let count = ending_files.len();
            let item = |id: &'static str, label: &'static str, to: LineEndings| {
                let this = this.clone();
                let files = ending_files.clone();
                MenuItem::new(id, label).on_click(move |_, _, cx| {
                    let files = files.clone();
                    let _ = this.update(cx, |view, cx| view.set_line_endings(files, to, cx));
                })
            };
            items.push(
                MenuItem::submenu(
                    "changes.line-endings",
                    if count == 1 {
                        "Convert Line Endings".to_owned()
                    } else {
                        format!("Convert Line Endings of {count} Files")
                    },
                    vec![
                        item(
                            "changes.line-endings.lf",
                            "To LF (macOS, Linux)",
                            LineEndings::Lf,
                        ),
                        item(
                            "changes.line-endings.crlf",
                            "To CRLF (Windows)",
                            LineEndings::Crlf,
                        ),
                    ],
                )
                .icon(LucideIcon::CornerDownLeft),
            );
        }
        let skippable = self.skippable(&targets, cx);
        if !skippable.is_empty() {
            let label = if let [path] = skippable.as_slice() {
                format!("Skip Changes to “{}”", path.to_string_lossy())
            } else {
                format!("Skip Changes to {} Files", skippable.len())
            };
            items.push(
                MenuItem::new("changes.skip", label)
                    .icon(LucideIcon::EyeOff)
                    .description("Keeps your edits on disk but out of Changes and commits")
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let paths = skippable.clone();
                            let _ = this.update(cx, |view, cx| view.set_skipped(paths, true, cx));
                        }
                    }),
            );
        }
        if let Some(path) = targets.single() {
            let lfs_item = |id: &'static str, label: String, pattern: String| {
                let this = this.clone();
                MenuItem::new(id, label).on_click(move |_, _, cx| {
                    let _ = this.update(cx, |view, cx| view.store_with_lfs(pattern.clone(), cx));
                })
            };
            let mut lfs = Vec::new();
            if let Some(extension) = path.extension().map(|e| e.to_string_lossy().into_owned()) {
                lfs.push(lfs_item(
                    "changes.lfs.extension",
                    format!("Store All .{extension} Files"),
                    bonsai_git::lfs_pattern_for(path, true),
                ));
            }
            lfs.push(lfs_item(
                "changes.lfs.path",
                format!("Store “{}”", path.to_string_lossy()),
                bonsai_git::lfs_pattern_for(path, false),
            ));
            items
                .push(MenuItem::submenu("changes.lfs", "Git LFS", lfs).icon(LucideIcon::HardDrive));
            items.push(MenuItem::separator());
            let purge = path.to_path_buf();
            items.push(
                MenuItem::new("changes.purge", "Purge from History…")
                    .icon(LucideIcon::Eraser)
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let _ = this.update(cx, |_, cx| {
                                cx.emit(ChangesEvent::Purge(purge.clone()));
                            });
                        }
                    }),
            );
            let reveal = path.to_path_buf();
            items.push(
                MenuItem::new("changes.reveal", "Show in Finder")
                    .icon(LucideIcon::FolderOpen)
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            if let Ok(path) =
                                this.read_with(cx, |view, cx| view.absolute(&reveal, cx))
                            {
                                cx.reveal_path(&path);
                            }
                        }
                    }),
            );
            let copy = path.to_string_lossy().into_owned();
            items.push(
                MenuItem::new("changes.copy-path", "Copy Path")
                    .icon(LucideIcon::Copy)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                    }),
            );
            items.extend(crate::custom_commands::submenu(
                crate::custom_commands::CommandTarget::File,
                &crate::custom_commands::CommandSubject::File(path.to_string_lossy().into_owned()),
                &self.model.downgrade(),
                cx,
            ));
        }
        self.menu.update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// `show_folder` adds the file's folder after its name, for the flat list.
    /// The paths of every change row in `group`.
    fn group_paths(&self, group: Group) -> Vec<PathBuf> {
        self.rows
            .iter()
            .filter(|row| row.group == group)
            .filter_map(|row| row.change.as_ref().map(|c| c.path.clone()))
            .collect()
    }

    /// Runs a row or heading action: stage, unstage or discard.
    fn row_action(&mut self, action: RowAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            RowAction::Stage(paths) => self.stage(paths, cx),
            RowAction::Unstage(paths) => self.unstage(paths, cx),
            RowAction::Discard(targets) => self.ask_discard_targets(targets, window, cx),
            RowAction::StageGroup(group) => {
                let paths = self.group_paths(group);
                if !paths.is_empty() {
                    self.stage(paths, cx);
                }
            }
            RowAction::UnstageAll => self.unstage_all(cx),
            RowAction::DiscardGroup(group) => {
                let targets = Targets::from_rows(self.rows.iter().filter(|r| r.group == group));
                self.ask_discard_targets(targets, window, cx);
            }
        }
    }

    fn render_row(
        row: &ChangeRow,
        theme: &UiTheme,
        show_folder: bool,
        selected: bool,
        count: Option<LineCount>,
        nested: Option<bool>,
        view: &WeakEntity<Self>,
    ) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        let action_button =
            |id: SharedString, icon: LucideIcon, tip: &'static str, action: RowAction| {
                let view = view.clone();
                let theme = theme.clone();
                Button::new(id)
                    .aria_label(tip)
                    .style_with(move |button| {
                        crate::ui::button::style_button(
                            button,
                            false,
                            ButtonVariant::Ghost,
                            ButtonSize::IconXs,
                            &theme,
                        )
                        .tooltip(move |_, cx| text_tooltip(tip.into(), cx))
                    })
                    .child(lucide(icon).size(px(14.)).map(|icon| {
                        if selected {
                            icon.text_color(c.foreground)
                        } else {
                            icon.text_color(c.muted_foreground)
                                .group_hover("change-row", |s| s.text_color(c.foreground))
                        }
                    }))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let action = action.clone();
                        let _ = view.update(cx, |view, cx| view.row_action(action, window, cx));
                    })
            };
        let text_button = |id: SharedString, label: &'static str, action: RowAction| {
            let view = view.clone();
            Button::new(id)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Xs)
                .label(label)
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    let action = action.clone();
                    let _ = view.update(cx, |view, cx| view.row_action(action, window, cx));
                })
        };
        let Some(change) = &row.change else {
            let group = row.group;
            let actions = div()
                .flex()
                .items_center()
                .gap(px(2.))
                .map(|this| match group {
                    Group::Staged => this.child(text_button(
                        "changes.heading.unstage".into(),
                        "Unstage All",
                        RowAction::UnstageAll,
                    )),
                    Group::Unstaged | Group::Untracked => this
                        .child(text_button(
                            format!("changes.heading.discard.{}", group.key()).into(),
                            "Discard…",
                            RowAction::DiscardGroup(group),
                        ))
                        .child(text_button(
                            format!("changes.heading.stage.{}", group.key()).into(),
                            "Stage All",
                            RowAction::StageGroup(group),
                        )),
                    Group::Conflicted => this,
                });
            return div()
                .id(SharedString::from(format!(
                    "changes.heading.{}",
                    group.key()
                )))
                .group("change-row")
                .w_full()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_xs()
                .child(
                    div()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(c.foreground)
                        .child(row.group.title()),
                )
                .child(
                    div()
                        .px(px(6.))
                        .rounded(px(8.))
                        .bg(if group == Group::Staged {
                            c.accent
                        } else {
                            c.muted
                        })
                        .text_color(if group == Group::Staged {
                            c.primary
                        } else {
                            c.muted_foreground
                        })
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .child(row.count.to_string()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(c.muted_foreground)
                        .child(group.hint()),
                )
                .child(div().flex_1())
                .child(actions)
                .into_any_element();
        };
        let status = row.status().unwrap_or(' ');
        let status_color = match status {
            'A' | '?' => c.success,
            'D' => c.destructive,
            'R' | 'C' => c.info,
            _ => c.warning,
        };
        let path = change.path.to_string_lossy();
        let (folder, name) = match path.rsplit_once('/') {
            Some((folder, name)) => (Some(folder.to_owned()), name.to_owned()),
            None => (None, path.clone().into_owned()),
        };
        let deleted = status == 'D';
        let key = row.id.clone();
        let paths = vec![change.path.clone()];
        let mut actions = div().flex().items_center().gap(px(2.));
        match row.group {
            Group::Staged => {
                actions = actions.child(action_button(
                    format!("changes.unstage.{key}").into(),
                    LucideIcon::Minus,
                    "Unstage",
                    RowAction::Unstage(paths),
                ));
            }
            Group::Unstaged | Group::Untracked | Group::Conflicted => {
                if row.group != Group::Conflicted {
                    // Discard destroys work, so only the selected row
                    // and the hovered one show it. It keeps its space
                    // either way, so Stage doesn't move.
                    actions = actions.child(
                        div()
                            .when(!selected, |this| {
                                this.opacity(0.)
                                    .group_hover("change-row", |s| s.opacity(1.))
                            })
                            .child(action_button(
                                format!("changes.discard.{key}").into(),
                                LucideIcon::Undo2,
                                "Discard changes…",
                                RowAction::Discard(Targets::from_rows([row])),
                            )),
                    );
                }
                actions = actions.child(action_button(
                    format!("changes.stage.{key}").into(),
                    LucideIcon::Plus,
                    if row.group == Group::Conflicted {
                        "Mark Resolved"
                    } else {
                        "Stage"
                    },
                    RowAction::Stage(paths),
                ));
            }
        }
        let counts = count.filter(|_| !deleted).map(|count| {
            if count.binary {
                div()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child("binary")
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .gap(px(4.))
                    .text_xs()
                    .font_family(theme.fonts.mono.clone())
                    .when(count.added > 0, |this| {
                        this.child(
                            div()
                                .text_color(c.success)
                                .child(format!("+{}", count.added)),
                        )
                    })
                    .when(count.removed > 0, |this| {
                        this.child(
                            div()
                                .text_color(c.destructive)
                                .child(format!("−{}", count.removed)),
                        )
                    })
                    .into_any_element()
            }
        });
        div()
            .id(SharedString::from(format!("changes.row.{key}")))
            .group("change-row")
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(if looks_secret(row.group, &change.path) {
                div()
                    .id(SharedString::from(format!("changes.secret.{key}")))
                    .flex_shrink_0()
                    .tooltip({
                        let group = row.group;
                        move |_, cx| text_tooltip(secret_tip(group).into(), cx)
                    })
                    .child(
                        lucide(LucideIcon::ShieldExclamationPoint)
                            .size(px(15.))
                            .text_color(c.warning),
                    )
                    .into_any_element()
            } else if let Some(staged) = nested {
                div()
                    .id(SharedString::from(format!("changes.nested.{key}")))
                    .flex_shrink_0()
                    .tooltip(move |_, cx| {
                        text_tooltip(
                            if staged {
                                "A repository of its own, staged as just its current commit: anyone who clones gets an empty folder."
                            } else {
                                "A repository of its own: staging leaves it out."
                            }
                            .into(),
                            cx,
                        )
                    })
                    .child(
                        lucide(LucideIcon::FolderGit2)
                            .size(px(15.))
                            .text_color(if staged { c.warning } else { c.muted_foreground }),
                    )
                    .into_any_element()
            } else {
                lucide(if change.submodule {
                    LucideIcon::Package
                } else {
                    file_icon(&change.path)
                })
                .size(px(15.))
                .flex_shrink_0()
                .text_color(c.muted_foreground)
                .into_any_element()
            })
            .child(
                div()
                    .flex_shrink_0()
                    .when(deleted, |this| {
                        this.line_through().text_color(c.muted_foreground)
                    })
                    .child(name),
            )
            .when_some(change.original_path.as_ref(), |this, original| {
                this.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(format!("← {}", original.to_string_lossy())),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .when_some(
                        folder.filter(|_| show_folder),
                        gpui_kit::ParentElement::child,
                    ),
            )
            .children(counts)
            .child(actions)
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(18.))
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .bg(status_color.opacity(0.15))
                    .text_color(status_color)
                    .font_family(theme.fonts.mono.clone())
                    .text_xs()
                    .font_weight(gpui_kit::FontWeight::BOLD)
                    .child(status.to_string()),
            )
            .into_any_element()
    }

    fn render_tree(&self, theme: &UiTheme, cx: &mut Context<Self>) -> Tree {
        // Group headings are the tree's top folders and share their ids.
        let rows = self.rows.clone();
        let index = self.row_index.clone();
        let row_theme = theme.clone();
        let view = cx.entity().downgrade();
        let row_view = view.clone();
        let counts = self.counts.clone();
        let nested = self.nested.clone();
        let selected = self.selected_ids();
        Tree::new(
            "changes.tree",
            "Changes",
            self.tree.clone(),
            move |row: &TreeRow, _, _| {
                if let Some(change) = index.get(&row.id).and_then(|i| rows.get(*i)) {
                    return Self::render_row(
                        change,
                        &row_theme,
                        false,
                        selected.contains(&change.id),
                        row_count(&counts, change),
                        change
                            .change
                            .as_ref()
                            .and_then(|c| nested_at(&nested, &c.path))
                            .map(|n| n.staged),
                        &row_view,
                    );
                }
                let c = &row_theme.colors;
                match &row.kind {
                    TreeRowKind::Folder { .. } if row.depth == 0 => div()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(c.muted_foreground)
                        .child(row.label.clone())
                        .into_any_element(),
                    _ => div()
                        .min_w_0()
                        .truncate()
                        .text_color(c.muted_foreground)
                        .child(row.label.clone())
                        .into_any_element(),
                }
            },
        )
        .empty(
            div()
                .p(px(16.))
                .text_sm()
                .text_color(theme.colors.muted_foreground)
                .child("No changes. The work tree matches the last commit."),
        )
        .on_event(move |event, _, cx| {
            let _ = view.update(cx, |view, cx| match event {
                TreeEvent::SelectionChanged | TreeEvent::FocusChanged => {
                    view.rebuild_menu(cx);
                    view.emit_focus(cx);
                    cx.notify();
                }
                TreeEvent::Activate(id) => {
                    if view
                        .rows
                        .iter()
                        .any(|row| row.id == *id && row.change.is_some())
                    {
                        view.toggle_selection(cx);
                    }
                }
                TreeEvent::ExpansionChanged { id, expanded } => {
                    if *expanded {
                        view.collapsed.remove(id);
                    } else {
                        view.collapsed.insert(id.clone());
                    }
                }
                TreeEvent::LoadChildren(_) => {}
            });
        })
    }

    fn render_discard(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let description = discard_description(&self.pending_discard);
        let popup = confirm::popup(
            "changes.discard",
            "Discard changes?",
            format!("{description} You can undo this with ⌘Z."),
            cx,
        )
        .child(
            Confirm::new(
                "changes.discard",
                "Discard",
                |this: &mut Self, window, cx| this.discard.close(window, cx),
                |this, window, cx| {
                    this.discard.close(window, cx);
                    let targets = std::mem::take(&mut this.pending_discard);
                    this.discard(targets, cx);
                },
            )
            .footer(cx),
        );
        dialog("changes.discard", &self.discard, popup, window, cx)
    }
}

/// What the Discard dialog says will happen.
fn discard_description(targets: &Targets) -> String {
    let files = |n: usize| if n == 1 { "file" } else { "files" };
    let mut parts = Vec::new();
    if !targets.unstaged.is_empty() {
        let n = targets.unstaged.len();
        parts.push(format!(
            "{n} {} will go back to the last staged or committed version",
            files(n)
        ));
    }
    if !targets.untracked.is_empty() {
        let n = targets.untracked.len();
        parts.push(format!("{n} untracked {} will be deleted", files(n)));
    }
    format!("{}.", parts.join(", and "))
}

/// An operation name for the activity log, such as `Stage src/main.rs` or
/// `Stage 12 files`.
/// Which of `paths` Git can skip the changes to: tracked files edited only
/// in the work tree. Staged or deleted files, and submodules, can't be.
fn skippable(changes: &[Change], paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|path| {
            changes.iter().any(|change| {
                &change.path == *path
                    && !change.submodule
                    && change.kind
                        == ChangeKind::Tracked {
                            index: None,
                            work_tree: Some(EntryStatus::Modified),
                        }
            })
        })
        .cloned()
        .collect()
}

fn describe(verb: &str, paths: &[PathBuf]) -> String {
    match paths {
        [one] => format!("{verb} {}", one.to_string_lossy()),
        many => format!("{verb} {} files", many.len()),
    }
}

impl ChangesView {
    pub fn set_hosted_env(&mut self, env: crate::hosted::HostedEnv, cx: &mut Context<Self>) {
        if let Some(composer) = &self.composer {
            composer.update(cx, |composer, cx| composer.set_hosted_env(env.clone(), cx));
        }
        self.hosted = Some(env);
    }

    /// The commit box, made on first use.
    pub(crate) fn ensure_composer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<CommitComposer> {
        let model = self.model.clone();
        self.composer
            .get_or_insert_with(|| {
                let hosted = self.hosted.clone();
                cx.new(|cx| {
                    let mut composer = CommitComposer::new(model, window, cx);
                    if let Some(env) = hosted {
                        composer.set_hosted_env(env, cx);
                    }
                    composer
                })
            })
            .clone()
    }

    /// The commit box, once shown.
    #[must_use]
    pub fn composer(&self) -> Option<&Entity<CommitComposer>> {
        self.composer.as_ref()
    }
}

impl Render for ChangesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let composer = self.ensure_composer(window, cx);
        let filter = self.ensure_filter(window, cx);
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let total = self
            .model
            .read(cx)
            .snapshot()
            .map_or(0, |s| s.changes.len());
        let empty = if total == 0 {
            "No changes. The work tree matches the last commit."
        } else {
            "No changed paths match the filter."
        };
        let rows = self.rows.clone();
        let row_theme = theme.clone();
        let view = cx.entity().downgrade();
        let row_view = view.clone();
        let counts = self.counts.clone();
        let nested = self.nested.clone();
        let selected = self.selected_ids();
        let list = VirtualList::new(
            "changes.list",
            "Changes",
            self.list.clone(),
            move |row: &ListRow, _, _| {
                rows.get(row.index).map_or_else(
                    || div().into_any_element(),
                    |r| {
                        Self::render_row(
                            r,
                            &row_theme,
                            true,
                            selected.contains(&r.id),
                            row_count(&counts, r),
                            r.change
                                .as_ref()
                                .and_then(|c| nested_at(&nested, &c.path))
                                .map(|n| n.staged),
                            &row_view,
                        )
                    },
                )
            },
        )
        .empty(match self.model.read(cx).snapshot() {
            Some(snapshot) if total == 0 => clean_state(snapshot, &theme).into_any_element(),
            _ => div()
                .p(px(16.))
                .text_sm()
                .text_color(c.muted_foreground)
                .child(empty)
                .into_any_element(),
        })
        .on_event(move |event, _, cx| {
            let _ = view.update(cx, |view, cx| match event {
                VirtualListEvent::SelectionChanged | VirtualListEvent::FocusChanged => {
                    view.rebuild_menu(cx);
                    view.emit_focus(cx);
                    cx.notify();
                }
                VirtualListEvent::Activate(_) => view.toggle_selection(cx),
            });
        });
        let list = if self.tree_mode {
            self.render_tree(&theme, cx).into_any_element()
        } else {
            list.into_any_element()
        };
        // A bisect has its own bar across every section.
        let operation = self
            .model
            .read(cx)
            .snapshot()
            .and_then(|s| s.operation)
            .filter(|o| *o != InProgress::Bisect);
        let conflicts = self
            .rows
            .iter()
            .filter(|r| r.group == Group::Conflicted && r.change.is_some())
            .count();
        let banner = operation.map(|operation| self.render_operation(operation, conflicts, cx));
        let nested = self.render_nested(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(banner)
            .children(nested)
            .when(total > 0, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(8.))
                        .border_b_1()
                        .border_color(c.border)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&filter).aria_label("Filter changes")),
                        )
                        .child(
                            ToggleGroup::new("changes.mode")
                                .aria_label("Show changes as")
                                .segmented(true)
                                .value([if self.tree_mode { "tree" } else { "list" }])
                                .item(
                                    ToggleGroupItem::new("changes.mode.list", "list")
                                        .aria_label("List")
                                        .child(
                                            lucide(LucideIcon::List)
                                                .size(px(14.))
                                                .text_color(c.foreground),
                                        ),
                                )
                                .item(
                                    ToggleGroupItem::new("changes.mode.tree", "tree")
                                        .aria_label("Tree")
                                        .child(
                                            lucide(LucideIcon::FolderTree)
                                                .size(px(14.))
                                                .text_color(c.foreground),
                                        ),
                                )
                                .on_change({
                                    let view = cx.entity().downgrade();
                                    move |values, _, cx| {
                                        if let Some(value) = values.first() {
                                            let tree = value == "tree";
                                            let _ = view.update(cx, |view, cx| {
                                                view.set_tree_mode(tree, cx);
                                            });
                                        }
                                    }
                                }),
                        ),
                )
            })
            .child(
                div()
                    .id("changes.body")
                    .flex_1()
                    .min_h_0()
                    .p(px(4.))
                    .capture_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, _, cx| {
                        let keys = &event.keystroke;
                        if keys.key == "space" && !keys.modifiers.modified() {
                            this.toggle_selection(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(context_menu(&self.menu, "Change actions", list).size_full()),
            )
            .children(self.render_skipped(&theme, cx))
            .child(self.render_discard(window, cx))
            .map(|this| {
                // With nothing to commit, the composer only matters for
                // amending; until then a slim bar offers that.
                let writing = {
                    let composer = composer.read(cx);
                    composer.is_amending() || composer.is_committing_empty()
                };
                if total == 0 && operation.is_none() && !writing {
                    let unborn = self.model.read(cx).snapshot().is_some_and(|s| {
                        matches!(s.head, bonsai_git::Head::Branch { oid: None, .. })
                    });
                    if unborn {
                        return this;
                    }
                    let composer = composer.downgrade();
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .px(px(12.))
                            .py(px(8.))
                            .border_t_1()
                            .border_color(c.border)
                            .gap(px(4.))
                            .child(
                                Button::new("changes.clean.empty")
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Sm)
                                    .label("Commit Without Changes…")
                                    .on_click({
                                        let composer = composer.clone();
                                        move |_, window, cx| {
                                            let _ = composer.update(cx, |composer, cx| {
                                                composer.set_empty(true, window, cx);
                                            });
                                        }
                                    }),
                            )
                            .child(
                                Button::new("changes.clean.amend")
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Sm)
                                    .label("Edit Last Commit…")
                                    .on_click(move |_, window, cx| {
                                        let _ = composer.update(cx, |composer, cx| {
                                            composer.set_amend(true, window, cx);
                                        });
                                    }),
                            ),
                    )
                } else {
                    this.child(composer)
                }
            })
    }
}

/// What the Changes list shows when everything is committed: that it is,
/// where the branch stands against its upstream, and the next steps, each a
/// button, so a clean work tree is a starting point rather than a blank.
fn clean_state(snapshot: &bonsai_git::Snapshot, theme: &UiTheme) -> impl IntoElement + use<> {
    let c = theme.colors;
    let branch = match &snapshot.head {
        bonsai_git::Head::Branch { name, .. } => snapshot.branches.iter().find(|b| b.name == *name),
        bonsai_git::Head::Detached { .. } => None,
    };
    let unborn = matches!(snapshot.head, bonsai_git::Head::Branch { oid: None, .. });
    let branch_name = branch.map_or_else(|| "this commit".to_owned(), |b| b.name.clone());
    let upstream = branch.and_then(|b| b.upstream.as_ref());
    let plural = |n: u32, word: &str| {
        if n == 1 {
            format!("1 {word}")
        } else {
            format!("{n} {word}s")
        }
    };
    let action = |id: &'static str,
                  label: String,
                  icon: LucideIcon,
                  variant: ButtonVariant,
                  run: fn() -> Box<dyn gpui_kit::Action>| {
        Button::new(id)
            .variant(variant)
            .size(ButtonSize::Sm)
            .aria_label(label.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(lucide(icon).size(px(14.)).text_color(
                        if variant == ButtonVariant::Default {
                            c.primary_foreground
                        } else {
                            c.foreground
                        },
                    ))
                    .child(label),
            )
            .on_click(move |_, window, cx| window.dispatch_action(run(), cx))
    };
    let status_row = |icon: LucideIcon, text: String, button: Option<Button>| {
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(c.border)
            .bg(c.card)
            .child(lucide(icon).size(px(16.)).text_color(c.primary).flex_none())
            .child(div().flex_1().min_w_0().text_sm().child(text))
            .children(button)
    };
    let mut rows = Vec::new();
    match upstream {
        Some(upstream) if upstream.gone => rows.push(status_row(
            LucideIcon::CloudOff,
            format!("{} is gone from the remote.", upstream.name),
            None,
        )),
        Some(upstream) => {
            if upstream.behind > 0 {
                rows.push(status_row(
                    LucideIcon::ArrowDown,
                    format!(
                        "{} has {} you don't have yet.",
                        upstream.name,
                        plural(upstream.behind, "new commit")
                    ),
                    Some(action(
                        "changes.clean.pull",
                        "Pull".into(),
                        LucideIcon::ArrowDown,
                        ButtonVariant::Default,
                        || Box::new(crate::commands::Pull),
                    )),
                ));
            }
            // A branch that pushes somewhere else (a fork) counts what's
            // not there; `None` when it isn't there at all yet.
            let pushes_to = branch.and_then(|b| b.push.as_ref());
            let to_push = match pushes_to {
                Some(push) => push.tracking.as_ref().map(|t| t.ahead),
                None => Some(upstream.ahead),
            };
            let push_text = match (pushes_to, to_push) {
                (Some(push), None) => Some(format!("{branch_name} isn't on {} yet.", push.remote)),
                (Some(push), Some(ahead)) if ahead > 0 => Some(format!(
                    "{} on {branch_name} not pushed to {} yet.",
                    plural(ahead, "commit"),
                    push.remote
                )),
                (None, Some(ahead)) if ahead > 0 => Some(format!(
                    "{} on {branch_name} not pushed yet.",
                    plural(ahead, "commit")
                )),
                _ => None,
            };
            if let Some(text) = push_text {
                rows.push(status_row(
                    LucideIcon::ArrowUp,
                    text,
                    Some(action(
                        "changes.clean.push",
                        "Push".into(),
                        LucideIcon::ArrowUp,
                        if upstream.behind > 0 {
                            ButtonVariant::Outline
                        } else {
                            ButtonVariant::Default
                        },
                        || Box::new(crate::commands::Push),
                    )),
                ));
            }
            if to_push == Some(0) && upstream.behind == 0 {
                rows.push(status_row(
                    LucideIcon::CircleCheck,
                    match pushes_to.and_then(|p| p.tracking.as_ref()) {
                        // Pushed to a fork: the upstream gets the commits
                        // once they are merged there.
                        Some(pushed) if upstream.ahead > 0 => format!(
                            "{branch_name} is pushed to {}. {} doesn't have {} of it yet.",
                            pushed.name,
                            upstream.name,
                            plural(upstream.ahead, "commit")
                        ),
                        Some(pushed) => format!(
                            "{branch_name} is up to date with {} and {}.",
                            upstream.name, pushed.name
                        ),
                        None => format!("{branch_name} is up to date with {}.", upstream.name),
                    },
                    None,
                ));
            }
        }
        None if branch.is_some() && !snapshot.remotes.is_empty() => rows.push(status_row(
            LucideIcon::CloudUpload,
            format!("{branch_name} isn't on a remote yet."),
            Some(action(
                "changes.clean.publish-branch",
                "Push".into(),
                LucideIcon::ArrowUp,
                ButtonVariant::Default,
                || Box::new(crate::commands::Push),
            )),
        )),
        None if snapshot.remotes.is_empty() && !unborn => rows.push(status_row(
            LucideIcon::CloudUpload,
            "This repository is only on this Mac.".to_owned(),
            Some(action(
                "changes.clean.publish",
                "Publish…".into(),
                LucideIcon::CloudUpload,
                ButtonVariant::Default,
                || Box::new(crate::commands::PublishRepository),
            )),
        )),
        None => {}
    }
    let next = div().flex().flex_wrap().gap(px(8.));
    let next = if unborn {
        next.child(action(
            "changes.clean.finder",
            "Show in Finder".into(),
            LucideIcon::FolderOpen,
            ButtonVariant::Outline,
            || Box::new(crate::commands::RevealInFinder),
        ))
    } else {
        next.child(action(
            "changes.clean.new-branch",
            "New Branch".into(),
            LucideIcon::GitBranchPlus,
            ButtonVariant::Outline,
            || Box::new(crate::commands::NewBranch),
        ))
        .child(action(
            "changes.clean.switch",
            "Switch Branch".into(),
            LucideIcon::GitBranch,
            ButtonVariant::Outline,
            || Box::new(crate::commands::SwitchBranch),
        ))
        .child(action(
            "changes.clean.history",
            "History".into(),
            LucideIcon::GitGraph,
            ButtonVariant::Outline,
            || Box::new(crate::commands::ShowHistory),
        ))
    }
    .child(action(
        "changes.clean.editor",
        "Open in Editor".into(),
        LucideIcon::Code,
        ButtonVariant::Outline,
        || Box::new(crate::commands::OpenInEditor),
    ));
    div()
        .w_full()
        .max_w(px(640.))
        .mx_auto()
        .px(px(24.))
        .pt(px(56.))
        .pb(px(28.))
        .flex()
        .flex_col()
        .gap(px(18.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .flex_none()
                        .size(px(40.))
                        .rounded(px(20.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(c.accent)
                        .child(
                            lucide(if unborn {
                                LucideIcon::Sprout
                            } else {
                                LucideIcon::Check
                            })
                            .size(px(20.))
                                .text_color(c.primary),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_base()
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .child(if unborn {
                                    "No commits yet"
                                } else {
                                    "Everything is committed"
                                }),
                        )
                        .child(div().text_sm().text_color(c.muted_foreground).child(
                            if unborn {
                                "Add files to the repository's folder and they show up here for your first commit."
                            } else {
                                "Edit files in your editor and they show up here to review and commit."
                            },
                        )),
                ),
        )
        .when(!rows.is_empty(), |this| {
            this.child(div().flex().flex_col().gap(px(8.)).children(rows))
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(c.muted_foreground)
                        .child("Next"),
                )
                .child(next),
        )
}

/// The files to save before settling conflicts in `paths`. A submodule is a
/// repository of its own, which isn't saved file by file.
pub(crate) fn resolution_backup(
    repository: &bonsai_git::Repository,
    paths: &[PathBuf],
) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|path| !repository.is_checked_out_submodule(path))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_to_do_with_a_repository_inside() {
        let nested = NestedRepository {
            path: PathBuf::from("vendor/lib"),
            url: Some("https://example.com/lib.git".into()),
            present: true,
            ..NestedRepository::default()
        };
        assert_eq!(
            nested_detail(&nested, 0),
            "vendor/lib is a repository of its own, so staging leaves it out. Add it as a submodule to record where it comes from: https://example.com/lib.git."
        );
        assert!(can_be_submodule(&nested));
        let staged = NestedRepository {
            staged: true,
            url: None,
            ..nested.clone()
        };
        assert!(nested_detail(&staged, 2).contains("staged as just its current commit"));
        assert!(nested_detail(&staged, 2).contains("unstage it, then add it to .gitignore"));
        assert!(nested_detail(&staged, 2).ends_with("2 more repositories are inside this one."));
        assert!(!can_be_submodule(&staged));
        let unborn = NestedRepository {
            unborn: true,
            ..nested.clone()
        };
        assert!(
            nested_detail(&unborn, 0)
                .ends_with("It has no commits yet, so it can't be a submodule.")
        );
        assert!(!can_be_submodule(&unborn));
        let unpushed = NestedRepository {
            unpushed: true,
            ..nested
        };
        assert!(nested_detail(&unpushed, 1).contains("Push its current commit first"));
    }

    #[test]
    fn flags_unstaged_secrets_files_by_the_purge_scanners_names() {
        for path in [
            ".env",
            "config/.env.production",
            "deploy/id_ed25519",
            "id_rsa",
            "x.p12",
            "service-account-prod.json",
        ] {
            assert!(looks_secret(Group::Untracked, Path::new(path)), "{path}");
            assert!(looks_secret(Group::Unstaged, Path::new(path)), "{path}");
        }
        for path in [
            ".env.example",
            "id_rsa.pub",
            // A Keynote deck and a certificate, not secrets.
            "slides.key",
            "cert.pem",
            "src/environment.rs",
            "README.md",
        ] {
            assert!(!looks_secret(Group::Untracked, Path::new(path)), "{path}");
        }
        // Staged and conflicted rows keep their file icon.
        assert!(!looks_secret(Group::Staged, Path::new(".env")));
        assert!(!looks_secret(Group::Conflicted, Path::new(".env")));
        // Only an untracked file can be ignored instead.
        assert!(secret_tip(Group::Untracked).contains("Ignore it"));
        assert!(secret_tip(Group::Unstaged).contains("Purge it from history"));
    }

    fn change(path: &str, kind: ChangeKind) -> Change {
        Change {
            path: path.into(),
            original_path: None,
            kind,
            submodule: false,
            modes: None,
        }
    }

    #[test]
    fn only_files_edited_in_the_work_tree_can_be_skipped() {
        let tracked = |index, work_tree| ChangeKind::Tracked { index, work_tree };
        let changes = [
            change("local.toml", tracked(None, Some(EntryStatus::Modified))),
            change(
                "staged.rs",
                tracked(Some(EntryStatus::Modified), Some(EntryStatus::Modified)),
            ),
            change("gone.txt", tracked(None, Some(EntryStatus::Deleted))),
            Change {
                submodule: true,
                ..change("vendor/lib", tracked(None, Some(EntryStatus::Modified)))
            },
        ];
        let paths: Vec<PathBuf> = changes.iter().map(|c| c.path.clone()).collect();
        assert_eq!(skippable(&changes, &paths), [PathBuf::from("local.toml")]);
    }

    #[test]
    fn the_tree_nests_folders_under_each_group() {
        let untracked = ChangeKind::Untracked;
        let rows = group_rows(&[
            change("src/ui/a.rs", untracked),
            change("src/b.rs", untracked),
            change("README.md", untracked),
        ]);
        let nodes = tree_nodes(&rows);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].id.as_ref(), "untracked:");
        assert_eq!(nodes[0].label.as_ref(), "Untracked (3)");
        let crate::ui::tree::TreeChildren::Loaded(top) = &nodes[0].children else {
            panic!("the group is a folder");
        };
        let ids: Vec<&str> = top.iter().map(|n| n.id.as_ref()).collect();
        // Folders first, then files; leaves keep the list's row ids.
        assert_eq!(ids, ["untracked:src/", "untracked:README.md"]);
        let mut folders = Vec::new();
        folder_ids(&nodes, &mut folders);
        assert_eq!(
            folders,
            ["untracked:", "untracked:src/", "untracked:src/ui/"]
        );
        let covers = |selected: &str, row: &str| {
            is_covered(
                &HashSet::from([SharedString::from(selected.to_owned())]),
                row,
            )
        };
        assert!(covers("untracked:src/", "untracked:src/ui/a.rs"));
        assert!(covers("untracked:", "untracked:README.md"));
        assert!(!covers("untracked:src/", "untracked:srcx/a.rs"));
        assert!(!covers("untracked:src/b.rs", "untracked:src/b.rs.orig"));
        assert!(!covers("untracked:src", "untracked:src/b.rs"));
        assert!(covers("untracked:src/b.rs", "untracked:src/b.rs"));
    }

    #[test]
    fn ten_thousand_changes_build_quickly() {
        let changes: Vec<Change> = (0..10_000)
            .map(|i| {
                change(
                    &format!("dir{}/sub{}/file{i}.txt", i % 50, i % 7),
                    ChangeKind::Untracked,
                )
            })
            .collect();
        let started = std::time::Instant::now();
        let rows = group_rows(&changes);
        let nodes = tree_nodes(&rows);
        let state = TreeState::new(nodes, []).unwrap();
        state.set_expanded(&"untracked:".into(), true);
        assert_eq!(rows.len(), 10_001);
        // Generous for a debug build on a shared CI runner.
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn groups_rows_and_lists_partly_staged_files_twice() {
        let changes = [
            change(
                "both.rs",
                ChangeKind::Tracked {
                    index: Some(EntryStatus::Modified),
                    work_tree: Some(EntryStatus::Modified),
                },
            ),
            change("new.txt", ChangeKind::Untracked),
            change(
                "gone.rs",
                ChangeKind::Tracked {
                    index: None,
                    work_tree: Some(EntryStatus::Deleted),
                },
            ),
            change(
                "clash.rs",
                ChangeKind::Conflicted(bonsai_git::ConflictKind::BothModified),
            ),
        ];
        let rows = group_rows(&changes);
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_ref()).collect();
        assert_eq!(
            ids,
            [
                "conflicted:",
                "conflicted:clash.rs",
                "staged:",
                "staged:both.rs",
                "unstaged:",
                "unstaged:both.rs",
                "unstaged:gone.rs",
                "untracked:",
                "untracked:new.txt",
            ]
        );
        assert_eq!(rows[4].count, 2);
        assert_eq!(rows[6].status(), Some('D'));
        assert_eq!(rows[8].status(), Some('?'));

        let all = Targets::from_rows(&rows);
        assert_eq!(all.staged, [PathBuf::from("both.rs")]);
        assert_eq!(all.stageable().len(), 4);
        assert_eq!(all.discardable(), 3);
        assert_eq!(
            Targets::from_rows(&rows[3..4]).single(),
            Some(Path::new("both.rs"))
        );
        assert_eq!(Targets::from_rows(&rows[3..7]).single(), None);
    }

    #[test]
    fn discard_dialog_says_what_happens() {
        let targets = Targets {
            unstaged: vec!["a".into(), "b".into()],
            untracked: vec!["c".into()],
            ..Targets::default()
        };
        assert_eq!(
            discard_description(&targets),
            "2 files will go back to the last staged or committed version, and 1 untracked file will be deleted."
        );
    }

    #[test]
    fn describes_operations_for_the_activity_log() {
        assert_eq!(describe("Stage", &["a.rs".into()]), "Stage a.rs");
        assert_eq!(
            describe("Stage", &["a".into(), "b".into()]),
            "Stage 2 files"
        );
    }

    mod view {
        use bonsai_git::{Git, Repository};
        use gpui_kit::TestAppContext;

        use super::super::*;

        #[gpui_kit::test]
        fn counts_lines_filters_and_focuses_the_first_change(cx: &mut TestAppContext) {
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
                git.run(&git.command(full).cwd(dir.path())).unwrap();
            };
            std::fs::create_dir(dir.path().join("src")).unwrap();
            std::fs::write(dir.path().join("src/a.rs"), "one\ntwo\n").unwrap();
            run(&["add", "."]);
            run(&["commit", "-qm", "base"]);
            std::fs::write(dir.path().join("src/a.rs"), "one\nthree\nfour\n").unwrap();
            std::fs::write(dir.path().join("notes.md"), "n").unwrap();
            let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
            let view = cx.new(|cx| ChangesView::new(model.clone(), cx));
            cx.run_until_parked();

            view.read_with(cx, |view, _| {
                let row = view
                    .rows()
                    .iter()
                    .find(|r| r.id.as_ref() == "unstaged:src/a.rs")
                    .unwrap();
                let count = view.line_count(row).unwrap();
                assert_eq!((count.added, count.removed), (2, 1));
                // The first change is shown without a click.
                assert_eq!(
                    view.focused_row().map(|r| r.id.to_string()).as_deref(),
                    Some("unstaged:src/a.rs")
                );
            });

            view.update(cx, |view, cx| view.set_filter("NOTES", cx));
            view.read_with(cx, |view, _| {
                let ids: Vec<&str> = view.rows().iter().map(|r| r.id.as_ref()).collect();
                assert_eq!(ids, ["untracked:", "untracked:notes.md"]);
            });
        }

        #[gpui_kit::test]
        fn toggling_stages_and_unstages_the_selection(cx: &mut TestAppContext) {
            cx.update(crate::ui::theme::init);
            let dir = tempfile::tempdir().unwrap();
            let git = Git::locate(None).unwrap();
            let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
            std::fs::write(dir.path().join("a.txt"), "a").unwrap();
            std::fs::write(dir.path().join("b.txt"), "b").unwrap();
            let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
            let view = cx.new(|cx| ChangesView::new(model.clone(), cx));
            cx.run_until_parked();

            let ids = |view: &ChangesView| {
                view.rows()
                    .iter()
                    .map(|r| r.id.to_string())
                    .collect::<Vec<_>>()
            };
            view.read_with(cx, |view, _| {
                assert_eq!(
                    ids(view),
                    ["untracked:", "untracked:a.txt", "untracked:b.txt"]
                );
            });

            view.update(cx, |view, cx| {
                view.list()
                    .set_selected([ElementId::Name("untracked:a.txt".into())]);
                view.toggle_selection(cx);
            });
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                assert_eq!(
                    ids(view),
                    ["staged:", "staged:a.txt", "untracked:", "untracked:b.txt"]
                );
                // The staged row is a new ID, so the selection is empty again.
                assert!(view.selection().is_empty());
            });

            view.update(cx, |view, cx| {
                view.list()
                    .set_selected([ElementId::Name("staged:a.txt".into())]);
                view.toggle_selection(cx);
            });
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                assert_eq!(view.rows().len(), 3);
            });

            view.update(cx, |view, cx| {
                view.list()
                    .set_selected([ElementId::Name("untracked:b.txt".into())]);
                let targets = view.selection();
                view.discard(targets, cx);
            });
            cx.run_until_parked();
            assert!(!dir.path().join("b.txt").exists());
        }

        #[gpui_kit::test]
        fn a_folder_in_the_tree_stages_everything_under_it(cx: &mut TestAppContext) {
            cx.update(crate::ui::theme::init);
            let dir = tempfile::tempdir().unwrap();
            let git = Git::locate(None).unwrap();
            let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
            std::fs::create_dir_all(dir.path().join("src/ui")).unwrap();
            std::fs::write(dir.path().join("src/ui/a.rs"), "a").unwrap();
            std::fs::write(dir.path().join("src/b.rs"), "b").unwrap();
            std::fs::write(dir.path().join("README.md"), "r").unwrap();
            let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
            let view = cx.new(|cx| ChangesView::new(model.clone(), cx));
            cx.run_until_parked();

            view.update(cx, |view, cx| {
                view.set_tree_mode(true, cx);
                assert!(view.tree_mode());
                assert!(view.tree().is_expanded(&"untracked:".into()));
                let untracked: Vec<String> = view
                    .rows()
                    .iter()
                    .filter(|r| r.change.is_some())
                    .map(|r| r.id.to_string())
                    .collect();
                assert!(untracked.iter().any(|id| id.starts_with("untracked:src/")));
                view.tree().set_selected(["untracked:src/".into()]);
                assert!(
                    view.selection()
                        .untracked
                        .iter()
                        .all(|p| p.starts_with("src"))
                );
                view.toggle_selection(cx);
            });
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                let staged: Vec<String> = view
                    .rows()
                    .iter()
                    .filter(|r| r.group == Group::Staged && r.change.is_some())
                    .map(|r| r.id.to_string())
                    .collect();
                assert_eq!(staged, ["staged:src/b.rs", "staged:src/ui/a.rs"]);
                assert!(view.tree().is_expanded(&"staged:src/ui/".into()));
            });

            // Switching back keeps the selection.
            view.update(cx, |view, cx| {
                view.tree().set_selected(["untracked:README.md".into()]);
                view.set_tree_mode(false, cx);
                assert_eq!(view.selection().untracked, [PathBuf::from("README.md")]);
            });
        }

        #[gpui_kit::test]
        fn conflicts_resolve_with_a_side_and_the_merge_continues(cx: &mut TestAppContext) {
            cx.update(crate::ui::theme::init);
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let git = Git::locate(None).unwrap();
            let repository = Repository::init(&git, root, Some("main")).unwrap();
            let run = |args: &[&str]| {
                git.run(&git.command(args.iter().copied()).cwd(root))
                    .unwrap();
            };
            for (key, value) in [
                ("user.name", "Bonsai"),
                ("user.email", "bonsai@example.com"),
                ("commit.gpgsign", "false"),
            ] {
                run(&["config", key, value]);
            }
            std::fs::write(root.join("a.txt"), "base").unwrap();
            run(&["add", "."]);
            run(&["commit", "-qm", "base"]);
            run(&["switch", "-qc", "topic"]);
            std::fs::write(root.join("a.txt"), "topic").unwrap();
            run(&["commit", "-qam", "topic"]);
            run(&["switch", "-q", "main"]);
            std::fs::write(root.join("a.txt"), "main").unwrap();
            run(&["commit", "-qam", "main"]);
            assert_eq!(
                repository
                    .merge("topic", bonsai_git::MergeMode::Default)
                    .unwrap(),
                bonsai_git::Integration::Conflicts
            );

            let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
            let view = cx.new(|cx| ChangesView::new(model.clone(), cx));
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                assert!(view.rows().iter().any(|r| r.group == Group::Conflicted));
            });
            view.update(cx, |view, cx| {
                view.resolve_with(vec![PathBuf::from("a.txt")], Side::Ours, cx);
            });
            cx.run_until_parked();
            assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "main");
            view.update(cx, |view, cx| {
                view.resolve_operation(OperationAction::Continue, cx);
            });
            cx.run_until_parked();
            model.read_with(cx, |model, _| {
                assert_eq!(model.snapshot().unwrap().operation, None);
            });
        }
    }
}
