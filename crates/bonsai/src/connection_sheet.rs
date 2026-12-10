//! Check Connection: reaches a remote once and says what stands in the way,
//! with the settings that apply and Git's own account of it.

use bonsai_git::{ConnectionReport, Transport};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    repository::RepositoryModel,
    settings_sheet::SettingsSheet,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        dialog::{dialog_description, dialog_footer, dialog_title},
        theme::UiTheme,
        toggle_group::{ToggleGroup, ToggleGroupItem},
    },
};

pub enum ConnectionEvent {
    Dismissed,
    /// Open Git Settings, to change a proxy or certificate setting.
    ShowGitSettings,
}

enum State {
    Checking,
    Done(Box<ConnectionReport>),
    Failed(SharedString),
}

pub struct ConnectionSheet {
    model: Entity<RepositoryModel>,
    remotes: Vec<String>,
    remote: String,
    state: State,
    show_log: bool,
    /// Counts checks, so an older one landing late is dropped.
    generation: u64,
    /// Stops the running check when another starts or the sheet closes.
    cancel: Option<bonsai_git::CancelToken>,
}

impl Drop for ConnectionSheet {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
    }
}

impl EventEmitter<ConnectionEvent> for ConnectionSheet {}

impl ConnectionSheet {
    pub fn new(
        model: Entity<RepositoryModel>,
        remote: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let snapshot = model.read(cx).snapshot();
        let remotes: Vec<String> =
            snapshot.map_or_default(|s| s.remotes.iter().map(|r| r.name.clone()).collect());
        // The current branch's upstream remote, as Pull would use.
        let upstream = snapshot
            .and_then(|s| s.branches.iter().find(|b| b.is_head))
            .and_then(|b| b.upstream.as_ref())
            .and_then(|tracking| {
                remotes
                    .iter()
                    .filter(|r| tracking.name.starts_with(&format!("{r}/")))
                    .max_by_key(|r| r.len())
                    .cloned()
            });
        let remote = remote
            .or(upstream)
            .or_else(|| remotes.iter().find(|r| *r == "origin").cloned())
            .or_else(|| remotes.first().cloned())
            .unwrap_or_default();
        let mut sheet = Self {
            model,
            remotes,
            remote,
            state: State::Checking,
            show_log: false,
            generation: 0,
            cancel: None,
        };
        sheet.check(cx);
        sheet
    }

