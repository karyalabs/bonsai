//! Images in a pull request's or issue's Markdown: each is read once, when
//! it is first shown, through the provider, which reads only the host's
//! own uploads (with the account's sign-in where they need it). Until then,
//! and for an image from anywhere else or one that couldn't be read, its
//! alt text shows in a frame that opens the image in the browser. Images
//! show at most 360 by 200 points, as the Markdown view sizes them.

use std::{collections::HashMap, sync::Arc};

use bonsai_providers::BoxFuture;
use gpui_kit::{App, Global, Image, ImageFormat, ImageSource};

use crate::ui::markdown::MarkdownImages;

/// What is known of each image, by URL.
#[derive(Default)]
struct ImageCache(HashMap<String, Entry>);

impl Global for ImageCache {}

enum Entry {
    Loading,
    Ready(Arc<Image>),
    /// From another host, unreadable, or not an image: a link.
    Failed,
}

/// The most images remembered, so a long session doesn't hold every one.
const REMEMBERED: usize = 200;

/// Reads an image's bytes, or `None` when it isn't to be read at all.
pub type Fetch =
    Arc<dyn Fn(&str, &App) -> Option<BoxFuture<'static, Result<Vec<u8>, String>>> + Send + Sync>;

/// The Markdown plugin that shows images read through `fetch`.
pub fn images(fetch: Fetch) -> MarkdownImages {
    MarkdownImages::new(move |url, _window, cx| resolve(url, &fetch, cx))
        .on_click(|url, _, cx| cx.open_url(url))
}

fn resolve(url: &str, fetch: &Fetch, cx: &mut App) -> Option<ImageSource> {
    match cx.default_global::<ImageCache>().0.get(url) {
        Some(Entry::Ready(image)) => return Some(ImageSource::Image(image.clone())),
        Some(Entry::Loading | Entry::Failed) => return None,
        None => {}
    }
    let Some(reading) = fetch(url, cx) else {
        cx.default_global::<ImageCache>()
            .0
            .insert(url.to_owned(), Entry::Failed);
        return None;
    };
    let cache = &mut cx.default_global::<ImageCache>().0;
    if cache.len() >= REMEMBERED {
        cache.retain(|_, entry| matches!(entry, Entry::Loading));
    }
    cache.insert(url.to_owned(), Entry::Loading);
    let url = url.to_owned();
    cx.spawn(async move |cx| {
        let entry = match reading.await.ok().and_then(image) {
            Some(image) => Entry::Ready(Arc::new(image)),
            None => Entry::Failed,
        };
        cx.update(|cx| {
            cx.default_global::<ImageCache>().0.insert(url, entry);
            cx.refresh_windows();
        });
    })
    .detach();
    None
}

/// The image `bytes` hold, by their first bytes.
fn image(bytes: Vec<u8>) -> Option<Image> {
    let format = format(&bytes)?;
    Some(Image::from_bytes(format, bytes))
}

fn format(bytes: &[u8]) -> Option<ImageFormat> {
    let start = |magic: &[u8]| bytes.starts_with(magic);
    if start(b"\x89PNG\r\n\x1a\n") {
        Some(ImageFormat::Png)
    } else if start(b"\xff\xd8\xff") {
        Some(ImageFormat::Jpeg)
    } else if start(b"GIF87a") || start(b"GIF89a") {
        Some(ImageFormat::Gif)
    } else if start(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some(ImageFormat::Webp)
    } else if start(b"BM") {
        Some(ImageFormat::Bmp)
    } else if start(b"II*\0") || start(b"MM\0*") {
        Some(ImageFormat::Tiff)
    } else {
        // SVG is text: an `<svg` element near the start.
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_ascii_lowercase();
        let text = head.trim_start_matches('\u{feff}').trim_start();
        (text.starts_with("<svg") || (text.starts_with("<?xml") && head.contains("<svg")))
            .then_some(ImageFormat::Svg)
    }
}

/// Markdown whose images (`![alt](/uploads/…)`) are relative to the
/// repository's page, as GitLab's uploads are, made absolute under `home`,
/// so they can be read and opened.
#[must_use]
pub fn absolute_uploads(markdown: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    markdown
        .replace("](/uploads/", &format!("]({home}/uploads/"))
        .replace("](</uploads/", &format!("](<{home}/uploads/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_images_by_their_first_bytes() {
        assert_eq!(format(b"\x89PNG\r\n\x1a\n...."), Some(ImageFormat::Png));
        assert_eq!(format(b"\xff\xd8\xff\xe0"), Some(ImageFormat::Jpeg));
        assert_eq!(format(b"GIF89a"), Some(ImageFormat::Gif));
        assert_eq!(format(b"RIFF\0\0\0\0WEBPVP8 "), Some(ImageFormat::Webp));
        assert_eq!(
            format(b"<?xml version=\"1.0\"?>\n<svg xmlns=\"\"/>"),
            Some(ImageFormat::Svg)
        );
        // A sign-in page is not an image.
        assert_eq!(format(b"<!DOCTYPE html><html>"), None);
        assert_eq!(format(b""), None);
    }

    #[test]
    fn gitlab_uploads_become_absolute() {
        assert_eq!(
            absolute_uploads(
                "See ![shot](/uploads/66db/shot.png) and [log](/uploads/1/a.txt), not [x](/other)",
                "https://gitlab.com/ada/engine/"
            ),
            "See ![shot](https://gitlab.com/ada/engine/uploads/66db/shot.png) and [log](https://gitlab.com/ada/engine/uploads/1/a.txt), not [x](/other)"
        );
    }
}
