//! Repository Settings: this repository's committer identity, commit
//! signing, fetch pruning, Git LFS, sparse checkout and hooks (CONTEXT.md:
//! Repository settings).

use bonsai_git::{LfsLock, RepoSettings, RepoSettingsEdit, SigningChoice, SparseCheckout};
use std::collections::{HashMap, HashSet};

use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    repository::{RepositoryEvent, RepositoryModel},
    settings_sheet::SettingsSheet,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        dialog::{dialog_footer, dialog_title},
        input::{Input, InputState},
        switch::Switch,
        theme::UiTheme,
        toggle_group::{ToggleGroup, ToggleGroupItem},
    },
};

pub enum RepoSettingsEvent {
    Dismissed,
    /// Opens Git Settings, with every setting.
    ShowAll,
}

/// Files locked on the LFS server, read when the sheet opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LfsLocks {
    /// Nothing is stored with LFS, so there's nothing to lock.
    Unused,
    Loading,
    Ready(Vec<LfsLock>),
    Failed(SharedString),
}

pub struct RepoSettingsSheet {
    model: Entity<RepositoryModel>,
    settings: RepoSettings,
    name: Entity<InputState>,
    email: Entity<InputState>,
    key: Entity<InputState>,
    signing: SigningChoice,
    prune: Option<bool>,
    rerere: Option<bool>,
    /// How many conflict resolutions Git remembers here.
    remembered: usize,
    /// Forget All was pressed once and waits for a second press.
    confirm_forget: bool,
    update_refs: Option<bool>,
    fsmonitor: Option<bool>,
    /// Whether conflicts show the original lines; `None` leaves it to
    /// the global config.
    show_base: Option<bool>,
    /// The installed Git LFS version, if any.
    lfs_version: Option<String>,
    /// Patterns stored with Git LFS.
    lfs_patterns: Vec<String>,
    /// Committed files the patterns cover that aren't in Git LFS yet.
    lfs_not_stored: Vec<std::path::PathBuf>,
    lfs_locks: LfsLocks,
    /// The working tree's sparse checkout, as last applied.
    sparse: SparseCheckout,
    /// The folders a sparse checkout can choose: the top-level ones.
    sparse_choices: Vec<String>,
    /// The folders inside each folder read so far, by its path.
    sparse_children: HashMap<String, Vec<String>>,
    /// Folders shown open, with their subfolders listed.
    sparse_open: HashSet<String>,
    /// Folders whose subfolders couldn't be read, listing only chosen ones.
    sparse_unlisted: HashSet<String>,
    /// The folders picked to check out, applied with Apply.
    sparse_chosen: Vec<String>,
    /// Whether Apply turns the sparse index on.
    sparse_index_chosen: bool,
    /// The sparse checkout change running, read again when it finishes.
    sparse_pending: Option<SharedString>,
    _model_events: gpui_kit::Subscription,
    error: Option<SharedString>,
    /// Until the repository has been read, Save would write empty fields.
    loading: bool,
}

impl EventEmitter<RepoSettingsEvent> for RepoSettingsSheet {}

/// "Ada Lovelace (global)", for a placeholder showing what applies when
/// the field is empty.
fn inherited(value: Option<&str>, otherwise: &str) -> String {
    value.map_or_else(|| otherwise.to_owned(), |v| format!("{v} (global)"))
}

/// What the sheet reads from the repository when it opens: several Git
/// processes, so they run in the background.
struct Loaded {
    settings: Result<RepoSettings, String>,
    lfs_version: Option<String>,
    lfs_patterns: Vec<String>,
    lfs_not_stored: Vec<std::path::PathBuf>,
    sparse: LoadedSparse,
    remembered: usize,
}

/// The sparse checkout as read from the repository.
struct LoadedSparse {
    sparse: SparseCheckout,
    choices: Vec<String>,
    /// The subfolders along the way to each chosen nested folder, so they
    /// can be shown open.
    children: HashMap<String, Vec<String>>,
    /// Folders whose list couldn't be read (not in this commit), holding
    /// only the chosen folders inside them.
    unlisted: HashSet<String>,
}

impl LoadedSparse {
    fn read(repository: &bonsai_git::Repository) -> Self {
        let sparse = repository.sparse_checkout().unwrap_or(SparseCheckout {
            cone: true,
            ..SparseCheckout::default()
        });
        let mut choices = repository.top_level_folders().unwrap_or_default();
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        let mut unlisted = HashSet::new();
        if sparse.cone {
            for folder in &sparse.folders {
                for parent in ancestors(folder) {
                    if !children.contains_key(&parent) {
                        if let Ok(found) = repository.subfolders(&parent) {
                            children.insert(parent, found);
                        } else {
                            children.insert(parent.clone(), Vec::new());
                            unlisted.insert(parent);
                        }
                    }
                }
                // Chosen but not in this commit: listed anyway, with the
                // folders on the way to it, so it can be turned off.
                let mut on_the_way = ancestors(folder);
                on_the_way.push(folder.clone());
                for path in on_the_way {
                    let listed = match path.rsplit_once('/') {
                        Some((parent, _)) => children.entry(parent.to_owned()).or_default(),
                        None => &mut choices,
                    };
                    if !listed.contains(&path) {
                        listed.push(path);
                        listed.sort();
                    }
                }
            }
        }
        Self {
            sparse,
            choices,
            children,
            unlisted,
        }
    }
}

impl Loaded {
    fn read(repository: &bonsai_git::Repository) -> Self {
        let lfs_version = repository.lfs_version();
        let lfs_patterns = repository.lfs_tracked().unwrap_or_default();
        // Nested .gitattributes count too, so not only when the root one
        // names patterns.
        let lfs_not_stored = if lfs_version.is_some() {
            repository.lfs_not_stored().unwrap_or_default()
        } else {
            Vec::new()
        };
        Self {
            settings: repository.repo_settings().map_err(|e| e.to_string()),
            lfs_version,
            lfs_patterns,
            lfs_not_stored,
            sparse: LoadedSparse::read(repository),
            remembered: repository.remembered_resolution_count().unwrap_or(0),
        }
    }
}

impl RepoSettingsSheet {
    /// Opens at once; the fields fill in when the repository has been read.
    pub fn new(
        model: Entity<RepositoryModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field = |cx: &mut Context<Self>| cx.new(|cx| InputState::new(window, cx));
        let (name, email, key) = (field(cx), field(cx), field(cx));
        let repository = model.read(cx).repository().clone();
        let read = cx.background_spawn(async move { Loaded::read(&repository) });
        cx.spawn_in(window, async move |this, cx| {
            let loaded = read.await;
            let _ = this.update_in(cx, |this, window, cx| this.fill(loaded, window, cx));
        })
        .detach();
        let model_events = cx.subscribe(&model, |this, _, event, cx| {
            if let RepositoryEvent::OperationFinished { name, .. } = event
                && this.sparse_pending.as_ref() == Some(name)
            {
                this.sparse_pending = None;
                this.sparse_applied(cx);
            }
        });
        Self {
            model,
            settings: RepoSettings::default(),
            name,
            email,
            key,
            signing: SigningChoice::Inherit,
            prune: None,
            rerere: None,
            remembered: 0,
            confirm_forget: false,
            update_refs: None,
            fsmonitor: None,
            show_base: None,
            lfs_version: None,
            lfs_patterns: Vec::new(),
            lfs_not_stored: Vec::new(),
            sparse: SparseCheckout::default(),
            sparse_choices: Vec::new(),
            sparse_children: HashMap::new(),
            sparse_open: HashSet::new(),
            sparse_unlisted: HashSet::new(),
            sparse_chosen: Vec::new(),
            sparse_index_chosen: false,
            sparse_pending: None,
            _model_events: model_events,
            error: None,
            lfs_locks: LfsLocks::Unused,
            loading: true,
        }
    }

