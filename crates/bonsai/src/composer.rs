//! The commit composer under the Changes list: summary, body, amend, signing
//! and recent messages (CONTEXT.md: Commit).

use std::time::Instant;

use bonsai_git::{AbsorbPlan, CommitOptions, CommitWarning, Head, Oid, Signing, TrailerKind};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled, Subscription, Task, Window,
    base::Button as BaseButton, div, prelude::FluentBuilder as _, px,
};

use bonsai_providers::{Issue, ItemQuery, Page, StateFilter};

use crate::{
    hosted::{HostedEnv, OpenPage, read_account, read_session},
    repository::{RepositoryEvent, RepositoryModel},
    ui::{
        button::{Button, ButtonSize, ButtonVariant, style_button},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        menu::{Menu, MenuItem, MenuState},
        switch::Switch,
        theme::UiTheme,
        tooltip::text_tooltip,
    },
};

/// Summary length Git tools start to truncate at.
const SUMMARY_SOFT_LIMIT: usize = 50;
const SUMMARY_HARD_LIMIT: usize = 72;
const RECENT_MESSAGES: usize = 10;
const RECENT_AUTHORS: usize = 12;

/// Trailer keys offered when the history uses none.
const COMMON_TRAILERS: [(&str, &str); 6] = [
    ("Reviewed-by", "Who reviewed the change"),
    ("Tested-by", "Who tested it"),
    ("Acked-by", "Who agreed with it"),
    ("Reported-by", "Who reported the problem"),
    ("Fixes", "The issue or commit it fixes"),
    ("Refs", "A related issue or link"),
];

/// Why Commit can't act yet; shown as its tooltip.
const NEEDS_STAGED: &str = "Stage a file to commit";
const NEEDS_SUMMARY: &str = "Write a summary to commit";
const NEEDS_TEMPLATE: &str = "Fill in the commit template to commit";

