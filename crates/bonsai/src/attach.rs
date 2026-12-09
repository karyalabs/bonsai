//! Attaching files to a comment or description: a file from the picker,
//! dropped on the editor or pasted into it uploads to the host, which
//! answers with the Markdown that shows it. Meanwhile an "Uploading name…"
//! placeholder holds its place at the caret; the Markdown replaces it, or a
//! failed upload takes it out and says why.

use std::path::{Path, PathBuf};

use bonsai_providers::{AssetUpload, AttachTo, Provider};
use gpui_kit::{
    ClipboardEntry, ClipboardItem, Context, Entity, ImageFormat, PathPromptOptions, Task, Window,
};

use crate::{releases_view::file_size, ui::textarea::TextareaState};

/// Where uploads go: the host, the account's API credential, the repository
/// and the pull request or issue the text is for.
pub struct AttachSession {
    pub provider: Box<dyn Provider>,
    pub api: String,
    pub full_name: String,
    pub to: AttachTo,
}

/// How one upload ended.
pub struct Finished {
    /// The text that held the upload's place.
    pub placeholder: String,
    /// The Markdown that shows the file, or why it couldn't be attached.
    pub result: Result<String, String>,
}

/// The text that holds an upload's place, different from any already in
/// `text`.
#[must_use]
pub fn placeholder(name: &str, text: &str) -> String {
    // Brackets in the name would end the placeholder's own early.
    let name: String = name
        .chars()
        .map(|c| if matches!(c, '[' | ']') { '_' } else { c })
        .collect();
    let mut candidate = format!("[Uploading {name}…]()");
    let mut n = 2;
    while text.contains(&candidate) {
        candidate = format!("[Uploading {name} ({n})…]()");
        n += 1;
    }
    candidate
}

/// The name a file uploads under: its own.
#[must_use]
pub fn upload_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || "file".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Why a file of `size` bytes can't go to a host that takes `limit`.
#[must_use]
pub fn too_large(name: &str, size: u64, limit: Option<u64>) -> Option<String> {
    // Hosts give their limits in binary megabytes, as in "100 MB".
    const MIB: u64 = 1024 * 1024;
    let limit = limit?;
    let shown = |bytes: u64| {
        if bytes.is_multiple_of(MIB) {
            format!("{} MB", bytes / MIB)
        } else {
            file_size(bytes)
        }
    };
    (size > limit).then(|| {
        format!(
            "{name} is {}; the host takes files up to {}.",
            shown(size),
            shown(limit)
        )
    })
}

/// What a finished upload leaves in place of `placeholder` in `text`, and
/// where the caret (`caret`) moves to: `None` when the placeholder is gone,
/// as after the text was cleared.
#[must_use]
pub fn replaced(
    text: &str,
    placeholder: &str,
    with: &str,
    caret: std::ops::Range<usize>,
) -> Option<(String, std::ops::Range<usize>)> {
    let start = text.find(placeholder)?;
    let end = start + placeholder.len();
    let mut next = String::with_capacity(text.len() + with.len());
    next.push_str(&text[..start]);
    next.push_str(with);
    next.push_str(&text[end..]);
    let shift = |offset: usize| {
        if offset >= end {
            offset - placeholder.len() + with.len()
        } else if offset > start {
            start + with.len()
        } else {
            offset
        }
    };
    Some((next, shift(caret.start)..shift(caret.end)))
}

/// Puts `with` where `placeholder` is in the editor, keeping the caret where
/// it was in the text around it. Whether the placeholder was there.
pub fn finish_in<V: 'static>(
    editor: &Entity<TextareaState>,
    placeholder: &str,
    with: &str,
    window: &mut Window,
    cx: &mut Context<V>,
) -> bool {
    editor.update(cx, |input, cx| {
        let text = input.value().to_string();
        let caret = input.selected_range();
        let Some(start) = text.find(placeholder) else {
            return false;
        };
        let Some((_, after)) = replaced(&text, placeholder, with, caret) else {
            return false;
        };
        // Replaced as an edit, so Undo brings the placeholder back.
        input.set_selected_range(start..start + placeholder.len(), cx);
        input.replace(with.to_owned(), window, cx);
        input.set_selected_range(after, cx);
        true
    })
}

