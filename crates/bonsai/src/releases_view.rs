//! The Releases view: the hosted repository's releases, newest first, with
//! each one's notes and files, and buttons to edit one, attach a file to it
//! (GitHub, Gitea and GitLab) or delete it.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::list_keys::{ListKeys, ListMove};
use bonsai_providers::{AssetUpload, Provider, Release};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Task, Window, div, list, prelude::FluentBuilder as _,
    px,
};

use crate::{
    activity_panel::ago,
    hosted::{
        HostedEnv, parse_time, read_session,
        rows::{Row, Rows},
        watch::{REFRESH_AFTER, Watch, epoch_now},
    },
    repository::RepositoryModel,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        markdown::markdown,
        theme::UiTheme,
    },
};

/// The space around the detail pane's content.
const PANE_PADDING: f32 = 20.;

/// How long after a read of the releases that failed they are read again,
/// the first time: twice as long after each failure that follows (see
/// [`Watch`]).
const RETRY: Duration = Duration::from_secs(20);

/// A row of the detail pane, which is one list so that it scrolls as one
/// and draws only the rows on screen: a release with hundreds of files
/// costs a frame what its visible rows cost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailRow {
    /// The name, facts and actions, down to the heading over the files.
    Top,
    /// The file at this index of the release's files.
    Asset(usize),
    /// The notes, under their heading.
    Notes,
}

/// The detail pane's row for the file at `index` of the release's files:
/// the file it is, by its name, so a row keeps its height as files come
/// and go above it.
fn asset_row(index: usize, asset: &bonsai_providers::ReleaseAsset) -> Row<DetailRow> {
    Row::new(DetailRow::Asset(index), ("asset", &asset.name)).stamped(&asset.name)
}

