//! Files: every tracked file as a folder tree, a file's contents, and the
//! actions on a file (Blame, its History, Purge from History, Reveal).

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use bonsai_git::{FileVersion, GrepQuery, GrepResults, LastChange, Oid};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::component::{ActiveTheme as _, Rope, highlighter::SyntaxHighlighter};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, HighlightStyle,
    Image, ImageFormat, InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _,
    Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled,
    StyledImage as _, StyledText, Subscription, Task, UniformListScrollHandle, WeakEntity, Window,
    div, img, prelude::FluentBuilder as _, px, uniform_list,
};

use crate::{
    activity_panel::ago,
    blame_view::{BlameEvent, BlameView, short_ago},
    file_icon::file_icon,
    repository::{RepositoryEvent, RepositoryModel, UndoHints},
    ui::{
        CodeText as _,
        button::{Button, ButtonSize, ButtonVariant},
        context_menu::context_menu,
        input::{Input, InputEvent, InputState},
        menu::{Menu, MenuItem, MenuState},
        theme::UiTheme,
        tooltip::text_tooltip,
        tree::{Tree, TreeEvent, TreeNode, TreeRow, TreeRowKind, TreeState},
    },
    workspace::title_bar::ghost_trigger,
};

/// Files larger than this show a note instead of their text.
const MAX_BYTES: u64 = 4 * 1024 * 1024;
/// Larger files show without syntax colors, so parsing stays quick.
const MAX_HIGHLIGHT_BYTES: usize = 512 * 1024;
/// A text row's height.
const ROW: f32 = 20.;
/// Matching lines kept from a search of the files' contents.
const MAX_HITS: usize = 2000;
/// A search result row's height.
const HIT_ROW: f32 = 24.;

/// What a search of the files' contents shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchStatus {
    Searching,
    Done(Arc<GrepResults>),
    Failed(SharedString),
}

/// A row of search results: a file, or one of its matching lines (an
/// index into the hits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResultRow {
    File { first: usize, count: usize },
    Hit(usize),
}

fn result_rows(results: &GrepResults) -> Vec<ResultRow> {
    let mut rows = Vec::new();
    let mut index = 0;
    while index < results.hits.len() {
        let path = &results.hits[index].path;
        let count = results.hits[index..]
            .iter()
            .take_while(|hit| &hit.path == path)
            .count();
        rows.push(ResultRow::File {
            first: index,
            count,
        });
        rows.extend((index..index + count).map(ResultRow::Hit));
        index += count;
    }
    rows
}

/// Finds where a search's query matches in a result line, as the search
/// matched it: ignoring case when the query has no capitals, and only
/// whole words when asked. Built once per search.
struct Highlighter {
    found: regex::Regex,
    whole_word: bool,
}

impl Highlighter {
    /// `None` for an empty query, or a pattern Rust's regex can't read
    /// (such as a backreference), which then highlights nothing.
    fn new(query: &GrepQuery) -> Option<Self> {
        if query.text.is_empty() {
            return None;
        }
        let pattern = if query.regex {
            query.text.clone()
        } else {
            regex::escape(&query.text)
        };
        let found = regex::RegexBuilder::new(&pattern)
            .case_insensitive(query.ignores_case())
            .build()
            .ok()?;
        Some(Self {
            found,
            whole_word: query.whole_word,
        })
    }

    fn ranges(&self, text: &str) -> Vec<std::ops::Range<usize>> {
        // Git's word characters are ASCII.
        let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        self.found
            .find_iter(text)
            .map(|found| found.range())
            .filter(|range| !range.is_empty())
            .filter(|range| {
                !self.whole_word
                    || (!word(text[..range.start].chars().next_back())
                        && !word(text[range.end..].chars().next()))
            })
            .collect()
    }
}

/// Where `query` matches in `text`, as [`Highlighter`] finds it.
#[cfg(test)]
fn match_ranges(text: &str, query: &GrepQuery) -> Vec<std::ops::Range<usize>> {
    Highlighter::new(query).map_or_default(|highlighter| highlighter.ranges(text))
}

/// `ranges` in `text` moved to the same text without its first `skipped`
/// bytes, leaving out what falls in them.
fn after_skipping(
    ranges: Vec<std::ops::Range<usize>>,
    skipped: usize,
) -> Vec<std::ops::Range<usize>> {
    ranges
        .into_iter()
        .filter(|range| range.end > skipped)
        .map(|range| range.start.max(skipped) - skipped..range.end - skipped)
        .collect()
}

pub enum FilesEvent {
    /// Purge from History was chosen for this path.
    Purge(PathBuf),
    /// Split into New Repository was chosen for this folder.
    Split(PathBuf),
    /// Move or Rename was chosen for this file or folder.
    Move(PathBuf),
    /// Show the commits that changed this path.
    History(PathBuf),
    /// Blame asked to show this commit in History.
    ShowCommit(Oid),
    /// Blame asked History to search for this text.
    SearchHistory(String),
    /// Show this diff, titled, in the diff pane.
    ShowDiff(bonsai_git::DiffTarget, SharedString),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListStatus {
    /// Not read yet: the list loads when Files first opens.
    Idle,
    Loading,
    Ready,
    Failed(SharedString),
}

/// What the viewer shows for the selected file.
#[derive(Clone)]
pub enum Content {
    Loading,
    Text {
        lines: Arc<Vec<SharedString>>,
        bytes: u64,
    },
    Image {
        image: Arc<Image>,
        bytes: u64,
    },
    Binary {
        bytes: u64,
    },
    TooLarge {
        bytes: u64,
    },
    /// Tracked, but deleted in the work tree.
    Missing,
    Failed(SharedString),
}

/// Whether the shown file is being read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reading {
    Done,
    Now,
    /// A file was edited meanwhile, so read once more.
    ThenAgain,
}

/// A commit, branch or tag whose files Files shows instead of the work tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    /// What Git reads, such as a branch name or a commit hash.
    pub spec: String,
    /// What the header shows.
    pub label: SharedString,
}

pub struct FilesView {
    model: Entity<RepositoryModel>,
    status: ListStatus,
    /// `None` for the work tree.
    revision: Option<Revision>,
    revisions: Entity<MenuState>,
    paths: Arc<Vec<PathBuf>>,
    /// Tracked paths that differ only in case, in groups.
    collisions: Vec<Vec<PathBuf>>,
    tree: TreeState,
    filter: Option<(Entity<InputState>, Subscription)>,
    filter_text: String,
    /// The box searches the files' contents instead of their names.
    search_contents: bool,
    /// The search reads the box as a regular expression.
    search_regex: bool,
    /// The search only matches whole words.
    search_whole_word: bool,
    search: Option<SearchStatus>,
    /// Marks where the shown results' query matches.
    search_highlighter: Option<Arc<Highlighter>>,
    search_generation: u64,
    results_scroll: UniformListScrollHandle,
    /// The line a search result points at, highlighted in the viewer.
    goto_line: Option<usize>,
    reading: Reading,
    /// The file the viewer shows.
    selected: Option<PathBuf>,
    content: Option<Content>,
    syntax: Option<Arc<Syntax>>,
    blame: Option<(Entity<BlameView>, Subscription)>,
    /// The folder the context menu is for, when a folder row has focus.
    menu_folder: Option<PathBuf>,
    menu: Entity<MenuState>,
    scroll: UniformListScrollHandle,
    generation: u64,
    list_generation: u64,
    /// Ignores a tree built for paths or a filter that have since changed.
    tree_generation: u64,
    /// Builds the tree off the main thread; `None` once it is shown.
    tree_task: Option<Task<()>>,
    /// The filter the shown tree was built with, `None` before the first
    /// build, so an empty tree says why while a newer build is pending.
    tree_filter: Option<String>,
    /// A file to show once the list has loaded.
    pending_reveal: Option<PathBuf>,
    /// The commit that last changed each file and folder, keyed as the
    /// tree keys them, filled in as `git log` finds them.
    /// In chunks as found, so a batch never copies what came before; a
    /// later chunk wins.
    last_changes: Vec<Arc<LastChanges>>,
    /// The commit `last_changes` is for, and the walk filling them in.
    last_changes_at: Option<String>,
    /// The commit the chunks fully describe, once a walk for it is done:
    /// only then can a later walk just lay new commits over them.
    last_changes_complete: Option<String>,
    last_changes_walk: Option<StopOnDrop>,
    _events: Subscription,
}

impl EventEmitter<FilesEvent> for FilesView {}