    /// Reaches the chosen remote again.
    pub fn check(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        if self.remote.is_empty() {
            self.state = State::Failed("This repository has no remotes.".into());
            cx.notify();
            return;
        }
        self.state = State::Checking;
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        let cancel = bonsai_git::CancelToken::new();
        self.cancel = Some(cancel.clone());
        let repository = self.model.read(cx).repository().clone();
        let remote = self.remote.clone();
        let task =
            cx.background_spawn(async move { repository.check_connection(&remote, Some(cancel)) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.state = match result {
                    Ok(report) => State::Done(Box::new(report)),
                    Err(error) => State::Failed(error.to_string().into()),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn set_remote(&mut self, remote: String, cx: &mut Context<Self>) {
        if self.remote != remote {
            self.remote = remote;
            self.check(cx);
        }
    }

    #[must_use]
    pub fn report(&self) -> Option<&ConnectionReport> {
        match &self.state {
            State::Done(report) => Some(report),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_checking(&self) -> bool {
        matches!(self.state, State::Checking)
    }

    fn remote_picker(&self, cx: &mut Context<Self>) -> Option<ToggleGroup> {
        if self.remotes.len() < 2 || self.remotes.len() > 5 {
            return None;
        }
        let selected = self
            .remotes
            .iter()
            .position(|r| *r == self.remote)
            .map(|i| SharedString::from(i.to_string()));
        let mut group = ToggleGroup::new("connection.remote")
            .aria_label("Remote")
            .segmented(true)
            .value(selected);
        for (i, name) in self.remotes.iter().enumerate() {
            group = group.item(
                ToggleGroupItem::new(
                    SharedString::from(format!("connection.remote.{i}")),
                    i.to_string(),
                )
                .aria_label(name.clone())
                .child(name.clone()),
            );
        }
        let remotes = self.remotes.clone();
        let this = cx.entity().downgrade();
        Some(group.on_change(move |next, _, cx| {
            let Some(remote) = next
                .first()
                .and_then(|i| i.parse::<usize>().ok())
                .and_then(|i| remotes.get(i).cloned())
            else {
                return;
            };
            let _ = this.update(cx, |sheet, cx| sheet.set_remote(remote, cx));
        }))
    }

    fn summary(&self, theme: &UiTheme) -> gpui_kit::Div {
        let c = &theme.colors;
        let (icon, color, title, detail): (LucideIcon, _, String, String) = match &self.state {
            State::Checking => (
                LucideIcon::LoaderCircle,
                c.muted_foreground,
                format!("Reaching {}…", self.remote),
                "Listing its branches, as Fetch would.".to_owned(),
            ),
            State::Failed(error) => (
                LucideIcon::CircleX,
                c.destructive,
                "Bonsai couldn't check the connection".to_owned(),
                error.to_string(),
            ),
            State::Done(report) => {
                let place = report.host.clone().unwrap_or_else(|| report.remote.clone());
                match report.outcome {
                    Ok(branches) => (
                        LucideIcon::CircleCheck,
                        c.success,
                        if report.elapsed.as_millis() < 100 {
                            format!("Reached {place} in under 0.1 s")
                        } else {
                            format!("Reached {place} in {:.1} s", report.elapsed.as_secs_f32())
                        },
                        match branches {
                            0 => "It answered, and has no branches yet.".to_owned(),
                            1 => "It answered with 1 branch, so fetching works.".to_owned(),
                            n => format!("It answered with {n} branches, so fetching works."),
                        },
                    ),
                    Err(problem) => (
                        LucideIcon::CircleX,
                        c.destructive,
                        problem.title().to_owned(),
                        problem.advice(report.transport).to_owned(),
                    ),
                }
            }
        };
        div()
            .flex()
            .items_start()
            .gap(px(10.))
            .px(px(14.))
            .py(px(12.))
            .child(lucide(icon).size(px(18.)).flex_none().text_color(color))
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
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(title),
                    )
                    .child(div().text_xs().text_color(c.muted_foreground).child(detail)),
            )
    }

    fn details(&self, theme: &UiTheme) -> Vec<gpui_kit::Div> {
        let c = &theme.colors;
        let State::Done(report) = &self.state else {
            return Vec::new();
        };
        let line = |label: &str, value: String, color: Option<gpui_kit::Rgba>| {
            div()
                .flex()
                .gap(px(12.))
                .px(px(14.))
                .py(px(8.))
                .text_xs()
                .child(
                    div()
                        .w(px(130.))
                        .flex_none()
                        .text_color(c.muted_foreground)
                        .child(label.to_owned()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(theme.fonts.mono.clone())
                        .text_color(color.unwrap_or(c.foreground))
                        .child(value),
                )
        };
        let mut rows = vec![line("Address", report.url.clone(), None)];
        if let Some(configured) = &report.configured {
            rows.push(line("Written as", configured.clone(), None));
        }
        rows.push(line(
            "Connects with",
            match report.transport {
                Transport::Https => "HTTPS",
                Transport::Http => "HTTP, unencrypted",
                Transport::Ssh => "SSH",
                Transport::Local => "A folder on this Mac",
                Transport::Other => "Another protocol",
            }
            .to_owned(),
            (report.transport == Transport::Http).then_some(c.warning),
        ));
        for setting in &report.settings {
            rows.push(line(
                &setting.name,
                if setting.risky {
                    format!("{}  (certificate checks are off)", setting.value)
                } else {
                    setting.value.clone()
                },
                setting.risky.then_some(c.warning),
            ));
        }
        if report.settings.is_empty()
            && matches!(report.transport, Transport::Https | Transport::Http)
        {
            rows.push(line(
                "Proxy and certificates",
                "None. Git doesn't use the Mac's proxy settings.".to_owned(),
                None,
            ));
        }
        rows
    }
}

impl Render for ConnectionSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let picker = self.remote_picker(cx);
        let details = self.details(&theme);
        let log = self
            .report()
            .map(|report| report.log.clone())
            .filter(|log| !log.is_empty());
        let show_log = self.show_log;
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(dialog_title("connection.title", cx).child(format!("Check Connection to {}", self.remote)))
            .child(dialog_description("connection.description", cx).child(
                "Bonsai reaches the remote once, with Git's tracing on, and explains what stands in the way.",
            ))
            .when_some(picker, gpui_kit::ParentElement::child)
            .child(
                div()
                    .id("connection.body")
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .max_h(px(460.))
                    .overflow_y_scroll()
                    .child(
                        div()
                            .rounded(px(10.))
                            .border_1()
                            .border_color(c.border)
                            .child(self.summary(&theme)),
                    )
                    .when(!details.is_empty(), |this| {
                        this.child(SettingsSheet::section(
                            "What Git uses",
                            LucideIcon::Globe,
                            details,
                            &theme,
                        ))
                    })
                    .when_some(log, |this, log| {
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    Button::new("connection.log")
                                        .variant(ButtonVariant::Ghost)
                                        .size(ButtonSize::Sm)
                                        .label(if show_log { "Hide Git's Output" } else { "Show Git's Output" })
                                        .on_click(cx.listener(|sheet, _, _, cx| {
                                            sheet.show_log = !sheet.show_log;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("connection.copy")
                                        .variant(ButtonVariant::Ghost)
                                        .size(ButtonSize::Sm)
                                        .label("Copy")
                                        .on_click({
                                            let log = log.clone();
                                            move |_, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(log.clone()));
                                            }
                                        }),
                                ),
                        )
                        .when(show_log, |this| {
                            this.child(
                                div()
                                    .rounded(px(8.))
                                    .bg(c.muted)
                                    .p(px(10.))
                                    .text_xs()
                                    .font_family(theme.fonts.mono.clone())
                                    .child(log),
                            )
                        })
                    }),
            )
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("connection.settings")
                            .label("Git Settings…")
                            .variant(ButtonVariant::Ghost)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ConnectionEvent::ShowGitSettings))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("connection.again")
                            .label("Check Again")
                            .variant(ButtonVariant::Outline)
                            .disabled(self.is_checking())
                            .on_click(cx.listener(|sheet, _, _, cx| sheet.check(cx))),
                    )
                    .child(
                        Button::new("connection.done")
                            .label("Done")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ConnectionEvent::Dismissed))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use bonsai_git::{Git, Repository};
    use gpui_kit::TestAppContext;

    use super::*;

    #[gpui_kit::test]
    fn checks_the_chosen_remote(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let dir = tempfile::tempdir().unwrap();
        let git = Git::locate(None)
            .unwrap()
            .with_env("GIT_CONFIG_GLOBAL", "/dev/null")
            .with_env("GIT_CONFIG_NOSYSTEM", "1");
        let origin = dir.path().join("origin");
        Repository::init(&git, &origin, Some("main")).unwrap();
        let work = dir.path().join("work");
        let repository = Repository::init(&git, &work, Some("main")).unwrap();
        repository
            .add_remote("origin", origin.to_str().unwrap())
            .unwrap();
        repository
            .add_remote("gone", "/nowhere/at/all.git")
            .unwrap();
        let model = cx.new(|cx| RepositoryModel::new(repository.clone(), false, cx));
        cx.run_until_parked();
        let (sheet, cx) = cx.add_window_view(|_, cx| ConnectionSheet::new(model.clone(), None, cx));
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| {
            let report = sheet.report().expect("checked");
            assert_eq!(report.remote, "origin");
            assert_eq!(report.outcome, Ok(0));
        });
        sheet.update(cx, |sheet, cx| sheet.set_remote("gone".into(), cx));
        cx.run_until_parked();
        sheet.read_with(cx, |sheet, _| {
            assert_eq!(
                sheet.report().expect("checked").outcome,
                Err(bonsai_git::ConnectionProblem::NotFound)
            );
        });
    }
}
