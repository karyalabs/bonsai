//! Git Settings: every setting Git reads in this repository, grouped by
//! the file it's written in, with edits made in that same file.

use bonsai_git::{ConfigEntry, ConfigScope, NewSettingScope, Repository};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    repository::RepositoryModel,
    settings_sheet::SettingsSheet,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        theme::UiTheme,
        toggle_group::{ToggleGroup, ToggleGroupItem},
    },
};

pub enum GitSettingsEvent {
    Dismissed,
}

/// Which settings the list shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeFilter {
    All,
    Repository,
    Account,
    System,
}

impl ScopeFilter {
    fn shows(self, scope: ConfigScope) -> bool {
        match self {
            Self::All => true,
            Self::Repository => matches!(scope, ConfigScope::Local | ConfigScope::Worktree),
            Self::Account => scope == ConfigScope::Global,
            Self::System => scope == ConfigScope::System,
        }
    }
}

fn scope_name(scope: ConfigScope) -> &'static str {
    match scope {
        ConfigScope::System => "Everyone on this Mac",
        ConfigScope::Global => "Your account",
        ConfigScope::Local => "This repository",
        ConfigScope::Worktree => "This worktree",
        ConfigScope::Command => "Set by Bonsai's environment",
        ConfigScope::Other => "Elsewhere",
    }
}

/// What a change does, so only its own state is cleared when it's done.
#[derive(Clone, Copy)]
enum Action {
    Edit,
    Remove,
    Add,
}

