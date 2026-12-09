//! Token health: what a host says about the token Bonsai holds, so a
//! missing scope or a coming expiry shows before something fails.

use crate::ProviderKind;

/// What kind of token it is, when the host or the token's form says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    /// A GitHub personal access token (classic), `ghp_`.
    Classic,
    /// A GitHub fine-grained personal access token, `github_pat_`.
    FineGrained,
    /// An OAuth app's token, such as the GitHub CLI's (`gho_`) or a
    /// GitLab OAuth sign-in.
    OAuth,
    /// A GitHub App's token for a user or an installation, `ghu_`/`ghs_`.
    GitHubApp,
    /// A GitLab personal, project or group access token.
    Personal,
    /// An Atlassian API token, used with the account's email.
    ApiToken,
    /// A Bitbucket repository, project or workspace access token.
    AccessToken,
    Unknown,
}

impl TokenKind {
    /// The kind in words, when it's known.
    #[must_use]
    pub fn label(self) -> Option<&'static str> {
        Some(match self {
            Self::Classic => "Classic token",
            Self::FineGrained => "Fine-grained token",
            Self::OAuth => "OAuth token",
            Self::GitHubApp => "GitHub App token",
            Self::Personal | Self::AccessToken => "Access token",
            Self::ApiToken => "API token",
            Self::Unknown => return None,
        })
    }
}

/// When the token stops working.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expiry {
    /// The host doesn't say.
    Unknown,
    /// The host says it has no expiry date.
    Never,
    /// Seconds since the epoch.
    At(u64),
}

/// A Bonsai feature the token's scopes don't allow, and the scope that
/// would.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortfall {
    /// What can't be done, such as "Can't list your organizations".
    pub consequence: String,
    /// The scope to add, as the host names it.
    pub scope: String,
}

impl Shortfall {
    fn new(consequence: &str, scope: &str) -> Self {
        Self {
            consequence: consequence.to_owned(),
            scope: scope.to_owned(),
        }
    }

    /// "Can't list your organizations: add the read:org scope".
    #[must_use]
    pub fn text(&self) -> String {
        format!("{}: add the {} scope", self.consequence, self.scope)
    }
}

/// What a host says about a token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenInfo {
    pub kind: TokenKind,
    /// The token's scopes, when the host reports them. `None` is not the
    /// same as no scopes: the host didn't say.
    pub scopes: Option<Vec<String>>,
    pub expiry: Expiry,
    /// Bonsai features these scopes don't allow. Empty when the scopes
    /// aren't known: Bonsai doesn't guess.
    pub shortfalls: Vec<Shortfall>,
    /// Why the scopes aren't known, when they aren't.
    pub note: Option<String>,
}

impl TokenInfo {
    /// For a host that has no way to tell what a token may do.
    #[must_use]
    pub fn unknown(kind: ProviderKind) -> Self {
        Self {
            kind: TokenKind::Unknown,
            scopes: None,
            expiry: Expiry::Unknown,
            shortfalls: Vec::new(),
            note: Some(match kind {
                ProviderKind::Gitea => {
                    "Gitea and Forgejo don't report a token's scopes or expiry.".to_owned()
                }
                kind => format!("{} doesn't report a token's scopes or expiry.", kind.name()),
            }),
        }
    }

    /// Whole days until the token expires, counted down from `now`
    /// (seconds since the epoch): 0 on its last day, negative once it has
    /// expired. `None` when it doesn't expire or the host didn't say.
    #[must_use]
    pub fn days_left(&self, now: u64) -> Option<i64> {
        match self.expiry {
            Expiry::At(at) => {
                let left =
                    i64::try_from(at).unwrap_or(i64::MAX) - i64::try_from(now).unwrap_or(i64::MAX);
                Some(if left <= 0 {
                    // Expired today reads as -1, not 0.
                    -((-left) / 86_400) - 1
                } else {
                    left / 86_400
                })
            }
            Expiry::Never | Expiry::Unknown => None,
        }
    }

    /// Whether the token has expired by `now`.
    #[must_use]
    pub fn expired(&self, now: u64) -> bool {
        matches!(self.expiry, Expiry::At(at) if at <= now)
    }
}