/// A message with its comment lines (starting with `comment`) removed and
/// spacing trimmed, as `--cleanup=strip` leaves it. For messages Git wrote,
/// such as a merge's, whose comments are notes to the reader.
#[must_use]
pub fn strip_comments(message: &str, comment: &str) -> String {
    tidy(
        &message
            .lines()
            .filter(|line| !line.starts_with(comment))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// `message` with trailing spaces and surrounding blank lines trimmed.
fn tidy(message: &str) -> String {
    message
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

/// `message` without the comment lines it still has from `template`, so
/// Git can keep every other line, ones starting with `#` included.
#[must_use]
pub fn drop_template_comments(message: &str, template: Option<&str>, comment: &str) -> String {
    let Some(template) = template else {
        return message.to_owned();
    };
    let comments: Vec<&str> = template
        .lines()
        .map(str::trim_end)
        .filter(|line| line.starts_with(comment))
        .collect();
    message
        .lines()
        .filter(|line| !(line.starts_with(comment) && comments.contains(&line.trim_end())))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Adds a trailer such as `Co-authored-by: …` to the end of a commit body,
/// after a blank line unless the body already ends in trailers. A trailer
/// already there isn't added twice.
#[must_use]
pub fn add_trailer(body: &str, trailer: &str) -> String {
    let body = body.trim_end();
    if body.lines().any(|line| line.trim() == trailer.trim()) {
        // Started again while still last: leave room for its value.
        let last = body.lines().next_back().unwrap_or_default();
        return if trailer.ends_with(' ') && last.trim() == trailer.trim() {
            format!("{body} ")
        } else {
            body.to_owned()
        };
    }
    if body.is_empty() {
        return trailer.to_owned();
    }
    let last = body.lines().last().unwrap_or_default();
    let gap = if is_trailer(last) { "\n" } else { "\n\n" };
    format!("{body}{gap}{trailer}")
}

/// A trailer line's key and value, such as (`Co-authored-by`, `Ada …`);
/// the value may be empty while it's being typed.
pub(crate) fn trailer_key(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.split_once(':')?;
    let valid = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    (valid && (value.is_empty() || value.starts_with(' '))).then(|| (key, value.trim()))
}

/// Whether a line reads as a Git trailer, such as `Co-authored-by: …`.
pub(crate) fn is_trailer(line: &str) -> bool {
    trailer_key(line.trim_end()).is_some()
}

/// Adds a line that closes an issue, such as `Fixes #12`, as its own
/// paragraph before any trailers at the end, so `Co-authored-by` lines
/// stay last where GitHub reads them.
#[must_use]
pub fn add_issue_reference(body: &str, line: &str) -> String {
    let body = body.trim_end();
    if body.lines().any(|l| l.trim() == line) {
        return body.to_owned();
    }
    let lines: Vec<&str> = body.lines().collect();
    let trailers = lines.iter().rev().take_while(|l| is_trailer(l)).count();
    let starts_paragraph = lines.len() == trailers
        || lines
            .get(lines.len() - trailers - 1)
            .is_some_and(|l| l.trim().is_empty());
    if trailers == 0 || !starts_paragraph {
        return if body.is_empty() {
            line.to_owned()
        } else {
            format!("{body}\n\n{line}")
        };
    }
    let split = lines.len() - trailers;
    let text = lines[..split].join("\n");
    let text = text.trim_end();
    let tail = lines[split..].join("\n");
    if text.is_empty() {
        format!("{line}\n\n{tail}")
    } else {
        format!("{text}\n\n{line}\n\n{tail}")
    }
}

/// Joins the summary and body the way `git commit` expects.
#[must_use]
pub fn compose_message(summary: &str, body: &str) -> String {
    let summary = summary.trim();
    let body = body.trim_end();
    if body.trim().is_empty() {
        summary.to_owned()
    } else {
        format!("{summary}\n\n{body}")
    }
}

/// Splits a message into its summary line and body.
#[must_use]
pub fn split_message(message: &str) -> (String, String) {
    let mut lines = message.trim().splitn(2, '\n');
    let summary = lines.next().unwrap_or_default().trim().to_owned();
    let body = lines.next().unwrap_or_default().trim().to_owned();
    (summary, body)
}

/// The Conventional Commits types offered first, with what each is for.
pub const COMMIT_TYPES: [(&str, &str); 11] = [
    ("feat", "A new feature"),
    ("fix", "A bug fix"),
    ("docs", "Documentation only"),
    ("refactor", "Neither fixes a bug nor adds a feature"),
    ("perf", "Makes something faster"),
    ("test", "Adds or corrects tests"),
    ("build", "The build system or dependencies"),
    ("ci", "CI configuration and scripts"),
    ("style", "Formatting, no change in meaning"),
    ("chore", "Other changes that don't touch the code"),
    ("revert", "Reverts an earlier commit"),
];

/// A summary's Conventional Commits prefix, `type(scope)!: `, split into
/// the type, the scope with its parentheses and `!` (possibly empty), and
/// the rest of the summary.
#[must_use]
pub fn conventional_prefix(summary: &str) -> Option<(&str, &str, &str)> {
    let (head, rest) = summary.split_once(": ")?;
    let kind_end = head
        .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'))
        .unwrap_or(head.len());
    let (kind, tail) = head.split_at(kind_end);
    let scope_ok = tail.is_empty()
        || tail == "!"
        || (tail.starts_with('(')
            && (tail.ends_with(')') || tail.ends_with(")!"))
            && !tail[1..].contains('('));
    // Types are lowercase words, so `Mill: add a` isn't one.
    (kind.chars().next().is_some_and(|c| c.is_ascii_lowercase()) && scope_ok)
        .then_some((kind, tail, rest))
}

/// Whether most of these commit messages follow Conventional Commits, so
/// the composer offers commit types.
#[must_use]
pub fn uses_conventional_commits(messages: &[String]) -> bool {
    let matching = messages
        .iter()
        .filter(|message| conventional_prefix(&split_message(message).0).is_some())
        .count();
    messages.len() >= 3 && matching * 5 >= messages.len() * 3
}

/// `summary` with its Conventional Commits type set to `kind`, keeping any
/// scope and `!`.
#[must_use]
pub fn with_commit_type(summary: &str, kind: &str) -> String {
    match conventional_prefix(summary) {
        Some((_, tail, rest)) => format!("{kind}{tail}: {rest}"),
        None => format!("{kind}: {}", summary.trim_start()),
    }
}

/// The types to offer: the ones this repository's recent messages use,
/// most used first, then the standard ones.
#[must_use]
pub fn commit_types(messages: &[String]) -> Vec<String> {
    let mut seen: Vec<(String, usize)> = Vec::new();
    for message in messages {
        if let Some((kind, ..)) = conventional_prefix(&split_message(message).0) {
            match seen.iter_mut().find(|(k, _)| k == kind) {
                Some((_, count)) => *count += 1,
                None => seen.push((kind.to_owned(), 1)),
            }
        }
    }
    seen.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    let mut types: Vec<String> = seen.into_iter().map(|(kind, _)| kind).collect();
    for (kind, _) in COMMIT_TYPES {
        if !types.iter().any(|k| k == kind) {
            types.push(kind.to_owned());
        }
    }
    types
}

// Amend, sign-off and skipping hooks are independent switches.
#[allow(clippy::struct_excessive_bools)]
pub struct CommitComposer {
    model: Entity<RepositoryModel>,
    summary: Entity<InputState>,
    body: Entity<TextareaState>,
    amend: bool,
    /// The message filled in for Amend, and its reading.
    amended: Option<String>,
    /// The commit Amend was turned on for; only it is replaced.
    amend_head: Option<Oid>,
    amend_task: Option<Task<()>>,
    signing: Option<Signing>,
    recent: Vec<String>,
    /// The commit `recent` was read at, and that reading.
    recent_head: Option<Oid>,
    recent_task: Option<Task<()>>,
    recent_menu: Entity<MenuState>,
    /// The `commit.template` text each new message starts from.
    template: Option<String>,
    /// What starts a comment line, from `core.commentChar`.
    comment: String,
    /// The message Git prepared after a merge or squash merge, which a new
    /// message starts from instead.
    prepared: Option<String>,
    /// Git prepared a message while the box held a draft: offer it.
    offer_prepared: bool,
    /// People who recently committed here, offered as co-authors.
    authors: Vec<(String, String)>,
    authors_menu: Entity<MenuState>,
    /// Trailers recent commits here use, offered with their values.
    trailers: Vec<TrailerKind>,
    trailers_menu: Entity<MenuState>,
    /// The last trailer started from the menu without a value, such as
    /// `Fixes:`, left out of the message while it has none.
    started_trailer: Option<String>,
    /// The recent messages follow Conventional Commits: offer types.
    conventional: bool,
    types_menu: Entity<MenuState>,
    /// Where open issues are read from, for Close an Issue.
    hosted: Option<HostedEnv>,
    /// Open issues on the hosted repository, newest activity first.
    issues: Vec<(u64, String)>,
    issues_menu: Entity<MenuState>,
    issues_task: Option<Task<()>>,
    /// The page `issues` was last read from, until the next read starts:
    /// Issues opens on it rather than ask for it again.
    open_issues: Option<OpenPage<Issue>>,
    /// Commit and Push, and other commit options.
    commit_menu: Entity<MenuState>,
    /// Adds a `Signed-off-by` line; kept per repository.
    sign_off: bool,
    /// Skips the commit hooks for the next commit only.
    skip_hooks: bool,
    /// The next commit records only the message (`--allow-empty`).
    empty: bool,
    /// Where HEAD was when that started; it ends if HEAD moves.
    empty_head: Option<Head>,
    /// Push once the commit in flight lands.
    push_after: bool,
    /// The commit operation in flight, matched against finished operations.
    pending: Option<SharedString>,
    /// Looking through the changes for secrets and large files.
    checking: Option<Task<()>>,
    /// What that found, waiting for Commit Anyway or Cancel.
    warnings: Option<Vec<CommitWarning>>,
    /// Where Absorb would put the staged changes, shown for confirming, or
    /// why it can't.
    absorb: Option<Result<AbsorbPlan, SharedString>>,
    absorb_task: Option<Task<()>>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl CommitComposer {
    pub fn new(
        model: Entity<RepositoryModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let summary = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Summary: what this commit does (required)")
        });
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .placeholder("Description: why, and anything a reviewer should know (optional)")
        });
        let recent_menu = cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(360.)));
        let authors_menu = cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(320.)));
        let trailers_menu = cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(280.)));
        let issues_menu = cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(360.)));
        let commit_menu = cx.new(|cx| MenuState::new(Vec::new(), cx));
        let types_menu = cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(300.)));
        let subscriptions = vec![
            cx.subscribe_in(&summary, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter {
                    secondary: true,
                    shift: true,
                } => this.commit_and_push(cx),
                InputEvent::PressEnter {
                    secondary: true, ..
                } => this.commit(cx),
                // Enter in the summary moves on to the description.
                InputEvent::PressEnter { .. } => {
                    this.body.update(cx, |body, cx| body.focus(window, cx));
                }
                InputEvent::Change => {
                    this.error = None;
                    cx.notify();
                }
                _ => {}
            }),
            cx.subscribe_in(&body, window, |this, _, event, _, cx| {
                if let InputEvent::PressEnter {
                    secondary: true,
                    shift,
                } = event
                {
                    if *shift {
                        this.commit_and_push(cx);
                    } else {
                        this.commit(cx);
                    }
                }
            }),
            cx.subscribe_in(&model, window, |this, _, event, window, cx| match event {
                RepositoryEvent::OperationFinished { name, error, .. }
                    if this.pending.as_ref() == Some(name) =>
                {
                    this.pending = None;
                    let push = std::mem::take(&mut this.push_after);
                    match error {
                        None => {
                            this.amend = false;
                            this.amended = None;
                            this.empty = false;
                            this.empty_head = None;
                            if this.skip_hooks {
                                this.set_skip_hooks(false, cx);
                            }
                            this.reset_message(window, cx);
                            this.load_details(window, cx);
                            this.load_issues(cx);
                            if push {
                                window.dispatch_action(Box::new(crate::commands::Push), cx);
                            }
                        }
                        Some(error) => {
                            this.follow_head(window, cx);
                            this.error = Some(error.clone());
                        }
                    }
                    cx.notify();
                }
                // Undoing a commit brings its message back, ready to commit
                // again; the reset leaves the undone commit in ORIG_HEAD.
                RepositoryEvent::OperationFinished {
                    name, error: None, ..
                } if name.as_ref() == "Undo Commit" => {
                    // What was undone is to be committed again, not added to
                    // the commit before it. A message the user wrote stays.
                    if this.amend {
                        this.switch_amend(false, window, cx);
                    }
                    if this.is_untouched(cx) {
                        this.restore_undone_message(window, cx);
                    }
                    this.follow_head(window, cx);
                    cx.notify();
                }
                // A merge, squash merge or cherry-pick (stopped on conflicts
                // or not, started here or in a terminal) leaves a message
                // ready for the commit that finishes it.
                RepositoryEvent::SnapshotChanged | RepositoryEvent::OperationFinished { .. } => {
                    // Something to commit after all, another branch, or an
                    // operation under way: the empty commit no longer fits.
                    if this.empty {
                        let snapshot = this.model.read(cx).snapshot();
                        let moved = snapshot.is_none_or(|s| {
                            s.operation.is_some() || Some(&s.head) != this.empty_head.as_ref()
                        });
                        if moved || this.staged_count(cx) > 0 || this.tracked_count(cx) > 0 {
                            this.empty = false;
                            this.empty_head = None;
                        }
                    }
                    this.load_prepared(window, cx);
                    this.follow_head(window, cx);
                    cx.notify();
                }
                RepositoryEvent::FilesEdited => {}
            }),
        ];
        let mut this = Self {
            model,
            summary,
            body,
            amend: false,
            amended: None,
            amend_head: None,
            amend_task: None,
            signing: None,
            recent: Vec::new(),
            recent_head: None,
            recent_task: None,
            recent_menu,
            template: None,
            comment: "#".to_owned(),
            offer_prepared: false,
            prepared: None,
            authors: Vec::new(),
            authors_menu,
            trailers: Vec::new(),
            trailers_menu,
            started_trailer: None,
            conventional: false,
            types_menu,
            hosted: None,
            issues: Vec::new(),
            issues_menu,
            issues_task: None,
            open_issues: None,
            commit_menu,
            sign_off: false,
            skip_hooks: false,
            empty: false,
            empty_head: None,
            push_after: false,
            pending: None,
            checking: None,
            warnings: None,
            absorb: None,
            absorb_task: None,
            error: None,
            _subscriptions: subscriptions,
        };
        this.rebuild_commit_menu(cx);
        this.load_details(window, cx);
        this
    }

    fn rebuild_commit_menu(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let items = vec![
            MenuItem::new("composer.commit-push", "Commit and Push")
                .icon(LucideIcon::Upload)
                .shortcut("secondary-shift-enter")
                .on_click({
                    let this = this.clone();
                    move |_, _, cx| {
                        let _ = this.update(cx, CommitComposer::commit_and_push);
                    }
                }),
            MenuItem::new("composer.commit-empty", "Commit Without Changes")
                .icon(LucideIcon::GitCommitHorizontal)
                .description("Records just the message, such as to run CI again")
                .on_click({
                    let this = this.clone();
                    move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.set_empty(true, window, cx));
                    }
                }),
            MenuItem::separator(),
            MenuItem::new("composer.sign-off", "Sign Off")
                .description("Adds Signed-off-by to every commit here")
                .checked(self.sign_off)
                .on_click({
                    let this = this.clone();
                    move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| {
                            let on = !this.sign_off;
                            this.set_sign_off(on, cx);
                        });
                    }
                }),
            MenuItem::new("composer.skip-hooks", "Skip Git Hooks")
                .description("For the next commit only")
                .checked(self.skip_hooks)
                .on_click(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        let on = !this.skip_hooks;
                        this.set_skip_hooks(on, cx);
                    });
                }),
        ];
        self.commit_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Turns `Signed-off-by` lines on or off for this repository.
    pub fn set_sign_off(&mut self, on: bool, cx: &mut Context<Self>) {
        self.sign_off = on;
        let repository = self.model.read(cx).repository().clone();
        cx.background_spawn(async move {
            let _ = repository.set_sign_off(on);
        })
        .detach();
        self.rebuild_commit_menu(cx);
        cx.notify();
    }

    /// Skips the pre-commit and commit-msg hooks for the next commit.
    pub fn set_skip_hooks(&mut self, on: bool, cx: &mut Context<Self>) {
        self.skip_hooks = on;
        self.rebuild_commit_menu(cx);
        cx.notify();
    }

    #[must_use]
    pub fn message(&self, cx: &gpui_kit::App) -> String {
        let body = self.body.read(cx).value();
        // A trailer started from the menu but never given a value is
        // left out; anything typed stays as it is.
        let body = match &self.started_trailer {
            Some(key) => {
                let trimmed = body.trim_end();
                match trimmed.lines().next_back() {
                    Some(last) if last.trim() == key.as_str() => {
                        trimmed[..trimmed.len() - last.len()].trim_end().to_owned()
                    }
                    _ => body.to_string(),
                }
            }
            None => body.to_string(),
        };
        compose_message(&self.summary.read(cx).value(), &body)
    }

    #[must_use]
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    #[must_use]
    pub fn is_amending(&self) -> bool {
        self.amend
    }

    /// Writing a commit with no changes, such as to run CI again.
    #[must_use]
    pub fn is_committing_empty(&self) -> bool {
        self.empty
    }

    /// Starts (or stops) writing a commit that records only its message.
    /// Only with nothing staged or changed to commit, on this branch, with
    /// no operation under way: any of those changing ends it. Stopping
    /// clears the draft.
    pub fn set_empty(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending.is_some() || self.checking.is_some() {
            return;
        }
        self.push_after = false;
        if !on {
            self.empty = false;
            self.empty_head = None;
            self.error = None;
            self.reset_message(window, cx);
            cx.notify();
            return;
        }
        if self.staged_count(cx) > 0 || self.tracked_count(cx) > 0 {
            self.error = Some(
                "There are changes to commit. Commit Without Changes is for when there are none."
                    .into(),
            );
            cx.notify();
            return;
        }
        let Some(snapshot) = self
            .model
            .read(cx)
            .snapshot()
            .filter(|s| s.operation.is_none())
        else {
            return;
        };
        self.empty_head = Some(snapshot.head.clone());
        self.switch_amend(false, window, cx);
        self.empty = true;
        self.error = None;
        self.focus_summary_soon(window);
        cx.notify();
    }

    /// Puts the keyboard in the summary, which is drawn from the next
    /// frame on.
    pub(crate) fn focus_summary_soon(&self, window: &Window) {
        let summary = self.summary.clone();
        window.on_next_frame(move |window, cx| {
            summary.update(cx, |input, cx| input.focus(window, cx));
        });
    }

    pub fn set_message(&mut self, message: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (summary, body) = split_message(message);
        self.summary
            .update(cx, |input, cx| input.set_value(summary, window, cx));
        self.body
            .update(cx, |input, cx| input.set_value(body, window, cx));
        cx.notify();
    }

    /// Whether the message is empty, or the template or Git's prepared
    /// message as it was filled in.
    fn is_untouched(&self, cx: &gpui_kit::App) -> bool {
        let message = self.written(cx);
        message.is_empty()
            || self.is_template(cx)
            || self
                .prepared
                .as_deref()
                .is_some_and(|prepared| message == strip_comments(prepared, &self.comment))
    }

    /// The message as it would be committed: without the template's
    /// comments, but with any line the user wrote, `#` ones too.
    fn written(&self, cx: &gpui_kit::App) -> String {
        tidy(&drop_template_comments(
            &self.message(cx),
            self.template.as_deref(),
            &self.comment,
        ))
    }

    /// Whether the message is the commit template, not yet filled in.
    fn is_template(&self, cx: &gpui_kit::App) -> bool {
        self.template
            .as_deref()
            .is_some_and(|template| self.written(cx) == strip_comments(template, &self.comment))
    }

    /// Empties the message, or fills it with Git's prepared message or the
    /// commit template.
    fn reset_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let start = match &self.prepared {
            Some(prepared) => strip_comments(prepared, &self.comment),
            None => self.template.clone().unwrap_or_default(),
        };
        self.set_message(&start, window, cx);
    }

    /// Puts the undone commit's message back in the box, read from
    /// `ORIG_HEAD` in the background, unless the box was typed in meanwhile.
    fn restore_undone_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.commit_message("ORIG_HEAD") });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(message) = task.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.is_untouched(cx) {
                    this.set_message(&message, window, cx);
                }
            });
        })
        .detach();
    }

    /// Picks up the message Git prepares after a merge, a squash merge or
    /// a conflict, while the message box is untouched.
    fn load_prepared(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.prepared_message() });
        cx.spawn_in(window, async move |this, cx| {
            let prepared = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if prepared == this.prepared {
                    return;
                }
                let untouched = this.is_untouched(cx);
                this.prepared = prepared;
                if untouched && !this.amend {
                    this.reset_message(window, cx);
                    this.offer_prepared = false;
                } else {
                    // Keep the draft, and offer Git's message beside it.
                    this.offer_prepared = this.prepared.is_some();
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether the box offers Git's prepared message over a draft.
    #[must_use]
    pub fn offers_prepared(&self) -> bool {
        self.offer_prepared && self.prepared.is_some()
    }

    /// Replaces the draft with Git's prepared message.
    pub fn use_prepared(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prepared) = self.prepared.clone() {
            self.set_message(&strip_comments(&prepared, &self.comment), window, cx);
        }
        self.offer_prepared = false;
        cx.notify();
    }

    pub fn keep_draft(&mut self, cx: &mut Context<Self>) {
        self.offer_prepared = false;
        cx.notify();
    }

    /// The commit checked out, as last read.
    fn head(&self, cx: &gpui_kit::App) -> Option<Oid> {
        match &self.model.read(cx).snapshot()?.head {
            Head::Branch { oid, .. } => oid.clone(),
            Head::Detached { oid } => Some(oid.clone()),
        }
    }

    /// Reads the recent messages again once another commit is checked out,
    /// and the one being amended unless it was edited.
    fn follow_head(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let head = self.head(cx);
        // Amending itself moves HEAD.
        if self.amend && self.pending.is_none() && head != self.amend_head {
            if self.is_untouched(cx) || self.is_amended_message(cx) {
                self.amend_head.clone_from(&head);
                self.fill_amended(window, cx);
            } else {
                // The message was written for another commit than the one
                // that would be replaced now.
                self.switch_amend(false, window, cx);
                self.error = Some(
                    "Another commit was checked out, so Amend was turned off. Your message is still here."
                        .into(),
                );
                cx.notify();
            }
        }
        if head == self.recent_head {
            return;
        }
        self.recent_head = head;
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move {
            repository
                .recent_messages(RECENT_MESSAGES)
                .unwrap_or_default()
        });
        self.recent_task = Some(cx.spawn(async move |this, cx| {
            let recent = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.recent != recent {
                    this.recent = recent;
                    this.conventional = uses_conventional_commits(&this.recent);
                    this.rebuild_recent_menu(cx);
                    this.rebuild_types_menu(cx);
                    cx.notify();
                }
            });
        }));
    }

    /// Fills the box with the message of the commit being amended, read
    /// now: another branch may have been checked out since the last look.
    /// Leaves a message the user wrote.
    fn fill_amended(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_untouched(cx) && !self.is_amended_message(cx) {
            return;
        }
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move {
            let head = repository.head_commit()?;
            let message = repository.commit_message(head.as_str())?;
            Ok::<_, bonsai_git::Error>((head, message))
        });
        self.amend_task = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok((head, message)) = task.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.amend && (this.is_untouched(cx) || this.is_amended_message(cx)) {
                    this.set_message(&message, window, cx);
                    // As the box holds it, to tell whether it was edited.
                    this.amended = Some(this.message(cx));
                    this.amend_head = Some(head);
                }
            });
        }));
    }

    /// Whether the box holds the amended commit's message as filled in.
    fn is_amended_message(&self, cx: &gpui_kit::App) -> bool {
        self.amended
            .as_deref()
            .is_some_and(|amended| self.message(cx) == amended)
    }

    /// Reads signing settings and recent messages in the background.
    fn load_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recent_head = self.head(cx);
        self.recent_task = None;
        let head = self.recent_head.clone();
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move {
            (
                repository.commit_signing().ok().flatten(),
                repository.sign_off(),
                repository
                    .recent_messages(RECENT_MESSAGES)
                    .unwrap_or_default(),
                repository
                    .recent_authors(RECENT_AUTHORS)
                    .unwrap_or_default(),
                repository.recent_trailers().unwrap_or_default(),
                repository.commit_template().ok().flatten(),
                repository.prepared_message(),
                repository.comment_prefix(),
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let (signing, sign_off, recent, authors, trailers, template, prepared, comment) =
                task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.signing = signing;
                if this.sign_off != sign_off {
                    this.sign_off = sign_off;
                    this.rebuild_commit_menu(cx);
                }
                // Another commit checked out meanwhile has its own reading.
                if this.recent_head == head {
                    this.recent = recent;
                }
                this.authors = authors;
                this.trailers = trailers;
                // A new template fills an untouched message box.
                let untouched = this.is_untouched(cx);
                this.template = template;
                this.comment = comment;
                this.prepared = prepared;
                if untouched {
                    this.reset_message(window, cx);
                    if this.amend {
                        this.fill_amended(window, cx);
                    }
                }
                this.conventional = uses_conventional_commits(&this.recent);
                this.rebuild_recent_menu(cx);
                this.rebuild_authors_menu(cx);
                this.rebuild_trailers_menu(cx);
                this.rebuild_types_menu(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn rebuild_recent_menu(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let items: Vec<MenuItem> = self
            .recent
            .iter()
            .enumerate()
            .map(|(index, message)| {
                let message = message.clone();
                let (summary, _) = split_message(&message);
                let this = this.clone();
                MenuItem::new(("composer.recent", index), summary).on_click(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.set_message(&message, window, cx));
                })
            })
            .collect();
        self.recent_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Whether the composer offers Conventional Commits types.
    #[must_use]
    pub fn offers_types(&self) -> bool {
        self.conventional
    }

    fn rebuild_types_menu(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let heading = MenuItem::label("composer.types", "Commit Type");
        let items: Vec<MenuItem> = std::iter::once(heading)
            .chain(
                commit_types(&self.recent)
                    .into_iter()
                    .enumerate()
                    .map(|(index, kind)| {
                        let description = COMMIT_TYPES
                            .iter()
                            .find(|(k, _)| *k == kind)
                            .map(|(_, d)| *d);
                        let this = this.clone();
                        let item = MenuItem::new(("composer.type", index), kind.clone());
                        let item = match description {
                            Some(description) => item.description(description),
                            None => item,
                        };
                        item.on_click(move |_, window, cx| {
                            let _ = this.update(cx, |this, cx| this.set_type(&kind, window, cx));
                        })
                    }),
            )
            .collect();
        self.types_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Sets the summary's Conventional Commits type, keeping its scope.
    pub fn set_type(&mut self, kind: &str, window: &mut Window, cx: &mut Context<Self>) {
        let summary = with_commit_type(&self.summary.read(cx).value(), kind);
        self.summary.update(cx, |input, cx| {
            input.set_value(summary, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn rebuild_authors_menu(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let heading = MenuItem::label("composer.co-authors", "Add Co-author");
        let items: Vec<MenuItem> = std::iter::once(heading)
            .chain(
                self.authors
                    .iter()
                    .enumerate()
                    .map(|(index, (name, email))| {
                        let trailer = format!("Co-authored-by: {name} <{email}>");
                        let this = this.clone();
                        MenuItem::new(("composer.co-author", index), name.clone())
                            .description(email.clone())
                            .on_click(move |_, window, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.add_co_author(&trailer, window, cx);
                                });
                            })
                    }),
            )
            .collect();
        self.authors_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    fn rebuild_trailers_menu(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let heading = MenuItem::label("composer.trailers", "Add Trailer");
        // Puts `Key: ` at the end of the description to type a value into.
        let start = |id: (&'static str, usize), key: String| {
            let this = this.clone();
            MenuItem::new(id, "New Value…").on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.add_trailer_line(&format!("{key}: "), true, window, cx);
                });
            })
        };
        let items: Vec<MenuItem> = if self.trailers.is_empty() {
            std::iter::once(heading)
                .chain(
                    COMMON_TRAILERS
                        .iter()
                        .enumerate()
                        .map(|(index, (key, about))| {
                            let this = this.clone();
                            MenuItem::new(("composer.trailer.common", index), *key)
                                .description(*about)
                                .on_click(move |_, window, cx| {
                                    let _ = this.update(cx, |this, cx| {
                                        this.add_trailer_line(
                                            &format!("{key}: "),
                                            true,
                                            window,
                                            cx,
                                        );
                                    });
                                })
                        }),
                )
                .collect()
        } else {
            std::iter::once(heading)
                .chain(self.trailers.iter().enumerate().map(|(index, kind)| {
                    let values = kind
                        .values
                        .iter()
                        .enumerate()
                        .map(|(at, value)| {
                            let this = this.clone();
                            let line = format!("{}: {value}", kind.key);
                            MenuItem::new(
                                ("composer.trailer.value", index * 16 + at),
                                value.clone(),
                            )
                            .on_click(move |_, window, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.add_trailer_line(&line, false, window, cx);
                                });
                            })
                        })
                        .chain(std::iter::once(start(
                            ("composer.trailer.new", index),
                            kind.key.clone(),
                        )));
                    MenuItem::submenu(("composer.trailer", index), kind.key.clone(), values)
                }))
                .collect()
        };
        self.trailers_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Adds a trailer line to the description; with `typing`, leaves the
    /// cursor after it to type its value.
    pub fn add_trailer_line(
        &mut self,
        line: &str,
        typing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let body = add_trailer(&self.body.read(cx).value(), line);
        if typing {
            self.started_trailer = Some(line.trim().to_owned());
        }
        let end = body.len();
        self.body.update(cx, |input, cx| {
            input.set_value(body, window, cx);
            if typing {
                // After `Key: `, to type the value.
                input.set_selected_range(end..end, cx);
                input.focus(window, cx);
            }
        });
        cx.notify();
    }

    #[must_use]
    pub fn body_text(&self, cx: &gpui_kit::App) -> String {
        self.body.read(cx).value().to_string()
    }

    #[must_use]
    pub fn body_cursor(&self, cx: &gpui_kit::App) -> usize {
        self.body.read(cx).cursor()
    }

    #[must_use]
    pub fn trailers(&self) -> &[TrailerKind] {
        &self.trailers
    }

    pub fn set_hosted_env(&mut self, env: HostedEnv, cx: &mut Context<Self>) {
        self.hosted = Some(env);
        self.load_issues(cx);
    }

    /// The open issues a commit can close, for Close an Issue.
    #[must_use]
    pub fn issues(&self) -> &[(u64, String)] {
        &self.issues
    }

    /// The first page of `full_name`'s open issues as `account` read it
    /// for Close an Issue, and when: only while it is the newest read
    /// (none has started since) and under a minute old.
    #[must_use]
    pub fn open_issues(&self, full_name: &str, account: &str) -> Option<(&Page<Issue>, Instant)> {
        self.open_issues.as_ref()?.get(full_name, account)
    }

    /// Reads the hosted repository's open issues.
    fn load_issues(&mut self, cx: &mut Context<Self>) {
        let Some(env) = self.hosted.clone() else {
            return;
        };
        let Some((full_name, api, provider)) = read_session(self.model.read(cx).snapshot(), &env)
        else {
            return;
        };
        if !provider.has_issues() {
            return;
        }
        // A read is asked for because the page may have changed.
        self.open_issues = None;
        let account = read_account(self.model.read(cx).snapshot(), &env);
        self.issues_task = Some(cx.spawn(async move |this, cx| {
            let query = ItemQuery {
                state: StateFilter::Open,
                cursor: None,
                search: None,
            };
            let Ok(page) = provider.issues(&api, &full_name, &query).await else {
                return;
            };
            let read_at = Instant::now();
            let _ = this.update(cx, |this, cx| {
                this.issues = page
                    .items
                    .iter()
                    .map(|issue| (issue.number, issue.title.clone()))
                    .collect();
                this.open_issues =
                    account.map(|account| OpenPage::new(full_name, account, read_at, page));
                this.rebuild_issues_menu(cx);
                cx.notify();
            });
        }));
    }

    fn rebuild_issues_menu(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let heading = MenuItem::label("composer.issues", "Close an Issue");
        let items: Vec<MenuItem> = std::iter::once(heading)
            .chain(
                self.issues
                    .iter()
                    .enumerate()
                    .map(|(index, (number, title))| {
                        let line = format!("Fixes #{number}");
                        let this = this.clone();
                        MenuItem::new(("composer.issue", index), title.clone())
                            .description(format!("#{number}"))
                            .on_click(move |_, window, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.close_issue(&line, window, cx);
                                });
                            })
                    }),
            )
            .collect();
        self.issues_menu
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Adds `Fixes #N` to the description, so the host closes the issue
    /// when the commit reaches its default branch.
    pub fn close_issue(&mut self, line: &str, window: &mut Window, cx: &mut Context<Self>) {
        let body = add_issue_reference(&self.body.read(cx).value(), line);
        self.body
            .update(cx, |input, cx| input.set_value(body, window, cx));
        cx.notify();
    }

    /// Credits someone else on this commit with a `Co-authored-by` trailer,
    /// which GitHub and GitLab show on the commit.
    fn add_co_author(&mut self, trailer: &str, window: &mut Window, cx: &mut Context<Self>) {
        let body = add_trailer(&self.body.read(cx).value(), trailer);
        self.body
            .update(cx, |input, cx| input.set_value(body, window, cx));
        cx.notify();
    }

    fn staged_count(&self, cx: &gpui_kit::App) -> usize {
        self.model
            .read(cx)
            .snapshot()
            .map_or(0, |s| s.changes.iter().filter(|c| c.is_staged()).count())
    }

    /// Tracked files with unstaged changes, which Commit stages and commits
    /// when nothing is staged yet.
    fn tracked_count(&self, cx: &gpui_kit::App) -> usize {
        self.model
            .read(cx)
            .snapshot()
            .map_or(0, |s| s.changes.iter().filter(|c| c.is_unstaged()).count())
    }

    /// Whether Commit stages the changed tracked files first, because
    /// nothing is staged yet.
    fn commits_all(&self, cx: &gpui_kit::App) -> bool {
        !self.amend && self.staged_count(cx) == 0 && self.tracked_count(cx) > 0
    }

    /// Why Commit is unavailable, if it is.
    fn blocker(&self, cx: &gpui_kit::App) -> Option<&'static str> {
        if self.pending.is_some() {
            Some("Committing…")
        } else if self.checking.is_some() {
            Some("Checking the changes…")
        } else if !self.amend
            && !self.empty
            && self.staged_count(cx) == 0
            && self.tracked_count(cx) == 0
        {
            Some(NEEDS_STAGED)
        } else if self.summary.read(cx).value().trim().is_empty() {
            Some(NEEDS_SUMMARY)
        } else if self.is_template(cx) {
            Some(NEEDS_TEMPLATE)
        } else {
            None
        }
    }

    /// What a click on Commit does: commits when it can; when only the
    /// message is missing, puts the cursor in the summary; otherwise
    /// nothing. Never commits while anything blocks it.
    fn commit_clicked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.blocker(cx) {
            None => self.commit(cx),
            Some(NEEDS_SUMMARY | NEEDS_TEMPLATE) => {
                self.summary.update(cx, |input, cx| input.focus(window, cx));
            }
            Some(_) => {}
        }
    }

    /// Commits (or amends) with the current message, once a look through
    /// the changes finds no secrets or very large files; otherwise shows
    /// what it found. The message stays if the commit fails, for example
    /// when a hook rejects it.
    pub fn commit(&mut self, cx: &mut Context<Self>) {
        if self.blocker(cx).is_some() {
            return;
        }
        self.warnings = None;
        let tracked = self.commits_all(cx);
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.commit_warnings(tracked) });
        self.checking = Some(cx.spawn(async move |this, cx| {
            let found = task.await;
            let _ = this.update(cx, |this, cx| {
                this.checking = None;
                match found {
                    Ok(warnings) if !warnings.is_empty() => {
                        this.warnings = Some(warnings);
                        cx.notify();
                    }
                    // A check that fails shouldn't stop the commit.
                    _ => this.commit_now(cx),
                }
            });
        }));
        cx.notify();
    }

    /// Works out which earlier commits the staged changes belong to, and
    /// shows that for confirming.
    pub fn plan_absorb(&mut self, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.absorb_plan() });
        self.absorb_task = Some(cx.spawn(async move |this, cx| {
            let plan = task.await;
            let _ = this.update(cx, |this, cx| {
                this.absorb_task = None;
                this.absorb = Some(plan.map_err(|error| error.to_string().into()));
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The Absorb plan being shown, or why there is none.
    #[must_use]
    pub fn absorb_plan(&self) -> Option<&Result<AbsorbPlan, SharedString>> {
        self.absorb.as_ref()
    }

    /// Folds the staged changes into the commits the plan names.
    pub fn absorb_now(&mut self, cx: &mut Context<Self>) {
        self.absorb = None;
        self.model.update(cx, |model, cx| {
            model.run(
                "Absorb",
                move |repository| repository.absorb(true).map(drop),
                cx,
            );
        });
        cx.notify();
    }

    pub fn cancel_absorb(&mut self, cx: &mut Context<Self>) {
        self.absorb = None;
        cx.notify();
    }

    /// Absorb's plan with Absorb and Cancel.
    fn render_absorb(
        plan: &Result<AbsorbPlan, SharedString>,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let c = &theme.colors;
        let card = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .rounded(px(6.))
            .border_1()
            .border_color(c.border)
            .bg(c.muted)
            .text_xs();
        let plan = match plan {
            Err(error) => {
                return card
                    .child(div().text_color(c.destructive).child(error.clone()))
                    .child(
                        div().flex().justify_end().child(
                            Button::new("composer.absorb.close")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Close")
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_absorb(cx))),
                        ),
                    );
            }
            Ok(plan) => plan,
        };
        let changes = |n: usize| {
            if n == 1 {
                "1 change".to_owned()
            } else {
                format!("{n} changes")
            }
        };
        let title = if plan.targets.is_empty() {
            "None of the staged changes edit lines from a single unpushed commit.".to_owned()
        } else {
            let total: usize = plan.targets.iter().map(|t| t.changes).sum();
            format!("Absorb {} into earlier commits", changes(total))
        };
        let mut list = div().flex().flex_col().gap(px(2.));
        for target in &plan.targets {
            list = list.child(
                div()
                    .flex()
                    .gap(px(6.))
                    .min_w_0()
                    .child(
                        div()
                            .flex_none()
                            .font_family(theme.fonts.mono.clone())
                            .text_color(c.muted_foreground)
                            .child(target.oid.as_str().chars().take(7).collect::<String>()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .child(target.summary.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(c.muted_foreground)
                            .child(changes(target.changes)),
                    ),
            );
        }
        let can = !plan.targets.is_empty();
        card.child(div().font_weight(gpui_kit::FontWeight::MEDIUM).child(title))
            .child(list)
            .when(plan.left > 0, |this| {
                this.child(
                    div()
                        .text_color(c.muted_foreground)
                        .child(if plan.left == 1 {
                            "1 change stays staged.".to_owned()
                        } else {
                            format!("{} stay staged.", changes(plan.left))
                        }),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(6.))
                    .child(
                        Button::new("composer.absorb.cancel")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .label(if can { "Cancel" } else { "Close" })
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_absorb(cx))),
                    )
                    .when(can, |this| {
                        this.child(
                            Button::new("composer.absorb.go")
                                .size(ButtonSize::Sm)
                                .label("Absorb")
                                .on_click(cx.listener(|this, _, _, cx| this.absorb_now(cx))),
                        )
                    }),
            )
    }

    /// What the last look through the changes found.
    #[must_use]
    pub fn warnings(&self) -> Option<&[CommitWarning]> {
        self.warnings.as_deref()
    }

    /// Commits despite the warnings.
    pub fn commit_anyway(&mut self, cx: &mut Context<Self>) {
        self.warnings = None;
        self.commit_now(cx);
    }

    /// Goes back to the changes without committing.
    pub fn dismiss_warnings(&mut self, cx: &mut Context<Self>) {
        self.warnings = None;
        self.push_after = false;
        cx.notify();
    }

    fn commit_now(&mut self, cx: &mut Context<Self>) {
        if self.blocker(cx).is_some() {
            self.push_after = false;
            return;
        }
        let message =
            drop_template_comments(&self.message(cx), self.template.as_deref(), &self.comment);
        let options = CommitOptions {
            amend: self.amend,
            sign_off: self.sign_off,
            skip_hooks: self.skip_hooks,
            allow_empty: self.empty && !self.amend,
        };
        let amend = self.amend;
        let replaces = self.amend_head.clone().filter(|_| amend);
        let stage = self.commits_all(cx);
        let name: SharedString = if amend {
            "Amend commit"
        } else if options.allow_empty {
            "Commit without changes"
        } else {
            "Commit"
        }
        .into();
        self.pending = Some(name.clone());
        self.error = None;
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| {
                    if let Some(replaces) = &replaces
                        && repository.head_commit()? != *replaces
                    {
                        return Err(bonsai_git::Error::Refused(
                            "Another commit was checked out since you turned on Amend, so nothing was amended."
                                .into(),
                        ));
                    }
                    if stage {
                        repository.stage_tracked()?;
                    }
                    repository
                        .commit_with_options(&message, options)
                        .map(|_| ())
                },
                cx,
            );
        });
        cx.notify();
    }

    /// Commits, then pushes the branch once the commit lands.
    pub fn commit_and_push(&mut self, cx: &mut Context<Self>) {
        if self.blocker(cx).is_some() {
            return;
        }
        self.push_after = true;
        self.commit(cx);
    }

    /// Turns Amend on or off, unless a commit is on its way: that one is
    /// what it was when it was started.
    pub(crate) fn set_amend(&mut self, amend: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending.is_none() && self.checking.is_none() {
            self.switch_amend(amend, window, cx);
        }
    }

    fn switch_amend(&mut self, amend: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.amend = amend;
        if amend {
            self.empty = false;
            self.amend_head = self.head(cx);
            // Prefill the last message unless the user already wrote one.
            self.fill_amended(window, cx);
        } else {
            self.amend_task = None;
            if self.is_amended_message(cx) {
                self.reset_message(window, cx);
            }
            self.amended = None;
        }
        cx.notify();
    }
}

