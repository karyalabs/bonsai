//! The conflict resolver: a conflicted file's marked regions one at a time,
//! each kept from the current side, the incoming side, both or neither,
//! then saved and marked resolved.

use std::{collections::HashMap, path::PathBuf};

use bonsai_git::{ConflictKind, Resolution, Segment, Side, side_name};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled, Task, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    repository::{RepositoryEvent, RepositoryModel, UndoHints},
    ui::{
        CodeText as _,
        button::{Button, ButtonSize, ButtonVariant},
        input::{Textarea, TextareaState},
        menu::{Menu, MenuItem, MenuState},
        theme::UiTheme,
        tooltip::text_tooltip,
    },
    workspace::title_bar::ghost_trigger,
};

/// An operation that may leave a line for its notice once it finishes,
/// such as a submodule whose checkout was left as it was.
#[derive(Clone)]
pub struct NoteAfter {
    pub operation: SharedString,
    pub slot: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl NoteAfter {
    #[must_use]
    pub fn new(operation: &str) -> Self {
        Self {
            operation: operation.to_owned().into(),
            slot: std::sync::Arc::default(),
        }
    }

    /// Sets the line, when there is one.
    fn set(&self, line: Option<String>) {
        if let Some(line) = line
            && let Ok(mut slot) = self.slot.lock()
        {
            *slot = Some(line);
        }
    }
}

impl std::fmt::Debug for NoteAfter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("NoteAfter").field(&self.operation).finish()
    }
}

/// The same operation's slot.
impl PartialEq for NoteAfter {
    fn eq(&self, other: &Self) -> bool {
        self.operation == other.operation && std::sync::Arc::ptr_eq(&self.slot, &other.slot)
    }
}

impl Eq for NoteAfter {}

impl gpui_kit::EventEmitter<NoteAfter> for ConflictView {}

/// Unchanged lines shown on each side of a conflict before the rest fold.
const CONTEXT: usize = 3;

/// Conflicts and how each is to be resolved, in file order.
type Choices = Vec<(bonsai_git::Conflict, Option<Resolution>)>;

fn conflicts_in(segments: &[Segment]) -> impl Iterator<Item = &bonsai_git::Conflict> {
    segments.iter().filter_map(|segment| match segment {
        Segment::Conflict(conflict) => Some(conflict),
        Segment::Common(_) => None,
    })
}

