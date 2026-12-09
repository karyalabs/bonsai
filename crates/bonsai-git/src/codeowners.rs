//! Who owns which files, from a `CODEOWNERS` file as GitHub, GitLab and
//! Gitea read it.

use crate::Repository;

/// Where hosts look for the file, in the order GitHub does.
pub const CODEOWNERS_PATHS: [&str; 4] = [
    ".github/CODEOWNERS",
    "CODEOWNERS",
    "docs/CODEOWNERS",
    ".gitlab/CODEOWNERS",
];

/// The rules of a `CODEOWNERS` file. The last rule that matches a path
/// names its owners.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodeOwners {
    rules: Vec<Rule>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Rule {
    pattern: String,
    owners: Vec<String>,
}

impl CodeOwners {
    /// Reads the rules, skipping comments, blank lines and GitLab's
    /// `[Section]` headers.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let rules = text
            .lines()
            .filter_map(|line| {
                let line = line.split_once(" #").map_or(line, |(rule, _)| rule).trim();
                if line.is_empty()
                    || line.starts_with('#')
                    || line.starts_with('[')
                    || line.starts_with("^[")
                {
                    return None;
                }
                let mut words = line.split_whitespace();
                let pattern = words.next()?.replace("\\ ", " ");
                Some(Rule {
                    pattern,
                    owners: words.map(str::to_owned).collect(),
                })
            })
            .collect();
        Self { rules }
    }

    /// Who owns `path`, relative to the repository root; none when no rule
    /// matches or the last one that does names nobody.
    #[must_use]
    pub fn owners(&self, path: &str) -> &[String] {
        self.rules
            .iter()
            .rev()
            .find(|rule| matches(&rule.pattern, path))
            .map_or(&[], |rule| &rule.owners)
    }

    /// The people who own any of `paths`, by username, in the order they
    /// are first named: not teams (`@org/team`) or email addresses, and not
    /// `author`.
    #[must_use]
    pub fn people<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a str>,
        author: &str,
    ) -> Vec<String> {
        let mut people: Vec<String> = Vec::new();
        for path in paths {
            for owner in self.owners(path) {
                let Some(name) = owner.strip_prefix('@') else {
                    continue;
                };
                if name.contains('/')
                    || name.eq_ignore_ascii_case(author)
                    || people.iter().any(|p| p.eq_ignore_ascii_case(name))
                {
                    continue;
                }
                people.push(name.to_owned());
            }
        }
        people
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}

impl Repository {
    /// The work tree's `CODEOWNERS` file, from the first place hosts look
    /// that has one.
    #[must_use]
    pub fn code_owners(&self) -> Option<CodeOwners> {
        let root = self.work_dir()?;
        CODEOWNERS_PATHS.iter().find_map(|path| {
            let text = std::fs::read_to_string(root.join(path)).ok()?;
            Some(CodeOwners::parse(&text))
        })
    }
}

/// Whether a gitignore-style pattern matches a file path. A pattern with a
/// slash before its end is anchored at the root; one without matches at any
/// depth. A pattern that matches a folder matches everything in it.
fn matches(pattern: &str, path: &str) -> bool {
    let dir_only = pattern.ends_with('/');
    let trimmed = pattern.trim_end_matches('/');
    let anchored = trimmed.contains('/');
    let glob = trimmed.trim_start_matches('/');
    if glob.is_empty() {
        return false;
    }
    let path = path.trim_start_matches('/');
    // Every place the pattern could start: the root, or after any slash
    // when it is not anchored.
    let starts = std::iter::once(0).chain(
        path.match_indices('/')
            .map(|(i, _)| i + 1)
            .filter(|_| !anchored),
    );
    for start in starts {
        let rest = &path[start..];
        // Every place it could end: the whole path, or a folder in it.
        let ends = rest
            .match_indices('/')
            .map(|(i, _)| (i, true))
            .chain(std::iter::once((rest.len(), false)));
        for (end, is_dir) in ends {
            if dir_only && !is_dir {
                continue;
            }
            if glob_match(glob.as_bytes(), &rest.as_bytes()[..end]) {
                return true;
            }
        }
    }
    false
}

/// `*` and `?` stay within one path segment; `**` crosses segments, and
/// `**/` also matches no folder at all.
fn glob_match(glob: &[u8], text: &[u8]) -> bool {
    match glob {
        [] => text.is_empty(),
        [b'*', b'*', b'/', rest @ ..] => {
            glob_match(rest, text)
                || text
                    .iter()
                    .enumerate()
                    .any(|(i, &b)| b == b'/' && glob_match(rest, &text[i + 1..]))
        }
        [b'*', b'*', rest @ ..] => (0..=text.len()).any(|i| glob_match(rest, &text[i..])),
        [b'*', rest @ ..] => {
            let segment = text.iter().position(|&b| b == b'/').unwrap_or(text.len());
            (0..=segment).any(|i| glob_match(rest, &text[i..]))
        }
        [b'?', rest @ ..] => {
            matches!(text, [first, tail @ ..] if *first != b'/' && glob_match(rest, tail))
        }
        [g, rest @ ..] => {
            matches!(text, [first, tail @ ..] if first == g && glob_match(rest, tail))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CodeOwners;

    const FILE: &str = "\
# Everything else
*       @ada
*.js    @web-team   # front end
/docs/  @writers
apps/   @apps
/build/logs/ @ops
src/**/test_*.py @qa
[Backend]
/server/ @org/backend @grace
/server/generated/
";

    fn owners(path: &str) -> Vec<String> {
        CodeOwners::parse(FILE).owners(path).to_vec()
    }

    #[test]
    fn the_last_matching_rule_names_the_owners() {
        assert_eq!(owners("README.md"), ["@ada"]);
        assert_eq!(owners("web/app.js"), ["@web-team"]);
        assert_eq!(owners("docs/guide/intro.md"), ["@writers"]);
        assert_eq!(owners("src/docs/intro.md"), ["@ada"]);
        assert_eq!(owners("apps/a/main.rs"), ["@apps"]);
        assert_eq!(owners("nested/apps/main.rs"), ["@apps"]);
        assert_eq!(owners("build/logs/today.txt"), ["@ops"]);
        assert_eq!(owners("src/orchard/deep/test_calendar.py"), ["@qa"]);
        assert_eq!(owners("src/test_calendar.py"), ["@qa"]);
        assert_eq!(owners("server/main.go"), ["@org/backend", "@grace"]);
    }

    #[test]
    fn a_rule_with_no_owners_leaves_files_unowned() {
        assert_eq!(owners("server/generated/api.go"), Vec::<String>::new());
    }

    #[test]
    fn people_are_the_owners_of_the_files_without_teams_or_the_author() {
        let rules = CodeOwners::parse(FILE);
        assert_eq!(
            rules.people(["server/main.go", "README.md", "web/app.js", "x.md"], "Ada"),
            ["grace", "web-team"]
        );
        assert_eq!(rules.people(["README.md"], "grace"), ["ada"]);
    }

    #[test]
    fn a_folder_pattern_does_not_match_a_file_of_that_name() {
        let rules = CodeOwners::parse("logs/ @ops\n");
        assert_eq!(rules.owners("logs"), Vec::<String>::new());
        assert_eq!(rules.owners("logs/a.txt"), ["@ops"]);
    }
}
