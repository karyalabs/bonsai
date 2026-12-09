//! The Releases view: the hosted repository's releases, newest first, with
//! each one's notes and files, and a button to delete one.

use bonsai_providers::Release;
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AnyElement, App, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled, Task,
    Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    activity_panel::ago,
    hosted::{HostedEnv, parse_time, read_session},
    repository::RepositoryModel,
    ui::{
        button::{Button, ButtonSize, ButtonVariant},
        markdown::markdown,
        theme::UiTheme,
    },
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Status {
    Loading,
    Ready,
    /// Why releases can't be shown here.
    Unavailable(SharedString),
    Failed(SharedString),
}

pub struct ReleasesView {
    model: Entity<RepositoryModel>,
    env: HostedEnv,
    releases: Vec<Release>,
    status: Status,
    /// The selected release, by its tag.
    selected: Option<String>,
    /// Asking whether to delete the selected release.
    confirming: bool,
    deleting: bool,
    notice: Option<(bool, SharedString)>,
    task: Option<Task<()>>,
    delete_task: Option<Task<()>>,
}

impl ReleasesView {
    #[must_use]
    pub fn new(model: Entity<RepositoryModel>, env: HostedEnv) -> Self {
        Self {
            model,
            env,
            releases: Vec::new(),
            status: Status::Loading,
            selected: None,
            confirming: false,
            deleting: false,
            notice: None,
            task: None,
            delete_task: None,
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
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = provider.releases(&api, &full_name).await;
            let _ = this.update(cx, |this, cx| {
                this.task = None;
                match result {
                    Ok(releases) => {
                        this.releases = releases;
                        this.status = Status::Ready;
                        if this.selected().is_none() {
                            this.selected = this.releases.first().map(|r| r.tag.clone());
                        }
                    }
                    Err(error) => this.status = Status::Failed(error.to_string().into()),
                }
                cx.notify();
            });
        }));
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
                this.confirming = false;
                this.delete_task = None;
                match result {
                    Ok(()) => {
                        this.releases.retain(|r| r.tag != release.tag);
                        this.selected = this.releases.first().map(|r| r.tag.clone());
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

    /// The selected release's notes and files.
    pub fn render_detail(view: &Entity<Self>, cx: &mut App) -> AnyElement {
        let entity = view.clone();
        view.update(cx, |this, cx| {
            let theme = UiTheme::read(cx).clone();
            let c = &theme.colors;
            let notice = this.notice.clone();
            let Some(release) = this.selected().cloned() else {
                let detail = notice.map_or_else(
                    || "Pick a release to see its notes and files.".to_owned(),
                    |(_, text)| text.to_string(),
                );
                return Self::placeholder(LucideIcon::Package, "No release selected", &detail, cx);
            };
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
                        Button::new("releases.delete")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .label("Delete Release…")
                            .on_click(move |_, _, cx| {
                                ask.update(cx, |this, cx| this.confirm_delete(true, cx));
                            }),
                    )
            };
            let mut assets = div().flex().flex_col().gap(px(2.));
            for (index, asset) in release.assets.iter().enumerate() {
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
                assets = assets.child(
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
                        ),
                );
            }
            let has_assets = !release.assets.is_empty();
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
                .id("releases.detail")
                .size_full()
                .overflow_y_scroll()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(16.))
                        .p(px(20.))
                        .max_w(px(760.))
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
                                .children(badges(&release, latest, cx)),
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
                        .when(has_assets, |this| {
                            this.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                            .child("Files"),
                                    )
                                    .child(assets),
                            )
                        })
                        .child(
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
                                .child(notes),
                        ),
                )
                .into_any_element()
        })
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
                let mut list = div()
                    .id("releases.list")
                    .size_full()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .py(px(4.));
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
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child("Releases"),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(toolbar)
            .child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::file_size;

    #[test]
    fn says_file_sizes() {
        assert_eq!(file_size(512), "512 B");
        assert_eq!(file_size(4_200_000), "4.2 MB");
        assert_eq!(file_size(1_500), "1.5 KB");
        assert_eq!(file_size(2_000_000_000), "2.0 GB");
    }
}
