//! The HTTP client providers use: the system's `curl`, so requests follow
//! the system's certificates and proxy settings with no TLS stack in
//! Bonsai. Headers and bodies go to curl on stdin as a config file, so
//! tokens never appear in the process list.

use std::{
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use bonsai_providers::{
    BoxFuture, ConditionalClient, FileBody, HttpClient, Method, RateGate, Request, Response,
    TOO_LARGE, form_file_name,
};
use futures::channel::oneshot;

#[derive(Clone, Debug)]
pub struct CurlClient {
    program: String,
}

impl Default for CurlClient {
    fn default() -> Self {
        Self {
            program: if cfg!(target_os = "macos") {
                "/usr/bin/curl".to_owned()
            } else {
                "curl".to_owned()
            },
        }
    }
}

/// Quotes a value for a curl config file.
fn quote(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A request body curl reads from a file because it can't go inline, such
/// as a release asset. The file is removed when this drops.
struct BodyFile(PathBuf);

impl BodyFile {
    fn write(bytes: &[u8]) -> Result<Self, String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "bonsai-upload-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options
            .open(&path)
            .map_err(|e| format!("Bonsai could not stage the upload: {e}"))?;
        let file_path = Self(path);
        file.write_all(bytes)
            .map_err(|e| format!("Bonsai could not stage the upload: {e}"))?;
        Ok(file_path)
    }
}

impl Drop for BodyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The longest body sent inline in curl's config; curl caps a config line.
const INLINE_BODY: usize = 64 * 1024;

/// The body as text for the config file, when it is text curl can take
/// inline. A body starting with `@` is never inline: curl would read it as
/// the name of a local file to send instead.
fn text_body(body: &[u8]) -> Option<&str> {
    if body.len() > INLINE_BODY || body.first() == Some(&b'@') {
        return None;
    }
    std::str::from_utf8(body)
        .ok()
        .filter(|text| !text.contains('\0'))
}

/// Seconds a request may take: a minute, and more for large uploads at
/// 50 KB/s at least.
fn max_time(body_len: u64) -> u64 {
    60 + body_len / 50_000
}

/// Quotes a value inside one of curl's `--form` fields, such as a path or
/// a file name, where `;` and `,` would otherwise end the value.
fn form_quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A file body's path as text curl can take: absolute, so it can't be
/// curl's `-` for standard input, and UTF-8, as the config file is.
fn file_path(file: &FileBody) -> Result<&str, String> {
    let path = file.path();
    if !path.is_absolute() {
        return Err("The file to send must have an absolute path.".to_owned());
    }
    path.to_str()
        .ok_or_else(|| "The file to send must have a path that is text.".to_owned())
}

/// Whether curl's `--upload-file` would add the file's name to `url`, as
/// it does to a URL that ends with `/` or whose path is empty or ends with
/// `/`, which would send the file somewhere the provider didn't name.
fn takes_file_name(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let before_query = rest.split(['?', '#']).next().unwrap_or(rest);
    rest.ends_with('/') || before_query.ends_with('/') || !before_query.contains('/')
}

/// Whether a media type is `type/subtype` in plain token characters, as
/// curl's form syntax takes it unquoted.
fn plain_media_type(content_type: &str) -> bool {
    let token = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "!#$&-^_.+".contains(c))
    };
    content_type
        .split_once('/')
        .is_some_and(|(kind, subtype)| token(kind) && token(subtype))
}

/// The config lines that send a file body from disk as curl reads it, so
/// it is never held in memory: the file as the raw body, or as the one
/// file field of a multipart form, whose `Content-Type` curl sets.
fn file_lines(file: &FileBody, url: &str) -> Result<Vec<String>, String> {
    let path = file_path(file)?;
    Ok(match file {
        FileBody::Raw(_) => {
            if takes_file_name(url) {
                return Err("The address to send the file to must name a path.".to_owned());
            }
            vec![format!("upload-file = {}", quote(path))]
        }
        FileBody::Multipart {
            field,
            file_name,
            content_type,
            ..
        } => {
            // The field name and media type go unquoted, so they must be
            // plain tokens; the path and file name are quoted.
            if field.is_empty()
                || !field
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return Err("The form field's name must be a plain word.".to_owned());
            }
            let content_type = if plain_media_type(content_type) {
                content_type.as_str()
            } else {
                "application/octet-stream"
            };
            let value = format!(
                "{field}=@{};filename={};type={content_type}",
                form_quote(path),
                form_quote(&form_file_name(file_name)),
            );
            vec![format!("form = {}", quote(&value))]
        }
    })
}

/// Config lines every request has. The URL and any output path are taken
/// as they are: no `[1-3]` or `{a,b}` ranges in the one, no `#1` in the
/// other. And a redirect from HTTPS never downgrades to plain HTTP.
fn literal_and_secure(url: &str) -> Vec<String> {
    let mut lines = vec!["globoff".to_owned()];
    if url.starts_with("https://") {
        lines.push("proto-redir = \"=https\"".to_owned());
    }
    lines
}

