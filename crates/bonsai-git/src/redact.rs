//! Keeps credentials out of the activity log.

/// Replaces the userinfo of any `scheme://user:secret@host` URL with `***`.
pub(crate) fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme_end) = rest.find("://") {
        let (head, tail) = rest.split_at(scheme_end + 3);
        out.push_str(head);
        let authority_end = tail
            .find(|c: char| c == '/' || c.is_whitespace() || c == '\'' || c == '"')
            .unwrap_or(tail.len());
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
];

/// Cleans traced Git output (`GIT_TRACE_CURL`, `ssh -v`) for showing: URL
/// credentials hidden, and header values hidden except for headers known
/// to be harmless, since a custom header can carry a token.
pub(crate) fn redact_trace(text: &str) -> String {
    text.lines()
        .map(|line| {
            let header = ["Send header: ", "Recv header: "]
                .iter()
                .find_map(|marker| line.find(marker).map(|at| at + marker.len()));
            if let Some(start) = header
                && let Some((name, _)) = line[start..].split_once(':')
                && !name.contains(' ')
                && !SAFE_HEADERS.contains(&name.to_ascii_lowercase().as_str())
            {
                return format!("{}{name}: <hidden>", &line[..start]);
            }
            redact(line)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::redact;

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
    fn leaves_other_text_alone() {
        let text = "fetch git@github.com:a/b.git and https://github.com/a/b";
        assert_eq!(redact(text), text);
    }
}