impl CommitComposer {
    /// What the commit guard found, with Commit Anyway and Cancel.
    fn render_warnings(
        &self,
        warnings: &[CommitWarning],
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        const SHOWN: usize = 4;
        let c = &theme.colors;
        let secret = warnings.iter().any(|w| {
            matches!(
                w,
                CommitWarning::SensitiveFile { .. } | CommitWarning::Credential { .. }
            )
        });
        let markers = warnings
            .iter()
            .any(|w| matches!(w, CommitWarning::ConflictMarkers { .. }));
        let title = if secret {
            "This commit may include secrets"
        } else if markers {
            "This commit may still have conflict markers"
        } else {
            "This commit includes very large files"
        };
        let mut list = div().flex().flex_col().gap(px(2.));
        for warning in warnings.iter().take(SHOWN) {
            let reason = match warning {
                CommitWarning::SensitiveFile { .. } => "usually holds secrets".to_owned(),
                CommitWarning::Credential { kind, .. } => {
                    let article = if kind.starts_with(['A', 'E', 'I', 'O', 'U']) {
                        "an"
                    } else {
                        "a"
                    };
                    format!("adds what looks like {article} {kind}")
                }
                CommitWarning::LargeFile { bytes, .. } => format!(
                    "is {}; GitHub refuses files over 100 MB",
                    crate::releases_view::file_size(*bytes)
                ),
                CommitWarning::ConflictMarkers { line, count, .. } => {
                    if *count == 1 {
                        format!("has what looks like a conflict marker at line {line}")
                    } else {
                        format!("has what look like conflict markers, from line {line}")
                    }
                }
            };
            list = list.child(
                div()
                    .flex()
                    .gap(px(4.))
                    .text_xs()
                    .min_w_0()
                    .child(
                        div()
                            .flex_none()
                            .font_family(theme.fonts.mono.clone())
                            .child(warning.path().to_owned()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(c.muted_foreground)
                            .child(reason),
                    ),
            );
        }
        if warnings.len() > SHOWN {
            list = list.child(
                div()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(format!("and {} more", warnings.len() - SHOWN)),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(c.warning)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_sm()
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(
                        lucide(LucideIcon::ShieldExclamationPoint)
                            .size(px(14.))
                            .text_color(c.warning),
                    )
                    .child(title),
            )
            .child(list)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("composer.warnings.cancel")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.dismiss_warnings(cx))),
                    )
                    .child(
                        Button::new("composer.warnings.commit")
                            .variant(ButtonVariant::Destructive)
                            .size(ButtonSize::Sm)
                            .label("Commit Anyway")
                            .on_click(cx.listener(|this, _, _, cx| this.commit_anyway(cx))),
                    ),
            )
    }
}