/// The folder tree of `paths`: a folder's id is its path with a trailing
/// slash, a file's id is its path.
#[must_use]
pub fn file_tree(paths: &[PathBuf], filter: &str) -> Vec<TreeNode> {
    #[derive(Default)]
    struct Dir {
        dirs: BTreeMap<String, Dir>,
        files: Vec<(String, String)>,
    }
    fn nodes(prefix: &str, dir: Dir) -> Vec<TreeNode> {
        let mut out: Vec<TreeNode> = dir
            .dirs
            .into_iter()
            .map(|(name, child)| {
                let id = format!("{prefix}{name}/");
                let children = nodes(&id, child);
                TreeNode::folder(id, name, children)
            })
            .collect();
        out.extend(
            dir.files
                .into_iter()
                .map(|(id, name)| TreeNode::leaf(id, name)),
        );
        out
    }
    let needle = filter.trim().to_lowercase();
    let mut root = Dir::default();
    for path in paths {
        let text = path.to_string_lossy();
        if !needle.is_empty() && !text.to_lowercase().contains(&needle) {
            continue;
        }
        let mut parts: Vec<&str> = text.split('/').collect();
        let name = parts.pop().unwrap_or_default();
        let mut dir = &mut root;
        for part in parts {
            dir = dir.dirs.entry(part.to_owned()).or_default();
        }
        dir.files.push((text.clone().into_owned(), name.to_owned()));
    }
    nodes("", root)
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

fn image_format(path: &Path) -> Option<ImageFormat> {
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

/// Reads a work tree file for the viewer.
#[must_use]
pub fn read_content(absolute: &Path) -> Content {
    let metadata = match std::fs::metadata(absolute) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Content::Missing,
        Err(error) => return Content::Failed(error.to_string().into()),
    };
    let bytes = metadata.len();
    if bytes > MAX_BYTES {
        return Content::TooLarge { bytes };
    }
    match std::fs::read(absolute) {
        Ok(data) => classify(absolute, data),
        Err(error) => Content::Failed(error.to_string().into()),
    }
}

/// What `data`, the contents of `path`, shows as.
#[must_use]
pub fn classify(path: &Path, data: Vec<u8>) -> Content {
    let bytes = data.len() as u64;
    if bytes > MAX_BYTES {
        return Content::TooLarge { bytes };
    }
    if let Some(format) = image_format(path) {
        return Content::Image {
            image: Arc::new(Image::from_bytes(format, data)),
            bytes,
        };
    }
    // Git's own test: a NUL in the first 8000 bytes means binary.
    if data.iter().take(8000).any(|&b| b == 0) {
        return Content::Binary { bytes };
    }
    let text = String::from_utf8_lossy(&data);
    let lines = text
        .lines()
        .map(|line| SharedString::from(line.replace('\t', "    ")))
        .collect();
    Content::Text {
        lines: Arc::new(lines),
        bytes,
    }
}

/// "12.3 KB".
#[must_use]
pub fn byte_size(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let value = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} bytes")
    } else if value < 1024. * 1024. {
        format!("{:.1} KB", value / 1024.)
    } else if value < 1024. * 1024. * 1024. {
        format!("{:.1} MB", value / 1024. / 1024.)
    } else {
        format!("{:.1} GB", value / 1024. / 1024. / 1024.)
    }
}

/// A parsed file, colored line by line as rows show.
pub struct Syntax {
    highlighter: SyntaxHighlighter,
    /// Where each line starts in the parsed text.
    starts: Vec<usize>,
}

/// The grammar for `path`, by its name or extension.
#[must_use]
pub fn language(path: &Path) -> &'static str {
    let name = path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().to_lowercase());
    match name.as_str() {
        "makefile" | "gnumakefile" => return "make",
        "cmakelists.txt" => return "cmake",
        _ => {}
    }
    match name.rsplit_once('.').map(|(_, extension)| extension) {
        Some("rs") => "rust",
        Some("js" | "jsx" | "mjs" | "cjs") => "javascript",
        Some("ts" | "mts" | "cts") => "typescript",
        Some("tsx") => "tsx",
        Some("py" | "pyi") => "python",
        Some("rb") => "ruby",
        Some("go") => "go",
        Some("swift") => "swift",
        Some("c" | "h") => "c",
        Some("cc" | "cpp" | "cxx" | "hpp" | "hxx") => "cpp",
        Some("cs") => "csharp",
        Some("java") => "java",
        Some("kt" | "kts") => "kotlin",
        Some("scala") => "scala",
        Some("css" | "scss") => "css",
        Some("html" | "htm") => "html",
        Some("json" | "jsonc") => "json",
        Some("toml") => "toml",
        Some("yaml" | "yml") => "yaml",
        Some("md" | "mdx") => "markdown",
        Some("sh" | "bash" | "zsh") => "bash",
        Some("sql") => "sql",
        Some("lua") => "lua",
        Some("php") => "php",
        Some("ex" | "exs") => "elixir",
        Some("zig") => "zig",
        Some("proto") => "proto",
        Some("graphql" | "gql") => "graphql",
        Some("svelte") => "svelte",
        Some("astro") => "astro",
        Some("diff" | "patch") => "diff",
        _ => "text",
    }
}

/// Parses `lines` as `path`'s language, or `None` for plain text and large
/// files.
#[must_use]
pub fn parse_syntax(path: &Path, lines: &[SharedString]) -> Option<Syntax> {
    let language = language(path);
    if language == "text" {
        return None;
    }
    let mut text = String::new();
    let mut starts = Vec::with_capacity(lines.len());
    for line in lines {
        starts.push(text.len());
        text.push_str(line);
        text.push('\n');
        if text.len() > MAX_HIGHLIGHT_BYTES {
            return None;
        }
    }
    let mut highlighter = SyntaxHighlighter::new(language);
    highlighter.update(None, &Rope::from(text.as_str()), None);
    Some(Syntax {
        highlighter,
        starts,
    })
}

