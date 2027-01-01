//! The History view: every branch's commits as a graph with ref labels,
//! paged in as you scroll, with search and commit actions (CONTEXT.md:
//! History).

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use bonsai_git::{
    BisectGoal, BisectVerdict, CherryPick, CommitInfo, FunctionAt, FunctionLines, Head, LineRange,
    LogFilter, LogReader, LogScope, Oid, RebaseAction, ResetMode, Snapshot,
};
use bonsai_graph::{Commit, Layout, Row};
use bonsai_providers::CheckState;
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, ElementId, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, Task, WeakEntity, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    activity_panel::ago,
    avatar::avatar,
    blame_view::short_ago,
    commit_pulls::CommitPulls,
    hosted::{HostedEnv, check_icon, read_session},
    refs::{Checkout, RefDialog, RefsPanel},
    repository::{RepositoryEvent, RepositoryModel},
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        commit_graph::{
            CommitGraph, CommitGraphState, GraphEdge, GraphLabel, GraphLabelKind, GraphNodeKind,
            GraphRow,
        },
        context_menu::context_menu,
        input::{Input, InputEvent, InputState},
        menu::{Menu, MenuItem, MenuState},
        theme::UiTheme,
        virtual_list::{ListRow, ListSelectionMode, VirtualListEvent},
    },
    workspace::title_bar::ghost_trigger,
};

/// Commits loaded per page.
pub const PAGE: usize = 500;

/// Ref labels drawn on a row before the rest collapse into "+N".
const MAX_LABELS: usize = 2;

/// How far a jump to a commit pages in before giving up. Pages are cheap
/// to read (one `git log` streams them), so this only stops runaway paging.
const MAX_SEARCH_DEPTH: usize = 1_000_000;

/// Rows from the end at which the next page starts loading.
const PREFETCH: usize = 100;

pub enum HistoryEvent {
    /// Show this commit's diff, or nothing.
    Selected(Option<(Oid, SharedString)>),
    /// Open Edit Commits.
    EditCommits(EditCommits),
    /// Show this commit's files in Files.
    BrowseFiles(Oid),
    /// Marks a commit, starting a bisect over `BisectScope`'s commits when
    /// none is running.
    Bisect(Oid, BisectVerdict, BisectGoal, bonsai_git::BisectScope),
    /// Open Compare with the newer commit (second) against the older.
    Compare(Oid, Oid),
    /// Show Changes: a split commit's changes wait there.
    ShowChanges,
    /// Show this diff in Changes, with this title.
    ShowDiff(bonsai_git::DiffTarget, SharedString),
    /// Show this pull request, which holds a commit, in Pull Requests.
    ShowPullRequest(u64),
    /// Open Save as Patch Series for these commits, newest first.
    SavePatchSeries(Vec<Oid>),
}

/// An interactive rebase to plan: the commits after `base` (`None`: every
/// commit), with `preset` applied to some of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditCommits {
    pub base: Option<Oid>,
    pub preset: Vec<(Oid, RebaseAction)>,
    /// Opens with the command to run after each commit in focus, to test
    /// them.
    pub test: bool,
    /// Edits the steps a paused rebase has still to apply instead.
    pub paused: bool,
}

/// Which commits History shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HistoryScope {
    /// Every branch, remote branch and tag.
    #[default]
    All,
    /// The current branch, and its upstream so incoming commits show too.
    Current,
    /// One local branch, and its upstream.
    Branch(String),
}

impl HistoryScope {
    /// The refs `git log` reads for this scope.
    #[must_use]
    pub fn log_scope(&self, snapshot: Option<&Snapshot>) -> LogScope {
        let with_upstream = |name: &str, start: &str| {
            let mut refs = vec![start.to_owned()];
            if let Some(upstream) = snapshot
                .and_then(|s| s.branches.iter().find(|b| b.name == name))
                .and_then(|b| b.upstream.as_ref())
                .filter(|u| !u.gone)
            {
                refs.push(format!("refs/remotes/{}", upstream.name));
            }
            LogScope::Refs(refs)
        };
        match self {
            Self::All => {
                // The current branch always shows: HEAD reaches it anyway.
                let current = match snapshot.map(|s| &s.head) {
                    Some(Head::Branch { name, .. }) => Some(format!("refs/heads/{name}")),
                    _ => None,
                };
                let hidden: Vec<String> = snapshot
                    .map_or_default(|s| s.hidden.as_slice())
                    .iter()
                    .filter(|r| Some(*r) != current.as_ref())
                    .cloned()
                    .collect();
                if hidden.is_empty() {
                    LogScope::All
                } else {
                    LogScope::AllExcept(hidden)
                }
            }
            Self::Current => match snapshot.map(|s| &s.head) {
                Some(Head::Branch { name, oid: Some(_) }) => with_upstream(name, "HEAD"),
                _ => LogScope::Head,
            },
            Self::Branch(name) => with_upstream(name, &format!("refs/heads/{name}")),
        }
    }

    /// What the picker shows.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::All => "All Branches".to_owned(),
            Self::Current => "Current Branch".to_owned(),
            Self::Branch(name) => name.clone(),
        }
    }
}

/// What the search field asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Search {
    pub filter: LogFilter,
    /// A commit hash (or its start) to jump to.
    pub hash: Option<String>,
}

/// Reads the search field. `code:` finds commits that add or remove the
/// rest of the text, `changed:` those whose changed lines match the rest
/// as a regular expression, and `lines:path:10-20` (or `lines:path:10-20@revision`)
/// follows those lines, `function:path:42` the function around line 42 and
/// `function:path:name` the function called `name`, and `conflict:path`
/// the commits on each side of the operation in progress that changed it. Otherwise these narrow the search and combine:
/// `author:`, `committer:`, `path:`, `object:` (a file version's ID, as
/// Find Commits with This Version fills in), `since:` (or `after:`) and
/// `until:` (or `before:`),
/// taking a word or a "quoted phrase", and dates such as `2w` or
/// `2026-01-31`. A hexadecimal word of 7 or more characters jumps to that
/// commit, and any other words search commit messages.
#[must_use]
pub fn parse_search(text: &str) -> Search {
    let text = text.trim();
    let mut search = Search::default();
    if text.is_empty() {
        return search;
    }
    if let Some(code) = text.strip_prefix("code:") {
        search.filter.code = Some(code.trim().to_owned()).filter(|c| !c.is_empty());
        return search;
    }
    if let Some(pattern) = text.strip_prefix("changed:") {
        search.filter.changed = Some(pattern.trim().to_owned()).filter(|c| !c.is_empty());
        return search;
    }
    if let Some(lines) = text.strip_prefix("lines:") {
        search.filter.lines = parse_lines(lines.trim());
        return search;
    }
    if let Some(path) = text.strip_prefix("conflict:") {
        let path = path.trim();
        search.filter.conflict = (!path.is_empty()).then(|| PathBuf::from(path));
        return search;
    }
    // Message text as it is, such as a trailer from commit details.
    if let Some(message) = text.strip_prefix("message:") {
        let message = message.trim();
        if !message.is_empty() {
            search.filter.message = Some(message.to_owned());
        }
        return search;
    }
    if let Some(function) = text.strip_prefix("function:") {
        search.filter.function = parse_function(function.trim());
        return search;
    }
    if text.len() >= 7 && text.len() <= 40 && text.chars().all(|c| c.is_ascii_hexdigit()) {
        search.hash = Some(text.to_ascii_lowercase());
        return search;
    }
    let mut words = Vec::new();
    let mut tokens = search_tokens(text).into_iter().peekable();
    while let Some(token) = tokens.next() {
        let Some((key, value)) = token.split_once(':').filter(|(key, _)| {
            matches!(
                *key,
                "author" | "committer" | "path" | "since" | "after" | "until" | "before" | "object"
            )
        }) else {
            words.push(token);
            continue;
        };
        // `author: Grace` reads the next word.
        let value = if value.is_empty() {
            tokens.next().unwrap_or_default()
        } else {
            value.to_owned()
        };
        if value.is_empty() {
            continue;
        }
        match key {
            "author" => search.filter.author = Some(value),
            "committer" => search.filter.committer = Some(value),
            "path" => search.filter.path = Some(PathBuf::from(value)),
            "object" => search.filter.object = Some(value.to_ascii_lowercase()),
            "since" | "after" | "until" | "before" => {
                // `since:2 weeks` reads the unit after the number.
                let value = match tokens.peek() {
                    Some(unit)
                        if value.chars().all(|c| c.is_ascii_digit()) && is_date_unit(unit) =>
                    {
                        let unit = tokens.next().unwrap_or_default();
                        format!("{value} {unit} ago")
                    }
                    _ => git_date(&value),
                };
                if matches!(key, "since" | "after") {
                    search.filter.since = Some(value);
                } else {
                    search.filter.until = Some(value);
                }
            }
            _ => {}
        }
    }
    if !words.is_empty() {
        search.filter.message = Some(words.join(" "));
    }
    search
}

/// The filters the search field understands, with what each narrows to,
/// as the search filters popover lists them.
pub const SEARCH_FILTERS: [(&str, &str); 7] = [
    ("author:", "Who wrote it"),
    ("committer:", "Who committed it"),
    ("path:", "A file or folder it touched"),
    ("since:", "Newer than, such as 2 weeks"),
    ("until:", "Older than, such as 3 months"),
    ("code:", "Text it added or removed"),
    ("changed:", "Lines matching a pattern"),
];

/// Filters that take the whole field, so they only work at its start.
const WHOLE_FIELD_FILTERS: [&str; 2] = ["code:", "changed:"];

/// `text` as an extended regular expression that matches it literally.
fn escape_pattern(text: &str) -> String {
    let mut pattern = String::with_capacity(text.len());
    for c in text.chars() {
        if r".^$*+?()[]{}|\".contains(c) {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern
}

/// The search field's `text` with the filter `prefix` added at its end,
/// after a space when needed. A filter still waiting for its value at the
/// end (`author:` picked before `path:`) is dropped first, as the parser
/// would read the new filter as its value. `code:` and `changed:` only
/// work at the start and take the rest of the field, so they go in front
/// and keep only the words the field searched messages for: the other
/// filters don't combine with them.
#[must_use]
pub fn add_search_filter(text: &str, prefix: &str) -> String {
    if WHOLE_FIELD_FILTERS.contains(&prefix) {
        let rest = text.trim();
        if rest.starts_with(prefix) {
            return rest.to_owned();
        }
        // Switching between the two keeps the text searched for; text
        // searched for as code becomes a pattern matching it.
        if let Some(code) = rest.strip_prefix("code:") {
            return format!("{prefix}{}", escape_pattern(code.trim()));
        }
        if let Some(other) = rest.strip_prefix("changed:") {
            return format!("{prefix}{}", other.trim());
        }
        let search = parse_search(rest);
        let words = if search.hash.is_some() {
            rest.to_owned()
        } else {
            search.filter.message.unwrap_or_default()
        };
        return format!("{prefix}{words}");
    }
    let text = text.trim_end();
    let text = match text.rsplit_once(char::is_whitespace) {
        Some((before, last)) if is_bare_filter(last) => before.trim_end(),
        None if is_bare_filter(text) => "",
        _ => text,
    };
    if text.is_empty() {
        prefix.to_owned()
    } else {
        format!("{text} {prefix}")
    }
}

/// Whether `word` is a filter key with no value yet, such as `author:`.
fn is_bare_filter(word: &str) -> bool {
    word.strip_suffix(':').is_some_and(|key| {
        matches!(
            key,
            "author" | "committer" | "path" | "since" | "after" | "until" | "before"
        )
    })
}

/// The `path:` search for `path`, quoted when it has spaces.
#[must_use]
pub fn path_search(path: &std::path::Path) -> String {
    let path = path.to_string_lossy();
    if path.contains(char::is_whitespace) {
        format!("path:\"{path}\"")
    } else {
        format!("path:{path}")
    }
}

/// Splits on spaces, keeping a "quoted phrase" (or `key:"quoted phrase"`)
/// as one token without its quotes.
fn search_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !token.is_empty() {
                    tokens.push(std::mem::take(&mut token));
                }
            }
            c => token.push(c),
        }
    }
    if !token.is_empty() {
        tokens.push(token);
    }
    tokens
}

/// `3d`, `2w`, `6m` or `1y` as Git reads it (`3 days ago`); anything else
/// as written, for Git to read.
/// Whether `word` is a unit of time Git reads in dates, such as `weeks`.
fn is_date_unit(word: &str) -> bool {
    let word = word.to_ascii_lowercase();
    let word = word.strip_suffix('s').unwrap_or(&word);
    matches!(word, "minute" | "hour" | "day" | "week" | "month" | "year")
}

fn git_date(text: &str) -> String {
    let unit = match text.chars().last() {
        Some('h') => "hours",
        Some('d') => "days",
        Some('w') => "weeks",
        Some('m') => "months",
        Some('y') => "years",
        _ => return text.to_owned(),
    };
    let count = &text[..text.len() - 1];
    if !count.is_empty() && count.chars().all(|c| c.is_ascii_digit()) {
        format!("{count} {unit} ago")
    } else {
        text.to_owned()
    }
}

/// `path:10-20`, `path:10` or `path:10-20@revision`.
fn parse_lines(text: &str) -> Option<LineRange> {
    let (text, revision) = match text.rsplit_once('@') {
        Some((text, revision)) if !revision.is_empty() && !revision.contains(['/', ':']) => {
            (text, Some(revision.to_owned()))
        }
        _ => (text, None),
    };
    let (path, range) = text.rsplit_once(':')?;
    let (start, end) = range.split_once('-').unwrap_or((range, range));
    let (start, end): (u32, u32) = (start.trim().parse().ok()?, end.trim().parse().ok()?);
    (!path.is_empty() && start > 0 && end >= start).then(|| LineRange {
        path: PathBuf::from(path),
        start,
        end,
        revision,
    })
}

/// `path:42`, the function around line 42, or `path:name`, the first
/// function whose first line has `name`; either with `@revision`.
fn parse_function(text: &str) -> Option<FunctionLines> {
    // `@` after the name, not starting it (`a.java:@Override`).
    let (text, revision) = match text.rsplit_once('@') {
        Some((text, revision))
            if !revision.is_empty()
                && !text.ends_with(':')
                && !revision.starts_with('-')
                && !revision.contains([':', ' ']) =>
        {
            (text, Some(revision.to_owned()))
        }
        _ => (text, None),
    };
    let at = match text.rsplit_once(':') {
        Some((path, line)) if !path.is_empty() && line.parse::<u32>().is_ok_and(|n| n > 0) => {
            return Some(FunctionLines {
                path: PathBuf::from(path),
                at: FunctionAt::Line(line.parse().ok()?),
                revision,
            });
        }
        // A name may hold `::`, so the path ends at the first colon.
        _ => text.split_once(':')?,
    };
    let (path, name) = (at.0.trim(), at.1.trim());
    (!path.is_empty() && !name.is_empty()).then(|| FunctionLines {
        path: PathBuf::from(path),
        at: FunctionAt::Name(name.to_owned()),
        revision,
    })
}

/// The `function:` search that follows the function around `range`'s
/// first line, for [`parse_search`].
#[must_use]
pub fn function_search(range: &LineRange) -> String {
    let mut text = format!("function:{}:{}", range.path.to_string_lossy(), range.start);
    if let Some(revision) = &range.revision {
        text.push('@');
        text.push_str(revision);
    }
    text
}

/// The `lines:` search that follows `range`, for [`parse_search`].
#[must_use]
pub fn lines_search(range: &LineRange) -> String {
    let mut text = format!("lines:{}:{}", range.path.to_string_lossy(), range.start);
    if range.end != range.start {
        text.push('-');
        text.push_str(&range.end.to_string());
    }
    if let Some(revision) = &range.revision {
        text.push('@');
        text.push_str(revision);
    }
    text
}

/// Ref labels by the commit they point at.
#[must_use]
pub fn labels(snapshot: &Snapshot) -> HashMap<Oid, Vec<GraphLabel>> {
    let mut labels: HashMap<Oid, Vec<GraphLabel>> = HashMap::new();
    let mut add = |oid: &Oid, kind, text: String| {
        labels
            .entry(oid.clone())
            .or_default()
            .push(GraphLabel::new(kind, text));
    };
    match &snapshot.head {
        Head::Branch {
            name,
            oid: Some(oid),
        } => add(oid, GraphLabelKind::Head, name.clone()),
        Head::Detached { oid } => add(oid, GraphLabelKind::Head, "HEAD".to_owned()),
        Head::Branch { oid: None, .. } => {}
    }
    for branch in snapshot.branches.iter().filter(|b| !b.is_head) {
        add(&branch.oid, GraphLabelKind::Branch, branch.name.clone());
    }
    // A remote branch level with the local branch of the same name adds
    // nothing but width: the local label stands for both.
    let in_sync = |remote: &bonsai_git::RemoteBranch| {
        snapshot
            .branches
            .iter()
            .any(|b| b.name == remote.name && b.oid == remote.oid)
    };
    for remote in snapshot
        .remote_branches
        .iter()
        .filter(|r| r.name != "HEAD" && !in_sync(r))
    {
        add(
            &remote.oid,
            GraphLabelKind::Remote,
            format!("{}/{}", remote.remote, remote.name),
        );
    }
    for tag in &snapshot.tags {
        add(&tag.target, GraphLabelKind::Tag, tag.name.clone());
    }
    labels
}