impl DetailRow {
    /// The space between this row and the one above.
    fn gap_above(self) -> f32 {
        match self {
            Self::Top => PANE_PADDING,
            // Under their heading.
            Self::Asset(0) => 8.,
            Self::Asset(_) => 2.,
            Self::Notes => 16.,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Status {
    Loading,
    Ready,
    /// Why releases can't be shown here.
    Unavailable(SharedString),
    Failed(SharedString),
}

pub enum ReleasesEvent {
    /// Open Edit Release for this release.
    Edit(Box<Release>),
}

#[allow(clippy::struct_excessive_bools, reason = "independent states")]
pub struct ReleasesView {
    model: Entity<RepositoryModel>,
    env: HostedEnv,
    releases: Vec<Release>,
    status: Status,
    /// Whether the view shows, and so reads its releases.
    active: bool,
    /// When they are read again after a read that failed.
    watch: Watch,
    /// Waits to read them again after a read that failed.
    retry: Option<Task<()>>,
    /// When the releases were last read, or failed to be.
    read_at: Option<Instant>,
    /// Why the releases shown couldn't be read again, when they couldn't.
    stale: Option<SharedString>,
    /// The selected release, by its tag.
    selected: Option<String>,
    /// The keyboard in the list of releases.
    list_keys: ListKeys,
    /// Asking whether to delete the selected release.
    confirming: bool,
    deleting: bool,
    /// Whether the host takes files for a release.
    can_upload: bool,
    /// The file being attached, by name.
    uploading: Option<String>,
    notice: Option<(bool, SharedString)>,
    task: Option<Task<()>>,
    delete_task: Option<Task<()>>,
    upload_task: Option<Task<()>>,
    /// The detail pane's rows, for the release they're of, by its tag.
    detail_list: Rows<String>,
}

impl EventEmitter<ReleasesEvent> for ReleasesView {}

impl ReleasesView {
    #[must_use]
    pub fn new(model: Entity<RepositoryModel>, env: HostedEnv) -> Self {
        Self {
            model,
            env,
            releases: Vec::new(),
            status: Status::Loading,
            active: false,
            watch: Watch::default(),
            retry: None,
            read_at: None,
            stale: None,
            selected: None,
            list_keys: ListKeys::default(),
            confirming: false,
            deleting: false,
            can_upload: false,
            uploading: None,
            notice: None,
            task: None,
            delete_task: None,
            upload_task: None,
            detail_list: Rows::new(),
        }
    }

    #[must_use]
    pub fn releases(&self) -> &[Release] {
        &self.releases
    }

    #[must_use]
    pub fn selected(&self) -> Option<&Release> {
        let tag = self.selected.as_deref()?;
        self.releases.iter().find(|release| release.tag == tag)
    }

    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_ref().map(|(_, text)| text.as_ref())
    }

    /// Why the releases shown couldn't be read again, when they couldn't:
    /// they stay, as they were last read.
    #[must_use]
    pub fn stale(&self) -> Option<&str> {
        self.stale.as_deref()
    }

    /// Why there are no releases to show, when they couldn't be read or
    /// the host has none.
    #[must_use]
    pub fn unavailable(&self) -> Option<&str> {
        match &self.status {
            Status::Unavailable(why) | Status::Failed(why) => Some(why),
            _ => None,
        }
    }

    /// Shown: reads the releases.
    pub fn activate(&mut self, cx: &mut Context<Self>) {
        self.active = true;
        match self.watch.held(cx.background_executor().now()) {
            // A read that failed said to wait: what's left of it, rather
            // than asking again at once, as a rate limit would refuse.
            Some(left) => self.retry_in(left, cx),
            None => self.load(cx),
        }
    }

    /// Hidden: a read that failed isn't tried again until it shows.
    pub fn deactivate(&mut self) {
        self.active = false;
        self.retry = None;
    }

    /// The window came to the front or went behind others: releases that
    /// couldn't be read when reads stopped are read now.
    pub fn set_in_front(&mut self, in_front: bool, cx: &mut Context<Self>) {
        if self.watch.set_in_front(in_front) && self.active {
            self.load(cx);
        }
    }

    /// Back at the window: reads the releases again once the last read is
    /// a minute old, as Pull Requests does. One published meanwhile
    /// showed only once the section was chosen again.
    pub fn window_activated(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        if !self.active
            || self.task.is_some()
            // Never read: there's no account, or the host has no releases.
            || self
                .read_at
                .is_none_or(|at| now.saturating_duration_since(at) < REFRESH_AFTER)
            // A read that failed said to wait.
            || self.watch.held(now).is_some()
        {
            return;
        }
        self.load(cx);
    }

    /// Reads the releases in `wait`, while the view shows: after a read
    /// that failed, later each time, and not once the window has long
    /// been behind others (see [`Watch`]).
    fn retry_in(&mut self, wait: Duration, cx: &mut Context<Self>) {
        self.retry = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                this.retry = None;
                if this.active && this.watch.due(wait) {
                    this.load(cx);
                }
            });
        }));
    }

    /// Reads the releases.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            self.status = Status::Unavailable(
                "Connect an account for this repository's host in Accounts to see its releases."
                    .into(),
            );
            cx.notify();
            return;
        };
        if !provider.supports_releases() {
            self.status = Status::Unavailable(
                format!(
                    "{} has no releases. Tags you push show on its Tags page.",
                    provider.kind().name()
                )
                .into(),
            );
            cx.notify();
            return;
        }
        self.can_upload = provider.can_upload_release_assets();
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = provider.releases(&api, &full_name).await;
            let _ = this.update(cx, |this, cx| {
                this.task = None;
                this.retry = None;
                let now = cx.background_executor().now();
                this.read_at = Some(now);
                match result {
                    Ok(releases) => {
                        this.watch.succeeded();
                        this.stale = None;
                        this.releases = releases;
                        this.status = Status::Ready;
                        if this.selected().is_none() {
                            this.selected = this.releases.first().map(|r| r.tag.clone());
                        }
                    }
                    Err(error) => {
                        let why: SharedString = error.to_string().into();
                        // The releases shown stay when reading them again
                        // fails, and say they weren't updated.
                        if this.status == Status::Ready && !this.releases.is_empty() {
                            this.stale = Some(why);
                        } else {
                            this.status = Status::Failed(why);
                        }
                        // Tried again later where that can help: the
                        // network's or the host's trouble, a rate limit.
                        if this.watch.failed(&error, RETRY, epoch_now(), now) && this.active {
                            let wait = this.watch.wait(RETRY);
                            this.retry_in(wait, cx);
                        }
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Moves the selection through the releases as a key in the list
    /// asks, and scrolls its row into view.
    pub(crate) fn move_selection(&mut self, to: ListMove, _held: bool, cx: &mut Context<Self>) {
        let current = self
            .selected
            .as_deref()
            .and_then(|tag| self.releases.iter().position(|r| r.tag == tag));
        let Some(at) = to.from(current, self.releases.len()) else {
            return;
        };
        let tag = self.releases[at].tag.clone();
        self.list_keys.reveal(at);
        self.select(&tag, cx);
    }

    /// Whether the keyboard is on the list.
    pub(crate) fn list_focused(&self, window: &Window) -> bool {
        self.list_keys.is_focused(window)
    }

    /// Gives the list of releases the keyboard, so the arrow keys move
    /// through it.
    pub fn focus_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.list_keys.focus(window, cx);
    }

    pub fn select(&mut self, tag: &str, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(tag) {
            return;
        }
        self.selected = Some(tag.to_owned());
        self.confirming = false;
        self.notice = None;
        cx.notify();
    }

    /// Puts a release as the host now has it in the list: replacing the
    /// one with its tag, or first when it is new.
    pub fn saved(&mut self, release: Release, cx: &mut Context<Self>) {
        if let Some(existing) = self.releases.iter_mut().find(|r| r.tag == release.tag) {
            *existing = release;
        } else {
            self.selected = Some(release.tag.clone());
            self.releases.insert(0, release);
        }
        self.changed_here(cx);
        cx.notify();
    }

    /// The list was changed from here: a release published, edited or
    /// deleted, a file attached. A read of the list under way then was
    /// asked before the change, and its answer would undo it here until
    /// the next read, so it is dropped and the list read again.
    fn changed_here(&mut self, cx: &mut Context<Self>) {
        if self.task.take().is_some() {
            self.load(cx);
        }
    }

    /// Asks the workspace to open Edit Release for the selected release.
    pub fn edit(&mut self, cx: &mut Context<Self>) {
        if let Some(release) = self.selected().cloned() {
            cx.emit(ReleasesEvent::Edit(Box::new(release)));
        }
    }

    #[must_use]
    pub fn can_upload(&self) -> bool {
        self.can_upload
    }

    /// Picks files and attaches them to the release selected now, even if
    /// another is selected while the file picker is open.
    pub fn prompt_upload(&mut self, cx: &mut Context<Self>) {
        let Some(release) = self.selected().cloned() else {
            return;
        };
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.upload_to(release, paths, cx));
        })
        .detach();
    }

    /// Attaches files to the selected release, one after another.
    pub fn upload(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if let Some(release) = self.selected().cloned() {
            self.upload_to(release, paths, cx);
        }
    }

    fn upload_to(&mut self, release: Release, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.uploading.is_some() || paths.is_empty() {
            return;
        }
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            return;
        };
        let provider: Arc<dyn Provider> = Arc::from(provider);
        self.notice = None;
        self.uploading = paths.first().map(|path| file_name(path));
        cx.notify();
        self.upload_task = Some(cx.spawn(async move |this, cx| {
            let mut attached = Vec::new();
            let mut failure = None;
            for path in paths {
                let name = file_name(&path);
                let _ = this.update(cx, |this, cx| {
                    this.uploading = Some(name.clone());
                    cx.notify();
                });
                // Off the main thread: the client streams the file from
                // disk as it sends it.
                let sent = cx
                    .background_spawn({
                        let (provider, api, full_name, release, name) = (
                            provider.clone(),
                            api.clone(),
                            full_name.clone(),
                            release.clone(),
                            name.clone(),
                        );
                        async move {
                            let path = check_asset(&path).map_err(|error| {
                                format!("Bonsai could not read {name}. {error}")
                            })?;
                            let file = AssetUpload {
                                content_type: content_type(&name).to_owned(),
                                name: name.clone(),
                                path,
                            };
                            provider
                                .upload_release_asset(&api, &full_name, &release, file)
                                .await
                                .map_err(|error| format!("Bonsai could not attach {name}. {error}"))
                        }
                    })
                    .await;
                match sent {
                    Ok(asset) => attached.push(asset),
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.uploading = None;
                this.upload_task = None;
                let count = attached.len();
                if let Some(target) = this.releases.iter_mut().find(|r| r.tag == release.tag) {
                    target.assets.extend(attached);
                }
                if count > 0 {
                    this.changed_here(cx);
                }
                this.notice = Some(match failure {
                    Some(failure) => (false, failure.into()),
                    None if count == 1 => {
                        (true, format!("Attached 1 file to {}.", release.name).into())
                    }
                    None => (
                        true,
                        format!("Attached {count} files to {}.", release.name).into(),
                    ),
                });
                cx.notify();
            });
        }));
    }

    /// Asks whether to delete the selected release, or stops asking.
    pub fn confirm_delete(&mut self, confirming: bool, cx: &mut Context<Self>) {
        self.confirming = confirming;
        cx.notify();
    }

    /// Deletes the selected release on the host. Its tag stays.
    pub fn delete(&mut self, cx: &mut Context<Self>) {
        let Some(release) = self.selected().cloned() else {
            return;
        };
        if self.deleting {
            return;
        }
        let Some((full_name, api, provider)) =
            read_session(self.model.read(cx).snapshot(), &self.env)
        else {
            return;
        };
        self.deleting = true;
        self.notice = None;
        cx.notify();
        self.delete_task = Some(cx.spawn(async move |this, cx| {
            let result = provider.delete_release(&api, &full_name, &release).await;
            let _ = this.update(cx, |this, cx| {
                this.deleting = false;
                this.delete_task = None;
                // Another release selected meanwhile stays selected, and
                // what it was being asked stays asked.
                let still_selected = this.selected.as_deref() == Some(release.tag.as_str());
                if still_selected {
                    this.confirming = false;
                }
                match result {
                    Ok(()) => {
                        let at = this.releases.iter().position(|r| r.tag == release.tag);
                        this.releases.retain(|r| r.tag != release.tag);
                        if still_selected {
                            // The one that took its place in the list.
                            this.selected = at
                                .and_then(|at| {
                                    this.releases.get(at).or_else(|| this.releases.last())
                                })
                                .map(|r| r.tag.clone());
                        }
                        this.changed_here(cx);
                        this.notice = Some((
                            true,
                            format!(
                                "Deleted {}. Tag {} is still there.",
                                release.name, release.tag
                            )
                            .into(),
                        ));
                    }
                    Err(error) => this.notice = Some((false, error.to_string().into())),
                }
                cx.notify();
            });
        }));
    }

    fn placeholder(icon: LucideIcon, title: &str, detail: &str, cx: &App) -> AnyElement {
        let c = &UiTheme::read(cx).colors;
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.))
            .px(px(24.))
            .py(px(48.))
            .child(lucide(icon).size(px(22.)).text_color(c.muted_foreground))
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(title.to_owned()),
            )
            .child(
                div()
                    .max_w(px(320.))
                    .text_center()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child(detail.to_owned()),
            )
            .into_any_element()
    }

    /// The selected release's notes and files. The pane is one list, so
    /// only the rows on screen are built and laid out: see [`DetailRow`].
    pub fn render_detail(view: &Entity<Self>, cx: &mut App) -> AnyElement {
        let this = view.read(cx);
        let Some(release) = this.selected() else {
            let detail = this.notice.as_ref().map_or_else(
                || "Pick a release to see its notes and files.".to_owned(),
                |(_, text)| text.to_string(),
            );
            return Self::placeholder(LucideIcon::Package, "No release selected", &detail, cx);
        };
        let tag = release.tag.clone();
        let rows = Self::detail_rows(release);
        let state = this.detail_list.show(tag.clone(), &rows);
        let rows: Rc<Vec<DetailRow>> = Rc::new(rows.into_iter().map(|row| row.row).collect());
        let last = rows.len().saturating_sub(1);
        let row_view = view.clone();
        let body = list(state, move |ix, _, cx| {
            let Some(&row) = rows.get(ix) else {
                return div().into_any_element();
            };
            div()
                .w_full()
                .max_w(px(760.))
                .px(px(PANE_PADDING))
                .pt(px(row.gap_above()))
                .when(ix == last, |this| this.pb(px(PANE_PADDING)))
                .children(Self::render_detail_row(&row_view, &tag, row, cx))
                .into_any_element()
        })
        .size_full();
        div()
            .id("releases.detail")
            .size_full()
            .child(body)
            .into_any_element()
    }

    /// The first row of the detail pane on screen, counted from 0, and
    /// how many rows it was last drawn with: the top, a row for each
    /// file, and the notes.
    #[must_use]
    pub fn detail_scroll(&self) -> (usize, usize) {
        (self.detail_list.top(), self.detail_list.len())
    }

    /// The rows of `release`'s detail pane, top to bottom.
    fn detail_rows(release: &Release) -> Vec<Row<DetailRow>> {
        // The top's height follows from what is being done to the
        // release, so it's measured again whenever it's near the screen.
        let mut rows = vec![Row::new(DetailRow::Top, "top").restless()];
        for (index, asset) in release.assets.iter().enumerate() {
            rows.push(asset_row(index, asset));
        }
        rows.push(Row::new(DetailRow::Notes, "notes").stamped(release.body.len()));
        rows
    }

    /// One row of the detail pane of the release tagged `tag`.
    fn render_detail_row(
        view: &Entity<Self>,
        tag: &str,
        row: DetailRow,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let this = view.read(cx);
        // What's selected can't change between a render and its layout,
        // but a row for another release would be wrong, so nothing is
        // drawn.
        let release = this.selected().filter(|release| release.tag == tag)?;
        let theme = UiTheme::read(cx);
        let c = &theme.colors;
        Some(match row {
            DetailRow::Top => this.render_top(view, release, theme, cx),
            DetailRow::Asset(index) => render_asset(index, release.assets.get(index)?, theme),
            DetailRow::Notes => {
                let notes = if release.body.trim().is_empty() {
                    div()
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child("No release notes.")
                        .into_any_element()
                } else {
                    markdown("releases.notes", release.body.clone(), cx).into_any_element()
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Notes"),
                    )
                    .child(notes)
                    .into_any_element()
            }
        })
    }

    /// The top of `release`'s detail pane: its name, facts and actions,
    /// down to the heading over its files.
    fn render_top(
        &self,
        entity: &Entity<Self>,
        release: &Release,
        theme: &UiTheme,
        cx: &App,
    ) -> AnyElement {
        let this = self;
        let c = &theme.colors;
        let notice = this.notice.clone();
        let latest = this.latest() == Some(release.tag.as_str());
        let meta = |label: &'static str, value: String| {
            div()
                .flex()
                .gap(px(8.))
                .text_sm()
                .child(
                    div()
                        .w(px(96.))
                        .flex_shrink_0()
                        .text_color(c.muted_foreground)
                        .child(label),
                )
                .child(div().min_w_0().child(value))
        };
        let url = release.web_url.clone();
        let actions = if this.confirming {
            let keep = entity.clone();
            let delete = entity.clone();
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(div().text_sm().child(format!(
                    "Delete {} on the host? Its tag stays.",
                    release.name
                )))
                .child(
                    Button::new("releases.delete-confirm")
                        .variant(ButtonVariant::Destructive)
                        .size(ButtonSize::Sm)
                        .label(if this.deleting {
                            "Deleting…"
                        } else {
                            "Delete"
                        })
                        .disabled(this.deleting)
                        .on_click(move |_, _, cx| delete.update(cx, Self::delete)),
                )
                .child(
                    Button::new("releases.delete-keep")
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .label("Keep")
                        .disabled(this.deleting)
                        .on_click(move |_, _, cx| {
                            keep.update(cx, |this, cx| this.confirm_delete(false, cx));
                        }),
                )
        } else {
            let ask = entity.clone();
            let edit = entity.clone();
            let attach = entity.clone();
            let can_upload = this.can_upload;
            let uploading = this.uploading.clone();
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(
                    Button::new("releases.browser")
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .child(
                            lucide(LucideIcon::ExternalLink)
                                .size(px(14.))
                                .text_color(c.foreground),
                        )
                        .label("Open in Browser")
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                )
                .child(
                    Button::new("releases.edit")
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .child(
                            lucide(LucideIcon::Pencil)
                                .size(px(14.))
                                .text_color(c.foreground),
                        )
                        .label(if release.draft {
                            "Edit or Publish…"
                        } else {
                            "Edit…"
                        })
                        .on_click(move |_, _, cx| edit.update(cx, Self::edit)),
                )
                .when(can_upload, |this| {
                    this.child(
                        Button::new("releases.attach")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .child(
                                lucide(LucideIcon::Upload)
                                    .size(px(14.))
                                    .text_color(c.foreground),
                            )
                            .label(match &uploading {
                                Some(name) => format!("Attaching {name}…"),
                                None => "Attach Files…".to_owned(),
                            })
                            .disabled(uploading.is_some())
                            .on_click(move |_, _, cx| attach.update(cx, Self::prompt_upload)),
                    )
                })
                .child(
                    Button::new("releases.delete")
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .label("Delete Release…")
                        .on_click(move |_, _, cx| {
                            ask.update(cx, |this, cx| this.confirm_delete(true, cx));
                        }),
                )
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .min_w_0()
                            .text_lg()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(release.name.clone()),
                    )
                    .children(badges(release, latest, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(meta("Tag", release.tag.clone()))
                    .when_some(release.published_at.clone(), |this, at| {
                        this.child(meta(
                            if release.draft {
                                "Created"
                            } else {
                                "Published"
                            },
                            when(&at),
                        ))
                    })
                    .when_some(release.author.clone(), |this, author| {
                        this.child(meta("By", author))
                    }),
            )
            .child(actions)
            .when_some(notice, |this, (ok, text)| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(if ok {
                            c.muted_foreground
                        } else {
                            c.destructive
                        })
                        .child(text),
                )
            })
            .when(!release.assets.is_empty(), |this| {
                this.child(
                    div()
                        .text_sm()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child("Files"),
                )
            })
            .into_any_element()
    }

    /// The newest published release that isn't a pre-release, as hosts
    /// mark "Latest".
    fn latest(&self) -> Option<&str> {
        self.releases
            .iter()
            .find(|release| !release.draft && !release.prerelease)
            .map(|release| release.tag.as_str())
    }
}