impl FilesView {
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        let events = cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
            if matches!(event, RepositoryEvent::FilesEdited)
                && this.status != ListStatus::Idle
                && this.revision.is_none()
            {
                if this.reading == Reading::Done {
                    this.reload_content(cx);
                } else {
                    this.reading = Reading::ThenAgain;
                }
            }
            if !matches!(event, RepositoryEvent::SnapshotChanged) {
                return;
            }
            this.rebuild_revisions(cx);
            if this.status != ListStatus::Idle {
                this.load(cx);
                this.reload_content(cx);
            }
        });
        let tree = TreeState::new(Vec::new(), []).expect("an empty tree has no duplicates");
        Self {
            model,
            status: ListStatus::Idle,
            revision: None,
            revisions: cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(260.))),
            paths: Arc::default(),
            collisions: Vec::new(),
            tree,
            filter: None,
            filter_text: String::new(),
            search_contents: false,
            search_regex: false,
            search_whole_word: false,
            search: None,
            search_highlighter: None,
            search_generation: 0,
            results_scroll: UniformListScrollHandle::new(),
            goto_line: None,
            reading: Reading::Done,
            selected: None,
            content: None,
            syntax: None,
            blame: None,
            menu_folder: None,
            menu: cx.new(|cx| MenuState::new(Vec::new(), cx)),
            scroll: UniformListScrollHandle::new(),
            generation: 0,
            list_generation: 0,
            tree_generation: 0,
            tree_task: None,
            tree_filter: None,
            pending_reveal: None,
            last_changes: Vec::new(),
            last_changes_at: None,
            last_changes_complete: None,
            last_changes_walk: None,
            _events: events,
        }
    }

    /// Reads the file list the first time Files opens.
    pub fn activate(&mut self, cx: &mut Context<Self>) {
        if self.status == ListStatus::Idle {
            self.rebuild_revisions(cx);
            self.load(cx);
        }
    }

    #[must_use]
    pub fn status(&self) -> &ListStatus {
        &self.status
    }

    #[must_use]
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    #[must_use]
    pub fn tree(&self) -> &TreeState {
        &self.tree
    }

    #[must_use]
    pub fn selected(&self) -> Option<&PathBuf> {
        self.selected.as_ref()
    }

    #[must_use]
    pub fn content(&self) -> Option<&Content> {
        self.content.as_ref()
    }

    #[must_use]
    pub fn blame_view(&self) -> Option<&Entity<BlameView>> {
        self.blame.as_ref().map(|(view, _)| view)
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.list_generation += 1;
        let generation = self.list_generation;
        if self.status != ListStatus::Ready {
            self.status = ListStatus::Loading;
        }
        let repository = self.model.read(cx).repository().clone();
        let rev = self.revision.as_ref().map(|r| r.spec.clone());
        let task = cx.background_spawn(async move {
            let commit = repository.commit_of(rev.as_deref().unwrap_or("HEAD"));
            repository.files_at(rev.as_deref()).map(|paths| {
                let collisions = bonsai_git::case_collisions(&paths);
                (paths, collisions, commit)
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.list_generation != generation {
                    return;
                }
                match result {
                    Ok((paths, collisions, commit)) => {
                        this.paths = Arc::new(paths);
                        this.collisions = collisions;
                        this.load_last_changes(commit, cx);
                        this.status = ListStatus::Ready;
                        // A pending reveal waits for the tree.
                        this.sync(cx);
                        if this.search_contents {
                            this.run_search(cx);
                        }
                    }
                    Err(error) => this.status = ListStatus::Failed(error.to_string().into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Finds the commit that last changed each file and folder of
    /// `commit`, unless they are already for it, showing them as found.
    /// After a commit that descends from the last one, such as a new
    /// commit or a pull, only the new commits are walked; otherwise the
    /// old ages stay until the new ones come.
    fn load_last_changes(&mut self, commit: Option<String>, cx: &mut Context<Self>) {
        if commit == self.last_changes_at {
            return;
        }
        // Stops the walk for the old commit.
        self.last_changes_walk = None;
        self.last_changes_at.clone_from(&commit);
        let previous = self.last_changes_complete.clone();
        let Some(commit) = commit else {
            self.last_changes.clear();
            self.last_changes_complete = None;
            return;
        };
        let cancel = bonsai_git::CancelToken::new();
        self.last_changes_walk = Some(StopOnDrop(cancel.clone()));
        let repository = self.model.read(cx).repository().clone();
        let (sender, mut walk) = futures::channel::mpsc::unbounded();
        cx.background_spawn({
            let cancel = cancel.clone();
            async move {
                let since = previous.filter(|previous| repository.descends_from(&commit, previous));
                if since.is_none() {
                    let _ = sender.unbounded_send(Walk::Anew);
                }
                let result =
                    repository.last_changes(Some(&commit), since.as_deref(), &cancel, |batch| {
                        let _ = sender.unbounded_send(Walk::Found(batch));
                    });
                let _ = sender.unbounded_send(Walk::Done(result.is_ok()));
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let mut anew = false;
            let mut overlay = true;
            while let Some(step) = futures::StreamExt::next(&mut walk).await {
                if cancel.is_cancelled() {
                    return;
                }
                let _ = this.update(cx, |this, cx| {
                    match step {
                        Walk::Anew => {
                            anew = true;
                            overlay = false;
                            // No longer what the chunks describe.
                            this.last_changes_complete = None;
                        }
                        Walk::Found(batch) => {
                            if std::mem::take(&mut anew) {
                                this.last_changes.clear();
                            }
                            // Laid over older results, a merge can bring in
                            // a change older than the one already shown.
                            let chunk: LastChanges = batch
                                .into_iter()
                                .filter(|(key, change)| {
                                    !overlay
                                        || last_change_in(&this.last_changes, key)
                                            .is_none_or(|shown| shown.time <= change.time)
                                })
                                .collect();
                            this.last_changes.push(Arc::new(chunk));
                        }
                        Walk::Done(ok) => {
                            if anew {
                                this.last_changes.clear();
                            }
                            if ok {
                                this.last_changes_complete = this.last_changes_at.clone();
                            } else {
                                // Tried again, anew, at the next load.
                                this.last_changes_at = None;
                                this.last_changes_complete = None;
                            }
                            this.compact_last_changes();
                            this.last_changes_walk = None;
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Merges the chunks into one, once a walk is done.
    fn compact_last_changes(&mut self) {
        if self.last_changes.len() <= 1 {
            return;
        }
        let mut all = LastChanges::new();
        for chunk in self.last_changes.drain(..) {
            all.extend(Arc::try_unwrap(chunk).unwrap_or_else(|shared| (*shared).clone()));
        }
        self.last_changes.push(Arc::new(all));
    }

    /// The commit that last changed `path`, once found.
    #[must_use]
    pub fn last_change(&self, path: &Path) -> Option<&Arc<LastChange>> {
        last_change_in(&self.last_changes, path.to_string_lossy().as_ref())
    }

    /// Rebuilds the tree from the paths and the filter. With 100,000 paths
    /// a build takes tens of milliseconds, so it runs in the background and
    /// only the newest one is shown.
    fn sync(&mut self, cx: &mut Context<Self>) {
        self.tree_generation += 1;
        let generation = self.tree_generation;
        let paths = self.paths.clone();
        let filter = self.filter_text.clone();
        let build = cx.background_spawn(async move {
            let nodes = file_tree(&paths, &filter);
            let mut folders = Vec::new();
            if !filter.trim().is_empty() {
                folder_ids(&nodes, &mut folders);
            }
            (nodes, folders, filter)
        });
        self.tree_task = Some(cx.spawn(async move |this, cx| {
            let (nodes, mut folders, filter) = build.await;
            let unfiltered = filter.trim().is_empty();
            let _ = this.update(cx, |this, cx| {
                if this.tree_generation != generation {
                    return;
                }
                this.tree_task = None;
                this.tree_filter = Some(filter);
                // Open the top folders when there are only a few.
                if unfiltered && this.tree.visible_len() == 0 && nodes.len() <= 3 {
                    folders.extend(nodes.iter().map(|node| node.id.clone()));
                }
                let _ = this.tree.replace_nodes(nodes);
                this.tree.expand_folders(folders);
                if this.status == ListStatus::Ready
                    && let Some(path) = this.pending_reveal.take()
                {
                    this.reveal(&path, cx);
                }
                cx.notify();
            });
        }));
    }

    /// Shows only the paths that contain `text`.
    pub fn set_filter(&mut self, text: &str, cx: &mut Context<Self>) {
        if self.filter_text != text {
            text.clone_into(&mut self.filter_text);
            self.sync(cx);
        }
    }

    #[must_use]
    pub fn search(&self) -> Option<&SearchStatus> {
        self.search.as_ref()
    }

    /// Switches the box between filtering names and searching contents.
    pub fn set_search_contents(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_contents == on {
            return;
        }
        self.search_contents = on;
        let filter = self.ensure_filter(window, cx);
        filter.update(cx, |input, cx| {
            input.set_placeholder(
                if on {
                    "Search file contents"
                } else {
                    "Filter files"
                },
                window,
                cx,
            );
            input.focus(window, cx);
        });
        if on {
            // The names stay unfiltered while the box searches contents.
            self.set_filter_text(String::new(), cx);
            self.run_search(cx);
        } else {
            self.search = None;
            self.goto_line = None;
            let text = filter.read(cx).value().to_string();
            self.set_filter_text(text, cx);
        }
        cx.notify();
    }

    fn set_filter_text(&mut self, text: String, cx: &mut Context<Self>) {
        if self.filter_text != text {
            self.filter_text = text;
            self.sync(cx);
        }
    }

    /// The text in the box.
    fn query(&self, cx: &gpui_kit::App) -> String {
        self.filter
            .as_ref()
            .map_or_default(|(input, _)| input.read(cx).value().to_string())
    }

    /// What the box searches the files' contents for.
    fn grep_query(&self, cx: &gpui_kit::App) -> GrepQuery {
        GrepQuery {
            text: self.query(cx),
            regex: self.search_regex,
            whole_word: self.search_whole_word,
        }
    }

    /// Reads the box as a regular expression, or as plain text, and
    /// searches again.
    pub fn set_search_regex(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.search_regex != on {
            self.search_regex = on;
            self.run_search(cx);
        }
    }

    /// Matches only whole words, or any text, and searches again.
    pub fn set_search_whole_word(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.search_whole_word != on {
            self.search_whole_word = on;
            self.run_search(cx);
        }
    }

    /// Searches once typing pauses, so a half-typed pattern neither
    /// starts a search nor shows an error.
    fn run_search_soon(&mut self, cx: &mut Context<Self>) {
        self.search_generation += 1;
        let generation = self.search_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(200))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.search_generation == generation {
                    this.run_search(cx);
                }
            });
        })
        .detach();
    }

    /// Searches the files' contents for the text in the box.
    pub fn run_search(&mut self, cx: &mut Context<Self>) {
        self.search_generation += 1;
        let generation = self.search_generation;
        let query = self.grep_query(cx);
        if query.text.trim().is_empty() {
            self.search = None;
            cx.notify();
            return;
        }
        self.search = Some(SearchStatus::Searching);
        let highlighter = Highlighter::new(&query).map(Arc::new);
        let repository = self.model.read(cx).repository().clone();
        let rev = self.revision.as_ref().map(|r| r.spec.clone());
        let task = cx
            .background_spawn(async move { repository.grep_for(&query, rev.as_deref(), MAX_HITS) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.search_generation != generation {
                    return;
                }
                this.search_highlighter = highlighter;
                this.search = Some(match result {
                    Ok(results) => SearchStatus::Done(Arc::new(results)),
                    Err(error) => SearchStatus::Failed(error.to_string().into()),
                });
                this.results_scroll = UniformListScrollHandle::new();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Shows a search result's file in the viewer at its line.
    pub fn open_hit(&mut self, path: &Path, line: usize, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(path) {
            self.goto_line = Some(line);
            self.scroll_to_goto_line();
            cx.notify();
        } else {
            self.reveal(path, cx);
            // After revealing, which clears it; the line scrolls into view
            // once the file is read.
            self.goto_line = Some(line);
        }
    }

    fn scroll_to_goto_line(&self) {
        if let Some(line) = self.goto_line {
            self.scroll
                .scroll_to_item(line.saturating_sub(1), ScrollStrategy::Center);
        }
    }

    #[cfg(test)]
    pub(crate) fn filter_text(&self) -> &str {
        &self.filter_text
    }

    /// Puts the keyboard in the filter box, its text selected.
    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.ensure_filter(window, cx);
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    }

    fn ensure_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some((input, _)) = &self.filter {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter files"));
        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                if this.search_contents {
                    this.run_search_soon(cx);
                } else {
                    let text = input.read(cx).value().to_string();
                    this.set_filter(&text, cx);
                }
            }
        });
        self.filter = Some((input.clone(), subscription));
        input
    }

    /// Shows `path` in the viewer, or nothing for `None` or a folder.
    pub fn select(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.selected == path {
            return;
        }
        self.selected = path;
        self.goto_line = None;
        self.blame = None;
        self.scroll = UniformListScrollHandle::new();
        self.content = None;
        self.syntax = None;
        self.reload_content(cx);
        self.rebuild_menu(cx);
    }

    /// Selects `path` in the tree, opening its folders, and shows it.
    /// Shows `path` as it is in the work tree, once the list has loaded.
    pub fn show_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.set_revision(None, cx);
        if self.status == ListStatus::Ready && self.tree_task.is_none() {
            self.reveal(path, cx);
        } else {
            self.pending_reveal = Some(path.to_path_buf());
        }
    }

    pub fn reveal(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.tree_task.is_some() {
            // The shown tree is about to be replaced: show the file now and
            // select it in the new tree once it lands.
            self.pending_reveal = Some(path.to_path_buf());
            self.select(Some(path.to_path_buf()), cx);
            return;
        }
        let id: SharedString = path.to_string_lossy().into_owned().into();
        self.tree.reveal(&id);
        self.tree.set_selected([id]);
        self.select(Some(path.to_path_buf()), cx);
    }

    fn reload_content(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.reading = Reading::Done;
        let Some(path) = self.selected.clone() else {
            self.content = None;
            cx.notify();
            return;
        };
        self.reading = Reading::Now;
        if self.content.is_none() {
            self.content = Some(Content::Loading);
        }
        let repository = self.model.read(cx).repository().clone();
        let absolute = repository.root().join(&path);
        let rev = self.revision.as_ref().map(|r| r.spec.clone());
        let task = cx.background_spawn(async move {
            let content = match rev {
                None => read_content(&absolute),
                Some(rev) => match repository.file_version(&path, &FileVersion::Commit(rev)) {
                    Ok(Some(data)) => classify(&absolute, data),
                    Ok(None) => Content::Missing,
                    Err(error) => Content::Failed(error.to_string().into()),
                },
            };
            let syntax = match &content {
                Content::Text { lines, .. } => parse_syntax(&absolute, lines).map(Arc::new),
                _ => None,
            };
            (content, syntax)
        });
        cx.spawn(async move |this, cx| {
            let (content, syntax) = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    let reading = std::mem::replace(&mut this.reading, Reading::Done);
                    let before = this.content.replace(content);
                    this.syntax = syntax;
                    // Once: a later edit leaves the reader's place.
                    if matches!(before, Some(Content::Loading)) {
                        this.scroll_to_goto_line();
                    }
                    cx.notify();
                    if reading == Reading::ThenAgain {
                        this.reload_content(cx);
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn focused_path(&self) -> Option<PathBuf> {
        let id = self
            .tree
            .focused()
            .or_else(|| self.tree.selected().into_iter().next())?;
        (!id.ends_with('/')).then(|| PathBuf::from(id.as_ref()))
    }

    /// The focused folder row, as a path without its trailing `/`.
    fn focused_folder(&self) -> Option<PathBuf> {
        let id = self.tree.focused()?;
        id.strip_suffix('/').map(PathBuf::from)
    }

    /// The context menu for a folder row.
    fn folder_actions(&self, folder: &Path, cx: &Context<Self>) -> Vec<MenuItem> {
        let this = cx.entity().downgrade();
        let copy = folder.to_string_lossy().into_owned();
        let reveal = self.model.read(cx).repository().root().join(folder);
        let split = folder.to_path_buf();
        let moved = folder.to_path_buf();
        let at_work_tree = self.revision.is_none();
        let mut items = vec![
            MenuItem::new("files.folder.copy-path", "Copy Path")
                .icon(LucideIcon::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                }),
            MenuItem::new("files.folder.reveal", "Show in Finder")
                .icon(LucideIcon::FolderOpen)
                .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
            MenuItem::new("files.folder.split", "Split into New Repository…")
                .icon(LucideIcon::FolderOutput)
                .description("A repository with just this folder's history")
                .on_click({
                    let this = this.clone();
                    move |_, _, cx| {
                        let path = split.clone();
                        let _ = this.update(cx, |_, cx| cx.emit(FilesEvent::Split(path)));
                    }
                }),
        ];
        if at_work_tree {
            items.insert(
                2,
                MenuItem::new("files.folder.move", "Move or Rename\u{2026}")
                    .icon(LucideIcon::FolderInput)
                    .on_click(move |_, _, cx| {
                        let path = moved.clone();
                        let _ = this.update(cx, |_, cx| cx.emit(FilesEvent::Move(path)));
                    }),
            );
        }
        items
    }

    /// Opens Blame for the shown file, or closes it.
    pub fn toggle_blame(&mut self, cx: &mut Context<Self>) {
        if self.blame.take().is_some() {
            cx.notify();
            return;
        }
        let Some(path) = self.selected.clone() else {
            return;
        };
        let model = self.model.clone();
        let rev = self.revision.as_ref().map(|r| Oid::new(r.spec.clone()));
        let view = cx.new(|cx| BlameView::new(&model, path, rev, cx).close_label("Show File"));
        let events = cx.subscribe(&view, |this, _, event: &BlameEvent, cx| match event {
            BlameEvent::Close => {
                this.blame = None;
                cx.notify();
            }
            BlameEvent::ShowCommit(oid) => cx.emit(FilesEvent::ShowCommit(oid.clone())),
            BlameEvent::SearchHistory(text) => cx.emit(FilesEvent::SearchHistory(text.clone())),
        });
        self.blame = Some((view, events));
        cx.notify();
    }

    fn actions(&self, cx: &Context<Self>) -> Vec<MenuItem> {
        if let Some(folder) = &self.menu_folder {
            return self.folder_actions(folder, cx);
        }
        let Some(path) = self.selected.clone() else {
            return Vec::new();
        };
        let this = cx.entity().downgrade();
        let absolute = self.model.read(cx).repository().root().join(&path);
        let emit = |this: &WeakEntity<Self>, event: fn(PathBuf) -> FilesEvent, path: &PathBuf| {
            let this = this.clone();
            let path = path.clone();
            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
                let _ = this.update(cx, |_, cx| cx.emit(event(path.clone())));
            }
        };
        let copy = path.to_string_lossy().into_owned();
        let reveal = absolute.clone();
        let at_work_tree = self.revision.is_none();
        let mut items = vec![
            MenuItem::new("files.blame", "Blame")
                .icon(LucideIcon::ScrollText)
                .on_click({
                    let this = this.clone();
                    move |_, _, cx| {
                        let _ = this.update(cx, Self::toggle_blame);
                    }
                }),
            MenuItem::new("files.history", "Show History")
                .icon(LucideIcon::FileClock)
                .on_click(emit(&this, FilesEvent::History, &path)),
            MenuItem::new("files.find-version", "Find Commits with This Version")
                .icon(LucideIcon::FileSearch)
                .description("Commits where this exact content appeared or disappeared")
                .on_click({
                    let this = this.clone();
                    let path = path.clone();
                    move |_, _, cx| {
                        let path = path.clone();
                        let _ = this.update(cx, |view, cx| view.find_version(path, cx));
                    }
                }),
            MenuItem::new("files.copy-path", "Copy Path")
                .icon(LucideIcon::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                }),
        ];
        if at_work_tree {
            items.push(
                MenuItem::new("files.move", "Move or Rename\u{2026}")
                    .icon(LucideIcon::FileInput)
                    .on_click(emit(&this, FilesEvent::Move, &path)),
            );
            let untrack = path.clone();
            items.push(
                MenuItem::new("files.stop-tracking", "Stop Tracking and Ignore")
                    .icon(LucideIcon::EyeOff)
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let path = untrack.clone();
                            let _ = this.update(cx, |view, cx| view.stop_tracking(path, cx));
                        }
                    }),
            );
            if let Some(snapshot) = self.model.read(cx).snapshot() {
                let skipped = snapshot.skipped.contains(&path);
                // Staged or untracked files can't be skipped.
                let skippable = snapshot.changes.iter().all(|change| {
                    change.path != path
                        || change.kind
                            == bonsai_git::ChangeKind::Tracked {
                                index: None,
                                work_tree: Some(bonsai_git::EntryStatus::Modified),
                            }
                });
                if skipped || skippable {
                    let target = path.clone();
                    items.push(
                        MenuItem::new(
                            "files.skip",
                            if skipped {
                                "Track Changes Again"
                            } else {
                                "Skip Changes"
                            },
                        )
                        .icon(if skipped {
                            LucideIcon::Eye
                        } else {
                            LucideIcon::EyeOff
                        })
                        .description(if skipped {
                            "Your edits show in Changes again"
                        } else {
                            "Keeps your edits on disk but out of Changes and commits"
                        })
                        .on_click({
                            let this = this.clone();
                            move |_, _, cx| {
                                let path = target.clone();
                                let _ = this.update(cx, |view, cx| {
                                    view.set_skipped(path, !skipped, cx);
                                });
                            }
                        }),
                    );
                }
            }
            let repository = self.model.read(cx).repository();
            if repository
                .lfs_tracked()
                .is_ok_and(|patterns| !patterns.is_empty())
            {
                let lock = path.clone();
                items.push(
                    MenuItem::new("files.lfs-lock", "Lock with Git LFS")
                        .icon(LucideIcon::Lock)
                        .on_click({
                            let this = this.clone();
                            move |_, _, cx| {
                                let path = lock.clone();
                                let _ = this.update(cx, |view, cx| view.lock_with_lfs(path, cx));
                            }
                        }),
                );
            }
            items.push(
                MenuItem::new("files.reveal", "Show in Finder")
                    .icon(LucideIcon::FolderOpen)
                    .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
            );
            items.push(
                MenuItem::new("files.open", "Open in Default App")
                    .icon(LucideIcon::ExternalLink)
                    .on_click(move |_, _, cx| cx.open_with_system(&absolute)),
            );
        }
        if let Some(revision) = &self.revision {
            let (spec, label) = (revision.spec.clone(), revision.label.clone());
            let compared = path.clone();
            items.push(
                MenuItem::new("files.compare-work-tree", "Compare with Work Tree")
                    .icon(LucideIcon::GitCompareArrows)
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let target = bonsai_git::DiffTarget::WorkTreeSince {
                                from: Oid::new(spec.clone()),
                                paths: vec![compared.clone()],
                            };
                            let title = SharedString::from(format!(
                                "{} since {label}",
                                compared.to_string_lossy()
                            ));
                            let _ = this.update(cx, |_, cx| {
                                cx.emit(FilesEvent::ShowDiff(target, title));
                            });
                        }
                    }),
            );
            let spec = revision.spec.clone();
            let restore = path.clone();
            items.push(
                MenuItem::new("files.restore", "Restore This Version")
                    .icon(LucideIcon::ArchiveArrowUp)
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let (spec, path) = (spec.clone(), restore.clone());
                            let _ = this.update(cx, |view, cx| view.restore(spec, path, cx));
                        }
                    }),
            );
        }
        let snapshot = self.model.read(cx).snapshot();
        let web = snapshot.and_then(|s| crate::web::repository_web(s, cx));
        let revision = match &self.revision {
            Some(revision) => Some(revision.spec.clone()),
            None => snapshot.and_then(crate::web::work_tree_revision),
        };
        if let (Some(web), Some(revision)) = (web, revision) {
            let url = web.file(&revision, &path.to_string_lossy(), None);
            items.push(
                MenuItem::new("files.open-web", web.open_label())
                    .icon(LucideIcon::Globe)
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        items.push(
            MenuItem::new("files.purge", "Purge from History…")
                .icon(LucideIcon::Eraser)
                .on_click(emit(&this, FilesEvent::Purge, &path)),
        );
        // At a past revision the file may not be in the work tree.
        if at_work_tree {
            items.extend(crate::custom_commands::submenu(
                crate::custom_commands::CommandTarget::File,
                &crate::custom_commands::CommandSubject::File(path.to_string_lossy().into_owned()),
                &self.model.downgrade(),
                cx,
            ));
        }
        items
    }

    /// Locks `path` on the LFS server, so others can't push changes to it
    /// until it's unlocked in Repository Settings.
    pub fn lock_with_lfs(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let path = path.to_string_lossy().into_owned();
        let name = format!("Lock {path}");
        self.model.update(cx, |model, cx| {
            model.run_network(name, move |repository, _, _| repository.lfs_lock(&path), cx);
        });
    }

    /// Removes `path` from the index and adds it to `.gitignore`, keeping
    /// the file. Changes shows the staged removal, ready to commit.
    /// Makes Git skip, or stop skipping, the changes to `path`
    /// (CONTEXT.md: Skipped file).
    pub fn set_skipped(&mut self, path: PathBuf, skip: bool, cx: &mut Context<Self>) {
        let name = format!(
            "{} changes to {}",
            if skip { "Skip" } else { "Track" },
            path.to_string_lossy()
        );
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.set_skipped(&[path], skip),
                cx,
            );
        });
    }

    /// Searches History for the commits that added or removed this exact
    /// version of `path`, under any name: the one shown, or the work
    /// tree's. If Git can't name the version, shows the file's history.
    pub fn find_version(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let revision = self.revision.as_ref().map(|r| r.spec.clone());
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn({
                    let path = path.clone();
                    async move { repository.file_version_id(revision.as_deref(), &path) }
                })
                .await;
            let _ = this.update(cx, |_, cx| match found {
                Ok(oid) if !oid.is_empty() => {
                    cx.emit(FilesEvent::SearchHistory(format!("object:{oid}")));
                }
                _ => cx.emit(FilesEvent::History(path)),
            });
        })
        .detach();
    }

    pub fn stop_tracking(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let name = format!("Stop tracking {}", path.to_string_lossy());
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.stop_tracking(&[path]),
                cx,
            );
        });
    }

    /// Puts `path` in the work tree back to how `revision` has it. The
    /// current file is saved first, so ⌘Z brings it back.
    pub fn restore(&mut self, revision: String, path: PathBuf, cx: &mut Context<Self>) {
        let name = format!("Restore {}", path.to_string_lossy());
        let hints = UndoHints {
            backup: vec![path.clone()],
            reset: None,
            irreversible: false,
        };
        self.model.update(cx, |model, cx| {
            model.run_with(
                name,
                hints,
                move |repository| repository.restore_from(&revision, &[path]),
                cx,
            );
        });
    }

    #[must_use]
    pub fn revision(&self) -> Option<&Revision> {
        self.revision.as_ref()
    }

    /// Shows `revision`'s files, or the work tree's for `None`, keeping
    /// the selected path when it is there too.
    pub fn set_revision(&mut self, revision: Option<Revision>, cx: &mut Context<Self>) {
        if self.revision == revision {
            self.activate(cx);
            return;
        }
        self.revision = revision;
        self.status = ListStatus::Loading;
        self.blame = None;
        self.content = None;
        self.syntax = None;
        self.load(cx);
        self.reload_content(cx);
        self.rebuild_menu(cx);
        self.rebuild_revisions(cx);
    }

    /// The revision menu: the work tree, then branches and tags.
    fn rebuild_revisions(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let pick = |revision: Option<Revision>| {
            let this = this.clone();
            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
                let revision = revision.clone();
                let _ = this.update(cx, |view, cx| view.set_revision(revision, cx));
            }
        };
        let current = self.revision.as_ref().map(|r| r.spec.clone());
        let mut items = vec![
            MenuItem::new("files.rev.work-tree", "Work Tree")
                .icon(LucideIcon::HardDrive)
                .checked(current.is_none())
                .on_click(pick(None)),
        ];
        if let Some(snapshot) = self.model.read(cx).snapshot() {
            if !snapshot.branches.is_empty() {
                items.push(MenuItem::separator());
                items.push(MenuItem::label("files.rev.branches", "Branches"));
            }
            for branch in &snapshot.branches {
                items.push(
                    MenuItem::new(
                        SharedString::from(format!("files.rev.branch.{}", branch.name)),
                        branch.name.clone(),
                    )
                    .icon(LucideIcon::GitBranch)
                    .checked(current.as_deref() == Some(branch.name.as_str()))
                    .on_click(pick(Some(Revision {
                        spec: branch.name.clone(),
                        label: branch.name.clone().into(),
                    }))),
                );
            }
            if !snapshot.tags.is_empty() {
                items.push(MenuItem::separator());
                items.push(MenuItem::label("files.rev.tags", "Tags"));
            }
            for tag in &snapshot.tags {
                let spec = format!("refs/tags/{}", tag.name);
                items.push(
                    MenuItem::new(
                        SharedString::from(format!("files.rev.tag.{}", tag.name)),
                        tag.name.clone(),
                    )
                    .icon(LucideIcon::Tag)
                    .checked(current.as_deref() == Some(spec.as_str()))
                    .on_click(pick(Some(Revision {
                        spec,
                        label: tag.name.clone().into(),
                    }))),
                );
            }
        }
        self.revisions
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    fn rebuild_menu(&mut self, cx: &mut Context<Self>) {
        let items = self.actions(cx);
        self.menu.update(cx, |menu, cx| menu.set_items(items, cx));
    }

    fn render_results(&self, theme: &UiTheme, cx: &mut Context<Self>) -> AnyElement {
        let c = &theme.colors;
        let note = |text: SharedString, color| {
            div()
                .p(px(16.))
                .text_sm()
                .text_color(color)
                .child(text)
                .into_any_element()
        };
        let results = match &self.search {
            None => {
                return note(
                    "Type to search the text of every tracked file.".into(),
                    c.muted_foreground,
                );
            }
            Some(SearchStatus::Searching) => {
                return note("Searching…".into(), c.muted_foreground);
            }
            Some(SearchStatus::Failed(error)) => return note(error.clone(), c.destructive),
            Some(SearchStatus::Done(results)) if results.hits.is_empty() => {
                return note(
                    if self.search_regex {
                        "No line matches this pattern.".into()
                    } else if self.search_whole_word {
                        "No file contains this as a whole word.".into()
                    } else {
                        "No file contains this text.".into()
                    },
                    c.muted_foreground,
                );
            }
            Some(SearchStatus::Done(results)) => results.clone(),
        };
        let rows = Arc::new(result_rows(&results));
        let highlighter = self.search_highlighter.clone();
        let mono = theme.fonts.mono.clone();
        let muted = c.muted_foreground;
        let hover = c.accent;
        let found = HighlightStyle {
            background_color: Some(gpui_kit::Hsla::from(c.warning.opacity(0.28))),
            ..HighlightStyle::default()
        };
        let selected = self.selected.clone();
        let goto = self.goto_line;
        let selected_bg = c.accent;
        let view = cx.entity().downgrade();
        let count = rows.len();
        uniform_list("files.results", count, move |range, _, _| {
            range
                .map(|index| match rows[index] {
                    ResultRow::File { first, count } => {
                        let path = results.hits[first].path.clone();
                        let name = path.file_name().map_or_else(
                            || path.to_string_lossy().into_owned(),
                            |n| n.to_string_lossy().into_owned(),
                        );
                        let folder = path
                            .parent()
                            .map_or_default(|p| p.to_string_lossy().into_owned());
                        div()
                            .id(("files.result", index))
                            .h(px(HIT_ROW))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_sm()
                            .child(
                                lucide(file_icon(&path))
                                    .size(px(14.))
                                    .flex_none()
                                    .text_color(muted),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .child(name),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(folder),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(count.to_string()),
                            )
                            .into_any_element()
                    }
                    ResultRow::Hit(hit) => {
                        let hit = results.hits[hit].clone();
                        let text = hit.text.trim_start().to_owned();
                        // Matched on the whole line, so anchors and
                        // leading spaces count as Git counted them.
                        let matched = highlighter
                            .as_ref()
                            .map_or_default(|highlighter| highlighter.ranges(&hit.text));
                        let highlights: Vec<_> =
                            after_skipping(matched, hit.text.len() - text.len())
                                .into_iter()
                                .map(|range| (range, found))
                                .collect();
                        let is_selected =
                            selected.as_ref() == Some(&hit.path) && goto == Some(hit.line);
                        let view = view.clone();
                        div()
                            .id(("files.result", index))
                            .w_full()
                            .h(px(HIT_ROW))
                            .pl(px(32.))
                            .pr(px(12.))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .cursor_pointer()
                            .when(is_selected, |row| row.bg(selected_bg))
                            .hover(move |row| row.bg(hover))
                            .child(
                                div()
                                    .w(px(36.))
                                    .flex_none()
                                    .flex()
                                    .justify_end()
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .text_color(muted)
                                    .child(hit.line.to_string()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .code_font(&mono)
                                    .child(StyledText::new(text).with_highlights(highlights)),
                            )
                            .on_click(move |_, _, cx| {
                                let _ = view.update(cx, |view, cx| {
                                    view.open_hit(&hit.path, hit.line, cx);
                                });
                            })
                            .into_any_element()
                    }
                })
                .collect()
        })
        .track_scroll(&self.results_scroll)
        .size_full()
        .py(px(4.))
        .into_any_element()
    }

    fn render_tree(&self, theme: &UiTheme, cx: &mut Context<Self>) -> Tree {
        let row_theme = theme.clone();
        let view = cx.entity().downgrade();
        let last_changes = self.last_changes.clone();
        Tree::new(
            "files.tree",
            "Files",
            self.tree.clone(),
            move |row: &TreeRow, _, _| {
                let c = &row_theme.colors;
                let folder = matches!(row.kind, TreeRowKind::Folder { .. });
                let icon = if folder {
                    LucideIcon::Folder
                } else {
                    file_icon(Path::new(row.id.as_ref()))
                };
                let age = last_change_in(&last_changes, row.id.as_ref())
                    .map(|change| short_ago(&ago(epoch(change.time))));
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .w_full()
                    .child(
                        lucide(icon)
                            .size(px(14.))
                            .flex_none()
                            .text_color(c.muted_foreground),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(row.label.clone()))
                    .when_some(age, |this, age| {
                        this.child(
                            div()
                                .flex_none()
                                .pr(px(8.))
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(age),
                        )
                    })
                    .into_any_element()
            },
        )
        .empty(
            div()
                .p(px(16.))
                .text_sm()
                .text_color(theme.colors.muted_foreground)
                .child(match self.tree_filter.as_deref() {
                    None => "Listing the files…",
                    Some(filter) if filter.trim().is_empty() => "No tracked files yet.",
                    Some(_) => "No files match the filter.",
                }),
        )
        .on_event(move |event, _, cx| {
            let _ = view.update(cx, |view, cx| match event {
                TreeEvent::SelectionChanged | TreeEvent::FocusChanged => {
                    let folder = view.focused_folder();
                    if folder != view.menu_folder {
                        view.menu_folder = folder;
                        view.rebuild_menu(cx);
                    }
                    if let Some(path) = view.focused_path() {
                        view.select(Some(path), cx);
                    }
                    cx.notify();
                }
                TreeEvent::Activate(id) if !id.ends_with('/') => {
                    view.select(Some(PathBuf::from(id.as_ref())), cx);
                }
                _ => {}
            });
        })
    }

    /// The viewer for the selected file, for the detail pane.
    pub fn render_detail(view: &Entity<Self>, cx: &mut gpui_kit::App) -> AnyElement {
        view.update(cx, Self::render_viewer)
    }

    fn render_viewer(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let Some(path) = self.selected.clone() else {
            return message(
                LucideIcon::FolderTree,
                "No file selected",
                "Choose a file to see what it holds.",
                &theme,
            );
        };
        if let Some((blame, _)) = &self.blame {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .child(self.render_header(&path, &theme, cx))
                .children(self.render_last_change(&path, &theme, cx))
                .child(div().flex_1().min_h_0().child(blame.clone()))
                .into_any_element();
        }
        let body = match self.content.clone() {
            None | Some(Content::Loading) => div()
                .p(px(16.))
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Reading the file…")
                .into_any_element(),
            Some(Content::Text { lines, .. }) if lines.is_empty() => message(
                LucideIcon::File,
                "Empty file",
                "This file has no text.",
                &theme,
            ),
            Some(Content::Text { lines, .. }) => self.render_text(lines, &theme, cx),
            Some(Content::Image { image, .. }) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.))
                .bg(c.muted.opacity(0.4))
                .child(
                    img(image)
                        .max_w_full()
                        .max_h_full()
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element(),
            Some(Content::Binary { bytes }) => message(
                LucideIcon::FileDigit,
                "Binary file",
                &format!("{} of binary data.", byte_size(bytes)),
                &theme,
            ),
            Some(Content::TooLarge { bytes }) => message(
                LucideIcon::FileExclamationPoint,
                "Large file",
                &format!(
                    "This file is {}. Open it in its default app to read it.",
                    byte_size(bytes)
                ),
                &theme,
            ),
            Some(Content::Missing) if self.revision.is_some() => message(
                LucideIcon::FileX,
                "Not in this revision",
                "This file isn't in the chosen branch, tag or commit.",
                &theme,
            ),
            Some(Content::Missing) => message(
                LucideIcon::FileX,
                "Deleted in the work tree",
                "Git still tracks this file, but it is not on disk. Changes shows the deletion.",
                &theme,
            ),
            Some(Content::Failed(error)) => message(
                LucideIcon::TriangleExclamationPoint,
                "Bonsai could not read this file",
                &error,
                &theme,
            ),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_header(&path, &theme, cx))
            .children(self.render_last_change(&path, &theme, cx))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    /// The commit that last changed the file, under its header: clicking
    /// it shows the commit in History.
    fn render_last_change(
        &self,
        path: &Path,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let change = self.last_change(path)?.clone();
        let c = &theme.colors;
        let commit = change.commit.clone();
        let when = ago(epoch(change.time));
        Some(
            div()
                .id("files.last-change")
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(30.))
                .px(px(12.))
                .border_b_1()
                .border_color(c.border)
                .bg(c.muted.opacity(0.35))
                .text_xs()
                .cursor_pointer()
                .hover(|this| this.bg(c.muted.opacity(0.6)))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(FilesEvent::ShowCommit(commit.clone()));
                }))
                .child(
                    lucide(LucideIcon::GitCommitHorizontal)
                        .size(px(13.))
                        .flex_none()
                        .text_color(c.muted_foreground),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(c.foreground)
                        .child(change.summary.clone()),
                )
                .child(
                    div()
                        .flex_shrink(1.)
                        .min_w_0()
                        .max_w(px(200.))
                        .truncate()
                        .text_color(c.muted_foreground)
                        .child(change.author.clone()),
                )
                .child(div().flex_none().text_color(c.muted_foreground).child(when))
                .child(
                    div()
                        .flex_none()
                        .font_family("monospace")
                        .text_color(c.muted_foreground)
                        .child(change.commit.as_str().chars().take(7).collect::<String>()),
                )
                .into_any_element(),
        )
    }

    fn render_header(
        &self,
        path: &Path,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let c = &theme.colors;
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let folder = path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|p| !p.is_empty());
        let facts = match &self.content {
            Some(Content::Text { lines, bytes }) => Some(format!(
                "{} {} · {}",
                lines.len(),
                if lines.len() == 1 { "line" } else { "lines" },
                byte_size(*bytes)
            )),
            Some(
                Content::Image { bytes, .. }
                | Content::Binary { bytes }
                | Content::TooLarge { bytes },
            ) => Some(byte_size(*bytes)),
            _ => None,
        };
        let button = |id: &'static str, icon: LucideIcon, label: &'static str| {
            Button::new(id)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(lucide(icon).size(px(14.)).text_color(c.foreground))
                        .child(label),
                )
        };
        let history_path = path.to_path_buf();
        let purge_path = path.to_path_buf();
        let copy = path.to_string_lossy().into_owned();
        let reveal = self.model.read(cx).repository().root().join(path);
        let blaming = self.blame.is_some();
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(44.))
            .px(px(12.))
            .border_b_1()
            .border_color(c.border)
            .child(
                lucide(file_icon(path))
                    .size(px(15.))
                    .flex_none()
                    .text_color(c.muted_foreground),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .items_baseline()
                    .gap(px(6.))
                    .child(
                        div()
                            .min_w_0()
                            .flex_shrink_0()
                            .max_w_full()
                            .truncate()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(name),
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
                    .when_some(facts, |this, facts| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(facts),
                        )
                    }),
            )
            .child(
                button(
                    "files.header.blame",
                    LucideIcon::ScrollText,
                    if blaming { "Show File" } else { "Blame" },
                )
                .on_click(cx.listener(|view, _, _, cx| view.toggle_blame(cx))),
            )
            .child(
                button("files.header.history", LucideIcon::FileClock, "History").on_click(
                    cx.listener(move |_, _, _, cx| {
                        cx.emit(FilesEvent::History(history_path.clone()));
                    }),
                ),
            )
            .child(
                button("files.header.purge", LucideIcon::Eraser, "Purge…").on_click(
                    cx.listener(move |_, _, _, cx| cx.emit(FilesEvent::Purge(purge_path.clone()))),
                ),
            )
            .child(
                icon_button("files.header.copy", LucideIcon::Copy, "Copy Path", theme).on_click(
                    move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                    },
                ),
            )
            .when(self.revision.is_none(), |this| {
                this.child(
                    icon_button(
                        "files.header.reveal",
                        LucideIcon::FolderOpen,
                        "Show in Finder",
                        theme,
                    )
                    .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
                )
            })
    }

    fn render_text(
        &self,
        lines: Arc<Vec<SharedString>>,
        theme: &UiTheme,
        _: &mut Context<Self>,
    ) -> AnyElement {
        let digits = u16::try_from(lines.len().to_string().len()).unwrap_or(6);
        let mono = theme.fonts.mono.clone();
        let muted = theme.colors.muted_foreground;
        let count = lines.len();
        let syntax = self.syntax.clone();
        let target = self.goto_line.map(|line| line.saturating_sub(1));
        let target_bg = theme.colors.warning.opacity(0.16);
        uniform_list("files.text", count, move |range, _, cx| {
            let colors = cx.theme().highlight_theme.clone();
            range
                .map(|index| {
                    let line = lines[index].clone();
                    let text = match &syntax {
                        Some(syntax) => {
                            let start = syntax.starts[index];
                            let highlights = syntax
                                .highlighter
                                .styles(&(start..start + line.len()), colors.as_ref())
                                .into_iter()
                                .map(|(range, style)| {
                                    (range.start - start..range.end - start, style)
                                })
                                .collect::<Vec<_>>();
                            StyledText::new(line).with_highlights(highlights)
                        }
                        None => StyledText::new(line),
                    };
                    div()
                        .w_full()
                        .h(px(ROW))
                        .flex()
                        .items_center()
                        .when(target == Some(index), |row| row.bg(target_bg))
                        .child(
                            div()
                                .w(px(8. * f32::from(digits) + 24.))
                                .flex_none()
                                .pr(px(12.))
                                .flex()
                                .justify_end()
                                .text_xs()
                                .font_family(mono.clone())
                                .text_color(muted)
                                .child((index + 1).to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_xs()
                                .code_font(&mono)
                                .child(text),
                        )
                })
                .collect()
        })
        .track_scroll(&self.scroll)
        .size_full()
        .py(px(6.))
        .into_any_element()
    }
}

