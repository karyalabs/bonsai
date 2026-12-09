//! Azure Boards work items, shown as a repository's issues: the open ones
//! are the project's work items whose state isn't in the Completed or
//! Removed category of their type.

use std::fmt::Write as _;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{AzureDevOps, IdentityRef, PER_PAGE, VERSION, parts};
use crate::{
    Comment, Error, HttpClient, Issue, ItemEdit, ItemQuery, ItemState, Label, NewIssue, Page,
    Request, Result, StateFilter, percent_encode,
};

/// The most work items a list reads ids of; the list pages through them.
const MOST: u32 = 200;
/// Get Comments is a preview API; 7.1-preview.4 is its newest version.
pub(super) const COMMENTS_VERSION: &str = "api-version=7.1-preview.4";
/// Add Comment's documented version.
const ADD_COMMENT_VERSION: &str = "api-version=7.0-preview.3";
/// The states of the processes Azure DevOps ships that end a work item,
/// for a project whose types don't say.
const DONE_STATES: [&str; 4] = ["Closed", "Done", "Removed", "Completed"];
/// What New Issue opens, in order of preference: Basic and CMMI have
/// Issue, Agile and Scrum Bug, and every process Task.
const NEW_TYPES: [&str; 3] = ["Issue", "Bug", "Task"];
/// Where a Bug keeps its description.
const REPRO_STEPS: &str = "Microsoft.VSTS.TCM.ReproSteps";
const DESCRIPTION: &str = "System.Description";

/// A WIQL string literal.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

impl<C: HttpClient> AzureDevOps<C> {
    /// `{base}/{org}/{project}`, the project's web page.
    fn project_home(&self, full_name: &str) -> Result<String> {
        let (org, project, _) = parts(full_name)?;
        Ok(format!(
            "{}/{}/{}",
            self.instance.base,
            percent_encode(org),
            percent_encode(project)
        ))
    }

    /// The project's work item types that are in use.
    async fn work_item_types(&self, token: &str, full_name: &str) -> Result<Vec<WorkItemType>> {
        let list: super::List<WorkItemType> = self
            .get(
                token,
                format!(
                    "{}/wit/workitemtypes?{VERSION}",
                    self.project_api(full_name)?
                ),
            )
            .await?;
        Ok(list.value.into_iter().filter(|t| !t.is_disabled).collect())
    }

