//! Searching a repository's pull requests or issues on its host, from the
//! words typed in the list's filter, and writing those words into each
//! host's query language without letting them change the query.

use crate::StateFilter;

/// What to ask the host for, from the list's filter: free text plus the
/// `author:`, `label:` and `milestone:` words the local filter knows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ItemSearch {
    /// Words to find in titles and descriptions, separated by spaces;
    /// empty for none.
    pub text: String,
    /// The author's username.
    pub author: Option<String>,
    /// Label names, every one of which a result has, where the host can say.
    pub labels: Vec<String>,
    /// A milestone's title.
    pub milestone: Option<String>,
}

impl ItemSearch {
    /// The host search for a list filter, or `None` when it asks the host
    /// for nothing: no words, a single character, or only `#12` numbers,
    /// which the loaded items answer.
    #[must_use]
    pub fn parse(filter: &str) -> Option<Self> {
        let mut search = Self::default();
        let mut text: Vec<&str> = Vec::new();
        for word in filter.split_whitespace() {
            let lower = word.to_ascii_lowercase();
            let value = |prefix: &str| {
                lower
                    .starts_with(prefix)
                    .then(|| word[prefix.len()..].to_owned())
                    .filter(|value| !value.is_empty())
            };
            if word.starts_with('#') {
                continue;
            }
            if let Some(author) = value("author:") {
                search.author = Some(author);
            } else if let Some(label) = value("label:") {
                search.labels.push(label);
            } else if let Some(milestone) = value("milestone:") {
                search.milestone = Some(milestone);
            } else if !matches!(lower.as_str(), "author:" | "label:" | "milestone:") {
                text.push(word);
            }
        }
        search.text = text.join(" ");
        let qualified =
            search.author.is_some() || !search.labels.is_empty() || search.milestone.is_some();
        (qualified || search.text.chars().count() >= 2).then_some(search)
    }

    /// The free-text words.
    pub fn words(&self) -> impl Iterator<Item = &str> {
        self.text.split_whitespace()
    }
}