/// A ghost icon button with a tooltip.
fn icon_button(id: &'static str, icon: LucideIcon, tip: &'static str, theme: &UiTheme) -> Button {
    toggle_button(id, icon, tip, false, theme)
}

/// An icon button that shows whether it's on.
fn toggle_button(
    id: &'static str,
    icon: LucideIcon,
    tip: &'static str,
    on: bool,
    theme: &UiTheme,
) -> Button {
    let style = theme.clone();
    Button::new(id)
        .aria_label(tip)
        .style_with(move |button| {
            crate::ui::button::style_button(
                button,
                false,
                if on {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                },
                ButtonSize::IconSm,
                &style,
            )
            .tooltip(move |_, cx| text_tooltip(tip.into(), cx))
        })
        .child(
            lucide(icon)
                .size(px(14.))
                .text_color(theme.colors.foreground),
        )
}

fn message(icon: LucideIcon, title: &str, detail: &str, theme: &UiTheme) -> AnyElement {
    let c = &theme.colors;
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .p(px(24.))
        .child(lucide(icon).size(px(22.)).text_color(c.muted_foreground))
        .child(
            div()
                .text_sm()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .child(title.to_owned()),
        )
        .child(
            div()
                .max_w(px(360.))
                .text_center()
                .text_sm()
                .text_color(c.muted_foreground)
                .child(detail.to_owned()),
        )
        .into_any_element()
}