/// One of a release's files: its name, size and downloads. Clicking it
/// opens it in the browser.
fn render_asset(
    index: usize,
    asset: &bonsai_providers::ReleaseAsset,
    theme: &UiTheme,
) -> AnyElement {
    let c = &theme.colors;
    let asset_url = asset.url.clone();
    let mut facts = Vec::new();
    if let Some(size) = asset.size {
        facts.push(file_size(size));
    }
    if let Some(downloads) = asset.downloads {
        facts.push(if downloads == 1 {
            "1 download".to_owned()
        } else {
            format!("{downloads} downloads")
        });
    }
    div()
        .id(("releases.asset", index))
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(8.))
        .py(px(6.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|s| s.bg(c.muted))
        .on_click(move |_, _, cx| cx.open_url(&asset_url))
        .child(
            lucide(LucideIcon::Download)
                .size(px(15.))
                .text_color(c.muted_foreground),
        )
        .child(div().flex_1().min_w_0().text_sm().child(asset.name.clone()))
        .child(
            div()
                .text_xs()
                .text_color(c.muted_foreground)
                .child(facts.join(" · ")),
        )
        .into_any_element()
}

fn pill(text: &'static str, color: Hsla) -> AnyElement {
    div()
        .flex_shrink_0()
        .px(px(6.))
        .rounded(px(999.))
        .bg(color.opacity(0.15))
        .text_color(color)
        .text_xs()
        .font_weight(gpui_kit::FontWeight::MEDIUM)
        .child(text)
        .into_any_element()
}

