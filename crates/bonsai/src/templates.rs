//! Pull request and issue templates a repository keeps in its working tree
//! (CONTEXT.md: Template), as GitHub, GitLab, Gitea and Bitbucket read them.

use std::path::Path;

use gpui_icons::{LucideIcon, lucide};
use gpui_kit::{
    App, Context, Entity, IntoElement, ParentElement as _, Styled, WeakEntity, Window, div, px,
};

use crate::ui::{
    button::{ButtonSize, ButtonVariant, style_button},
    menu::{Menu, MenuItem, MenuState},
    theme::UiTheme,
};

/// Fills `menu` with `templates`; picking one calls `apply` with its index.
pub fn fill_menu<T: 'static>(
    menu: &Entity<MenuState>,
    id: &'static str,
    templates: &[Template],
    this: WeakEntity<T>,
    apply: fn(&mut T, usize, &mut Window, &mut Context<T>),
    cx: &mut App,
) {
    let items: Vec<MenuItem> = std::iter::once(MenuItem::label(id, "Start From a Template"))
        .chain(templates.iter().enumerate().map(|(index, template)| {
            let this = this.clone();
            let item = MenuItem::new((id, index), template.name.clone());
            let item = match &template.about {
                Some(about) => item.description(about.clone()),
                None => item,
            };
            item.on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| apply(this, index, window, cx));
            })
        }))
        .collect();
    menu.update(cx, |menu, cx| menu.set_items(items, cx));
}

/// The button that opens a template menu, showing the template in use.
#[must_use]
pub fn picker(
    menu: &Entity<MenuState>,
    current: Option<&Template>,
    theme: &UiTheme,
) -> impl IntoElement {
    let c = &theme.colors;
    let style = theme.clone();
    Menu::new(menu, "Template")
        .trigger_style_with(move |button| {
            style_button(button, false, ButtonVariant::Ghost, ButtonSize::Sm, &style)
        })
        .trigger(
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .text_xs()
                .text_color(c.muted_foreground)
                .child(
                    lucide(LucideIcon::FileText)
                        .size(px(13.))
                        .text_color(c.muted_foreground),
                )
                .child(current.map_or_else(
                    || "Template".to_owned(),
                    |t| format!("Template: {}", t.name),
                ))
                .child(
                    lucide(LucideIcon::ChevronDown)
                        .size(px(12.))
                        .text_color(c.muted_foreground),
                ),
        )
}

/// One template: what a new pull request or issue starts from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    /// From the front matter's `name`, else the file name.
    pub name: String,
    /// From the front matter's `about`.
    pub about: Option<String>,
    /// A title to start from, such as `[Bug] `.
    pub title: Option<String>,
    pub labels: Vec<String>,
    pub body: String,
}

/// Single-file pull request templates, in the order hosts look for them.
const PULL_FILES: [&str; 8] = [
    ".github/pull_request_template.md",
    "pull_request_template.md",
    "docs/pull_request_template.md",
    ".gitea/pull_request_template.md",
    ".gitea/PULL_REQUEST_TEMPLATE.md",
    ".gitlab/merge_request_templates/default.md",
    ".bitbucket/pull_request_template.md",
    "PULL_REQUEST_TEMPLATE.md",
];

/// Folders of named pull request templates.
const PULL_DIRS: [&str; 4] = [
    ".github/PULL_REQUEST_TEMPLATE",
    ".github/pull_request_template",
    ".gitlab/merge_request_templates",
    ".gitea/PULL_REQUEST_TEMPLATE",
];

/// Folders of issue templates. Issue forms (`.yml`) aren't Markdown and
/// are skipped.
const ISSUE_DIRS: [&str; 5] = [
    ".github/ISSUE_TEMPLATE",
    ".github/issue_template",
    ".gitlab/issue_templates",
    ".gitea/ISSUE_TEMPLATE",
    ".gitea/issue_template",
];

/// Single-file issue templates.
const ISSUE_FILES: [&str; 3] = [
    ".github/issue_template.md",
    "issue_template.md",
    ".gitea/issue_template.md",
];

/// The pull request templates in `root`: a folder's named ones, then a
/// single default. File names match ignoring case.
#[must_use]
pub fn pull_templates(root: &Path) -> Vec<Template> {
    collect(root, &PULL_DIRS, &PULL_FILES)
}

/// The issue templates in `root`.
#[must_use]
pub fn issue_templates(root: &Path) -> Vec<Template> {
    collect(root, &ISSUE_DIRS, &ISSUE_FILES)
}