    /// Shows what was read from the repository.
    fn fill(&mut self, loaded: Loaded, window: &mut Window, cx: &mut Context<Self>) {
        self.remembered = loaded.remembered;
        let (settings, error) = match loaded.settings {
            Ok(settings) => (settings, None),
            Err(error) => (RepoSettings::default(), Some(error.into())),
        };
        let fill = |input: &Entity<InputState>,
                    value: Option<&str>,
                    placeholder: String,
                    window: &mut Window,
                    cx: &mut Context<Self>| {
            input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx);
                if let Some(value) = value {
                    input.set_value(value.to_owned(), window, cx);
                }
            });
        };
        fill(
            &self.name,
            settings.name.local.as_deref(),
            inherited(settings.name.inherited.as_deref(), "No name set"),
            window,
            cx,
        );
        fill(
            &self.email,
            settings.email.local.as_deref(),
            inherited(settings.email.inherited.as_deref(), "No email set"),
            window,
            cx,
        );
        fill(
            &self.key,
            settings.key.local.as_deref(),
            inherited(settings.key.inherited.as_deref(), "Not set"),
            window,
            cx,
        );
        let is_true =
            |v: &str| matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1");
        self.signing = settings.signing();
        self.prune = settings.prune.local.as_deref().map(is_true);
        self.rerere = settings.rerere.local.as_deref().map(is_true);
        self.update_refs = settings.update_refs.local.as_deref().map(is_true);
        self.fsmonitor = settings.fsmonitor.local.as_deref().map(is_true);
        self.show_base = settings.shows_base();
        self.settings = settings;
        self.error = error;
        self.lfs_version = loaded.lfs_version;
        self.lfs_patterns = loaded.lfs_patterns;
        self.lfs_not_stored = loaded.lfs_not_stored;
        // Off, every folder is there; on, only the chosen ones.
        self.fill_sparse(loaded.sparse);
        self.loading = false;
        self.load_locks(cx);
        cx.notify();
    }

    /// Whether the repository is still being read; the sheet shows no
    /// settings and can't save until it has been.
    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Reads the LFS server's locks in the background.
    fn load_locks(&mut self, cx: &mut Context<Self>) {
        if self.lfs_version.is_none() || self.lfs_patterns.is_empty() {
            return;
        }
        self.lfs_locks = LfsLocks::Loading;
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move { repository.lfs_locks() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.lfs_locks = match result {
                    Ok(locks) => LfsLocks::Ready(locks),
                    Err(error) => LfsLocks::Failed(error.to_string().into()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    #[must_use]
    pub fn lfs_locks(&self) -> &LfsLocks {
        &self.lfs_locks
    }

    /// Releases `lock` on the LFS server; `force` breaks someone else's.
    pub fn unlock(&mut self, lock: LfsLock, force: bool, cx: &mut Context<Self>) {
        if let LfsLocks::Ready(locks) = &mut self.lfs_locks {
            locks.retain(|l| l.id != lock.id);
        }
        let name = format!("Unlock {}", lock.path);
        self.model.update(cx, |model, cx| {
            model.run_network(
                name,
                move |repository, _, _| repository.lfs_unlock(&lock, force),
                cx,
            );
        });
        cx.notify();
    }

    fn fill_sparse(&mut self, loaded: LoadedSparse) {
        self.sparse_chosen = if loaded.sparse.enabled {
            loaded.sparse.folders.clone()
        } else {
            loaded.choices.clone()
        };
        self.sparse_index_chosen = loaded.sparse.sparse_index;
        // Open the way to every chosen nested folder.
        self.sparse_open.extend(loaded.children.keys().cloned());
        self.sparse_children = loaded.children;
        self.sparse_unlisted = loaded.unlisted;
        self.sparse = loaded.sparse;
        self.sparse_choices = loaded.choices;
    }

    /// Reads the sparse checkout again once Apply has run, so the sheet
    /// shows what Git did, not what was asked.
    fn sparse_applied(&mut self, cx: &mut Context<Self>) {
        let repository = self.model.read(cx).repository().clone();
        let read = cx.background_spawn(async move { LoadedSparse::read(&repository) });
        cx.spawn(async move |this, cx| {
            let loaded = read.await;
            let _ = this.update(cx, |this, cx| {
                this.fill_sparse(loaded);
                cx.notify();
            });
        })
        .detach();
    }

    #[must_use]
    pub fn sparse(&self) -> &SparseCheckout {
        &self.sparse
    }

    #[must_use]
    pub fn sparse_chosen(&self) -> &[String] {
        &self.sparse_chosen
    }

    /// Whether `folder` is checked out: chosen, or inside a chosen folder.
    #[must_use]
    pub fn sparse_checked(&self, folder: &str) -> bool {
        self.sparse_chosen
            .iter()
            .any(|chosen| chosen == folder || is_inside(folder, chosen))
    }

    /// Whether only some of what's inside `folder` is checked out.
    #[must_use]
    pub fn sparse_partly(&self, folder: &str) -> bool {
        !self.sparse_checked(folder)
            && self
                .sparse_chosen
                .iter()
                .any(|chosen| is_inside(chosen, folder))
    }

    /// Picks a folder to check out, or leaves it out; Apply makes it so.
    /// Leaving out a folder inside a chosen one keeps its siblings.
    pub fn choose_sparse_folder(&mut self, folder: &str, chosen: bool, cx: &mut Context<Self>) {
        if chosen {
            self.sparse_chosen
                .retain(|f| f != folder && !is_inside(f, folder));
            self.sparse_chosen.push(folder.to_owned());
            // Every folder inside a parent on again: that's the parent.
            let mut level = folder.to_owned();
            while let Some((parent, _)) = level.rsplit_once('/') {
                if self.sparse_unlisted.contains(parent) {
                    break;
                }
                let Some(children) = self.sparse_children.get(parent) else {
                    break;
                };
                if !children
                    .iter()
                    .all(|child| self.sparse_chosen.contains(child))
                {
                    break;
                }
                self.sparse_chosen.retain(|f| !is_inside(f, parent));
                self.sparse_chosen.push(parent.to_owned());
                level = parent.to_owned();
            }
        } else if let Some(outer) = self
            .sparse_chosen
            .iter()
            .find(|f| is_inside(folder, f))
            .cloned()
        {
            // Swap the chosen folder for everything inside it on the way
            // down, except `folder`.
            self.sparse_chosen.retain(|f| *f != outer);
            let mut level = outer;
            while level != folder {
                let Some(children) = self.sparse_children.get(&level) else {
                    break;
                };
                let mut next = None;
                for child in children {
                    if child == folder || is_inside(folder, child) {
                        next = Some(child.clone());
                    } else {
                        self.sparse_chosen.push(child.clone());
                    }
                }
                let Some(next) = next else { break };
                level = next;
            }
        } else {
            self.sparse_chosen
                .retain(|f| f != folder && !is_inside(f, folder));
        }
        self.sparse_chosen.sort();
        cx.notify();
    }

    /// Shows or hides the folders inside `folder`, reading them the first
    /// time.
    pub fn toggle_sparse_folder(&mut self, folder: &str, cx: &mut Context<Self>) {
        if !self.sparse_open.remove(folder) {
            self.sparse_open.insert(folder.to_owned());
            if !self.sparse_children.contains_key(folder) || self.sparse_unlisted.contains(folder) {
                let repository = self.model.read(cx).repository().clone();
                let path = folder.to_owned();
                let read = cx.background_spawn(async move { repository.subfolders(&path) });
                let folder = folder.to_owned();
                cx.spawn(async move |this, cx| {
                    let children = read.await;
                    let _ = this.update(cx, |this, cx| {
                        match children {
                            Ok(mut children) => {
                                // Keep chosen folders this list lacks.
                                if this.sparse_unlisted.remove(&folder) {
                                    for known in
                                        this.sparse_children.remove(&folder).unwrap_or_default()
                                    {
                                        if !children.contains(&known) {
                                            children.push(known);
                                        }
                                    }
                                    children.sort();
                                }
                                this.sparse_children.insert(folder, children);
                            }
                            // Not in this commit: keep the chosen folders shown.
                            Err(_) if this.sparse_unlisted.contains(&folder) => {}
                            Err(error) => {
                                this.sparse_open.remove(&folder);
                                this.error = Some(error.to_string().into());
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    pub fn choose_sparse_index(&mut self, on: bool, cx: &mut Context<Self>) {
        self.sparse_index_chosen = on;
        cx.notify();
    }

    /// Whether Apply would change the working tree.
    #[must_use]
    pub fn sparse_changed(&self) -> bool {
        let chosen: HashSet<String> = bonsai_git::without_nested(&self.sparse_chosen)
            .into_iter()
            .collect();
        if self.sparse.enabled {
            let current: HashSet<String> = self.sparse.folders.iter().cloned().collect();
            chosen != current || self.sparse_index_chosen != self.sparse.sparse_index
        } else {
            let everything: HashSet<String> = self.sparse_choices.iter().cloned().collect();
            chosen != everything
        }
    }

    /// Checks out only the chosen folders, right away.
    pub fn apply_sparse(&mut self, cx: &mut Context<Self>) {
        let folders = bonsai_git::without_nested(&self.sparse_chosen);
        let sparse_index = self.sparse_index_chosen;
        let same_folders = folders.iter().collect::<HashSet<_>>()
            == self.sparse.folders.iter().collect::<HashSet<_>>();
        let name = if self.sparse.enabled && same_folders {
            if sparse_index {
                "Turn on the sparse index".to_owned()
            } else {
                "Turn off the sparse index".to_owned()
            }
        } else {
            match folders.len() {
                0 => "Check out only top-level files".to_owned(),
                1 => format!("Check out only {}", folders[0]),
                n => format!("Check out only {n} folders"),
            }
        };
        self.sparse = SparseCheckout {
            enabled: true,
            folders: folders.clone(),
            cone: true,
            sparse_index,
        };
        self.sparse_chosen.clone_from(&folders);
        let name = SharedString::from(name);
        self.sparse_pending = Some(name.clone());
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.set_sparse_folders(&folders, Some(sparse_index)),
                cx,
            );
        });
        cx.notify();
    }

    /// Checks every folder out again, right away.
    pub fn check_out_everything(&mut self, cx: &mut Context<Self>) {
        self.sparse = SparseCheckout {
            cone: true,
            ..SparseCheckout::default()
        };
        self.sparse_chosen = self.sparse_choices.clone();
        self.sparse_index_chosen = false;
        self.model.update(cx, |model, cx| {
            model.run(
                "Check out every folder",
                bonsai_git::Repository::disable_sparse_checkout,
                cx,
            );
        });
        self.sparse_pending = Some("Check out every folder".into());
        cx.notify();
    }

    fn sparse_rows(&self, theme: &UiTheme, cx: &mut Context<Self>) -> Vec<gpui_kit::Div> {
        let c = &theme.colors;
        // One change at a time: the sheet reads Git again when it's done.
        let busy = self.sparse_pending.is_some();
        let mut rows = vec![
            div()
                .px(px(14.))
                .py(px(10.))
                .text_xs()
                .text_color(c.muted_foreground)
                .child(if self.sparse.enabled {
                    "Only the folders turned on are in the working tree. Files at the top of the repository always are, a folder's own files come along with any folder inside it, and history keeps everything."
                } else {
                    "Every folder is checked out. In a large repository, turn off the folders you don't work in and Apply to leave them out of the working tree."
                }),
        ];
        if self.sparse.enabled && !self.sparse.cone {
            rows[0] = div()
                .px(px(14.))
                .py(px(10.))
                .text_xs()
                .text_color(c.muted_foreground)
                .child("This sparse checkout uses patterns rather than folders, so Bonsai shows them as they are. To choose folders instead, check out everything first.");
            for pattern in &self.sparse.folders {
                rows.push(
                    div()
                        .px(px(14.))
                        .py(px(6.))
                        .text_sm()
                        .font_family(theme.fonts.mono.clone())
                        .child(pattern.clone()),
                );
            }
            rows.push(
                div().flex().justify_end().px(px(14.)).py(px(10.)).child(
                    Button::new("repo-settings.sparse.everything")
                        .label("Check Out Everything")
                        .variant(ButtonVariant::Outline)
                        .disabled(busy)
                        .on_click(cx.listener(|sheet, _, _, cx| sheet.check_out_everything(cx))),
                ),
            );
            return rows;
        }
        let mut shown = Vec::new();
        let mut stack: Vec<(String, usize)> = self
            .sparse_choices
            .iter()
            .rev()
            .map(|folder| (folder.clone(), 0))
            .collect();
        while let Some((folder, depth)) = stack.pop() {
            if self.sparse_open.contains(&folder)
                && let Some(children) = self.sparse_children.get(&folder)
            {
                stack.extend(
                    children
                        .iter()
                        .rev()
                        .map(|child| (child.clone(), depth + 1)),
                );
            }
            shown.push((folder, depth));
        }
        for (folder, depth) in shown {
            let checked = self.sparse_checked(&folder);
            let partly = self.sparse_partly(&folder);
            let caption = if checked {
                "Checked out"
            } else if partly {
                "Partly checked out"
            } else {
                "Left out"
            };
            let open = self.sparse_open.contains(&folder);
            let empty = self.sparse_children.get(&folder).is_some_and(Vec::is_empty);
            let label = folder.rsplit('/').next().unwrap_or(&folder).to_owned();
            let (toggle, choose) = (folder.clone(), folder.clone());
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pl(px(
                        8. + 18. * f32::from(u8::try_from(depth).unwrap_or(u8::MAX))
                    ))
                    .pr(px(14.))
                    .py(px(8.))
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "repo-settings.sparse.open:{folder}"
                            )))
                            .flex_none()
                            .size(px(18.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .when(!empty, |this| {
                                this.cursor_pointer()
                                    .hover(|this| this.bg(c.accent))
                                    .on_click(cx.listener(move |sheet, _, _, cx| {
                                        sheet.toggle_sparse_folder(&toggle, cx);
                                    }))
                                    .child(
                                        lucide(if open {
                                            LucideIcon::ChevronDown
                                        } else {
                                            LucideIcon::ChevronRight
                                        })
                                        .size(px(12.))
                                        .text_color(c.muted_foreground),
                                    )
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_sm().child(format!("{label}/")))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(c.muted_foreground)
                                    .child(caption),
                            ),
                    )
                    .child(
                        div().flex_none().child(
                            Switch::new(SharedString::from(format!(
                                "repo-settings.sparse:{folder}"
                            )))
                            .checked(checked || partly)
                            .disabled(busy)
                            .aria_label(format!("Check out {folder}"))
                            .on_change(cx.listener(
                                move |sheet, checked: &bool, _, cx| {
                                    sheet.choose_sparse_folder(&choose, *checked, cx);
                                },
                            )),
                        ),
                    ),
            );
        }
        let supported =
            self.model.read(cx).repository().git().version() >= bonsai_git::SPARSE_INDEX_SINCE;
        // Only matters once something is left out.
        if self.sparse.enabled || self.sparse_changed() {
            rows.push(SettingsSheet::row(
            "Sparse index",
            if supported {
                "Makes status and commits faster when much is left out. Git apps that don't know it may not open the repository."
            } else {
                "Needs Git 2.32 or later."
            },
            None,
            Switch::new("repo-settings.sparse.index")
                .checked(self.sparse_index_chosen)
                .disabled(!supported || busy)
                .aria_label("Sparse index")
                .on_change(cx.listener(|sheet, on: &bool, _, cx| {
                    sheet.choose_sparse_index(*on, cx);
                })),
            theme,
        ));
        }
        let changed = self.sparse_changed();
        rows.push(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.))
                .px(px(14.))
                .py(px(10.))
                .when(self.sparse.enabled, |this| {
                    this.child(
                        Button::new("repo-settings.sparse.everything")
                            .label("Check Out Everything")
                            .variant(ButtonVariant::Outline)
                            .disabled(busy)
                            .on_click(
                                cx.listener(|sheet, _, _, cx| sheet.check_out_everything(cx)),
                            ),
                    )
                })
                .child(
                    Button::new("repo-settings.sparse.apply")
                        .label("Apply")
                        .variant(ButtonVariant::Outline)
                        .disabled(!changed || busy)
                        .on_click(cx.listener(|sheet, _, _, cx| sheet.apply_sparse(cx))),
                ),
        );
        rows
    }

    #[must_use]
    pub fn settings(&self) -> &RepoSettings {
        &self.settings
    }

    pub fn set_signing(&mut self, signing: SigningChoice, cx: &mut Context<Self>) {
        self.signing = signing;
        cx.notify();
    }

    pub fn set_prune(&mut self, prune: Option<bool>, cx: &mut Context<Self>) {
        self.prune = prune;
        cx.notify();
    }

    /// Forgets every conflict resolution Git remembers here.
    /// The first press asks again; the second forgets.
    pub fn forget_remembered(&mut self, cx: &mut Context<Self>) {
        if !self.confirm_forget {
            self.confirm_forget = true;
            cx.notify();
            return;
        }
        self.confirm_forget = false;
        self.remembered = 0;
        self.model.update(cx, |model, cx| {
            model.run_read_only(
                "Forget remembered conflict resolutions",
                bonsai_git::Repository::forget_all_resolutions,
                cx,
            );
        });
        cx.notify();
    }

    pub fn set_rerere(&mut self, rerere: Option<bool>, cx: &mut Context<Self>) {
        self.rerere = rerere;
        cx.notify();
    }

    pub fn set_update_refs(&mut self, update_refs: Option<bool>, cx: &mut Context<Self>) {
        self.update_refs = update_refs;
        cx.notify();
    }

    pub fn set_show_base(&mut self, show_base: Option<bool>, cx: &mut Context<Self>) {
        self.show_base = show_base;
        cx.notify();
    }

    pub fn set_fsmonitor(&mut self, fsmonitor: Option<bool>, cx: &mut Context<Self>) {
        self.fsmonitor = fsmonitor;
        cx.notify();
    }

    /// Adds the repository to Git's scheduled maintenance, or takes it out,
    /// right away.
    pub fn set_maintained(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.maintained = on;
        let name = if on {
            "Start background maintenance"
        } else {
            "Stop background maintenance"
        };
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.set_background_maintenance(on, true),
                cx,
            );
        });
        cx.notify();
    }

    /// The edit the fields describe.
    #[must_use]
    pub fn edit(&self, cx: &gpui_kit::App) -> RepoSettingsEdit {
        let text = |input: &Entity<InputState>| {
            Some(input.read(cx).value().trim().to_owned()).filter(|v| !v.is_empty())
        };
        RepoSettingsEdit {
            name: text(&self.name),
            email: text(&self.email),
            signing: self.signing,
            key: text(&self.key),
            prune: self.prune,
            rerere: self.rerere,
            update_refs: self.update_refs,
            fsmonitor: self.fsmonitor,
            show_base: self.show_base,
        }
    }

    /// Writes the fields to the repository's config and closes.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let edit = self.edit(cx);
        self.model.update(cx, |model, cx| {
            model.run(
                "Save repository settings",
                move |repository| repository.apply_repo_settings(&edit),
                cx,
            );
        });
        cx.emit(RepoSettingsEvent::Dismissed);
    }

    /// Turns a hook on or off right away.
    pub fn set_hook(&mut self, name: String, enabled: bool, cx: &mut Context<Self>) {
        if let Some(hook) = self.settings.hooks.iter_mut().find(|h| h.name == name) {
            hook.enabled = enabled;
        }
        let verb = if enabled { "Turn on" } else { "Turn off" };
        self.model.update(cx, |model, cx| {
            model.run(
                format!("{verb} the {name} hook"),
                move |repository| repository.set_hook_enabled(&name, enabled),
                cx,
            );
        });
        cx.notify();
    }

    #[must_use]
    pub fn lfs_patterns(&self) -> &[String] {
        &self.lfs_patterns
    }

    /// Stops storing files matching `pattern` with Git LFS, right away.
    pub fn untrack_lfs(&mut self, pattern: String, cx: &mut Context<Self>) {
        self.lfs_patterns.retain(|p| *p != pattern);
        self.model.update(cx, |model, cx| {
            model.run(
                format!("Stop storing {pattern} with Git LFS"),
                move |repository| repository.lfs_untrack(&pattern),
                cx,
            );
        });
        cx.notify();
    }

    /// Stages the committed files the patterns cover as LFS pointers.
    pub fn store_committed_in_lfs(&mut self, cx: &mut Context<Self>) {
        let paths = std::mem::take(&mut self.lfs_not_stored);
        let name = match paths.as_slice() {
            [one] => format!("Store {} with Git LFS", one.display()),
            many => format!("Store {} committed files with Git LFS", many.len()),
        };
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.lfs_store_committed(&paths),
                cx,
            );
        });
        cx.notify();
    }

    /// Downloads the LFS files the checked-out commit needs.
    pub fn pull_lfs(&mut self, cx: &mut Context<Self>) {
        self.model.update(cx, |model, cx| {
            model.run_network(
                "Download Git LFS files",
                |repository, _, _| repository.lfs_pull(),
                cx,
            );
        });
    }

    fn lfs_rows(&self, theme: &UiTheme, cx: &mut Context<Self>) -> Vec<gpui_kit::Div> {
        let c = &theme.colors;
        let note = |text: String| {
            div()
                .px(px(14.))
                .py(px(10.))
                .text_xs()
                .text_color(c.muted_foreground)
                .child(text)
        };
        let Some(version) = &self.lfs_version else {
            return vec![note(
                "Git LFS isn't installed. Install it with `brew install git-lfs` to store large files outside the repository."
                    .to_owned(),
            )];
        };
        let mut rows = Vec::new();
        if self.lfs_patterns.is_empty() {
            rows.push(note(format!(
                "Nothing is stored with Git LFS {version} yet. In Changes, a file's Git LFS menu starts storing it."
            )));
        }
        for (index, pattern) in self.lfs_patterns.iter().enumerate() {
            let pattern = pattern.clone();
            rows.push(SettingsSheet::row(
                pattern.clone(),
                "Stored with Git LFS",
                None,
                Button::new(("repo-settings.lfs.untrack", index))
                    .label("Stop Storing")
                    .variant(ButtonVariant::Outline)
                    .on_click(cx.listener(move |sheet, _, _, cx| {
                        sheet.untrack_lfs(pattern.clone(), cx);
                    })),
                theme,
            ));
        }
        if self.lfs_patterns.is_empty() && self.lfs_not_stored.is_empty() {
            return rows;
        }
        if !self.lfs_not_stored.is_empty() {
            let count = self.lfs_not_stored.len();
            let first = self.lfs_not_stored[0].display().to_string();
            rows.push(SettingsSheet::row(
                if count == 1 {
                    "1 committed file isn't in Git LFS".to_owned()
                } else {
                    format!("{count} committed files aren't in Git LFS")
                },
                format!(
                    "{first}{} {} committed before {} pattern was added, so {} still in the repository and can show as changed. Storing stages {} as LFS pointers; earlier commits keep their copies.",
                    match count {
                        1 => String::new(),
                        2 => " and 1 more".to_owned(),
                        n => format!(" and {} more", n - 1),
                    },
                    if count == 1 { "was" } else { "were" },
                    if count == 1 { "its" } else { "their" },
                    if count == 1 { "it's" } else { "they're" },
                    if count == 1 { "it" } else { "them" },
                ),
                None,
                Button::new("repo-settings.lfs.store-committed")
                    .label("Store with Git LFS")
                    .variant(ButtonVariant::Outline)
                    .on_click(cx.listener(|sheet, _, _, cx| sheet.store_committed_in_lfs(cx))),
                theme,
            ));
        }
        rows.push(SettingsSheet::row(
            "Download files",
            format!("Fetches the LFS files this checkout needs, with Git LFS {version}."),
            None,
            Button::new("repo-settings.lfs.pull")
                .label("Download")
                .variant(ButtonVariant::Outline)
                .on_click(cx.listener(|sheet, _, _, cx| sheet.pull_lfs(cx))),
            theme,
        ));
        rows
    }

    fn lock_rows(&self, theme: &UiTheme, cx: &mut Context<Self>) -> Vec<gpui_kit::Div> {
        let c = &theme.colors;
        let note = |text: String| {
            div()
                .px(px(14.))
                .py(px(10.))
                .text_xs()
                .text_color(c.muted_foreground)
                .child(text)
        };
        let mut rows = Vec::new();
        match &self.lfs_locks {
            LfsLocks::Unused => {}
            LfsLocks::Loading => rows.push(note("Reading locked files…".to_owned())),
            LfsLocks::Failed(error) => {
                rows.push(note(format!("Couldn't read locked files: {error}")));
            }
            LfsLocks::Ready(locks) if locks.is_empty() => rows.push(note(
                "No files are locked. In Files, a file's menu locks it so only you can push changes to it."
                    .to_owned(),
            )),
            LfsLocks::Ready(locks) => {
                for (index, lock) in locks.iter().enumerate() {
                    let caption = match (lock.owner.is_empty(), crate::releases_view::when(&lock.locked_at)) {
                        (true, when) => format!("Locked {when}"),
                        (false, when) => format!("Locked by {} {when}", lock.owner),
                    };
                    let (plain, forced) = (lock.clone(), lock.clone());
                    rows.push(SettingsSheet::row(
                        lock.path.clone(),
                        caption,
                        None,
                        div()
                            .flex()
                            .gap(px(6.))
                            .child(
                                Button::new(("repo-settings.lfs.force-unlock", index))
                                    .label("Force")
                                    .variant(ButtonVariant::Ghost)
                                    .on_click(cx.listener(move |sheet, _, _, cx| {
                                        sheet.unlock(forced.clone(), true, cx);
                                    })),
                            )
                            .child(
                                Button::new(("repo-settings.lfs.unlock", index))
                                    .label("Unlock")
                                    .variant(ButtonVariant::Outline)
                                    .on_click(cx.listener(move |sheet, _, _, cx| {
                                        sheet.unlock(plain.clone(), false, cx);
                                    })),
                            ),
                        theme,
                    ));
                }
            }
        }
        rows
    }

    fn signing_caption(&self) -> String {
        match self.signing {
            SigningChoice::Inherit if self.settings.inherits_signing() => {
                let how = match self.settings.format.inherited.as_deref() {
                    Some("ssh") => "an SSH key",
                    Some("x509") => "an X.509 certificate",
                    _ => "GPG",
                };
                format!("Your global config signs commits with {how}.")
            }
            SigningChoice::Inherit => "Your global config doesn't sign commits.".to_owned(),
            SigningChoice::Off => "Commits and tags here aren't signed.".to_owned(),
            SigningChoice::OpenPgp => {
                "Commits and annotated tags here are signed with GPG.".to_owned()
            }
            SigningChoice::Ssh => {
                "Commits and annotated tags here are signed with an SSH key.".to_owned()
            }
        }
    }
}