/// Files the clipboard holds: copied files, or an image (such as a
/// screenshot), written to a temporary file to upload. `None` when it holds
/// only text, which pastes as usual.
#[must_use]
pub fn pasted_files(item: &ClipboardItem) -> Option<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in item.entries() {
        match entry {
            ClipboardEntry::ExternalPaths(external) => {
                paths.extend(external.paths().iter().filter(|p| p.is_file()).cloned());
            }
            ClipboardEntry::Image(image) => {
                if let Some(path) = write_pasted(image.format, &image.bytes) {
                    paths.push(path);
                }
            }
            ClipboardEntry::String(_) => {}
        }
    }
    (!paths.is_empty()).then_some(paths)
}

/// The folder pasted images wait in until they've uploaded.
fn paste_dir() -> PathBuf {
    std::env::temp_dir().join(format!("bonsai-paste-{}", std::process::id()))
}

fn write_pasted(format: ImageFormat, bytes: &[u8]) -> Option<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let extension = match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Webp => "webp",
        ImageFormat::Gif => "gif",
        ImageFormat::Svg => "svg",
        ImageFormat::Bmp => "bmp",
        ImageFormat::Tiff => "tiff",
        _ => return None,
    };
    // The folder and file are the user's alone, and the file is new: a
    // shared temporary folder may hold a link someone left under the name.
    let dir = paste_dir().join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir).ok()?;
    let path = dir.join(format!("Pasted image.{extension}"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options
        .open(&path)
        .and_then(|mut file| std::io::Write::write_all(&mut file, bytes));
    if written.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    Some(path)
}

/// Whether `path` is a pasted image's temporary copy, removed once sent.
fn is_pasted(path: &Path) -> bool {
    path.starts_with(paste_dir())
}

/// Removes the temporary copies among `paths`: pasted images that won't be
/// sent after all.
pub fn discard(paths: &[PathBuf]) {
    for path in paths {
        drop(Pasted::of(path));
    }
}

/// A pasted image's temporary copy, removed when this drops: when its
/// upload ends, or is given up on because its view closed.
struct Pasted(Option<PathBuf>);

impl Pasted {
    fn of(path: &Path) -> Self {
        Self(is_pasted(path).then(|| path.parent().unwrap_or(path).to_path_buf()))
    }
}

impl Drop for Pasted {
    fn drop(&mut self) {
        if let Some(dir) = &self.0 {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Asks for files to attach, and runs `then` with them.
pub fn pick<V: 'static>(
    cx: &mut Context<V>,
    window: &mut Window,
    then: impl FnOnce(&mut V, Vec<PathBuf>, &mut Window, &mut Context<V>) + 'static,
) -> Task<()> {
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: Some("Attach".into()),
    });
    cx.spawn_in(window, async move |this, cx| {
        let Ok(Ok(Some(paths))) = paths.await else {
            return;
        };
        let _ = this.update_in(cx, |this, window, cx| then(this, paths, window, cx));
    })
}

/// Uploads `paths` for the text in `editor`: each gets a placeholder at
/// the caret now, and `finish` runs as each upload ends. Files the host
/// can't take, or that can't be read, are named in the returned error and
/// not sent.
pub fn upload<V: 'static>(
    editor: &Entity<TextareaState>,
    session: AttachSession,
    paths: Vec<PathBuf>,
    window: &mut Window,
    cx: &mut Context<V>,
    finish: impl Fn(&mut V, Finished, &mut Window, &mut Context<V>) + Clone + 'static,
) -> (Vec<Task<()>>, Option<String>) {
    let limit = session.provider.attachment_limit();
    let mut errors = Vec::new();
    let mut files = Vec::new();
    for path in paths {
        let name = upload_name(&path);
        let refused = match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => too_large(&name, meta.len(), limit),
            Ok(_) => Some(format!("{name} is a folder, not a file.")),
            Err(error) => Some(format!("Couldn't read {name}: {error}")),
        };
        let Some(error) = refused else {
            files.push((name, path));
            continue;
        };
        errors.push(error);
        // Not sent: a pasted image's copy has no more use.
        discard(&[path]);
    }
    let session = std::rc::Rc::new(session);
    let mut tasks = Vec::new();
    let count = files.len();
    for (i, (name, path)) in files.into_iter().enumerate() {
        let text = editor.read(cx).value().to_string();
        let held = placeholder(&name, &text);
        // Several files go one to a line.
        let inserted = if count > 1 && i + 1 < count {
            format!("{held}\n")
        } else {
            held.clone()
        };
        editor.update(cx, |input, cx| input.replace(inserted, window, cx));
        let pasted = Pasted::of(&path);
        let upload = AssetUpload {
            content_type: crate::releases_view::content_type(&name).to_owned(),
            name: name.clone(),
            path,
        };
        let session = session.clone();
        let sending = async move {
            session
                .provider
                .upload_attachment(&session.api, &session.full_name, session.to, upload)
                .await
        };
        let finish = finish.clone();
        tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = sending.await;
            drop(pasted);
            let finished = Finished {
                placeholder: held,
                result: result.map_err(|error| format!("Couldn't attach {name}: {error}")),
            };
            let _ = this.update_in(cx, |this, window, cx| finish(this, finished, window, cx));
        }));
    }
    let error = (!errors.is_empty()).then(|| errors.join(" "));
    (tasks, error)
}