/// Where each of `choices`' conflicts is in `conflicts`. Of several that read
/// the same, the first is the first and so on; when their number changed
/// there is no telling which is which, so none is matched.
fn match_up(choices: &Choices, conflicts: &[&bonsai_git::Conflict]) -> Vec<Option<usize>> {
    let same = |conflict: &bonsai_git::Conflict| -> Vec<usize> {
        (0..conflicts.len())
            .filter(|at| conflicts[*at] == conflict)
            .collect()
    };
    choices
        .iter()
        .enumerate()
        .map(|(index, (conflict, _))| {
            let places = same(conflict);
            let twins = choices.iter().filter(|(c, _)| c == conflict).count();
            let before = choices[..index]
                .iter()
                .filter(|(c, _)| c == conflict)
                .count();
            (places.len() == twins).then(|| places[before])
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Loading,
    /// The file's regions; no conflicts means the markers are gone or the
    /// conflict isn't about the text.
    Ready(Vec<Segment>),
    /// A submodule both sides moved to different commits.
    Submodule(Box<bonsai_git::SubmoduleConflict>),
    Failed(SharedString),
}

pub struct ConflictView {
    model: Entity<RepositoryModel>,
    path: Option<PathBuf>,
    kind: Option<ConflictKind>,
    status: Status,
    /// Each conflict's chosen resolution, in file order.
    resolutions: Vec<Option<Resolution>>,
    /// Each conflict's "more" menu.
    menus: Vec<Entity<MenuState>>,
    /// Whether the detail pane shows the resolver instead of the diff.
    shown: bool,
    /// The conflict being edited by hand, and its text.
    editing: Option<(usize, Entity<TextareaState>)>,
    /// Why the edited text can't be used yet.
    edit_error: Option<SharedString>,
    /// Whether Git filled the file in from a resolution it remembered.
    remembered: bool,
    /// Choices made in other files and not saved yet.
    aside: HashMap<PathBuf, Choices>,
    /// The save under way, its file, and the choices it writes.
    saving: Option<(SharedString, PathBuf, Choices)>,
    load: Option<Task<()>>,
}

impl ConflictView {
    #[must_use]
    pub fn new(model: Entity<RepositoryModel>, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&model, |this, _, event, cx| {
            this.on_repository_event(event, cx);
        })
        .detach();
        Self {
            model,
            path: None,
            kind: None,
            status: Status::Idle,
            resolutions: Vec::new(),
            menus: Vec::new(),
            shown: false,
            editing: None,
            edit_error: None,
            remembered: false,
            aside: HashMap::new(),
            saving: None,
            load: None,
        }
    }

    #[must_use]
    pub fn path(&self) -> Option<&PathBuf> {
        self.path.as_ref()
    }

    #[must_use]
    pub fn status(&self) -> &Status {
        &self.status
    }

    #[must_use]
    pub fn resolutions(&self) -> &[Option<Resolution>] {
        &self.resolutions
    }

    /// How many conflicts the file has.
    #[must_use]
    pub fn conflicts(&self) -> usize {
        match &self.status {
            Status::Ready(segments) => conflicts_in(segments).count(),
            _ => 0,
        }
    }

    #[must_use]
    pub fn resolved(&self) -> usize {
        self.resolutions.iter().flatten().count()
    }

    #[must_use]
    pub fn is_shown(&self) -> bool {
        self.shown
    }

    /// Gives the detail pane back to the diff.
    pub fn hide(&mut self) {
        self.shown = false;
    }

    /// Shows the conflicted file at `path`, reading it again.
    pub fn show(&mut self, path: PathBuf, kind: ConflictKind, cx: &mut Context<Self>) {
        self.shown = true;
        if self.path.as_ref() != Some(&path) {
            // Text being typed is a choice too.
            self.finish_edit(cx);
            self.editing = None;
            self.edit_error = None;
            self.set_choices_aside();
            self.path = Some(path);
            self.status = Status::Loading;
            self.resolutions.clear();
        }
        self.kind = Some(kind);
        self.read(true, cx);
        cx.notify();
    }

    /// Keeps the choices made in this file and not saved, for when it's
    /// shown again.
    fn set_choices_aside(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let choices = self.choices();
        if choices.iter().any(|(_, choice)| choice.is_some()) {
            let waiting = self.aside.entry(path).or_default();
            waiting.retain(|(conflict, _)| !choices.iter().any(|(c, _)| c == conflict));
            waiting.extend(choices);
        }
    }

    /// Each conflict on screen and its choice.
    fn choices(&self) -> Choices {
        let Status::Ready(segments) = &self.status else {
            return Vec::new();
        };
        conflicts_in(segments)
            .cloned()
            .zip(self.resolutions.iter().cloned())
            .collect()
    }

    /// The repository changed: another commit of a rebase may have stopped
    /// on this file, or it was edited elsewhere.
    fn on_repository_event(&mut self, event: &RepositoryEvent, cx: &mut Context<Self>) {
        if let RepositoryEvent::OperationFinished { name, error, .. } = event
            && self
                .saving
                .as_ref()
                .is_some_and(|(saving, ..)| saving == name)
            && let Some((_, path, choices)) = self.saving.take()
            && error.is_some()
        {
            // Nothing was written, so the choices are still to be saved.
            self.aside.insert(path, choices);
        }
        // A running operation is still writing; it ends with an event.
        let model = self.model.read(cx);
        if !self.shown || model.running().is_some() {
            return;
        }
        let kind = self.path.as_ref().and_then(|path| {
            model
                .snapshot()?
                .changes
                .iter()
                .find_map(|change| match change.kind {
                    bonsai_git::ChangeKind::Conflicted(kind) if change.path == *path => Some(kind),
                    _ => None,
                })
        });
        if let Some(kind) = kind {
            self.kind = Some(kind);
            self.read(false, cx);
        }
    }

    /// Reads the file from disk. Choices made stay with their conflicts;
    /// one that isn't there any more takes its choice with it. `shown_anew`
    /// redraws it even when it's the same.
    fn read(&mut self, shown_anew: bool, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let repository = self.model.read(cx).repository().clone();
        let task = cx.background_spawn(async move {
            if let Ok(Some(conflict)) = repository.submodule_conflict(&path) {
                return (Status::Submodule(Box::new(conflict)), false);
            }
            match repository.read_conflicts(&path) {
                Ok(segments) => {
                    // Only a file with no markers left can hold one.
                    let remembered = conflicts_in(&segments).next().is_none()
                        && repository.is_remembered_resolution(&path).unwrap_or(false);
                    (Status::Ready(segments), remembered)
                }
                Err(error) => (Status::Failed(error.to_string().into()), false),
            }
        });
        self.load = Some(cx.spawn(async move |this, cx| {
            let (status, remembered) = task.await;
            let _ = this.update(cx, |this, cx| {
                this.adopt(status, remembered, shown_anew, cx);
            });
        }));
    }

    fn adopt(
        &mut self,
        status: Status,
        remembered: bool,
        shown_anew: bool,
        cx: &mut Context<Self>,
    ) {
        let conflicts: Vec<_> = match &status {
            Status::Ready(segments) => conflicts_in(segments).collect(),
            _ => Vec::new(),
        };
        // Redrawing closes an open menu, so not without a reason.
        let waiting = self
            .path
            .as_ref()
            .and_then(|path| self.aside.get(path))
            .is_some_and(|aside| match_up(aside, &conflicts).iter().any(Option::is_some));
        if !shown_anew && !waiting && status == self.status && remembered == self.remembered {
            return;
        }
        self.remembered = remembered;
        let shown = self.choices();
        let aside = self
            .path
            .as_ref()
            .and_then(|path| self.aside.remove(path))
            .unwrap_or_default();
        let places = match_up(&shown, &conflicts);
        let mut resolutions = vec![None; conflicts.len()];
        for (place, (_, choice)) in places.iter().zip(&shown) {
            if let Some(at) = place {
                resolutions[*at].clone_from(choice);
            }
        }
        // Conflicts that aren't in the file now may be back in a moment: a
        // tool may be writing it.
        let mut later: Choices = Vec::new();
        let editing = self.editing.take();
        for (index, (place, (conflict, choice))) in places.iter().zip(&shown).enumerate() {
            let edit = editing.as_ref().filter(|(at, _)| *at == index);
            match (place, edit) {
                (Some(at), Some((_, input))) => self.editing = Some((*at, input.clone())),
                (Some(_), None) => {}
                (None, edit) => {
                    let typed = edit
                        .map(|(_, input)| input.read(cx).value().to_string())
                        .filter(|text| !bonsai_git::Conflict::has_markers(text))
                        .map(|text| conflict.custom(&text));
                    later.push((conflict.clone(), typed.or_else(|| choice.clone())));
                }
            }
        }
        if later.iter().all(|(_, choice)| choice.is_none()) {
            later.clear();
        }
        let places = match_up(&aside, &conflicts);
        for (place, (conflict, choice)) in places.into_iter().zip(aside) {
            match place {
                Some(at) if resolutions[at].is_none() => resolutions[at] = choice,
                Some(_) => {}
                None if later.iter().any(|(other, _)| *other == conflict) => {}
                None => later.push((conflict, choice)),
            }
        }
        if let Some(path) = &self.path
            && !later.is_empty()
        {
            self.aside.insert(path.clone(), later);
        }
        self.resolutions = resolutions;
        if self.editing.is_none() {
            self.edit_error = None;
        }
        self.status = status;
        self.rebuild_menus(cx);
        cx.notify();
    }

    /// Chooses how conflict `index` is resolved, or undoes the choice.
    pub fn resolve(
        &mut self,
        index: usize,
        resolution: Option<Resolution>,
        cx: &mut Context<Self>,
    ) {
        if let Some(slot) = self.resolutions.get_mut(index) {
            *slot = resolution;
            cx.notify();
        }
    }

    fn conflict_at(&self, index: usize) -> Option<&bonsai_git::Conflict> {
        let Status::Ready(segments) = &self.status else {
            return None;
        };
        conflicts_in(segments).nth(index)
    }

    /// Opens conflict `index` for editing by hand, starting from what it
    /// resolves to now, or both sides when it isn't resolved yet.
    pub fn edit(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.as_ref().is_some_and(|(at, _)| *at != index) {
            self.finish_edit(cx);
            if self.editing.is_some() {
                return;
            }
        }
        let Some(conflict) = self.conflict_at(index) else {
            return;
        };
        let current = self
            .resolutions
            .get(index)
            .cloned()
            .flatten()
            .unwrap_or(Resolution::Both);
        let lines = conflict.resolved(&current);
        let text: String = lines.concat();
        // Grows with the text, from 3 lines to 12, then scrolls.
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 12));
        input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
        self.editing = Some((index, input));
        self.edit_error = None;
        cx.notify();
    }

    /// Uses the edited text for the conflict being edited. Text with a
    /// conflict marker line stays open, with a note why.
    pub fn finish_edit(&mut self, cx: &mut Context<Self>) {
        let Some((index, input)) = self.editing.clone() else {
            return;
        };
        let text = input.read(cx).value().to_string();
        if bonsai_git::Conflict::has_markers(&text) {
            self.edit_error = Some(
                "Remove the conflict marker lines (<<<<<<<, |||||||, ======= or >>>>>>>) first."
                    .into(),
            );
            cx.notify();
            return;
        }
        self.editing = None;
        self.edit_error = None;
        if let Some(resolution) = self.conflict_at(index).map(|c| c.custom(&text)) {
            self.resolve(index, Some(resolution), cx);
        }
        cx.notify();
    }

    pub fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        self.editing = None;
        self.edit_error = None;
        cx.notify();
    }

    /// Resolves every conflict left with one side.
    pub fn resolve_rest(&mut self, resolution: &Resolution, cx: &mut Context<Self>) {
        let editing = self.editing.as_ref().map(|(at, _)| *at);
        for (index, slot) in self.resolutions.iter_mut().enumerate() {
            if slot.is_none() && Some(index) != editing {
                *slot = Some(resolution.clone());
            }
        }
        cx.notify();
    }

    /// Writes the file with the chosen resolutions. When every conflict has
    /// one, the file is marked resolved too.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        // An open edit is part of what's saved.
        self.finish_edit(cx);
        if self.editing.is_some() {
            return;
        }
        let (Some(path), Status::Ready(segments)) = (self.path.clone(), &self.status) else {
            return;
        };
        let segments = segments.clone();
        let resolutions = self.resolutions.clone();
        let done = resolutions.iter().all(Option::is_some);
        let name = format!(
            "{} {}",
            if done {
                "Resolve"
            } else {
                "Save resolutions in"
            },
            path.display()
        );
        self.saving = Some((name.clone().into(), path.clone(), self.choices()));
        self.model.update(cx, |model, cx| {
            model.run_with(
                name,
                UndoHints {
                    backup: vec![path.clone()],
                    settles: true,
                    ..UndoHints::default()
                },
                move |repository| repository.write_resolution(&path, &segments, &resolutions),
                cx,
            );
        });
        if !done {
            // The saved regions are plain text now; what's left is what
            // the written file holds.
            let Status::Ready(segments) = &self.status else {
                return;
            };
            let text = bonsai_git::resolve_conflicts(segments, &self.resolutions);
            let segments = bonsai_git::parse_conflicts(&text);
            let left = conflicts_in(&segments).count();
            self.status = Status::Ready(segments);
            self.resolutions = vec![None; left];
            self.rebuild_menus(cx);
            cx.notify();
        }
    }

    /// Resolves the whole file with one side's version, for conflicts that
    /// aren't about the text, such as one side deleting the file.
    /// Opens the file in the merge tool from Settings. Git stages the
    /// result when the tool says the merge is done.
    pub fn open_merge_tool(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let tool = crate::settings::get(cx).merge_tool;
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        self.model.update(cx, |model, cx| {
            model.run(
                format!("Resolve {name} in merge tool"),
                move |repository| repository.merge_tool(&path, tool.as_deref()),
                cx,
            );
        });
    }

    /// Whether Git filled the file in from a resolution it remembered.
    #[must_use]
    pub fn is_remembered(&self) -> bool {
        self.remembered
    }

    /// Forgets the resolution Git remembered for this file and puts the
    /// conflict back, to resolve it again.
    pub fn forget_resolution(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        self.remembered = false;
        let name: SharedString =
            format!("Forget the remembered resolution of {}", path.display()).into();
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| repository.forget_resolution(&path),
                cx,
            );
        });
        cx.notify();
    }

    fn is_submodule(&self) -> bool {
        matches!(self.status, Status::Submodule(_))
    }

    /// Settles the submodule in conflict on `commit`.
    fn use_submodule_commit(&mut self, commit: bonsai_git::Oid, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let name = format!("Use {} for {}", commit.short(), path.display());
        let note = NoteAfter::new(&name);
        cx.emit(note.clone());
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| {
                    // Recorded either way; a checkout left on the old commit
                    // gets a line, since staging it would record that again.
                    let checkout = repository.resolve_submodule(&path, &commit)?;
                    note.set(checkout.note(&path, &commit));
                    Ok(())
                },
                cx,
            );
        });
    }

    /// Settles the submodule in conflict by removing it, as one side did.
    fn remove_submodule(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let name = format!("Remove the submodule {}", path.display());
        let note = NoteAfter::new(&name);
        cx.emit(note.clone());
        self.model.update(cx, |model, cx| {
            model.run(
                name,
                move |repository| {
                    let folder = repository.remove_conflicted_submodule(&path)?;
                    note.set(folder.note(&path));
                    Ok(())
                },
                cx,
            );
        });
    }

    pub fn take_side(&mut self, side: Side, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let name = format!(
            "Keep {} version of {}",
            if side == Side::Ours { "our" } else { "their" },
            path.display()
        );
        let note = NoteAfter::new(&name);
        cx.emit(note.clone());
        self.model.update(cx, |model, cx| {
            model.run_with(
                name,
                UndoHints {
                    backup: crate::changes::resolution_backup(
                        model.repository(),
                        std::slice::from_ref(&path),
                    ),
                    settles: true,
                    ..UndoHints::default()
                },
                move |repository| {
                    let notes = repository.resolve_with_notes(&[path], side)?;
                    note.set((!notes.is_empty()).then(|| notes.join(" ")));
                    Ok(())
                },
                cx,
            );
        });
    }

    fn operation(&self, cx: &gpui_kit::App) -> Option<bonsai_git::InProgress> {
        self.model.read(cx).snapshot().and_then(|s| s.operation)
    }

    fn rebuild_menus(&mut self, cx: &mut Context<Self>) {
        let operation = self.operation(cx);
        let ours = side_name(Side::Ours, operation);
        let theirs = side_name(Side::Theirs, operation);
        let this = cx.entity().downgrade();
        self.menus = (0..self.resolutions.len())
            .map(|index| {
                let pick = |resolution: Resolution| {
                    let this = this.clone();
                    move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
                        let _ = this.update(cx, |view, cx| {
                            view.resolve(index, Some(resolution.clone()), cx);
                        });
                    }
                };
                let items = vec![
                    MenuItem::new(
                        "conflict.both-theirs-first",
                        format!("Use Both, {theirs} First"),
                    )
                    .icon(LucideIcon::ArrowUpDown)
                    .on_click(pick(Resolution::BothTheirsFirst)),
                    MenuItem::new("conflict.neither", "Use Neither")
                        .icon(LucideIcon::X)
                        .on_click(pick(Resolution::Neither)),
                    MenuItem::separator(),
                    MenuItem::new("conflict.rest-ours", format!("Use {ours} for All Left"))
                        .on_click({
                            let this = this.clone();
                            move |_, _, cx| {
                                let _ = this.update(cx, |view, cx| {
                                    view.resolve_rest(&Resolution::Ours, cx);
                                });
                            }
                        }),
                    MenuItem::new("conflict.rest-theirs", format!("Use {theirs} for All Left"))
                        .on_click({
                            let this = this.clone();
                            move |_, _, cx| {
                                let _ = this.update(cx, |view, cx| {
                                    view.resolve_rest(&Resolution::Theirs, cx);
                                });
                            }
                        }),
                ];
                cx.new(|cx| MenuState::new(items, cx))
            })
            .collect();
    }
}