/// curl's config, and the file holding a binary body, which must outlive
/// the request.
fn config(request: &Request) -> Result<(String, Option<BodyFile>), String> {
    let body_len = match &request.file {
        Some(file) => {
            // A regular file only: a device or pipe has no length to send.
            let metadata = std::fs::metadata(file.path())
                .map_err(|e| format!("Bonsai could not read the file to send: {e}"))?;
            if !metadata.is_file() {
                return Err("Bonsai can only send a regular file.".to_owned());
            }
            metadata.len()
        }
        None => request.body.len() as u64,
    };
    let mut lines = vec![
        format!("url = {}", quote(&request.url)),
        "silent".to_owned(),
        "show-error".to_owned(),
        "include".to_owned(),
        "connect-timeout = 30".to_owned(),
        // Follow redirects, such as Bitbucket's diffs. curl drops the
        // Authorization header if a redirect leaves the host.
        "location".to_owned(),
        "max-redirs = 5".to_owned(),
        "proto = \"=https,http\"".to_owned(),
        // No Expect: 100-continue round trip.
        "header = \"Expect:\"".to_owned(),
    ];
    lines.extend(literal_and_secure(&request.url));
    // An answer longer than is wanted, such as a huge file where an image
    // should be, is given up on: at its headers when they say how long it
    // is, and otherwise as it is read (see `run`).
    if let Some(most) = request.max_response {
        lines.push(format!("max-filesize = {most}"));
    }
    let mut file = None;
    match request.method {
        Method::Get | Method::Delete if request.file.is_some() => {
            return Err("Only a POST, PUT or PATCH sends a file.".to_owned());
        }
        // A GET can be a large body, such as a CI job's log: an hour at
        // most, but give up when under 1 byte a second for a minute.
        Method::Get => lines.extend([
            "max-time = 3600".to_owned(),
            "speed-limit = 1".to_owned(),
            "speed-time = 60".to_owned(),
        ]),
        Method::Delete if request.body.is_empty() => {
            lines.push(format!("max-time = {}", max_time(body_len)));
            lines.push("request = \"DELETE\"".to_owned());
        }
        // A DELETE can carry a body too, such as the reaction Gitea takes
        // back.
        Method::Delete | Method::Post | Method::Put | Method::Patch => {
            let verb = match request.method {
                Method::Put => "PUT",
                Method::Patch => "PATCH",
                Method::Delete => "DELETE",
                _ => "POST",
            };
            lines.push(format!("max-time = {}", max_time(body_len)));
            lines.push(format!("request = \"{verb}\""));
            if let Some(file) = &request.file {
                lines.extend(file_lines(file, &request.url)?);
            } else if let Some(body) = text_body(&request.body) {
                lines.push(format!("data-binary = {}", quote(body)));
            } else {
                let staged = BodyFile::write(&request.body)?;
                let path = staged.0.to_string_lossy().into_owned();
                lines.push(format!("data-binary = {}", quote(&format!("@{path}"))));
                file = Some(staged);
            }
        }
    }
    // A multipart form's Content-Type names curl's boundary, so curl sets it.
    let multipart = matches!(request.file, Some(FileBody::Multipart { .. }));
    for (name, value) in &request.headers {
        if multipart && name.eq_ignore_ascii_case("Content-Type") {
            continue;
        }
        lines.push(format!("header = {}", quote(&format!("{name}: {value}"))));
    }
    Ok((lines.join("\n") + "\n", file))
}

/// The config for a download: the body goes to `dest`, curl prints only the
/// final status, and there's no overall time limit, only one on stalls.
fn download_config(request: &Request, dest: &Path) -> Result<String, String> {
    let dest = dest.to_str().ok_or("The download's path must be text.")?;
    let mut lines = vec![
        format!("url = {}", quote(&request.url)),
        "silent".to_owned(),
        "show-error".to_owned(),
        format!("output = {}", quote(dest)),
        "write-out = \"%{http_code} %{content_type}\"".to_owned(),
        "connect-timeout = 30".to_owned(),
        // Give up when under 1 byte a second for a minute.
        "speed-limit = 1".to_owned(),
        "speed-time = 60".to_owned(),
        // Follow the redirect to the file's storage, such as GitHub's to
        // blob storage. curl sends the Authorization header only to the
        // first host, never to the one it's redirected to.
        "location".to_owned(),
        "max-redirs = 5".to_owned(),
        "proto = \"=https,http\"".to_owned(),
    ];
    lines.extend(literal_and_secure(&request.url));
    for (name, value) in &request.headers {
        lines.push(format!("header = {}", quote(&format!("{name}: {value}"))));
    }
    Ok(lines.join("\n") + "\n")
}

/// Room for an answer's headers, and those of redirects before it, on top
/// of the most its body may be.
const HEADERS_ALLOWANCE: u64 = 256 * 1024;

