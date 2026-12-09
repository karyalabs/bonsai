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
    let reading = fetch(url, cx);
    let cache = &mut cx.default_global::<ImageCache>().0;
    if cache.len() >= REMEMBERED {
        cache.retain(|_, entry| matches!(entry, Entry::Loading));
    }
    let Some(reading) = reading else {
        cache.insert(url.to_owned(), Entry::Failed);
        return None;
    };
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

/// The image `bytes` hold, by their first bytes, when it is one that is
/// safe to decode: the bytes come from whoever wrote the comment.
fn image(bytes: Vec<u8>) -> Option<Image> {
    let format = format(&bytes)?;
    decodes_small(format, &bytes).then(|| Image::from_bytes(format, bytes))
}

/// The most memory an image's pixels may take once decoded, all of an
/// animation's frames together: four 5K screenshots' worth.
const MAX_DECODED_BYTES: u64 = 256 * 1024 * 1024;

/// The longest side an image may have, in pixels.
const MAX_SIDE: u32 = 16_384;

/// The largest SVG that is drawn: it is text, parsed whole.
const MAX_SVG_BYTES: usize = 2 * 1024 * 1024;

/// Whether decoding `bytes` takes a reasonable amount of memory. A few
/// kilobytes can say they are an image of a billion pixels, or thousands
/// of frames, all of which are decoded at once to be shown; such an image
/// shows as a link.
fn decodes_small(format: ImageFormat, bytes: &[u8]) -> bool {
    let kind = match format {
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Gif => image::ImageFormat::Gif,
        ImageFormat::Webp => image::ImageFormat::WebP,
        ImageFormat::Bmp => image::ImageFormat::Bmp,
        ImageFormat::Tiff => image::ImageFormat::Tiff,
        // Drawn at 8192 pixels a side at most, whatever size it claims.
        ImageFormat::Svg => return bytes.len() <= MAX_SVG_BYTES,
        _ => return false,
    };
    let Ok((width, height)) =
        image::ImageReader::with_format(std::io::Cursor::new(bytes), kind).into_dimensions()
    else {
        return false;
    };
    let frames = match format {
        ImageFormat::Gif => gif_frames(bytes),
        ImageFormat::Webp => webp_frames(bytes),
        _ => 1,
    };
    width <= MAX_SIDE
        && height <= MAX_SIDE
        && u64::from(width) * u64::from(height) * 4 * frames.max(1) <= MAX_DECODED_BYTES
}

/// How many frames a GIF holds: its image descriptors, counted without
/// decoding any. A file that can't be walked counts as too many.
fn gif_frames(bytes: &[u8]) -> u64 {
    // A color table's length in bytes, from the packed field that has it.
    let table = |packed: u8| {
        if packed & 0x80 == 0 {
            0
        } else {
            3 * (1usize << ((packed & 7) + 1))
        }
    };
    // Skips data sub-blocks, each a length byte and that many bytes, up to
    // the empty one that ends them.
    let skip_blocks = |mut at: usize| loop {
        let len = usize::from(*bytes.get(at)?);
        at += 1 + len;
        if len == 0 {
            return Some(at);
        }
    };
    let walk = || {
        let mut at = 13 + table(*bytes.get(10)?);
        let mut frames = 0u64;
        loop {
            match *bytes.get(at)? {
                // An image: its descriptor, color table and code size.
                0x2c => {
                    frames += 1;
                    at = skip_blocks(at + 10 + table(*bytes.get(at + 9)?) + 1)?;
                }
                // An extension: its label, then data.
                0x21 => at = skip_blocks(at + 2)?,
                0x3b => return Some(frames),
                _ => return None,
            }
        }
    };
    walk().unwrap_or(u64::MAX)
}

/// How many frames a WebP holds: its `ANMF` chunks, or one.
fn webp_frames(bytes: &[u8]) -> u64 {
    let mut at = 12;
    let mut frames = 0u64;
    while let Some(header) = bytes.get(at..at + 8) {
        if &header[..4] == b"ANMF" {
            frames += 1;
        }
        let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        // Chunks are padded to an even length.
        at = at
            .saturating_add(8)
            .saturating_add(len)
            .saturating_add(len & 1);
    }
    frames.max(1)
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
    fn images_that_would_decode_huge_are_not_shown() {
        // A real screenshot is shown.
        let shot = include_bytes!("../../../docs/screenshots/attach-images.png");
        assert!(image(shot.to_vec()).is_some());
        // A bitmap's header alone says how large it is.
        let bmp = |width: i32, height: i32| {
            let mut bytes = b"BM".to_vec();
            bytes.extend([0; 8]);
            bytes.extend(54u32.to_le_bytes());
            bytes.extend(40u32.to_le_bytes());
            bytes.extend(width.to_le_bytes());
            bytes.extend(height.to_le_bytes());
            bytes.extend([1, 0, 24, 0]);
            bytes.extend([0; 24]);
            bytes
        };
        assert!(decodes_small(ImageFormat::Bmp, &bmp(2880, 1800)));
        assert!(!decodes_small(ImageFormat::Bmp, &bmp(16_000, 16_000)));
        assert!(!decodes_small(ImageFormat::Bmp, &bmp(20_000, 10)));
        assert!(!decodes_small(
            ImageFormat::Png,
            b"\x89PNG\r\n\x1a\nnot one"
        ));
        // A GIF of `frames` tiny frames on a canvas of `side` pixels.
        let gif = |side: u16, frames: usize| {
            let mut bytes = b"GIF89a".to_vec();
            bytes.extend(side.to_le_bytes());
            bytes.extend(side.to_le_bytes());
            // A two-color table.
            bytes.extend([0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
            for _ in 0..frames {
                // A delay, then a 1 by 1 image.
                bytes.extend([0x21, 0xf9, 4, 0, 1, 0, 0, 0]);
                bytes.extend([0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0]);
            }
            bytes.push(0x3b);
            bytes
        };
        assert_eq!(gif_frames(&gif(100, 3)), 3);
        assert!(decodes_small(ImageFormat::Gif, &gif(100, 3)));
        // 500 frames of 4000 by 4000 would be 32 GB, from 12 KB.
        assert!(!decodes_small(ImageFormat::Gif, &gif(4000, 500)));
        assert_eq!(gif_frames(b"GIF89a\x01\0\x01\0\0\0\0\x2c"), u64::MAX);
        let mut webp = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0".to_vec();
        webp.extend([0; 10]);
        for _ in 0..2 {
            webp.extend(b"ANMF\x03\0\0\0abc\0");
        }
        assert_eq!(webp_frames(&webp), 2);
        assert!(decodes_small(ImageFormat::Svg, b"<svg/>"));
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