pub struct GitSettingsSheet {
    model: Entity<RepositoryModel>,
    entries: Vec<ConfigEntry>,
    loading: bool,
    error: Option<SharedString>,
    search: Entity<InputState>,
    filter: ScopeFilter,
    /// The line being changed (kept by content: the list is read again
    /// after every change), and its new value.
    editing: Option<ConfigEntry>,
    edit_value: Entity<InputState>,
    /// The line whose Remove was pressed once.
    confirm_remove: Option<ConfigEntry>,
    /// A change is being written; actions wait for it.
    busy: bool,
    /// Counts reads, so an older one landing late is dropped.
    generation: u64,
    new_key: Entity<InputState>,
    new_value: Entity<InputState>,
    new_scope: NewSettingScope,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<GitSettingsEvent> for GitSettingsSheet {}

impl GitSettingsSheet {
    pub fn new(
        model: Entity<RepositoryModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings"));
        let edit_value = cx.new(|cx| InputState::new(window, cx));
        let new_key = cx.new(|cx| InputState::new(window, cx).placeholder("section.name"));
        let new_value = cx.new(|cx| InputState::new(window, cx).placeholder("Value"));
        let subscriptions = vec![
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &edit_value,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.save_edit(window, cx);
                    }
                },
            ),
            cx.subscribe(&new_key, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &new_value,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.add(window, cx);
                    }
                },
            ),
        ];
        let mut sheet = Self {
            model,
            entries: Vec::new(),
            loading: true,
            error: None,
            search,
            filter: ScopeFilter::All,
            editing: None,
            edit_value,
            confirm_remove: None,
            busy: false,
            generation: 0,
            new_key,
            new_value,
            new_scope: NewSettingScope::Local,
            _subscriptions: subscriptions,
        };
        sheet.reload(cx);
        sheet
    }

    fn repository(&self, cx: &gpui_kit::App) -> Repository {
        self.model.read(cx).repository().clone()
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let repository = self.repository(cx);
        let read = cx.background_spawn(async move { repository.config_entries() });
        cx.spawn(async move |this, cx| {
            let entries = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                match entries {
                    Ok(entries) => {
                        this.entries = entries;
                        // Follow the line being edited or removed into the
                        // new list; one that's gone can't be.
                        this.editing = this.editing.take().and_then(|e| this.find(&e));
                        this.confirm_remove =
                            this.confirm_remove.take().and_then(|e| this.find(&e));
                    }
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The line in the list that `entry` stands for.
    fn find(&self, entry: &ConfigEntry) -> Option<ConfigEntry> {
        self.entries
            .iter()
            .find(|e| e.file == entry.file && e.key == entry.key && e.value == entry.value)
            .cloned()
    }

    /// Runs `change` on the repository, then reads the settings again.
    fn change(
        &mut self,
        action: Action,
        change: impl FnOnce(&Repository) -> bonsai_git::Result<()> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        let repository = self.repository(cx);
        let task = cx.background_spawn(async move { change(&repository) });
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => match action {
                        Action::Edit => this.editing = None,
                        Action::Remove => this.confirm_remove = None,
                        Action::Add => {
                            for input in [&this.new_key, &this.new_value] {
                                input.update(cx, |input, cx| input.set_value("", window, cx));
                            }
                        }
                    },
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                this.reload(cx);
                // Settings such as the identity show elsewhere too.
                this.model.update(cx, RepositoryModel::refresh);
                cx.notify();
            });
        })
        .detach();
    }

    #[must_use]
    pub fn entries(&self) -> &[ConfigEntry] {
        &self.entries
    }

    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn set_filter(&mut self, filter: ScopeFilter, cx: &mut Context<Self>) {
        self.filter = filter;
        cx.notify();
    }

    /// The entries shown, by index, after the scope filter and search.
    fn shown(&self, cx: &gpui_kit::App) -> Vec<usize> {
        let query = self.search.read(cx).value().trim().to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| self.filter.shows(entry.scope))
            .filter(|(_, entry)| {
                query.is_empty()
                    || entry.shown_key().to_lowercase().contains(&query)
                    || entry.shown_value().to_lowercase().contains(&query)
            })
            .map(|(index, _)| index)
            .collect()
    }

    pub fn start_edit(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get(index).cloned() else {
            return;
        };
        let value = entry.value.clone().unwrap_or_else(|| "true".to_owned());
        self.edit_value.update(cx, |input, cx| {
            input.set_value(value, window, cx);
            input.focus(window, cx);
        });
        self.editing = Some(entry);
        self.confirm_remove = None;
        self.error = None;
        cx.notify();
    }

    pub fn save_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.editing.clone() else {
            return;
        };
        let value = self.edit_value.read(cx).value().to_string();
        self.change(
            Action::Edit,
            move |repository| repository.change_config_entry(&entry, &value),
            window,
            cx,
        );
    }

    pub fn remove(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get(index).cloned() else {
            return;
        };
        if self.confirm_remove.as_ref() != Some(&entry) {
            self.confirm_remove = Some(entry);
            self.editing = None;
            cx.notify();
            return;
        }
        self.change(
            Action::Remove,
            move |repository| repository.remove_config_entry(&entry),
            window,
            cx,
        );
    }

    pub fn set_new_scope(&mut self, scope: NewSettingScope, cx: &mut Context<Self>) {
        self.new_scope = scope;
        cx.notify();
    }

    pub fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.new_key.read(cx).value().trim().to_string();
        if key.is_empty() {
            return;
        }
        let value = self.new_value.read(cx).value().to_string();
        let scope = self.new_scope;
        self.change(
            Action::Add,
            move |repository| repository.add_config_entry(scope, &key, &value),
            window,
            cx,
        );
    }

    /// Whether the key being added would run a program.
    fn new_runs_program(&self, cx: &gpui_kit::App) -> bool {
        let key = self.new_key.read(cx).value().trim().to_lowercase();
        ConfigEntry {
            scope: ConfigScope::Local,
            file: None,
            key,
            value: Some(self.new_value.read(cx).value().to_string()),
            set_again: false,
        }
        .runs_program()
    }

    fn entry_row(&self, index: usize, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::Div {
        let c = &theme.colors;
        let entry = &self.entries[index];
        let editable = entry.editable(&self.entries);
        let mut notes: Vec<(LucideIcon, &'static str, gpui_kit::Rgba)> = Vec::new();
        if entry.runs_program() {
            notes.push((LucideIcon::SquareTerminal, "Runs a program", c.warning));
        }
        if entry.includes_file() {
            notes.push((
                LucideIcon::FileInput,
                "Reads more settings from this file",
                c.muted_foreground,
            ));
        }
        if entry.set_again {
            notes.push((
                LucideIcon::Layers,
                "Set again below: Git uses the last value unless this is a list",
                c.muted_foreground,
            ));
        }
        let editing = self.editing.as_ref() == Some(entry);
        let row = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .px(px(14.))
            .py(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_sm()
                                    .font_family(theme.fonts.mono.clone())
                                    .truncate()
                                    .child(entry.shown_key()),
                            )
                            .when(!editing, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .font_family(theme.fonts.mono.clone())
                                        .text_color(c.muted_foreground)
                                        .truncate()
                                        .child(entry.shown_value()),
                                )
                            }),
                    )
                    .when(editable && !editing, |this| {
                        let confirming = self.confirm_remove.as_ref() == Some(entry);
                        this.child(
                            Button::new(("git-settings.edit", index))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Edit")
                                .disabled(self.busy)
                                .on_click(cx.listener(move |sheet, _, window, cx| {
                                    sheet.start_edit(index, window, cx);
                                })),
                        )
                        .child(
                            Button::new(("git-settings.remove", index))
                                .variant(if confirming {
                                    ButtonVariant::Destructive
                                } else {
                                    ButtonVariant::Ghost
                                })
                                .size(ButtonSize::Sm)
                                .label(if confirming { "Remove Line" } else { "Remove" })
                                .disabled(self.busy)
                                .on_click(cx.listener(move |sheet, _, window, cx| {
                                    sheet.remove(index, window, cx);
                                })),
                        )
                    }),
            )
            .when(editing, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.edit_value).aria_label("Value")),
                        )
                        .child(
                            Button::new("git-settings.edit.cancel")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Cancel")
                                .on_click(cx.listener(|sheet, _, _, cx| {
                                    sheet.editing = None;
                                    sheet.error = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("git-settings.edit.save")
                                .size(ButtonSize::Sm)
                                .label("Save")
                                .disabled(self.busy)
                                .on_click(
                                    cx.listener(|sheet, _, window, cx| sheet.save_edit(window, cx)),
                                ),
                        ),
                )
            });
        notes.into_iter().fold(row, |row, (icon, text, color)| {
            row.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_xs()
                    .text_color(color)
                    .child(lucide(icon).size(px(12.)).text_color(color))
                    .child(text),
            )
        })
    }

    /// The shown entries, one card per file in the order Git reads them.
    fn groups(&self, theme: &UiTheme, cx: &mut Context<Self>) -> Vec<gpui_kit::Div> {
        let c = &theme.colors;
        let shown = self.shown(cx);
        let mut groups: Vec<(ConfigScope, Option<std::path::PathBuf>, Vec<usize>)> = Vec::new();
        for index in shown {
            let entry = &self.entries[index];
            match groups.last_mut() {
                Some((scope, file, list)) if *scope == entry.scope && *file == entry.file => {
                    list.push(index);
                }
                _ => groups.push((entry.scope, entry.file.clone(), vec![index])),
            }
        }
        groups
            .into_iter()
            .map(|(scope, file, list)| {
                let mut card = div()
                    .flex()
                    .flex_col()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(c.border);
                for (i, index) in list.into_iter().enumerate() {
                    card = card.child(
                        self.entry_row(index, theme, cx)
                            .when(i > 0, |row| row.border_t_1().border_color(c.border)),
                    );
                }
                let place = file.map_or_else(|| "Not in a file".to_owned(), |file| tilde(&file));
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child(
                                lucide(LucideIcon::FileCog)
                                    .size(px(12.))
                                    .text_color(c.muted_foreground),
                            )
                            .child(
                                div()
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .child(scope_name(scope)),
                            )
                            .child(div().min_w_0().truncate().child(place)),
                    )
                    .child(card)
            })
            .collect()
    }

    fn filter_group(&self, cx: &mut Context<Self>) -> ToggleGroup {
        let options = [
            (ScopeFilter::All, "All"),
            (ScopeFilter::Repository, "Repository"),
            (ScopeFilter::Account, "Your Account"),
            (ScopeFilter::System, "System"),
        ];
        segmented(
            "git-settings.filter",
            "Show",
            self.filter,
            &options,
            cx,
            Self::set_filter,
        )
    }

    fn add_section(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::Div {
        let scope = segmented(
            "git-settings.new-scope",
            "Add to",
            self.new_scope,
            &[
                (NewSettingScope::Local, "This Repository"),
                (NewSettingScope::Global, "Your Account"),
            ],
            cx,
            Self::set_new_scope,
        );
        let warning = self.new_runs_program(cx);
        let row = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .px(px(14.))
            .py(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .w(px(180.))
                            .child(Input::new(&self.new_key).aria_label("Setting")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.new_value).aria_label("Value")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(scope)
                    .child(div().flex_1())
                    .child(
                        Button::new("git-settings.add")
                            .size(ButtonSize::Sm)
                            .variant(ButtonVariant::Outline)
                            .label("Add Setting")
                            .disabled(self.busy || self.new_key.read(cx).value().trim().is_empty())
                            .on_click(cx.listener(|sheet, _, window, cx| sheet.add(window, cx))),
                    ),
            )
            .when(warning, |this| {
                this.child(
                    div().text_xs().text_color(theme.colors.warning).child(
                        "Git will run this value as a program. Add it only if you trust it.",
                    ),
                )
            });
        SettingsSheet::section("Add a setting", LucideIcon::Plus, vec![row], theme)
    }
}