/// A segmented control over `options` that calls `pick` with the choice.
fn choice<T: Copy + PartialEq + 'static>(
    id: &'static str,
    label: &'static str,
    current: T,
    options: &[(T, &'static str)],
    pick: fn(&mut RepoSettingsSheet, T, &mut Context<RepoSettingsSheet>),
    cx: &mut Context<RepoSettingsSheet>,
) -> ToggleGroup {
    let selected = options
        .iter()
        .position(|(value, _)| *value == current)
        .map(|i| SharedString::from(i.to_string()));
    let values: Vec<T> = options.iter().map(|(value, _)| *value).collect();
    let mut group = ToggleGroup::new(id)
        .aria_label(label)
        .segmented(true)
        .value(selected);
    for (i, (_, text)) in options.iter().enumerate() {
        group = group.item(
            ToggleGroupItem::new(SharedString::from(format!("{id}.{i}")), i.to_string())
                .aria_label(*text)
                .child(*text),
        );
    }
    let this = cx.entity().downgrade();
    group.on_change(move |next, _, cx| {
        let Some(value) = next
            .first()
            .and_then(|i| i.parse::<usize>().ok())
            .and_then(|i| values.get(i).copied())
        else {
            return;
        };
        let _ = this.update(cx, |sheet, cx| pick(sheet, value, cx));
    })
}

impl Render for RepoSettingsSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        if self.loading {
            return div()
                .flex()
                .flex_col()
                .gap(px(16.))
                .child(dialog_title("repo-settings.title", cx).child("Repository Settings"))
                .child(
                    // As tall as the sections, so the sheet doesn't jump
                    // when they arrive a few frames later.
                    div()
                        .h(px(520.))
                        .text_sm()
                        .text_color(c.muted_foreground)
                        .child("Reading this repository's settings…"),
                )
                .child(self.footer(&theme, cx))
                .into_any_element();
        }
        let signing = choice(
            "repo-settings.signing",
            "Sign commits",
            self.signing,
            &[
                (SigningChoice::Inherit, "Global"),
                (SigningChoice::Off, "Off"),
                (SigningChoice::OpenPgp, "GPG"),
                (SigningChoice::Ssh, "SSH"),
            ],
            RepoSettingsSheet::set_signing,
            cx,
        );
        let prune = choice(
            "repo-settings.prune",
            "Prune on fetch",
            self.prune,
            &[(None, "Global"), (Some(true), "On"), (Some(false), "Off")],
            RepoSettingsSheet::set_prune,
            cx,
        );
        let prune_caption = match self.prune.or_else(|| {
            self.settings
                .prune
                .inherited
                .as_deref()
                .map(|v| v.eq_ignore_ascii_case("true"))
        }) {
            Some(true) => "Fetching removes remote branches deleted on the server.",
            _ => "Remote branches deleted on the server stay until you remove them.",
        };
        let rerere = choice(
            "repo-settings.rerere",
            "Remember conflict resolutions",
            self.rerere,
            &[(None, "Global"), (Some(true), "On"), (Some(false), "Off")],
            RepoSettingsSheet::set_rerere,
            cx,
        );
        let rerere_caption = match self.rerere.or_else(|| {
            self.settings
                .rerere
                .inherited
                .as_deref()
                .map(|v| v.eq_ignore_ascii_case("true"))
        }) {
            Some(true) => {
                "A conflict you've resolved before is resolved the same way when it comes back, such as after a rebase."
            }
            _ => "Each conflict is resolved by hand, even one you've resolved before.",
        };
        let show_base = choice(
            "repo-settings.show-base",
            "Show the original in conflicts",
            self.show_base,
            &[(None, "Global"), (Some(true), "On"), (Some(false), "Off")],
            RepoSettingsSheet::set_show_base,
            cx,
        );
        let show_base_caption = if self
            .show_base
            .unwrap_or_else(|| self.settings.effectively_shows_base())
        {
            "Conflicts also show the lines as they were before either side changed them, so you can see what each side did."
        } else {
            "Conflicts show only the two sides' lines."
        };
        let update_refs = choice(
            "repo-settings.update-refs",
            "Move stacked branches",
            self.update_refs,
            &[(None, "Global"), (Some(true), "On"), (Some(false), "Off")],
            RepoSettingsSheet::set_update_refs,
            cx,
        );
        let update_refs_caption = match self.update_refs.or_else(|| {
            self.settings
                .update_refs
                .inherited
                .as_deref()
                .map(|v| v.eq_ignore_ascii_case("true"))
        }) {
            Some(true) => {
                "Rebasing a branch also moves the branches stacked inside it, so a stack of pull requests stays in order."
            }
            _ => "Rebasing a branch leaves branches stacked inside it on the old commits.",
        };
        let fsmonitor = choice(
            "repo-settings.fsmonitor",
            "Watch for file changes",
            self.fsmonitor,
            &[(None, "Global"), (Some(true), "On"), (Some(false), "Off")],
            RepoSettingsSheet::set_fsmonitor,
            cx,
        );
        let fsmonitor_caption = match self.fsmonitor.or_else(|| {
            self.settings
                .fsmonitor
                .inherited
                .as_deref()
                .map(|v| v.eq_ignore_ascii_case("true"))
        }) {
            Some(true) => {
                "Git watches the working tree, so refreshing looks only at files that changed."
            }
            _ => "Each refresh looks at every file. Turn on for big repositories.",
        };
        let maintained = self.settings.maintained;
        let maintenance = Switch::new("repo-settings.maintenance")
            .aria_label("Background maintenance")
            .checked(maintained)
            .on_change(cx.listener(|this, on: &bool, _, cx| this.set_maintained(*on, cx)));
        let maintenance_caption = if maintained {
            "Git fetches, packs and indexes this repository on a schedule, so it stays fast."
        } else {
            "Git tidies this repository only when it decides to, during other commands."
        };
        let signs = match self.signing {
            SigningChoice::Inherit => self.settings.inherits_signing(),
            SigningChoice::Off => false,
            SigningChoice::OpenPgp | SigningChoice::Ssh => true,
        };
        let mut signing_rows = vec![SettingsSheet::row(
            "Sign commits",
            self.signing_caption(),
            None,
            signing,
            &theme,
        )];
        if signs {
            signing_rows.push(SettingsSheet::field_row(
                "Signing key",
                if self.signing == SigningChoice::Ssh
                    || (self.signing == SigningChoice::Inherit
                        && self.settings.format.effective() == Some("ssh"))
                {
                    "A public key file, such as ~/.ssh/id_ed25519.pub, or the key itself."
                } else {
                    "A GPG key ID. Leave empty to use the key for your email."
                },
                None,
                Input::new(&self.key).aria_label("Signing key"),
                &theme,
            ));
        }
        let lfs_rows = self.lfs_rows(&theme, cx);
        let lock_rows = self.lock_rows(&theme, cx);
        let sparse_rows = self.sparse_rows(&theme, cx);
        let hooks_dir = self.settings.hooks_dir.display().to_string();
        let hook_rows: Vec<gpui_kit::Div> = if self.settings.hooks.is_empty() {
            vec![
                div()
                    .px(px(14.))
                    .py(px(10.))
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(format!(
                        "No hooks. Git runs scripts in {hooks_dir} before and after commits, pushes and more."
                    )),
            ]
        } else {
            self.settings
                .hooks
                .iter()
                .map(|hook| {
                    let name = hook.name.clone();
                    let shared = self.settings.hooks_shared;
                    let caption = match (hook.enabled, shared) {
                        (true, false) => "Runs",
                        (false, false) => "Off: not executable, so Git skips it",
                        (true, true) => {
                            "Runs. Kept outside this repository's Git folder, so change it there"
                        }
                        (false, true) => {
                            "Off. Kept outside this repository's Git folder, so change it there"
                        }
                    };
                    SettingsSheet::row(
                        hook.name.clone(),
                        caption,
                        None,
                        Switch::new(SharedString::from(format!("repo-settings.hook.{name}")))
                            .checked(hook.enabled)
                            .disabled(shared)
                            .aria_label(format!("Run the {name} hook"))
                            .on_change(cx.listener(move |sheet, checked: &bool, _, cx| {
                                sheet.set_hook(name.clone(), *checked, cx);
                            })),
                        &theme,
                    )
                })
                .collect()
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(dialog_title("repo-settings.title", cx).child("Repository Settings"))
            .child(
                // The sections scroll; the title and buttons stay put.
                div()
                    .id("repo-settings.body")
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .max_h(px(520.))
                    .overflow_y_scroll()
            .child(SettingsSheet::section(
                "Identity",
                LucideIcon::UserRound,
                vec![
                    SettingsSheet::field_row(
                        "Name",
                        "Commits in this repository use it. Leave empty to use your global name.",
                        None,
                        Input::new(&self.name).aria_label("Name"),
                        &theme,
                    ),
                    SettingsSheet::field_row(
                        "Email",
                        "Use a work email here and keep your personal one everywhere else.",
                        None,
                        Input::new(&self.email).aria_label("Email"),
                        &theme,
                    ),
                ],
                &theme,
            ))
            .child(SettingsSheet::section(
                "Signing",
                LucideIcon::ShieldCheck,
                signing_rows,
                &theme,
            ))
            .child(SettingsSheet::section(
                "Fetching",
                LucideIcon::RefreshCw,
                vec![SettingsSheet::row(
                    "Prune deleted branches",
                    prune_caption,
                    None,
                    prune,
                    &theme,
                )],
                &theme,
            ))
            .child(SettingsSheet::section(
                "Merging",
                LucideIcon::GitMerge,
                vec![
                    SettingsSheet::row(
                        "Show the original in conflicts",
                        show_base_caption,
                        None,
                        show_base,
                        &theme,
                    ),
                    SettingsSheet::row(
                        "Remember conflict resolutions",
                        rerere_caption,
                        None,
                        rerere,
                        &theme,
                    ),
                ]
                .into_iter()
                .chain((self.remembered > 0).then(|| {
                    SettingsSheet::row(
                        "Remembered resolutions",
                        format!(
                            "Git remembers how {} resolved, and resolves {} the same way if {} back. Forget {} resolved wrongly; this can't be undone.",
                            if self.remembered == 1 {
                                "1 conflict was".to_owned()
                            } else {
                                format!("{} conflicts were", self.remembered)
                            },
                            if self.remembered == 1 { "it" } else { "them" },
                            if self.remembered == 1 { "it comes" } else { "they come" },
                            if self.remembered == 1 {
                                "it if it was"
                            } else {
                                "them all if one was"
                            },
                        ),
                        None,
                        Button::new("repo-settings.forget-resolutions")
                            .variant(if self.confirm_forget {
                                ButtonVariant::Destructive
                            } else {
                                ButtonVariant::Outline
                            })
                            .size(ButtonSize::Sm)
                            .label(if self.confirm_forget {
                                format!("Forget {}?", self.remembered)
                            } else {
                                "Forget All".to_owned()
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.forget_remembered(cx))),
                        &theme,
                    )
                }))
                .chain([
                    SettingsSheet::row(
                        "Move stacked branches",
                        update_refs_caption,
                        None,
                        update_refs,
                        &theme,
                    ),
                ])
                .collect(),
                &theme,
            ))
            .child(SettingsSheet::section(
                "Performance",
                LucideIcon::Gauge,
                vec![
                    SettingsSheet::row(
                        "Watch for file changes",
                        fsmonitor_caption,
                        None,
                        fsmonitor,
                        &theme,
                    ),
                    SettingsSheet::row(
                        "Background maintenance",
                        maintenance_caption,
                        None,
                        maintenance,
                        &theme,
                    ),
                ],
                &theme,
            ))
            .child(SettingsSheet::section(
                "Git LFS",
                LucideIcon::HardDrive,
                lfs_rows,
                &theme,
            ))
            .when(!lock_rows.is_empty(), |sheet| {
                sheet.child(SettingsSheet::section(
                    "Locked Files",
                    LucideIcon::Lock,
                    lock_rows,
                    &theme,
                ))
            })
            .child(SettingsSheet::section(
                "Sparse Checkout",
                LucideIcon::FolderTree,
                sparse_rows,
                &theme,
            ))
            .child(SettingsSheet::section(
                "Hooks",
                LucideIcon::Webhook,
                hook_rows,
                &theme,
            )))
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .child(self.footer(&theme, cx))
            .into_any_element()
    }
}

