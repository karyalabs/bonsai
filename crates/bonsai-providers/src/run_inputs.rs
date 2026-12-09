//! What a CI run can be started with besides its branch: the inputs a
//! workflow file declares, read from the file, and the values sent for
//! them. GitHub, Gitea and Forgejo read `on.workflow_dispatch.inputs`,
//! GitLab `spec:inputs` (plus free-form variables), Bitbucket a custom
//! pipeline's `variables`, and Azure DevOps the pipeline's runtime
//! `parameters`.

use serde_json::{Map, Value};

use crate::{ProviderKind, mini_yaml::Yaml};

/// The id prefix of a Bitbucket custom pipeline, before its name.
pub const BITBUCKET_CUSTOM: &str = "custom:";

/// What kind of value an input takes, and so how it's asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputKind {
    Text,
    /// A checkbox.
    Boolean,
    /// One of a list.
    Choice(Vec<String>),
    Number,
    /// A deployment environment's name (GitHub).
    Environment,
}

/// One input a workflow declares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowInput {
    pub name: String,
    /// What it's for, or its display name; empty when the file says none.
    pub description: String,
    pub kind: InputKind,
    /// The value it starts with, as written.
    pub default: Option<String>,
    /// Whether a run can't start without a value.
    pub required: bool,
    /// Whether a [`InputKind::Choice`] is among numbers, so its value is
    /// sent as one to a host that checks types (GitLab `type: number` with
    /// `options`).
    pub numeric: bool,
}

impl WorkflowInput {
    fn new(name: &str, kind: InputKind) -> Self {
        Self {
            name: name.to_owned(),
            description: String::new(),
            kind,
            default: None,
            required: false,
            numeric: false,
        }
    }
}

/// A value given for one input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputValue {
    Text(String),
    Bool(bool),
    /// A number as typed.
    Number(String),
}

impl InputValue {
    /// As text, for hosts that take every input as a string.
    #[must_use]
    pub fn as_text(&self) -> String {
        match self {
            InputValue::Text(text) | InputValue::Number(text) => text.clone(),
            InputValue::Bool(value) => value.to_string(),
        }
    }

    /// As JSON, for hosts that check an input's type.
    #[must_use]
    pub fn to_json(&self) -> Value {
        match self {
            InputValue::Text(text) => Value::String(text.clone()),
            InputValue::Bool(value) => Value::Bool(*value),
            // As written when that's a JSON number, else by its value
            // (`+3`, `1.`), else as text for the host to turn down.
            InputValue::Number(text) => {
                let text = text.trim();
                text.parse::<serde_json::Number>()
                    .ok()
                    .or_else(|| {
                        text.parse::<f64>()
                            .ok()
                            .and_then(serde_json::Number::from_f64)
                    })
                    .map_or_else(|| Value::String(text.to_owned()), Value::Number)
            }
        }
    }
}

/// What a CI run is started with besides its branch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunInputs {
    /// Values for the inputs the workflow declares, by name.
    pub inputs: Vec<(String, InputValue)>,
    /// Free-form variables, on hosts that take them
    /// ([`crate::Provider::can_set_run_variables`]).
    pub variables: Vec<(String, String)>,
}

impl RunInputs {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inputs.is_empty() && self.variables.is_empty()
    }

    /// The inputs as a JSON object of strings.
    #[must_use]
    pub fn inputs_as_strings(&self) -> Map<String, Value> {
        self.inputs
            .iter()
            .map(|(name, value)| (name.clone(), Value::String(value.as_text())))
            .collect()
    }

    /// The inputs as a JSON object of typed values.
    #[must_use]
    pub fn inputs_as_json(&self) -> Map<String, Value> {
        self.inputs
            .iter()
            .map(|(name, value)| (name.clone(), value.to_json()))
            .collect()
    }

    /// The variables as `[{"key", "value"}]`, as GitLab and Bitbucket take
    /// them.
    #[must_use]
    pub fn variables_as_list(&self) -> Vec<Value> {
        self.variables
            .iter()
            .map(|(key, value)| serde_json::json!({ "key": key, "value": value }))
            .collect()
    }
}

