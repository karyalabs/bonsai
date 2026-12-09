//! Links in a description or comment: `#123` references and closing
//! keywords, turned into links to this repository's items, and the item a
//! link points at.

use std::fmt::Write as _;

/// The pull request or issue a link to `home`'s pages names: its number,
/// and whether the link says it is a pull request.
#[must_use]
pub fn reference_in(url: &str, home: &str) -> Option<(u64, bool)> {
    let rest = url.strip_prefix(home)?.strip_prefix('/')?;
    // An Azure Boards work item, under the project's page.
    if let Some(number) = rest.strip_prefix(WORK_ITEMS) {
        let number = number.split(['#', '?', '/']).next()?.parse::<u64>().ok()?;
        return Some((number, false));
    }
    let rest = rest.strip_prefix("-/").unwrap_or(rest);
    let (page, number) = rest.split_once('/')?;
    let number = number.split(['#', '?', '/']).next()?.parse::<u64>().ok()?;
    match page {
        "issues" => Some((number, false)),
        "pull" | "pulls" | "merge_requests" | "pull-requests" => Some((number, true)),
        _ => None,
    }
}

/// `body` with its `#12` references (and GitLab's `!12`) made into links
/// to their pages under `home`, the repository's page, outside code.
#[must_use]
pub fn link_references(body: &str, home: &str, gitlab: bool) -> String {
    let issues = if gitlab { "-/issues" } else { "issues" };
    link_with(body, home, issues, gitlab)
}

/// Where Azure DevOps keeps a work item, after the project's page.
pub(super) const WORK_ITEMS: &str = "_workitems/edit/";

/// `body` with its `#12` references made into links to Azure Boards work
/// items under `project`, the project's page, outside code.
#[must_use]
pub fn link_work_items(body: &str, project: &str) -> String {
    link_with(body, project, WORK_ITEMS.trim_end_matches('/'), false)
}

/// Links `#12` to `{home}/{issues}/12`, and GitLab's `!12` to its merge
/// request.
fn link_with(body: &str, home: &str, issues: &str, gitlab: bool) -> String {
    let mut out = String::with_capacity(body.len());
    let mut fenced = false;
    for (i, line) in body.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fenced = !fenced;
            out.push_str(line);
            continue;
        }
        if fenced || line.starts_with("    ") || line.starts_with('\t') {
            out.push_str(line);
            continue;
        }
        // Odd pieces between backticks are inline code.
        for (k, piece) in line.split('`').enumerate() {
            if k > 0 {
                out.push('`');
            }
            if k % 2 == 1 {
                out.push_str(piece);
            } else {
                link_piece(piece, home, issues, gitlab, &mut out);
            }
        }
    }
    out
}

fn link_piece(text: &str, home: &str, issues: &str, gitlab: bool, out: &mut String) {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let sign = chars[i];
        let starts = sign == '#' || (gitlab && sign == '!');
        let before_ok = i == 0 || chars[i - 1].is_whitespace() || "([,;:".contains(chars[i - 1]);
        if starts && before_ok {
            let mut end = i + 1;
            while end < chars.len() && chars[end].is_ascii_digit() {
                end += 1;
            }
            let after_ok =
                end == chars.len() || !(chars[end].is_alphanumeric() || chars[end] == '_');
            // `[#12](…)` is already a link.
            let in_link = i > 0 && chars[i - 1] == '[';
            if end > i + 1 && after_ok && !in_link {
                let digits: String = chars[i + 1..end].iter().collect();
                let page = if sign == '!' {
                    "-/merge_requests"
                } else {
                    issues
                };
                let _ = write!(out, "[{sign}{digits}]({home}/{page}/{digits})");
                i = end;
                continue;
            }
        }
        out.push(sign);
        i += 1;
    }
}

