//! The Settings sheet. Every change applies and saves at once.

use std::path::PathBuf;

use bonsai_git::{EXTERNAL_TOOLS, ExternalTool, FolderIdentity, Git, folder_pattern};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::base::ScrollbarMode;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Pixels, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    custom_commands::{CommandTarget, CustomCommand},
    settings::{self, AppearanceSetting, PullSetting, Settings},
    ui::{
        button::{Button, ButtonSize, ButtonVariant, style_button},
        dialog::{dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState},
        menu::{Menu, MenuItem, MenuState},
        scroll_area::scroll_area_scrollbar_for,
        switch::Switch,
        theme::UiTheme,
        toggle_group::{ToggleGroup, ToggleGroupItem},
    },
};

/// The merge tool choice that leaves it to Git's own settings.
const GIT_MERGE_TOOL: &str = "Git's setting";

pub enum SettingsEvent {
    Dismissed,
}

pub struct SettingsSheet {
    git_path: Entity<InputState>,
    editor: Entity<InputState>,
    terminal: Entity<InputState>,
    merge_tool: Entity<MenuState>,
    /// The Git the path field finds, or why it finds none.
    detected: Result<SharedString, SharedString>,
    error: Option<SharedString>,
    /// Folder identities, and the Git, folder and home they are read with.
    identities: Identities,
    identity_name: Entity<InputState>,
    identity_email: Entity<InputState>,
    /// The form that adds a custom command.
    command_name: Entity<InputState>,
    command_text: Entity<InputState>,
    command_target: CommandTarget,
    /// The sections' scroll position, for their scrollbar.
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsSheet {}

fn detect(path: &str) -> Result<SharedString, SharedString> {
    let configured = (!path.is_empty()).then(|| std::path::Path::new(path));
    Git::locate(configured)
        .map(|git| found_caption(&git, configured.is_none()).into())
        .map_err(|error| error.to_string().into())
}

/// Names the Git the path field finds. An empty field means Git from PATH,
/// whose program is a bare `git` that reads badly as a path.
fn found_caption(git: &Git, from_path: bool) -> String {
    let source = if from_path {
        "your PATH".to_owned()
    } else {
        git.program().display().to_string()
    };
    format!(
        "Using Git {} from {source}. Tabs you open from now on use it.",
        git.version()
    )
}

impl SettingsSheet {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let current = settings::get(cx);
        let field = |value: Option<String>,
                     placeholder: &'static str,
                     window: &mut Window,
                     cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = InputState::new(window, cx).placeholder(placeholder);
                if let Some(value) = value {
                    input.set_value(value, window, cx);
                }
                input
            })
        };
        let git_path = field(
            current.git_path.as_ref().map(|p| p.display().to_string()),
            "git on PATH",
            window,
            cx,
        );
        let editor = field(
            current.editor,
            "System default (an app name, such as Zed)",
            window,
            cx,
        );
        let terminal = field(current.terminal, "Terminal", window, cx);
        let identity_name = field(None, "Name", window, cx);
        let identity_email = field(None, "Email", window, cx);
        let command_name = field(None, "Name", window, cx);
        let command_text = field(None, "Command, such as: open -a Fork .", window, cx);
        let subscriptions = vec![
            cx.subscribe(&git_path, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().trim().to_owned();
                    this.detected = detect(&value);
                    if this.detected.is_ok() {
                        this.save(cx, |s| {
                            s.git_path = Some(value.into())
                                .filter(|p: &std::path::PathBuf| !p.as_os_str().is_empty());
                        });
                    }
                    cx.notify();
                }
            }),
            cx.subscribe(&editor, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().trim().to_owned();
                    this.save(cx, |s| s.editor = Some(value).filter(|v| !v.is_empty()));
                }
            }),
            cx.subscribe(&terminal, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().trim().to_owned();
                    this.save(cx, |s| s.terminal = Some(value).filter(|v| !v.is_empty()));
                }
            }),
            cx.observe(&identity_name, |_, _, cx| cx.notify()),
            cx.observe(&identity_email, |_, _, cx| cx.notify()),
            cx.observe(&command_name, |_, _, cx| cx.notify()),
            cx.observe(&command_text, |_, _, cx| cx.notify()),
        ];
        let detected = detect(git_path.read(cx).value().trim());
        let merge_tool = cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(220.)));
        let mut sheet = Self {
            git_path,
            editor,
            terminal,
            merge_tool,
            detected,
            error: None,
            identities: Identities::new(
                Git::locate(current.git_path.as_deref()).ok(),
                crate::session::data_dir().join("identities"),
                std::env::var_os("HOME").map(PathBuf::from),
            ),
            identity_name,
            identity_email,
            command_name,
            command_text,
            command_target: CommandTarget::Repository,
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        sheet.rebuild_merge_tools(cx);
        sheet
    }

    /// The merge tool menu: Git's own setting, then each tool Bonsai knows.
    fn rebuild_merge_tools(&mut self, cx: &mut Context<Self>) {
        let current = settings::get(cx).merge_tool;
        let this = cx.entity().downgrade();
        let pick = move |id: Option<&'static str>| {
            let this = this.clone();
            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
                let _ = this.update(cx, |sheet, cx| {
                    sheet.save(cx, |s| s.merge_tool = id.map(str::to_owned));
                    sheet.rebuild_merge_tools(cx);
                });
            }
        };
        let mut items = vec![
            MenuItem::new("settings.merge-tool.git", GIT_MERGE_TOOL)
                .checked(current.is_none())
                .on_click(pick(None)),
            MenuItem::separator(),
        ];
        items.extend(EXTERNAL_TOOLS.iter().map(|tool| {
            MenuItem::new(
                SharedString::from(format!("settings.merge-tool.{}", tool.id)),
                tool.name,
            )
            .checked(current.as_deref() == Some(tool.id))
            .on_click(pick(Some(tool.id)))
        }));
        self.merge_tool
            .update(cx, |menu, cx| menu.set_items(items, cx));
    }

    pub fn save(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        self.error = settings::update(cx, change).err().map(SharedString::from);
        cx.notify();
    }

    /// Reads and writes folder identities with `git`, keeping their files
    /// in `dir` (tests point these at a temporary home).
    pub fn set_identities_git(
        &mut self,
        git: Git,
        dir: PathBuf,
        home: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.identities = Identities::new(Some(git), dir, home);
        cx.notify();
    }

    #[must_use]
    pub fn identities(&self) -> &[FolderIdentity] {
        &self.identities.list
    }

    /// Picks the folder a new identity is for.
    fn choose_identity_folder(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.identities.folder = paths.into_iter().next();
                cx.notify();
            });
        })
        .detach();
    }

    /// The folder a new identity is for.
    pub fn set_identity_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.identities.folder = Some(folder);
        cx.notify();
    }

    /// Adds the identity the form describes, or changes the folder's.
    pub fn add_identity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.identity_name.read(cx).value().trim().to_owned();
        let email = self.identity_email.read(cx).value().trim().to_owned();
        if self.identities.add(&name, &email) {
            self.identity_name
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.identity_email
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    /// Adds the custom command the form describes.
    pub fn add_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.command_name.read(cx).value().trim().to_owned();
        let command = self.command_text.read(cx).value().trim().to_owned();
        if name.is_empty() || command.is_empty() {
            return;
        }
        let target = self.command_target;
        self.save(cx, |s| {
            s.custom_commands.push(CustomCommand {
                name,
                command,
                target,
            });
        });
        self.command_name
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.command_text
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    pub fn remove_command(&mut self, index: usize, cx: &mut Context<Self>) {
        self.save(cx, |s| {
            if index < s.custom_commands.len() {
                s.custom_commands.remove(index);
            }
        });
        cx.notify();
    }

    /// The Custom commands section: each command, then a form to add one.
    fn render_commands(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::Div {
        let c = &theme.colors;
        let commands = settings::get(cx).custom_commands;
        let mut rows: Vec<gpui_kit::Div> = commands
            .iter()
            .enumerate()
            .map(|(index, command)| {
                let target = CommandTarget::ALL
                    .iter()
                    .find(|(target, _)| *target == command.target)
                    .map_or("", |(_, label)| label);
                Self::row(
                    command.name.clone(),
                    format!("{target} \u{b7} {}", command.command),
                    None,
                    Button::new(("settings.command.remove", index))
                        .label("Remove")
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .aria_label(format!("Remove {}", command.name))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_command(index, cx);
                        })),
                    theme,
                )
            })
            .collect();
        let ready = !self.command_name.read(cx).value().trim().is_empty()
            && !self.command_text.read(cx).value().trim().is_empty();
        let selected = CommandTarget::ALL
            .iter()
            .position(|(target, _)| *target == self.command_target)
            .map(|i| SharedString::from(i.to_string()));
        let mut targets = ToggleGroup::new("settings.command.target")
            .aria_label("Where it appears")
            .segmented(true)
            .value(selected);
        for (i, (_, label)) in CommandTarget::ALL.iter().enumerate() {
            targets = targets.item(
                ToggleGroupItem::new(
                    SharedString::from(format!("settings.command.target.{i}")),
                    i.to_string(),
                )
                .aria_label(*label)
                .child(*label),
            );
        }
        let this = cx.entity().downgrade();
        let targets = targets.on_change(move |next, _, cx| {
            if let Some((target, _)) = next
                .first()
                .and_then(|i| i.parse::<usize>().ok())
                .and_then(|i| CommandTarget::ALL.get(i))
            {
                let _ = this.update(cx, |sheet, cx| {
                    sheet.command_target = *target;
                    cx.notify();
                });
            }
        });
        let caption = match self.command_target {
            CommandTarget::Repository => "In the command palette. Runs in the repository's folder.",
            CommandTarget::Commit => "In a commit's menu in History. $BONSAI_COMMIT is its hash.",
            CommandTarget::Branch => "In a local branch's menu. $BONSAI_BRANCH is its name.",
            CommandTarget::File => {
                "In a file's menu in Changes and Files. $BONSAI_FILE is its path in the repository; write \"$BONSAI_FILE\" in quotes."
            }
        };
        rows.push(
            div()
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
                        .child(div().flex_1().text_sm().child("Add a command"))
                        .child(targets),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .w(px(150.))
                                .child(Input::new(&self.command_name).aria_label("Command name")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.command_text).aria_label("Command")),
                        )
                        .child(
                            Button::new("settings.command.add")
                                .label("Add")
                                .size(ButtonSize::Sm)
                                .disabled(!ready)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.add_command(window, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(caption),
                ),
        );
        Self::section("Custom commands", LucideIcon::SquareTerminal, rows, theme)
    }

    pub fn remove_identity(&mut self, index: usize, cx: &mut Context<Self>) {
        self.identities.remove(index);
        cx.notify();
    }

    /// The Identities section: each folder's identity, then a form to add
    /// one.
    fn render_identities(&self, theme: &UiTheme, cx: &mut Context<Self>) -> gpui_kit::Div {
        let c = &theme.colors;
        let identities = &self.identities;
        let mut rows: Vec<gpui_kit::Div> = identities
            .list
            .iter()
            .enumerate()
            .map(|(index, identity)| {
                Self::row(
                    identity.folder.clone(),
                    identity_line(identity),
                    None,
                    Button::new(("settings.identity.remove", index))
                        .label("Remove")
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .aria_label(format!("Remove the identity for {}", identity.folder))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_identity(index, cx);
                        })),
                    theme,
                )
            })
            .collect();
        let name = self.identity_name.read(cx).value().trim().to_owned();
        let email = self.identity_email.read(cx).value().trim().to_owned();
        let ready = identities.folder.is_some() && !name.is_empty() && email.contains('@');
        let folder = identities.folder.as_ref().map_or_else(
            || "Choose a folder…".to_owned(),
            |folder| folder_pattern(&folder.display().to_string(), identities.home.as_deref()),
        );
        let caption = match &identities.error {
            Some(error) => (error.clone(), Some(c.destructive)),
            None if identities.git.is_none() => (
                "Bonsai can't find Git to set identities with.".into(),
                Some(c.destructive),
            ),
            None => (
                SharedString::from(
                    "Commits in every repository inside the folder use this name and email, unless a repository sets its own.",
                ),
                None,
            ),
        };
        rows.push(
            div()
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
                                .flex_1()
                                .text_sm()
                                .child("Add an identity for a folder"),
                        )
                        .child(
                            Button::new("settings.identity.folder")
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .aria_label("Folder")
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            lucide(LucideIcon::FolderOpen)
                                                .size(px(12.))
                                                .text_color(c.foreground),
                                        )
                                        .child(folder),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.choose_identity_folder(cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.identity_name).aria_label("Name")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.identity_email).aria_label("Email")),
                        )
                        .child(
                            Button::new("settings.identity.add")
                                .label("Add")
                                .size(ButtonSize::Sm)
                                .disabled(!ready)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.add_identity(window, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(caption.1.unwrap_or(c.muted_foreground))
                        .child(caption.0),
                ),
        );
        Self::section("Identities", LucideIcon::UserRound, rows, theme)
    }

    #[must_use]
    pub fn detected(&self) -> &Result<SharedString, SharedString> {
        &self.detected
    }

    /// A settings row: the label and a line on what it does on the left,
    /// the control on the right.
    pub(crate) fn row(
        label: impl Into<SharedString>,
        caption: impl Into<SharedString>,
        caption_color: Option<gpui_kit::Rgba>,
        control: impl IntoElement,
        theme: &UiTheme,
    ) -> gpui_kit::Div {
        div()
            .flex()
            .items_center()
            .gap(px(16.))
            .px(px(14.))
            .py(px(10.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_sm().child(label.into()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(caption_color.unwrap_or(theme.colors.muted_foreground))
                            .child(caption.into()),
                    ),
            )
            .child(div().flex_none().child(control))
    }

    /// A field row: the label and caption above a full-width input.
    pub(crate) fn field_row(
        label: &'static str,
        caption: impl Into<SharedString>,
        caption_color: Option<gpui_kit::Rgba>,
        input: impl IntoElement,
        theme: &UiTheme,
    ) -> gpui_kit::Div {
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .px(px(14.))
            .py(px(10.))
            .child(div().text_sm().child(label))
            .child(input)
            .child(
                div()
                    .text_xs()
                    .text_color(caption_color.unwrap_or(theme.colors.muted_foreground))
                    .child(caption.into()),
            )
    }

    pub(crate) fn section(
        title: &'static str,
        icon: LucideIcon,
        rows: Vec<gpui_kit::Div>,
        theme: &UiTheme,
    ) -> gpui_kit::Div {
        let c = &theme.colors;
        let mut card = div()
            .flex()
            .flex_col()
            .rounded(px(10.))
            .border_1()
            .border_color(c.border);
        for (i, row) in rows.into_iter().enumerate() {
            card = card.child(row.when(i > 0, |row| row.border_t_1().border_color(c.border)));
        }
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
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(c.muted_foreground)
                    .child(lucide(icon).size(px(12.)).text_color(c.muted_foreground))
                    .child(title),
            )
            .child(card)
    }
}