/// Seconds since the epoch.
pub(crate) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// "a", "a or b", "a, b or c".
pub(crate) fn either(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// What a rate limit says: with how long until `at`, when the host said
/// to ask again, as of `now` (both in seconds since the epoch).
pub(crate) fn rate_limit_text(host: &str, at: Option<u64>, now: u64) -> String {
    let wait = match at.map(|at| at.saturating_sub(now)) {
        None => "later".to_owned(),
        Some(0..=60) => "in a minute".to_owned(),
        // Up to 59 minutes, counted up so the wait isn't said short.
        Some(seconds @ 61..=3_540) => format!("in {} minutes", seconds.div_ceil(60)),
        // To the nearest hour, up to about six; past that a time so far
        // off says little.
        Some(seconds) => match (seconds + 1_800) / 3_600 {
            1 => "in about an hour".to_owned(),
            hours @ 2..=6 => format!("in about {hours} hours"),
            _ => "later".to_owned(),
        },
    };
    format!("{host} is rate limiting requests. Try again {wait}.")
}

pub(crate) fn sso_text(host: &str, url: Option<&str>) -> String {
    match url {
        Some(url) => format!(
            "This organization uses single sign-on. Authorize this token for SSO, then try again: {url}"
        ),
        None => format!(
            "This organization uses single sign-on. Authorize this token for SSO in your token settings on {host}, then try again."
        ),
    }
}

/// Days from 1970-01-01 to a date in the proleptic Gregorian calendar.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let month = i64::from(month);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `YYYY-MM-DD` at midnight UTC, in seconds since the epoch.
pub(crate) fn parse_date(text: &str) -> Option<u64> {
    let date = text.get(..10)?;
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    u64::try_from(days_from_civil(year, month, day) * 86_400).ok()
}

/// GitHub's `GitHub-Authentication-Token-Expiration`, such as
/// `2026-12-20 09:30:00 UTC` or `2026-12-20 09:30:00 -0800`, in seconds
/// since the epoch.
pub(crate) fn parse_timestamp(text: &str) -> Option<u64> {
    let mut parts = text.split_whitespace();
    let date = parse_date(parts.next()?)?;
    let mut clock = parts.next()?.split(':');
    let hours: u64 = clock.next()?.parse().ok()?;
    let minutes: u64 = clock.next()?.parse().ok()?;
    let seconds: u64 = clock.next().map_or(Some(0), |s| s.parse().ok())?;
    let local = date + hours * 3600 + minutes * 60 + seconds;
    let offset: i64 = match parts.next() {
        None | Some("UTC" | "GMT" | "Z") => 0,
        Some(zone) => {
            let sign = match zone.chars().next()? {
                '+' => 1,
                '-' => -1,
                _ => return None,
            };
            let digits = zone[1..].replace(':', "");
            if digits.len() != 4 {
                return None;
            }
            let hours: i64 = digits[..2].parse().ok()?;
            let minutes: i64 = digits[2..].parse().ok()?;
            sign * (hours * 3600 + minutes * 60)
        }
    };
    // Local time minus its offset from UTC.
    u64::try_from(i64::try_from(local).ok()? - offset).ok()
}

/// A comma- or space-separated scope list, such as GitHub's
/// `X-OAuth-Scopes: repo, read:org`.
pub(crate) fn scope_list(text: &str) -> Vec<String> {
    text.split([',', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// GitHub's classic scopes that include others, as its token settings
/// group them: each pair is (scope, a scope it includes).
const GITHUB_INCLUDES: &[(&str, &str)] = &[
    ("repo", "public_repo"),
    ("repo", "repo:status"),
    ("repo", "repo_deployment"),
    ("repo", "repo:invite"),
    ("repo", "security_events"),
    ("repo", "notifications"),
    ("admin:org", "write:org"),
    ("admin:org", "read:org"),
    ("write:org", "read:org"),
    ("admin:public_key", "write:public_key"),
    ("admin:public_key", "read:public_key"),
    ("write:public_key", "read:public_key"),
    ("admin:ssh_signing_key", "write:ssh_signing_key"),
    ("admin:ssh_signing_key", "read:ssh_signing_key"),
    ("write:ssh_signing_key", "read:ssh_signing_key"),
    ("admin:repo_hook", "write:repo_hook"),
    ("admin:repo_hook", "read:repo_hook"),
    ("write:repo_hook", "read:repo_hook"),
    ("admin:gpg_key", "write:gpg_key"),
    ("admin:gpg_key", "read:gpg_key"),
    ("write:gpg_key", "read:gpg_key"),
    ("user", "read:user"),
    ("user", "user:email"),
    ("user", "user:follow"),
    ("project", "read:project"),
    ("write:packages", "read:packages"),
    ("write:discussion", "read:discussion"),
    ("admin:org_hook", "read:org_hook"),
    ("admin:enterprise", "read:enterprise"),
    ("admin:enterprise", "manage_runners:enterprise"),
    ("admin:enterprise", "manage_billing:enterprise"),
    ("codespace", "codespace:secrets"),
    ("audit_log", "read:audit_log"),
    ("copilot", "manage_billing:copilot"),
];

/// Whether GitHub's classic `granted` scopes allow `needed`.
pub(crate) fn github_covers(granted: &[String], needed: &str) -> bool {
    granted.iter().any(|scope| {
        scope == needed
            || GITHUB_INCLUDES
                .iter()
                .any(|(parent, child)| parent == scope && *child == needed)
    })
}

/// What Bonsai can't do with a classic GitHub token's scopes.
pub(crate) fn github_shortfalls(scopes: &[String]) -> Vec<Shortfall> {
    let mut out = Vec::new();
    if !github_covers(scopes, "repo") {
        out.push(if github_covers(scopes, "public_repo") {
            Shortfall::new("Can't see private repositories", "repo")
        } else {
            Shortfall::new(
                "Can't push, or open, review and merge pull requests",
                "repo",
            )
        });
    }
    // Listing organizations takes `read:org` or `user`.
    if !github_covers(scopes, "read:org") && !github_covers(scopes, "user") {
        out.push(Shortfall::new(
            "Can't list your organizations' repositories",
            "read:org",
        ));
    }
    if !github_covers(scopes, "workflow") {
        out.push(Shortfall::new(
            "Can't push changes to workflows in .github/workflows",
            "workflow",
        ));
    }
    if !github_covers(scopes, "notifications") {
        out.push(Shortfall::new("Can't read the Inbox", "notifications"));
    }
    if !github_covers(scopes, "write:public_key") {
        out.push(Shortfall::new(
            "Can't add SSH keys to this account",
            "write:public_key",
        ));
    }
    if !github_covers(scopes, "write:ssh_signing_key") {
        out.push(Shortfall::new(
            "Can't add SSH signing keys",
            "write:ssh_signing_key",
        ));
    }
    out
}

/// What Bonsai can't do with a GitLab token's scopes.
pub(crate) fn gitlab_shortfalls(scopes: &[String]) -> Vec<Shortfall> {
    let has = |scope: &str| scopes.iter().any(|s| s == scope);
    let mut out = Vec::new();
    if has("api") {
        return out;
    }
    out.push(if has("read_api") {
        Shortfall::new(
            "Can't open, comment on, approve or merge merge requests",
            "api",
        )
    } else {
        Shortfall::new("Can't list projects, merge requests or issues", "api")
    });
    if !has("write_repository") {
        out.push(Shortfall::new(
            "Git can't push over HTTPS",
            "write_repository",
        ));
    }
    out
}

/// A Bitbucket scope as a resource and a level: legacy names such as
/// `repository` (read) and `pullrequest:write`, and API token names such
/// as `write:repository:bitbucket`.
fn bitbucket_scope(scope: &str) -> Option<(&str, u8)> {
    let level = |word: &str| match word {
        "read" => Some(1),
        "write" => Some(2),
        "admin" => Some(3),
        "delete" => Some(4),
        _ => None,
    };
    let parts: Vec<&str> = scope.split(':').collect();
    match parts.as_slice() {
        [resource] => Some((resource, 1)),
        [verb, resource, "bitbucket"] | [resource, verb] => Some((resource, level(verb)?)),
        _ => None,
    }
}

/// Whether Bitbucket's `granted` scopes allow `resource` at `level`
/// (1 read, 2 write). A pull request scope also grants the same access to
/// repositories, as Bitbucket's legacy scopes do.
pub(crate) fn bitbucket_covers(granted: &[String], resource: &str, level: u8) -> bool {
    granted
        .iter()
        .filter_map(|scope| bitbucket_scope(scope))
        .any(|(have, at)| {
            at >= level && (have == resource || (resource == "repository" && have == "pullrequest"))
        })
}

/// What Bonsai can't do with a Bitbucket token's scopes. `api_token`
/// names scopes as API tokens do.
pub(crate) fn bitbucket_shortfalls(scopes: &[String], api_token: bool) -> Vec<Shortfall> {
    let name = |resource: &str, level: u8| {
        let verb = if level >= 2 { "write" } else { "read" };
        if api_token {
            format!("{verb}:{resource}:bitbucket")
        } else if level >= 2 {
            format!("{resource}:write")
        } else {
            resource.to_owned()
        }
    };
    let mut out = Vec::new();
    for (resource, level, consequence) in [
        ("repository", 2, "Git can't push over HTTPS"),
        (
            "pullrequest",
            2,
            "Can't open, comment on, approve or merge pull requests",
        ),
        ("pipeline", 1, "Can't show Pipelines runs"),
    ] {
        if !bitbucket_covers(scopes, resource, level) {
            out.push(Shortfall {
                consequence: consequence.to_owned(),
                scope: name(resource, level),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rate_limit_says_the_wait_in_minutes_then_hours() {
        let text = |seconds: u64| rate_limit_text("GitHub", Some(1_000 + seconds), 1_000);
        let wait = |seconds: u64| {
            text(seconds)
                .strip_prefix("GitHub is rate limiting requests. Try again ")
                .unwrap()
                .to_owned()
        };
        assert_eq!(wait(0), "in a minute.");
        assert_eq!(wait(61), "in 2 minutes.");
        assert_eq!(wait(3_540), "in 59 minutes.");
        // An hour on, in hours, to the nearest.
        assert_eq!(wait(3_541), "in about an hour.");
        assert_eq!(wait(5_399), "in about an hour.");
        assert_eq!(wait(5_400), "in about 2 hours.");
        assert_eq!(wait(9_000), "in about 3 hours.");
        assert_eq!(wait(23_399), "in about 6 hours.");
        // Further off than that: later.
        assert_eq!(wait(23_400), "later.");
        assert_eq!(wait(86_400), "later.");
        assert_eq!(
            rate_limit_text("GitHub", None, 1_000),
            "GitHub is rate limiting requests. Try again later."
        );
    }

    #[test]
    fn reads_dates_and_github_timestamps() {
        assert_eq!(parse_date("1970-01-01"), Some(0));
        assert_eq!(parse_date("2026-12-09"), Some(1_796_774_400));
        assert_eq!(
            parse_timestamp("2026-12-09 01:00:00 UTC"),
            Some(1_796_778_000)
        );
        assert_eq!(
            parse_timestamp("2026-12-08 17:00:00 -0800"),
            Some(1_796_778_000)
        );
        assert_eq!(parse_timestamp("soon"), None);
    }

    #[test]
    fn counts_days_left() {
        let info = TokenInfo {
            expiry: Expiry::At(10 * 86_400),
            ..TokenInfo::unknown(ProviderKind::GitHub)
        };
        assert_eq!(info.days_left(0), Some(10));
        assert_eq!(info.days_left(10 * 86_400 - 1), Some(0));
        assert_eq!(info.days_left(10 * 86_400), Some(-1));
        assert!(info.expired(10 * 86_400));
        assert!(!info.expired(0));
    }

    #[test]
    fn github_scopes_include_narrower_ones() {
        let scopes = scope_list("repo, admin:org");
        assert!(github_covers(&scopes, "public_repo"));
        assert!(github_covers(&scopes, "read:org"));
        assert!(!github_covers(&scopes, "workflow"));
        let missing: Vec<String> = github_shortfalls(&scopes)
            .into_iter()
            .map(|s| s.scope)
            .collect();
        assert_eq!(
            missing,
            ["workflow", "write:public_key", "write:ssh_signing_key"]
        );
    }

    #[test]
    fn bitbucket_scopes_in_both_namings() {
        let legacy = scope_list("pullrequest:write, pipeline");
        assert!(bitbucket_covers(&legacy, "repository", 2));
        assert_eq!(bitbucket_shortfalls(&legacy, false), Vec::new());
        let api = scope_list("read:repository:bitbucket read:pullrequest:bitbucket");
        let missing: Vec<String> = bitbucket_shortfalls(&api, true)
            .into_iter()
            .map(|s| s.scope)
            .collect();
        assert_eq!(
            missing,
            [
                "write:repository:bitbucket",
                "write:pullrequest:bitbucket",
                "read:pipeline:bitbucket"
            ]
        );
    }

    #[test]
    fn names_alternatives() {
        let list = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(either(&list(&["repo"])), "repo");
        assert_eq!(either(&list(&["api", "read_api"])), "api or read_api");
        assert_eq!(either(&list(&["a", "b", "c"])), "a, b or c");
    }
}