impl Render for CommitComposer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let length = self.summary.read(cx).value().chars().count();
        let length_color = if length > SUMMARY_HARD_LIMIT {
            c.destructive
        } else if length > SUMMARY_SOFT_LIMIT {
            c.warning
        } else {
            c.muted_foreground
        };
        let blocker = self.blocker(cx);
        let staged = self.staged_count(cx);
        let target = self
            .model
            .read(cx)
            .branch_name()
            // A long name would push the button's menu out of the pane; the
            // title bar shows the branch anyway.
            .filter(|name| name.chars().count() <= 16)
            .map_or_default(|name| format!(" to {name}"));
        let all = if self.commits_all(cx) {
            self.tracked_count(cx)
        } else {
            0
        };
        let label = match (self.amend, staged) {
            (true, _) => "Amend Last Commit".to_owned(),
            (false, 0) if self.empty && all == 0 => "Commit Without Changes".to_owned(),
            (false, 0) if all == 1 => format!("Commit 1 Changed File{target}"),
            (false, 0) if all > 1 => format!("Commit All {all} Files{target}"),
            (false, 0) => "Commit".to_owned(),
            (false, 1) => format!("Commit 1 File{target}"),
            (false, n) => format!("Commit {n} Files{target}"),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .border_t_1()
            .border_color(c.border)
            .when(self.offers_prepared(), |this| {
                let summary = self
                    .prepared
                    .as_deref()
                    .map_or_default(|prepared| {
                        split_message(&strip_comments(prepared, &self.comment)).0
                    });
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(c.muted)
                        .child(
                            lucide(LucideIcon::MessageSquareText)
                                .size(px(14.))
                                .flex_none()
                                .text_color(c.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_xs()
                                .child(format!("Git prepared “{summary}”")),
                        )
                        .child(
                            Button::new("composer.keep-draft")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Keep Mine")
                                .on_click(cx.listener(|this, _, _, cx| this.keep_draft(cx))),
                        )
                        .child(
                            Button::new("composer.use-prepared")
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .label("Use It")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.use_prepared(window, cx)),
                                ),
                        ),
                )
            })
            .child(
                div()
                    .relative()
                    .child(Input::new(&self.summary).aria_label("Commit summary"))
                    .when(length > 0, |this| {
                        this.child(
                            div()
                                .absolute()
                                .right(px(10.))
                                .top(px(8.))
                                .text_xs()
                                .text_color(length_color)
                                .child(format!("{length}/{SUMMARY_HARD_LIMIT}")),
                        )
                    }),
            )
            .child(Textarea::new(&self.body).aria_label("Commit description"))
            .when_some(self.warnings.clone(), |this, warnings| {
                this.child(self.render_warnings(&warnings, &theme, cx))
            })
            .when_some(self.absorb.clone(), |this, plan| {
                this.child(Self::render_absorb(&plan, &theme, cx))
            })
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .max_h(px(120.))
                        .overflow_hidden()
                        .text_xs()
                        .font_family(theme.fonts.mono.clone())
                        .text_color(c.destructive)
                        .child(error),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .id("composer.amend.row")
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                Switch::new("composer.amend")
                                    .checked(self.amend)
                                    .disabled(self.pending.is_some() || self.checking.is_some())
                                    .aria_label("Amend the last commit")
                                    .on_change(cx.listener(|this, checked: &bool, window, cx| {
                                        this.set_amend(*checked, window, cx);
                                    })),
                            )
                            .child(div().text_sm().child("Amend"))
                            .tooltip(|_, cx| {
                                text_tooltip(
                                    "Replace the last commit with these changes and message".into(),
                                    cx,
                                )
                            }),
                    )
                    .when(self.empty, |this| {
                        this.child(
                            Button::new("composer.empty.cancel")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Cancel Empty Commit")
                                .disabled(self.pending.is_some() || self.checking.is_some())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.set_empty(false, window, cx);
                                })),
                        )
                    })
                    .when(self.sign_off || self.skip_hooks, |this| {
                        let text = match (self.sign_off, self.skip_hooks) {
                            (true, true) => "Signed off · hooks skipped",
                            (true, false) => "Signed off",
                            _ => "Hooks skipped",
                        };
                        this.child(
                            div()
                                .id("composer.options")
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .text_xs()
                                .text_color(if self.skip_hooks {
                                    c.warning
                                } else {
                                    c.muted_foreground
                                })
                                .child(
                                    lucide(if self.skip_hooks {
                                        LucideIcon::ShieldOff
                                    } else {
                                        LucideIcon::Signature
                                    })
                                    .size(px(12.))
                                    .text_color(if self.skip_hooks {
                                        c.warning
                                    } else {
                                        c.muted_foreground
                                    }),
                                )
                                .child(text)
                                .tooltip(|_, cx| {
                                    text_tooltip(
                                        "Change in the menu next to Commit".into(),
                                        cx,
                                    )
                                }),
                        )
                    })
                    .when_some(self.signing, |this, signing| {
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(
                                    lucide(LucideIcon::LockKeyhole)
                                        .size(px(12.))
                                        .text_color(c.muted_foreground),
                                )
                                .child(format!("Signed with {}", signing.label())),
                        )
                    })
                    .child(div().flex_1())
                    .when(self.conventional, |this| {
                        let theme = theme.clone();
                        let summary = self.summary.read(cx).value().to_string();
                        let current = conventional_prefix(&summary)
                            .map(|(kind, ..)| kind.to_owned());
                        this.child(
                            Menu::new(&self.types_menu, "Commit type")
                                .trigger_style_with(move |button| {
                                    style_button(
                                        button,
                                        false,
                                        ButtonVariant::Ghost,
                                        ButtonSize::Sm,
                                        &theme,
                                    )
                                })
                                .trigger(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .text_xs()
                                        .text_color(if current.is_some() {
                                            c.foreground
                                        } else {
                                            c.muted_foreground
                                        })
                                        .child(
                                            lucide(LucideIcon::Tag)
                                                .size(px(13.))
                                                .text_color(c.muted_foreground),
                                        )
                                        .child(current.unwrap_or_else(|| "type".to_owned())),
                                ),
                        )
                    })
                    .when(!self.amend && self.staged_count(cx) > 0, |this| {
                        this.child(with_tip(
                            "composer.absorb.tip",
                            "Absorb into earlier commits",
                            Button::new("composer.absorb")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::IconSm)
                                .aria_label("Absorb into earlier commits")
                                .disabled(self.absorb_task.is_some())
                                .child(
                                    lucide(LucideIcon::Combine)
                                        .size(px(15.))
                                        .text_color(c.muted_foreground),
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.plan_absorb(cx))),
                        ))
                    })
                    .when(!self.authors.is_empty(), |this| {
                        let theme = theme.clone();
                        let open = self.authors_menu.read(cx).is_open();
                        this.child(
                            Menu::new(&self.authors_menu, "Add co-author")
                                .trigger_style_with(move |button| {
                                    with_menu_tip(
                                        style_button(
                                            button,
                                            false,
                                            ButtonVariant::Ghost,
                                            ButtonSize::IconSm,
                                            &theme,
                                        ),
                                        "Add co-author",
                                        open,
                                    )
                                })
                                .trigger(
                                    lucide(LucideIcon::UserPlus)
                                        .size(px(15.))
                                        .text_color(c.muted_foreground),
                                ),
                        )
                    })
                    .child({
                        let theme = theme.clone();
                        let open = self.trailers_menu.read(cx).is_open();
                        Menu::new(&self.trailers_menu, "Add trailer")
                            .trigger_style_with(move |button| {
                                with_menu_tip(
                                    style_button(
                                        button,
                                        false,
                                        ButtonVariant::Ghost,
                                        ButtonSize::IconSm,
                                        &theme,
                                    ),
                                    "Add trailer",
                                    open,
                                )
                            })
                            .trigger(
                                lucide(LucideIcon::Tags)
                                    .size(px(15.))
                                    .text_color(c.muted_foreground),
                            )
                    })
                    .when(!self.issues.is_empty(), |this| {
                        let theme = theme.clone();
                        let open = self.issues_menu.read(cx).is_open();
                        this.child(
                            Menu::new(&self.issues_menu, "Close an issue")
                                .trigger_style_with(move |button| {
                                    with_menu_tip(
                                        style_button(
                                            button,
                                            false,
                                            ButtonVariant::Ghost,
                                            ButtonSize::IconSm,
                                            &theme,
                                        ),
                                        "Close an issue",
                                        open,
                                    )
                                })
                                .trigger(
                                    lucide(LucideIcon::CircleDot)
                                        .size(px(15.))
                                        .text_color(c.muted_foreground),
                                ),
                        )
                    })
                    .when(!self.recent.is_empty(), |this| {
                        let theme = theme.clone();
                        let open = self.recent_menu.read(cx).is_open();
                        this.child(
                            Menu::new(&self.recent_menu, "Recent messages")
                                .trigger_style_with(move |button| {
                                    with_menu_tip(
                                        style_button(
                                            button,
                                            false,
                                            ButtonVariant::Ghost,
                                            ButtonSize::IconSm,
                                            &theme,
                                        ),
                                        "Recent messages",
                                        open,
                                    )
                                })
                                .trigger(
                                    lucide(LucideIcon::Clock)
                                        .size(px(15.))
                                        .text_color(c.muted_foreground),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .id("composer.commit.tip")
                                    .debug_selector(|| "composer.commit".into())
                                    .child({
                                        let theme = theme.clone();
                                        Button::new("composer.commit")
                                            // Not `disabled`: a click on the
                                            // inactive button still focuses
                                            // the summary. The name says
                                            // it's unavailable instead.
                                            .when_some(blocker, |button, blocker| {
                                                button
                                                    .aria_label(format!(
                                                        "{label}, unavailable: {blocker}"
                                                    ))
                                                    .style_with(move |button| {
                                                        crate::ui::inactive_primary(
                                                            button,
                                                            ButtonSize::Default,
                                                            &theme,
                                                        )
                                                    })
                                            })
                                            .label(label)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.commit_clicked(window, cx);
                                            }))
                                    })
                                    .tooltip(move |_, cx| {
                                        text_tooltip(
                                            blocker
                                                .unwrap_or(if all > 0 {
                                                    "Nothing is staged, so this stages and commits every changed file. New files aren't included. (⌘↩)"
                                                } else {
                                                    "Commit (⌘↩) · Commit and Push (⇧⌘↩)"
                                                })
                                                .into(),
                                            cx,
                                        )
                                    }),
                            )
                            .child({
                                let theme = theme.clone();
                                let inactive = blocker.is_some();
                                Menu::new(&self.commit_menu, "More commit options")
                                    .disabled(inactive)
                                    .trigger_style_with(move |button| {
                                        if inactive {
                                            crate::ui::inactive_primary(
                                                button,
                                                ButtonSize::IconSm,
                                                &theme,
                                            )
                                        } else {
                                            style_button(
                                                button,
                                                false,
                                                ButtonVariant::Default,
                                                ButtonSize::IconSm,
                                                &theme,
                                            )
                                        }
                                        .ml(px(1.))
                                    })
                                    .trigger(lucide(LucideIcon::ChevronDown).size(px(14.)).text_color(
                                        if inactive {
                                            c.accent_foreground
                                        } else {
                                            c.primary_foreground
                                        },
                                    ))
                            }),
                    ),
            )
    }
}