impl Render for FilesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let filter = self.ensure_filter(window, cx);
        let revision_label: SharedString = self
            .revision
            .as_ref()
            .map_or_else(|| "Work Tree".into(), |r| r.label.clone());
        let at_revision = self.revision.is_some();
        let body = match &self.status {
            ListStatus::Idle | ListStatus::Loading => div()
                .p(px(16.))
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Listing the files…")
                .into_any_element(),
            ListStatus::Failed(error) => div()
                .p(px(16.))
                .text_sm()
                .text_color(c.destructive)
                .child(error.clone())
                .into_any_element(),
            ListStatus::Ready if self.search_contents => self.render_results(&theme, cx),
            ListStatus::Ready => {
                context_menu(&self.menu, "File actions", self.render_tree(&theme, cx))
                    .size_full()
                    .into_any_element()
            }
        };
        let count = self.paths.len();
        let search_contents = self.search_contents;
        let found = match &self.search {
            Some(SearchStatus::Done(results)) if search_contents && !results.hits.is_empty() => {
                Some((
                    results.hits.len(),
                    results.truncated,
                    results
                        .hits
                        .iter()
                        .map(|hit| &hit.path)
                        .collect::<std::collections::BTreeSet<_>>()
                        .len(),
                ))
            }
            _ => None,
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(c.border)
                    .child(
                        Menu::new(&self.revisions, "Show files from")
                            .trigger_style_with(ghost_trigger(&theme, ButtonSize::Sm))
                            .trigger(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .max_w(px(160.))
                                    .child(
                                        lucide(if at_revision {
                                            LucideIcon::GitCommitHorizontal
                                        } else {
                                            LucideIcon::HardDrive
                                        })
                                        .size(px(14.))
                                        .flex_none()
                                        .text_color(c.foreground),
                                    )
                                    .child(div().min_w_0().truncate().child(revision_label))
                                    .child(
                                        lucide(LucideIcon::ChevronDown)
                                            .size(px(12.))
                                            .flex_none()
                                            .text_color(c.muted_foreground),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&filter).aria_label(if search_contents {
                                "Search file contents"
                            } else {
                                "Filter files"
                            })),
                    )
                    .child(
                        toggle_button(
                            "files.search-contents",
                            LucideIcon::TextSearch,
                            if search_contents {
                                "Filter file names"
                            } else {
                                "Search file contents"
                            },
                            search_contents,
                            &theme,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.set_search_contents(!search_contents, window, cx);
                            },
                        )),
                    )
                    .when(search_contents, |this| {
                        let whole_word = self.search_whole_word;
                        let regex = self.search_regex;
                        this.child(
                            toggle_button(
                                "files.search-whole-word",
                                LucideIcon::WholeWord,
                                "Match Whole Words",
                                whole_word,
                                &theme,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.set_search_whole_word(!whole_word, cx);
                                },
                            )),
                        )
                        .child(
                            toggle_button(
                                "files.search-regex",
                                LucideIcon::Regex,
                                "Use Regular Expression",
                                regex,
                                &theme,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.set_search_regex(!regex, cx);
                                },
                            )),
                        )
                    })
                    .when_some(found, |this, (lines, truncated, files)| {
                        this.child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(format!(
                                    "{}{lines} in {files} {}",
                                    if truncated { "First " } else { "" },
                                    if files == 1 { "file" } else { "files" }
                                )),
                        )
                    })
                    .when(
                        self.status == ListStatus::Ready && !search_contents,
                        |this| {
                            this.child(
                                div()
                                    .id("files.count")
                                    .flex_none()
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .tooltip(|_, cx| text_tooltip("Files Git tracks".into(), cx))
                                    .child(format!(
                                        "{count} {}",
                                        if count == 1 { "file" } else { "files" }
                                    )),
                            )
                        },
                    ),
            )
            .when_some(self.render_collisions(&theme, cx), |this, banner| {
                this.child(banner)
            })
            .child(div().flex_1().min_h_0().child(body))
    }
}