    pub(super) async fn work_items(
        &self,
        token: &str,
        full_name: &str,
        query: &ItemQuery,
    ) -> Result<Page<Issue>> {
        let skip: usize = query
            .cursor
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(|_| Error::Rejected("That page link is not from Azure DevOps.".to_owned()))?
            .unwrap_or(0);
        // Work items have no milestone here, so nothing matches one.
        let searched = match &query.search {
            Some(search) => match crate::search::wiql_conditions(search) {
                Some(conditions) => conditions,
                None => {
                    return Ok(Page {
                        items: Vec::new(),
                        next: None,
                    });
                }
            },
            None => String::new(),
        };
        let states = States::of(&self.work_item_types(token, full_name).await?);
        let done = states
            .done
            .iter()
            .map(|s| quote(s))
            .collect::<Vec<_>>()
            .join(", ");
        let mut filter = match query.state {
            StateFilter::Open => format!(" AND [System.State] NOT IN ({done})"),
            StateFilter::Closed => format!(" AND [System.State] IN ({done})"),
            StateFilter::All => String::new(),
        };
        filter.push_str(&searched);
        // Leaves out the types boards hide, such as test cases and code
        // review requests.
        let hidden = " AND [System.WorkItemType] NOT IN GROUP 'Microsoft.HiddenCategory'";
        let found = match self.wiql(token, full_name, hidden, &filter).await {
            // A project that doesn't take the category still lists its
            // work items, the hidden types among them.
            Err(Error::Rejected(_) | Error::Status { status: 400, .. }) => {
                self.wiql(token, full_name, "", &filter).await?
            }
            found => found?,
        };
        let ids: Vec<u64> = found
            .work_items
            .iter()
            .map(|w| w.id)
            .skip(skip)
            .take(PER_PAGE as usize)
            .collect();
        let next = (found.work_items.len() > skip + ids.len() && !ids.is_empty())
            .then(|| (skip + ids.len()).to_string());
        if ids.is_empty() {
            return Ok(Page {
                items: Vec::new(),
                next: None,
            });
        }
        // Azure DevOps answers `null` for each one that went away since.
        let list: super::List<Option<WorkItem>> = self
            .get(
                token,
                format!(
                    "{}/wit/workitems?ids={}&errorPolicy=omit&{VERSION}",
                    self.project_api(full_name)?,
                    ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",")
                ),
            )
            .await?;
        // In the query's order; ones that went away since are left out.
        let home = self.project_home(full_name)?;
        let mut items: Vec<Issue> = Vec::with_capacity(ids.len());
        let mut found: Vec<WorkItem> = list.value.into_iter().flatten().collect();
        for id in ids {
            if let Some(index) = found.iter().position(|w| w.id == id) {
                let item = found.swap_remove(index);
                items.push(item.into_issue(&home, &states));
            }
        }
        Ok(Page { items, next })
    }

    /// The project's work items, most recently changed first, that pass
    /// the WIQL conditions `hidden` and `filter`.
    async fn wiql(
        &self,
        token: &str,
        full_name: &str,
        hidden: &str,
        filter: &str,
    ) -> Result<WiqlResult> {
        let wiql = format!(
            "SELECT [System.Id] FROM WorkItems WHERE [System.TeamProject] = @project\
             {hidden}{filter} ORDER BY [System.ChangedDate] DESC"
        );
        self.send_json(
            Request::post,
            token,
            format!(
                "{}/wit/wiql?$top={MOST}&{VERSION}",
                self.project_api(full_name)?
            ),
            &json!({ "query": wiql }),
        )
        .await
    }

    async fn work_item(&self, token: &str, full_name: &str, id: u64) -> Result<WorkItem> {
        self.get(
            token,
            format!(
                "{}/wit/workitems/{id}?{VERSION}",
                self.project_api(full_name)?
            ),
        )
        .await
    }

    /// Sends a JSON Patch document to a work item, or to `$Type` to create
    /// one.
    async fn patch_work_item(
        &self,
        token: &str,
        url: String,
        create: bool,
        operations: &Value,
    ) -> Result<WorkItem> {
        let body = operations.to_string().into_bytes();
        let request = if create {
            Request::post(url, body)
        } else {
            Request::patch(url, body)
        };
        let response = self
            .send(
                request.header("Content-Type", "application/json-patch+json"),
                token,
                "application/json",
            )
            .await?;
        self.parse(&response.body)
    }

    pub(super) async fn work_item_comments(
        &self,
        token: &str,
        full_name: &str,
        id: u64,
    ) -> Result<Vec<Comment>> {
        let list: CommentList = self
            .get(
                token,
                format!(
                    "{}/wit/workItems/{id}/comments?$top=100&order=asc&{COMMENTS_VERSION}",
                    self.project_api(full_name)?
                ),
            )
            .await?;
        let mut comments: Vec<Comment> = list
            .comments
            .into_iter()
            .filter(|c| !c.is_deleted)
            .map(WorkItemComment::into_comment)
            .collect();
        comments.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        Ok(comments)
    }

    pub(super) async fn add_work_item_comment(
        &self,
        token: &str,
        full_name: &str,
        id: u64,
        body: &str,
    ) -> Result<Comment> {
        // Comments are HTML: the text as written, line by line.
        let html = comment_html(body);
        let comment: WorkItemComment = self
            .send_json(
                Request::post,
                token,
                format!(
                    "{}/wit/workItems/{id}/comments?{ADD_COMMENT_VERSION}",
                    self.project_api(full_name)?
                ),
                &json!({ "text": html }),
            )
            .await?;
        let mut comment = comment.into_comment();
        // Show what was written, not its HTML.
        body.clone_into(&mut comment.body);
        Ok(comment)
    }

    pub(super) async fn create_work_item(
        &self,
        token: &str,
        full_name: &str,
        new: &NewIssue,
    ) -> Result<Issue> {
        let types = self.work_item_types(token, full_name).await?;
        let Some(kind) = NEW_TYPES
            .iter()
            .find_map(|name| types.iter().find(|t| t.name.eq_ignore_ascii_case(name)))
        else {
            return Err(Error::Rejected(
                "This project has no Issue, Bug or Task work items to open.".to_owned(),
            ));
        };
        let field = if kind.name.eq_ignore_ascii_case("Bug") {
            REPRO_STEPS
        } else {
            DESCRIPTION
        };
        let mut operations = vec![json!({
            "op": "add", "path": "/fields/System.Title", "value": new.title,
        })];
        if !new.body.trim().is_empty() {
            operations.push(
                json!({ "op": "add", "path": format!("/fields/{field}"), "value": new.body }),
            );
            // Written in Markdown, as Bonsai shows it.
            operations.push(json!({
                "op": "add", "path": format!("/multilineFieldsFormat/{field}"), "value": "Markdown",
            }));
        }
        let item = self
            .patch_work_item(
                token,
                format!(
                    "{}/wit/workitems/${}?{VERSION}",
                    self.project_api(full_name)?,
                    percent_encode(&kind.name)
                ),
                true,
                &Value::Array(operations),
            )
            .await?;
        Ok(item.into_issue(&self.project_home(full_name)?, &States::of(&types)))
    }

    /// Moves a work item to its type's first Completed state, or back to
    /// its first Proposed one.
    pub(super) async fn set_work_item_open(
        &self,
        token: &str,
        full_name: &str,
        id: u64,
        open: bool,
    ) -> Result<()> {
        let item = self.work_item(token, full_name, id).await?;
        let kind = item.text("System.WorkItemType").unwrap_or_default();
        let types = self.work_item_types(token, full_name).await?;
        let category = if open { "Proposed" } else { "Completed" };
        let state = types
            .iter()
            .find(|t| t.name == kind)
            .and_then(|t| t.states.iter().find(|s| s.category == category))
            .map(|s| s.name.clone())
            .ok_or_else(|| {
                Error::Rejected(format!(
                    "Bonsai can't tell which state {} this {kind}. Change it on Azure DevOps.",
                    if open { "reopens" } else { "closes" }
                ))
            })?;
        self.patch_work_item(
            token,
            format!(
                "{}/wit/workitems/{id}?{VERSION}",
                self.project_api(full_name)?
            ),
            false,
            &json!([{ "op": "add", "path": "/fields/System.State", "value": state }]),
        )
        .await?;
        Ok(())
    }

    /// Renames a work item. Its description, which may be HTML, is edited
    /// on Azure DevOps.
    pub(super) async fn edit_work_item(
        &self,
        token: &str,
        full_name: &str,
        id: u64,
        edit: &ItemEdit,
    ) -> Result<()> {
        if edit.body.is_some() || edit.labels.is_some() {
            return Err(Error::Rejected(
                "Edit a work item's description and tags on Azure DevOps.".to_owned(),
            ));
        }
        let Some(title) = &edit.title else {
            return Ok(());
        };
        self.patch_work_item(
            token,
            format!(
                "{}/wit/workitems/{id}?{VERSION}",
                self.project_api(full_name)?
            ),
            false,
            &json!([{ "op": "add", "path": "/fields/System.Title", "value": title }]),
        )
        .await?;
        Ok(())
    }
}