/// Names an icon-only control on hover, as its accessible label does for
/// screen readers.
fn with_tip(id: &'static str, tip: &'static str, control: impl IntoElement) -> impl IntoElement {
    div()
        .id(id)
        .child(control)
        .tooltip(move |_, cx| text_tooltip(tip.into(), cx))
}

/// Names a menu's icon-only trigger on hover, as the menu's label does for
/// screen readers, but not while the menu is open and covers it.
fn with_menu_tip(button: BaseButton, tip: &'static str, open: bool) -> BaseButton {
    button.when(!open, |button| {
        button.tooltip(move |_, cx| text_tooltip(tip.into(), cx))
    })
}

#[cfg(test)]
mod tests {
    use bonsai_git::{Git, Repository};
    use gpui_kit::TestAppContext;

    use super::*;

    #[test]
    fn drops_only_the_templates_comment_lines() {
        assert_eq!(
            drop_template_comments(
                "#123 Fix\n\n# Why?\nBecause.",
                Some("Area:\n\n# Why?  \n"),
                "#"
            ),
            "#123 Fix\n\nBecause."
        );
        assert_eq!(drop_template_comments("# Heading", None, "#"), "# Heading");
        assert_eq!(
            drop_template_comments("Fix\n; Why?", Some("; Why?"), ";"),
            "Fix",
            "core.commentChar is followed"
        );
    }

