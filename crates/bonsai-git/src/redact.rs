//! Keeps credentials out of the activity log.

/// Where the authority (`user:secret@host`) at the start of `tail` ends:
/// at a `/` or a space, or at the quote that closes a quoted URL. A
/// password can hold a quote too, so a quote with an `@` still to come
/// before the next `/` or space is part of the authority, unless what
/// follows it says the text goes on (`"https://host","ada@host"`).
/// One pasted as it is can even hold a `/`: what comes before that then
/// isn't a host and a port.
fn authority_end(tail: &str) -> usize {
    let mut hard = tail
        .find(|c: char| c == '/' || c.is_whitespace())
        .unwrap_or(tail.len());
    let closing = |text: &str| {
        text.match_indices(['\'', '"'])
            .map(|(at, _)| at)
            .find(|at| text[at + 1..].starts_with([',', ';', '>', ')', ']', '}']))
    };
    // Not a host and a port, so a user and a password.
    let user_and_password = |text: &str| {
        text.split_once(':')
            .is_some_and(|(_, port)| port.bytes().any(|b| !b.is_ascii_digit()))
    };
    if tail[hard..].starts_with('/')
        && !tail[..hard].contains(['@', '\'', '"', '['])
        && user_and_password(&tail[..hard])
    {
        let space = tail.find(char::is_whitespace).unwrap_or(tail.len());
        let word = closing(&tail[..space]).unwrap_or(space);
        if let Some(at) = tail[..word].rfind('@') {
            hard = tail[at..word].find('/').map_or(word, |slash| at + slash);
        }
    }
    let text = &tail[..hard];
    match (closing(text), text.find(['\'', '"'])) {
        (Some(quote), _) if !user_and_password(&text[..quote]) => quote,
        (_, Some(quote)) if !text[quote..].contains('@') => quote,
        _ => hard,
    }
}

/// Replaces the userinfo of any `scheme://user:secret@host` URL with `***`.
pub(crate) fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme_end) = rest.find("://") {
        let (head, tail) = rest.split_at(scheme_end + 3);
        out.push_str(head);
        let authority_end = authority_end(tail);
        let authority = &tail[..authority_end];
        if let Some(at) = authority.rfind('@') {
            out.push_str("***");
            out.push_str(&authority[at..]);
        } else {
            out.push_str(authority);
        }
        rest = &tail[authority_end..];
    }
    out.push_str(rest);
    out
}

/// Leaves out the userinfo of any `scheme://user:secret@host` URL, for
/// text people share.
pub(crate) fn strip_userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme_end) = rest.find("://") {
        let (head, tail) = rest.split_at(scheme_end + 3);
        out.push_str(head);
        let authority_end = authority_end(tail);
        let authority = &tail[..authority_end];
        let scheme = head[..head.len() - 3]
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '+' && c != '-')
            .next()
            .unwrap_or_default();
        match authority.rfind('@') {
            // Over HTTP the user name is often a token too.
            Some(at)
                if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") =>
            {
                out.push_str(&authority[at + 1..]);
            }
            // An SSH user such as git@ is part of the address: keep it,
            // without a password.
            Some(at) => {
                let user = &authority[..at];
                out.push_str(user.split(':').next().unwrap_or_default());
                out.push_str(&authority[at..]);
            }
            None => out.push_str(authority),
        }
        rest = &tail[authority_end..];
    }
    out.push_str(rest);
    out
}

/// Headers whose values are safe to show in a trace.
const SAFE_HEADERS: &[&str] = &[
    "host",
    "user-agent",
    "accept",
    "accept-encoding",
    "accept-language",
    "content-type",
    "content-length",
    "content-encoding",
    "git-protocol",
    "pragma",
    "proxy-connection",
    "connection",
    "cache-control",
    "expires",
    "date",
    "server",
    "location",
    "transfer-encoding",
    "vary",
    "x-github-request-id",
    "www-authenticate",
    "proxy-authenticate",
];

fn is_safe_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    // HTTP/2 pseudo-headers: method, path, scheme, authority, status.
    name.starts_with(':') || SAFE_HEADERS.contains(&name.as_str())
}

/// curl's HTTP/2 echo of a request header, `[name: value]` after one of
/// its prefixes (`[HTTP/2] [1] `, `h2 `, `h2h3 `): the header's name and
/// where its value starts.
fn h2_header(line: &str) -> Option<(usize, &str)> {
    let info = line.find("Info: ")? + "Info: ".len();
    let mut rest = &line[info..];
    let mut at = info;
    for prefix in ["h2h3 ", "h2 "] {
        if let Some(after) = rest.strip_prefix(prefix) {
            at += prefix.len();
            rest = after;
        }
    }
    if let Some(after) = rest.strip_prefix("[HTTP/2] [") {
        let close = after.find("] ")?;
        if !after[..close].bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let skip = "[HTTP/2] [".len() + close + 2;
        at += skip;
        rest = &rest[skip..];
    }
    let inner = rest.strip_prefix('[')?;
    let (name_start, body) = inner.strip_prefix(':').map_or((0, inner), |body| (1, body));
    let colon = body.find(": ")?;
    let name = &inner[..name_start + colon];
    if name.is_empty() || name.contains(' ') {
        return None;
    }
    Some((at + 1 + name.len() + 2, name))
}