/// The commits on local branches that their upstreams don't have yet,
/// among `commits`: what pushing those branches would send.
///
/// `commits` are in Git's topological order (no parent before its
/// children), so one pass that paints each commit with the tips it is
/// reachable from finds them. A commit's paint is final when the pass
/// reaches it, and the pass stops once no commit painted by the branch
/// alone is left, which is usually within the first few rows rather than
/// the whole loaded history. A tip that isn't loaded yet comes after every
/// loaded commit, so none of them is reachable from it.
#[must_use]
pub fn unpushed(snapshot: &Snapshot, commits: &[CommitInfo]) -> HashSet<Oid> {
    const BRANCH: u8 = 1;
    const UPSTREAM: u8 = 2;
    let mut out = HashSet::new();
    for branch in &snapshot.branches {
        // Against where it pushes, which for a fork isn't the upstream.
        let Some(tracking) = branch.outgoing().filter(|t| t.ahead > 0 && !t.gone) else {
            continue;
        };
        let Some(upstream) = snapshot
            .remote_branches
            .iter()
            .find(|r| format!("{}/{}", r.remote, r.name) == tracking.name)
        else {
            continue;
        };
        // Painted commits the pass hasn't reached, and how many of them
        // only the branch reaches.
        let mut paint: HashMap<&Oid, u8> = HashMap::new();
        paint.insert(&branch.oid, BRANCH);
        *paint.entry(&upstream.oid).or_default() |= UPSTREAM;
        let mut branch_only = usize::from(paint[&branch.oid] == BRANCH);
        let mut found = 0u32;
        for commit in commits {
            if branch_only == 0 || found >= tracking.ahead {
                break;
            }
            let Some(flags) = paint.remove(&commit.oid) else {
                continue;
            };
            if flags == BRANCH {
                branch_only -= 1;
                found += 1;
                out.insert(commit.oid.clone());
            }
            for parent in &commit.parents {
                let old = paint.get(parent).copied().unwrap_or(0);
                let new = old | flags;
                if old == new {
                    continue;
                }
                if old == BRANCH {
                    branch_only -= 1;
                }
                if new == BRANCH {
                    branch_only += 1;
                }
                paint.insert(parent, new);
            }
        }
    }
    out
}

/// Whether `target` is on `head`'s first-parent line among `commits` with
/// no merge from it up to `head`: so the commits after it are exactly what
/// a rebase of `target^..head` replays. History lists a commit before its
/// parents, so the walk only looks ahead.
fn on_linear_line(commits: &[CommitInfo], head: &Oid, target: &Oid) -> bool {
    commits_from(commits, head, target).is_some()
}

/// How many commits a rebase from `target`'s parent replays: `target` and
/// those after it up to `head`. `None` unless `target` is on `head`'s own
/// line with no merge between them (see [`on_linear_line`]).
fn commits_from(commits: &[CommitInfo], head: &Oid, target: &Oid) -> Option<usize> {
    let mut at = commits.iter().position(|c| c.oid == *head)?;
    let mut count = 1;
    loop {
        let commit = &commits[at];
        if commit.parents.len() > 1 {
            return None;
        }
        if commit.oid == *target {
            return Some(count);
        }
        let parent = commit.parents.first()?;
        at += 1 + commits[at + 1..].iter().position(|c| c.oid == *parent)?;
        count += 1;
    }
}

/// `main` for `refs/heads/main`, `origin/main` for `refs/remotes/origin/main`.
fn short_ref(name: &str) -> &str {
    name.strip_prefix("refs/heads/")
        .or_else(|| name.strip_prefix("refs/remotes/"))
        .unwrap_or(name)
}

/// The graph row for a commit. Its ref labels are drawn in the row content
/// (see [`HistoryView::render_row`]), where they can shrink.
fn graph_row(commit: &CommitInfo, row: &Row) -> GraphRow {
    let mut graph = GraphRow::new(
        ElementId::Name(commit.oid.as_str().to_owned().into()),
        commit.summary.clone(),
        row.lane,
    )
    .kind(if row.merge {
        GraphNodeKind::Merge
    } else {
        GraphNodeKind::Commit
    })
    .color(row.color);
    for edge in &row.incoming {
        graph = graph.incoming(GraphEdge::new(edge.from, edge.to, edge.color));
    }
    for edge in &row.outgoing {
        graph = graph.outgoing(GraphEdge::new(edge.from, edge.to, edge.color));
    }
    graph
}

/// A ref label in a history row: it gives up width before the summary
/// does, ending in an ellipsis, and names itself in full on hover.
fn ref_pill(label: &GraphLabel, theme: &UiTheme) -> gpui_kit::AnyElement {
    let c = &theme.colors;
    let (icon, background, foreground, border) = match label.kind {
        GraphLabelKind::Head => (
            LucideIcon::GitBranch,
            c.primary,
            c.primary_foreground,
            c.primary,
        ),
        GraphLabelKind::Branch => (
            LucideIcon::GitBranch,
            c.secondary,
            c.secondary_foreground,
            c.secondary,
        ),
        GraphLabelKind::Remote => (
            LucideIcon::Cloud,
            c.background.opacity(0.),
            c.foreground,
            c.border,
        ),
        GraphLabelKind::Tag => (
            LucideIcon::Tag,
            c.background.opacity(0.),
            c.foreground,
            c.border,
        ),
        GraphLabelKind::Stash => (
            LucideIcon::Archive,
            c.background.opacity(0.),
            c.foreground,
            c.border,
        ),
    };
    div()
        .flex()
        .flex_shrink(1.)
        .min_w(px(36.))
        .max_w(px(180.))
        .items_center()
        .gap(px(4.))
        .h(px(20.))
        .px(px(7.))
        .rounded(px(9999.))
        .border_1()
        .border_color(border)
        .bg(background)
        .text_color(foreground)
        .text_xs()
        .font_weight(gpui_kit::FontWeight::MEDIUM)
        .child(
            gpui_icons::lucide(icon)
                .size(px(12.))
                .flex_shrink_0()
                .text_color(foreground),
        )
        .child(div().min_w_0().truncate().child(label.text.clone()))
        .into_any_element()
}

/// A menu item's work on the refs panel.
type RefsAction = Box<dyn Fn(&mut RefsPanel, &mut Context<RefsPanel>)>;

/// The operation name for [`HistoryView::fetch_full_history`], which
/// History and the diff pane watch for to reload.
pub(crate) const FETCH_FULL_HISTORY: &str = "Fetch full history";

/// How [`HistoryView::fetch_more_history`]'s operation names start.
pub(crate) const FETCH_MORE_HISTORY: &str = "Fetch more history";

/// Whether operation `name` brought in older history, so views reload.
pub(crate) fn fetched_history(name: &str) -> bool {
    name == FETCH_FULL_HISTORY || name.starts_with(FETCH_MORE_HISTORY)
}

/// Where paging through the history stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Paging {
    /// Another page may follow.
    More,
    /// A page is loading.
    Loading,
    /// The history ended.
    End,
}

#[allow(clippy::struct_excessive_bools)]
pub struct HistoryView {
    model: Entity<RepositoryModel>,
    refs: Entity<RefsPanel>,
    graph: CommitGraphState,
    commits: Rc<Vec<CommitInfo>>,
    /// Each loaded commit's index in `commits`, so the selection resolves
    /// to commits without scanning the whole history.
    positions: HashMap<Oid, usize>,
    layout: Layout<Oid>,
    /// The `git log` the next page comes from; taken while a page loads.
    reader: Option<LogReader>,
    /// A commit to page to after a reload, so the selection survives.
    keep: Option<String>,
    /// How far a reload pages looking for `keep` before giving up on it.
    keep_depth: usize,
    labels: Rc<HashMap<Oid, Vec<GraphLabel>>>,
    search: Search,
    paging: Paging,
    /// Whether the repository is a shallow clone, so the history stops
    /// short of its first commit.
    shallow: bool,
    error: Option<SharedString>,
    /// Ignores pages for a search or refresh that has since changed.
    generation: u64,
    /// Whether the view has loaded at all; it waits until first shown.
    started: bool,
    /// The refs the loaded history reflects, to know when to reload.
    refs_key: Option<String>,
    /// Built on first render, which has the window an input needs.
    search_input: Option<Entity<InputState>>,
    /// Text to put in the search field on the next render, which has the
    /// window.
    search_field_text: Option<String>,
    menu: Entity<MenuState>,
    scope: HistoryScope,
    /// Follow only each merge's first parent.
    first_parent: bool,
    /// Leave out merge commits.
    no_merges: bool,
    /// Only commits a branch or tag points at.
    decorated_only: bool,
    /// Revisions the history walks from besides its scope's: see
    /// [`Self::reveal_from`].
    also: Vec<String>,
    scope_menu: Entity<MenuState>,
    tasks: Vec<Task<()>>,
    subscriptions: Vec<Subscription>,
    /// Accounts and HTTP, for the CI marks on commits.
    hosted: Option<HostedEnv>,
    /// How CI went on recently run commits, by full SHA.
    ci: Rc<HashMap<String, CheckState>>,
    ci_read_at: Option<Instant>,
    ci_task: Option<Task<()>>,
    /// The unpushed commits, for the loaded page count and refs they were
    /// worked out for.
    unpushed: Option<(usize, String, Rc<HashSet<Oid>>)>,
    /// The pull requests that hold each commit, for the menu.
    commit_pulls: Option<Entity<CommitPulls>>,
}

/// How long CI marks stand before they are read again.
const CI_STALE: Duration = Duration::from_secs(60);

/// One state for several CI runs on a commit: a failure wins, then a run
/// still going, then a pass, then one waiting to be run by hand.
#[must_use]
pub fn combine_checks(a: CheckState, b: CheckState) -> CheckState {
    let rank = |state| match state {
        CheckState::Failure => 4,
        CheckState::Pending => 3,
        CheckState::Success => 2,
        CheckState::Manual => 1,
        CheckState::Skipped => 0,
    };
    if rank(b) > rank(a) { b } else { a }
}

/// `git format-patch`'s file name for a commit, such as
/// Asks where to save the files of `rev` as a ZIP (or a tarball, by the
/// name typed), then writes them there. `name` is how `rev` reads in the
/// file name: a branch, tag or short hash.
pub fn export_files(model: &Entity<RepositoryModel>, rev: String, name: &str, cx: &mut App) {
    let root = model.read(cx).repository().root().to_path_buf();
    let folder = root.file_name().map_or_else(
        || "repository".to_owned(),
        |f| f.to_string_lossy().into_owned(),
    );
    let prefix = bonsai_git::archive_name(&folder, name);
    let directory = root
        .parent()
        .map_or_else(|| root.clone(), Path::to_path_buf);
    let path = cx.prompt_for_new_path(&directory, Some(&format!("{prefix}.zip")));
    let model = model.downgrade();
    let label = name.to_owned();
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(path))) = path.await else {
            return;
        };
        let _ = model.update(cx, |model, cx| {
            model.run(
                format!("Export {label}"),
                move |repository| repository.archive(&rev, &path, &prefix),
                cx,
            );
        });
    })
    .detach();
}

/// `0001-Fix-the-parser.patch`, with its short hash instead of the number.
#[must_use]
pub fn patch_file_name(oid: &Oid, summary: &str) -> String {
    let mut slug = String::new();
    for c in summary.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 52 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        format!("{}.patch", oid.short())
    } else {
        format!("{}-{slug}.patch", oid.short())
    }
}

/// A menu click that updates the history view.
fn with_this(
    this: &gpui_kit::WeakEntity<HistoryView>,
    f: impl Fn(&mut HistoryView, &mut Context<HistoryView>) + 'static,
) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static {
    let this = this.clone();
    move |_, _, cx| {
        let _ = this.update(cx, |view, cx| f(view, cx));
    }
}
impl EventEmitter<HistoryEvent> for HistoryView {}

/// What changing refs looks like, so a reload happens only when they move.
fn refs_key(snapshot: &Snapshot) -> String {
    let mut key = format!("{:?}", snapshot.head);
    for b in &snapshot.branches {
        key.push_str(&b.name);
        key.push_str(b.oid.as_str());
    }
    for r in &snapshot.remote_branches {
        key.push_str(&r.remote);
        key.push_str(&r.name);
        key.push_str(r.oid.as_str());
    }
    for t in &snapshot.tags {
        key.push_str(&t.name);
        key.push_str(t.target.as_str());
    }
    for hidden in &snapshot.hidden {
        key.push_str(hidden);
    }
    key
}

/// Edit Commits squashing `commits` (newest first) into the oldest, when
/// they are a run of commits each the parent of the one before, with no
/// merges.
fn squash_request(commits: &[&CommitInfo]) -> Option<EditCommits> {
    let (oldest, newer) = commits.split_last()?;
    let linear = commits.iter().all(|c| c.parents.len() == 1)
        && commits
            .windows(2)
            .all(|pair| pair[0].parents.first() == Some(&pair[1].oid));
    (linear && !newer.is_empty()).then(|| EditCommits {
        base: oldest.parents.first().cloned(),
        preset: newer
            .iter()
            .map(|c| (c.oid.clone(), RebaseAction::Squash))
            .collect(),
        test: false,
        paused: false,
    })
}