fn resolution_name(resolution: &Resolution, ours: &str, theirs: &str) -> String {
    match resolution {
        Resolution::Ours => format!("Kept {ours}"),
        Resolution::Theirs => format!("Kept {theirs}"),
        Resolution::Both => format!("Kept both, {ours} first"),
        Resolution::BothTheirsFirst => format!("Kept both, {theirs} first"),
        Resolution::Neither => "Removed both".to_owned(),
        Resolution::Custom(_) => "Edited by hand".to_owned(),
    }
}

/// Lines of code in a tinted box, with a colored edge.
fn code_block(
    lines: &[String],
    edge: gpui_kit::Rgba,
    tint: gpui_kit::Hsla,
    theme: &UiTheme,
) -> impl IntoElement + use<> {
    let c = &theme.colors;
    let mut block = div()
        .flex()
        .flex_col()
        .border_l_2()
        .border_color(edge)
        .bg(tint)
        .py(px(4.))
        .code_font(&theme.fonts.mono)
        .text_xs();
    if lines.is_empty() {
        block = block.child(
            div()
                .px(px(10.))
                .italic()
                .text_color(c.muted_foreground)
                .child("No lines"),
        );
    }
    for line in lines {
        let text = line.trim_end_matches(['\n', '\r']).replace('\t', "    ");
        // Long lines wrap: the resolver has no sideways scroll, and a line
        // cut at the edge can't be checked.
        block = block.child(div().px(px(10.)).min_h(px(18.)).child(if text.is_empty() {
            " ".to_owned()
        } else {
            text
        }));
    }
    block
}