/// The paperclip that opens the file picker, labeled "Uploading…" while
/// any upload for the text is under way.
pub fn button(
    id: &'static str,
    uploading: usize,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
    cx: &gpui_kit::App,
) -> gpui_kit::AnyElement {
    use gpui_icons::{LucideIcon, lucide};
    use gpui_kit::{
        InteractiveElement as _, IntoElement as _, ParentElement as _,
        StatefulInteractiveElement as _, Styled as _,
    };

    use crate::ui::button::{Button, ButtonSize, ButtonVariant};
    let muted = crate::ui::theme::UiTheme::read(cx).colors.muted_foreground;
    gpui_kit::div()
        .id((id, 0usize))
        .tooltip(|_, cx| {
            crate::ui::tooltip::text_tooltip(
                "Attach images or files: pick them, drop them on the text or paste them".into(),
                cx,
            )
        })
        .child(
            Button::new(id)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .child(
                    lucide(LucideIcon::Paperclip)
                        .size(gpui_kit::px(14.))
                        .text_color(muted),
                )
                .label(match uploading {
                    0 => "Attach".to_owned(),
                    1 => "Uploading…".to_owned(),
                    n => format!("Uploading {n}…"),
                })
                .on_click(on_click),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_unique_and_replaced_in_place() {
        let first = placeholder("shot.png", "");
        assert_eq!(first, "[Uploading shot.png…]()");
        let text = format!("See {first} here");
        assert_eq!(
            placeholder("shot.png", &text),
            "[Uploading shot.png (2)…]()"
        );
        assert_eq!(placeholder("a[1].png", ""), "[Uploading a_1_.png…]()");
        // The caret after it moves with the text; one before stays.
        let (next, caret) = replaced(&text, &first, "![shot.png](u)", 26..26).unwrap();
        assert_eq!(next, "See ![shot.png](u) here");
        assert_eq!(caret, 18..18);
        let (_, caret) = replaced(&text, &first, "![shot.png](u)", 1..1).unwrap();
        assert_eq!(caret, 1..1);
        // A failed upload takes it out.
        let (next, caret) = replaced(&text, &first, "", 10..10).unwrap();
        assert_eq!((next.as_str(), caret), ("See  here", 4..4));
        assert!(replaced("cleared", &first, "x", 0..0).is_none());
    }

    #[test]
    fn files_over_the_hosts_limit_are_refused() {
        assert!(too_large("a.png", 10, None).is_none());
        assert!(too_large("a.png", 100, Some(100)).is_none());
        let error = too_large("big.mov", 150 * 1024 * 1024, Some(100 * 1024 * 1024)).unwrap();
        assert_eq!(
            error,
            "big.mov is 150 MB; the host takes files up to 100 MB."
        );
        assert_eq!(upload_name(Path::new("/tmp/x/shot 1.png")), "shot 1.png");
    }
}