impl HistoryView {
    pub fn new(
        model: Entity<RepositoryModel>,
        refs: Entity<RefsPanel>,
        cx: &mut Context<Self>,
    ) -> Self {
        let graph = CommitGraphState::new(Vec::new()).expect("an empty graph has no duplicates");
        graph.set_selection_mode(ListSelectionMode::Multiple);
        let menu = cx.new(|cx| MenuState::new(Vec::new(), cx));
        let scope_menu = cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(240.)));
        let subscriptions = vec![
            cx.subscribe(&model, |this, _, event: &RepositoryEvent, cx| {
                if !this.started {
                    return;
                }
                match event {
                    RepositoryEvent::SnapshotChanged => this.refresh_if_refs_moved(cx),
                    // Older commits arrive without moving a branch tip, so
                    // read them in; it's a fetch too, so CI may have news.
                    RepositoryEvent::OperationFinished {
                        name, error: None, ..
                    } if fetched_history(name) => {
                        this.reload(cx);
                        this.read_ci(true, cx);
                    }
                    RepositoryEvent::OperationFinished {
                        name, error: None, ..
                    } if ["Push", "Fetch", "Pull", "Publish", "Force push"]
                        .iter()
                        .any(|verb| name.starts_with(verb)) =>
                    {
                        this.read_ci(true, cx);
                    }
                    RepositoryEvent::FilesEdited | RepositoryEvent::OperationFinished { .. } => {}
                }
            }),
        ];
        Self {
            model,
            refs,
            graph,
            commits: Rc::new(Vec::new()),
            positions: HashMap::new(),
            layout: Layout::new(),
            reader: None,
            keep: None,
            keep_depth: 0,
            labels: Rc::default(),
            search: Search::default(),
            paging: Paging::More,
            shallow: false,
            error: None,
            generation: 0,
            started: false,
            refs_key: None,
            search_input: None,
            search_field_text: None,
            menu,
            scope: HistoryScope::All,
            first_parent: false,
            no_merges: false,
            decorated_only: false,
            also: Vec::new(),
            scope_menu,
            tasks: Vec::new(),
            subscriptions,
            hosted: None,
            ci: Rc::new(HashMap::new()),
            ci_read_at: None,
            ci_task: None,
            unpushed: None,
            commit_pulls: None,
        }
    }

    /// Accounts and HTTP for CI marks, from now on.
    pub fn set_hosted_env(&mut self, env: HostedEnv, cx: &mut Context<Self>) {
        self.hosted = Some(env);
        self.ci_read_at = None;
        self.read_ci(true, cx);
    }

    /// Offers the pull requests that hold the selected commit in its menu,
    /// as they are found.
    pub fn set_commit_pulls(&mut self, pulls: Entity<CommitPulls>, cx: &mut Context<Self>) {
        self.subscriptions
            .push(cx.observe(&pulls, |this, _, cx| this.rebuild_menu(cx)));
        self.commit_pulls = Some(pulls);
    }

    /// How CI went on `oid`, when it ran among the repository's latest runs.
    #[must_use]
    pub fn ci_state(&self, oid: &Oid) -> Option<CheckState> {
        self.ci.get(oid.as_str()).copied()
    }

    /// Reads the latest CI runs for the marks on commits: when `force` is
    /// set, or when the last read is a minute old.
    fn read_ci(&mut self, force: bool, cx: &mut Context<Self>) {
        if !self.started {
            return;
        }
        let fresh = self.ci_read_at.is_some_and(|at| at.elapsed() < CI_STALE);
        if !force && (fresh || self.ci_task.is_some()) {
            return;
        }
        let Some(env) = self.hosted.clone() else {
            return;
        };
        // Also stands when there is no account, so that isn't looked up
        // again on every visit.
        self.ci_read_at = Some(Instant::now());
        let Some((full_name, api, provider)) = read_session(self.model.read(cx).snapshot(), &env)
        else {
            return;
        };
        if !provider.can_list_runs() {
            return;
        }
        self.ci_task = Some(cx.spawn(async move |this, cx| {
            let runs = provider.ci_runs(&api, &full_name, None).await;
            let _ = this.update(cx, |this, cx| {
                this.ci_task = None;
                let Ok(runs) = runs else {
                    return;
                };
                let mut ci: HashMap<String, CheckState> = HashMap::new();
                for run in runs {
                    ci.entry(run.sha)
                        .and_modify(|state| *state = combine_checks(*state, run.state))
                        .or_insert(run.state);
                }
                this.ci = Rc::new(ci);
                cx.notify();
            });
        }));
    }

    #[must_use]
    pub fn commits(&self) -> &[CommitInfo] {
        &self.commits
    }

    #[must_use]
    pub fn graph(&self) -> &CommitGraphState {
        &self.graph
    }

    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.paging == Paging::Loading
    }

    /// Whether the history stops short because this is a shallow clone.
    #[must_use]
    pub fn is_shallow(&self) -> bool {
        self.shallow
    }

    /// Fetches the commits a shallow clone left out; History reloads once
    /// they arrive.
    pub fn fetch_full_history(&mut self, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.run_network(
                FETCH_FULL_HISTORY,
                |repository, _, _| repository.fetch_full_history(),
                cx,
            );
        });
    }

    /// Fetches `commits` more of the history a shallow clone left out;
    /// History reloads once they arrive.
    pub fn fetch_more_history(&mut self, commits: u32, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.run_network(
                format!("{FETCH_MORE_HISTORY} ({commits} commits)"),
                move |repository, _, _| repository.fetch_more_history(commits),
                cx,
            );
        });
    }

    #[must_use]
    pub fn is_exhausted(&self) -> bool {
        self.paging == Paging::End
    }

    /// Loads the first page the first time the view is shown.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if !self.started {
            self.started = true;
            self.reload(cx);
            self.read_ci(true, cx);
        }
    }

    /// Reads CI marks again when they are a minute old.
    pub fn refresh_ci(&mut self, cx: &mut Context<Self>) {
        self.read_ci(false, cx);
    }

    fn refresh_if_refs_moved(&mut self, cx: &mut Context<Self>) {
        let key = self.model.read(cx).snapshot().map(refs_key);
        if key != self.refs_key {
            self.reload(cx);
        }
    }

    /// Reads the history again from the top, keeping as many commits as are
    /// loaded now (so the scroll position and selection survive).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        // Read the first page again, then page on to the selected commit:
        // each page is small, so the window never waits on a whole history.
        self.keep = self.selected().map(|c| c.oid.as_str().to_owned());
        // A commit a rewrite replaced is gone for good; don't page through
        // the whole history looking for it.
        self.keep_depth = self.commits.len() + PAGE;
        self.paging = Paging::More;
        self.load(0, PAGE, cx);
    }

    /// Loads the next page, unless one is loading or the history ended.
    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        if self.paging != Paging::More || !self.started {
            return;
        }
        self.load(self.commits.len(), PAGE, cx);
    }

    fn load(&mut self, skip: usize, limit: usize, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.paging = Paging::Loading;
        if skip == 0 {
            self.rebuild_scope_menu(cx);
        }
        let snapshot = self.model.read(cx).snapshot();
        self.refs_key = snapshot.map(refs_key);
        if skip == 0 {
            self.labels = Rc::new(snapshot.map_or_default(labels));
        }
        let repository = self.model.read(cx).repository().clone();
        let mut filter = self.search.filter.clone();
        filter.first_parent = self.first_parent;
        filter.no_merges = self.no_merges;
        filter.decorated_only = self.decorated_only;
        filter.also.clone_from(&self.also);
        let scope = self.scope.log_scope(snapshot);
        // A new read for the first page; otherwise the next page of the
        // current one.
        let reader = if skip == 0 { None } else { self.reader.take() };
        if skip > 0 && reader.is_none() {
            self.paging = Paging::End;
            cx.notify();
            return;
        }
        let work = cx.background_spawn(async move {
            let mut reader = match reader {
                Some(reader) => reader,
                None => repository.log_reader(&scope, &filter)?,
            };
            let page = reader.next_page(limit)?;
            let shallow = (skip == 0).then(|| repository.is_shallow().unwrap_or(false));
            Ok::<_, bonsai_git::Error>((reader, page, shallow))
        });
        self.tasks.retain(|task| !task.is_ready());
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.paging = Paging::More;
                match result {
                    Ok((reader, page, shallow)) => {
                        this.error = None;
                        if let Some(shallow) = shallow {
                            this.shallow = shallow;
                        }
                        if page.len() < limit || reader.is_done() {
                            this.paging = Paging::End;
                        } else {
                            this.reader = Some(reader);
                        }
                        this.apply(skip, page, cx);
                    }
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn apply(&mut self, skip: usize, page: Vec<CommitInfo>, cx: &mut Context<Self>) {
        if skip == 0 {
            self.layout = Layout::new();
            self.commits = Rc::new(Vec::new());
            self.positions.clear();
        }
        let commits: Vec<Commit<Oid>> = page
            .iter()
            .map(|c| Commit {
                id: c.oid.clone(),
                // A merged branch's commits aren't listed, so its line
                // would never end.
                // Git doesn't rewrite parents past the merges it leaves
                // out, so lines through them would never end: no lines.
                parents: if self.no_merges {
                    Vec::new()
                } else if self.first_parent {
                    c.graph_parents
                        .as_ref()
                        .unwrap_or(&c.parents)
                        .iter()
                        .take(1)
                        .cloned()
                        .collect()
                } else {
                    // An outline draws each to the nearest listed ancestor.
                    c.graph_parents.clone().unwrap_or_else(|| c.parents.clone())
                },
            })
            .collect();
        let laid = self.layout.extend(&commits);
        let rows: Vec<GraphRow> = page
            .iter()
            .zip(&laid)
            .map(|(commit, row)| graph_row(commit, row))
            .collect();
        let first = rows.first().map(|row| row.id.clone());
        // IDs are commit hashes, which a log lists once.
        let _ = if skip == 0 {
            self.graph.replace_rows(rows)
        } else {
            self.graph.append_rows(rows)
        };
        let start = self.commits.len();
        self.positions.extend(
            page.iter()
                .enumerate()
                .map(|(i, c)| (c.oid.clone(), start + i)),
        );
        Rc::make_mut(&mut self.commits).extend(page);
        // Start on the newest commit, so its diff shows at once.
        if skip == 0
            && self.keep.is_none()
            && self.graph.selected().is_empty()
            && let Some(first) = first
        {
            self.graph.set_selected([first]);
        }
        let target = self.search.hash.clone().or_else(|| self.keep.clone());
        if let Some(hash) = target {
            if self.reveal_hash(&hash, cx) {
                self.keep = None;
            } else if self.paging != Paging::End
                && self.commits.len()
                    < if self.search.hash.is_some() {
                        MAX_SEARCH_DEPTH
                    } else {
                        self.keep_depth
                    }
            {
                // Not loaded yet: keep paging until it turns up.
                self.load(self.commits.len(), PAGE, cx);
                return;
            } else if self.keep.take().is_some()
                && let Some(first) = self.graph.row(0)
            {
                // The kept commit is gone: start on the newest again.
                self.graph.set_selected([first.id.clone()]);
                self.graph.reveal(&first.id);
            }
        }
        self.rebuild_menu(cx);
        self.emit_selection(cx);
    }

    /// Selects and scrolls to the loaded commit whose hash starts with
    /// `hash`. Returns whether one was found.
    pub fn reveal_hash(&mut self, hash: &str, cx: &mut Context<Self>) -> bool {
        // A full hash (a kept selection, a revealed commit) is a lookup, so
        // paging back to it doesn't rescan the history on every page.
        let commit = match self.commit(hash) {
            Some(commit) => Some(commit),
            None if self
                .commits
                .first()
                .is_some_and(|c| c.oid.as_str().len() == hash.len()) =>
            {
                None
            }
            None => self
                .commits
                .iter()
                .find(|c| c.oid.as_str().starts_with(hash)),
        };
        let Some(commit) = commit else {
            return false;
        };
        let id = ElementId::Name(commit.oid.as_str().to_owned().into());
        self.graph.set_selected([id.clone()]);
        self.graph.reveal(&id);
        self.rebuild_menu(cx);
        self.emit_selection(cx);
        true
    }

    /// [`Self::reveal`] for a commit no branch or tag reaches, which the
    /// history would never page in: it walks from `rev` too (a pull
    /// request's head, kept at a hidden ref) until another scope is
    /// chosen.
    pub fn reveal_from(&mut self, oid: &Oid, rev: String, cx: &mut Context<Self>) {
        // Read anew: what is loaded doesn't hold its commits.
        let anew = !self.also.contains(&rev);
        if anew {
            self.also = vec![rev];
        }
        self.reveal_in(oid, anew, cx);
    }

    /// Selects `oid`, paging in history until it is loaded. Clears a search
    /// that would hide it, and stops walking from a pull request's head
    /// ([`Self::reveal_from`]): this commit is one the history holds by
    /// itself.
    pub fn reveal(&mut self, oid: &Oid, cx: &mut Context<Self>) {
        let anew = !self.also.is_empty();
        self.also.clear();
        self.reveal_in(oid, anew, cx);
    }

    /// What the history walks from besides its scope, in words, for the
    /// chip that says so and takes it away: `Includes pull request #7`.
    /// `None` while it walks from its scope alone.
    #[must_use]
    pub fn also_label(&self) -> Option<String> {
        let rev = self.also.first()?;
        let pull = rev
            .strip_prefix(bonsai_git::PULL_REFS)
            .and_then(|rest| rest.strip_suffix("/head"));
        Some(match pull {
            Some(number) => format!("Includes pull request #{number}"),
            None => format!("Includes {rev}"),
        })
    }

    /// Stops walking from a pull request's head: the history is its
    /// scope's again.
    pub fn clear_also(&mut self, cx: &mut Context<Self>) {
        if self.also.is_empty() {
            return;
        }
        self.also.clear();
        self.started = true;
        self.paging = Paging::More;
        self.load(0, PAGE, cx);
        cx.notify();
    }

    /// [`Self::reveal`], reading the history `anew` when what it walks
    /// from has changed.
    fn reveal_in(&mut self, oid: &Oid, anew: bool, cx: &mut Context<Self>) {
        self.started = true;
        self.search_field_text = Some(String::new());
        // A commit outside the chosen branch would never page in.
        let had_filter = anew
            || !self.search.filter.is_empty()
            || self.scope != HistoryScope::All
            || self.first_parent
            || self.no_merges
            || self.decorated_only;
        self.scope = HistoryScope::All;
        self.first_parent = false;
        self.no_merges = false;
        self.decorated_only = false;
        self.search = Search {
            filter: LogFilter::default(),
            hash: Some(oid.as_str().to_owned()),
        };
        if had_filter || self.commits.is_empty() {
            self.paging = Paging::More;
            self.load(0, PAGE, cx);
        } else if !self.reveal_hash(oid.as_str(), cx) && self.paging != Paging::End {
            self.load(self.commits.len(), PAGE, cx);
        }
    }

    /// Shows the commits of `scope` only.
    pub fn set_scope(&mut self, scope: HistoryScope, cx: &mut Context<Self>) {
        if scope == self.scope && self.also.is_empty() {
            return;
        }
        self.also.clear();
        self.scope = scope;
        self.started = true;
        self.paging = Paging::More;
        self.load(0, PAGE, cx);
        cx.notify();
    }

    /// Follows only each merge's first parent, or every parent.
    pub fn set_first_parent(&mut self, on: bool, cx: &mut Context<Self>) {
        if on == self.first_parent {
            return;
        }
        self.first_parent = on;
        // Another view of the history: a pull request's head no longer
        // rides along.
        self.also.clear();
        self.started = true;
        self.paging = Paging::More;
        self.rebuild_scope_menu(cx);
        self.load(0, PAGE, cx);
        cx.notify();
    }

    /// Leaves out merge commits, or shows them again.
    pub fn set_no_merges(&mut self, on: bool, cx: &mut Context<Self>) {
        if on == self.no_merges {
            return;
        }
        self.no_merges = on;
        // Another view of the history: a pull request's head no longer
        // rides along.
        self.also.clear();
        self.started = true;
        self.paging = Paging::More;
        self.rebuild_scope_menu(cx);
        self.load(0, PAGE, cx);
        cx.notify();
    }

    /// Shows only the commits a branch or tag points at, or everything.
    pub fn set_decorated_only(&mut self, on: bool, cx: &mut Context<Self>) {
        if on == self.decorated_only {
            return;
        }
        self.decorated_only = on;
        // Another view of the history: a pull request's head no longer
        // rides along.
        self.also.clear();
        self.started = true;
        self.paging = Paging::More;
        self.rebuild_scope_menu(cx);
        self.load(0, PAGE, cx);
        cx.notify();
    }

    #[must_use]
    pub fn first_parent(&self) -> bool {
        self.first_parent
    }

    #[must_use]
    pub fn scope(&self) -> &HistoryScope {
        &self.scope
    }

    /// The scope picker: every branch, the current one, or a local branch.
    fn rebuild_scope_menu(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let pick = |scope: HistoryScope| {
            let this = this.clone();
            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
                let scope = scope.clone();
                let _ = this.update(cx, |view, cx| view.set_scope(scope, cx));
            }
        };
        let current = self.scope.clone();
        let mut items = vec![
            MenuItem::new("history.scope.all", "All Branches")
                .icon(LucideIcon::GitFork)
                .checked(current == HistoryScope::All)
                .on_click(pick(HistoryScope::All)),
            MenuItem::new("history.scope.current", "Current Branch")
                .icon(LucideIcon::GitBranch)
                .checked(current == HistoryScope::Current)
                .on_click(pick(HistoryScope::Current)),
        ];
        let hidden = self.model.read(cx).snapshot().map_or(0, |s| s.hidden.len());
        if hidden > 0 {
            let model = self.model.clone();
            items.push(
                MenuItem::new(
                    "history.scope.show-hidden",
                    if hidden == 1 {
                        "Show 1 Hidden Branch".to_owned()
                    } else {
                        format!("Show {hidden} Hidden Branches")
                    },
                )
                .icon(LucideIcon::Eye)
                .description(if hidden == 1 {
                    "All Branches leaves it out"
                } else {
                    "All Branches leaves them out"
                })
                .on_click(move |_, _, cx| {
                    model.update(cx, |model, cx| {
                        model.run(
                            "Show hidden branches",
                            bonsai_git::Repository::show_all_hidden,
                            cx,
                        );
                    });
                }),
            );
        }
        let branches: Vec<String> = self
            .model
            .read(cx)
            .snapshot()
            .map_or_default(|s| s.branches.iter().map(|b| b.name.clone()).collect());
        if !branches.is_empty() {
            items.push(MenuItem::separator());
            items.push(MenuItem::label("history.scope.branches", "Branches"));
        }
        for name in branches {
            let scope = HistoryScope::Branch(name.clone());
            items.push(
                MenuItem::new(
                    SharedString::from(format!("history.scope.branch.{name}")),
                    name,
                )
                .icon(LucideIcon::GitBranch)
                .checked(current == scope)
                .on_click(pick(scope)),
            );
        }
        let first_parent = self.first_parent;
        items.push(MenuItem::separator());
        items.push(
            MenuItem::new("history.first-parent", "First Parent Only")
                .icon(LucideIcon::GitCommitVertical)
                .checked(first_parent)
                .on_click({
                    let this = this.clone();
                    move |_, _, cx| {
                        let _ =
                            this.update(cx, |view, cx| view.set_first_parent(!first_parent, cx));
                    }
                }),
        );
        let no_merges = self.no_merges;
        items.push(
            MenuItem::new("history.no-merges", "Hide Merges")
                .icon(LucideIcon::GitMerge)
                .checked(no_merges)
                .on_click({
                    let this = this.clone();
                    move |_, _, cx| {
                        let _ = this.update(cx, |view, cx| view.set_no_merges(!no_merges, cx));
                    }
                }),
        );
        let decorated_only = self.decorated_only;
        let follows_path = self.search.filter.path.is_some()
            || self.search.filter.conflict.is_some()
            || self.search.filter.lines.is_some()
            || self.search.filter.function.is_some();
        items.push(
            MenuItem::new("history.decorated-only", "Only Branch Tips and Tags")
                .description(if follows_path {
                    "Not while following a file or folder"
                } else {
                    "Skip the commits in between"
                })
                .disabled(follows_path && !decorated_only)
                .icon(LucideIcon::Tags)
                .checked(decorated_only)
                .on_click(move |_, _, cx| {
                    let _ =
                        this.update(cx, |view, cx| view.set_decorated_only(!decorated_only, cx));
                }),
        );
        self.scope_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Searches for `text` and shows it in the search field.
    pub fn search_for(&mut self, text: &str, cx: &mut Context<Self>) {
        self.started = true;
        self.search_field_text = Some(text.to_owned());
        // A file version may be on any branch, and an outline would name
        // the nearest tip instead of the commit itself.
        if parse_search(text).filter.object.is_some()
            && (self.scope != HistoryScope::All || self.decorated_only)
        {
            self.scope = HistoryScope::All;
            self.decorated_only = false;
            self.search = parse_search(text);
            self.paging = Paging::More;
            self.load(0, PAGE, cx);
            cx.notify();
            return;
        }
        // Why It Conflicts again: the operation may have changed since.
        if parse_search(text) == self.search && self.search.filter.conflict.is_some() {
            self.reload(cx);
            return;
        }
        self.set_search(text, cx);
    }

    /// Adds a filter from the search filters popover to the search field,
    /// with the cursor after it ready for its value.
    pub fn insert_search_filter(
        &mut self,
        prefix: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.ensure_search(window, cx);
        let text = add_search_filter(&input.read(cx).value(), prefix);
        input.update(cx, |input, cx| {
            input.set_value(text.clone(), window, cx);
            input.focus(window, cx);
        });
        self.set_search(&text, cx);
        cx.notify();
    }

    /// The button beside the search field that lists its filters.
    fn render_search_filters(&self, theme: &UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::{InteractiveElement as _, StatefulInteractiveElement as _};

        let view = cx.entity().downgrade();
        let trigger_theme = theme.clone();
        crate::ui::popover::popover("history.search-filters")
            .anchor(gpui_kit::Anchor::TopRight)
            .offset(px(4.))
            .trigger(
                crate::ui::button::style_button(
                    gpui_kit::base::Button::new("history.search-filters.trigger"),
                    false,
                    ButtonVariant::Ghost,
                    ButtonSize::Sm,
                    &trigger_theme,
                )
                .accessibility_label("Search filters")
                .debug_selector(|| "history.search-filters".into())
                .tooltip(|_, cx| crate::ui::tooltip::text_tooltip("Search filters".into(), cx))
                .child(
                    lucide(LucideIcon::ListFilter)
                        .size(px(15.))
                        .text_color(theme.colors.foreground),
                ),
            )
            .content(move |_, _, cx| {
                let theme = UiTheme::read(cx).clone();
                let c = theme.colors;
                let popover = cx.entity();
                crate::ui::popover::popover_popup(
                    "history.search-filters.popup",
                    "Search filters",
                    cx,
                )
                .w(px(280.))
                .gap(px(2.))
                .p(px(6.))
                .child(
                    div()
                        .px(px(8.))
                        .pt(px(4.))
                        .pb(px(2.))
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child("Narrow the search"),
                )
                .children(SEARCH_FILTERS.iter().map(|&(prefix, hint)| {
                    let view = view.clone();
                    let popover = popover.clone();
                    div()
                        .id(SharedString::from(format!(
                            "history.search-filter.{prefix}"
                        )))
                        .debug_selector(move || format!("history.search-filter.{prefix}"))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_sm()
                        .hover(move |style| style.bg(c.accent))
                        .child(
                            div()
                                .font_family(theme.fonts.mono.clone())
                                .text_color(c.foreground)
                                .child(prefix),
                        )
                        .child(div().text_color(c.muted_foreground).child(hint))
                        .on_click(move |_, window, cx| {
                            popover.update(cx, |popover, cx| popover.dismiss(window, cx));
                            let _ = view.update(cx, |view, cx| {
                                view.insert_search_filter(prefix, window, cx);
                            });
                        })
                }))
                .child(
                    div()
                        .px(px(8.))
                        .pt(px(4.))
                        .pb(px(2.))
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child("Or paste a commit hash."),
                )
            })
    }

    /// Applies the search field's text.
    pub fn set_search(&mut self, text: &str, cx: &mut Context<Self>) {
        let search = parse_search(text);
        if search == self.search {
            return;
        }
        // A search for commits is of the history as its scope has it:
        // a pull request's head no longer rides along.
        let refilter = search.filter != self.search.filter;
        if search.filter != self.search.filter {
            self.also.clear();
        }
        self.search = search;
        if refilter {
            self.paging = Paging::More;
            self.load(0, PAGE, cx);
        } else if let Some(hash) = self.search.hash.clone() {
            self.reveal_hash(&hash, cx);
        }
    }

    /// The selected commit: the focused one when several are selected, so
    /// the diff pane follows the keyboard.
    #[must_use]
    pub fn selected(&self) -> Option<&CommitInfo> {
        let id = self
            .graph
            .focused()
            .filter(|id| self.graph.is_selected(id))
            .or_else(|| self.graph.selected().into_iter().next())?;
        self.commit_for(&id)
    }

    /// Every selected commit, newest first as History lists them.
    #[must_use]
    pub fn selected_commits(&self) -> Vec<&CommitInfo> {
        // The graph lists the selection in display order, which is the
        // order of `commits`.
        self.graph
            .selected()
            .iter()
            .filter_map(|id| self.commit_for(id))
            .collect()
    }

    /// The loaded commit `oid`, a full hash.
    fn commit(&self, oid: &str) -> Option<&CommitInfo> {
        self.positions.get(oid).and_then(|&i| self.commits.get(i))
    }

    /// The loaded commit a graph row ID names.
    fn commit_for(&self, id: &ElementId) -> Option<&CommitInfo> {
        self.index_of(id).and_then(|i| self.commits.get(i))
    }

    /// The index in `commits` of the row ID `id`.
    fn index_of(&self, id: &ElementId) -> Option<usize> {
        let ElementId::Name(name) = id else {
            return None;
        };
        self.positions.get(name.as_ref()).copied()
    }

    /// Tells the workspace what to show in the diff pane.
    pub fn emit_selection(&mut self, cx: &mut Context<Self>) {
        let selected = self
            .selected()
            .map(|c| (c.oid.clone(), SharedString::from(c.summary.clone())));
        cx.emit(HistoryEvent::Selected(selected));
    }

    /// Selects and scrolls to the commit `HEAD` points at.
    pub fn reveal_head(&mut self, cx: &mut Context<Self>) {
        let oid = match &self.model.read(cx).snapshot().map(|s| &s.head) {
            Some(Head::Branch { oid: Some(oid), .. } | Head::Detached { oid }) => oid.clone(),
            _ => return,
        };
        self.reveal(&oid, cx);
    }

    /// Whether the loaded commit `oid` is a merge.
    fn is_merge(&self, oid: &Oid) -> bool {
        self.commit(oid.as_str())
            .is_some_and(|c| c.parents.len() > 1)
    }

    /// Cherry-picks the commit onto the current branch. A merge brings the
    /// changes it merged in, as one commit.
    pub fn cherry_pick(&mut self, oid: Oid, cx: &mut Context<Self>) {
        self.cherry_pick_with(vec![oid], CherryPick::default(), cx);
    }

    /// Cherry-picks `oids` (newest first, as History lists them) onto the
    /// current branch, oldest first, as `options` say. A single merge
    /// brings in what it merged, as one commit.
    pub fn cherry_pick_with(
        &mut self,
        oids: Vec<Oid>,
        mut options: CherryPick,
        cx: &mut Context<Self>,
    ) {
        let what = match oids.as_slice() {
            [oid] => oid.short().to_owned(),
            _ => format!("{} commits", oids.len()),
        };
        let name = if options.no_commit {
            format!("Apply the changes of {what}")
        } else if options.record_origin {
            format!("Cherry-pick {what}, noting the original")
        } else {
            format!("Cherry-pick {what}")
        };
        options.mainline = matches!(oids.as_slice(), [oid] if self.is_merge(oid));
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| {
                    let hashes: Vec<&str> = oids.iter().rev().map(Oid::as_str).collect();
                    repository.cherry_pick_with(&hashes, options).map(drop)
                },
                cx,
            );
        });
    }

    /// Copies `oids` (newest first) onto `branch` without switching to it.
    fn pick_onto(&mut self, oids: Vec<Oid>, branch: String, cx: &mut Context<Self>) {
        let what = match oids.as_slice() {
            [oid] => oid.short().to_owned(),
            _ => format!("{} commits", oids.len()),
        };
        let name = format!("Cherry-pick {what} onto {branch}");
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| {
                    let hashes: Vec<&str> = oids.iter().rev().map(Oid::as_str).collect();
                    match repository.pick_onto(&branch, &hashes)? {
                        bonsai_git::PickedOnto::Done { copied: 0, .. } => {
                            Err(bonsai_git::Error::Refused(format!(
                                "{branch} already has these changes, so nothing was copied."
                            )))
                        }
                        bonsai_git::PickedOnto::Done { .. } => Ok(()),
                        bonsai_git::PickedOnto::Conflicts {
                            position,
                            summary,
                            files,
                            ..
                        } => {
                            let which = if hashes.len() == 1 {
                                format!("“{summary}”")
                            } else {
                                format!("Commit {position} of {}, “{summary}”,", hashes.len())
                            };
                            Err(bonsai_git::Error::Refused(format!(
                                "{which} conflicts with {branch} in {}. {branch} didn't change: switch to it and cherry-pick there to resolve the conflicts.",
                                crate::refs::file_list(&files)
                            )))
                        }
                    }
                },
                cx,
            );
        });
    }

    /// The "Onto Another Branch" submenu: the local branches other than
    /// the current one, to copy `oids` onto without switching.
    fn pick_onto_menu(&self, oids: &[Oid], current: &str, cx: &Context<Self>) -> MenuItem {
        const SHOWN: usize = 25;
        let this = cx.entity().downgrade();
        let mut branches: Vec<String> = self.model.read(cx).snapshot().map_or_default(|s| {
            s.branches
                .iter()
                .filter(|b| b.name != current)
                .map(|b| b.name.clone())
                .collect()
        });
        // Main lines first, then release branches, then the rest by name.
        let rank = |name: &str| match name {
            "main" | "master" | "develop" | "trunk" => 0,
            _ if name.starts_with("release") || name.starts_with("hotfix") => 1,
            _ => 2,
        };
        branches.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.cmp(b)));
        let hidden = branches.len().saturating_sub(SHOWN);
        let old_git =
            self.model.read(cx).repository().git().version() < bonsai_git::PICK_ONTO_SINCE;
        let merge = oids.iter().any(|oid| self.is_merge(oid));
        let root = oids.iter().any(|oid| {
            self.commit(oid.as_str())
                .is_some_and(|c| c.parents.is_empty())
        });
        let mut items: Vec<MenuItem> = branches
            .into_iter()
            .take(SHOWN)
            .enumerate()
            .map(|(index, branch)| {
                let this = this.clone();
                let oids = oids.to_vec();
                MenuItem::new(("history.cherry-pick.onto-branch", index), branch.clone())
                    .icon(LucideIcon::GitBranch)
                    .on_click(move |_, _, cx| {
                        let (oids, branch) = (oids.clone(), branch.clone());
                        let _ = this.update(cx, |view, cx| view.pick_onto(oids, branch, cx));
                    })
            })
            .collect();
        let empty = items.is_empty();
        if hidden > 0 {
            items.push(MenuItem::label(
                "history.cherry-pick.hidden",
                format!("{hidden} more: cherry-pick from those branches"),
            ));
        }
        let item = MenuItem::submenu(
            "history.cherry-pick.other",
            "Onto Another Branch".to_owned(),
            items,
        );
        if old_git {
            item.disabled(true).description("Needs Git 2.40 or later")
        } else if merge {
            item.disabled(true)
                .description("Switch to the branch to cherry-pick a merge")
        } else if root {
            item.disabled(true)
                .description("The first commit has nothing to copy it from")
        } else if empty {
            item.disabled(true)
                .description("There's no other local branch")
        } else {
            item.description("Without switching to it or touching your files")
        }
    }

    /// The Cherry-pick submenu, for `oids`: onto the current branch as
    /// they are, noting the original in the message, or applying the
    /// changes without committing. `onto` is the first row's hint, for a
    /// merge, which brings in what it merged.
    fn cherry_pick_menu(
        &self,
        id: &'static str,
        label: String,
        oids: &[Oid],
        current: &str,
        onto: Option<&'static str>,
        cx: &Context<Self>,
    ) -> MenuItem {
        let this = cx.entity().downgrade();
        let option = |id: &'static str, label: String, options| {
            let this = this.clone();
            let oids = oids.to_vec();
            MenuItem::new(id, label).on_click(move |_, _, cx| {
                let oids = oids.clone();
                let _ = this.update(cx, |view, cx| view.cherry_pick_with(oids, options, cx));
            })
        };
        let first = option(
            "history.cherry-pick.onto",
            format!("Onto {current}"),
            CherryPick::default(),
        );
        MenuItem::submenu(
            id,
            label,
            vec![
                match onto {
                    Some(text) => first.description(text),
                    None => first,
                },
                option(
                    "history.cherry-pick.record",
                    "Note the Original in the Message".to_owned(),
                    CherryPick {
                        record_origin: true,
                        ..CherryPick::default()
                    },
                )
                .description("Adds \u{201c}cherry picked from commit\u{201d} and its hash"),
                option(
                    "history.cherry-pick.no-commit",
                    "Apply Changes without Committing".to_owned(),
                    CherryPick {
                        no_commit: true,
                        ..CherryPick::default()
                    },
                )
                .description("Stages them in Changes, to edit before you commit"),
                MenuItem::separator(),
                self.pick_onto_menu(oids, current, cx),
            ],
        )
        .icon(LucideIcon::Cherry)
    }

    /// Reverts `oids`, newest first.
    pub fn revert_all(&mut self, oids: Vec<Oid>, cx: &mut Context<Self>) {
        let name = format!("Revert {} commits", oids.len());
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| {
                    let hashes: Vec<&str> = oids.iter().map(Oid::as_str).collect();
                    repository.revert_commits(&hashes).map(drop)
                },
                cx,
            );
        });
    }

    /// The menu for several selected commits.
    fn multi_menu(&self, commits: &[&CommitInfo], cx: &mut Context<Self>) -> Vec<MenuItem> {
        let this = cx.entity().downgrade();
        let oids: Vec<Oid> = commits.iter().map(|c| c.oid.clone()).collect();
        let count = oids.len();
        let has_merge = commits.iter().any(|c| c.parents.len() > 1);
        let hashes = oids.iter().map(Oid::as_str).collect::<Vec<_>>().join("\n");
        let squash = squash_request(commits);
        let mut items = vec![
            MenuItem::label("history.multi", format!("{count} commits selected")),
            MenuItem::new("history.copy-all", "Copy Hashes")
                .icon(LucideIcon::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(hashes.clone()));
                }),
        ];
        // History lists newest first, so the second is the older one.
        if let [newer, older] = &oids[..] {
            let (base, head) = (older.clone(), newer.clone());
            items.push(
                MenuItem::new("history.compare", "Compare These Commits")
                    .icon(LucideIcon::GitCompareArrows)
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let (base, head) = (base.clone(), head.clone());
                            let _ = this.update(cx, |_, cx| {
                                cx.emit(HistoryEvent::Compare(base, head));
                            });
                        }
                    }),
            );
        }
        items.extend([
            MenuItem::new("history.copy-patches", "Copy as Patches")
                .icon(LucideIcon::ClipboardCopy)
                .disabled(has_merge)
                .on_click(with_this(&this, {
                    let oids = oids.clone();
                    move |view, cx| view.copy_patches(oids.clone(), cx)
                })),
            MenuItem::new(
                "history.save-patches",
                format!("Save {count} Commits as Patch Series…"),
            )
            .icon(LucideIcon::FileDown)
            .disabled(has_merge)
            .on_click(with_this(&this, {
                let oids = oids.clone();
                move |_, cx| cx.emit(HistoryEvent::SavePatchSeries(oids.clone()))
            })),
        ]);
        if let Some(current) = self.model.read(cx).branch_name() {
            items.extend([
                MenuItem::separator(),
                self.cherry_pick_menu(
                    "history.cherry-pick-all",
                    format!("Cherry-pick {count} Commits"),
                    &oids,
                    &current,
                    None,
                    cx,
                )
                .disabled(has_merge),
                MenuItem::new("history.squash-all", format!("Squash {count} Commits…"))
                    .icon(LucideIcon::Combine)
                    .disabled(squash.is_none())
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            if let Some(request) = squash.clone() {
                                let _ = this.update(cx, |_, cx| {
                                    cx.emit(HistoryEvent::EditCommits(request));
                                });
                            }
                        }
                    }),
                MenuItem::new("history.revert-all", format!("Revert {count} Commits"))
                    .icon(LucideIcon::Undo2)
                    .disabled(has_merge)
                    .on_click(with_this(&this, {
                        let oids = oids.clone();
                        move |view, cx| view.revert_all(oids.clone(), cx)
                    })),
            ]);
        }
        items
    }

    /// Copies the commit as an email-style patch.
    /// Copies what Git reads for `oid`: its whole message, or its
    /// reference (`abc1234 (Summary, 2026-12-01)`).
    fn copy_from_git(&mut self, oid: Oid, what: CopyFromGit, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let text = cx.background_spawn(async move {
            match what {
                CopyFromGit::Message => repository
                    .commit_details(&oid)
                    .map(|details| details.message.trim_end().to_owned()),
                CopyFromGit::Reference => repository.commit_reference(&oid),
            }
        });
        cx.spawn(async move |_, cx| {
            if let Ok(text) = text.await {
                cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text)));
            }
        })
        .detach();
    }

    pub fn copy_patch(&mut self, oid: Oid, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let patch = cx.background_spawn(async move { repository.format_patch(oid.as_str()) });
        cx.spawn(async move |_, cx| {
            if let Ok(patch) = patch.await {
                cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(patch)));
            }
        })
        .detach();
    }

    /// Copies the commits, newest first, as one patch series, oldest first.
    pub fn copy_patches(&mut self, oids: Vec<Oid>, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let patch = cx.background_spawn(async move {
            let commits: Vec<&str> = oids.iter().map(Oid::as_str).collect();
            repository.format_patches(&commits)
        });
        cx.spawn(async move |_, cx| {
            if let Ok(patch) = patch.await {
                cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(patch)));
            }
        })
        .detach();
    }

    /// Asks where to save the commit as a patch file, then writes it.
    pub fn save_patch(&mut self, oid: Oid, summary: &str, cx: &mut Context<Self>) {
        let root = self.model.read(cx).repository().root().to_path_buf();
        let path = cx.prompt_for_new_path(&root, Some(&patch_file_name(&oid, summary)));
        let model = self.model.downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let _ = model.update(cx, |model, cx| {
                model.run(
                    format!("Save {} as a patch", oid.short()),
                    move |repository| repository.save_patch(oid.as_str(), &path),
                    cx,
                );
            });
        })
        .detach();
    }

    /// Adds a commit that undoes the commit. For a merge, that undoes the
    /// changes it merged in.
    pub fn revert(&mut self, oid: Oid, cx: &mut Context<Self>) {
        let name = format!("Revert {}", oid.short());
        let merge = self.is_merge(&oid);
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| {
                    if merge {
                        repository.revert_merge(oid.as_str()).map(drop)
                    } else {
                        repository.revert(oid.as_str()).map(drop)
                    }
                },
                cx,
            );
        });
    }

    /// Folds the staged changes into the commit, keeping its message.
    pub fn amend(&mut self, oid: Oid, cx: &mut Context<Self>) {
        let name = format!("Amend {}", oid.short());
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.amend_commit(oid.as_str()).map(drop),
                cx,
            );
        });
    }

    /// Undoes the commit in the middle of a rebase, leaving its changes in
    /// the work tree to commit again in parts, and shows them.
    pub fn split(&mut self, oid: Oid, cx: &mut Context<Self>) {
        let name = format!("Split {}", oid.short());
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.split_commit(oid.as_str()).map(drop),
                cx,
            );
        });
        cx.emit(HistoryEvent::ShowChanges);
    }

    /// Commits the staged changes as a `fixup!` of the commit, to be
    /// folded in later by Edit Commits.
    pub fn fixup(&mut self, oid: Oid, cx: &mut Context<Self>) {
        let name = format!("Commit fixup for {}", oid.short());
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.fixup_commit(oid.as_str()).map(drop),
                cx,
            );
        });
    }

    /// Asks for a new message for `oid`, starting from its message now, to
    /// commit as an `amend!` that Edit Commits folds in later.
    pub fn reword_later(&mut self, oid: Oid, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let refs = self.refs.downgrade();
        cx.spawn(async move |_, cx| {
            let message = cx
                .background_spawn({
                    let oid = oid.clone();
                    async move { repository.commit_message(oid.as_str()) }
                })
                .await;
            // A commit that has gone since is left alone.
            if let Ok(message) = message {
                let _ = refs.update(cx, |refs, cx| {
                    // Not over a dialog opened meanwhile.
                    if refs.dialog().is_some() {
                        return;
                    }
                    refs.show(
                        RefDialog::RewordLater {
                            oid: oid.as_str().to_owned(),
                            message,
                        },
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    /// Moves `oid` and the commits after it on the current branch onto
    /// `onto` (a full ref name), leaving behind what came before `oid`.
    pub fn move_onto(&mut self, oid: Oid, onto: String, cx: &mut Context<Self>) {
        let label = short_ref(&onto).to_owned();
        let name = match self.line_from(&oid, cx) {
            Some((branch, count)) => {
                format!("Move {} from {branch} onto {label}", commit_count(count))
            }
            None => format!("Move commits from {} onto {label}", oid.short()),
        };
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.move_commits_onto(oid.as_str(), &onto).map(drop),
                cx,
            );
        });
    }

    /// The current branch's name and how many of its commits a rebase from
    /// `oid`'s parent replays, so a finished operation can say "2 commits
    /// on main" instead of a hash.
    fn line_from(&self, oid: &Oid, cx: &App) -> Option<(String, usize)> {
        let snapshot = self.model.read(cx).snapshot()?;
        let head = snapshot.branches.iter().find(|b| b.is_head)?;
        let count = commits_from(&self.commits, &head.oid, oid)?;
        Some((head.name.clone(), count))
    }

    /// Whether `oid` is on the current branch's own line with no merge
    /// after it, so a rebase from its parent replays exactly it and the
    /// commits after it.
    fn on_own_line(&self, oid: &Oid, cx: &App) -> bool {
        self.model
            .read(cx)
            .snapshot()
            .and_then(|s| s.branches.iter().find(|b| b.is_head))
            .is_some_and(|head| on_linear_line(&self.commits, &head.oid, oid))
    }

    /// What a new bisect looks at: what History shows, the branch's own
    /// line in First Parent Only, and only the filtered path's commits.
    #[must_use]
    pub fn bisect_scope(&self) -> bonsai_git::BisectScope {
        bonsai_git::BisectScope {
            first_parent: self.first_parent,
            paths: self.search.filter.path.iter().cloned().collect(),
        }
    }

    /// Push Up to Here, for an unpushed commit before the tip of the
    /// current branch, when its upstream has nothing the branch lacks.
    /// Like Sign Commits from Here, only on the branch's own line: a merge
    /// after the commit hides it.
    fn push_up_to_item(&mut self, commit: &CommitInfo, cx: &mut Context<Self>) -> Option<MenuItem> {
        let snapshot = self.model.read(cx).snapshot()?;
        // It pushes to the upstream, so not for a branch that pushes
        // somewhere else.
        let head = snapshot
            .branches
            .iter()
            .find(|b| b.is_head && b.push.is_none())?
            .clone();
        let tracking = head
            .upstream
            .clone()
            .filter(|t| !t.gone && t.behind == 0 && t.ahead > 1)?;
        if commit.oid == head.oid
            || !self.unpushed_commits(cx).contains(&commit.oid)
            || !self.on_own_line(&commit.oid, cx)
        {
            return None;
        }
        let later = commits_from(&self.commits, &head.oid, &commit.oid)?.checked_sub(1)?;
        let sent = usize::try_from(tracking.ahead).ok()?.checked_sub(later)?;
        let this = cx.entity().downgrade();
        let oid = commit.oid.clone();
        Some(
            MenuItem::new("history.push-up-to", "Push Up to Here")
                .icon(LucideIcon::ArrowUpToLine)
                .description(format!(
                    "Sends {} to {}; {} stay{} local",
                    commit_count(sent),
                    tracking.name,
                    commit_count(later),
                    if later == 1 { "s" } else { "" }
                ))
                .on_click(with_this(&this, move |view, cx| {
                    view.push_up_to(head.name.clone(), oid.clone(), sent, cx);
                })),
        )
    }

    /// Pushes `branch`'s commits up to `oid` to its upstream.
    pub fn push_up_to(&mut self, branch: String, oid: Oid, count: usize, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.run_network(
                format!("Push {} of {branch}", commit_count(count)),
                move |repository, progress, cancel| {
                    repository.push_up_to(&branch, oid.as_str(), Some(progress), Some(cancel))
                },
                cx,
            );
        });
    }

    /// Signs `oid` and the commits after it on the current branch.
    pub fn sign_from(&mut self, oid: Oid, cx: &mut Context<Self>) {
        let name = match self.line_from(&oid, cx) {
            Some((branch, count)) => format!("Sign {} on {branch}", commit_count(count)),
            None => format!("Sign commits from {}", oid.short()),
        };
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.sign_commits_from(oid.as_str()).map(drop),
                cx,
            );
        });
    }

    /// Adds your Signed-off-by to `oid` and the commits after it.
    pub fn sign_off_from(&mut self, oid: Oid, cx: &mut Context<Self>) {
        let name = match self.line_from(&oid, cx) {
            Some((branch, count)) => format!("Sign off {} on {branch}", commit_count(count)),
            None => format!("Sign off commits from {}", oid.short()),
        };
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.sign_off_commits_from(oid.as_str()).map(drop),
                cx,
            );
        });
    }

    /// Join to Earlier History: for a first commit, a submenu of the other
    /// branches, any of which can become its parent, such as an imported
    /// old history.
    fn join_item(&self, commit: &CommitInfo, cx: &mut Context<Self>) -> Option<MenuItem> {
        let snapshot = self.model.read(cx).snapshot()?;
        let mut targets: Vec<(String, bool)> = snapshot
            .branches
            .iter()
            .filter(|b| !b.is_head && b.oid != commit.oid)
            .map(|b| (format!("refs/heads/{}", b.name), false))
            .collect();
        targets.sort_unstable();
        let mut remotes: Vec<(String, bool)> = snapshot
            .remote_branches
            .iter()
            .filter(|r| r.oid != commit.oid && r.name != "HEAD")
            .map(|r| (format!("refs/remotes/{}/{}", r.remote, r.name), true))
            .collect();
        remotes.sort_unstable();
        targets.extend(remotes);
        if targets.is_empty() {
            return None;
        }
        let refs = self.refs.downgrade();
        let items: Vec<MenuItem> = targets
            .into_iter()
            .map(|(name, remote)| {
                let refs = refs.clone();
                let root = commit.oid.as_str().to_owned();
                MenuItem::new(
                    SharedString::from(format!("history.join.{name}")),
                    short_ref(&name).to_owned(),
                )
                .icon(if remote {
                    LucideIcon::Cloud
                } else {
                    LucideIcon::GitBranch
                })
                .on_click(move |_, _, cx| {
                    let _ = refs.update(cx, |refs, cx| {
                        refs.show(
                            RefDialog::JoinHistories {
                                root: root.clone(),
                                earlier: name.clone(),
                            },
                            cx,
                        );
                    });
                })
            })
            .collect();
        Some(
            MenuItem::submenu("history.join", "Join to Earlier History", items)
                .icon(LucideIcon::Merge)
                .description("Gives this first commit an older history as its parent"),
        )
    }

    /// Move Commits from Here onto: a submenu of the other local branches
    /// and the remote branches they track, for a commit on the current
    /// branch's own line with no merge after it.
    fn move_onto_item(
        &self,
        commit: &CommitInfo,
        base: &Oid,
        cx: &mut Context<Self>,
    ) -> Option<MenuItem> {
        let snapshot = self.model.read(cx).snapshot()?;
        let head = snapshot.branches.iter().find(|b| b.is_head)?;
        if !self.on_own_line(&commit.oid, cx) {
            return None;
        }
        let mut targets: Vec<String> = snapshot
            .branches
            .iter()
            .filter(|b| !b.is_head && b.oid != *base)
            .map(|b| format!("refs/heads/{}", b.name))
            .collect();
        targets.sort_unstable();
        let mut remotes: Vec<String> = snapshot
            .remote_branches
            .iter()
            .filter(|r| r.oid != *base)
            .map(|r| format!("{}/{}", r.remote, r.name))
            // Not the current branch's own upstream: that's what Pull does.
            .filter(|name| head.upstream.as_ref().is_none_or(|u| u.name != *name))
            .filter(|name| {
                snapshot
                    .branches
                    .iter()
                    .any(|b| b.upstream.as_ref().is_some_and(|u| u.name == *name))
            })
            .map(|name| format!("refs/remotes/{name}"))
            .collect();
        remotes.sort_unstable();
        targets.extend(remotes);
        if targets.is_empty() {
            return None;
        }
        let this = cx.entity().downgrade();
        let items: Vec<MenuItem> = targets
            .into_iter()
            .map(|target| {
                let oid = commit.oid.clone();
                let remote = target.starts_with("refs/remotes/");
                MenuItem::new(
                    SharedString::from(format!("history.move-onto.{target}")),
                    short_ref(&target).to_owned(),
                )
                .icon(if remote {
                    LucideIcon::Cloud
                } else {
                    LucideIcon::GitBranch
                })
                .on_click(with_this(&this, move |view, cx| {
                    view.move_onto(oid.clone(), target.clone(), cx);
                }))
            })
            .collect();
        Some(
            MenuItem::submenu("history.move-onto", "Move Commits from Here onto", items)
                .icon(LucideIcon::GitPullRequestArrow)
                .description(format!(
                    "Replays this and later commits of {} on another branch",
                    head.name
                )),
        )
    }

    /// The Rewrite submenu: Edit Commits and its shortcuts, for a commit
    /// that isn't a merge. Every row has a hint, so rows are one height.
    fn rewrite_menu(&self, commit: &CommitInfo, cx: &mut Context<Self>) -> Option<MenuItem> {
        if commit.parents.len() > 1 {
            return None;
        }
        let this = cx.entity().downgrade();
        let base = commit.parents.first().cloned();
        let edit = |request: EditCommits| {
            let this = this.clone();
            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
                let _ = this.update(cx, |_, cx| {
                    cx.emit(HistoryEvent::EditCommits(request.clone()));
                });
            }
        };
        let preset = |action| EditCommits {
            base: base.clone(),
            preset: vec![(commit.oid.clone(), action)],
            test: false,
            paused: false,
        };
        // Squashing into the parent edits from the grandparent, if the
        // parent is loaded and isn't a merge.
        let grandparent = base.as_ref().and_then(|parent| {
            self.commit(parent.as_str())
                .filter(|c| c.parents.len() < 2)
                .map(|c| c.parents.first().cloned())
        });
        let mut items = vec![
            MenuItem::new("history.edit", "Edit Commits from Here…")
                .icon(LucideIcon::ListChecks)
                .description("Reorder, reword, squash or drop this and later commits")
                .on_click(edit(EditCommits {
                    base: base.clone(),
                    preset: Vec::new(),
                    test: false,
                    paused: false,
                })),
            MenuItem::new("history.reword", "Reword…")
                .icon(LucideIcon::PencilLine)
                .description("Change its message, author or date")
                .on_click(edit(preset(RebaseAction::Reword))),
            MenuItem::new("history.amend", "Amend with Staged Changes")
                .icon(LucideIcon::GitCommitVertical)
                .description("Adds what's staged to this commit")
                .on_click(with_this(&this, {
                    let oid = commit.oid.clone();
                    move |view, cx| view.amend(oid.clone(), cx)
                })),
            MenuItem::new("history.fixup", "Commit Staged as Fixup")
                .icon(LucideIcon::Bandage)
                .description("A commit marked to fold into this one later")
                .on_click(with_this(&this, {
                    let oid = commit.oid.clone();
                    move |view, cx| view.fixup(oid.clone(), cx)
                })),
        ];
        // A fixup! or amend! of its own would reword the commit it names.
        if !["fixup! ", "amend! ", "squash! "]
            .iter()
            .any(|prefix| commit.summary.starts_with(prefix))
        {
            items.push(
                MenuItem::new("history.reword_later", "Reword Later\u{2026}")
                    .icon(LucideIcon::MessageSquareDiff)
                    .description("Commit a new message to give this one later")
                    .on_click(with_this(&this, {
                        let oid = commit.oid.clone();
                        move |view, cx| view.reword_later(oid.clone(), cx)
                    })),
            );
        }
        if base.is_some() {
            items.push(
                MenuItem::new("history.split", "Split Commit")
                    .icon(LucideIcon::Split)
                    .description("Undoes it, to commit its changes again in parts")
                    .on_click(with_this(&this, {
                        let oid = commit.oid.clone();
                        move |view, cx| view.split(oid.clone(), cx)
                    })),
            );
        }
        if let Some(grandparent) = grandparent {
            items.push(
                MenuItem::new("history.squash", "Squash into Parent…")
                    .icon(LucideIcon::Combine)
                    .description("Joins it with the commit before it")
                    .on_click(edit(EditCommits {
                        base: grandparent,
                        preset: vec![(commit.oid.clone(), RebaseAction::Squash)],
                        test: false,
                        paused: false,
                    })),
            );
        }
        if base.is_none()
            && let Some(item) = self.join_item(commit, cx)
        {
            items.push(item);
        }
        if let Some(item) = base
            .as_ref()
            .and_then(|base| self.move_onto_item(commit, base, cx))
        {
            items.push(item);
        }
        if base.is_some() && self.on_own_line(&commit.oid, cx) {
            items.push(
                MenuItem::new("history.sign", "Sign Commits from Here")
                    .icon(LucideIcon::Signature)
                    .description("Re-creates this and later commits, signed by you")
                    .on_click(with_this(&this, {
                        let oid = commit.oid.clone();
                        move |view, cx| view.sign_from(oid.clone(), cx)
                    })),
            );
            items.push(
                MenuItem::new("history.sign-off", "Sign Off Commits from Here")
                    .icon(LucideIcon::Stamp)
                    .description("Re-creates this and later commits with your Signed-off-by")
                    .on_click(with_this(&this, {
                        let oid = commit.oid.clone();
                        move |view, cx| view.sign_off_from(oid.clone(), cx)
                    })),
            );
        }
        items.extend([
            MenuItem::new("history.test", "Test Commits from Here…")
                .icon(LucideIcon::FlaskConical)
                .description("Runs a command on this and each later commit")
                .on_click(edit(EditCommits {
                    base: base.clone(),
                    preset: Vec::new(),
                    test: true,
                    paused: false,
                })),
            MenuItem::separator(),
            MenuItem::new("history.drop", "Drop…")
                .icon(LucideIcon::Trash)
                .description("Takes it out of the branch")
                .on_click(edit(preset(RebaseAction::Drop))),
        ]);
        Some(MenuItem::submenu("history.rewrite", "Rewrite", items).icon(LucideIcon::PencilRuler))
    }

    fn rebuild_menu(&mut self, cx: &mut Context<Self>) {
        let selected = self.selected_commits();
        if selected.len() > 1 {
            let items = self.multi_menu(&selected, cx);
            self.menu.update(cx, |menu, cx| menu.set_items(items, cx));
            return;
        }
        let Some(commit) = self.selected().cloned() else {
            self.menu
                .update(cx, |menu, cx| menu.set_items(Vec::new(), cx));
            return;
        };
        let this = cx.entity().downgrade();
        let refs = self.refs.downgrade();
        let oid = commit.oid.clone();
        let hash = oid.as_str().to_owned();
        let refs_do = |f: RefsAction| {
            let refs = refs.clone();
            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
                let _ = refs.update(cx, |refs, cx| f(refs, cx));
            }
        };
        let browse = oid.clone();
        let web = self
            .model
            .read(cx)
            .snapshot()
            .and_then(|s| crate::web::repository_web(s, cx));
        let mut items = vec![
            MenuItem::new("history.browse", "Browse Files")
                .icon(LucideIcon::FolderTree)
                .on_click({
                    let this = this.clone();
                    move |_, _, cx| {
                        let _ = this.update(cx, |_, cx| {
                            cx.emit(HistoryEvent::BrowseFiles(browse.clone()));
                        });
                    }
                }),
            MenuItem::new("history.compare-work-tree", "Compare with Work Tree")
                .icon(LucideIcon::GitCompareArrows)
                .on_click({
                    let this = this.clone();
                    let target = bonsai_git::DiffTarget::WorkTreeSince {
                        from: oid.clone(),
                        paths: Vec::new(),
                    };
                    let title: SharedString = format!("Work tree since {}", oid.short()).into();
                    move |_, _, cx| {
                        let _ = this.update(cx, |_, cx| {
                            cx.emit(HistoryEvent::ShowDiff(target.clone(), title.clone()));
                        });
                    }
                }),
            MenuItem::submenu(
                "history.copy-more",
                "Copy",
                copy_items(&commit, web.as_ref(), &this),
            )
            .icon(LucideIcon::Copy),
            MenuItem::submenu(
                "history.export-more",
                "Export",
                vec![
                    MenuItem::new("history.save-patch", "Save as Patch…").on_click(with_this(
                        &this,
                        {
                            let oid = oid.clone();
                            let summary = commit.summary.clone();
                            move |view, cx| view.save_patch(oid.clone(), &summary, cx)
                        },
                    )),
                    MenuItem::new("history.export", "Export Files…").on_click(with_this(&this, {
                        let oid = oid.clone();
                        move |view, cx| {
                            let model = view.model.clone();
                            export_files(&model, oid.as_str().to_owned(), oid.short(), cx);
                        }
                    })),
                ],
            )
            .icon(LucideIcon::FileDown),
            MenuItem::new("history.skip-blame", "Skip in Blame")
                .icon(LucideIcon::EyeOff)
                .description("Look past it in blame, as for reformatting")
                .on_click(with_this(&this, {
                    let oid = oid.clone();
                    move |view, cx| {
                        crate::blame_view::skip_in_blame(&view.model, oid.clone(), cx);
                    }
                })),
            MenuItem::separator(),
            MenuItem::new("history.checkout", "Check Out (Detached)")
                .icon(LucideIcon::GitCommitHorizontal)
                .on_click(refs_do({
                    let hash = hash.clone();
                    Box::new(move |refs, cx| refs.checkout(Checkout::Detached(hash.clone()), cx))
                })),
            MenuItem::new("history.branch", "New Branch Here…")
                .icon(LucideIcon::GitBranchPlus)
                .on_click(refs_do({
                    let hash = hash.clone();
                    Box::new(move |refs, cx| {
                        refs.show(
                            RefDialog::CreateBranch {
                                start: Some(hash.clone()),
                            },
                            cx,
                        );
                    })
                })),
            MenuItem::new("history.tag", "New Tag Here…")
                .icon(LucideIcon::Tag)
                .on_click(refs_do({
                    let hash = hash.clone();
                    Box::new(move |refs, cx| {
                        refs.show(
                            RefDialog::CreateTag {
                                target: Some(hash.clone()),
                            },
                            cx,
                        );
                    })
                })),
        ];
        // Tags that point elsewhere, to move here: newest names first.
        let mut tags: Vec<String> = self.model.read(cx).snapshot().map_or_default(|s| {
            s.tags
                .iter()
                .filter(|tag| tag.target != oid)
                .map(|tag| tag.name.clone())
                .collect()
        });
        if !tags.is_empty() {
            const SHOWN: usize = 25;
            tags.reverse();
            let hidden = tags.len().saturating_sub(SHOWN);
            let mut moves: Vec<MenuItem> = tags
                .into_iter()
                .take(SHOWN)
                .enumerate()
                .map(|(index, tag)| {
                    MenuItem::new(("history.move-tag.tag", index), tag.clone())
                        .icon(LucideIcon::Tag)
                        .on_click(refs_do({
                            let hash = hash.clone();
                            Box::new(move |refs, cx| refs.move_tag(tag.clone(), hash.clone(), cx))
                        }))
                })
                .collect();
            if hidden > 0 {
                moves.push(
                    MenuItem::new("history.move-tag.more", format!("and {hidden} more"))
                        .disabled(true),
                );
            }
            items.push(
                MenuItem::submenu("history.move-tag", "Move Tag Here", moves)
                    .description("Keeps its message; the tag date becomes now")
                    .icon(LucideIcon::Tags),
            );
        }
        if let Some(item) = self.push_up_to_item(&commit, cx) {
            // After Browse, Compare, Copy, Export and their separator.
            items.insert(5, item);
        }
        items.extend(self.pull_items(&commit, &this, cx));
        items.extend(crate::custom_commands::submenu(
            crate::custom_commands::CommandTarget::Commit,
            &crate::custom_commands::CommandSubject::Commit(oid.as_str().to_owned()),
            &self.model.downgrade(),
            cx,
        ));
        let scope = self.bisect_scope();
        let bisecting = self
            .model
            .read(cx)
            .snapshot()
            .is_some_and(|s| s.operation == Some(bonsai_git::InProgress::Bisect));
        let scope_note = scope.describe().filter(|_| !bisecting);
        let bisect =
            |id: &'static str, label: &'static str, verdict: BisectVerdict, goal: BisectGoal| {
                let this = this.clone();
                let oid = oid.clone();
                let scope = scope.clone();
                MenuItem::new(id, label).on_click(move |_, _, cx| {
                    let _ = this.update(cx, |_, cx| {
                        cx.emit(HistoryEvent::Bisect(
                            oid.clone(),
                            verdict,
                            goal,
                            scope.clone(),
                        ));
                    });
                })
            };
        let scoped = |item: MenuItem| match &scope_note {
            Some(note) => item.description(note.clone()),
            None => item,
        };
        items.push(scoped(
            MenuItem::submenu(
                "history.bisect",
                "Find a Bad Commit",
                vec![
                    bisect(
                        "history.bisect.bad",
                        "Mark as Bad (has the problem)",
                        BisectVerdict::Bad,
                        BisectGoal::Bug,
                    ),
                    bisect(
                        "history.bisect.good",
                        "Mark as Good (before the problem)",
                        BisectVerdict::Good,
                        BisectGoal::Bug,
                    ),
                ],
            )
            .icon(LucideIcon::Crosshair),
        ));
        items.push(scoped(
            MenuItem::submenu(
                "history.bisect-fix",
                "Find the Fix",
                vec![
                    bisect(
                        "history.bisect-fix.fixed",
                        "Mark as Fixed (works here)",
                        BisectVerdict::Bad,
                        BisectGoal::Fix,
                    ),
                    bisect(
                        "history.bisect-fix.broken",
                        "Mark as Broken (before the fix)",
                        BisectVerdict::Good,
                        BisectGoal::Fix,
                    ),
                ],
            )
            .icon(LucideIcon::Wrench),
        ));
        if let Some(current) = self.model.read(cx).branch_name() {
            let merge = commit.parents.len() > 1;
            let reset = |id: &'static str, label: &'static str, mode: ResetMode| {
                let hash = hash.clone();
                MenuItem::new(id, label).on_click(refs_do(Box::new(move |refs, cx| {
                    refs.reset(hash.clone(), mode, cx);
                })))
            };
            items.extend([
                MenuItem::separator(),
                self.cherry_pick_menu(
                    "history.cherry-pick",
                    "Cherry-pick".to_owned(),
                    std::slice::from_ref(&oid),
                    &current,
                    merge.then_some("Brings in what the merge did, as one commit"),
                    cx,
                ),
                {
                    let label = if merge { "Revert Merge" } else { "Revert" };
                    let item = MenuItem::new("history.revert", label).icon(LucideIcon::Undo2);
                    if merge {
                        item.description("Undoes what the merge brought in")
                    } else {
                        item
                    }
                }
                .on_click(with_this(&this, {
                    let oid = oid.clone();
                    move |view, cx| view.revert(oid.clone(), cx)
                })),
                MenuItem::submenu(
                    "history.reset",
                    format!("Reset {current} to Here"),
                    vec![
                        reset(
                            "history.reset.soft",
                            "Soft: keep changes staged",
                            ResetMode::Soft,
                        ),
                        reset(
                            "history.reset.mixed",
                            "Mixed: keep changes unstaged",
                            ResetMode::Mixed,
                        ),
                        MenuItem::new("history.reset.hard", "Hard: discard changes…").on_click(
                            refs_do({
                                let hash = hash.clone();
                                Box::new(move |refs, cx| {
                                    refs.show(
                                        RefDialog::ResetHard {
                                            target: hash.clone(),
                                        },
                                        cx,
                                    );
                                })
                            }),
                        ),
                    ],
                )
                .icon(LucideIcon::RotateCcw),
            ]);
            if let Some(rewrite) = self.rewrite_menu(&commit, cx) {
                items.extend([MenuItem::separator(), rewrite]);
            }
        }
        if let Some(web) = web {
            let url = web.commit(&hash);
            items.insert(
                2,
                MenuItem::new("history.open-web", web.open_label())
                    .icon(LucideIcon::ExternalLink)
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        self.menu.update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// For a repository with a hosted remote: the pull requests that hold
    /// `commit`, as far as they're found, and Open Pull Request from Here.
    fn pull_items(
        &self,
        commit: &CommitInfo,
        this: &WeakEntity<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<MenuItem> {
        if !crate::hosted::has_hosted_remote(self.model.read(cx).snapshot()) {
            return Vec::new();
        }
        let sha = commit.oid.as_str().to_owned();
        let pulls = self.commit_pulls.as_ref().map_or_else(Vec::new, |pulls| {
            pulls.update(cx, |pulls, cx| pulls.request(&sha, cx));
            pulls.read(cx).pulls(&sha).to_vec()
        });
        let show = |id: SharedString, label: String, number: u64| {
            let this = this.clone();
            MenuItem::new(id, label).on_click(move |_, _, cx| {
                let _ = this.update(cx, |_, cx| cx.emit(HistoryEvent::ShowPullRequest(number)));
            })
        };
        let mut items = vec![MenuItem::separator()];
        match pulls.as_slice() {
            [] => {}
            [pull] => items.push(
                show(
                    "history.pull".into(),
                    format!("Show Pull Request #{}", pull.number),
                    pull.number,
                )
                .icon(crate::hosted::pull_state_icon(pull.state))
                .description(pull.title.clone()),
            ),
            several => items.push(
                MenuItem::submenu(
                    "history.pulls",
                    "Show Pull Request",
                    several
                        .iter()
                        .map(|pull| {
                            show(
                                format!("history.pull.{}", pull.number).into(),
                                format!("#{} {}", pull.number, pull.title),
                                pull.number,
                            )
                            .icon(crate::hosted::pull_state_icon(pull.state))
                        })
                        .collect::<Vec<_>>(),
                )
                .icon(LucideIcon::GitPullRequest),
            ),
        }
        // Without an account the branch would be made and then neither
        // pushed nor offered as a pull request.
        let connected = self.hosted.as_ref().is_some_and(|env| {
            crate::hosted::has_hosted_account(self.model.read(cx).snapshot(), env)
        });
        if !connected {
            if items.len() == 1 {
                items.clear();
            }
            return items;
        }
        let refs = self.refs.downgrade();
        let start = sha.clone();
        let summary = commit.summary.clone();
        items.push(
            MenuItem::new("history.pull-from-here", "Open Pull Request from Here…")
                .icon(LucideIcon::GitPullRequestCreate)
                .on_click(move |_, _, cx| {
                    let _ = refs.update(cx, |refs, cx| {
                        refs.show(
                            RefDialog::PullFromHere {
                                start: start.clone(),
                                summary: summary.clone(),
                            },
                            cx,
                        );
                    });
                }),
        );
        items
    }

    /// Puts the keyboard in the search box, its text selected.
    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.ensure_search(window, cx);
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    }

    fn ensure_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(input) = &self.search_input {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search commits"));
        self.subscriptions
            .push(cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    // Wait for typing to pause before asking Git again.
                    this.tasks.push(cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(300))
                            .await;
                        let _ = this.update(cx, |this, cx| {
                            let current = this
                                .search_input
                                .as_ref()
                                .map(|i| i.read(cx).value().to_string());
                            if current.as_deref() == Some(text.as_str()) {
                                this.set_search(&text, cx);
                            }
                        });
                    }));
                }
            }));
        self.search_input = Some(input.clone());
        input
    }

    /// The summary keeps the room it needs: ref labels shrink first, and
    /// the author, date and hash columns stay narrow and aligned.
    fn render_row(
        commit: Option<&CommitInfo>,
        labels: &[GraphLabel],
        // How CI went on the commit, and whether any commit has CI.
        ci: (Option<CheckState>, bool),
        // Whether a push would send it.
        unpushed: bool,
        // The operation in progress, to name a conflict's sides.
        operation: Option<bonsai_git::InProgress>,
        theme: &UiTheme,
    ) -> gpui_kit::AnyElement {
        let Some(commit) = commit else {
            return div().into_any_element();
        };
        let c = &theme.colors;
        let when = u64::try_from(commit.author_time)
            .ok()
            .map(|s| std::time::UNIX_EPOCH + Duration::from_secs(s))
            .map_or_default(|at| short_ago(&ago(at)));
        let dark = theme.mode == crate::ui::theme::ThemeMode::Dark;
        let hidden = labels.len().saturating_sub(MAX_LABELS);
        div()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(8.))
            .when(!labels.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_shrink(1.)
                        .min_w_0()
                        .max_w(px(280.))
                        .items_center()
                        .gap(px(4.))
                        .children(labels.iter().take(MAX_LABELS).map(|l| ref_pill(l, theme)))
                        .when(hidden > 0, |this| {
                            this.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.))
                                    .rounded(px(8.))
                                    .bg(c.muted)
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child(format!("+{hidden}")),
                            )
                        }),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(96.))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .when(unpushed, |this| {
                        this.child(
                            lucide(LucideIcon::ArrowUp)
                                .size(px(12.))
                                .flex_shrink_0()
                                .text_color(c.primary),
                        )
                    })
                    .when_some(commit.side, |this, side| {
                        // The conflict resolver's colours for each side.
                        let color = if side == bonsai_git::Side::Ours {
                            c.success
                        } else {
                            c.info
                        };
                        this.child(
                            div()
                                .flex_shrink_0()
                                .px(px(5.))
                                .rounded(px(4.))
                                .border_1()
                                .border_color(color.opacity(0.5))
                                .text_xs()
                                .text_color(color)
                                .child(
                                    // What comes in is the commit's undoing.
                                    if side == bonsai_git::Side::Theirs
                                        && operation == Some(bonsai_git::InProgress::Revert)
                                    {
                                        "Being Reverted"
                                    } else {
                                        bonsai_git::side_name(side, operation)
                                    },
                                ),
                        )
                    })
                    .child(div().min_w_0().truncate().child(commit.summary.clone())),
            )
            // A slot for every row once any commit has CI, so columns line up.
            .when(ci.1, |this| {
                let state = ci.0;
                this.child(
                    div()
                        .flex_shrink_0()
                        .w(px(14.))
                        .flex()
                        .items_center()
                        .when_some(state, |this, state| {
                            let color = match state {
                                CheckState::Success => c.success,
                                CheckState::Failure => c.destructive,
                                CheckState::Pending => c.warning,
                                CheckState::Skipped => c.muted_foreground,
                                CheckState::Manual => c.info,
                            };
                            this.child(lucide(check_icon(state)).size(px(13.)).text_color(color))
                        }),
                )
            })
            // The author's avatar only: the summary and refs need the width
            // more, and the name is a click away in the details.
            .child(div().flex_shrink_0().child(avatar(
                &commit.author_name,
                &commit.author_email,
                px(18.),
                dark,
            )))
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(30.))
                    .flex()
                    .justify_end()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(when),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(54.))
                    .font_family(theme.fonts.mono.clone())
                    .text_xs()
                    .text_color(c.muted_foreground.opacity(0.8))
                    .child(commit.oid.short().to_owned()),
            )
            .into_any_element()
    }
}

