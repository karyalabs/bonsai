//! Save as Patch Series: commits as numbered patch files for a mailing
//! list, with a version, a cover letter, the commit they apply to and what
//! changed since the last version.

use bonsai_git::{CoverLetter, Oid, SeriesOptions, SeriesPlan};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, Styled, Subscription, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    repository::{RepositoryEvent, RepositoryModel},
    settings_sheet::SettingsSheet,
    ui::{
        button::{Button, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        switch::Switch,
        theme::UiTheme,
    },
};

pub enum SeriesEvent {
    Dismissed,
}

/// Where a save is. The sheet stays open until it's done, so a failure
/// keeps what was typed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Save {
    Idle,
    /// The folder prompt is open.
    Choosing,
    /// Queued or running, by its operation's name.
    Running(SharedString),
}

pub struct SeriesSheet {
    model: Entity<RepositoryModel>,
    /// Newest first, as History lists them.
    commits: Vec<Oid>,
    plan: Option<Result<SeriesPlan, SharedString>>,
    version: Entity<InputState>,
    prefix: Entity<InputState>,
    to: Entity<InputState>,
    cc: Entity<InputState>,
    cover: bool,
    subject: Entity<InputState>,
    body: Entity<TextareaState>,
    base: bool,
    since_previous: bool,
    save: Save,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SeriesEvent> for SeriesSheet {}

/// Addresses typed with commas between them; a comma inside a quoted
/// name, as in `"Doe, Jane" <j@x.io>`, stays in it.
fn addresses(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                current.push(c);
            }
            ',' if !quoted => out.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    out.push(current);
    out.into_iter()
        .map(|address| address.trim().to_owned())
        .filter(|address| !address.is_empty())
        .collect()
}