impl ConflictView {
    fn render_common(
        lines: &[String],
        first: bool,
        last: bool,
        index: usize,
        theme: &UiTheme,
    ) -> impl IntoElement + use<> {
        let c = &theme.colors;
        let head = if first { 0 } else { CONTEXT.min(lines.len()) };
        let tail = if last {
            0
        } else {
            CONTEXT.min(lines.len().saturating_sub(head))
        };
        let folded = lines.len() - head - tail;
        let plain = |lines: &[String]| {
            let mut block = div()
                .flex()
                .flex_col()
                .py(px(2.))
                .code_font(&theme.fonts.mono)
                .text_xs()
                .text_color(c.muted_foreground);
            for line in lines {
                let text = line.trim_end_matches(['\n', '\r']).replace('\t', "    ");
                block = block.child(div().px(px(12.)).min_h(px(18.)).whitespace_nowrap().child(
                    if text.is_empty() {
                        " ".to_owned()
                    } else {
                        text
                    },
                ));
            }
            block
        };
        div()
            .id(("conflict.common", index))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .child(plain(&lines[..head]))
            .when(folded > 0, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(12.))
                        .py(px(2.))
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(lucide(LucideIcon::Ellipsis).size(px(12.)))
                        .child(if folded == 1 {
                            "1 unchanged line".to_owned()
                        } else {
                            format!("{folded} unchanged lines")
                        }),
                )
            })
            .child(plain(&lines[lines.len() - tail..]))
    }

    #[allow(clippy::too_many_lines)]
    fn render_conflict(
        &self,
        index: usize,
        conflict: &bonsai_git::Conflict,
        ours: &'static str,
        theirs: &'static str,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let c = &theme.colors;
        let resolution = self.resolutions.get(index).cloned().flatten();
        let ours_color = c.success;
        let theirs_color = c.info;
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .px(px(10.))
            .py(px(6.))
            .border_b_1()
            .border_color(c.border)
            .bg(c.muted.opacity(0.5))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_xs()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(
                        lucide(if resolution.is_some() {
                            LucideIcon::CircleCheck
                        } else {
                            LucideIcon::TriangleExclamationPoint
                        })
                        .size(px(13.))
                        .text_color(if resolution.is_some() {
                            c.success
                        } else {
                            c.warning
                        }),
                    )
                    .child(format!("Conflict {}", index + 1))
                    .when_some(resolution.clone(), |this, resolution| {
                        this.child(
                            div()
                                .font_weight(gpui_kit::FontWeight::NORMAL)
                                .text_color(c.muted_foreground)
                                .child(resolution_name(&resolution, ours, theirs)),
                        )
                    }),
            )
            .child(
                if self.editing.as_ref().is_some_and(|(at, _)| *at == index) {
                    div().into_any_element()
                } else if resolution.is_some() {
                    div()
                        .flex()
                        .gap(px(4.))
                        .child(
                            Button::new(("conflict.edit-again", index))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Xs)
                                .label("Edit Text")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.edit(index, window, cx);
                                })),
                        )
                        .child(
                            div()
                                .id(("conflict.undo.tip", index))
                                .tooltip(move |_, cx| {
                                    text_tooltip(
                                        format!("Go back to Use {ours}, Use {theirs} or Use Both")
                                            .into(),
                                        cx,
                                    )
                                })
                                .child(
                                    Button::new(("conflict.undo", index))
                                        .variant(ButtonVariant::Ghost)
                                        .size(ButtonSize::Xs)
                                        .child(
                                            lucide(LucideIcon::Undo2)
                                                .size(px(12.))
                                                .text_color(c.foreground),
                                        )
                                        .label("Choose Again")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.resolve(index, None, cx);
                                        })),
                                ),
                        )
                        .into_any_element()
                } else {
                    let pick = |id: &'static str, label: String, resolution: Resolution| {
                        Button::new((id, index))
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .label(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.resolve(index, Some(resolution.clone()), cx);
                            }))
                    };
                    let mut buttons = div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(pick(
                            "conflict.ours",
                            format!("Use {ours}"),
                            Resolution::Ours,
                        ))
                        .child(pick(
                            "conflict.theirs",
                            format!("Use {theirs}"),
                            Resolution::Theirs,
                        ))
                        .child(pick(
                            "conflict.both",
                            "Use Both".to_owned(),
                            Resolution::Both,
                        ))
                        .child(
                            Button::new(("conflict.edit", index))
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Xs)
                                .label("Edit Text")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.edit(index, window, cx);
                                })),
                        );
                    if let Some(menu) = self.menus.get(index) {
                        buttons = buttons.child(
                            Menu::new(menu, "More ways to resolve")
                                .trigger_style_with(ghost_trigger(theme, ButtonSize::IconXs))
                                .trigger(
                                    lucide(LucideIcon::Ellipsis)
                                        .size(px(13.))
                                        .text_color(c.foreground),
                                ),
                        );
                    }
                    buttons.into_any_element()
                },
            );
        let side = |name: &'static str,
                    label: &str,
                    lines: &[String],
                    color: gpui_kit::Rgba|
         -> gpui_kit::AnyElement {
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(10.))
                        .pt(px(6.))
                        .pb(px(2.))
                        .text_xs()
                        .child(
                            div()
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(color)
                                .child(name),
                        )
                        .when(!label.is_empty(), |this| {
                            this.child(
                                div()
                                    .text_color(c.muted_foreground)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(label.to_owned()),
                            )
                        }),
                )
                .child(code_block(lines, color, color.opacity(0.08).into(), theme))
                .into_any_element()
        };
        let editing = self
            .editing
            .as_ref()
            .filter(|(at, _)| *at == index)
            .map(|(_, input)| input.clone());
        let body = match (&resolution, editing) {
            (_, Some(input)) => div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .p(px(10.))
                .child(
                    div()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child("Write what this part of the file should say."),
                )
                .child(
                    // Code, so the same font and size as the code around it,
                    // where indentation can be judged.
                    Textarea::new(&input)
                        .aria_label("Resolved text")
                        .code_font(&theme.fonts.mono)
                        .text_xs(),
                )
                .when_some(self.edit_error.clone(), |this, error| {
                    this.child(div().text_xs().text_color(c.destructive).child(error))
                })
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(6.))
                        .child(
                            Button::new(("conflict.edit-cancel", index))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_edit(cx))),
                        )
                        .child(
                            Button::new(("conflict.edit-done", index))
                                .size(ButtonSize::Sm)
                                .label("Use This Text")
                                .on_click(cx.listener(|this, _, _, cx| this.finish_edit(cx))),
                        ),
                )
                .into_any_element(),
            (Some(resolution), None) => div()
                .py(px(4.))
                .child(code_block(
                    &conflict.resolved(resolution),
                    c.primary,
                    c.primary.opacity(0.05).into(),
                    theme,
                ))
                .into_any_element(),
            (None, None) => div()
                .flex()
                .flex_col()
                .pb(px(6.))
                .child(side(ours, &conflict.ours_label, &conflict.ours, ours_color))
                .when_some(conflict.base.as_ref(), |this, base| {
                    this.child(side(
                        "Original",
                        &conflict.base_label,
                        base,
                        c.muted_foreground,
                    ))
                })
                .child(side(
                    theirs,
                    &conflict.theirs_label,
                    &conflict.theirs,
                    theirs_color,
                ))
                .into_any_element(),
        };
        div()
            .id(("conflict.region", index))
            .flex_shrink_0()
            .mx(px(12.))
            .my(px(6.))
            .rounded(px(8.))
            .border_1()
            .border_color(if resolution.is_some() {
                c.border
            } else {
                c.warning.opacity(0.6)
            })
            .overflow_hidden()
            .child(header)
            .child(body)
    }
}