/// "1 commit" or "3 commits".
fn commit_count(count: usize) -> String {
    if count == 1 {
        "1 commit".to_owned()
    } else {
        format!("{count} commits")
    }
}

impl HistoryView {
    /// The loaded commits a push would send, worked out again only when
    /// more commits load or the refs move.
    fn unpushed_commits(&mut self, cx: &App) -> Rc<HashSet<Oid>> {
        // The newest loaded commit too: a rewrite can land the new refs
        // before the new commits, with the same count.
        let key = format!(
            "{}\u{1f}{}",
            self.refs_key.as_deref().unwrap_or_default(),
            self.commits.first().map_or("", |c| c.oid.as_str())
        );
        let len = self.commits.len();
        if let Some((l, k, set)) = &self.unpushed
            && *l == len
            && *k == key
        {
            return set.clone();
        }
        let set = Rc::new(
            self.model
                .read(cx)
                .snapshot()
                .map_or_default(|snapshot| unpushed(snapshot, &self.commits)),
        );
        self.unpushed = Some((len, key, set.clone()));
        set
    }
}

impl Render for HistoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.start(cx);
        let search = self.ensure_search(window, cx);
        if let Some(text) = self.search_field_text.take() {
            search.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let commits = self.commits.clone();
        let labels = self.labels.clone();
        let ci = self.ci.clone();
        let unpushed = self.unpushed_commits(cx);
        let operation = self.model.read(cx).snapshot().and_then(|s| s.operation);
        let row_theme = theme.clone();
        let view = cx.entity().downgrade();
        let len = commits.len();
        let empty = if self.paging == Paging::Loading {
            "Reading the history…"
        } else if self.search.filter.is_empty() && !self.no_merges && !self.decorated_only {
            "No commits yet."
        } else if self.search.filter.object.is_some() {
            "No commit has this version. It may not be committed yet."
        } else if self.search.filter.conflict.is_some() {
            "Neither side changed this file since they split."
        } else {
            "No commits match."
        };
        let graph = CommitGraph::new(
            "history.graph",
            "History",
            &self.graph,
            move |_, row: &ListRow, _, _| {
                let commit = commits.get(row.index);
                let refs = commit
                    .and_then(|c| labels.get(&c.oid))
                    .map_or(&[][..], Vec::as_slice);
                let state = commit.and_then(|c| ci.get(c.oid.as_str()).copied());
                let ahead = commit.is_some_and(|c| unpushed.contains(&c.oid));
                Self::render_row(
                    commit,
                    refs,
                    (state, !ci.is_empty()),
                    ahead,
                    operation,
                    &row_theme,
                )
            },
        )
        .empty(
            div()
                .p(px(16.))
                .text_sm()
                .text_color(c.muted_foreground)
                .child(empty),
        )
        .on_event(move |event, _, cx| {
            let _ = view.update(cx, |view, cx| {
                if matches!(
                    event,
                    VirtualListEvent::SelectionChanged | VirtualListEvent::FocusChanged
                ) {
                    view.rebuild_menu(cx);
                    view.emit_selection(cx);
                    let index = view.graph.focused().and_then(|id| view.index_of(&id));
                    if index.is_some_and(|i| i + PREFETCH >= len) {
                        view.load_more(cx);
                    }
                    cx.notify();
                }
            });
        });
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
                        Menu::new(&self.scope_menu, "Show commits from")
                            .trigger_style_with(ghost_trigger(&theme, ButtonSize::Sm))
                            .trigger(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .max_w(px(
                                        if self.first_parent
                                            || self.no_merges
                                            || self.decorated_only
                                        {
                                            260.
                                        } else {
                                            180.
                                        },
                                    ))
                                    .child(
                                        gpui_icons::lucide(if self.scope == HistoryScope::All {
                                            LucideIcon::GitFork
                                        } else {
                                            LucideIcon::GitBranch
                                        })
                                        .size(px(14.))
                                        .flex_none()
                                        .text_color(c.foreground),
                                    )
                                    .child(div().min_w_0().truncate().child({
                                        let mut label = self.scope.label();
                                        if self.first_parent {
                                            label.push_str(", first parent");
                                        }
                                        if self.no_merges {
                                            label.push_str(", no merges");
                                        }
                                        if self.decorated_only {
                                            label.push_str(", tips and tags");
                                        }
                                        label
                                    }))
                                    .child(
                                        gpui_icons::lucide(LucideIcon::ChevronDown)
                                            .size(px(12.))
                                            .flex_none()
                                            .text_color(c.muted_foreground),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&search).aria_label("Search history")),
                    )
                    .child(self.render_search_filters(&theme, cx))
                    .child(
                        crate::workspace::title_bar::bar_button(
                            "history.head",
                            "Jump to HEAD",
                            false,
                            &theme,
                        )
                        .child(
                            gpui_icons::lucide(LucideIcon::LocateFixed)
                                .size(px(15.))
                                .text_color(c.foreground),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.reveal_head(cx))),
                    ),
            )
            // The history holds more than its scope says: said, with a
            // way back.
            .when_some(self.also_label(), |this, label| {
                this.child(
                    div()
                        .flex()
                        .px(px(12.))
                        .py(px(6.))
                        .border_b_1()
                        .border_color(c.border)
                        .child(
                            div()
                                .id("history.also")
                                .debug_selector(|| "history.also".to_owned())
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .pl(px(8.))
                                .pr(px(2.))
                                .h(px(22.))
                                .rounded(px(11.))
                                .bg(c.muted)
                                .text_xs()
                                .text_color(c.foreground)
                                .child(
                                    gpui_icons::lucide(LucideIcon::GitPullRequest)
                                        .size(px(12.))
                                        .text_color(c.muted_foreground),
                                )
                                .child(label)
                                .child(
                                    div()
                                        .id("history.also.remove")
                                        .debug_selector(|| "history.also.remove".to_owned())
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .size(px(18.))
                                        .rounded(px(9.))
                                        .cursor_pointer()
                                        .hover(|this| this.bg(c.border))
                                        .tooltip(|_, cx| {
                                            crate::ui::tooltip::text_tooltip(
                                                "Show the history without this pull request".into(),
                                                cx,
                                            )
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| this.clear_also(cx)))
                                        .child(
                                            gpui_icons::lucide(LucideIcon::X)
                                                .size(px(12.))
                                                .text_color(c.muted_foreground),
                                        ),
                                ),
                        ),
                )
            })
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
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p(px(4.))
                    .child(context_menu(&self.menu, "Commit actions", graph).size_full()),
            )
            .when(self.paging == Paging::End && self.shallow, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(8.))
                        .py(px(6.))
                        .border_t_1()
                        .border_color(c.border)
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child("This clone has only recent history. Fetch older commits:")
                        .child(
                            Button::new("history.deepen.100")
                                .variant(ButtonVariant::Ghost)
                                .label("100")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.fetch_more_history(100, cx);
                                })),
                        )
                        .child(
                            Button::new("history.deepen.1000")
                                .variant(ButtonVariant::Ghost)
                                .label("1,000")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.fetch_more_history(1000, cx);
                                })),
                        )
                        .child(
                            Button::new("history.unshallow")
                                .variant(ButtonVariant::Ghost)
                                .label("All")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.fetch_full_history(cx);
                                })),
                        ),
                )
            })
            .when(self.paging != Paging::End && len > 0, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(8.))
                        .py(px(6.))
                        .border_t_1()
                        .border_color(c.border)
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(format!("{len} commits loaded"))
                        .child(
                            Button::new("history.more")
                                .variant(ButtonVariant::Ghost)
                                .label(if self.paging == Paging::Loading {
                                    "Loading…"
                                } else {
                                    "Load More"
                                })
                                .disabled(self.paging == Paging::Loading)
                                .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
                        ),
                )
            })
    }
}