/// GitHub's issue search query (`q`) for `full_name`'s pull requests or
/// issues. Every value is quoted, and a quote can't be escaped inside
/// one, so quotes and backslashes are dropped: a word such as `repo:x` or
/// `OR` stays a word to find.
pub(crate) fn github_query(
    full_name: &str,
    pulls: bool,
    state: StateFilter,
    search: &ItemSearch,
) -> String {
    let mut q = vec![
        format!("repo:{full_name}"),
        (if pulls { "is:pr" } else { "is:issue" }).to_owned(),
    ];
    match state {
        StateFilter::Open => q.push("is:open".into()),
        StateFilter::Closed => q.push("is:closed".into()),
        StateFilter::All => {}
    }
    q.push("in:title,body".into());
    let quoted = |text: &str| {
        let text: String = text
            .chars()
            .map(|c| {
                if c == '"' || c == '\\' || c.is_control() {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        let text = text.trim();
        (!text.is_empty()).then(|| format!("\"{text}\""))
    };
    if let Some(author) = search.author.as_deref().and_then(quoted) {
        q.push(format!("author:{author}"));
    }
    for label in &search.labels {
        if let Some(label) = quoted(label) {
            q.push(format!("label:{label}"));
        }
    }
    if let Some(milestone) = search.milestone.as_deref().and_then(quoted) {
        q.push(format!("milestone:{milestone}"));
    }
    q.extend(search.words().filter_map(quoted));
    q.join(" ")
}

/// A Bitbucket query language string literal: double quotes, with
/// backslashes and quotes escaped by a backslash, and line breaks as `\n`.
pub(crate) fn bbql_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The Bitbucket query (`q`) for pull requests matching `search`: every
/// word in the title or description, and the author by nickname or name.
/// `None` when it asks for labels or a milestone, which Bitbucket's pull
/// requests don't have.
pub(crate) fn bbql_query(search: &ItemSearch) -> Option<String> {
    if !search.labels.is_empty() || search.milestone.is_some() {
        return None;
    }
    let mut terms: Vec<String> = search
        .words()
        .map(|word| {
            let word = bbql_string(word);
            format!("(title ~ {word} OR description ~ {word})")
        })
        .collect();
    if let Some(author) = &search.author {
        let author = bbql_string(author);
        terms.push(format!(
            "(author.nickname ~ {author} OR author.display_name ~ {author})"
        ));
    }
    Some(terms.join(" AND "))
}

/// A WIQL string literal: single quotes, a quote doubled.
pub(crate) fn wiql_string(text: &str) -> String {
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    format!("'{}'", text.replace('\'', "''"))
}

/// WIQL conditions for work items matching `search`, each starting
/// ` AND`: every word in the title, the creator, and each tag. `None`
/// when it asks for a milestone, which work items don't have here.
pub(crate) fn wiql_conditions(search: &ItemSearch) -> Option<String> {
    if search.milestone.is_some() {
        return None;
    }
    let mut out = String::new();
    for word in search.words() {
        out.push_str(" AND [System.Title] CONTAINS ");
        out.push_str(&wiql_string(word));
    }
    if let Some(author) = &search.author {
        out.push_str(" AND [System.CreatedBy] CONTAINS ");
        out.push_str(&wiql_string(author));
    }
    for label in &search.labels {
        out.push_str(" AND [System.Tags] CONTAINS ");
        out.push_str(&wiql_string(label));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_filter() {
        let search =
            ItemSearch::parse("  crash Author:Ada label:bug #12 label:ui milestone:1.0 on start ")
                .unwrap();
        assert_eq!(search.text, "crash on start");
        assert_eq!(search.author.as_deref(), Some("Ada"));
        assert_eq!(search.labels, ["bug", "ui"]);
        assert_eq!(search.milestone.as_deref(), Some("1.0"));
        assert_eq!(ItemSearch::parse(""), None);
        assert_eq!(ItemSearch::parse("x"), None);
        assert_eq!(ItemSearch::parse("#123"), None);
        assert_eq!(ItemSearch::parse("author:"), None);
        assert!(ItemSearch::parse("label:x").is_some());
        assert_eq!(ItemSearch::parse("ab").unwrap().text, "ab");
    }

    #[test]
    fn github_values_cannot_add_qualifiers() {
        let search = ItemSearch {
            text: "repo:evil/x OR \"quoted\\\" crash".into(),
            author: Some("ada\" repo:evil/x".into()),
            labels: vec!["good first issue".into()],
            milestone: Some("v1.0".into()),
        };
        assert_eq!(
            github_query("ada/engine", true, StateFilter::Closed, &search),
            "repo:ada/engine is:pr is:closed in:title,body author:\"ada  repo:evil/x\" \
             label:\"good first issue\" milestone:\"v1.0\" \"repo:evil/x\" \"OR\" \"quoted\" \"crash\""
        );
        assert_eq!(
            github_query(
                "ada/engine",
                false,
                StateFilter::All,
                &ItemSearch::parse("\"").unwrap_or_default()
            ),
            "repo:ada/engine is:issue in:title,body"
        );
    }

    #[test]
    fn bbql_strings_are_escaped() {
        assert_eq!(bbql_string(r#"a"b\c"#), r#""a\"b\\c""#);
        let search = ItemSearch::parse(r#"say" author:ada"#).unwrap();
        assert_eq!(
            bbql_query(&search).unwrap(),
            r#"(title ~ "say\"" OR description ~ "say\"") AND (author.nickname ~ "ada" OR author.display_name ~ "ada")"#
        );
        assert_eq!(bbql_query(&ItemSearch::parse("label:bug").unwrap()), None);
    }

    #[test]
    fn wiql_strings_are_escaped() {
        let search = ItemSearch::parse("it's author:o'neil label:ui").unwrap();
        assert_eq!(
            wiql_conditions(&search).unwrap(),
            " AND [System.Title] CONTAINS 'it''s' AND [System.CreatedBy] CONTAINS 'o''neil' \
             AND [System.Tags] CONTAINS 'ui'"
        );
        assert_eq!(
            wiql_conditions(&ItemSearch::parse("milestone:x").unwrap()),
            None
        );
    }
}