fn badges(release: &Release, latest: bool, cx: &App) -> Vec<AnyElement> {
    let c = &UiTheme::read(cx).colors;
    let mut badges = Vec::new();
    if latest {
        badges.push(pill("Latest", c.success.into()));
    }
    if release.draft {
        badges.push(pill("Draft", c.muted_foreground.into()));
    }
    if release.prerelease {
        badges.push(pill("Pre-release", c.warning.into()));
    }
    badges
}

/// The largest file a release takes (GitHub's limit). The file is sent
/// from disk, not held in memory.
const MAX_ASSET_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The file's absolute path, once it is checked it can be attached: it is
/// a file Bonsai can open, and not too large.
fn check_asset(path: &Path) -> Result<PathBuf, String> {
    let metadata = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("It is not a file.".to_owned());
    }
    if metadata.len() > MAX_ASSET_BYTES {
        return Err(format!(
            "It is {}, and a release file can be 2 GB at most.",
            file_size(metadata.len())
        ));
    }
    std::fs::File::open(path).map_err(|e| e.to_string())?;
    std::path::absolute(path).map_err(|e| e.to_string())
}

/// A path's file name, as the host will show it.
fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The media type to upload a file as, by its extension.
#[must_use]
pub fn content_type(name: &str) -> &'static str {
    let extension = Path::new(name)
        .extension()
        .map_or_default(|e| e.to_string_lossy().to_ascii_lowercase());
    match extension.as_str() {
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "xz" => "application/x-xz",
        "bz2" => "application/x-bzip2",
        "tar" => "application/x-tar",
        "dmg" => "application/x-apple-diskimage",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "txt" | "sha256" | "asc" => "text/plain",
        "md" => "text/markdown",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "svg" => "image/svg+xml",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
}