#[derive(Deserialize)]
struct StateColor {
    name: String,
    #[serde(default)]
    category: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkItemType {
    name: String,
    #[serde(default)]
    is_disabled: bool,
    #[serde(default)]
    states: Vec<StateColor>,
}

/// The project's states that end a work item.
struct States {
    /// Completed or Removed.
    done: Vec<String>,
    /// Removed: dropped rather than finished.
    removed: Vec<String>,
}

impl States {
    fn of(types: &[WorkItemType]) -> Self {
        let mut done: Vec<String> = Vec::new();
        let mut removed: Vec<String> = Vec::new();
        for state in types.iter().flat_map(|t| &t.states) {
            if matches!(state.category.as_str(), "Completed" | "Removed")
                && !done.contains(&state.name)
            {
                done.push(state.name.clone());
            }
            if state.category == "Removed" && !removed.contains(&state.name) {
                removed.push(state.name.clone());
            }
        }
        if done.is_empty() {
            done = DONE_STATES.iter().map(|s| (*s).to_owned()).collect();
            removed = vec!["Removed".to_owned()];
        }
        Self { done, removed }
    }
}

#[derive(Deserialize)]
struct WorkItemRef {
    id: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WiqlResult {
    #[serde(default)]
    work_items: Vec<WorkItemRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkItem {
    id: u64,
    #[serde(default)]
    fields: serde_json::Map<String, Value>,
    /// Which long text fields are Markdown rather than HTML.
    #[serde(default)]
    multiline_fields_format: std::collections::HashMap<String, String>,
}

impl WorkItem {
    fn text(&self, field: &str) -> Option<String> {
        self.fields
            .get(field)
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    fn identity(&self, field: &str) -> Option<IdentityRef> {
        serde_json::from_value(self.fields.get(field)?.clone()).ok()
    }

    /// A long text field as Markdown.
    fn long_text(&self, field: &str) -> Option<String> {
        let text = self.text(field).filter(|t| !t.trim().is_empty())?;
        let markdown = self
            .multiline_fields_format
            .get(field)
            .is_some_and(|f| f.eq_ignore_ascii_case("markdown"));
        Some(if markdown { text } else { html_text(&text) })
    }

    /// `project` is the project's web page.
    fn into_issue(self, project: &str, states: &States) -> Issue {
        let state = self.text("System.State").unwrap_or_default();
        let closed = states.done.contains(&state);
        Issue {
            number: self.id,
            title: self.text("System.Title").unwrap_or_default(),
            body: self
                .long_text(DESCRIPTION)
                .or_else(|| self.long_text(REPRO_STEPS))
                .unwrap_or_default(),
            author: self
                .identity("System.CreatedBy")
                .unwrap_or_default()
                .into_person(),
            state: if closed {
                ItemState::Closed
            } else {
                ItemState::Open
            },
            not_planned: states.removed.contains(&state),
            // The type and state, as boards show them. Only tags are labels.
            kinds: self
                .text("System.WorkItemType")
                .into_iter()
                .chain(Some(state).filter(|s| !s.is_empty()))
                .collect(),
            labels: self
                .text("System.Tags")
                .unwrap_or_default()
                .split(';')
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .map(|name| Label { name, color: None })
                .collect(),
            assignees: self
                .identity("System.AssignedTo")
                .and_then(|p| p.unique_name.or(p.display_name))
                .into_iter()
                .collect(),
            milestone: None,
            comments: self
                .fields
                .get("System.CommentCount")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok()),
            created_at: self.text("System.CreatedDate").unwrap_or_default(),
            updated_at: self.text("System.ChangedDate").unwrap_or_default(),
            web_url: format!("{project}/_workitems/edit/{}", self.id),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkItemComment {
    /// The reference names it `id`; its samples, `commentId`.
    id: Option<u64>,
    comment_id: Option<u64>,
    #[serde(default)]
    text: String,
    format: Option<String>,
    #[serde(default)]
    created_by: IdentityRef,
    #[serde(default)]
    created_date: String,
    #[serde(default)]
    is_deleted: bool,
}

impl WorkItemComment {
    fn into_comment(self) -> Comment {
        let markdown = self
            .format
            .as_deref()
            .is_some_and(|f| f.eq_ignore_ascii_case("markdown"));
        Comment {
            id: crate::types::comment_id(self.comment_id.or(self.id).unwrap_or(0)),
            author: self.created_by.into_person(),
            body: if markdown {
                self.text
            } else {
                html_text(&self.text)
            },
            created_at: self.created_date,
            reactions: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
struct CommentList {
    #[serde(default)]
    comments: Vec<WorkItemComment>,
}

pub(super) fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A comment written in Markdown as the HTML a work item takes: the text as
/// written, line by line, with Markdown images (such as an attached
/// screenshot) shown and links to web pages made links.
pub(super) fn comment_html(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(start) = rest.find('[') {
        let image = start > 0 && rest.as_bytes()[start - 1] == b'!';
        let Some((label, url, end)) = markdown_link(&rest[start..]) else {
            out.push_str(&escape_html(&rest[..=start]));
            rest = &rest[start + 1..];
            continue;
        };
        let before = if image {
            &rest[..start - 1]
        } else {
            &rest[..start]
        };
        out.push_str(&escape_html(before));
        let (label, url) = (escape_html(&label), escape_html(url));
        if image {
            let _ = write!(out, "<img src=\"{url}\" alt=\"{label}\">");
        } else {
            let _ = write!(out, "<a href=\"{url}\">{label}</a>");
        }
        rest = &rest[start + end..];
    }
    out.push_str(&escape_html(rest));
    out.replace('\n', "<br>")
}

/// `[label](url)` at the start of `text`, for a web URL: the label without
/// its escapes, the URL, and the length of the whole.
fn markdown_link(text: &str) -> Option<(String, &str, usize)> {
    let close = text.find("](")?;
    let raw = &text[1..close];
    // A label holds no line break, and no `[` but an escaped one.
    if raw.contains('\n') || raw.replace("\\[", "").contains('[') {
        return None;
    }
    let after = &text[close + 2..];
    let (url, len) = if let Some(inner) = after.strip_prefix('<') {
        let end = inner.find('>')?;
        inner[end + 1..].starts_with(')').then_some(())?;
        (&inner[..end], close + 2 + end + 3)
    } else {
        let end = after.find(')')?;
        (&after[..end], close + 2 + end + 1)
    };
    let web = url.starts_with("https://") || url.starts_with("http://");
    if !web || url.contains('\n') {
        return None;
    }
    let mut label = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            label.extend(chars.next());
        } else {
            label.push(c);
        }
    }
    Some((label, url, len))
}

/// The text of a work item's HTML: paragraphs and line breaks kept, list
/// items as Markdown bullets, tags dropped and entities decoded.
fn html_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    // The lists the text is in: the next number of each numbered one.
    let mut lists: Vec<Option<u32>> = Vec::new();
    // Where the last list marker ends, for a paragraph that opens an item.
    let mut marker = usize::MAX;
    while let Some(start) = rest.find('<') {
        out.push_str(&decode_entities(&rest[..start]));
        // A `<` that opens no tag, as in `a < b`, is text.
        let opens = rest[start + 1..]
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?'));
        if !opens {
            out.push('<');
            rest = &rest[start + 1..];
            continue;
        }
        let Some(end) = rest[start..].find('>') else {
            out.push_str(&decode_entities(&rest[start..]));
            rest = "";
            break;
        };
        let tag = rest[start + 1..start + end].trim().to_ascii_lowercase();
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect();
        let closing = tag.starts_with('/');
        match (name.as_str(), closing) {
            ("ul", false) => lists.push(None),
            ("ol", false) => lists.push(Some(1)),
            ("ul" | "ol", true) => {
                lists.pop();
            }
            _ => {}
        }
        match (name.as_str(), closing) {
            ("br", _) => out.push('\n'),
            ("img", false) => {
                let raw = &rest[start + 1..start + end];
                if let Some(src) = attribute(raw, "src") {
                    let alt = attribute(raw, "alt").unwrap_or_default();
                    let _ = write!(out, "![{alt}]({src})");
                }
            }
            ("li", false) => {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                // A list inside a list is indented under its item.
                for _ in 1..lists.len() {
                    out.push_str("  ");
                }
                match lists.last_mut() {
                    Some(Some(next)) => {
                        let _ = write!(out, "{next}. ");
                        *next = next.saturating_add(1);
                    }
                    _ => out.push_str("- "),
                }
                marker = out.len();
            }
            (
                "p" | "div" | "ul" | "ol" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "pre"
                | "blockquote" | "table" | "tr",
                _,
            )
            | ("li", true)
                if !out.is_empty() && !out.ends_with("\n\n") && out.len() != marker =>
            {
                out.push('\n');
                if closing && !matches!(name.as_str(), "li" | "tr") {
                    out.push('\n');
                }
            }
            _ => {}
        }
        rest = &rest[start + end + 1..];
    }
    out.push_str(&decode_entities(rest));
    // No more than one blank line in a row, none at the ends.
    let mut text = String::with_capacity(out.len());
    let mut blank = 0;
    for line in out.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            continue;
        }
        if !text.is_empty() {
            text.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        blank = 0;
        text.push_str(line);
    }
    text
}

/// An attribute's value in a tag's text, such as `src` in
/// `img src="a.png" alt="A"`, decoded.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find(name) {
        let at = from + at;
        from = at + name.len();
        let boundary = at == 0 || lower.as_bytes()[at - 1].is_ascii_whitespace();
        let after = lower[from..].trim_start();
        if !boundary || !after.starts_with('=') {
            continue;
        }
        let value = tag[tag.len() - after.len() + 1..].trim_start();
        let (quote, value) = match value.chars().next()? {
            q @ ('"' | '\'') => (Some(q), &value[1..]),
            _ => (None, value),
        };
        let end = match quote {
            Some(q) => value.find(q)?,
            None => value.find(char::is_whitespace).unwrap_or(value.len()),
        };
        return Some(decode_entities(&value[..end]));
    }
    None
}

fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let entity = after
            .find(';')
            .filter(|end| *end <= 10)
            .map(|end| (&after[..end], end));
        let decoded = entity.and_then(|(name, end)| {
            let ch = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                _ => name
                    .strip_prefix("#x")
                    .or_else(|| name.strip_prefix("#X"))
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                    .or_else(|| name.strip_prefix('#').and_then(|n| n.parse().ok()))
                    .and_then(char::from_u32),
            }?;
            Some((ch, end))
        });
        if let Some((ch, end)) = decoded {
            out.push(ch);
            rest = &after[end + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_text_of_html() {
        assert_eq!(
            html_text(
                "<div>Sign-in fails &amp; loops.</div><div><br></div><ul><li>Open the app</li><li>Tap &quot;Sign in&quot;</li></ul><ol><li>One</li><li>Two</li></ol><p>Seen on 2.1&nbsp;&lt;beta&gt; &#8212; Ada</p>"
            ),
            "Sign-in fails & loops.\n\n- Open the app\n- Tap \"Sign in\"\n\n1. One\n2. Two\n\nSeen on 2.1 <beta> \u{2014} Ada"
        );
        assert_eq!(html_text("Plain text, no tags"), "Plain text, no tags");
        assert_eq!(
            html_text("if a < b and c > d, <b>stop</b> <"),
            "if a < b and c > d, stop <"
        );
        assert_eq!(
            html_text("<ul><li><p>One</p><ol><li>Inner</li></ol></li><li><div>Two</div></li></ul>"),
            "- One\n\n  1. Inner\n\n- Two"
        );
        assert_eq!(html_text("a &unknown; b & c"), "a &unknown; b & c");
        assert_eq!(quote("it's"), "'it''s'");
        assert_eq!(
            html_text(
                "<p>See <img src=\"https://dev.azure.com/a/_apis/wit/attachments/1?fileName=x.png\" alt=\"x.png\"></p>"
            ),
            "See ![x.png](https://dev.azure.com/a/_apis/wit/attachments/1?fileName=x.png)"
        );
    }

    #[test]
    fn writes_attached_images_and_links_as_html() {
        assert_eq!(
            comment_html(
                "Broken <here>:\n![shot.png](https://dev.azure.com/a/_apis/wit/attachments/1?fileName=shot.png&x=1)\nand [log.txt](https://h/l) or [not a link] [x](relative)"
            ),
            "Broken &lt;here&gt;:<br><img src=\"https://dev.azure.com/a/_apis/wit/attachments/1?fileName=shot.png&amp;x=1\" alt=\"shot.png\"><br>and <a href=\"https://h/l\">log.txt</a> or [not a link] [x](relative)"
        );
        assert_eq!(
            comment_html("a [b\\]c](https://h/x)"),
            "a <a href=\"https://h/x\">b]c</a>"
        );
    }
}