/// What curl exits with when an answer is longer than `max-filesize`
/// (`CURLE_FILESIZE_EXCEEDED`).
const CURL_FILESIZE_EXCEEDED: i32 = 63;

/// The most of a refused download's body that is kept as the error.
const ERROR_BODY_LIMIT: u64 = 64 * 1024;

/// Splits curl's `--include` output into the final response.
fn parse(output: &[u8]) -> Result<Response, String> {
    let mut rest = output;
    loop {
        let end = rest
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or("The response had no headers.")?;
        let head = String::from_utf8_lossy(&rest[..end]).into_owned();
        let body = &rest[end + 4..];
        let mut lines = head.lines();
        let status: u16 = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .ok_or("The response had no status.")?;
        // Interim responses (100 Continue) and followed redirects come
        // before the real one.
        if (100..200).contains(&status)
            || ((300..400).contains(&status) && body.starts_with(b"HTTP/"))
        {
            rest = body;
            continue;
        }
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(n, v)| (n.trim().to_owned(), v.trim().to_owned()))
            .collect();
        return Ok(Response {
            status,
            headers,
            body: body.to_vec(),
        });
    }
}

/// What curl printed after a download (`write-out`): the final answer's
/// status, and its `Content-Type` when it has one, which tells a sign-in
/// page from the file asked for.
fn download_outcome(printed: &str) -> Option<(u16, Vec<(String, String)>)> {
    let printed = printed.trim();
    let (status, kind) = printed.split_once(' ').unwrap_or((printed, ""));
    let status = status.parse().ok()?;
    let kind = kind.trim();
    let headers = if kind.is_empty() {
        Vec::new()
    } else {
        vec![("Content-Type".to_owned(), kind.to_owned())]
    };
    Some((status, headers))
}

/// Where a download is written until it finishes: next to `dest`, so the
/// rename that puts it in place doesn't cross volumes.
fn partial(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".download");
    dest.with_file_name(name)
}

impl CurlClient {
    /// Streams a GET's body to `dest` through a partial file, which is
    /// removed if the transfer fails or the server refuses.
    fn download_blocking(&self, request: &Request, dest: &Path) -> Result<Response, String> {
        let part = partial(dest);
        let result = self
            .run(&download_config(request, &part)?, None)
            .and_then(|stdout| {
                download_outcome(&String::from_utf8_lossy(&stdout))
                    .ok_or_else(|| "The response had no status.".to_owned())
            });
        let (status, headers) = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                let _ = std::fs::remove_file(&part);
                return Err(error);
            }
        };
        if (200..300).contains(&status) {
            std::fs::rename(&part, dest).map_err(|e| {
                let _ = std::fs::remove_file(&part);
                e.to_string()
            })?;
            return Ok(Response {
                status,
                headers,
                body: Vec::new(),
            });
        }
        // The server's error, which is small, for the provider to read.
        let mut body = Vec::new();
        if let Ok(file) = std::fs::File::open(&part) {
            let _ = file.take(ERROR_BODY_LIMIT).read_to_end(&mut body);
        }
        let _ = std::fs::remove_file(&part);
        Ok(Response {
            status,
            headers,
            body,
        })
    }

    fn send_blocking(&self, request: &Request) -> Result<Response, String> {
        let (config, _body_file) = config(request)?;
        // The headers of the answer, and of any redirects before it, come
        // with the body.
        let most = request
            .max_response
            .map(|most| most.saturating_add(HEADERS_ALLOWANCE));
        parse(&self.run(&config, most)?)
    }

    /// Runs curl with a config file on stdin, and returns what it printed:
    /// at most `most` bytes, past which curl is stopped and the request
    /// fails, so an answer of any length is never held in memory.
    fn run(&self, config: &str, most: Option<u64>) -> Result<Vec<u8>, String> {
        let mut child = Command::new(&self.program)
            .args(["--disable", "--config", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("curl could not start: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(config.as_bytes())
                .map_err(|e| e.to_string())?;
        }
        if let Some(most) = most
            && let Some(stdout) = child.stdout.take()
        {
            let mut read = Vec::new();
            let result = stdout.take(most.saturating_add(1)).read_to_end(&mut read);
            if result.is_err() || read.len() as u64 > most {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match result {
                    Err(error) => error.to_string(),
                    Ok(_) => TOO_LARGE.to_owned(),
                });
            }
            let output = child.wait_with_output().map_err(|e| e.to_string())?;
            return Self::printed(&output, read);
        }
        let mut output = child.wait_with_output().map_err(|e| e.to_string())?;
        let stdout = std::mem::take(&mut output.stdout);
        Self::printed(&output, stdout)
    }

    /// What curl printed, or its error when it failed.
    fn printed(output: &std::process::Output, stdout: Vec<u8>) -> Result<Vec<u8>, String> {
        // An answer longer than was wanted (`max-filesize`), by its
        // headers or as it came: told to the provider in the one way it
        // knows it by, not in curl's words.
        if output.status.code() == Some(CURL_FILESIZE_EXCEEDED) {
            return Err(TOO_LARGE.to_owned());
        }
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr)
                .trim()
                .trim_start_matches("curl: ")
                .to_owned();
            return Err(if message.is_empty() {
                "The request failed.".to_owned()
            } else {
                message
            });
        }
        Ok(stdout)
    }
}

