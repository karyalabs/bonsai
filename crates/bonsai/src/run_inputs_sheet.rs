//! The Run Workflow sheet: values for the inputs a workflow or pipeline
//! file declares (text, a checkbox, a choice or a number), with their
//! defaults, and, on GitLab, free-form pipeline variables. Starting it
//! hands the values back to the CI Runs view.

use bonsai_providers::{InputKind, InputValue, RunInputs, WorkflowInput};
use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};

use crate::ui::{
    button::{Button, ButtonSize, ButtonVariant, style_button},
    checkbox::Checkbox,
    dialog::{dialog_description, dialog_footer, dialog_title},
    input::{Input, InputEvent, InputState},
    menu::{Menu, MenuItem, MenuState},
    theme::UiTheme,
};

pub enum RunInputsEvent {
    Dismissed,
    /// Start the workflow with these values.
    Start(RunInputs),
}

/// What the sheet asks for: a workflow, where it runs and what it takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRequest {
    /// The workflow's id, as the host starts it.
    pub workflow: String,
    pub name: String,
    pub branch: String,
    pub inputs: Vec<WorkflowInput>,
    /// Whether free-form variables can be added (GitLab).
    pub variables: bool,
}

/// A value as the form holds it, before it's checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldValue {
    Text(String),
    Bool(bool),
}

enum Field {
    Text(Entity<InputState>),
    Bool(bool),
    Choice {
        options: Vec<String>,
        selected: usize,
        menu: Entity<MenuState>,
    },
}

pub struct RunInputsSheet {
    request: RunRequest,
    fields: Vec<Field>,
    /// Key and value inputs, one pair per variable.
    variables: Vec<(Entity<InputState>, Entity<InputState>)>,
    error: Option<SharedString>,
    subscriptions: Vec<Subscription>,
}

impl EventEmitter<RunInputsEvent> for RunInputsSheet {}

/// The run's values from the form's: an input left empty with no default
/// is left out, so the host uses its own; a required one, a number that
/// isn't one or a variable with no name is an error.
///
/// # Errors
/// What to fix, in words.
pub fn build_inputs(
    inputs: &[WorkflowInput],
    values: &[FieldValue],
    variables: &[(String, String)],
) -> Result<RunInputs, String> {
    let mut run = RunInputs::default();
    for (input, value) in inputs.iter().zip(values) {
        let value = match value {
            FieldValue::Bool(on) => InputValue::Bool(*on),
            FieldValue::Text(text) => {
                let text = text.trim();
                if text.is_empty() {
                    if input.required {
                        return Err(format!("{} is required.", input.name));
                    }
                    continue;
                }
                if input.kind == InputKind::Number {
                    if !text.parse::<f64>().is_ok_and(f64::is_finite) {
                        return Err(format!("{} must be a number.", input.name));
                    }
                    InputValue::Number(text.to_owned())
                } else if input.numeric {
                    // A choice among numbers, typed as one.
                    InputValue::Number(text.to_owned())
                } else {
                    InputValue::Text(text.to_owned())
                }
            }
        };
        run.inputs.push((input.name.clone(), value));
    }
    for (key, value) in variables {
        let key = key.trim();
        if key.is_empty() {
            if value.trim().is_empty() {
                continue;
            }
            return Err("Every variable needs a name.".to_owned());
        }
        if key.contains(char::is_whitespace) {
            return Err(format!("Variable names can't have spaces: {key}"));
        }
        run.variables.push((key.to_owned(), value.clone()));
    }
    Ok(run)
}

/// Whether a default reads as on, as YAML writes `true`.
fn default_on(default: Option<&str>) -> bool {
    matches!(
        default.map(str::to_ascii_lowercase).as_deref(),
        Some("true" | "yes" | "on")
    )
}