    #[test]
    fn strips_comments_like_git() {
        assert_eq!(
            strip_comments("Area: fix\n\n# Why?\nBecause.  \n", "#"),
            "Area: fix\n\nBecause."
        );
        assert_eq!(strip_comments("# only a comment\n", "#"), "");
    }

    #[test]
    fn co_authors_go_in_a_trailer_block_once() {
        let ada = "Co-authored-by: Ada Lovelace <ada@example.com>";
        let grace = "Co-authored-by: Grace Hopper <grace@example.com>";
        assert_eq!(add_trailer("", ada), ada);
        assert_eq!(
            add_trailer("Fixes the mill.\n", ada),
            format!("Fixes the mill.\n\n{ada}")
        );
        let once = add_trailer("Fixes the mill.", ada);
        assert_eq!(add_trailer(&once, ada), once);
        assert_eq!(add_trailer(&once, grace), format!("{once}\n{grace}"));
        assert_eq!(
            add_trailer("Note: it works", ada),
            format!("Note: it works\n{ada}")
        );
    }

    #[test]
    fn issue_references_go_before_the_trailers() {
        let ada = "Co-authored-by: Ada Lovelace <ada@example.com>";
        assert_eq!(add_issue_reference("", "Fixes #12"), "Fixes #12");
        assert_eq!(
            add_issue_reference("Because.\n", "Fixes #12"),
            "Because.\n\nFixes #12"
        );
        let with_ada = format!("Because.\n\n{ada}");
        let once = add_issue_reference(&with_ada, "Fixes #12");
        assert_eq!(once, format!("Because.\n\nFixes #12\n\n{ada}"));
        assert_eq!(add_issue_reference(&once, "Fixes #12"), once);
        assert_eq!(
            add_issue_reference(ada, "Fixes #12"),
            format!("Fixes #12\n\n{ada}")
        );
        // "Note: it works" ends a paragraph of prose, not a trailer block.
        assert_eq!(
            add_issue_reference("Why.\nNote: it works", "Fixes #3"),
            "Why.\nNote: it works\n\nFixes #3"
        );
    }