impl HttpClient for CurlClient {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        let (tx, rx) = oneshot::channel();
        let client = self.clone();
        std::thread::spawn(move || {
            let _ = tx.send(client.send_blocking(&request));
        });
        Box::pin(async move {
            rx.await
                .unwrap_or_else(|_| Err("The request stopped.".to_owned()))
        })
    }

    /// curl reads a file body from disk as it sends it.
    fn upload(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        self.send(request)
    }

    fn download<'a>(
        &'a self,
        request: Request,
        dest: &'a Path,
    ) -> BoxFuture<'a, Result<Response, String>> {
        let (tx, rx) = oneshot::channel();
        let client = self.clone();
        let dest = dest.to_path_buf();
        std::thread::spawn(move || {
            let _ = tx.send(client.download_blocking(&request, &dest));
        });
        Box::pin(async move {
            rx.await
                .unwrap_or_else(|_| Err("The download stopped.".to_owned()))
        })
    }
}

/// Debug builds only: answers requests from a JSON file named by
/// `BONSAI_HTTP_REPLAY`, `{"url substring": "body", ...}`, so screenshots
/// and demos show hosted data with no network or account. The most
/// specific key wins. An answer can also be an object with `$status`,
/// `$headers` (an object), `$body` or `$file` (a file whose bytes are the
/// body, such as an image), and `$delay_ms`, how long it takes to come.
#[cfg(debug_assertions)]
pub struct Replay(Vec<(String, Response, u64)>);

#[cfg(debug_assertions)]
impl Replay {
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let path = std::env::var_os("BONSAI_HTTP_REPLAY")?;
        let text = std::fs::read_to_string(path).ok()?;
        Self::parse(&text)
    }

    fn parse(text: &str) -> Option<Self> {
        let map: serde_json::Map<String, serde_json::Value> = serde_json::from_str(text).ok()?;
        Some(Self(
            map.into_iter()
                .map(|(k, v)| {
                    let delay = v
                        .get("$delay_ms")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0);
                    (k, Self::answer(&v), delay)
                })
                .collect(),
        ))
    }

    fn answer(value: &serde_json::Value) -> Response {
        let ok = |body: Vec<u8>| Response {
            status: 200,
            headers: Vec::new(),
            body,
        };
        let Some(object) = value
            .as_object()
            .filter(|o| o.keys().any(|k| k.starts_with('$')))
        else {
            return ok(value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned)
                .into_bytes());
        };
        let body = match (object.get("$body"), object.get("$file")) {
            (_, Some(file)) => file
                .as_str()
                .and_then(|path| std::fs::read(path).ok())
                .unwrap_or_default(),
            (Some(body), None) => body
                .as_str()
                .map_or_else(|| body.to_string(), str::to_owned)
                .into_bytes(),
            (None, None) => Vec::new(),
        };
        Response {
            status: object
                .get("$status")
                .and_then(serde_json::Value::as_u64)
                .and_then(|s| u16::try_from(s).ok())
                .unwrap_or(200),
            headers: object
                .get("$headers")
                .and_then(serde_json::Value::as_object)
                .map_or_else(Vec::new, |headers| {
                    headers
                        .iter()
                        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
                        .collect()
                }),
            body,
        }
    }
}

#[cfg(debug_assertions)]
impl HttpClient for Replay {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        let found = self
            .0
            .iter()
            .filter(|(key, ..)| request.url.contains(key.as_str()))
            // The most specific key wins: `/issues/7/comments` over `/issues`.
            .max_by_key(|(key, ..)| key.len())
            .map(|(_, response, delay)| (response.clone(), *delay));
        let (response, delay) = found.unwrap_or_else(|| {
            let missing = Response {
                status: 404,
                headers: Vec::new(),
                body: b"{}".to_vec(),
            };
            (missing, 0)
        });
        if delay == 0 {
            return Box::pin(async move { Ok(response) });
        }
        let (tx, rx) = oneshot::channel();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(delay));
            let _ = tx.send(response);
        });
        Box::pin(async move { rx.await.map_err(|_| "The request stopped.".to_owned()) })
    }
}