/// Hides the user name in curl's `... auth using Basic with user 'x'`:
/// with a token in the URL, the user name is the token.
fn hide_auth_user(line: &str) -> String {
    const MARKER: &str = "with user '";
    if let Some(at) = line.find(MARKER) {
        let start = at + MARKER.len();
        // The last quote: the name can hold one too.
        if let Some(len) = line[start..].rfind('\'') {
            return format!("{}***{}", &line[..start], &line[start + len..]);
        }
    }
    line.to_owned()
}

/// Hides the value in curl's `Added cookie name="value" for domain x`
/// (also `Replaced cookie`), which it says for each cookie a server sets
/// when `http.cookieFile` is on. The name and domain stay.
fn hide_cookie(line: &str) -> Option<String> {
    let info = line.find("Info: ")? + "Info: ".len();
    let rest = &line[info..];
    let named = ["Added cookie ", "Replaced cookie "]
        .iter()
        .find_map(|marker| rest.strip_prefix(marker))?;
    let value = line.len() - named.len() + named.find("=\"")? + 2;
    // The last one: a value can hold these words too.
    let end = line[value..]
        .rfind("\" for domain ")
        .map_or(line.len(), |at| value + at);
    Some(format!("{}<hidden>{}", &line[..value], &line[end..]))
}