/// A segmented control over `options`, saving the picked one with `apply`.
fn segmented<T: Copy + PartialEq + 'static>(
    id: &'static str,
    label: &'static str,
    current: T,
    options: &[(T, &'static str)],
    apply: impl Fn(&mut Settings, T) + Copy + 'static,
    cx: &mut Context<SettingsSheet>,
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
        let _ = this.update(cx, |sheet, cx| sheet.save(cx, |s| apply(s, value)));
    })
}

impl Render for SettingsSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let current = settings::get(cx);
        let appearance = segmented(
            "settings.appearance",
            "Appearance",
            current.appearance,
            &[
                (AppearanceSetting::System, "System"),
                (AppearanceSetting::Light, "Light"),
                (AppearanceSetting::Dark, "Dark"),
            ],
            |s, value| s.appearance = value,
            cx,
        );
        let pull = segmented(
            "settings.pull",
            "Pull",
            current.pull,
            &[
                (PullSetting::Merge, "Merge"),
                (PullSetting::Rebase, "Rebase"),
                (PullSetting::FastForwardOnly, "Fast-forward"),
            ],
            |s, value| s.pull = value,
            cx,
        );
        let fetch = segmented(
            "settings.fetch",
            "Fetch in the background",
            current.auto_fetch_minutes,
            &[(0, "Off"), (5, "5 min"), (10, "10 min"), (30, "30 min")],
            |s, value| s.auto_fetch_minutes = value,
            cx,
        );
        let tool_name = current
            .merge_tool
            .as_deref()
            .and_then(ExternalTool::find)
            .map_or(GIT_MERGE_TOOL, |tool| tool.name);
        let merge_tool = {
            let theme = theme.clone();
            Menu::new(&self.merge_tool, "Merge tool")
                .trigger_style_with(move |button| {
                    style_button(
                        button,
                        false,
                        ButtonVariant::Outline,
                        ButtonSize::Sm,
                        &theme,
                    )
                })
                .trigger(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(tool_name)
                        .child(
                            lucide(LucideIcon::ChevronDown)
                                .size(px(12.))
                                .text_color(c.muted_foreground),
                        ),
                )
        };
        let (detected, detected_color) = match &self.detected {
            Ok(found) => (found.to_string(), None),
            Err(error) => (error.to_string(), Some(c.destructive)),
        };
        let pull_caption = match current.pull {
            PullSetting::Merge => "Merges the upstream into your branch when they diverge.",
            PullSetting::Rebase => "Replays your commits on top of the upstream.",
            PullSetting::FastForwardOnly => {
                "Only moves your branch forward; stops if they diverge."
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(dialog_title("settings.title", cx).child("Settings"))
            // Only the sections scroll, so the title and Done stay in view on
            // a short window. The scroller reaches into the sheet's padding:
            // its own padding keeps fields' focus rings from being clipped at
            // the sides, and leaves a gutter for an always-visible scrollbar
            // that says there is more below.
            .child(
                div()
                    .relative()
                    .mx(px(-12.))
                    .child(
                        div()
                            .id("settings.body")
                            .track_scroll(&self.scroll)
                            .flex()
                            .flex_col()
                            .gap(px(16.))
                            .px(px(12.))
                            .py(px(4.))
                            .max_h(body_height(window.viewport_size().height))
                            .overflow_y_scroll()
                    .child(Self::section(
                        "General",
                        LucideIcon::SlidersHorizontal,
                        vec![Self::row(
                            "Appearance",
                            "Follow macOS or pick a side.",
                            None,
                            appearance,
                            &theme,
                        )],
                        &theme,
                    ))
                    .child(Self::section(
                        "Syncing",
                        LucideIcon::RefreshCw,
                        vec![
                            Self::row("Pull", pull_caption, None, pull, &theme),
                            Self::row(
                                "Fetch in the background",
                                "Keeps ahead and behind counts current.",
                                None,
                                fetch,
                                &theme,
                            ),
                        ],
                        &theme,
                    ))
                    .child(Self::section(
                        "Notifications",
                        LucideIcon::Bell,
                        vec![
                            Self::row(
                                "When CI fails",
                                "On a branch you pushed from Bonsai in the last six hours.",
                                None,
                                Switch::new("settings.notify-ci-failed")
                                    .aria_label("Notify when CI fails")
                                    .checked(current.notify_ci_failed)
                                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.save(cx, |s| s.notify_ci_failed = on);
                                    })),
                                &theme,
                            ),
                            Self::row(
                                "When CI passes",
                                "Clicking a notification opens the run in CI Runs.",
                                None,
                                Switch::new("settings.notify-ci-passed")
                                    .aria_label("Notify when CI passes")
                                    .checked(current.notify_ci_passed)
                                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.save(cx, |s| s.notify_ci_passed = on);
                                    })),
                                &theme,
                            ),
                        ],
                        &theme,
                    ))
                    .child(Self::section(
                        "Tools",
                        LucideIcon::Wrench,
                        vec![
                            Self::field_row(
                                "Git",
                                detected,
                                detected_color,
                                Input::new(&self.git_path).aria_label("Git path"),
                                &theme,
                            ),
                            Self::field_row(
                                "Editor",
                                "Open in Editor uses it. Leave empty for each file's default app.",
                                None,
                                Input::new(&self.editor).aria_label("Editor"),
                                &theme,
                            ),
                            Self::field_row(
                                "Terminal",
                                "Open in Terminal uses it.",
                                None,
                                Input::new(&self.terminal).aria_label("Terminal"),
                                &theme,
                            ),
                            Self::row(
                                "Merge tool",
                                "Open in Merge Tool and Open in Diff Tool use it.",
                                None,
                                merge_tool,
                                &theme,
                            ),
                        ],
                        &theme,
                    ))
                    .child(self.render_identities(&theme, cx))
                    .child(self.render_commands(&theme, cx))
                    .child(Self::section(
                        "Updates",
                        LucideIcon::CircleArrowDown,
                        vec![Self::row(
                            "Check for updates automatically",
                            format!("You have Bonsai {}.", env!("CARGO_PKG_VERSION")),
                            None,
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .child(
                                    Button::new("settings.check-now")
                                        .label("Check Now")
                                        .variant(ButtonVariant::Outline)
                                        .size(ButtonSize::Sm)
                                        .on_click(|_, window, cx| {
                                            window.dispatch_action(
                                                Box::new(crate::commands::CheckForUpdates),
                                                cx,
                                            );
                                        }),
                                )
                                .child(
                                    Switch::new("settings.check-updates")
                                        .aria_label("Check for updates automatically")
                                        .checked(current.check_for_updates)
                                        .on_change(cx.listener(|this, on: &bool, _, cx| {
                                            let on = *on;
                                            this.save(cx, |s| s.check_for_updates = on);
                                        })),
                                ),
                            &theme,
                        )],
                        &theme,
                    )),
                    )
                    .child(
                        scroll_area_scrollbar_for("settings.scrollbar", &self.scroll, cx)
                            .mode(ScrollbarMode::Always),
                    ),
            )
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
                            .child("Changes save as you make them."),
                    )
                    .child(
                        Button::new("settings.done")
                            .label("Done")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Dismissed))),
                    ),
            )
    }
}