/// The client the app uses: the system's curl, asking again about GETs it
/// has answers for conditionally (one cache for the whole app, so every
/// view's reads share it) and holding back what a host that limits
/// requests said to wait for (one gate, so a limit one screen ran into
/// holds the others' reads back too), or a replay in debug builds.
#[must_use]
pub fn default_client() -> std::sync::Arc<dyn HttpClient> {
    static SHARED: std::sync::OnceLock<std::sync::Arc<dyn HttpClient>> = std::sync::OnceLock::new();
    SHARED
        .get_or_init(|| {
            #[cfg(debug_assertions)]
            if let Some(replay) = Replay::from_env() {
                return std::sync::Arc::new(replay);
            }
            std::sync::Arc::new(RateGate::new(ConditionalClient::new(CurlClient::default())))
        })
        .clone()
}

/// Whether requests are replayed, so a missing token is not an error.
#[must_use]
pub fn replaying() -> bool {
    cfg!(debug_assertions) && std::env::var_os("BONSAI_HTTP_REPLAY").is_some()
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
    };

    use super::*;

    // Replay exists only in debug builds.
    #[cfg(debug_assertions)]
    #[test]
    fn replays_bodies_and_answers_with_headers() {
        let replay = Replay::parse(
            r#"{"/user": {"$headers": {"X-OAuth-Scopes": "repo"}, "$body": {"login": "ada"}},
                "/repos": [1],
                "/gone": {"$status": 403, "$body": "no"}}"#,
        )
        .unwrap();
        let send = |url: &str| futures::executor::block_on(replay.send(Request::get(url))).unwrap();
        let user = send("https://api.github.com/user");
        assert_eq!(user.header("x-oauth-scopes"), Some("repo"));
        assert_eq!(user.body, br#"{"login":"ada"}"#);
        assert_eq!(send("https://h/repos").body, b"[1]");
        assert_eq!(send("https://h/gone").status, 403);
        assert_eq!(send("https://h/else").status, 404);
    }

    #[test]
    fn sends_headers_and_body_and_reads_the_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = Vec::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                head.push(line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let mut stream = stream;
            stream
                .write_all(b"HTTP/1.1 201 Created\r\nLink: <x>; rel=\"next\"\r\nContent-Length: 2\r\n\r\nok")
                .unwrap();
            (head, String::from_utf8(body).unwrap())
        });

        let request = Request::post(
            format!("http://127.0.0.1:{port}/repos"),
            r#"{"name":"a \"b\""}"#,
        )
        .header("Authorization", "Bearer secret-token")
        .header("Content-Type", "application/json");
        let response = futures::executor::block_on(CurlClient::default().send(request)).unwrap();
        assert_eq!(response.status, 201);
        assert_eq!(response.header("link"), Some("<x>; rel=\"next\""));
        assert_eq!(response.body, b"ok");
        let (head, body) = server.join().unwrap();
        assert!(head[0].starts_with("POST /repos HTTP/1.1"));
        assert!(
            head.iter()
                .any(|h| h.trim() == "Authorization: Bearer secret-token")
        );
        assert_eq!(body, r#"{"name":"a \"b\""}"#);
    }

    #[test]
    fn sends_binary_bodies_from_a_file_it_then_removes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let mut stream = stream;
            stream
                .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\n{}")
                .unwrap();
            body
        });
        let bytes = vec![0u8, 159, 146, 150, b'"', b'\n', 255];
        let request = Request::post(format!("http://127.0.0.1:{port}/assets"), bytes.clone())
            .header("Content-Type", "application/octet-stream");
        let (_, staged) = config(&request).unwrap();
        let staged_path = staged.as_ref().unwrap().0.clone();
        assert_eq!(std::fs::read(&staged_path).unwrap(), bytes);
        drop(staged);
        assert!(!staged_path.exists());
        let response = futures::executor::block_on(CurlClient::default().send(request)).unwrap();
        assert_eq!(response.status, 201);
        assert_eq!(server.join().unwrap(), bytes);
    }

    #[test]
    fn never_lets_a_body_name_a_local_file() {
        // curl reads `data-binary = "@path"` as a file to send, so a text
        // asset starting with `@` must be staged like a binary one.
        assert_eq!(text_body(b"{\"a\":1}"), Some("{\"a\":1}"));
        assert_eq!(text_body(b"@/etc/passwd"), None);
        assert_eq!(text_body(&vec![b'a'; INLINE_BODY + 1]), None);
        let request = Request::post("http://127.0.0.1:1/assets", "@/etc/passwd");
        let (config, staged) = config(&request).unwrap();
        let staged = staged.unwrap();
        assert_eq!(std::fs::read(&staged.0).unwrap(), b"@/etc/passwd");
        assert!(!config.contains("@/etc/passwd"));
    }

    #[test]
    fn follows_redirects_on_the_same_host() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for reply in [
                "HTTP/1.1 302 Found\r\nLocation: /diff/x\r\nContent-Length: 0\r\n\r\n",
                "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndiff",
            ] {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = Vec::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    head.push(line.trim().to_owned());
                }
                let mut stream = stream;
                stream.write_all(reply.as_bytes()).unwrap();
                seen.push(head);
            }
            seen
        });
        let request = Request::get(format!("http://127.0.0.1:{port}/pullrequests/1/diff"))
            .header("Authorization", "Bearer t");
        let response = futures::executor::block_on(CurlClient::default().send(request)).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"diff");
        let seen = server.join().unwrap();
        assert!(seen[1][0].starts_with("GET /diff/x"));
        assert!(seen[1].iter().any(|h| h == "Authorization: Bearer t"));
    }

    #[test]
    fn gives_up_on_an_answer_longer_than_wanted() {
        // One that says how long it is, and one that only ends when the
        // connection closes: neither is read to its end.
        for head in [
            "HTTP/1.1 200 OK\r\nContent-Length: 4000000\r\n\r\n",
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n",
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let head = head.to_owned();
            std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 2048];
                let _ = stream.read(&mut request);
                let _ = stream.write_all(head.as_bytes());
                // The client hangs up part way.
                let _ = stream.write_all(&vec![b'a'; 4_000_000]);
            });
            let request = Request::get(format!("http://127.0.0.1:{port}/big.png")).at_most(1000);
            let error =
                futures::executor::block_on(CurlClient::default().send(request)).unwrap_err();
            // In the one way a provider knows it by, whichever way curl
            // came to it.
            assert_eq!(error, bonsai_providers::TOO_LARGE);
        }
        // One within the limit is read whole.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = serve_once(
            listener,
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\npng".to_owned(),
        );
        let request = Request::get(format!("http://127.0.0.1:{port}/small.png")).at_most(1000);
        let response = futures::executor::block_on(CurlClient::default().send(request)).unwrap();
        assert_eq!(response.body, b"png");
        seen.join().unwrap();
    }

    /// Answers one request with `reply`, and returns its request lines.
    fn serve_once(listener: TcpListener, reply: String) -> std::thread::JoinHandle<Vec<String>> {
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = Vec::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                head.push(line.trim().to_owned());
            }
            let mut stream = stream;
            stream.write_all(reply.as_bytes()).unwrap();
            head
        })
    }

    #[test]
    fn downloads_to_disk_without_sending_the_token_to_another_host() {
        let api = TcpListener::bind("127.0.0.1:0").unwrap();
        let storage = TcpListener::bind("127.0.0.1:0").unwrap();
        let api_port = api.local_addr().unwrap().port();
        let storage_port = storage.local_addr().unwrap().port();
        // `localhost` is another host name than `127.0.0.1`, as blob
        // storage is to the API.
        let api_seen = serve_once(
            api,
            format!(
                "HTTP/1.1 302 Found\r\nLocation: http://localhost:{storage_port}/blob/a.zip?sig=x\r\nContent-Length: 0\r\n\r\n"
            ),
        );
        let storage_seen = serve_once(
            storage,
            "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: 7\r\n\r\nPK\x03\x04zip".to_owned(),
        );
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("coverage.zip");
        let request = Request::get(format!(
            "http://127.0.0.1:{api_port}/actions/artifacts/7/zip"
        ))
        .header("Authorization", "Bearer secret-token");
        let response =
            futures::executor::block_on(CurlClient::default().download(request, &dest)).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.header("Content-Type"), Some("application/zip"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"PK\x03\x04zip");
        assert!(!partial(&dest).exists());
        let api_seen = api_seen.join().unwrap();
        assert!(
            api_seen
                .iter()
                .any(|h| h == "Authorization: Bearer secret-token")
        );
        let storage_seen = storage_seen.join().unwrap();
        assert!(storage_seen[0].starts_with("GET /blob/a.zip?sig=x"));
        assert!(
            !storage_seen
                .iter()
                .any(|h| h.to_ascii_lowercase().starts_with("authorization")),
            "{storage_seen:?}"
        );
    }

    #[test]
    fn a_download_says_its_status_and_what_kind_of_file_came() {
        assert_eq!(download_outcome("404\n"), Some((404, Vec::new())));
        assert_eq!(download_outcome("204 "), Some((204, Vec::new())));
        assert_eq!(
            download_outcome("200 text/html; charset=utf-8"),
            Some((
                200,
                vec![("Content-Type".into(), "text/html; charset=utf-8".into())]
            ))
        );
        assert_eq!(download_outcome(""), None);
    }

    #[test]
    fn a_download_takes_its_url_and_path_literally_and_stays_on_https() {
        let request = Request::get("https://api.example/a/[1-3]/zip").header("X", "a\"\nb");
        let config = download_config(&request, Path::new("/tmp/#1 \"x\".zip.download")).unwrap();
        assert!(config.contains("\ngloboff\n"), "{config}");
        assert!(config.contains("\nproto-redir = \"=https\"\n"), "{config}");
        assert!(config.contains("output = \"/tmp/#1 \\\"x\\\".zip.download\"\n"));
        assert!(config.contains("header = \"X: a\\\"\\nb\"\n"), "{config}");
        let plain = download_config(&Request::get("http://127.0.0.1/zip"), Path::new("/tmp/a"));
        assert!(!plain.unwrap().contains("proto-redir"));
    }

    #[test]
    fn a_request_takes_its_url_literally_and_stays_on_https() {
        let (secure, _) = config(&Request::get("https://api.example/a/[1-3]?q={a,b}")).unwrap();
        assert!(secure.contains("\ngloboff\n"), "{secure}");
        assert!(secure.contains("\nproto-redir = \"=https\"\n"), "{secure}");
        let (plain, _) = config(&Request::get("http://127.0.0.1/a")).unwrap();
        assert!(plain.contains("\ngloboff\n"), "{plain}");
        assert!(!plain.contains("proto-redir"));
    }

    #[test]
    fn a_delete_sends_its_body_only_when_it_has_one() {
        let (bare, _) = config(&Request::delete("https://api.example/a")).unwrap();
        assert!(bare.contains("request = \"DELETE\""), "{bare}");
        assert!(!bare.contains("data-binary"), "{bare}");
        let mut request = Request::delete("https://api.example/a");
        request.body = br#"{"content":"heart"}"#.to_vec();
        let (with_body, _) = config(&request).unwrap();
        assert!(with_body.contains("request = \"DELETE\""), "{with_body}");
        assert!(with_body.contains("data-binary"), "{with_body}");
    }

    #[test]
    fn a_refused_download_leaves_no_file() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = serve_once(
            listener,
            "HTTP/1.1 410 Gone\r\nContent-Length: 20\r\n\r\n{\"message\":\"Gone\"}  ".to_owned(),
        );
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("old.zip");
        let response = futures::executor::block_on(
            CurlClient::default()
                .download(Request::get(format!("http://127.0.0.1:{port}/zip")), &dest),
        )
        .unwrap();
        server.join().unwrap();
        assert_eq!(response.status, 410);
        assert!(String::from_utf8_lossy(&response.body).contains("Gone"));
        assert!(!dest.exists());
        assert!(!partial(&dest).exists());
    }

    /// Answers one request with `reply`, and returns its request lines and
    /// body.
    fn serve_upload(
        listener: TcpListener,
        reply: &'static str,
    ) -> std::thread::JoinHandle<(Vec<String>, Vec<u8>)> {
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = Vec::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                head.push(line.trim().to_owned());
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let mut stream = stream;
            stream.write_all(reply.as_bytes()).unwrap();
            (head, body)
        })
    }

    const CREATED: &str = "HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\n{}";

    #[test]
    fn streams_a_raw_file_body_from_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Bonsai \"1.2\" [a].dmg");
        let bytes = vec![b'@', 0, 159, 146, 150, b'"', b'\n', 255];
        std::fs::write(&path, &bytes).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = serve_upload(listener, CREATED);
        let request = Request::post(format!("http://127.0.0.1:{port}/assets?name=a"), Vec::new())
            .header("Content-Type", "application/x-apple-diskimage")
            .header("Authorization", "Bearer secret-token")
            .file(FileBody::Raw(path.clone()));
        let (config, staged) = config(&request).unwrap();
        // Sent from where it is: no staged copy, nothing read inline.
        assert!(staged.is_none());
        assert!(!config.contains("data-binary"), "{config}");
        assert!(
            config.contains(&format!(
                "upload-file = {}\n",
                quote(path.to_str().unwrap())
            )),
            "{config}"
        );
        let response = futures::executor::block_on(CurlClient::default().upload(request)).unwrap();
        assert_eq!(response.status, 201);
        let (head, body) = server.join().unwrap();
        assert!(
            head[0].starts_with("POST /assets?name=a HTTP/1.1"),
            "{head:?}"
        );
        assert!(
            head.iter()
                .any(|h| h == "Content-Type: application/x-apple-diskimage")
        );
        assert!(
            head.iter()
                .any(|h| h == "Authorization: Bearer secret-token")
        );
        assert_eq!(body, bytes);
    }

    #[test]
    fn streams_a_multipart_file_from_its_path() {
        let dir = tempfile::tempdir().unwrap();
        // curl's form syntax splits on `;` and `,` and reads `"` and `\`,
        // so the path is quoted, and only it is read as a file.
        let path = dir.path().join("a;b,c\"d\\e @f.zip");
        let bytes = b"PK\x03\x04\0\xff;type=text/plain".to_vec();
        std::fs::write(&path, &bytes).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = serve_upload(listener, CREATED);
        let request = Request::post(format!("http://127.0.0.1:{port}/assets"), Vec::new())
            .header("Content-Type", "application/json")
            .header("Authorization", "token secret-token")
            .file(FileBody::Multipart {
                field: "attachment".to_owned(),
                file_name: "x\";filename=\"@/etc/passwd\r\nX-Evil: 1.zip".to_owned(),
                content_type: "application/zip".to_owned(),
                path: path.clone(),
            });
        let (config, staged) = config(&request).unwrap();
        assert!(staged.is_none());
        assert!(!config.contains("application/json"), "{config}");
        let response = futures::executor::block_on(CurlClient::default().upload(request)).unwrap();
        assert_eq!(response.status, 201);
        let (head, body) = server.join().unwrap();
        assert!(head[0].starts_with("POST /assets HTTP/1.1"), "{head:?}");
        let content_type = head
            .iter()
            .find_map(|h| h.strip_prefix("Content-Type: "))
            .unwrap();
        assert!(
            content_type.starts_with("multipart/form-data; boundary="),
            "{content_type}"
        );
        assert!(
            head.iter()
                .any(|h| h == "Authorization: token secret-token")
        );
        let text = String::from_utf8_lossy(&body);
        assert!(
            text.contains(
                "name=\"attachment\"; filename=\"x_;filename=_@/etc/passwd__X-Evil: 1.zip\""
            ),
            "{text}"
        );
        assert!(text.contains("Content-Type: application/zip\r\n"), "{text}");
        assert!(!text.contains("X-Evil: 1.zip\r\n"), "{text}");
        assert!(body.windows(bytes.len()).any(|w| w == bytes));
    }

    #[test]
    fn a_file_body_must_be_a_plain_absolute_path_and_form() {
        let form = |field: &str, content_type: &str, path: &str| {
            Request::post("https://h/a", Vec::new()).file(FileBody::Multipart {
                field: field.to_owned(),
                file_name: "a.zip".to_owned(),
                content_type: content_type.to_owned(),
                path: PathBuf::from(path),
            })
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.zip");
        std::fs::write(&path, b"PK").unwrap();
        let path = path.to_str().unwrap();
        // curl's `-` is standard input; a relative path is never sent.
        let relative = Request::post("https://h/a", Vec::new()).file(FileBody::Raw("-".into()));
        assert!(file_lines(relative.file.as_ref().unwrap(), "https://h/a").is_err());
        // curl would add the file's name to an address that ends with `/`.
        for url in [
            "https://h",
            "https://h/",
            "https://h/a/",
            "https://h/a/?n=1",
            "https://h/a?n=/",
        ] {
            let raw = Request::post(url, Vec::new()).file(FileBody::Raw(path.into()));
            assert!(config(&raw).is_err(), "{url}");
        }
        let raw = Request::post("https://h/a?n=b/c", Vec::new()).file(FileBody::Raw(path.into()));
        assert!(config(&raw).is_ok());
        // Not a regular file, such as a directory or a device.
        let device =
            Request::post("https://h/a", Vec::new()).file(FileBody::Raw("/dev/null".into()));
        assert!(config(&device).is_err());
        // A media type curl's form syntax would refuse is sent as plain bytes.
        for odd in ["zip", "a/", "/b", "a/b/c"] {
            let (odd, _) = config(&form("attachment", odd, path)).unwrap();
            assert!(odd.contains(";type=application/octet-stream\"\n"), "{odd}");
        }
        assert!(config(&form("a=b", "application/zip", path)).is_err());
        assert!(config(&form("", "application/zip", path)).is_err());
        let get = Request::get("https://h/a").file(FileBody::Raw(path.into()));
        assert!(config(&get).is_err());
        // A media type that isn't a plain token is sent as plain bytes.
        let (odd, _) = config(&form("attachment", "text/plain;x=@/etc/passwd", path)).unwrap();
        assert!(odd.contains(";type=application/octet-stream\"\n"), "{odd}");
        assert!(!odd.contains("/etc/passwd"), "{odd}");
        assert!(odd.contains("\ngloboff\n"), "{odd}");
        assert!(odd.contains("\nproto-redir = \"=https\"\n"), "{odd}");
        // A missing file fails before curl runs.
        assert!(config(&form("attachment", "application/zip", "/nonexistent/a.zip")).is_err());
    }

    #[test]
    fn reports_connection_failures() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let error = futures::executor::block_on(
            CurlClient::default().send(Request::get(format!("http://127.0.0.1:{port}/"))),
        )
        .unwrap_err();
        assert_ne!(error, "");
    }

    #[test]
    fn skips_followed_redirects() {
        let response = parse(
            b"HTTP/2 302 \r\nlocation: /diff/x\r\n\r\nHTTP/2 200 \r\ncontent-type: text/plain\r\n\r\ndiff --git",
        )
        .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"diff --git");
        // An unfollowed redirect is the answer.
        assert_eq!(parse(b"HTTP/2 304 \r\n\r\n").unwrap().status, 304);
    }

    #[test]
    fn skips_interim_responses() {
        let response =
            parse(b"HTTP/1.1 100 Continue\r\n\r\nHTTP/2 404 \r\nx-a: 1\r\n\r\n{}").unwrap();
        assert_eq!(response.status, 404);
        assert_eq!(response.header("X-A"), Some("1"));
    }
}
