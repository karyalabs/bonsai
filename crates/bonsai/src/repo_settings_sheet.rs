//! Repository Settings: this repository's committer identity, commit
//! signing, fetch pruning, Git LFS, sparse checkout and hooks (CONTEXT.md:
//! Repository settings).

use bonsai_git::{LfsLock, RepoSettings, RepoSettingsEdit, SigningChoice, SparseCheckout};
use gpui_icons::LucideIcon;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    repository::RepositoryModel,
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
    /// The folders a sparse checkout can choose: the top-level ones, then
    /// any deeper ones already chosen.
    sparse_choices: Vec<String>,
    /// The folders picked to check out, applied with Apply.
    sparse_chosen: Vec<String>,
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
    sparse: SparseCheckout,
    sparse_choices: Vec<String>,
    remembered: usize,
}

impl Loaded {
    fn read(repository: &bonsai_git::Repository) -> Self {
        let sparse = repository.sparse_checkout().unwrap_or_default();
        let mut sparse_choices = repository.top_level_folders().unwrap_or_default();
        for folder in &sparse.folders {
            if !sparse_choices.contains(folder) {
                sparse_choices.push(folder.clone());
            }
        }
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
            sparse,
            sparse_choices,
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
            sparse_chosen: Vec::new(),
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
        self.sparse_chosen = if loaded.sparse.enabled {
            loaded.sparse.folders.clone()
        } else {
            loaded.sparse_choices.clone()
        };
        self.sparse = loaded.sparse;
        self.sparse_choices = loaded.sparse_choices;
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

    #[must_use]
    pub fn sparse(&self) -> &SparseCheckout {
        &self.sparse
    }

    #[must_use]
    pub fn sparse_chosen(&self) -> &[String] {
        &self.sparse_chosen
    }

    /// Picks a folder to check out, or leaves it out; Apply makes it so.
    pub fn choose_sparse_folder(&mut self, folder: &str, chosen: bool, cx: &mut Context<Self>) {
        self.sparse_chosen.retain(|f| f != folder);
        if chosen {
            self.sparse_chosen.push(folder.to_owned());
            // Keep the list's order.
            let order = &self.sparse_choices;
            self.sparse_chosen
                .sort_by_key(|f| order.iter().position(|o| o == f).unwrap_or(usize::MAX));
        }
        cx.notify();
    }

    /// Whether Apply would change the working tree.
    #[must_use]
    pub fn sparse_changed(&self) -> bool {
        if self.sparse.enabled {
            self.sparse_chosen != self.sparse.folders
        } else {
            self.sparse_chosen.len() != self.sparse_choices.len()
        }
    }

    /// Checks out only the chosen folders, right away.
    pub fn apply_sparse(&mut self, cx: &mut Context<Self>) {
        let folders = self.sparse_chosen.clone();
        self.sparse = SparseCheckout {
            enabled: true,
            folders: folders.clone(),
        };
        let name = match folders.len() {
            0 => "Check out only top-level files".to_owned(),
            1 => format!("Check out only {}", folders[0]),
            n => format!("Check out only {n} folders"),
        };
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.set_sparse_folders(&folders),
                cx,
            );
        });
        cx.notify();
    }

    /// Checks every folder out again, right away.
    pub fn check_out_everything(&mut self, cx: &mut Context<Self>) {
        self.sparse = SparseCheckout::default();
        self.sparse_chosen = self.sparse_choices.clone();
        self.model.update(cx, |model, cx| {
            model.run(
                "Check out every folder",
                bonsai_git::Repository::disable_sparse_checkout,
                cx,
            );
        });
        cx.notify();
    }

    fn sparse_rows(&self, theme: &UiTheme, cx: &mut Context<Self>) -> Vec<gpui_kit::Div> {
        let c = &theme.colors;
        let mut rows = vec![
            div()
                .px(px(14.))
                .py(px(10.))
                .text_xs()
                .text_color(c.muted_foreground)
                .child(if self.sparse.enabled {
                    "Only the folders turned on are in the working tree. Files at the top of the repository always are, and history keeps everything."
                } else {
                    "Every folder is checked out. In a large repository, turn off the folders you don't work in and Apply to leave them out of the working tree."
                }),
        ];
        for (index, folder) in self.sparse_choices.iter().enumerate() {
            let chosen = self.sparse_chosen.contains(folder);
            let name = folder.clone();
            rows.push(SettingsSheet::row(
                format!("{folder}/"),
                if chosen { "Checked out" } else { "Left out" },
                None,
                Switch::new(("repo-settings.sparse", index))
                    .checked(chosen)
                    .aria_label(format!("Check out {folder}"))
                    .on_change(cx.listener(move |sheet, checked: &bool, _, cx| {
                        sheet.choose_sparse_folder(&name, *checked, cx);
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
                            .on_click(
                                cx.listener(|sheet, _, _, cx| sheet.check_out_everything(cx)),
                            ),
                    )
                })
                .child(
                    Button::new("repo-settings.sparse.apply")
                        .label("Apply")
                        .variant(ButtonVariant::Outline)
                        .disabled(!changed)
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
                    let caption = if hook.enabled {
                        "Runs"
                    } else {
                        "Off: not executable, so Git skips it"
                    };
                    SettingsSheet::row(
                        hook.name.clone(),
                        caption,
                        None,
                        Switch::new(SharedString::from(format!("repo-settings.hook.{name}")))
                            .checked(hook.enabled)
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