impl RepoSettingsSheet {
    fn footer(&self, theme: &UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        dialog_footer(cx)
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child("Saved to this repository's .git/config."),
            )
            .child(
                Button::new("repo-settings.all")
                    .label("All Git Settings…")
                    .variant(ButtonVariant::Ghost)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(RepoSettingsEvent::ShowAll))),
            )
            .child(
                Button::new("repo-settings.cancel")
                    .label("Cancel")
                    .variant(ButtonVariant::Outline)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(RepoSettingsEvent::Dismissed))),
            )
            .child(
                Button::new("repo-settings.save")
                    .label("Save")
                    .disabled(self.loading)
                    .on_click(cx.listener(|sheet, _, _, cx| sheet.save(cx))),
            )
    }
}

/// Whether `path` is inside `folder` (not the folder itself).
fn is_inside(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// The folders `path` is inside, outermost first: `a/b/c` gives `a`, `a/b`.
fn ancestors(path: &str) -> Vec<String> {
    path.match_indices('/')
        .map(|(at, _)| path[..at].to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use bonsai_git::{Git, Repository};
    use gpui_kit::TestAppContext;

    use super::*;

    #[gpui_kit::test]
    fn saves_identity_and_signing_and_turns_hooks_off(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None)
            .unwrap()
            .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
            .with_env("GIT_CONFIG_NOSYSTEM", "1");
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        let hook = dir.path().join(".git/hooks/pre-commit");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        repository
            .set_local_config("user.name", Some("Grace Hopper"))
            .unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository.clone(), false, cx));
        let dismissed = std::rc::Rc::new(std::cell::Cell::new(false));
        let (sheet, cx) = cx.add_window_view(|window, cx| {
            // The sheet opens before Git has been read, and can't save empty
            // fields over the repository's settings meanwhile.
            let mut sheet = RepoSettingsSheet::new(model.clone(), window, cx);
            let flag = dismissed.clone();
            cx.subscribe_self(move |_, event: &RepoSettingsEvent, _| {
                if matches!(event, RepoSettingsEvent::Dismissed) {
                    flag.set(true);
                }
            })
            .detach();
            assert!(sheet.is_loading());
            sheet.save(cx);
            sheet
        });
        cx.run_until_parked();
        assert!(!dismissed.get(), "a save while loading does nothing");
        assert_eq!(
            repository.repo_settings().unwrap().name.local.as_deref(),
            Some("Grace Hopper")
        );
        sheet.read_with(cx, |sheet, _| {
            assert!(!sheet.is_loading());
            assert_eq!(sheet.settings().hooks.len(), 1);
            assert!(sheet.settings().hooks[0].enabled);
        });

        let name = sheet.read_with(cx, |sheet, _| sheet.name.clone());
        name.update_in(cx, |input, window, cx| {
            input.set_value("Ada Lovelace", window, cx);
        });
        sheet.update(cx, |sheet, cx| {
            sheet.set_signing(SigningChoice::Ssh, cx);
            sheet.set_prune(Some(true), cx);
            sheet.set_rerere(Some(true), cx);
            sheet.set_update_refs(Some(true), cx);
            sheet.set_fsmonitor(Some(true), cx);
            sheet.set_show_base(Some(true), cx);
            sheet.set_hook("pre-commit".into(), false, cx);
            sheet.save(cx);
        });
        cx.run_until_parked();

        let settings = repository.repo_settings().unwrap();
        assert_eq!(settings.name.local.as_deref(), Some("Ada Lovelace"));
        assert_eq!(settings.email.local, None);
        assert_eq!(settings.signing(), SigningChoice::Ssh);
        assert_eq!(settings.prune.local.as_deref(), Some("true"));
        assert_eq!(settings.rerere.local.as_deref(), Some("true"));
        assert_eq!(settings.update_refs.local.as_deref(), Some("true"));
        assert_eq!(settings.fsmonitor.local.as_deref(), Some("true"));
        assert_eq!(settings.shows_base(), Some(true));
        assert!(!settings.hooks[0].enabled);
    }

    #[gpui_kit::test]
    fn checks_out_only_chosen_folders_and_everything_again(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None)
            .unwrap()
            .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
            .with_env("GIT_CONFIG_NOSYSTEM", "1");
        let root = dir.path();
        let repository = Repository::init(&git, root, Some("main")).unwrap();
        for path in ["README.md", "app/main.rs", "docs/guide.md"] {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, "x\n").unwrap();
        }
        let run = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
                .args(args)
                .current_dir(root)
                .status()
                .unwrap();
            assert!(status.success());
        };
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "Start"]);
        let model = cx.new(|cx| RepositoryModel::new(repository.clone(), false, cx));
        let (sheet, cx) =
            cx.add_window_view(|window, cx| RepoSettingsSheet::new(model.clone(), window, cx));
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| {
            assert!(!sheet.sparse().enabled);
            assert_eq!(sheet.sparse_chosen(), ["app", "docs"]);
            assert!(!sheet.sparse_changed(), "nothing to apply yet");
        });
        sheet.update(cx, |sheet, cx| {
            sheet.choose_sparse_folder("docs", false, cx);
            assert!(sheet.sparse_changed());
            sheet.apply_sparse(cx);
        });
        cx.run_until_parked();
        assert_eq!(repository.sparse_checkout().unwrap().folders, ["app"]);
        assert!(!root.join("docs/guide.md").exists());
        assert!(root.join("app/main.rs").exists());

        sheet.update(cx, RepoSettingsSheet::check_out_everything);
        cx.run_until_parked();
        assert!(!repository.sparse_checkout().unwrap().enabled);
        assert!(root.join("docs/guide.md").exists());
    }

    #[gpui_kit::test]
    fn leaves_out_a_folder_inside_a_chosen_one(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None)
            .unwrap()
            .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
            .with_env("GIT_CONFIG_NOSYSTEM", "1");
        let root = dir.path();
        let repository = Repository::init(&git, root, Some("main")).unwrap();
        for path in [
            "README.md",
            "app/main.rs",
            "libs/core/lib.rs",
            "libs/net/lib.rs",
            "libs/net/tls/lib.rs",
            "libs/ui/lib.rs",
        ] {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, "x\n").unwrap();
        }
        for args in [&["add", "."][..], &["commit", "-q", "-m", "Start"]] {
            let status = std::process::Command::new("git")
                .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
                .args(args)
                .current_dir(root)
                .status()
                .unwrap();
            assert!(status.success());
        }
        let model = cx.new(|cx| RepositoryModel::new(repository.clone(), false, cx));
        let (sheet, cx) =
            cx.add_window_view(|window, cx| RepoSettingsSheet::new(model.clone(), window, cx));
        cx.run_until_parked();
        sheet.update(cx, |sheet, cx| sheet.toggle_sparse_folder("libs", cx));
        cx.run_until_parked();
        sheet.update(cx, |sheet, cx| sheet.toggle_sparse_folder("libs/net", cx));
        cx.run_until_parked();
        sheet.update(cx, |sheet, cx| {
            sheet.choose_sparse_folder("libs/net/tls", false, cx);
            assert_eq!(sheet.sparse_chosen(), ["app", "libs/core", "libs/ui"]);
            assert!(sheet.sparse_partly("libs"));
            // Cone mode can't keep a folder's own files without one of its
            // folders, and tls was the only one.
            assert!(!sheet.sparse_checked("libs/net"));
            assert!(!sheet.sparse_partly("libs/net"));
            assert!(!sheet.sparse_checked("libs/net/tls"));
            sheet.choose_sparse_folder("libs/net/tls", true, cx);
            assert_eq!(
                sheet.sparse_chosen(),
                ["app", "libs"],
                "back to the whole folder"
            );
            assert!(!sheet.sparse_changed());
            sheet.choose_sparse_folder("libs/net", false, cx);
            sheet.choose_sparse_index(true, cx);
            sheet.apply_sparse(cx);
        });
        cx.run_until_parked();
        let sparse = repository.sparse_checkout().unwrap();
        assert_eq!(sparse.folders, ["app", "libs/core", "libs/ui"]);
        assert!(sparse.sparse_index);
        assert!(!root.join("libs/net/lib.rs").exists());
        assert!(root.join("libs/ui/lib.rs").exists());

        // Opened again, the way to the chosen folders is open.
        let (again, cx) =
            cx.add_window_view(|window, cx| RepoSettingsSheet::new(model.clone(), window, cx));
        cx.run_until_parked();
        again.read_with(cx, |sheet, _| {
            assert!(sheet.sparse_open.contains("libs"));
            assert!(sheet.sparse_partly("libs"));
            assert!(sheet.sparse_index_chosen);
            assert!(!sheet.sparse_changed());
        });
        again.update(cx, |sheet, cx| {
            // Partly checked out shows on; off leaves all of it out.
            sheet.choose_sparse_folder("libs", false, cx);
            assert_eq!(sheet.sparse_chosen(), ["app"]);
            sheet.apply_sparse(cx);
            assert!(
                sheet.sparse_pending.is_some(),
                "no more changes until Git is done"
            );
        });
        cx.run_until_parked();
        again.read_with(cx, |sheet, _| {
            assert!(sheet.sparse_pending.is_none());
            assert_eq!(sheet.sparse().folders, ["app"]);
        });

        // A chosen folder another branch has: listed, with the way to it.
        let status = std::process::Command::new("git")
            .args(["sparse-checkout", "add", "gone/deep"])
            .current_dir(root)
            .status()
            .unwrap();
        assert!(status.success());
        let (third, cx) =
            cx.add_window_view(|window, cx| RepoSettingsSheet::new(model.clone(), window, cx));
        cx.run_until_parked();
        third.read_with(cx, |sheet, _| {
            assert!(sheet.sparse_choices.contains(&"gone".to_owned()));
            assert_eq!(sheet.sparse_children["gone"], ["gone/deep"]);
            assert!(sheet.sparse_partly("gone"));
            assert!(sheet.sparse_open.contains("gone"));
        });
    }

    #[gpui_kit::test]
    fn reads_lfs_locks_only_when_files_are_stored_with_lfs(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None)
            .unwrap()
            .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
            .with_env("GIT_CONFIG_NOSYSTEM", "1");
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        if repository.lfs_version().is_none() {
            eprintln!("Git LFS isn't installed; skipping");
            return;
        }
        let model = cx.new(|cx| RepositoryModel::new(repository.clone(), false, cx));
        let (sheet, cx) =
            cx.add_window_view(|window, cx| RepoSettingsSheet::new(model.clone(), window, cx));
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(sheet.lfs_locks(), &LfsLocks::Unused);
        });

        repository.lfs_track("*.psd").unwrap();
        // Nothing listens on port 9, so reading the locks fails quickly.
        repository
            .set_local_config("lfs.url", Some("http://127.0.0.1:9/"))
            .unwrap();
        let (sheet, cx) =
            cx.add_window_view(|window, cx| RepoSettingsSheet::new(model.clone(), window, cx));
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| {
            assert!(
                matches!(sheet.lfs_locks(), LfsLocks::Failed(_)),
                "{:?}",
                sheet.lfs_locks()
            );
        });
    }
}