impl SeriesSheet {
    pub fn new(
        model: Entity<RepositoryModel>,
        commits: Vec<Oid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = |placeholder: &str, window: &mut Window, cx: &mut Context<Self>| {
            let placeholder = placeholder.to_owned();
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let version = input("1", window, cx);
        let prefix = input("PATCH", window, cx);
        prefix.update(cx, |input, cx| input.set_value("PATCH", window, cx));
        let to = input("list@example.org, maintainer@example.org", window, cx);
        let cc = input("Optional", window, cx);
        let subject = input("What the series does", window, cx);
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .placeholder("Why, what to look at, and what changed since the last version")
        });
        let mut subscriptions: Vec<Subscription> = [&version, &prefix, &subject, &to, &cc]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(input, window, |_, _, event, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                })
            })
            .collect();
        subscriptions.push(cx.subscribe(&model, |this, _, event, cx| {
            if let RepositoryEvent::OperationFinished { name, error, .. } = event
                && this.save == Save::Running(name.clone())
            {
                this.save = Save::Idle;
                match error {
                    Some(error) => {
                        this.error = Some(error.clone());
                        cx.notify();
                    }
                    None => this.close(cx),
                }
            }
        }));
        let repository = model.read(cx).repository().clone();
        let branch = match &model.read(cx).snapshot().map(|s| s.head.clone()) {
            Some(bonsai_git::Head::Branch { name, .. }) => Some(name.clone()),
            _ => None,
        };
        let oids = commits.clone();
        let read = cx.background_spawn(async move {
            let commits: Vec<&str> = oids.iter().map(Oid::as_str).collect();
            // Recipients from format.to and format.cc, shown so the files
            // hold only what's on screen.
            let configured = |key: &str| {
                let git = repository.git();
                git.run_unchecked(
                    &git.command(["config", "--get-all", key])
                        .cwd(repository.root()),
                )
                .map_or_default(|output| {
                    output
                        .stdout_lossy()
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
            };
            (
                repository.plan_series(&commits, branch.as_deref()),
                configured("format.to"),
                configured("format.cc"),
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let (plan, to, cc) = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                for (input, value) in [(this.to.clone(), to), (this.cc.clone(), cc)] {
                    if !value.is_empty() && input.read(cx).value().is_empty() {
                        input.update(cx, |input, cx| input.set_value(value, window, cx));
                    }
                }
                this.planned(plan, window, cx);
            });
        })
        .detach();
        Self {
            model,
            cover: commits.len() > 1,
            commits,
            plan: None,
            version,
            prefix,
            to,
            cc,
            subject,
            body,
            base: false,
            since_previous: false,
            save: Save::Idle,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    fn planned(
        &mut self,
        plan: bonsai_git::Result<SeriesPlan>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Ok(plan) = &plan {
            // Unless one was typed while Bonsai looked.
            if self.version.read(cx).value().trim().is_empty() {
                let next = plan.next_version().to_string();
                self.version
                    .update(cx, |input, cx| input.set_value(next, window, cx));
            }
            self.base = plan.range.is_some();
            self.since_previous = plan.range.is_some() && !plan.saved.is_empty();
        }
        self.plan = Some(plan.map_err(|e| e.to_string().into()));
        cx.notify();
    }

    fn plan(&self) -> Option<&SeriesPlan> {
        self.plan.as_ref().and_then(|plan| plan.as_ref().ok())
    }

    /// The version typed, if it's a number from 1 to 99.
    fn version(&self, cx: &gpui_kit::App) -> Option<u32> {
        let text = self.version.read(cx).value();
        let text = text.trim();
        let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
        let version = if text.is_empty() {
            Some(1)
        } else {
            text.parse().ok()
        };
        version.filter(|v| (1..=99).contains(v))
    }

    #[must_use]
    pub fn options(&self, cx: &gpui_kit::App) -> SeriesOptions {
        SeriesOptions {
            version: self.version(cx).unwrap_or(0),
            prefix: self.prefix.read(cx).value().trim().to_owned(),
            cover: self.cover.then(|| CoverLetter {
                subject: self.subject.read(cx).value().trim().to_owned(),
                body: self.body.read(cx).value().to_string(),
            }),
            base: self.base,
            since_previous: self.since_previous_applies(cx),
            to: addresses(&self.to.read(cx).value()),
            cc: addresses(&self.cc.read(cx).value()),
        }
    }

    /// Why Save can't go ahead yet, if it can't.
    fn problem(&self, cx: &gpui_kit::App) -> Option<&'static str> {
        let options = self.options(cx);
        if self.plan().is_none() {
            return Some("");
        }
        if options.version == 0 {
            return Some("The version is a number from 1 to 99.");
        }
        if options.prefix.is_empty() || options.prefix.contains(['[', ']']) {
            return Some("The prefix can't be empty or have brackets in it.");
        }
        if !options
            .to
            .iter()
            .chain(&options.cc)
            .all(|address| address.contains('@'))
        {
            return Some("Each address needs an @. Put commas between them.");
        }
        if options
            .cover
            .as_ref()
            .is_some_and(|cover| cover.subject.is_empty())
        {
            return Some("The cover letter needs a subject.");
        }
        if self.save != Save::Idle {
            return Some("");
        }
        if self.since_previous_applies(cx) && !self.cover && self.commits.len() > 1 {
            return Some("The changes since the last version go in the cover letter.");
        }
        None
    }

    /// The saved version a range-diff would compare with, for the version
    /// typed.
    fn compared_with(&self, cx: &gpui_kit::App) -> Option<bonsai_git::PreviousSeries> {
        let plan = self.plan()?;
        plan.range.as_ref()?;
        plan.previous(self.version(cx)?).cloned()
    }

    fn since_previous_applies(&self, cx: &gpui_kit::App) -> bool {
        self.since_previous && self.compared_with(cx).is_some()
    }

    /// The subject the first file gets, as a preview.
    fn subject_preview(&self, cx: &gpui_kit::App) -> String {
        let options = self.options(cx);
        let count = self.commits.len();
        let version = match options.version {
            0 | 1 => String::new(),
            v => format!(" v{v}"),
        };
        let numbers = if count > 1 || self.cover {
            // Git pads the number to the count's width: 01/12.
            let width = count.to_string().len();
            format!(" {:0width$}/{count}", usize::from(!self.cover))
        } else {
            String::new()
        };
        let what = if self.cover {
            let subject = options.cover.map_or_default(|c| c.subject);
            if subject.is_empty() {
                "Cover letter subject".to_owned()
            } else {
                subject
            }
        } else {
            "Oldest commit's summary".to_owned()
        };
        format!("[{}{version}{numbers}] {what}", options.prefix)
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(SeriesEvent::Dismissed);
    }

    /// Asks for a new folder, then writes the series there.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        if self.problem(cx).is_some() {
            return;
        }
        let Some(plan) = self.plan().cloned() else {
            return;
        };
        let options = self.options(cx);
        let root = self.model.read(cx).repository().root().to_path_buf();
        let Some(newest) = self.commits.first() else {
            return;
        };
        let name = match options.version {
            0 | 1 => format!("{}-patches-to-{}", self.commits.len(), newest.short()),
            v => format!("v{v}-{}-patches-to-{}", self.commits.len(), newest.short()),
        };
        let path = cx.prompt_for_new_path(&root, Some(&name));
        self.save = Save::Choosing;
        cx.notify();
        let oids = self.commits.clone();
        cx.spawn(async move |this, cx| {
            let chosen = path.await;
            let _ = this.update(cx, |this, cx| {
                this.save = Save::Idle;
                cx.notify();
            });
            let Ok(Ok(Some(folder))) = chosen else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.error = None;
                let name = this.model.update(cx, |model, cx| {
                    save_series(model, oids, folder, options, plan, cx)
                });
                this.save = Save::Running(name);
                cx.notify();
            });
        })
        .detach();
    }
}