impl RunInputsSheet {
    pub fn new(request: RunRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subscriptions: Vec<Subscription> = Vec::new();
        let mut fields = Vec::new();
        for input in &request.inputs {
            let field = match &input.kind {
                InputKind::Boolean => Field::Bool(default_on(input.default.as_deref())),
                InputKind::Choice(options) if !options.is_empty() => {
                    let selected = input
                        .default
                        .as_ref()
                        .and_then(|d| options.iter().position(|o| o == d))
                        .unwrap_or(0);
                    let menu = cx.new(|cx| MenuState::new(Vec::new(), cx).width(px(260.)));
                    Field::Choice {
                        options: options.clone(),
                        selected,
                        menu,
                    }
                }
                kind => {
                    let placeholder = match kind {
                        InputKind::Number => "Number",
                        InputKind::Environment => "Environment name",
                        _ if input.required => "Required",
                        _ => "Optional",
                    };
                    let state = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
                    if let Some(default) = &input.default {
                        state.update(cx, |state, cx| state.set_value(default.clone(), window, cx));
                    }
                    subscriptions.push(cx.subscribe(&state, Self::on_input));
                    Field::Text(state)
                }
            };
            fields.push(field);
        }
        let mut sheet = Self {
            request,
            fields,
            variables: Vec::new(),
            error: None,
            subscriptions,
        };
        for index in 0..sheet.fields.len() {
            sheet.fill_choice_menu(index, cx);
        }
        if sheet.request.variables && sheet.request.inputs.is_empty() {
            sheet.add_variable(window, cx);
        }
        sheet
    }

    fn on_input(&mut self, _: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => {
                self.error = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => self.submit(cx),
            _ => {}
        }
    }

    /// Lists a choice's options, the selected one ticked.
    fn fill_choice_menu(&self, index: usize, cx: &mut Context<Self>) {
        let Some(Field::Choice {
            options,
            selected,
            menu,
        }) = self.fields.get(index)
        else {
            return;
        };
        let weak = cx.entity().downgrade();
        let items: Vec<MenuItem> = options
            .iter()
            .enumerate()
            .map(|(option, label)| {
                let weak = weak.clone();
                MenuItem::new(
                    SharedString::from(format!("run-inputs.choice.{index}.{option}")),
                    label.clone(),
                )
                .checked(option == *selected)
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.choose(index, option, cx));
                })
            })
            .collect();
        menu.update(cx, |menu, cx| menu.set_items(items, cx));
    }

    /// Picks option `option` of choice input `index`.
    pub fn choose(&mut self, index: usize, option: usize, cx: &mut Context<Self>) {
        if let Some(Field::Choice { selected, .. }) = self.fields.get_mut(index) {
            *selected = option;
        }
        self.fill_choice_menu(index, cx);
        cx.notify();
    }

    /// Ticks or clears checkbox input `index`.
    pub fn set_bool(&mut self, index: usize, on: bool, cx: &mut Context<Self>) {
        if let Some(Field::Bool(value)) = self.fields.get_mut(index) {
            *value = on;
        }
        cx.notify();
    }

    pub fn add_variable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = cx.new(|cx| InputState::new(window, cx).placeholder("NAME"));
        let value = cx.new(|cx| InputState::new(window, cx).placeholder("Value"));
        self.subscriptions.push(cx.subscribe(&key, Self::on_input));
        self.subscriptions
            .push(cx.subscribe(&value, Self::on_input));
        self.variables.push((key, value));
        cx.notify();
    }

    pub fn remove_variable(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.variables.len() {
            self.variables.remove(index);
        }
        cx.notify();
    }

    #[must_use]
    pub fn request(&self) -> &RunRequest {
        &self.request
    }

    #[must_use]
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// The text input of input `index`, if it is one.
    #[must_use]
    pub fn text_input(&self, index: usize) -> Option<&Entity<InputState>> {
        match self.fields.get(index) {
            Some(Field::Text(state)) => Some(state),
            _ => None,
        }
    }

    /// The key and value inputs of each variable.
    #[must_use]
    pub fn variable_inputs(&self) -> &[(Entity<InputState>, Entity<InputState>)] {
        &self.variables
    }

    fn values(&self, cx: &gpui_kit::App) -> Vec<FieldValue> {
        self.fields
            .iter()
            .map(|field| match field {
                Field::Text(state) => FieldValue::Text(state.read(cx).value().to_string()),
                Field::Bool(on) => FieldValue::Bool(*on),
                Field::Choice {
                    options, selected, ..
                } => FieldValue::Text(options.get(*selected).cloned().unwrap_or_default()),
            })
            .collect()
    }

    /// The values as they'd be sent, or what to fix.
    ///
    /// # Errors
    /// What to fix, in words.
    pub fn inputs(&self, cx: &gpui_kit::App) -> Result<RunInputs, String> {
        let variables: Vec<(String, String)> = self
            .variables
            .iter()
            .map(|(key, value)| {
                (
                    key.read(cx).value().to_string(),
                    value.read(cx).value().to_string(),
                )
            })
            .collect();
        build_inputs(&self.request.inputs, &self.values(cx), &variables)
    }

    pub fn submit(&mut self, cx: &mut Context<Self>) {
        match self.inputs(cx) {
            Ok(inputs) => cx.emit(RunInputsEvent::Start(inputs)),
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
            }
        }
    }
}