/// Cleans traced Git output (`GIT_TRACE_CURL`, `ssh -v`) for showing: URL
/// credentials hidden, cookie values hidden, and header values hidden
/// except for headers known to be harmless, since a custom header can
/// carry a token.
pub(crate) fn redact_trace(text: &str) -> String {
    text.lines()
        .map(|line| {
            let header = ["Send header: ", "Recv header: "]
                .iter()
                .find_map(|marker| line.find(marker).map(|at| at + marker.len()));
            if let Some(start) = header
                && let Some((name, _)) = line[start..].split_once(':')
                && !name.contains(' ')
                && !is_safe_header(name)
            {
                return format!("{}{name}: <hidden>", &line[..start]);
            }
            if let Some((value_start, name)) = h2_header(line)
                && !is_safe_header(name)
            {
                return format!("{}<hidden>]", &line[..value_start]);
            }
            if let Some(hidden) = hide_cookie(line) {
                return hidden;
            }
            redact(&hide_auth_user(line))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::{redact, strip_userinfo};

    #[test]
    fn leaves_credentials_out_of_shared_text() {
        assert_eq!(
            strip_userinfo("  https://ada:token@example.com/team/app.git feature"),
            "  https://example.com/team/app.git feature"
        );
        assert_eq!(
            strip_userinfo("git@example.com:team/app.git"),
            "git@example.com:team/app.git"
        );
        assert_eq!(
            strip_userinfo("ssh://git@example.com/team/app.git"),
            "ssh://git@example.com/team/app.git"
        );
        assert_eq!(
            strip_userinfo("ssh://ada:secret@example.com/app.git"),
            "ssh://ada@example.com/app.git"
        );
        assert_eq!(
            strip_userinfo("http://ghp_token@example.com/app.git"),
            "http://example.com/app.git"
        );
        // A quote in a password is part of it.
        assert_eq!(
            strip_userinfo("fatal: 'https://ada:it's\"me@example.com/app.git' not found"),
            "fatal: 'https://example.com/app.git' not found"
        );
        assert_eq!(
            strip_userinfo("ssh://ada:it's@example.com/app.git"),
            "ssh://ada@example.com/app.git"
        );
        assert_eq!(
            strip_userinfo("from 'https://example.com' by ada@example.org"),
            "from 'https://example.com' by ada@example.org"
        );
    }

    #[test]
    fn a_quote_before_punctuation_can_be_in_a_password() {
        for password in ["a')b", "it',x", "it'>x", "a';b", "a\"}b"] {
            assert_eq!(
                redact(&format!("https://ada:{password}@example.com/app.git")),
                "https://***@example.com/app.git"
            );
        }
        assert_eq!(
            redact("[\"https://example.com:80\",\"ada@example.org\"]"),
            "[\"https://example.com:80\",\"ada@example.org\"]"
        );
    }

    #[test]
    fn hides_url_credentials() {
        assert_eq!(
            redact("push https://x-access-token:ghp_abc@github.com/a/b.git main"),
            "push https://***@github.com/a/b.git main"
        );
        assert_eq!(
            redact("fatal: 'https://tok@gitlab.com/x' not found"),
            "fatal: 'https://***@gitlab.com/x' not found"
        );
        // A quote in a password is part of it.
        assert_eq!(
            redact("https://ada:it's-secret@example.com/app.git"),
            "https://***@example.com/app.git"
        );
        assert_eq!(
            redact("clone \"https://ada:a\"b'c@example.com\" there"),
            "clone \"https://***@example.com\" there"
        );
        assert_eq!(
            redact("https://bot@ci:it's@example.com/app.git"),
            "https://***@example.com/app.git"
        );
        // A quote that closes a quoted URL still ends it.
        for text in [
            "fatal: 'https://tok@gitlab.com' not found",
            "Password for 'https://example.com': sent by ada@example.org",
            "url=\"https://example.com\" mail=ada@example.org",
        ] {
            assert_eq!(redact(text), text.replace("tok@", "***@"), "{text}");
        }
    }

    #[test]
    fn hides_header_values_in_traces() {
        let trace = "=> Send header: Authorization: <redacted>\n=> Send header: X-Tok: s3cret\n=> Send header: Host: x.com\n<= Recv header: Set-Cookie: sid=1\n<= Recv header: HTTP/1.1 200 OK\nhttps://me:pw@x.com/a";
        assert_eq!(
            super::redact_trace(trace),
            "=> Send header: Authorization: <hidden>\n=> Send header: X-Tok: <hidden>\n=> Send header: Host: x.com\n<= Recv header: Set-Cookie: <hidden>\n<= Recv header: HTTP/1.1 200 OK\nhttps://***@x.com/a"
        );
    }

    #[test]
    fn hides_http2_header_values() {
        let trace = "== Info: [HTTP/2] [1] [authorization: Basic eDp5]\n== Info: [HTTP/2] [1] [:path: /a/b.git/info/refs]\n== Info: h2 [x-tok: s3cret]\n== Info: h2h3 [cookie: a=b]\n== Info: h2h3 [user-agent: git/2.43]\n== Info: Server auth using Basic with user 'ghp_abc'";
        assert_eq!(
            super::redact_trace(trace),
            "== Info: [HTTP/2] [1] [authorization: <hidden>]\n== Info: [HTTP/2] [1] [:path: /a/b.git/info/refs]\n== Info: h2 [x-tok: <hidden>]\n== Info: h2h3 [cookie: <hidden>]\n== Info: h2h3 [user-agent: git/2.43]\n== Info: Server auth using Basic with user '***'"
        );
    }

    #[test]
    fn hides_cookie_values_curl_reports() {
        let trace = "== Info: Added cookie sid=\"s3cret\" for domain x.com, path /, expire 0\n19:00:00.000000 http.c:845              == Info: Replaced cookie o=\"a\" for domain b\" for domain .x.com, path /, expire 1\n== Info: Added cookie jar";
        assert_eq!(
            super::redact_trace(trace),
            "== Info: Added cookie sid=\"<hidden>\" for domain x.com, path /, expire 0\n19:00:00.000000 http.c:845              == Info: Replaced cookie o=\"<hidden>\" for domain .x.com, path /, expire 1\n== Info: Added cookie jar"
        );
    }

    #[test]
    fn leaves_other_text_alone() {
        let text = "fetch git@github.com:a/b.git and https://github.com/a/b";
        assert_eq!(redact(text), text);
    }

    /// The user name can hold a quote too.
    #[test]
    fn hides_an_auth_user_with_a_quote_in_it() {
        assert_eq!(
            super::redact_trace("== Info: Server auth using Basic with user 'it's-tok'"),
            "== Info: Server auth using Basic with user '***'"
        );
    }

    /// The quote closes the URL here; the address after it is someone's mail.
    #[test]
    fn a_quoted_url_ends_at_its_quote_without_a_space_after_it() {
        for text in [
            r#"{"url":"https://example.com","mail":"ada@example.org"}"#,
            r#"<a href="https://example.com">ada@example.org</a>"#,
        ] {
            assert_eq!(redact(text), text);
        }
    }

    /// Pasted as it is, a password can hold a slash. Git can't use such an
    /// address, and says so with all of it.
    #[test]
    fn hides_a_password_with_a_slash_in_it() {
        assert_eq!(
            redact("fatal: 'https://ada:pa/ss@example.com/app.git': bad port"),
            "fatal: 'https://***@example.com/app.git': bad port"
        );
        for text in [
            "https://example.com:8443/npm/@scope/pkg",
            "https://example.com/@ada",
            "http://[::1]:80/@ada",
        ] {
            assert_eq!(redact(text), text);
        }
    }
}