/// How tall the scrolling sections may be: 520 px, less on a window too short
/// to fit that with the title, footer and the sheet's margins.
fn body_height(window: Pixels) -> Pixels {
    px(520.).min(window - px(160.)).max(px(120.))
}

/// Folder identities and what reads and writes them.
struct Identities {
    git: Option<Git>,
    dir: PathBuf,
    home: Option<PathBuf>,
    list: Vec<FolderIdentity>,
    /// The folder the add form is for.
    folder: Option<PathBuf>,
    error: Option<SharedString>,
}

impl Identities {
    fn new(git: Option<Git>, dir: PathBuf, home: Option<PathBuf>) -> Self {
        let mut identities = Self {
            git,
            dir,
            home,
            list: Vec::new(),
            folder: None,
            error: None,
        };
        identities.reload();
        identities
    }

    fn reload(&mut self) {
        let Some(git) = &self.git else { return };
        match git.folder_identities(self.home.as_deref()) {
            Ok(list) => self.list = list,
            Err(error) => self.error = Some(error.to_string().into()),
        }
    }

    /// Adds an identity for the chosen folder; whether it did.
    fn add(&mut self, name: &str, email: &str) -> bool {
        let (Some(git), Some(folder)) = (&self.git, &self.folder) else {
            return false;
        };
        let result = git.set_folder_identity(
            &folder.display().to_string(),
            name,
            email,
            &self.dir,
            self.home.as_deref(),
        );
        self.error = result.as_ref().err().map(|e| e.to_string().into());
        let added = result.is_ok();
        if added {
            self.folder = None;
        }
        self.reload();
        added
    }