/// How long ago an RFC 3339 time was, or its date when it can't be read.
pub(crate) fn when(text: &str) -> String {
    parse_time(text).map_or_else(|| text.get(..10).unwrap_or(text).to_owned(), ago)
}

/// A size such as `4.2 MB`.
#[must_use]
pub fn file_size(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let value = bytes as f64;
    if bytes < 1_000 {
        format!("{bytes} B")
    } else if bytes < 1_000_000 {
        format!("{:.1} KB", value / 1e3)
    } else if bytes < 1_000_000_000 {
        format!("{:.1} MB", value / 1e6)
    } else {
        format!("{:.1} GB", value / 1e9)
    }
}

impl Render for ReleasesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let latest = self.latest().map(str::to_owned);
        let body = match &self.status {
            Status::Loading if self.releases.is_empty() => Self::placeholder(
                LucideIcon::Package,
                "Reading releases…",
                "The latest 30 releases show here.",
                cx,
            ),
            Status::Unavailable(why) => {
                Self::placeholder(LucideIcon::Package, "No releases here", why, cx)
            }
            Status::Failed(why) => Self::placeholder(
                LucideIcon::TriangleExclamationPoint,
                "Bonsai could not read releases",
                why,
                cx,
            ),
            _ if self.releases.is_empty() => Self::placeholder(
                LucideIcon::Package,
                "No releases yet",
                "Publish one from a tag: right-click it in the sidebar and pick Create Release….",
                cx,
            ),
            _ => {
                let mut list = self.list_keys.scrolls(
                    div()
                        .id("releases.list")
                        .size_full()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .py(px(4.)),
                );
                for (index, release) in self.releases.iter().enumerate() {
                    let tag = release.tag.clone();
                    let is_selected = self.selected.as_deref() == Some(release.tag.as_str());
                    let is_latest = latest.as_deref() == Some(release.tag.as_str());
                    let mut details = vec![release.tag.clone()];
                    if !release.assets.is_empty() {
                        details.push(if release.assets.len() == 1 {
                            "1 file".to_owned()
                        } else {
                            format!("{} files", release.assets.len())
                        });
                    }
                    list = list.child(
                        div()
                            .id(("releases.row", index))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .mx(px(6.))
                            .my(px(1.))
                            .px(px(8.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .when(is_selected, |this| this.bg(c.accent))
                            .hover(|s| s.bg(c.muted))
                            .on_click(cx.listener(move |this, _, _, cx| this.select(&tag, cx)))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(26.))
                                    .rounded(px(999.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .bg(c.muted)
                                    .child(
                                        lucide(LucideIcon::Tag)
                                            .size(px(14.))
                                            .text_color(c.muted_foreground),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_sm()
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .child(release.name.clone()),
                                            )
                                            .children(badges(release, is_latest, cx)),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_xs()
                                            .text_color(c.muted_foreground)
                                            .child(details.join(" · ")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .flex_col()
                                    .items_end()
                                    .gap(px(1.))
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .when_some(release.published_at.as_deref(), |this, at| {
                                        this.child(when(at))
                                    })
                                    .when_some(release.author.clone(), |this, author| {
                                        this.child(author)
                                    }),
                            ),
                    );
                }
                list.into_any_element()
            }
        };
        let toolbar = div()
            .flex()
            .items_center()
            .h(px(44.))
            .px(px(12.))
            .border_b_1()
            .border_color(c.border)
            // The title and the count share a baseline, and together sit
            // in the middle of the bar, as CI runs' do.
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Releases"),
                    )
                    .when(!self.releases.is_empty(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(format!("· {}", self.releases.len())),
                        )
                    }),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(toolbar)
            // The releases below are as they were last read.
            .when_some(
                self.stale
                    .clone()
                    .filter(|_| self.status == Status::Ready && !self.releases.is_empty()),
                |this, why| this.child(crate::hosted::not_updated("releases.stale", &why, cx)),
            )
            .child(
                // The list's pane takes the keyboard: see `list_keys`.
                self.list_keys
                    .pane(div().flex_1().min_h_0(), cx, Self::move_selection)
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use bonsai_providers::ReleaseAsset;

    use super::{asset_row, check_asset, content_type, file_size};

    #[test]
    fn a_file_row_is_the_file_wherever_it_is() {
        let asset = |name: &str| ReleaseAsset {
            name: name.into(),
            url: format!("https://h/{name}"),
            size: Some(5),
            downloads: None,
        };
        let zip = asset("engine.zip");
        // A file listed above it doesn't make it another row.
        assert_eq!(asset_row(1, &zip).id(), asset_row(0, &zip).id());
        assert_ne!(
            asset_row(0, &zip).id(),
            asset_row(0, &asset("engine.tgz")).id()
        );
        // Names of the same length stamp apart, so a renamed file is
        // measured again.
        assert_ne!(
            asset_row(0, &asset("a.zip")).stamp(),
            asset_row(0, &asset("b.zip")).stamp()
        );
    }

    #[test]
    fn checks_a_file_can_be_attached_without_reading_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.zip");
        std::fs::write(&file, b"PK").unwrap();
        assert_eq!(check_asset(&file).unwrap(), file);
        assert!(check_asset(&file).unwrap().is_absolute());
        assert!(check_asset(dir.path()).is_err());
        assert!(check_asset(&dir.path().join("gone.zip")).is_err());
    }

    #[test]
    fn picks_media_types_by_extension() {
        assert_eq!(content_type("Bonsai.dmg"), "application/x-apple-diskimage");
        assert_eq!(content_type("engine.TAR.GZ"), "application/gzip");
        assert_eq!(content_type("SHA256SUMS"), "application/octet-stream");
        assert_eq!(content_type("notes.txt"), "text/plain");
    }

    #[test]
    fn says_file_sizes() {
        assert_eq!(file_size(512), "512 B");
        assert_eq!(file_size(4_200_000), "4.2 MB");
        assert_eq!(file_size(1_500), "1.5 KB");
        assert_eq!(file_size(2_000_000_000), "2.0 GB");
    }
}