    #[test]
    fn reads_and_sets_conventional_commit_types() {
        assert_eq!(
            conventional_prefix("feat(ui)!: new sidebar"),
            Some(("feat", "(ui)!", "new sidebar"))
        );
        assert_eq!(
            conventional_prefix("fix: crash"),
            Some(("fix", "", "crash"))
        );
        assert_eq!(conventional_prefix("Mill: add a"), None);
        assert_eq!(conventional_prefix("Add a mill"), None);
        assert_eq!(conventional_prefix("fix(a(b)): x"), None);
        assert_eq!(
            with_commit_type("feat(ui): new sidebar", "fix"),
            "fix(ui): new sidebar"
        );
        assert_eq!(
            with_commit_type("  New sidebar", "feat"),
            "feat: New sidebar"
        );
        assert_eq!(with_commit_type("", "docs"), "docs: ");

        let messages: Vec<String> = ["fix: a", "fix(ui): b", "docs: c", "Tidy up", "ci: d"]
            .map(str::to_owned)
            .to_vec();
        assert!(uses_conventional_commits(&messages));
        assert!(!uses_conventional_commits(&messages[3..]));
        assert!(!uses_conventional_commits(
            &["Add a", "Fix b", "feat: c"].map(str::to_owned)
        ));
        let types = commit_types(&messages);
        assert_eq!(&types[..4], ["fix", "docs", "ci", "feat"]);
        assert_eq!(types.len(), COMMIT_TYPES.len());
    }

    #[test]
    fn messages_round_trip_between_fields_and_git() {
        assert_eq!(compose_message(" Fix it ", "  "), "Fix it");
        assert_eq!(
            compose_message("Fix it", "Because.\n\n"),
            "Fix it\n\nBecause."
        );
        assert_eq!(
            split_message("Fix it\n\nBecause.\nReally."),
            ("Fix it".to_owned(), "Because.\nReally.".to_owned())
        );
        assert_eq!(split_message("Only"), ("Only".to_owned(), String::new()));
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let g = Git::locate(None).unwrap();
        g.run(&g.command(args.iter().copied()).cwd(dir)).unwrap();
    }