    fn remove(&mut self, index: usize) {
        let (Some(git), Some(identity)) = (&self.git, self.list.get(index)) else {
            return;
        };
        self.error = git
            .remove_folder_identity(identity, &self.dir)
            .err()
            .map(|e| e.to_string().into());
        self.reload();
    }
}

/// `Name <email>`, or whichever half a folder identity sets.
fn identity_line(identity: &FolderIdentity) -> String {
    match (&identity.name, &identity.email) {
        (Some(name), Some(email)) => format!("{name} <{email}>"),
        (Some(one), None) | (None, Some(one)) => one.clone(),
        (None, None) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    use super::*;

    #[test]
    fn names_where_git_comes_from() {
        let git = Git::locate(None).unwrap();
        let version = git.version();
        assert_eq!(
            found_caption(&git, true),
            format!("Using Git {version} from your PATH. Tabs you open from now on use it.")
        );
        assert!(found_caption(&git, false).starts_with(&format!("Using Git {version} from git.")));
    }

    #[test]
    fn body_fits_short_windows() {
        assert_eq!(body_height(px(1000.)), px(520.));
        assert_eq!(body_height(px(600.)), px(440.));
        assert_eq!(body_height(px(200.)), px(120.));
    }

    #[gpui_kit::test]
    fn changes_apply_and_save(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let path = settings::settings_path(dir.path());
        cx.update(|cx| settings::install(Settings::default(), Some(path.clone()), cx));
        let (sheet, cx) = cx.add_window_view(SettingsSheet::new);
        sheet.read_with(cx, |sheet, _| assert!(sheet.detected().is_ok()));
        sheet.update(cx, |sheet, cx| {
            sheet.save(cx, |s| {
                s.pull = PullSetting::Rebase;
                s.auto_fetch_minutes = 0;
            });
        });
        assert_eq!(Settings::load(&path).pull, PullSetting::Rebase);
        cx.update(|_, cx| assert_eq!(settings::get(cx).auto_fetch_minutes, 0));

        let editor = sheet.read_with(cx, |sheet, _| sheet.editor.clone());
        editor.update_in(cx, |input, window, cx| {
            input.set_value("Zed", window, cx);
            cx.emit(InputEvent::Change);
        });
        cx.run_until_parked();
        assert_eq!(Settings::load(&path).editor.as_deref(), Some("Zed"));

        let git = sheet.read_with(cx, |sheet, _| sheet.git_path.clone());
        git.update_in(cx, |input, window, cx| {
            input.set_value("/no/such/git", window, cx);
            cx.emit(InputEvent::Change);
        });
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| assert!(sheet.detected().is_err()));
        // set_value emits no Change; typing does. A missing Git is not saved.
        assert_eq!(Settings::load(&path).git_path, None);
    }

    #[gpui_kit::test]
    fn adds_and_removes_a_folder_identity(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let global = home.join(".gitconfig");
        std::fs::write(&global, "").unwrap();
        cx.update(|cx| settings::install(Settings::default(), None, cx));
        let (sheet, cx) = cx.add_window_view(SettingsSheet::new);
        let git = Git::locate(None)
            .unwrap()
            .with_env("GIT_CONFIG_GLOBAL", &global)
            .with_env("HOME", &home);
        sheet.update(cx, |sheet, cx| {
            sheet.set_identities_git(git, home.join("identities"), Some(home.clone()), cx);
            sheet.set_identity_folder(home.join("work"), cx);
        });
        let (name, email) = sheet.read_with(cx, |sheet, _| {
            (sheet.identity_name.clone(), sheet.identity_email.clone())
        });
        name.update_in(cx, |input, window, cx| input.set_value("Ada", window, cx));
        email.update_in(cx, |input, window, cx| {
            input.set_value("ada@work.example", window, cx);
        });
        sheet.update_in(cx, SettingsSheet::add_identity);
        sheet.read_with(cx, |sheet, cx| {
            let identities = sheet.identities();
            assert_eq!(identities.len(), 1);
            assert_eq!(identities[0].folder, "~/work/");
            assert_eq!(identity_line(&identities[0]), "Ada <ada@work.example>");
            assert_eq!(sheet.identity_name.read(cx).value(), "");
        });
        assert!(
            std::fs::read_to_string(&global)
                .unwrap()
                .contains("gitdir:~/work/")
        );

        sheet.update(cx, |sheet, cx| sheet.remove_identity(0, cx));
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(sheet.identities(), [] as [FolderIdentity; 0]);
        });
    }
}