impl Render for ConflictView {
    #[allow(clippy::too_many_lines)]
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let operation = self.operation(cx);
        let ours = side_name(Side::Ours, operation);
        let theirs = side_name(Side::Theirs, operation);
        let path = self
            .path
            .as_ref()
            .map_or_default(|p| p.to_string_lossy().into_owned());
        let conflicts = self.conflicts();
        let resolved = self.resolved();
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .h(px(44.))
            .px(px(14.))
            .border_b_1()
            .border_color(c.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(
                        lucide(LucideIcon::GitMerge)
                            .size(px(15.))
                            .text_color(c.warning),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(path),
                    )
                    .when(conflicts > 0, |this| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(c.muted_foreground)
                                .child(format!("{resolved} of {conflicts} resolved")),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .flex_shrink_0()
                    .when(!self.is_submodule(), |this| {
                        this.child(
                            Button::new("conflict.review")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .child(
                                    lucide(LucideIcon::FileDiff)
                                        .size(px(13.))
                                        .text_color(c.foreground),
                                )
                                .label("Review Resolution")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(
                                        Box::new(crate::commands::ReviewResolution),
                                        cx,
                                    );
                                }),
                        )
                        .child(
                            Button::new("conflict.merge-tool")
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .child(
                                    lucide(LucideIcon::SquareArrowUpRightExit)
                                        .size(px(13.))
                                        .text_color(c.foreground),
                                )
                                .label("Open in Merge Tool")
                                .on_click(cx.listener(|this, _, _, cx| this.open_merge_tool(cx))),
                        )
                    }),
            );
        let body = match &self.status {
            Status::Idle | Status::Loading => div()
                .p(px(16.))
                .text_sm()
                .text_color(c.muted_foreground)
                .child("Reading the conflicts…")
                .into_any_element(),
            Status::Failed(error) => self.render_whole_file(Some(error.clone()), &theme, cx),
            Status::Submodule(conflict) => self.render_submodule(conflict, &theme, cx),
            Status::Ready(_) if conflicts == 0 => self.render_whole_file(None, &theme, cx),
            Status::Ready(segments) => {
                let mut list = div()
                    .id("conflict.list")
                    .size_full()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .py(px(6.));
                let mut index = 0;
                let final_segment = segments.len().saturating_sub(1);
                for (i, segment) in segments.iter().enumerate() {
                    match segment {
                        Segment::Common(lines) => {
                            list = list.child(Self::render_common(
                                lines,
                                i == 0,
                                i == final_segment,
                                i,
                                &theme,
                            ));
                        }
                        Segment::Conflict(conflict) => {
                            list = list.child(
                                self.render_conflict(index, conflict, ours, theirs, &theme, cx),
                            );
                            index += 1;
                        }
                    }
                }
                list.into_any_element()
            }
        };
        let footer = (conflicts > 0).then(|| {
            let done = resolved == conflicts;
            let editing = self.editing.as_ref().map(|(at, _)| *at);
            // Why Save can't act yet, if it can't: an open editor's text
            // isn't a choice yet, and with no choice there's nothing to save.
            let blocker: Option<SharedString> = match editing {
                Some(at) => Some(format!("Finish editing conflict {} to save.", at + 1).into()),
                None if resolved == 0 => Some("Choose how to resolve a conflict first.".into()),
                None => None,
            };
            let sentence: SharedString = match (editing, done) {
                (Some(_), _) => blocker.clone().unwrap_or_default(),
                (None, true) => {
                    "Every conflict has a choice. Save to mark the file resolved.".into()
                }
                (None, false) => {
                    let left = conflicts - resolved;
                    format!(
                        "{left} conflict{} left. Saving keeps their markers.",
                        if left == 1 { "" } else { "s" }
                    )
                    .into()
                }
            };
            let variant = if done {
                ButtonVariant::Default
            } else {
                ButtonVariant::Outline
            };
            let label_color = match (&blocker, done) {
                (None, true) => c.primary_foreground,
                (None, false) => c.foreground,
                (Some(_), true) => c.accent_foreground,
                (Some(_), false) => c.muted_foreground,
            };
            let button_theme = theme.clone();
            let inactive = blocker.is_some();
            let save = Button::new("conflict.save")
                .variant(variant)
                .size(ButtonSize::Sm)
                .when(inactive, |button| {
                    button.style_with(move |button| {
                        if done {
                            crate::ui::inactive_primary(button, ButtonSize::Sm, &button_theme)
                        } else {
                            crate::ui::inactive_outline(
                                button,
                                ButtonVariant::Outline,
                                ButtonSize::Sm,
                                &button_theme,
                            )
                        }
                    })
                })
                .child(
                    lucide(LucideIcon::Check)
                        .size(px(14.))
                        .text_color(label_color),
                )
                .label(if done {
                    "Save and Mark Resolved"
                } else {
                    "Save Progress"
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !inactive {
                        this.save(cx);
                    }
                }));
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(14.))
                .py(px(8.))
                .border_t_1()
                .border_color(c.border)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(sentence),
                )
                .child(
                    div()
                        .id("conflict.save.tip")
                        .flex_shrink_0()
                        .when_some(blocker, |this, blocker| {
                            this.tooltip(move |_, cx| text_tooltip(blocker.clone(), cx))
                        })
                        .child(save),
                )
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
            .children(footer)
    }
}