/// The inputs `workflow` declares in its file, `yaml`, in file order.
/// Inputs Bonsai can't ask for (GitLab arrays, Azure DevOps objects and
/// steps) are left out, so the host uses their defaults.
#[must_use]
pub fn workflow_inputs(kind: ProviderKind, workflow_id: &str, yaml: &str) -> Vec<WorkflowInput> {
    let root = crate::mini_yaml::parse(yaml);
    match kind {
        ProviderKind::GitHub | ProviderKind::Gitea => dispatch_inputs(&root),
        ProviderKind::GitLab => gitlab_inputs(&root),
        ProviderKind::Bitbucket => workflow_id
            .strip_prefix(BITBUCKET_CUSTOM)
            .map_or_else(Vec::new, |name| bitbucket_variables(&root, name)),
        ProviderKind::AzureDevOps => azure_parameters(&root),
    }
}

/// The custom pipelines a `bitbucket-pipelines.yml` defines, by name: the
/// ones that can only be started by hand, with variables.
#[must_use]
pub fn bitbucket_custom_pipelines(yaml: &str) -> Vec<String> {
    crate::mini_yaml::parse(yaml)
        .get("pipelines")
        .and_then(|p| p.get("custom"))
        .and_then(Yaml::as_map)
        .map_or_else(Vec::new, |custom| {
            custom.iter().map(|(name, _)| name.clone()).collect()
        })
}

/// A scalar's text, for a description or default.
fn text(value: Option<&Yaml>) -> Option<String> {
    match value? {
        Yaml::Scalar(text) => Some(text.clone()),
        _ => None,
    }
}

fn options(value: Option<&Yaml>) -> Vec<String> {
    value.and_then(Yaml::as_seq).map_or_else(Vec::new, |items| {
        items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect()
    })
}

/// `on.workflow_dispatch.inputs`, as GitHub, Gitea and Forgejo read it.
fn dispatch_inputs(root: &Yaml) -> Vec<WorkflowInput> {
    let Some(inputs) = root
        .get("on")
        .or_else(|| root.get("true"))
        .and_then(|on| on.get("workflow_dispatch"))
        .and_then(|dispatch| dispatch.get("inputs"))
        .and_then(Yaml::as_map)
    else {
        return Vec::new();
    };
    inputs
        .iter()
        .map(|(name, spec)| {
            let kind = match spec.get("type").and_then(Yaml::as_str).unwrap_or("string") {
                "boolean" => InputKind::Boolean,
                "number" => InputKind::Number,
                "environment" => InputKind::Environment,
                "choice" => InputKind::Choice(options(spec.get("options"))),
                _ => InputKind::Text,
            };
            WorkflowInput {
                description: text(spec.get("description")).unwrap_or_default(),
                default: text(spec.get("default")),
                required: spec.get("required").and_then(Yaml::as_bool) == Some(true),
                ..WorkflowInput::new(name, kind)
            }
        })
        .collect()
}

/// `spec:inputs` in a `.gitlab-ci.yml` header. An input with no default
/// must be given.
fn gitlab_inputs(root: &Yaml) -> Vec<WorkflowInput> {
    let Some(inputs) = root
        .get("spec")
        .and_then(|spec| spec.get("inputs"))
        .and_then(Yaml::as_map)
    else {
        return Vec::new();
    };
    inputs
        .iter()
        .filter_map(|(name, spec)| {
            let choices = options(spec.get("options"));
            let declared = spec.get("type").and_then(Yaml::as_str).unwrap_or("string");
            let kind = match declared {
                "boolean" => InputKind::Boolean,
                "number" if choices.is_empty() => InputKind::Number,
                "string" | "number" if !choices.is_empty() => InputKind::Choice(choices),
                "string" => InputKind::Text,
                _ => return None,
            };
            let default = text(spec.get("default"));
            Some(WorkflowInput {
                description: text(spec.get("description")).unwrap_or_default(),
                required: spec.get("default").is_none(),
                default,
                numeric: declared == "number",
                ..WorkflowInput::new(name, kind)
            })
        })
        .collect()
}