    #[gpui_kit::test]
    fn signs_off_every_commit_and_skips_hooks_once(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), dir.path(), Some("main")).unwrap();
        git(dir.path(), &["config", "user.name", "Ada Lovelace"]);
        git(dir.path(), &["config", "user.email", "ada@example.com"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        let hook = dir.path().join(".git/hooks/pre-commit");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        git(dir.path(), &["add", "."]);
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (composer, cx) =
            cx.add_window_view(|window, cx| CommitComposer::new(model.clone(), window, cx));
        cx.run_until_parked();
        composer.update_in(cx, |composer, window, cx| {
            composer.set_sign_off(true, cx);
            composer.set_skip_hooks(true, cx);
            composer.set_message("Add a", window, cx);
            composer.commit(cx);
        });
        cx.run_until_parked();
        let last = |path: &std::path::Path| {
            let g = Git::locate(None).unwrap();
            g.run(&g.command(["log", "-1", "--format=%B"]).cwd(path))
                .unwrap()
                .stdout_lossy()
                .trim()
                .to_owned()
        };
        assert_eq!(
            last(dir.path()),
            "Add a\n\nSigned-off-by: Ada Lovelace <ada@example.com>"
        );
        composer.read_with(cx, |composer, _| {
            assert!(composer.sign_off, "sign-off stays on");
            assert!(!composer.skip_hooks, "skipping hooks was for one commit");
        });

        // A new commit box in the same repository remembers the sign-off.
        let (again, cx) =
            cx.add_window_view(|window, cx| CommitComposer::new(model.clone(), window, cx));
        cx.run_until_parked();
        again.read_with(cx, |composer, _| assert!(composer.sign_off));

        // The hook runs again and refuses.
        std::fs::write(dir.path().join("a.txt"), "b").unwrap();
        git(dir.path(), &["add", "."]);
        model.update(cx, RepositoryModel::refresh);
        cx.run_until_parked();
        again.update_in(cx, |composer, window, cx| {
            composer.set_message("Change a", window, cx);
            composer.commit(cx);
        });
        cx.run_until_parked();
        again.read_with(cx, |composer, _| assert!(composer.error.is_some()));
        assert!(last(dir.path()).starts_with("Add a"));
    }

    /// Clicks the Commit button where it's drawn, as a pointer would.
    fn click_commit(cx: &mut gpui_kit::VisualTestContext) {
        let bounds = cx
            .debug_bounds("composer.commit")
            .expect("the Commit button is drawn");
        cx.simulate_click(bounds.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn the_inactive_commit_button_never_commits(cx: &mut TestAppContext) {
        use gpui_kit::Focusable as _;

        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), dir.path(), Some("main")).unwrap();
        git(dir.path(), &["config", "user.name", "Ada Lovelace"]);
        git(dir.path(), &["config", "user.email", "ada@example.com"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        // Only a new file: nothing staged, nothing tracked to commit.
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository.clone(), false, cx));
        let (composer, cx) =
            cx.add_window_view(|window, cx| CommitComposer::new(model.clone(), window, cx));
        cx.run_until_parked();
        let summary_focused = |composer: &Entity<CommitComposer>,
                               cx: &mut gpui_kit::VisualTestContext| {
            composer.update_in(cx, |composer, window, cx| {
                composer
                    .summary
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            })
        };
        let committed = || {
            let g = Git::locate(None).unwrap();
            g.run(
                &g.command(["rev-parse", "--verify", "-q", "HEAD"])
                    .cwd(dir.path()),
            )
            .is_ok_and(|output| !output.stdout_lossy().trim().is_empty())
        };

        // Nothing staged: the click does nothing, even with a summary.
        composer.update_in(cx, |composer, window, cx| {
            composer.set_message("Add a", window, cx);
            window.blur(cx);
            assert_eq!(composer.blocker(cx), Some(NEEDS_STAGED));
        });
        click_commit(cx);
        assert!(!committed());
        assert!(!summary_focused(&composer, cx));
        composer.read_with(cx, |composer, cx| {
            assert_eq!(composer.message(cx), "Add a");
            assert!(composer.checking.is_none() && composer.pending.is_none());
        });

        // Staged but no summary: the click puts the cursor in the summary.
        git(dir.path(), &["add", "a.txt"]);
        model.update(cx, RepositoryModel::refresh);
        cx.run_until_parked();
        composer.update_in(cx, |composer, window, cx| {
            composer.set_message("", window, cx);
            window.blur(cx);
            assert_eq!(composer.blocker(cx), Some(NEEDS_SUMMARY));
        });
        click_commit(cx);
        assert!(!committed());
        assert!(summary_focused(&composer, cx));

        // Ready: the same button commits.
        composer.update_in(cx, |composer, window, cx| {
            composer.set_message("Add a", window, cx);
            assert_eq!(composer.blocker(cx), None);
        });
        click_commit(cx);
        assert!(committed());
        assert_eq!(repository.recent_messages(1).unwrap(), ["Add a"]);
    }

    #[gpui_kit::test]
    fn undoing_a_commit_brings_its_message_back(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), dir.path(), Some("main")).unwrap();
        git(dir.path(), &["config", "user.name", "Ada Lovelace"]);
        git(dir.path(), &["config", "user.email", "ada@example.com"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-qm", "Start"]);
        std::fs::write(dir.path().join("a.txt"), "b").unwrap();
        git(dir.path(), &["add", "."]);
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (composer, cx) =
            cx.add_window_view(|window, cx| CommitComposer::new(model.clone(), window, cx));
        cx.run_until_parked();
        composer.update_in(cx, |composer, window, cx| {
            composer.set_message("Change a\n\nTo b.", window, cx);
            composer.commit(cx);
        });
        cx.run_until_parked();
        composer.read_with(cx, |composer, cx| assert_eq!(composer.message(cx), ""));
        model.update(cx, |model, cx| assert!(model.undo(cx)));
        cx.run_until_parked();
        composer.read_with(cx, |composer, cx| {
            assert_eq!(composer.message(cx), "Change a\n\nTo b.");
        });
    }

    #[gpui_kit::test]
    fn with_nothing_staged_commits_every_changed_tracked_file(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), dir.path(), Some("main")).unwrap();
        git(dir.path(), &["config", "user.name", "Ada Lovelace"]);
        git(dir.path(), &["config", "user.email", "ada@example.com"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        std::fs::write(dir.path().join("b.txt"), "b").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-qm", "Start"]);
        std::fs::write(dir.path().join("a.txt"), "a2").unwrap();
        std::fs::remove_file(dir.path().join("b.txt")).unwrap();
        std::fs::write(dir.path().join(".env"), "SECRET=1").unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (composer, cx) =
            cx.add_window_view(|window, cx| CommitComposer::new(model.clone(), window, cx));
        cx.run_until_parked();
        composer.update_in(cx, |composer, window, cx| {
            assert!(composer.commits_all(cx));
            composer.set_message("Update a, drop b", window, cx);
            assert_eq!(composer.blocker(cx), None);
            composer.commit(cx);
        });
        cx.run_until_parked();
        let repository = model.read_with(cx, |model, _| model.repository().clone());
        assert_eq!(
            repository.recent_messages(5).unwrap()[0],
            "Update a, drop b"
        );
        // The new file stays out of the commit, and now there's nothing
        // tracked left to commit.
        let snapshot = repository.snapshot().unwrap();
        assert_eq!(snapshot.changes.len(), 1);
        assert_eq!(snapshot.changes[0].path, std::path::PathBuf::from(".env"));
        composer.update_in(cx, |composer, window, cx| {
            composer.set_message("Again", window, cx);
            assert_eq!(composer.blocker(cx), Some(NEEDS_STAGED));
        });
    }

    #[gpui_kit::test]
    fn a_squash_merge_fills_in_its_message(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), dir.path(), Some("main")).unwrap();
        git(dir.path(), &["config", "user.name", "Ada Lovelace"]);
        git(dir.path(), &["config", "user.email", "ada@example.com"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", "Start"],
        );
        git(dir.path(), &["switch", "-qc", "topic"]);
        std::fs::write(dir.path().join("b.txt"), "b").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-qm", "Add b"]);
        git(dir.path(), &["switch", "-q", "main"]);
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (composer, cx) =
            cx.add_window_view(|window, cx| CommitComposer::new(model.clone(), window, cx));
        cx.run_until_parked();
        model.update(cx, |model, cx| {
            model.run(
                "Squash merge topic",
                |repository| {
                    repository
                        .merge("topic", bonsai_git::MergeMode::Squash)
                        .map(drop)
                },
                cx,
            );
        });
        cx.run_until_parked();
        composer.read_with(cx, |composer, cx| {
            let message = composer.message(cx);
            assert!(message.starts_with("Squashed commit"), "{message}");
            assert!(message.contains("Add b"));
            assert!(composer.blocker(cx).is_none());
        });
        composer.update(cx, super::CommitComposer::commit);
        cx.run_until_parked();
        composer.read_with(cx, |composer, cx| assert_eq!(composer.message(cx), ""));
    }

    #[gpui_kit::test]
    fn a_conflicted_merge_offers_its_message_beside_a_draft(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), dir.path(), Some("main")).unwrap();
        git(dir.path(), &["config", "user.name", "Ada Lovelace"]);
        git(dir.path(), &["config", "user.email", "ada@example.com"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("a.txt"), "base\n").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-qm", "Start"]);
        git(dir.path(), &["switch", "-qc", "topic"]);
        std::fs::write(dir.path().join("a.txt"), "topic\n").unwrap();
        git(dir.path(), &["commit", "-qam", "Topic"]);
        git(dir.path(), &["switch", "-q", "main"]);
        std::fs::write(dir.path().join("a.txt"), "main\n").unwrap();
        git(dir.path(), &["commit", "-qam", "Main"]);
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (composer, cx) =
            cx.add_window_view(|window, cx| CommitComposer::new(model.clone(), window, cx));
        cx.run_until_parked();
        composer.update_in(cx, |composer, window, cx| {
            composer.set_message("Half-written note", window, cx);
        });
        model.update(cx, |model, cx| {
            model.run(
                "Merge topic",
                |repository| {
                    repository
                        .merge("topic", bonsai_git::MergeMode::Default)
                        .map(drop)
                },
                cx,
            );
        });
        cx.run_until_parked();
        composer.read_with(cx, |composer, cx| {
            assert_eq!(composer.message(cx), "Half-written note");
            assert!(composer.offers_prepared());
        });
        composer.update_in(cx, CommitComposer::use_prepared);
        composer.read_with(cx, |composer, cx| {
            assert!(composer.message(cx).starts_with("Merge branch 'topic'"));
            assert!(!composer.offers_prepared());
        });
    }

    #[gpui_kit::test]
    fn warns_before_committing_a_secret(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), dir.path(), Some("main")).unwrap();
        git(dir.path(), &["config", "user.name", "Bonsai"]);
        git(dir.path(), &["config", "user.email", "bonsai@example.com"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join(".env"), "TOKEN=1\n").unwrap();
        git(dir.path(), &["add", "."]);
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (composer, cx) =
            cx.add_window_view(|window, cx| CommitComposer::new(model.clone(), window, cx));
        cx.run_until_parked();

        composer.update_in(cx, |composer, window, cx| {
            composer.set_message("Add settings", window, cx);
            composer.commit(cx);
        });
        cx.run_until_parked();
        let repository = model.read_with(cx, |model, _| model.repository().clone());
        composer.read_with(cx, |composer, cx| {
            let warnings = composer.warnings().unwrap();
            assert_eq!(warnings[0].path(), ".env");
            assert_eq!(composer.message(cx), "Add settings");
        });
        assert_eq!(repository.recent_messages(5).unwrap(), Vec::<String>::new());

        // Cancel keeps everything; Commit Anyway commits.
        composer.update(cx, CommitComposer::dismiss_warnings);
        composer.read_with(cx, |composer, _| assert!(composer.warnings().is_none()));
        composer.update(cx, CommitComposer::commit);
        cx.run_until_parked();
        composer.update(cx, CommitComposer::commit_anyway);
        cx.run_until_parked();
        assert_eq!(repository.recent_messages(5).unwrap(), ["Add settings"]);
    }

    #[gpui_kit::test]
    fn commits_keeps_the_message_on_failure_and_amends(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), dir.path(), Some("main")).unwrap();
        git(dir.path(), &["config", "user.name", "Bonsai"]);
        git(dir.path(), &["config", "user.email", "bonsai@example.com"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        git(dir.path(), &["add", "."]);
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (composer, cx) =
            cx.add_window_view(|window, cx| CommitComposer::new(model.clone(), window, cx));
        cx.run_until_parked();

        // A failing hook keeps the message and shows the hook's output.
        let hook = dir.path().join(".git/hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\necho 'tests failed' >&2\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        composer.update_in(cx, |composer, window, cx| {
            composer.set_message("Add a\n\nFirst file.", window, cx);
            composer.commit(cx);
        });
        cx.run_until_parked();
        composer.read_with(cx, |composer, cx| {
            assert!(composer.error().is_some_and(|e| e.contains("tests failed")));
            assert_eq!(composer.message(cx), "Add a\n\nFirst file.");
        });

        std::fs::remove_file(&hook).unwrap();
        composer.update(cx, CommitComposer::commit);
        cx.run_until_parked();
        composer.read_with(cx, |composer, cx| {
            assert_eq!(composer.error(), None);
            assert_eq!(composer.message(cx), "");
        });

        // Amend prefills the last message.
        composer.update_in(cx, |composer, window, cx| {
            composer.set_amend(true, window, cx);
        });
        cx.run_until_parked();
        composer.read_with(cx, |composer, cx| {
            assert_eq!(composer.message(cx), "Add a\n\nFirst file.");
        });
        composer.update_in(cx, |composer, window, cx| {
            composer.set_message("Add a (amended)", window, cx);
            composer.commit(cx);
        });
        cx.run_until_parked();
        let repository = model.read_with(cx, |model, _| model.repository().clone());
        assert_eq!(repository.recent_messages(5).unwrap(), ["Add a (amended)"]);
    }

    #[gpui_kit::test]
    fn starts_each_message_from_the_commit_template(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), dir.path(), Some("main")).unwrap();
        git(dir.path(), &["config", "user.name", "Bonsai"]);
        git(dir.path(), &["config", "user.email", "bonsai@example.com"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join(".gitmessage"), "Area: \n\n# Why?\n").unwrap();
        git(dir.path(), &["config", "commit.template", ".gitmessage"]);
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        git(dir.path(), &["add", "a.txt"]);
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (composer, cx) =
            cx.add_window_view(|window, cx| CommitComposer::new(model.clone(), window, cx));
        cx.run_until_parked();

        composer.read_with(cx, |composer, cx| {
            assert_eq!(composer.message(cx), "Area:\n\n# Why?");
            assert_eq!(composer.blocker(cx), Some(NEEDS_TEMPLATE));
        });
        composer.update_in(cx, |composer, window, cx| {
            composer.set_message("Area:\n\n# Why?\n# Fixes #42", window, cx);
            assert!(
                !composer.is_untouched(cx),
                "a line the user wrote is a change, even one starting with #"
            );
            assert_eq!(composer.blocker(cx), None);
            composer.set_message("Mill: add a\n\n# Why?\nIt grinds.\n# Fixes #42", window, cx);
            composer.commit(cx);
        });
        cx.run_until_parked();
        composer.read_with(cx, |composer, cx| {
            assert_eq!(composer.error(), None);
            assert_eq!(composer.message(cx), "Area:\n\n# Why?");
        });
        let repository = model.read_with(cx, |model, _| model.repository().clone());
        assert_eq!(
            repository.recent_messages(5).unwrap(),
            ["Mill: add a\n\nIt grinds.\n# Fixes #42"],
            "the template's comment goes, a line the user wrote stays"
        );
    }

    #[gpui_kit::test]
    fn offers_commit_types_where_history_uses_them(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), dir.path(), Some("main")).unwrap();
        git(dir.path(), &["config", "user.name", "Bonsai"]);
        git(dir.path(), &["config", "user.email", "bonsai@example.com"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        for message in ["feat: start", "fix(io): read", "docs: readme"] {
            git(
                dir.path(),
                &["commit", "-q", "--allow-empty", "-m", message],
            );
        }
        let model = cx.new(|cx| RepositoryModel::new(repository, false, cx));
        let (composer, cx) =
            cx.add_window_view(|window, cx| CommitComposer::new(model.clone(), window, cx));
        cx.run_until_parked();
        composer.read_with(cx, |composer, _| assert!(composer.offers_types()));
        composer.update_in(cx, |composer, window, cx| {
            composer.set_message("write files", window, cx);
            composer.set_type("feat", window, cx);
        });
        composer.read_with(cx, |composer, cx| {
            assert_eq!(composer.message(cx), "feat: write files");
        });
        composer.update_in(cx, |composer, window, cx| {
            composer.set_message("feat(io): write files", window, cx);
            composer.set_type("fix", window, cx);
        });
        composer.read_with(cx, |composer, cx| {
            assert_eq!(composer.message(cx), "fix(io): write files");
        });
    }

    #[gpui_kit::test]
    fn commits_without_changes_until_something_changes(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let repository =
            Repository::init(&Git::locate(None).unwrap(), dir.path(), Some("main")).unwrap();
        git(dir.path(), &["config", "user.name", "Ada Lovelace"]);
        git(dir.path(), &["config", "user.email", "ada@example.com"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        git(dir.path(), &["add", "a.txt"]);
        git(dir.path(), &["commit", "-qm", "Add a"]);
        let model = cx.new(|cx| RepositoryModel::new(repository.clone(), false, cx));
        let (composer, cx) =
            cx.add_window_view(|window, cx| CommitComposer::new(model.clone(), window, cx));
        cx.run_until_parked();

        composer.update_in(cx, |composer, window, cx| {
            assert_eq!(composer.blocker(cx), Some(NEEDS_STAGED));
            composer.set_empty(true, window, cx);
            composer.set_message("Run CI again", window, cx);
            assert_eq!(composer.blocker(cx), None);
            composer.commit(cx);
        });
        cx.run_until_parked();
        assert_eq!(repository.commit_message("HEAD").unwrap(), "Run CI again");
        composer.read_with(cx, |composer, _| assert!(!composer.is_committing_empty()));

        // A change to commit ends it.
        composer.update_in(cx, |composer, window, cx| {
            composer.set_empty(true, window, cx);
        });
        std::fs::write(dir.path().join("a.txt"), "b").unwrap();
        model.update(cx, RepositoryModel::refresh);
        cx.run_until_parked();
        composer.read_with(cx, |composer, _| assert!(!composer.is_committing_empty()));

        // So does another branch.
        git(dir.path(), &["checkout", "-q", "--", "a.txt"]);
        model.update(cx, RepositoryModel::refresh);
        cx.run_until_parked();
        composer.update_in(cx, |composer, window, cx| {
            composer.set_empty(true, window, cx);
        });
        composer.read_with(cx, |composer, _| assert!(composer.is_committing_empty()));
        git(dir.path(), &["checkout", "-q", "-b", "other"]);
        model.update(cx, RepositoryModel::refresh);
        cx.run_until_parked();
        composer.read_with(cx, |composer, _| assert!(!composer.is_committing_empty()));
    }
}