impl ConflictView {
    /// For a conflict about the whole file, such as one side deleting it,
    /// or a file with no markers left: pick a side or mark it resolved.
    fn render_whole_file(
        &self,
        error: Option<SharedString>,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        let operation = self.operation(cx);
        let ours = side_name(Side::Ours, operation);
        let theirs = side_name(Side::Theirs, operation);
        let detail = match self.kind {
            Some(ConflictKind::DeletedByUs) => {
                format!("{ours} deleted this file; {theirs} changed it.")
            }
            Some(ConflictKind::DeletedByThem) => {
                format!("{theirs} deleted this file; {ours} changed it.")
            }
            Some(ConflictKind::BothDeleted) => "Both sides deleted this file.".to_owned(),
            Some(ConflictKind::AddedByUs) => format!("Only {ours} added this file."),
            Some(ConflictKind::AddedByThem) => format!("Only {theirs} added this file."),
            _ => match &error {
                Some(error) => error.to_string(),
                None if self.remembered => "Git filled this in the way this conflict was resolved before. Mark it resolved if that's still right, or forget that resolution to bring the conflict back and choose again; edits made since are replaced."
                    .to_owned(),
                None => "No conflict markers are left. Mark the file resolved when it is right."
                    .to_owned(),
            },
        };
        let markers_gone = error.is_none()
            && matches!(
                self.kind,
                Some(ConflictKind::BothModified | ConflictKind::BothAdded)
            );
        let path = self.path.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .p(px(24.))
            .child(
                lucide(LucideIcon::GitMerge)
                    .size(px(24.))
                    .text_color(c.muted_foreground),
            )
            .child(
                div()
                    .max_w(px(360.))
                    .text_center()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child(detail),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap(px(8.))
                    .child(
                        Button::new("conflict.take-ours")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .label(Side::Ours.label(operation))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.take_side(Side::Ours, cx);
                            })),
                    )
                    .child(
                        Button::new("conflict.take-theirs")
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .label(Side::Theirs.label(operation))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.take_side(Side::Theirs, cx);
                            })),
                    )
                    .when(markers_gone && self.remembered, |this| {
                        this.child(
                            Button::new("conflict.forget-resolution")
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .label("Forget and Choose Again")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.forget_resolution(cx);
                                })),
                        )
                    })
                    .when(markers_gone, |this| {
                        this.child(
                            Button::new("conflict.mark-resolved")
                                .variant(ButtonVariant::Default)
                                .size(ButtonSize::Sm)
                                .label("Mark Resolved")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(path) = path.clone() {
                                        this.model.update(cx, |model, cx| {
                                            model.run(
                                                format!("Mark {} resolved", path.display()),
                                                move |repository| repository.mark_resolved(&[path]),
                                                cx,
                                            );
                                        });
                                    }
                                })),
                        )
                    }),
            )
            .into_any_element()
    }
}