impl FilesView {
    /// Says which tracked names differ only in case, with a way to rename
    /// one, in the work tree.
    fn render_collisions(&self, theme: &UiTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let first = self
            .collisions
            .first()
            .filter(|_| self.revision.is_none())?;
        let c = &theme.colors;
        let names = first
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" and ");
        let more = self.collisions.len() - 1;
        let text = format!(
            "{names} differ only in case{}. On a Mac or Windows they share one file, so one of them always shows as changed.",
            match more {
                0 => String::new(),
                1 => ", and so does 1 more name".to_owned(),
                n => format!(", and so do {n} more names"),
            }
        );
        let rename = first.last().cloned()?;
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(12.))
                .py(px(8.))
                .border_b_1()
                .border_color(c.border)
                .text_sm()
                .child(
                    lucide(LucideIcon::CaseSensitive)
                        .size(px(16.))
                        .flex_none()
                        .text_color(c.warning),
                )
                .child(div().flex_1().min_w_0().child(text))
                .child(
                    Button::new("files.collision.rename")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Outline)
                        .label(format!(
                            "Rename {}\u{2026}",
                            rename.file_name().unwrap_or_default().to_string_lossy()
                        ))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(FilesEvent::Move(rename.clone()));
                        })),
                )
                .into_any_element(),
        )
    }
}