/// Queues the series to be written into `folder`.
pub(crate) fn save_series(
    model: &mut RepositoryModel,
    oids: Vec<Oid>,
    folder: std::path::PathBuf,
    options: SeriesOptions,
    plan: SeriesPlan,
    cx: &mut Context<RepositoryModel>,
) -> SharedString {
    let count = oids.len();
    let version = match options.version {
        0 | 1 => String::new(),
        v => format!(" as v{v}"),
    };
    // The folder makes the name its own, for the sheet to find it.
    let place = folder
        .file_name()
        .map_or_default(|name| format!(" to {}", name.to_string_lossy()));
    let name = SharedString::from(format!(
        "Save {count} commits as a patch series{version}{place}"
    ));
    // It writes files and Bonsai's own refs, nothing to undo.
    model.run_read_only(
        name.clone(),
        move |repository| {
            let commits: Vec<&str> = oids.iter().map(Oid::as_str).collect();
            repository
                .save_series(&commits, &folder, &options, &plan)
                .map(drop)
        },
        cx,
    );
    name
}

impl Render for SeriesSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let count = self.commits.len();
        let plan = self.plan().cloned();
        let range = plan.as_ref().is_some_and(|p| p.range.is_some());
        let previous = self.compared_with(cx);
        let has_branch = plan.as_ref().is_some_and(|p| p.branch.is_some());
        let field = |label: &str, control: gpui_kit::AnyElement| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(c.muted_foreground)
                        .child(label.to_owned()),
                )
                .child(control)
        };
        let problem = self.problem(cx);
        let not_in_a_row = "Needs commits in a row whose oldest has a parent.";
        let mut switches = vec![SettingsSheet::row(
            "Cover letter",
            if self.cover {
                "Patch 0 introduces the series. Reviewers reply to it."
            } else {
                "Each patch stands on its own."
            },
            None,
            Switch::new("series.cover")
                .checked(self.cover)
                .aria_label("Cover letter")
                .on_change(cx.listener(|this, on: &bool, _, cx| {
                    this.cover = *on;
                    cx.notify();
                })),
            &theme,
        )];
        if self.cover {
            switches.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .px(px(14.))
                    .pb(px(12.))
                    .child(Input::new(&self.subject).aria_label("Cover letter subject"))
                    .child(Textarea::new(&self.body).aria_label("Cover letter text")),
            );
        }
        switches.push(SettingsSheet::row(
            "Base commit",
            if range {
                "Names the commit the series applies to, so maintainers and bots can apply it."
            } else {
                not_in_a_row
            },
            None,
            Switch::new("series.base")
                .checked(self.base && range)
                .disabled(!range)
                .aria_label("Base commit")
                .on_change(cx.listener(|this, on: &bool, _, cx| {
                    this.base = *on;
                    cx.notify();
                })),
            &theme,
        ));
        let since_caption = match (&previous, range) {
            (Some(previous), true) => format!(
                "Shows reviewers how each patch changed since v{}, which Bonsai saved from this branch.",
                previous.version
            ),
            (Some(_), false) => not_in_a_row.to_owned(),
            (None, _) if plan.as_ref().is_some_and(|p| !p.saved.is_empty()) => format!(
                "No version before v{} was saved from this branch. Saving it replaces any saved v{} of the same number.",
                self.version(cx).unwrap_or(1),
                self.version(cx).unwrap_or(1)
            ),
            (None, _) if !has_branch => "Bonsai remembers versions per branch: check out the branch these commits are on.".to_owned(),
            (None, _) => "Bonsai remembers each version saved from this branch. Save one, and the next can show what changed.".to_owned(),
        };
        switches.push(SettingsSheet::row(
            match &previous {
                Some(previous) => format!("Changes since v{}", previous.version),
                None => "Changes since the last version".to_owned(),
            },
            since_caption,
            None,
            Switch::new("series.since")
                .checked(self.since_previous && range && previous.is_some())
                .disabled(!range || previous.is_none())
                .aria_label("Changes since the last version")
                .on_change(cx.listener(|this, on: &bool, _, cx| {
                    this.since_previous = *on;
                    cx.notify();
                })),
            &theme,
        ));
        let mut list = div().flex().flex_col();
        for (i, row) in switches.into_iter().enumerate() {
            list = list.child(row.when(i > 0, |row| row.border_t_1().border_color(c.border)));
        }
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(dialog_title("series.title", cx).child("Save as Patch Series"))
            .child(dialog_description("series.description", cx).child(format!(
                "{count} {} as numbered patch files, oldest first, ready for git send-email or a mailing list.",
                if count == 1 { "commit" } else { "commits" }
            )))
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_sm().text_color(c.destructive).child(error))
            })
            .when_some(
                self.plan
                    .as_ref()
                    .and_then(|plan| plan.as_ref().err())
                    .cloned(),
                |this, error| {
                    this.child(div().text_sm().text_color(c.destructive).child(error))
                },
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(field(
                        "Prefix",
                        Input::new(&self.prefix).aria_label("Prefix").into_any_element(),
                    ))
                    .child(
                        div().w(px(90.)).child(field(
                            "Version",
                            Input::new(&self.version)
                                .aria_label("Version")
                                .into_any_element(),
                        )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(field(
                        "To",
                        Input::new(&self.to).aria_label("To").into_any_element(),
                    ))
                    .child(field(
                        "Cc",
                        Input::new(&self.cc).aria_label("Cc").into_any_element(),
                    )),
            )
            .child(
                div()
                    .border_1()
                    .border_color(c.border)
                    .rounded(px(6.))
                    .overflow_hidden()
                    .child(list),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .bg(c.muted)
                    .child(
                        lucide(LucideIcon::Mail)
                            .size(px(14.))
                            .flex_none()
                            .text_color(c.muted_foreground),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_family(theme.fonts.mono.clone())
                            .child(self.subject_preview(cx)),
                    ),
            )
            .child(
                dialog_footer(cx)
                    .when_some(problem.filter(|p| !p.is_empty()), |this, problem| {
                        this.child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(problem),
                        )
                    })
                    .child(
                        Button::new("series.cancel")
                            .variant(ButtonVariant::Outline)
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    )
                    .child(
                        Button::new("series.save")
                            .label(if matches!(self.save, Save::Running(_)) {
                                "Saving…"
                            } else {
                                "Save…"
                            })
                            .disabled(problem.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use bonsai_git::{Git, Repository};
    use gpui_kit::TestAppContext;

    use super::*;

    fn git(root: &std::path::Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@x.io"])
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[gpui_kit::test]
    fn offers_the_next_version_with_the_changes_since(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let repository =
            Repository::init(&Git::locate(None).unwrap(), &root, Some("main")).unwrap();
        git(&root, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        git(&root, &["checkout", "-qb", "topic"]);
        let mut oids = Vec::new();
        for summary in ["One", "Two"] {
            git(&root, &["commit", "-q", "--allow-empty", "-m", summary]);
            oids.insert(0, Oid::new(git(&root, &["rev-parse", "HEAD"])));
        }
        let model = cx.new(|cx| RepositoryModel::new(repository.clone(), false, cx));
        cx.run_until_parked();
        let open = |cx: &mut TestAppContext| {
            let oids = oids.clone();
            let model = model.clone();
            let (sheet, cx) =
                cx.add_window_view(move |window, cx| SeriesSheet::new(model, oids, window, cx));
            cx.run_until_parked();
            (sheet, cx.clone())
        };
        let (sheet, mut window) = open(cx);
        let cx = &mut window;
        sheet.update(cx, |sheet, cx| {
            let options = sheet.options(cx);
            assert_eq!(options.version, 1);
            assert!(options.cover.is_some(), "two commits get a cover letter");
            assert!(options.base);
            assert!(!options.since_previous, "no earlier version yet");
            assert_eq!(sheet.problem(cx), Some("The cover letter needs a subject."));
        });
        let subject = sheet.read_with(cx, |sheet, _| sheet.subject.clone());
        subject.update_in(cx, |input, window, cx| input.set_value("Count", window, cx));
        let (options, plan) = sheet.update(cx, |sheet, cx| {
            assert_eq!(sheet.problem(cx), None);
            assert_eq!(sheet.subject_preview(cx), "[PATCH 0/2] Count");
            (sheet.options(cx), sheet.plan().cloned().unwrap())
        });
        let folder = dir.path().join("v1");
        model.update(cx, |model, cx| {
            save_series(model, oids.clone(), folder.clone(), options, plan, cx);
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 3);

        let model2 = model.clone();
        let oids2 = oids.clone();
        let (again, cx) =
            cx.add_window_view(move |window, cx| SeriesSheet::new(model2, oids2, window, cx));
        cx.run_until_parked();
        again.update(cx, |sheet, cx| {
            let options = sheet.options(cx);
            assert_eq!(options.version, 2);
            assert!(options.since_previous);
        });
    }

    #[test]
    fn splits_addresses_at_commas() {
        assert_eq!(
            addresses(" a@x.io, ,Bo <b@x.io>"),
            ["a@x.io", "Bo <b@x.io>"]
        );
        assert_eq!(
            addresses("\"Doe, Jane\" <j@x.io>, k@x.io"),
            ["\"Doe, Jane\" <j@x.io>", "k@x.io"]
        );
    }
}