/// The issues of `full_name` that a pull request's description says it
/// closes, in the order it names them: `Closes #12`, `fixes owner/repo#3`,
/// or `Resolves https://host/owner/repo/issues/4`, as GitHub, GitLab and
/// Gitea read them.
#[must_use]
pub fn closing_issues(body: &str, full_name: &str) -> Vec<u64> {
    const KEYWORDS: [&str; 9] = [
        "close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved",
    ];
    let words: Vec<&str> = body
        .split(|ch: char| ch.is_whitespace() || ch == ',')
        .filter(|w| !w.is_empty())
        .collect();
    let mut found = Vec::new();
    for pair in words.windows(2) {
        let keyword = pair[0]
            .trim_end_matches(':')
            .trim_start_matches(['(', '[', '*', '_'])
            .to_ascii_lowercase();
        if !KEYWORDS.contains(&keyword.as_str()) {
            continue;
        }
        let reference = pair[1].trim_end_matches(['.', ')', ']', ';', '!', '*', '_']);
        let number = if let Some(n) = reference.strip_prefix('#') {
            n.parse::<u64>().ok()
        } else if let Some((repo, n)) = reference.split_once('#') {
            repo.eq_ignore_ascii_case(full_name)
                .then(|| n.parse::<u64>().ok())
                .flatten()
        } else if let Some((before, n)) = reference
            .split_once("/-/issues/")
            .or_else(|| reference.split_once("/issues/"))
        {
            before
                .to_ascii_lowercase()
                .ends_with(&format!("/{}", full_name.to_ascii_lowercase()))
                .then(|| n.trim_end_matches('/').parse::<u64>().ok())
                .flatten()
        } else {
            None
        };
        if let Some(number) = number
            && !found.contains(&number)
        {
            found.push(number);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_references_outside_code() {
        let home = "https://github.com/ada/engine";
        assert_eq!(
            link_references("Fixes #12, see (#3).", home, false),
            "Fixes [#12](https://github.com/ada/engine/issues/12), see \
             ([#3](https://github.com/ada/engine/issues/3))."
        );
        assert_eq!(
            link_references("`#12` and\n```\n#13\n```\n#14", home, false),
            "`#12` and\n```\n#13\n```\n[#14](https://github.com/ada/engine/issues/14)"
        );
        assert_eq!(
            link_references("a#1 #2b [#3](x) # 4 #", home, false),
            "a#1 #2b [#3](x) # 4 #"
        );
        let lab = "https://gitlab.com/ada/engine";
        assert_eq!(
            link_references("Needs !7 and #2!", lab, true),
            "Needs [!7](https://gitlab.com/ada/engine/-/merge_requests/7) and \
             [#2](https://gitlab.com/ada/engine/-/issues/2)!"
        );
        assert_eq!(link_references("Needs !7", home, false), "Needs !7");
    }

    #[test]
    fn reads_references_from_links() {
        let home = "https://github.com/ada/engine";
        assert_eq!(
            reference_in(&format!("{home}/issues/12"), home),
            Some((12, false))
        );
        assert_eq!(
            reference_in(&format!("{home}/pull/7#discussion"), home),
            Some((7, true))
        );
        assert_eq!(
            reference_in(
                "https://gitlab.com/ada/engine/-/merge_requests/3",
                "https://gitlab.com/ada/engine"
            ),
            Some((3, true))
        );
        assert_eq!(
            reference_in("https://github.com/ada/other/issues/1", home),
            None
        );
        assert_eq!(reference_in(&format!("{home}/blob/main/a.rs"), home), None);
        let project = "https://dev.azure.com/fabrikam/Fiber%20Cloud";
        let linked = link_work_items("Fixes #12 and `#13`", project);
        assert_eq!(
            linked,
            format!("Fixes [#12]({project}/_workitems/edit/12) and `#13`")
        );
        assert_eq!(
            reference_in(&format!("{project}/_workitems/edit/12"), project),
            Some((12, false))
        );
    }

    #[test]
    fn finds_the_issues_a_description_closes() {
        let body = "Adds the bar.\n\nFixes #12, closes ada/engine#15 and resolves \
                    https://github.com/ada/engine/issues/7.\n\
                    Fixes: #12\nCloses grace/other#3\nSee #40, fixed-width #41\n\
                    Resolves https://gitlab.com/ada/engine/-/issues/9";
        assert_eq!(closing_issues(body, "ada/engine"), vec![12, 15, 7, 9]);
        assert_eq!(closing_issues("**Closes #5**", "ada/engine"), vec![5]);
        assert_eq!(
            closing_issues("Closes nothing", "ada/engine"),
            Vec::<u64>::new()
        );
    }
}