impl Render for RunInputsSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = UiTheme::read(cx).clone();
        let c = &theme.colors;
        let mut form = div().flex().flex_col().gap(px(12.));
        for (index, (input, field)) in self.request.inputs.iter().zip(&self.fields).enumerate() {
            let label = div()
                .flex()
                .items_center()
                .gap(px(4.))
                .text_sm()
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .child(input.name.clone())
                .when(input.required, |this| {
                    this.child(div().text_color(c.destructive).child("*"))
                });
            let description = (!input.description.is_empty()).then(|| {
                div()
                    .text_xs()
                    .text_color(c.muted_foreground)
                    .child(input.description.clone())
            });
            let control = match field {
                Field::Text(state) => Input::new(state)
                    .aria_label(input.name.clone())
                    .into_any_element(),
                Field::Bool(on) => {
                    let on = *on;
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_sm()
                        .child(
                            Checkbox::new(("run-inputs.bool", index))
                                .checked(on)
                                .aria_label(input.name.clone())
                                .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                                    this.set_bool(index, *checked, cx);
                                })),
                        )
                        .child(if on { "true" } else { "false" })
                        .into_any_element()
                }
                Field::Choice {
                    options,
                    selected,
                    menu,
                } => {
                    let style = theme.clone();
                    let current = options.get(*selected).cloned().unwrap_or_default();
                    div()
                        .flex()
                        .child(
                            Menu::new(menu, input.name.clone())
                                .trigger_style_with(move |button| {
                                    style_button(
                                        button,
                                        false,
                                        ButtonVariant::Outline,
                                        ButtonSize::Sm,
                                        &style,
                                    )
                                })
                                .trigger(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .min_w(px(160.))
                                        .child(div().flex_1().child(current))
                                        .child(
                                            lucide(LucideIcon::ChevronDown)
                                                .size(px(12.))
                                                .text_color(c.muted_foreground),
                                        ),
                                ),
                        )
                        .into_any_element()
                }
            };
            form = form.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(label)
                    .when_some(description, gpui_kit::ParentElement::child)
                    .child(control),
            );
        }
        if self.request.variables {
            let mut list = div().flex().flex_col().gap(px(6.)).child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child("Variables"),
                    )
                    .child(
                        Button::new("run-inputs.add-variable")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .child(
                                lucide(LucideIcon::Plus)
                                    .size(px(13.))
                                    .text_color(c.foreground),
                            )
                            .label("Add Variable")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_variable(window, cx);
                            })),
                    ),
            );
            for (index, (key, value)) in self.variables.iter().enumerate() {
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .w(px(170.))
                                .flex_shrink_0()
                                .child(Input::new(key).aria_label("Variable name")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(value).aria_label("Variable value")),
                        )
                        .child(
                            div()
                                .id(("run-inputs.remove-variable", index))
                                .flex_none()
                                .p(px(4.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(|s| s.bg(c.accent))
                                .tooltip(|_, cx| {
                                    crate::ui::tooltip::text_tooltip("Remove variable".into(), cx)
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.remove_variable(index, cx);
                                }))
                                .child(
                                    lucide(LucideIcon::X)
                                        .size(px(13.))
                                        .text_color(c.muted_foreground),
                                ),
                        ),
                );
            }
            if self.variables.is_empty() {
                list = list.child(
                    div()
                        .text_xs()
                        .text_color(c.muted_foreground)
                        .child("Pipeline variables override the ones in the file and project."),
                );
            }
            form = form.child(list);
        }
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(dialog_title("run-inputs.title", cx).child(format!("Run {}", self.request.name)))
            .child(
                dialog_description("run-inputs.description", cx)
                    .child(format!("Starts it on {}.", self.request.branch)),
            )
            .child(form)
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_xs().text_color(c.destructive).child(error))
            })
            .child(
                dialog_footer(cx)
                    .child(
                        Button::new("run-inputs.cancel")
                            .variant(ButtonVariant::Outline)
                            .label("Cancel")
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(RunInputsEvent::Dismissed)),
                            ),
                    )
                    .child(
                        Button::new("run-inputs.start")
                            .label("Run")
                            .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(name: &str, kind: InputKind, required: bool) -> WorkflowInput {
        WorkflowInput {
            name: name.to_owned(),
            description: String::new(),
            kind,
            default: None,
            required,
            numeric: false,
        }
    }

    #[test]
    fn leaves_out_empty_optional_inputs_and_types_the_rest() {
        let inputs = [
            input("env", InputKind::Text, true),
            input("note", InputKind::Text, false),
            input("dry", InputKind::Boolean, false),
            input("count", InputKind::Number, false),
        ];
        let run = build_inputs(
            &inputs,
            &[
                FieldValue::Text(" prod ".into()),
                FieldValue::Text(String::new()),
                FieldValue::Bool(false),
                FieldValue::Text("4".into()),
            ],
            &[("KEY".into(), "a b".into()), (String::new(), String::new())],
        )
        .unwrap();
        assert_eq!(
            run.inputs,
            [
                ("env".to_owned(), InputValue::Text("prod".into())),
                ("dry".to_owned(), InputValue::Bool(false)),
                ("count".to_owned(), InputValue::Number("4".into())),
            ]
        );
        assert_eq!(run.variables, [("KEY".to_owned(), "a b".to_owned())]);
    }

    #[test]
    fn says_what_to_fix() {
        let required = [input("env", InputKind::Text, true)];
        assert_eq!(
            build_inputs(&required, &[FieldValue::Text("  ".into())], &[]).unwrap_err(),
            "env is required."
        );
        let number = [input("count", InputKind::Number, false)];
        assert_eq!(
            build_inputs(&number, &[FieldValue::Text("many".into())], &[]).unwrap_err(),
            "count must be a number."
        );
        assert_eq!(
            build_inputs(&[], &[], &[(String::new(), "x".into())]).unwrap_err(),
            "Every variable needs a name."
        );
        assert!(
            build_inputs(&[], &[], &[("A B".into(), "x".into())])
                .unwrap_err()
                .contains("spaces")
        );
    }

    #[test]
    fn a_choice_among_numbers_is_sent_as_a_number() {
        let mut level = input(
            "level",
            InputKind::Choice(vec!["1".into(), "2".into()]),
            false,
        );
        level.numeric = true;
        let name = input("name", InputKind::Choice(vec!["1".into()]), false);
        let run = build_inputs(
            &[level, name],
            &[FieldValue::Text("2".into()), FieldValue::Text("1".into())],
            &[],
        )
        .unwrap();
        assert_eq!(
            serde_json::Value::Object(run.inputs_as_json()),
            serde_json::json!({"level": 2, "name": "1"})
        );
        let count = [input("count", InputKind::Number, false)];
        assert_eq!(
            build_inputs(&count, &[FieldValue::Text("inf".into())], &[]).unwrap_err(),
            "count must be a number."
        );
    }

    #[test]
    fn reads_yaml_spellings_of_on() {
        assert!(default_on(Some("true")));
        assert!(default_on(Some("True")));
        assert!(!default_on(Some("false")));
        assert!(!default_on(None));
    }
}
