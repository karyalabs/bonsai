//! Go to File (⌘P): a searchable list of the repository's files, changed
//! ones first, that opens the picked one in Files.

use std::path::{Path, PathBuf};

use gpui_icons::LucideIcon;
use gpui_kit::{AppContext as _, Context, IntoElement, Window};

use super::{Section, Workspace};
use crate::{
    commands,
    file_icon::file_icon,
    ui::{
        command::{CommandEvent, CommandItem, CommandState, command_dialog_popup},
        dialog::dialog_with,
    },
};

/// The rows for `files`: those in `changed` first, then the rest, each
/// labelled with its name and described by its folder. The whole path is
/// a keyword, so `src/ui` finds files by folder.
#[must_use]
pub fn file_items(files: &[PathBuf], changed: &[PathBuf]) -> Vec<CommandItem> {
    let item = |path: &Path, group: &'static str| {
        let text = path.to_string_lossy().into_owned();
        let name = path
            .file_name()
            .map_or_else(|| text.clone(), |n| n.to_string_lossy().into_owned());
        let folder = path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut item = CommandItem::new(text.clone(), name)
            .icon(file_icon(path))
            .group(group)
            .keywords([text]);
        if !folder.is_empty() {
            item = item.description(folder);
        }
        item
    };
    let mut items: Vec<CommandItem> = changed
        .iter()
        .map(|path| item(path, "Changed").icon(LucideIcon::FilePen))
        .collect();
    items.extend(
        files
            .iter()
            .filter(|path| !changed.contains(path))
            .map(|path| item(path, "Files")),
    );
    items
}

impl Workspace {
    /// Opens Go to File for the active repository, filling in every file
    /// once Git has listed them.
    pub fn show_file_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active).filter(|_| !self.welcome) else {
            return;
        };
        let model = tab.model.read(cx);
        let changed: Vec<PathBuf> = model
            .snapshot()
            .map(|snapshot| {
                snapshot
                    .changes
                    .iter()
                    .filter(|c| c.kind != bonsai_git::ChangeKind::Ignored)
                    .map(|c| c.path.clone())
                    .collect()
            })
            .unwrap_or_default();
        let repository = model.repository().clone();
        let files = tab.files.clone();
        let state = cx.new(|cx| {
            let mut state = CommandState::new(file_items(&[], &changed), window, cx);
            state.set_placeholder("Go to a file…", window, cx);
            state
        });
        let listing = cx.background_spawn(async move { repository.files_at(None) });
        let weak_state = state.downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(paths) = listing.await else { return };
            let _ = weak_state.update(cx, |state, cx| {
                state.set_items(file_items(&paths, &changed), cx);
            });
        })
        .detach();
        let handle = self.file_handle.clone();
        let subscription = cx.subscribe_in(
            &state,
            window,
            move |this, _, event: &CommandEvent, window, cx| match event {
                CommandEvent::Confirm(value) => {
                    handle.close(window, cx);
                    this.file_picker = None;
                    window.focus(&this.focus, cx);
                    let path = PathBuf::from(value.as_ref());
                    this.set_section(Section::Files, cx);
                    files.update(cx, |files, cx| files.show_path(&path, cx));
                    cx.notify();
                }
                CommandEvent::Cancel => {
                    handle.close(window, cx);
                    this.file_picker = None;
                    cx.notify();
                }
                CommandEvent::Query(_) => {}
            },
        );
        self.file_picker = Some((state, subscription));
        self.file_handle.open(window, cx);
        cx.notify();
    }

    pub(super) fn on_go_to_file(
        &mut self,
        _: &commands::GoToFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_file_picker(window, cx);
    }

    /// The open picker's list, for tests.
    #[must_use]
    pub fn file_picker(&self) -> Option<&gpui_kit::Entity<CommandState>> {
        self.file_picker.as_ref().map(|(state, _)| state)
    }

    pub(super) fn render_file_picker(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let state = self.file_picker.as_ref().map(|(state, _)| state.clone());
        let this = cx.entity().downgrade();
        dialog_with(
            "workspace.files",
            &self.file_handle,
            move |window, cx| {
                let state = state.expect("the picker is built before it opens");
                state.update(cx, |state, cx| state.focus(window, cx));
                command_dialog_popup("workspace.files.popup", &state, cx)
            },
            window,
            cx,
        )
        .on_cancel(move |_, _, cx| {
            let _ = this.update(cx, |this, cx| {
                this.file_picker = None;
                cx.notify();
            });
            true
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::file_items;

    #[test]
    fn changed_files_come_first_with_their_folder() {
        let files = ["README.md", "src/main.rs", "src/ui/app.rs"].map(PathBuf::from);
        let changed = [PathBuf::from("src/ui/app.rs")];
        let items = file_items(&files, &changed);
        let rows: Vec<(&str, &str, Option<&str>)> = items
            .iter()
            .map(|item| {
                (
                    item.value.as_ref(),
                    item.group.as_deref().unwrap_or_default(),
                    item.description.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("src/ui/app.rs", "Changed", Some("src/ui")),
                ("README.md", "Files", None),
                ("src/main.rs", "Files", Some("src")),
            ]
        );
        assert_eq!(items[0].label.as_ref(), "app.rs");
    }
}