/// What [`HistoryView::copy_from_git`] asks Git for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyFromGit {
    Message,
    Reference,
}

/// The text the Copy submenu puts on the clipboard straight from the row,
/// as (id, label, text).
fn copy_texts(
    commit: &CommitInfo,
    web: Option<&bonsai_providers::WebRepository>,
) -> Vec<(&'static str, &'static str, String)> {
    let mut texts = vec![
        (
            "history.copy.short",
            "Short Hash",
            commit.oid.short().to_owned(),
        ),
        ("history.copy.summary", "Summary", commit.summary.clone()),
        (
            "history.copy.author",
            "Author",
            format!("{} <{}>", commit.author_name, commit.author_email),
        ),
    ];
    if let Some(web) = web {
        texts.push(("history.copy.link", "Link", web.commit(commit.oid.as_str())));
    }
    texts
}

/// The Copy submenu of a commit's menu.
fn copy_items(
    commit: &CommitInfo,
    web: Option<&bonsai_providers::WebRepository>,
    this: &gpui_kit::WeakEntity<HistoryView>,
) -> Vec<MenuItem> {
    let hash = commit.oid.as_str().to_owned();
    let mut items = vec![
        MenuItem::new("history.copy", "Hash").on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(hash.clone()));
        }),
    ];
    items.extend(
        copy_texts(commit, web)
            .into_iter()
            .map(|(id, label, text)| {
                MenuItem::new(id, label)
                    .description(text.clone())
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                    })
            }),
    );
    for (id, label, what) in [
        ("history.copy.message", "Full Message", CopyFromGit::Message),
        (
            "history.copy.reference",
            "Reference",
            CopyFromGit::Reference,
        ),
    ] {
        let this = this.clone();
        let oid = commit.oid.clone();
        items.push(MenuItem::new(id, label).on_click(move |_, _, cx| {
            let _ = this.update(cx, |view, cx| view.copy_from_git(oid.clone(), what, cx));
        }));
    }
    items.push(
        MenuItem::new("history.copy-patch", "As Patch").on_click(with_this(this, {
            let oid = commit.oid.clone();
            move |view, cx| view.copy_patch(oid.clone(), cx)
        })),
    );
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_run_outweighs_the_others_on_a_commit() {
        use CheckState::{Failure, Manual, Pending, Skipped, Success};
        assert_eq!(combine_checks(Success, Failure), Failure);
        assert_eq!(combine_checks(Failure, Pending), Failure);
        assert_eq!(combine_checks(Success, Pending), Pending);
        assert_eq!(combine_checks(Skipped, Success), Success);
        assert_eq!(combine_checks(Manual, Success), Success);
        assert_eq!(combine_checks(Skipped, Manual), Manual);
    }

    fn commit(oid: &str, parents: &[&str]) -> CommitInfo {
        CommitInfo {
            oid: Oid::new(oid),
            parents: parents.iter().map(|p| Oid::new(*p)).collect(),
            graph_parents: None,
            author_name: "Ada Lovelace".into(),
            author_email: "ada@example.com".into(),
            author_time: 0,
            summary: oid.into(),
            side: None,
        }
    }

    #[test]
    fn copy_offers_the_short_hash_summary_author_and_link() {
        let mut row = commit("0123456789abcdef0123456789abcdef01234567", &[]);
        row.summary = "Fix the gate".into();
        let texts = |web| {
            copy_texts(&row, web)
                .into_iter()
                .map(|(_, label, text)| (label, text))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            texts(None),
            [
                ("Short Hash", "0123456".to_owned()),
                ("Summary", "Fix the gate".to_owned()),
                ("Author", "Ada Lovelace <ada@example.com>".to_owned()),
            ]
        );
        let web = bonsai_providers::WebRepository::from_remote("git@github.com:acme/app.git", None)
            .unwrap();
        assert_eq!(
            texts(Some(&web)).last().unwrap().1,
            "https://github.com/acme/app/commit/0123456789abcdef0123456789abcdef01234567"
        );
    }

    #[test]
    fn moves_only_along_a_linear_first_parent_line() {
        // m merges s into c; t is on top of m.
        let commits = [
            commit("t", &["m"]),
            commit("m", &["c", "s"]),
            commit("s", &["a"]),
            commit("c", &["a"]),
            commit("a", &[]),
        ];
        let oid = Oid::new;
        assert!(on_linear_line(&commits, &oid("t"), &oid("t")));
        assert!(!on_linear_line(&commits, &oid("t"), &oid("m")));
        assert!(!on_linear_line(&commits, &oid("t"), &oid("c")));
        assert!(!on_linear_line(&commits, &oid("t"), &oid("s")));
        assert!(on_linear_line(&commits, &oid("c"), &oid("a")));
        assert!(!on_linear_line(&commits, &oid("s"), &oid("c")));
        assert_eq!(commits_from(&commits, &oid("t"), &oid("t")), Some(1));
        assert_eq!(commits_from(&commits, &oid("c"), &oid("a")), Some(2));
        assert_eq!(short_ref("refs/remotes/origin/main"), "origin/main");
    }

    #[test]
    fn unpushed_is_what_the_upstream_lacks() {
        use bonsai_git::{Branch, RemoteBranch, Tracking};
        // c on top of b on top of a; origin/main is at a, with a merge m
        // of b and a side commit s that the upstream lacks too.
        let commits = [
            commit("m", &["c", "s"]),
            commit("s", &["a"]),
            commit("c", &["b"]),
            commit("b", &["a"]),
            commit("a", &[]),
        ];
        let snapshot = Snapshot {
            head: Head::Branch {
                name: "main".into(),
                oid: Some(Oid::new("m")),
            },
            changes: Vec::new(),
            branches: vec![Branch {
                name: "main".into(),
                oid: Oid::new("m"),
                is_head: true,
                push: None,
                upstream: Some(Tracking {
                    name: "origin/main".into(),
                    gone: false,
                    ahead: 4,
                    behind: 0,
                }),
            }],
            remote_branches: vec![RemoteBranch {
                remote: "origin".into(),
                name: "main".into(),
                oid: Oid::new("a"),
            }],
            tags: Vec::new(),
            remotes: Vec::new(),
            stashes: Vec::new(),
            worktrees: Vec::new(),
            submodules: Vec::new(),
            operation: None,
            resolved_conflicts: Vec::new(),
            descriptions: std::collections::BTreeMap::new(),
            push_default: None,
            remote_heads: std::collections::BTreeMap::new(),
            hidden: Vec::new(),
            skipped: Vec::new(),
            aliases: std::collections::BTreeMap::new(),
            edits: 0,
        };
        let mut found: Vec<_> = unpushed(&snapshot, &commits)
            .into_iter()
            .map(|o| o.as_str().to_owned())
            .collect();
        found.sort();
        assert_eq!(found, ["b", "c", "m", "s"]);
    }

    fn tracking_snapshot(tip: &str, upstream: &str, ahead: u32) -> Snapshot {
        use bonsai_git::{Branch, RemoteBranch, Tracking};
        Snapshot {
            head: Head::Branch {
                name: "main".into(),
                oid: Some(Oid::new(tip)),
            },
            changes: Vec::new(),
            branches: vec![Branch {
                name: "main".into(),
                oid: Oid::new(tip),
                is_head: true,
                push: None,
                upstream: Some(Tracking {
                    name: "origin/main".into(),
                    gone: false,
                    ahead,
                    behind: 1,
                }),
            }],
            remote_branches: vec![RemoteBranch {
                remote: "origin".into(),
                name: "main".into(),
                oid: Oid::new(upstream),
            }],
            tags: Vec::new(),
            remotes: Vec::new(),
            stashes: Vec::new(),
            worktrees: Vec::new(),
            submodules: Vec::new(),
            operation: None,
            resolved_conflicts: Vec::new(),
            descriptions: std::collections::BTreeMap::new(),
            push_default: None,
            remote_heads: std::collections::BTreeMap::new(),
            hidden: Vec::new(),
            skipped: Vec::new(),
            aliases: std::collections::BTreeMap::new(),
            edits: 0,
        }
    }

    fn sorted(set: HashSet<Oid>) -> Vec<String> {
        let mut found: Vec<_> = set.into_iter().map(|o| o.as_str().to_owned()).collect();
        found.sort();
        found
    }

    #[test]
    fn unpushed_skips_what_a_diverged_upstream_has() {
        // main (l2, l1) and origin/main (r1) both grew from b, and the
        // upstream merged a side commit s that main merged too.
        let commits = [
            commit("r1", &["b", "s"]),
            commit("l2", &["l1"]),
            commit("l1", &["b", "s"]),
            commit("s", &["a"]),
            commit("b", &["a"]),
            commit("a", &[]),
        ];
        let snapshot = tracking_snapshot("l2", "r1", 2);
        assert_eq!(sorted(unpushed(&snapshot, &commits)), ["l1", "l2"]);
    }

    #[test]
    fn unpushed_counts_every_loaded_commit_before_an_unloaded_upstream() {
        // origin/main is further down than the loaded page.
        let commits = [commit("c", &["b"]), commit("b", &["a"])];
        let snapshot = tracking_snapshot("c", "a", 2);
        assert_eq!(sorted(unpushed(&snapshot, &commits)), ["b", "c"]);
    }

    #[test]
    fn unpushed_in_a_long_history_is_only_the_new_commit() {
        let mut commits = vec![commit("new", &["c0"])];
        for i in 0..10_000 {
            let parent = format!("c{}", i + 1);
            commits.push(commit(&format!("c{i}"), &[parent.as_str()]));
        }
        let snapshot = tracking_snapshot("new", "c0", 1);
        assert_eq!(sorted(unpushed(&snapshot, &commits)), ["new"]);
    }

    #[test]
    fn a_branch_scope_reads_the_branch_and_its_upstream() {
        use bonsai_git::{Branch, Tracking};
        let branch = |name: &str, upstream: Option<&str>, is_head: bool| Branch {
            name: name.into(),
            oid: Oid::new("a".repeat(40)),
            is_head,
            push: None,
            upstream: upstream.map(|u| Tracking {
                name: u.into(),
                gone: false,
                ahead: 0,
                behind: 0,
            }),
        };
        let snapshot = Snapshot {
            head: Head::Branch {
                name: "main".into(),
                oid: Some(Oid::new("a".repeat(40))),
            },
            changes: Vec::new(),
            branches: vec![
                branch("main", Some("origin/main"), true),
                branch("topic", None, false),
            ],
            remote_branches: Vec::new(),
            tags: Vec::new(),
            remotes: Vec::new(),
            stashes: Vec::new(),
            worktrees: Vec::new(),
            submodules: Vec::new(),
            operation: None,
            resolved_conflicts: Vec::new(),
            descriptions: std::collections::BTreeMap::new(),
            push_default: None,
            remote_heads: std::collections::BTreeMap::new(),
            hidden: Vec::new(),
            skipped: Vec::new(),
            aliases: std::collections::BTreeMap::new(),
            edits: 0,
        };
        let refs = |list: &[&str]| LogScope::Refs(list.iter().map(|r| (*r).to_owned()).collect());
        assert_eq!(HistoryScope::All.log_scope(Some(&snapshot)), LogScope::All);
        assert_eq!(
            HistoryScope::Current.log_scope(Some(&snapshot)),
            refs(&["HEAD", "refs/remotes/origin/main"])
        );
        assert_eq!(
            HistoryScope::Branch("topic".into()).log_scope(Some(&snapshot)),
            refs(&["refs/heads/topic"])
        );
        assert_eq!(HistoryScope::Current.log_scope(None), LogScope::Head);

        // Hidden refs leave All Branches, except the current branch.
        let mut snapshot = snapshot;
        snapshot.hidden = vec!["refs/heads/main".into(), "refs/heads/topic".into()];
        assert_eq!(
            HistoryScope::All.log_scope(Some(&snapshot)),
            LogScope::AllExcept(vec!["refs/heads/topic".into()])
        );
    }

    #[test]
    fn squashes_only_a_run_of_commits_into_the_oldest() {
        let (d, c, b, a) = (
            commit("d", &["c"]),
            commit("c", &["b"]),
            commit("b", &["a"]),
            commit("a", &["base"]),
        );
        let request = squash_request(&[&d, &c, &b]).unwrap();
        assert_eq!(request.base, Some(Oid::new("a")));
        assert_eq!(
            request.preset,
            [
                (Oid::new("d"), RebaseAction::Squash),
                (Oid::new("c"), RebaseAction::Squash)
            ]
        );
        // A gap, a merge or a single commit can't be squashed together.
        assert!(squash_request(&[&d, &b]).is_none());
        let merge = commit("m", &["d", "x"]);
        assert!(squash_request(&[&merge, &d]).is_none());
        assert!(squash_request(&[&a]).is_none());
    }

    #[test]
    fn names_patch_files_after_the_commit() {
        let oid = Oid::new("1a2b3c4d5e6f7a8b9c0d1a2b3c4d5e6f7a8b9c0d");
        assert_eq!(
            patch_file_name(&oid, "Fix the parser's “edge” case!"),
            "1a2b3c4-Fix-the-parser-s-edge-case.patch"
        );
        assert_eq!(patch_file_name(&oid, "…"), "1a2b3c4.patch");
    }

    #[test]
    fn reads_the_search_field() {
        assert_eq!(parse_search("  "), Search::default());
        assert_eq!(
            parse_search("fix crash").filter.message.as_deref(),
            Some("fix crash")
        );
        assert_eq!(
            parse_search("author: Grace").filter.author.as_deref(),
            Some("Grace")
        );
        assert_eq!(
            parse_search("object:ABC1234 path:src").filter,
            LogFilter {
                object: Some("abc1234".into()),
                path: Some(PathBuf::from("src")),
                ..LogFilter::default()
            }
        );
        assert_eq!(
            parse_search("until:3 months crash").filter,
            LogFilter {
                until: Some("3 months ago".into()),
                message: Some("crash".into()),
                ..LogFilter::default()
            }
        );
        assert_eq!(
            parse_search("committer:lin until:2026-01-31")
                .filter
                .committer
                .as_deref(),
            Some("lin")
        );
        assert_eq!(
            parse_search("path:src/ui").filter.path,
            Some(PathBuf::from("src/ui"))
        );
        assert_eq!(
            parse_search("code: retry(3) ").filter.code.as_deref(),
            Some("retry(3)")
        );
        let range = LineRange {
            path: "src/a b.rs".into(),
            start: 10,
            end: 20,
            revision: Some("8e07f0d".into()),
        };
        assert_eq!(
            parse_search(&lines_search(&range)).filter.lines,
            Some(range.clone())
        );
        assert_eq!(
            parse_search("lines:src/a.rs:7")
                .filter
                .lines
                .map(|r| (r.start, r.end, r.revision)),
            Some((7, 7, None))
        );
        assert_eq!(parse_search("lines:src/a.rs").filter.lines, None);
        assert_eq!(
            parse_search(&function_search(&range)).filter.function,
            Some(FunctionLines {
                path: "src/a b.rs".into(),
                at: FunctionAt::Line(10),
                revision: Some("8e07f0d".into()),
            })
        );
        assert_eq!(
            parse_search("function:src/a.rs:Ledger::post")
                .filter
                .function,
            Some(FunctionLines {
                path: "src/a.rs".into(),
                at: FunctionAt::Name("Ledger::post".into()),
                revision: None,
            })
        );
        assert_eq!(parse_search("function:src/a.rs").filter.function, None);
        assert_eq!(
            parse_search("function:A.java:@Override@origin/main")
                .filter
                .function,
            Some(FunctionLines {
                path: "A.java".into(),
                at: FunctionAt::Name("@Override".into()),
                revision: Some("origin/main".into()),
            })
        );
        assert_eq!(
            parse_search("function:A.java:@Override")
                .filter
                .function
                .map(|f| (f.at, f.revision)),
            Some((FunctionAt::Name("@Override".into()), None))
        );
        assert_eq!(parse_search("lines:src/a.rs:9-3").filter.lines, None);
        // A trailer from commit details searches messages for itself.
        assert_eq!(
            parse_search("message:Reviewed-by: Grace  \"G\" path:x")
                .filter
                .message
                .as_deref(),
            Some("Reviewed-by: Grace  \"G\" path:x")
        );
        assert_eq!(
            parse_search("Reviewed-by: Grace Hopper <grace@example.com>")
                .filter
                .message
                .as_deref(),
            Some("Reviewed-by: Grace Hopper <grace@example.com>")
        );
        let combined =
            parse_search(r#"author:"Grace Hopper" since:2w fix crash before:2026-01-31"#);
        assert_eq!(combined.filter.author.as_deref(), Some("Grace Hopper"));
        assert_eq!(combined.filter.since.as_deref(), Some("2 weeks ago"));
        assert_eq!(combined.filter.until.as_deref(), Some("2026-01-31"));
        assert_eq!(combined.filter.message.as_deref(), Some("fix crash"));
        assert_eq!(
            parse_search(&path_search(std::path::Path::new("docs/read me.md")))
                .filter
                .path,
            Some(PathBuf::from("docs/read me.md"))
        );
        assert_eq!(
            parse_search("after:yesterday").filter.since.as_deref(),
            Some("yesterday")
        );
        // A colon in ordinary words is just text.
        assert_eq!(
            parse_search("fix: crash").filter.message.as_deref(),
            Some("fix: crash")
        );
        let hash = parse_search("ABCDEF1");
        assert_eq!(hash.hash.as_deref(), Some("abcdef1"));
        assert!(hash.filter.is_empty());
        // Short or non-hex words are messages.
        assert!(parse_search("abc").hash.is_none());
        assert!(parse_search("deadbeefz").hash.is_none());
    }

    mod app {
        use bonsai_git::{Git, Repository};
        use gpui_kit::TestAppContext;

        use super::super::*;

        fn run(dir: &std::path::Path, args: &[&str]) -> String {
            let git = Git::locate(None).unwrap();
            let mut full = vec![
                "-c",
                "user.name=Ada",
                "-c",
                "user.email=ada@example.com",
                "-c",
                "commit.gpgsign=false",
            ];
            full.extend_from_slice(args);
            git.run(&git.command(full).cwd(dir)).unwrap().stdout_lossy()
        }

        #[test]
        fn search_filters_go_where_the_parser_reads_them() {
            assert_eq!(add_search_filter("", "author:"), "author:");
            assert_eq!(add_search_filter("crash", "author:"), "crash author:");
            assert_eq!(add_search_filter("crash ", "path:"), "crash path:");
            assert_eq!(add_search_filter("crash", "code:"), "code:crash");
            assert_eq!(add_search_filter("code:retry", "code:"), "code:retry");
            // `code:` keeps the message words and drops filters it can't
            // combine with.
            assert_eq!(
                add_search_filter("author:grace crash", "code:"),
                "code:crash"
            );
            assert_eq!(
                add_search_filter("author: grace since:2w", "code:"),
                "code:"
            );
            assert_eq!(add_search_filter("lines:a.rs:1-2", "code:"), "code:");
            assert_eq!(add_search_filter("abc1234", "code:"), "code:abc1234");
            assert_eq!(add_search_filter("crash", "changed:"), "changed:crash");
            assert_eq!(add_search_filter("code:retry", "changed:"), "changed:retry");
            assert_eq!(
                add_search_filter("code:retry(3)", "changed:"),
                "changed:retry\\(3\\)"
            );
            assert_eq!(add_search_filter("changed:a|b", "code:"), "code:a|b");
            assert_eq!(
                parse_search("changed: retry\\(3 ")
                    .filter
                    .changed
                    .as_deref(),
                Some("retry\\(3")
            );
            // A filter still waiting for its value gives way to the next.
            assert_eq!(add_search_filter("author:", "path:"), "path:");
            assert_eq!(add_search_filter("crash author: ", "path:"), "crash path:");
            assert_eq!(
                add_search_filter("author:grace", "path:"),
                "author:grace path:"
            );
            assert_eq!(
                parse_search(&add_search_filter("author:", "path:"))
                    .filter
                    .author,
                None
            );
            // Every filter offered is one the search reads.
            for (prefix, _) in SEARCH_FILTERS {
                let search = parse_search(&format!("{prefix}x"));
                assert_ne!(search.filter, LogFilter::default(), "{prefix}");
                assert!(search.filter.message.is_none(), "{prefix}");
            }
        }

        #[gpui_kit::test]
        fn the_search_filters_popover_inserts_a_filter(cx: &mut TestAppContext) {
            use gpui_kit::Focusable as _;

            cx.update(crate::ui::theme::init);
            let dir = tempfile::tempdir().unwrap();
            let git = Git::locate(None).unwrap();
            let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
            std::fs::write(dir.path().join("a.txt"), "a\n").unwrap();
            run(dir.path(), &["add", "."]);
            run(dir.path(), &["commit", "-qm", "base"]);
            let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
            let refs = cx.new(|cx| RefsPanel::new(model.clone(), cx));
            let (history, cx) =
                cx.add_window_view(|_, cx| HistoryView::new(model.clone(), refs, cx));
            cx.run_until_parked();
            history.update(cx, |view, cx| view.search_for("crash", cx));
            cx.run_until_parked();
            let click = |selector: &'static str, cx: &mut gpui_kit::VisualTestContext| {
                cx.update(|window, cx| window.draw(cx).clear(cx));
                let bounds = cx.debug_bounds(selector).expect(selector);
                cx.simulate_click(bounds.center(), gpui_kit::Modifiers::default());
                cx.run_until_parked();
            };
            click("history.search-filters", cx);
            click("history.search-filter.author:", cx);
            history.update_in(cx, |view, window, cx| {
                let input = view.search_input.clone().unwrap();
                assert_eq!(input.read(cx).value().to_string(), "crash author:");
                assert!(input.read(cx).focus_handle(cx).is_focused(window));
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert!(
                cx.debug_bounds("history.search-filter.path:").is_none(),
                "the popover closed"
            );
        }

        #[gpui_kit::test]
        fn loads_labels_searches_and_cherry_picks(cx: &mut TestAppContext) {
            cx.update(crate::ui::theme::init);
            let dir = tempfile::tempdir().unwrap();
            let git = Git::locate(None).unwrap();
            let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
            // Bonsai's own commits (cherry-pick, revert) need an identity
            // even where Git has no global one, as on CI. It differs from
            // `run`'s, or a pick made in the same second as the original
            // would be the very same commit.
            run(dir.path(), &["config", "user.name", "Grace"]);
            run(dir.path(), &["config", "user.email", "grace@example.com"]);
            std::fs::write(dir.path().join("a.txt"), "a\n").unwrap();
            run(dir.path(), &["add", "."]);
            run(dir.path(), &["commit", "-qm", "base"]);
            run(dir.path(), &["tag", "v1"]);
            run(dir.path(), &["switch", "-qc", "feature"]);
            std::fs::write(dir.path().join("b.txt"), "b\n").unwrap();
            run(dir.path(), &["add", "."]);
            run(dir.path(), &["commit", "-qm", "Add the b file"]);
            run(dir.path(), &["switch", "-q", "main"]);

            let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
            let refs = cx.new(|cx| RefsPanel::new(model.clone(), cx));
            let history = cx.new(|cx| HistoryView::new(model.clone(), refs, cx));
            cx.run_until_parked();
            history.update(cx, HistoryView::start);
            cx.run_until_parked();
            history.read_with(cx, |view, _| {
                let summaries: Vec<&str> =
                    view.commits().iter().map(|c| c.summary.as_str()).collect();
                assert_eq!(summaries, ["Add the b file", "base"]);
                assert!(view.is_exhausted());
                let base = &view.labels[&view.commits()[1].oid];
                let names: Vec<&str> = base.iter().map(|l| l.text.as_ref()).collect();
                assert_eq!(names, ["main", "v1"]);
                assert_eq!(base[0].kind, GraphLabelKind::Head);
            });

            history.update(cx, |view, cx| view.set_search("b file", cx));
            cx.run_until_parked();
            let feature = history.read_with(cx, |view, _| {
                assert_eq!(view.commits().len(), 1);
                view.commits()[0].oid.clone()
            });

            history.update(cx, |view, cx| {
                view.set_search("", cx);
            });
            cx.run_until_parked();
            history.update(cx, |view, cx| {
                assert!(view.reveal_hash(&feature.as_str()[..8], cx));
                assert_eq!(
                    view.selected().map(|c| c.oid.clone()),
                    Some(feature.clone())
                );
                view.cherry_pick(feature.clone(), cx);
            });
            cx.run_until_parked();
            assert!(dir.path().join("b.txt").exists());
            // main moved, so the history reloaded with the picked commit.
            history.read_with(cx, |view, _| {
                assert_eq!(view.commits().len(), 3);
                let picked: Vec<&CommitInfo> = view
                    .commits()
                    .iter()
                    .filter(|c| c.summary == "Add the b file" && c.oid != feature)
                    .collect();
                assert_eq!(picked.len(), 1);
                // The selection survived the reload.
                assert_eq!(view.selected().map(|c| c.oid.clone()), Some(feature));
            });
        }

        #[gpui_kit::test]
        fn reverts_a_merge_commit(cx: &mut TestAppContext) {
            cx.update(crate::ui::theme::init);
            let dir = tempfile::tempdir().unwrap();
            let git = Git::locate(None).unwrap();
            let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
            // Bonsai's own commits (cherry-pick, revert) need an identity
            // even where Git has no global one, as on CI. It differs from
            // `run`'s, or a pick made in the same second as the original
            // would be the very same commit.
            run(dir.path(), &["config", "user.name", "Grace"]);
            run(dir.path(), &["config", "user.email", "grace@example.com"]);
            std::fs::write(dir.path().join("a.txt"), "a\n").unwrap();
            run(dir.path(), &["add", "."]);
            run(dir.path(), &["commit", "-qm", "base"]);
            run(dir.path(), &["switch", "-qc", "feature"]);
            std::fs::write(dir.path().join("b.txt"), "b\n").unwrap();
            run(dir.path(), &["add", "."]);
            run(dir.path(), &["commit", "-qm", "Add the b file"]);
            run(dir.path(), &["switch", "-q", "main"]);
            run(
                dir.path(),
                &["merge", "-q", "--no-ff", "-m", "Merge feature", "feature"],
            );

            let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
            let refs = cx.new(|cx| RefsPanel::new(model.clone(), cx));
            let history = cx.new(|cx| HistoryView::new(model.clone(), refs, cx));
            cx.run_until_parked();
            history.update(cx, HistoryView::start);
            cx.run_until_parked();
            let merge = history.read_with(cx, |view, _| {
                let merge = &view.commits()[0];
                assert_eq!(merge.summary, "Merge feature");
                merge.oid.clone()
            });
            history.update(cx, |view, cx| view.revert(merge, cx));
            cx.run_until_parked();
            assert!(!dir.path().join("b.txt").exists());
            history.read_with(cx, |view, _| {
                assert!(
                    view.commits()[0]
                        .summary
                        .starts_with("Revert \"Merge feature\"")
                );
            });
        }

        #[gpui_kit::test]
        fn showing_an_old_commit_pages_until_it_loads(cx: &mut TestAppContext) {
            use std::fmt::Write as _;

            cx.update(crate::ui::theme::init);
            let dir = tempfile::tempdir().unwrap();
            let git = Git::locate(None).unwrap();
            let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
            // 1,200 commits in one fast-import stream; each continues the branch.
            let mut stream = String::new();
            for n in 1..=1_200 {
                let message = format!("commit {n}");
                let _ = write!(
                    stream,
                    "commit refs/heads/main\ncommitter Ada <ada@example.com> {} +0000\ndata {}\n{message}\n",
                    1_700_000_000 + n,
                    message.len()
                );
                stream.push('\n');
            }
            git.run(
                &git.command(["fast-import", "--quiet"])
                    .cwd(dir.path())
                    .stdin(stream.into_bytes()),
            )
            .unwrap();
            let oldest = git
                .run(
                    &git.command(["rev-list", "--max-parents=0", "main"])
                        .cwd(dir.path()),
                )
                .unwrap()
                .stdout_lossy()
                .trim()
                .to_owned();

            let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
            let refs = cx.new(|cx| RefsPanel::new(model.clone(), cx));
            let history = cx.new(|cx| HistoryView::new(model.clone(), refs, cx));
            cx.run_until_parked();
            history.update(cx, |view, cx| view.reveal(&Oid::new(oldest.clone()), cx));
            cx.run_until_parked();
            history.read_with(cx, |view, _| {
                assert_eq!(view.commits().len(), 1_200);
                assert_eq!(
                    view.selected().map(|c| c.summary.as_str()),
                    Some("commit 1")
                );
                assert_positions(view);
            });

            // A multiple selection resolves through the index map, in
            // display order whatever order it was set in.
            history.update(cx, |view, _| {
                let id =
                    |i: usize| ElementId::Name(view.commits()[i].oid.as_str().to_owned().into());
                view.graph.set_selected([id(1_100), id(3), id(600)]);
                let summaries: Vec<&str> = view
                    .selected_commits()
                    .iter()
                    .map(|c| c.summary.as_str())
                    .collect();
                assert_eq!(summaries, ["commit 1197", "commit 600", "commit 100"]);
                assert!(view.index_of(&ElementId::Name("nope".into())).is_none());
            });

            // A reload starts the map again and keeps it in step.
            history.update(cx, HistoryView::reload);
            cx.run_until_parked();
            history.read_with(cx, |view, _| {
                assert_eq!(view.commits().len(), 1_200);
                assert_positions(view);
            });
        }

        /// Every loaded commit maps to its own index, and nothing else.
        fn assert_positions(view: &HistoryView) {
            assert_eq!(view.positions.len(), view.commits().len());
            for (i, commit) in view.commits().iter().enumerate() {
                assert_eq!(view.positions.get(commit.oid.as_str()), Some(&i));
            }
        }

        #[gpui_kit::test]
        fn a_shallow_clone_fetches_its_full_history(cx: &mut TestAppContext) {
            cx.update(crate::ui::theme::init);
            let dir = tempfile::tempdir().unwrap();
            let git = Git::locate(None).unwrap();
            let source = dir.path().join("source");
            Repository::init(&git, &source, Some("main")).unwrap();
            for n in 1..=4 {
                run(
                    &source,
                    &[
                        "commit",
                        "-q",
                        "--allow-empty",
                        "-m",
                        &format!("commit {n}"),
                    ],
                );
            }
            let options = bonsai_git::CloneOptions {
                shallow: true,
                ..Default::default()
            };
            let repository = Repository::clone_with(
                &git,
                &format!("file://{}", source.display()),
                &dir.path().join("clone"),
                options,
                |_| {},
                None,
            )
            .unwrap();

            let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
            let refs = cx.new(|cx| RefsPanel::new(model.clone(), cx));
            let history = cx.new(|cx| HistoryView::new(model.clone(), refs, cx));
            cx.run_until_parked();
            history.update(cx, HistoryView::start);
            cx.run_until_parked();
            history.read_with(cx, |view, _| {
                assert!(view.is_shallow());
                assert_eq!(view.commits().len(), 1);
            });

            history.update(cx, |view, cx| view.fetch_more_history(1, cx));
            cx.run_until_parked();
            history.read_with(cx, |view, _| {
                assert!(view.is_shallow());
                assert_eq!(view.commits().len(), 2);
            });

            history.update(cx, HistoryView::fetch_full_history);
            cx.run_until_parked();
            history.read_with(cx, |view, _| {
                assert!(!view.is_shallow());
                assert_eq!(view.commits().len(), 4);
            });
        }
    }
}