fn collect(root: &Path, dirs: &[&str], files: &[&str]) -> Vec<Template> {
    let mut templates: Vec<Template> = Vec::new();
    // By file identity: on a case-insensitive disk two spellings in the
    // lists can name the same file.
    let mut seen: Vec<FileId> = Vec::new();
    let mut add = |path: std::path::PathBuf, templates: &mut Vec<Template>| {
        let canonical = file_id(&path);
        if seen.contains(&canonical) {
            return;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Template");
        seen.push(canonical);
        templates.push(parse_template(stem, &text));
    };
    for dir in dirs {
        let Some(dir) = find(root, dir) else {
            continue;
        };
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<_> = read
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("md"))
            })
            .collect();
        paths.sort();
        for path in paths {
            add(path, &mut templates);
        }
    }
    for file in files {
        if let Some(path) = find(root, file).filter(|p| p.is_file()) {
            add(path, &mut templates);
        }
    }
    templates
}

#[cfg(unix)]
type FileId = (u64, u64);
#[cfg(not(unix))]
type FileId = std::path::PathBuf;

#[cfg(unix)]
fn file_id(path: &Path) -> FileId {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(path).map_or((0, 0), |m| (m.dev(), m.ino()))
}

#[cfg(not(unix))]
fn file_id(path: &Path) -> FileId {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// `relative` under `root`, matching each part ignoring case.
fn find(root: &Path, relative: &str) -> Option<std::path::PathBuf> {
    let mut current = root.to_path_buf();
    for part in relative.split('/') {
        let exact = current.join(part);
        if exact.exists() {
            current = exact;
            continue;
        }
        let found = std::fs::read_dir(&current).ok()?.flatten().find(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(part))
        })?;
        current = found.path();
    }
    Some(current)
}

/// Reads a template's optional YAML front matter (`name`, `about`,
/// `title`, `labels`) and its body.
#[must_use]
pub fn parse_template(stem: &str, text: &str) -> Template {
    let mut template = Template {
        name: humanize(stem),
        about: None,
        title: None,
        labels: Vec::new(),
        body: text.trim().to_owned(),
    };
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return template;
    };
    let Some(end) = rest.find("\n---") else {
        return template;
    };
    let (front, after) = rest.split_at(end);
    let body = after.trim_start_matches("\n---");
    body.trim().clone_into(&mut template.body);
    for line in front.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = unquote(value.trim());
        match key.trim() {
            "name" if !value.is_empty() => template.name = value,
            "about" if !value.is_empty() => template.about = Some(value),
            "title" if !value.is_empty() => template.title = Some(value),
            "labels" => {
                template.labels = value
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .split(',')
                    .map(|label| unquote(label.trim()))
                    .filter(|label| !label.is_empty())
                    .collect();
            }
            _ => {}
        }
    }
    template
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|v| v.strip_suffix(quote))
        {
            return inner.to_owned();
        }
    }
    value.to_owned()
}

/// `bug_report` → `Bug report`; `pull_request_template` → `Default`.
fn humanize(stem: &str) -> String {
    if stem.eq_ignore_ascii_case("pull_request_template")
        || stem.eq_ignore_ascii_case("issue_template")
        || stem.eq_ignore_ascii_case("default")
    {
        return "Default".to_owned();
    }
    let words = stem.replace(['_', '-'], " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Template".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_front_matter() {
        let template = parse_template(
            "bug_report",
            "---\nname: Bug report\nabout: Something broke\ntitle: '[Bug] '\nlabels: bug, \"needs triage\"\nassignees: ''\n---\n\n**Steps**\n1.\n",
        );
        assert_eq!(template.name, "Bug report");
        assert_eq!(template.about.as_deref(), Some("Something broke"));
        assert_eq!(template.title.as_deref(), Some("[Bug] "));
        assert_eq!(template.labels, ["bug", "needs triage"]);
        assert_eq!(template.body, "**Steps**\n1.");

        let plain = parse_template("feature-request", "## Why\n");
        assert_eq!(plain.name, "Feature request");
        assert_eq!(plain.body, "## Why");
        assert_eq!(
            parse_template("x", "---\nlabels: [a, b]\n---\nbody").labels,
            ["a", "b"]
        );
    }

    #[test]
    fn finds_templates_where_hosts_keep_them() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(pull_templates(root), []);
        std::fs::create_dir_all(root.join(".github/ISSUE_TEMPLATE")).unwrap();
        std::fs::write(
            root.join(".github/PULL_REQUEST_TEMPLATE.md"),
            "## Summary\n",
        )
        .unwrap();
        std::fs::write(
            root.join(".github/ISSUE_TEMPLATE/bug.md"),
            "---\nname: Bug\n---\nWhat happened?",
        )
        .unwrap();
        std::fs::write(root.join(".github/ISSUE_TEMPLATE/config.yml"), "x: 1").unwrap();
        std::fs::create_dir_all(root.join(".gitlab/merge_request_templates")).unwrap();
        std::fs::write(
            root.join(".gitlab/merge_request_templates/Release.md"),
            "Release notes",
        )
        .unwrap();

        let pulls = pull_templates(root);
        let names: Vec<&str> = pulls.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Release", "Default"]);
        assert_eq!(pulls[1].body, "## Summary");

        let issues = issue_templates(root);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].name, "Bug");
        assert_eq!(issues[0].body, "What happened?");
    }
}
