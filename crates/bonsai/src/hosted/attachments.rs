//! Attaching files to a comment, and showing Markdown with its images.

use std::{path::PathBuf, sync::Arc};

use bonsai_providers::{AttachTo, ProviderKind};
use gpui_kit::{AnyElement, App, Context, Entity, IntoElement, SharedString, Window};

use crate::{accounts::account_provider, ui::markdown::markdown};

use super::{
    Availability, HostedEvent, HostedView, link_references, link_work_items, reference_in,
};

impl HostedView {
    /// Reads an image a comment shows through the provider, which reads
    /// only the host's own.
    fn image_fetch(view: &Entity<Self>) -> crate::markdown_images::Fetch {
        let view = view.downgrade();
        Arc::new(move |url, cx| {
            let (target, api, provider) = view.upgrade()?.read(cx).session().ok()?;
            let url = url.to_owned();
            Some(Box::pin(async move {
                provider
                    .fetch_image(&api, &target.full_name, &url)
                    .await
                    .map_err(|error| error.to_string())
            }))
        })
    }

    /// Markdown from the host, with its `#12` references, and links to
    /// the repository's pull requests and issues, opening in Bonsai.
    pub(super) fn rich_text(
        view: &Entity<Self>,
        id: SharedString,
        body: &str,
        cx: &App,
    ) -> AnyElement {
        let this = view.read(cx);
        let images = crate::markdown_images::images(Self::image_fetch(view));
        let Some(home) = this.reference_home() else {
            return markdown(id, body.to_owned(), cx)
                .plugin(images)
                .into_any_element();
        };
        let open = view.clone();
        let text = match this.provider_kind() {
            // `#12` is a work item, which Issues shows.
            Some(ProviderKind::AzureDevOps) => link_work_items(body, &home),
            // Uploads are linked from the project's page.
            Some(ProviderKind::GitLab) => link_references(
                &crate::markdown_images::absolute_uploads(body, &home),
                &home,
                true,
            ),
            _ => link_references(body, &home, false),
        };
        markdown(id, text, cx)
            .plugin(images)
            .on_link_click(move |url, _, _, cx| match reference_in(url, &home) {
                Some((number, pull)) => open.update(cx, |_, cx| {
                    cx.emit(HostedEvent::ShowReference { number, pull });
                }),
                None => cx.open_url(url),
            })
            .into_any_element()
    }

    /// Whether files can be attached to the selected item's comment, asked
    /// without reading the account's token, since it is shown on every
    /// frame.
    #[must_use]
    pub fn can_attach(&self) -> bool {
        let (Availability::Ready(target), Some(number)) = (&self.availability, self.selected)
        else {
            return false;
        };
        account_provider(&target.connected.account, self.env.client.clone())
            .can_upload_attachments(AttachTo::Item(self.item_kind(), number))
    }

    /// The files being attached to item `number`'s comment.
    #[must_use]
    pub fn attaching(&self, number: u64) -> usize {
        self.attaching.get(&number).copied().unwrap_or(0)
    }

    /// Asks for files to attach to the selected item's comment.
    pub fn pick_attachments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = crate::attach::pick(cx, window, Self::attach_files);
        self.tasks.push(task);
    }

    /// Uploads files for the selected item's comment, each at the caret.
    pub fn attach_files(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(number), Some(composer)) = (self.selected, self.composer.clone()) else {
            crate::attach::discard(&paths);
            return;
        };
        if !self.can_attach() {
            crate::attach::discard(&paths);
            return;
        }
        // The composer holds this item's comment before anything goes in.
        self.swap_unsent(window, cx);
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                crate::attach::discard(&paths);
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        let session = crate::attach::AttachSession {
            provider,
            api,
            full_name: target.full_name,
            to: AttachTo::Item(self.item_kind(), number),
        };
        let (tasks, error) = crate::attach::upload(
            &composer,
            session,
            paths,
            window,
            cx,
            move |this, done, window, cx| {
                this.attached(number, done, window, cx);
            },
        );
        *self.attaching.entry(number).or_default() += tasks.len();
        self.tasks.extend(tasks);
        self.action_error = error.map(|error| (number, error.into()));
        composer.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// Puts an upload's Markdown where its placeholder is in item
    /// `number`'s comment, in the composer or set aside, or takes the
    /// placeholder out and says why it failed.
    pub(super) fn attached(
        &mut self,
        number: u64,
        finished: crate::attach::Finished,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(count) = self.attaching.get_mut(&number) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.attaching.remove(&number);
            }
        }
        let with = match &finished.result {
            Ok(markdown) => markdown.clone(),
            Err(error) => {
                self.action_error = Some((number, error.clone().into()));
                String::new()
            }
        };
        let in_composer = self.composer_for == Some(number)
            && self.composer.clone().is_some_and(|composer| {
                crate::attach::finish_in(&composer, &finished.placeholder, &with, window, cx)
            });
        if !in_composer
            && let Some(text) = self.unsent.get_mut(&number)
            && let Some((next, _)) =
                crate::attach::replaced(text, &finished.placeholder, &with, 0..0)
        {
            *text = next;
            self.keep_unsent_now(number, cx);
        }
        cx.notify();
    }
}