impl ConflictView {
    /// For a submodule both sides moved: each side's commit and the
    /// submodule's commits that have both, each to settle on.
    fn render_submodule(
        &self,
        conflict: &bonsai_git::SubmoduleConflict,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let c = &theme.colors;
        let operation = self.operation(cx);
        let ours = side_name(Side::Ours, operation);
        let theirs = side_name(Side::Theirs, operation);
        let detail = match (&conflict.ours, &conflict.theirs) {
            (Some(_), Some(_)) if conflict.base.is_none() => format!(
                "{ours} and {theirs} each added this submodule at a different commit. Choose the commit to keep; Bonsai checks it out in the submodule too, unless the submodule has changes of its own."
            ),
            (Some(_), Some(_)) => format!(
                "{ours} and {theirs} each moved this submodule to another commit. Choose the commit to keep; Bonsai checks it out in the submodule too, unless the submodule has changes of its own."
            ),
            (None, _) => format!(
                "{ours} deleted this submodule; {theirs} moved it. Use This keeps it at that commit; Remove Submodule removes it, and its folder unless it has files or history of its own."
            ),
            (_, None) => format!(
                "{theirs} deleted this submodule; {ours} moved it. Use This keeps it at that commit; Remove Submodule removes it, and its folder unless it has files or history of its own."
            ),
        };
        let missing = [(ours, &conflict.ours), (theirs, &conflict.theirs)]
            .into_iter()
            .find(|(_, commit)| commit.as_ref().is_some_and(|c| !c.present))
            .map(|(side, _)| side);
        let note = match (&conflict.ours, &conflict.theirs) {
            (Some(_), Some(_)) if conflict.cloned && missing.is_some() => Some(format!(
                "The submodule doesn't have the commit {} uses yet. Fetch in the submodule, then come back to find a commit that has both.",
                missing.unwrap_or_default()
            )),
            (Some(_), Some(_)) if conflict.containing.is_empty() && conflict.cloned => Some(
                "No commit in the submodule has both yet. Merge them in the submodule, then come back and use its commit."
                    .to_owned(),
            ),
            (Some(_), Some(_)) if !conflict.cloned => Some(
                "The submodule isn't cloned here, so Bonsai can't look for a commit that has both."
                    .to_owned(),
            ),
            _ => None,
        };
        // One side's commit can already have the other's: one row says so.
        let side_of = |oid: &bonsai_git::Oid| {
            [(ours, &conflict.ours), (theirs, &conflict.theirs)]
                .into_iter()
                .find(|(_, commit)| commit.as_ref().is_some_and(|c| &c.oid == oid))
                .map(|(side, _)| side)
        };
        let mut rows: Vec<(String, &bonsai_git::PinnedCommit, bool)> = Vec::new();
        for commit in &conflict.containing {
            let label = match side_of(&commit.oid) {
                Some(side) => format!("{side}, has both"),
                None => "Has both".to_owned(),
            };
            rows.push((label, commit, true));
        }
        for commit in [&conflict.ours, &conflict.theirs].into_iter().flatten() {
            if !conflict.containing.iter().any(|c| c.oid == commit.oid) {
                let side = side_of(&commit.oid).unwrap_or_default();
                rows.push((side.to_owned(), commit, false));
            }
        }
        if let Some(commit) = &conflict.checked_out {
            rows.push(("Checked out in the submodule".to_owned(), commit, false));
        }
        let mono = theme.fonts.mono.clone();
        let mut list = div()
            .w_full()
            .max_w(px(480.))
            .flex()
            .flex_col()
            .border_1()
            .border_color(c.border)
            .rounded(px(8.));
        for (index, (label, commit, recommended)) in rows.into_iter().enumerate() {
            let oid = commit.oid.clone();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(12.))
                    .py(px(8.))
                    .when(index > 0, |this| this.border_t_1().border_color(c.border))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if recommended {
                                        c.primary
                                    } else {
                                        c.muted_foreground
                                    })
                                    .child(label),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .min_w_0()
                                    .text_sm()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .font_family(mono.clone())
                                            .text_color(c.muted_foreground)
                                            .child(commit.oid.short().to_owned()),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .when(commit.summary.is_none(), |this| {
                                                this.text_color(c.muted_foreground)
                                            })
                                            .child(match &commit.summary {
                                                Some(summary) => summary.clone(),
                                                None if !conflict.cloned => {
                                                    "Submodule isn't cloned".to_owned()
                                                }
                                                None if !commit.present => {
                                                    "Not fetched into the submodule yet".to_owned()
                                                }
                                                None => "No message".to_owned(),
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        Button::new(("conflict.submodule.use", index))
                            .variant(if recommended {
                                ButtonVariant::Default
                            } else {
                                ButtonVariant::Outline
                            })
                            .size(ButtonSize::Sm)
                            .label("Use This")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.use_submodule_commit(oid.clone(), cx);
                            })),
                    ),
            );
        }
        let deleted = conflict.ours.is_none() || conflict.theirs.is_none();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .p(px(24.))
            .child(
                lucide(LucideIcon::GitMerge)
                    .size(px(24.))
                    .text_color(c.muted_foreground),
            )
            .child(
                div()
                    .max_w(px(420.))
                    .text_center()
                    .text_sm()
                    .text_color(c.muted_foreground)
                    .child(detail),
            )
            .child(list)
            .when_some(note, |this, note| {
                this.child(
                    div()
                        .max_w(px(420.))
                        .text_center()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child(note),
                )
            })
            .when(deleted, |this| {
                this.child(
                    Button::new("conflict.submodule.delete")
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .label("Remove Submodule")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_submodule(cx);
                        })),
                )
            })
            .into_any_element()
    }
}