type LastChanges = HashMap<String, Arc<LastChange>>;

/// The last change keyed `key` in `chunks`, the latest chunk winning.
fn last_change_in<'a>(chunks: &'a [Arc<LastChanges>], key: &str) -> Option<&'a Arc<LastChange>> {
    chunks.iter().rev().find_map(|chunk| chunk.get(key))
}

/// What the walk for last changes sends back.
enum Walk {
    /// Not a walk over the last results: they go once new ones come.
    Anew,
    Found(Vec<(String, Arc<LastChange>)>),
    /// Whether it worked.
    Done(bool),
}

/// Cancels the token when dropped, such as with the view.
struct StopOnDrop(bonsai_git::CancelToken);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Seconds since the Unix epoch as a time.
fn epoch(seconds: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(seconds).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_hits_by_file_and_finds_matches() {
        let hit = |path: &str, line| bonsai_git::GrepHit {
            path: PathBuf::from(path),
            line,
            text: String::new(),
        };
        let results = GrepResults {
            hits: vec![hit("a.rs", 1), hit("a.rs", 9), hit("b.rs", 3)],
            truncated: false,
        };
        assert_eq!(
            result_rows(&results),
            [
                ResultRow::File { first: 0, count: 2 },
                ResultRow::Hit(0),
                ResultRow::Hit(1),
                ResultRow::File { first: 2, count: 1 },
                ResultRow::Hit(2),
            ]
        );
        let text = |text: &str| GrepQuery::text(text);
        assert_eq!(match_ranges("Grind, grind", &text("grind")), [0..5, 7..12]);
        assert_eq!(match_ranges("Grind, grind", &text("Grind")), vec![(0..5)]);
        assert_eq!(match_ranges("a.b axb", &text("a.b")), vec![(0..3)]);
        let regex = |pattern: &str| GrepQuery {
            regex: true,
            ..text(pattern)
        };
        assert_eq!(match_ranges("a.b axb", &regex("a.b")), [0..3, 4..7]);
        assert_eq!(match_ranges("TODO todo", &regex("to+do")), [0..4, 5..9]);
        assert_eq!(
            match_ranges("TODO todo", &regex("To+do")),
            Vec::<std::ops::Range<usize>>::new()
        );
        assert_eq!(match_ranges("x = 42", &regex("[0-9]+")), vec![(4..6)]);
        assert_eq!(
            match_ranges("(", &regex("(")),
            Vec::<std::ops::Range<usize>>::new(),
            "invalid"
        );
        let word = GrepQuery {
            whole_word: true,
            ..text("todo")
        };
        assert_eq!(match_ranges("mastodon todo_x todo.", &word), vec![(16..20)]);
        assert_eq!(
            match_ranges("étodo", &word),
            vec![(2..6)],
            "ASCII words, as Git"
        );
        assert_eq!(
            match_ranges("(ab)(ab)", &regex(r"(ab)\1")),
            Vec::<std::ops::Range<usize>>::new(),
            "backreferences only search"
        );
        // Matched before the indent is trimmed: `^` holds, and what starts
        // in the indent is clipped.
        let line = "    foo bar";
        let ranges = match_ranges(line, &regex(r"^\s+foo|bar"));
        assert_eq!(after_skipping(ranges, 4), [0..3, 4..7]);
    }

    #[test]
    fn builds_folders_before_files_and_filters_paths() {
        let paths: Vec<PathBuf> = ["README.md", "src/ui/tree.rs", "src/main.rs", "docs/a.md"]
            .map(PathBuf::from)
            .to_vec();
        let nodes = file_tree(&paths, "");
        let labels: Vec<&str> = nodes.iter().map(|n| n.label.as_ref()).collect();
        assert_eq!(labels, ["docs", "src", "README.md"]);
        assert_eq!(nodes[1].id.as_ref(), "src/");
        let crate::ui::tree::TreeChildren::Loaded(src) = &nodes[1].children else {
            panic!("src is a folder");
        };
        assert_eq!(src[0].id.as_ref(), "src/ui/");
        assert_eq!(src[1].id.as_ref(), "src/main.rs");

        let filtered = file_tree(&paths, "TREE");
        assert_eq!(filtered.len(), 1);
        let mut folders = Vec::new();
        folder_ids(&filtered, &mut folders);
        assert_eq!(
            folders,
            ["src/", "src/ui/"].map(SharedString::from).to_vec()
        );
    }

    #[test]
    fn picks_a_grammar_and_parses_code_but_not_plain_text() {
        assert_eq!(language(Path::new("src/main.rs")), "rust");
        assert_eq!(language(Path::new("web/App.TSX")), "tsx");
        assert_eq!(language(Path::new("Makefile")), "make");
        assert_eq!(language(Path::new("LICENSE")), "text");
        let lines: Vec<SharedString> = ["fn main() {", "}"].map(SharedString::from).to_vec();
        let syntax = parse_syntax(Path::new("main.rs"), &lines).unwrap();
        assert_eq!(syntax.starts, [0, 12]);
        assert!(parse_syntax(Path::new("notes.txt"), &lines).is_none());
    }

    #[test]
    fn reads_text_binary_images_and_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.txt"), "one\n\ttwo\n").unwrap();
        std::fs::write(root.join("b.bin"), [1, 0, 2]).unwrap();
        std::fs::write(root.join("c.png"), [0x89, b'P', b'N', b'G']).unwrap();
        match read_content(&root.join("a.txt")) {
            Content::Text { lines, bytes } => {
                assert_eq!(lines.as_slice(), ["one", "    two"]);
                assert_eq!(bytes, 9);
            }
            _ => panic!("text"),
        }
        assert!(matches!(
            read_content(&root.join("b.bin")),
            Content::Binary { bytes: 3 }
        ));
        assert!(matches!(
            read_content(&root.join("c.png")),
            Content::Image { .. }
        ));
        assert!(matches!(read_content(&root.join("gone")), Content::Missing));
        assert_eq!(byte_size(512), "512 bytes");
        assert_eq!(byte_size(1536), "1.5 KB");
        assert_eq!(byte_size(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
    }

    mod app {
        use bonsai_git::{Git, Repository};
        use gpui_kit::TestAppContext;

        use super::super::*;

        #[gpui_kit::test]
        fn builds_the_tree_in_the_background_and_keeps_the_newest(cx: &mut TestAppContext) {
            cx.update(crate::ui::theme::init);
            let dir = tempfile::tempdir().unwrap();
            let git = Git::locate(None).unwrap();
            let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
            std::fs::create_dir_all(dir.path().join("src")).unwrap();
            std::fs::create_dir_all(dir.path().join("docs")).unwrap();
            for file in ["src/a.rs", "src/b.rs", "docs/c.md"] {
                std::fs::write(dir.path().join(file), "x\n").unwrap();
            }
            git.run(&git.command(["add", "."]).cwd(dir.path())).unwrap();

            let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
            let view = cx.new(|cx| FilesView::new(model.clone(), cx));
            cx.run_until_parked();
            view.read_with(cx, |view, _| assert_eq!(view.tree_filter, None));
            view.update(cx, FilesView::activate);
            cx.run_until_parked();
            let known = |view: &FilesView, id: &str| view.tree().depth(&id.into()).is_some();
            view.read_with(cx, |view, _| {
                assert!(known(view, "src/a.rs") && known(view, "docs/c.md"));
                // Two top folders, opened: docs/, c.md, src/, a.rs, b.rs.
                assert_eq!(view.tree().visible_len(), 5);
            });

            // Two keystrokes before either build finishes: the tree waits,
            // then shows only the second.
            view.update(cx, |view, cx| {
                view.set_filter("a.rs", cx);
                view.set_filter("c.md", cx);
                assert!(
                    known(view, "src/a.rs"),
                    "the old tree stays until the new one is built"
                );
            });
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                assert!(known(view, "docs/c.md"));
                assert!(!known(view, "src/a.rs"));
                assert_eq!(view.tree().visible_len(), 2);
            });

            // Showing a file while the tree is being built waits for it.
            view.update(cx, |view, cx| {
                view.set_filter("", cx);
                view.show_path(Path::new("src/b.rs"), cx);
            });
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                assert_eq!(view.selected(), Some(&PathBuf::from("src/b.rs")));
                assert_eq!(view.tree().selected(), [SharedString::from("src/b.rs")]);
            });

            // Opening a search hit while the tree is rebuilt shows the file
            // at once, then selects it in the new tree, keeping the line.
            view.update(cx, |view, cx| view.set_filter("c.md", cx));
            cx.run_until_parked();
            view.update(cx, |view, cx| {
                view.set_filter("", cx);
                view.open_hit(Path::new("src/a.rs"), 1, cx);
                assert_eq!(view.selected(), Some(&PathBuf::from("src/a.rs")));
                // The empty-state text follows the shown tree, not the box.
                assert_eq!(view.tree_filter.as_deref(), Some("c.md"));
            });
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                assert_eq!(view.tree().selected(), [SharedString::from("src/a.rs")]);
                assert_eq!(view.goto_line, Some(1));
                assert_eq!(view.tree_filter.as_deref(), Some(""));
                assert_eq!(view.reading, Reading::Done);
            });
            // Scrolled to once: an edit leaves the reader's place.
            view.update(cx, |view, cx| {
                view.scroll = UniformListScrollHandle::new();
                view.reload_content(cx);
            });
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                assert!(view.scroll.0.borrow().deferred_scroll_to_item.is_none());
            });
        }
    }
}