/// The `variables` a Bitbucket custom pipeline asks for.
fn bitbucket_variables(root: &Yaml, pipeline: &str) -> Vec<WorkflowInput> {
    let Some(steps) = root
        .get("pipelines")
        .and_then(|p| p.get("custom"))
        .and_then(|custom| custom.get(pipeline))
        .and_then(Yaml::as_seq)
    else {
        return Vec::new();
    };
    steps
        .iter()
        .filter_map(|step| step.get("variables").and_then(Yaml::as_seq))
        .flatten()
        .filter_map(|variable| {
            let name = variable.get("name")?.as_str()?;
            let allowed = options(variable.get("allowed-values"));
            let kind = if allowed.is_empty() {
                InputKind::Text
            } else {
                InputKind::Choice(allowed)
            };
            Some(WorkflowInput {
                description: text(variable.get("description")).unwrap_or_default(),
                default: text(variable.get("default")),
                ..WorkflowInput::new(name, kind)
            })
        })
        .collect()
}

/// An Azure Pipelines file's runtime `parameters`. One with no default
/// and no values must be given.
fn azure_parameters(root: &Yaml) -> Vec<WorkflowInput> {
    let Some(parameters) = root.get("parameters").and_then(Yaml::as_seq) else {
        return Vec::new();
    };
    parameters
        .iter()
        .filter_map(|parameter| {
            let name = parameter.get("name")?.as_str()?;
            let values = options(parameter.get("values"));
            let kind = match parameter
                .get("type")
                .and_then(Yaml::as_str)
                .unwrap_or("string")
            {
                "boolean" => InputKind::Boolean,
                "string" | "number" if !values.is_empty() => InputKind::Choice(values.clone()),
                "number" => InputKind::Number,
                "string" => InputKind::Text,
                _ => return None,
            };
            let default = text(parameter.get("default"));
            Some(WorkflowInput {
                description: text(parameter.get("displayName")).unwrap_or_default(),
                required: default.is_none() && values.is_empty(),
                default,
                ..WorkflowInput::new(name, kind)
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_github_dispatch_inputs_of_every_type() {
        let yaml = r#"
name: Deploy
on:
  push:
    branches: [main]
  workflow_dispatch:
    inputs:
      environment:
        description: 'Where to deploy'
        type: environment
        required: true
      level:
        description: Log level
        type: choice
        options:
          - info
          - warning
          - debug
        default: warning
      dry_run:
        type: boolean
        default: true
      replicas:
        type: number
        default: 3
      note:
        description: "A note, # not a comment"
jobs:
  deploy:
    runs-on: ubuntu-latest
"#;
        let inputs = workflow_inputs(ProviderKind::GitHub, "1", yaml);
        let names: Vec<_> = inputs.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            ["environment", "level", "dry_run", "replicas", "note"]
        );
        assert_eq!(inputs[0].kind, InputKind::Environment);
        assert!(inputs[0].required);
        assert_eq!(inputs[0].description, "Where to deploy");
        assert_eq!(
            inputs[1].kind,
            InputKind::Choice(vec!["info".into(), "warning".into(), "debug".into()])
        );
        assert_eq!(inputs[1].default.as_deref(), Some("warning"));
        assert_eq!(inputs[2].kind, InputKind::Boolean);
        assert_eq!(inputs[2].default.as_deref(), Some("true"));
        assert_eq!(inputs[3].kind, InputKind::Number);
        assert_eq!(inputs[4].kind, InputKind::Text);
        assert!(!inputs[4].required);
        assert_eq!(inputs[4].description, "A note, # not a comment");
    }

    #[test]
    fn a_workflow_without_dispatch_inputs_has_none() {
        for yaml in [
            "on: workflow_dispatch\n",
            "on: [push, workflow_dispatch]\n",
            "on:\n  workflow_dispatch:\n",
            "on:\n  push:\n",
            "",
        ] {
            assert!(
                workflow_inputs(ProviderKind::Gitea, "ci.yml", yaml).is_empty(),
                "{yaml}"
            );
        }
    }

    #[test]
    fn reads_gitlab_spec_inputs_from_the_header() {
        let yaml = "spec:\n  inputs:\n    environment:\n      default: staging\n      options: [staging, production]\n    scan:\n      type: boolean\n      default: false\n    level:\n      type: number\n    tags:\n      type: array\n      default: []\n    name:\n      description: Who\n---\nbuild:\n  script: make\n";
        let inputs = workflow_inputs(ProviderKind::GitLab, "pipeline", yaml);
        let names: Vec<_> = inputs.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["environment", "scan", "level", "name"]);
        assert!(!inputs[0].numeric);
        let sized = workflow_inputs(
            ProviderKind::GitLab,
            "pipeline",
            "spec:\n  inputs:\n    size:\n      type: number\n      options: [1, 2]\n      default: 1\n",
        );
        assert_eq!(
            sized[0].kind,
            InputKind::Choice(vec!["1".into(), "2".into()])
        );
        assert!(sized[0].numeric);
        assert_eq!(
            inputs[0].kind,
            InputKind::Choice(vec!["staging".into(), "production".into()])
        );
        assert!(!inputs[0].required);
        assert_eq!(inputs[1].default.as_deref(), Some("false"));
        assert!(inputs[2].required);
        assert_eq!(inputs[3].description, "Who");
        assert_eq!(
            workflow_inputs(ProviderKind::GitLab, "pipeline", "build:\n  script: make\n"),
            Vec::<WorkflowInput>::new()
        );
    }

    #[test]
    fn reads_bitbucket_custom_pipeline_variables() {
        let yaml = "pipelines:\n  default:\n    - step:\n        script: [make]\n  custom:\n    deploy:\n      - variables:\n          - name: Environment\n            default: production\n            allowed-values:\n              - dev\n              - production\n          - name: Version\n            description: Tag to ship\n      - step:\n          script:\n            - ./deploy $Environment\n    nightly:\n      - step:\n          script: [make]\n";
        assert_eq!(bitbucket_custom_pipelines(yaml), ["deploy", "nightly"]);
        let inputs = workflow_inputs(ProviderKind::Bitbucket, "custom:deploy", yaml);
        assert_eq!(inputs.len(), 2);
        assert_eq!(
            inputs[0].kind,
            InputKind::Choice(vec!["dev".into(), "production".into()])
        );
        assert_eq!(inputs[0].default.as_deref(), Some("production"));
        assert_eq!(inputs[1].description, "Tag to ship");
        assert_eq!(
            workflow_inputs(ProviderKind::Bitbucket, "custom:nightly", yaml),
            Vec::<WorkflowInput>::new()
        );
        assert_eq!(
            workflow_inputs(ProviderKind::Bitbucket, "pipeline", yaml),
            Vec::<WorkflowInput>::new()
        );
    }

    #[test]
    fn reads_azure_runtime_parameters() {
        let yaml = "parameters:\n- name: image\n  displayName: Pool image\n  type: string\n  default: ubuntu-latest\n  values:\n  - windows-latest\n  - ubuntu-latest\n- name: debug\n  type: boolean\n  default: false\n- name: retries\n  type: number\n  default: 2\n- name: message\n- name: steps\n  type: stepList\n  default: []\ntrigger:\n- main\n";
        let inputs = workflow_inputs(ProviderKind::AzureDevOps, "5", yaml);
        let names: Vec<_> = inputs.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["image", "debug", "retries", "message"]);
        assert_eq!(inputs[0].description, "Pool image");
        assert!(matches!(inputs[0].kind, InputKind::Choice(_)));
        assert_eq!(inputs[1].kind, InputKind::Boolean);
        assert_eq!(inputs[2].kind, InputKind::Number);
        assert!(inputs[3].required);
        assert!(!inputs[0].required);
    }

    #[test]
    fn values_turn_into_strings_or_typed_json() {
        let inputs = RunInputs {
            inputs: vec![
                ("a".into(), InputValue::Bool(true)),
                ("b".into(), InputValue::Number("3".into())),
                ("c".into(), InputValue::Number("x".into())),
                ("d".into(), InputValue::Text("hi".into())),
            ],
            variables: vec![("K".into(), "v".into())],
        };
        assert_eq!(
            Value::Object(inputs.inputs_as_strings()),
            serde_json::json!({"a": "true", "b": "3", "c": "x", "d": "hi"})
        );
        assert_eq!(
            Value::Object(inputs.inputs_as_json()),
            serde_json::json!({"a": true, "b": 3, "c": "x", "d": "hi"})
        );
        assert_eq!(
            inputs.variables_as_list(),
            [serde_json::json!({"key": "K", "value": "v"})]
        );
    }
}