/// Shows a path under the home folder as `~/…`.
fn tilde(path: &std::path::Path) -> String {
    if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from)
        && let Ok(rest) = path.strip_prefix(&home)
    {
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

/// A segmented control over `options`, calling `pick` with the chosen one.
fn segmented<T: Copy + PartialEq + 'static>(
    id: &'static str,
    label: &'static str,
    current: T,
    options: &[(T, &'static str)],
    cx: &mut Context<GitSettingsSheet>,
    pick: fn(&mut GitSettingsSheet, T, &mut Context<GitSettingsSheet>),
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

impl Render for GitSettingsSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let groups = if self.loading {
            Vec::new()
        } else {
            self.groups(&theme, cx)
        };
        let empty = !self.loading && groups.is_empty();
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(dialog_title("git-settings.title", cx).child("Git Settings"))
            .child(dialog_description("git-settings.description", cx).child(
                "Every setting Git uses in this repository, and the file it's written in. Git reads them top to bottom.",
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().child(Input::new(&self.search).aria_label("Search settings")))
                    .child(self.filter_group(cx)),
            )
            .child(
                div()
                    .id("git-settings.body")
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .h(px(440.))
                    .overflow_y_scroll()
                    .when(self.loading, |this| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(c.muted_foreground)
                                .child("Reading Git's settings…"),
                        )
                    })
                    .when(empty, |this| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(c.muted_foreground)
                                .child("No settings match."),
                        )
                    })
                    .children(groups),
            )
            .child(self.add_section(&theme, cx))
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .child(
                dialog_footer(cx)
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(c.muted_foreground)
                            .child("Changes are saved right away, in the file shown."),
                    )
                    .child(
                        Button::new("git-settings.done")
                            .label("Done")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(GitSettingsEvent::Dismissed))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use bonsai_git::Git;
    use gpui_kit::TestAppContext;

    use super::*;

    #[gpui_kit::test]
    fn lists_changes_removes_and_adds_settings(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None)
            .unwrap()
            .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
            .with_env("GIT_CONFIG_NOSYSTEM", "1");
        let repository = Repository::init(&git, dir.path(), Some("main")).unwrap();
        repository
            .set_local_config("user.name", Some("Grace Hopper"))
            .unwrap();
        repository
            .set_local_config("alias.up", Some("!git pull"))
            .unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository.clone(), false, cx));
        let (sheet, cx) =
            cx.add_window_view(|window, cx| GitSettingsSheet::new(model.clone(), window, cx));
        cx.run_until_parked();
        let index = sheet.read_with(cx, |sheet, _| {
            assert!(!sheet.is_loading());
            let alias = sheet
                .entries()
                .iter()
                .find(|e| e.key == "alias.up")
                .unwrap();
            assert!(alias.runs_program());
            sheet
                .entries()
                .iter()
                .position(|e| e.key == "user.name")
                .unwrap()
        });

        sheet.update_in(cx, |sheet, window, cx| sheet.start_edit(index, window, cx));
        let input = sheet.read_with(cx, |sheet, _| sheet.edit_value.clone());
        input.update_in(cx, |input, window, cx| input.set_value("Ada", window, cx));
        sheet.update_in(cx, GitSettingsSheet::save_edit);
        cx.run_until_parked();
        assert_eq!(
            repository.repo_settings().unwrap().name.local.as_deref(),
            Some("Ada")
        );

        let alias = sheet.read_with(cx, |sheet, _| {
            sheet
                .entries()
                .iter()
                .position(|e| e.key == "alias.up")
                .unwrap()
        });
        // The first press asks; the second removes.
        sheet.update_in(cx, |sheet, window, cx| sheet.remove(alias, window, cx));
        cx.run_until_parked();
        assert!(sheet.read_with(cx, |sheet, _| {
            sheet.entries().iter().any(|e| e.key == "alias.up")
        }));
        sheet.update_in(cx, |sheet, window, cx| sheet.remove(alias, window, cx));
        cx.run_until_parked();
        assert!(!sheet.read_with(cx, |sheet, _| {
            sheet.entries().iter().any(|e| e.key == "alias.up")
        }));

        let (key, value) = sheet.read_with(cx, |sheet, _| {
            (sheet.new_key.clone(), sheet.new_value.clone())
        });
        key.update_in(cx, |input, window, cx| {
            input.set_value("pull.rebase", window, cx);
        });
        value.update_in(cx, |input, window, cx| input.set_value("true", window, cx));
        sheet.update_in(cx, GitSettingsSheet::add);
        cx.run_until_parked();
        assert!(sheet.read_with(cx, |sheet, _| {
            sheet
                .entries()
                .iter()
                .any(|e| e.key == "pull.rebase" && e.value.as_deref() == Some("true"))
        }));
    }
}
