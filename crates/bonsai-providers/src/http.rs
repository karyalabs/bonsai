//! The HTTP seam: providers build [`Request`]s and the app sends them, so
//! this crate needs no HTTP stack and tests replay recorded responses.

use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What a client fails a request with, and nothing else, when it gave up
/// on an answer longer than the request wanted ([`Request::at_most`]). A
/// client's errors are otherwise words for a person to read; this one is
/// told from them by being exactly this ([`crate::Error::is_too_large`]).
pub const TOO_LARGE: &str = "The response is too large.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// A body read from a file on disk instead of `body`, such as a release
    /// asset, so a client that can stream it never holds it in memory.
    /// Send it with [`HttpClient::upload`].
    pub file: Option<FileBody>,
    /// The most bytes of the answer's body that are wanted, such as an
    /// image's: a client that can gives up on a longer one as it reads it,
    /// instead of holding it all.
    pub max_response: Option<u64>,
}

/// A request body that is a file on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileBody {
    /// The file's bytes are the whole body; the request's `Content-Type`
    /// header says what they are.
    Raw(PathBuf),
    /// A `multipart/form-data` body with one file field. The client sets
    /// the `Content-Type` header, which names the boundary.
    Multipart {
        field: String,
        /// The name the file is sent under.
        file_name: String,
        content_type: String,
        path: PathBuf,
    },
}

impl FileBody {
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::Raw(path) | Self::Multipart { path, .. } => path,
        }
    }
}

impl Request {
    #[must_use]
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: Method::Get,
            url: url.into(),
            headers: Vec::new(),
            body: Vec::new(),
            file: None,
            max_response: None,
        }
    }

    #[must_use]
    pub fn put(url: impl Into<String>, body: impl Into<Vec<u8>>) -> Self {
        Self {
            method: Method::Put,
            url: url.into(),
            headers: Vec::new(),
            body: body.into(),
            file: None,
            max_response: None,
        }
    }

    pub fn patch(url: impl Into<String>, body: impl Into<Vec<u8>>) -> Self {
        Self {
            method: Method::Patch,
            url: url.into(),
            headers: Vec::new(),
            body: body.into(),
            file: None,
            max_response: None,
        }
    }

    #[must_use]
    pub fn delete(url: impl Into<String>) -> Self {
        Self {
            method: Method::Delete,
            url: url.into(),
            headers: Vec::new(),
            body: Vec::new(),
            file: None,
            max_response: None,
        }
    }

    /// A DELETE that carries a body, such as the reviewers it takes off.
    #[must_use]
    pub fn delete_with(url: impl Into<String>, body: impl Into<Vec<u8>>) -> Self {
        Self {
            body: body.into(),
            ..Self::delete(url)
        }
    }

    pub fn post(url: impl Into<String>, body: impl Into<Vec<u8>>) -> Self {
        Self {
            method: Method::Post,
            url: url.into(),
            headers: Vec::new(),
            body: body.into(),
            file: None,
            max_response: None,
        }
    }

    #[must_use]
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Gives up on an answer whose body is longer than `bytes`: the
    /// client then fails the request with [`TOO_LARGE`].
    #[must_use]
    pub fn at_most(mut self, bytes: u64) -> Self {
        self.max_response = Some(bytes);
        self
    }

    /// The body is `file`, read from disk as it is sent.
    #[must_use]
    pub fn file(mut self, file: FileBody) -> Self {
        self.body.clear();
        self.file = Some(file);
        self
    }

    /// The request with a file body read into `body`, for clients that
    /// hold bodies in memory. A multipart body gets its `Content-Type`.
    ///
    /// # Errors
    /// When the file can't be read.
    pub fn read_file(mut self) -> Result<Self, String> {
        let Some(file) = self.file.take() else {
            return Ok(self);
        };
        let bytes = std::fs::read(file.path()).map_err(|e| e.to_string())?;
        match file {
            FileBody::Raw(_) => self.body = bytes,
            FileBody::Multipart {
                field,
                file_name,
                content_type,
                ..
            } => {
                let (header, body) = multipart_file(&field, &file_name, &content_type, &bytes);
                self.headers
                    .retain(|(name, _)| !name.eq_ignore_ascii_case("Content-Type"));
                self.headers.push(("Content-Type".to_owned(), header));
                self.body = body;
            }
        }
        Ok(self)
    }

    /// The value of a header, by case-insensitive name.
    #[must_use]
    pub fn header_value(&self, name: &str) -> Option<&str> {
        find(&self.headers, name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        find(&self.headers, name)
    }

    #[must_use]
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

fn find<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Sends requests. The error is a transport failure (no response at all).
pub trait HttpClient: Send + Sync {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>>;

    /// Sends a request and writes a successful response's body to `dest`,
    /// for large files such as CI artifacts. The returned response's body
    /// is empty on success, and the server's error otherwise, with nothing
    /// left at `dest`. A client that can stream should, rather than hold the
    /// body in memory as this one does.
    fn download<'a>(
        &'a self,
        request: Request,
        dest: &'a std::path::Path,
    ) -> BoxFuture<'a, Result<Response, String>> {
        Box::pin(async move {
            let mut response = self.send(request).await?;
            if response.is_success() {
                std::fs::write(dest, &response.body).map_err(|e| e.to_string())?;
                response.body.clear();
            }
            Ok(response)
        })
    }

    /// Sends a request whose body may be a [`FileBody`]. A client that can
    /// stream the file from disk should, rather than read it into memory as
    /// this one does.
    fn upload(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        match request.read_file() {
            Ok(request) => self.send(request),
            Err(error) => Box::pin(async move { Err(error) }),
        }
    }
}

impl<T: HttpClient + ?Sized> HttpClient for std::sync::Arc<T> {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        (**self).send(request)
    }

    fn download<'a>(
        &'a self,
        request: Request,
        dest: &'a std::path::Path,
    ) -> BoxFuture<'a, Result<Response, String>> {
        (**self).download(request, dest)
    }

    fn upload(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        (**self).upload(request)
    }
}

/// When an answer that limits requests says to ask again, in seconds
/// since the epoch, read at `now`. Its `Retry-After` says how long this
/// limit lasts, in seconds or as a date, and comes first: a limit on
/// bursts ends long before the hour's quota in `reset` is whole again.
/// `reset` is the header that gives that time, in seconds since the
/// epoch, on hosts that send one.
pub(crate) fn retry_at(response: &Response, reset: Option<&str>, now: u64) -> Option<u64> {
    let after = response.header("retry-after").map(str::trim);
    after
        .and_then(|after| {
            after
                .parse::<u64>()
                .ok()
                .map(|seconds| now.saturating_add(seconds))
                .or_else(|| {
                    crate::conditional::http_date(after).and_then(|at| u64::try_from(at).ok())
                })
        })
        .or_else(|| {
            response
                .header(reset?)
                .and_then(|at| at.trim().parse().ok())
        })
}

/// The URL a `Link` header gives for `rel` (`next`, `last`…).
pub(crate) fn link_rel(link: &str, rel: &str) -> Option<String> {
    let wanted = format!("rel=\"{rel}\"");
    link.split(',').find_map(|part| {
        let (url, params) = part.split_once(';')?;
        params.split(';').any(|p| p.trim() == wanted).then(|| {
            url.trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_owned()
        })
    })
}

/// The pages of one list read so far: where each was asked for, and
/// what each answered. A server that names a page already read as the
/// next, or that answers a page with what an earlier one held (one that
/// takes no notice of which page is asked for), isn't followed round and
/// round.
#[derive(Default)]
pub(crate) struct PagesRead {
    urls: std::collections::HashSet<String>,
    bodies: std::collections::HashSet<u64>,
}

impl PagesRead {
    /// Whether `url` hasn't been asked for yet: it has, from now on.
    pub(crate) fn asks(&mut self, url: &str) -> bool {
        self.urls.insert(url.to_owned())
    }

    /// Whether no page has answered `body` yet: one has, from now on.
    pub(crate) fn answers(&mut self, body: &[u8]) -> bool {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        body.hash(&mut hasher);
        self.bodies.insert(hasher.finish())
    }
}

/// A page after a list's first wasn't read, for `error`: why, to say
/// beside the pages that were, when asking later may answer (the
/// network's trouble, the host's, a rate limit). The pages read are
/// still the list's first ones. A sign-in that's refused, and anything
/// that is the host's answer, fails the whole read as it did; so does
/// any error before a first page is in (`read` false).
pub(crate) fn later_page_unread(error: crate::Error, read: bool) -> crate::Result<String> {
    if keeps_pages(&error, read) {
        Ok(error.to_string())
    } else {
        Err(error)
    }
}

/// Whether the pages of a list read before `error` are kept: see
/// [`later_page_unread`].
pub(crate) fn keeps_pages(error: &crate::Error, read: bool) -> bool {
    read && error.is_no_answer() && !matches!(error, crate::Error::Unauthorized(_))
}

/// A list's page `page`, on the address its first page was asked for at:
/// where a next page is asked for when the server's own link to it names
/// another address than the one signed in to, where the token doesn't
/// go.
pub(crate) fn numbered_page(first: &str, page: usize) -> String {
    format!("{first}&page={page}")
}

/// The `page` a list URL asks for.
fn page_number(url: &str) -> Option<usize> {
    let (_, query) = url.split_once('?')?;
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("page="))
        .and_then(|n| n.parse().ok())
}

/// `url` asking for `page` instead.
fn with_page(url: &str, page: usize) -> String {
    let Some((path, query)) = url.split_once('?') else {
        return format!("{url}?page={page}");
    };
    let query: Vec<String> = query
        .split('&')
        .map(|pair| {
            if pair.starts_with("page=") {
                format!("page={page}")
            } else {
                pair.to_owned()
            }
        })
        .collect();
    format!("{path}?{}", query.join("&"))
}

/// Up to `max` pages of an oldest-first list from `first`, following `Link`
/// headers only while they stay under `prefix` (so the token never goes to
/// another host). When the list runs past `max` pages and its
/// `rel="last"` link numbers them, the first page is kept and the others
/// are the newest, so a long thread never loses its latest.
pub(crate) async fn newest_pages<F, Fut, E>(
    first: String,
    prefix: &str,
    max: usize,
    get: F,
) -> Result<Vec<Response>, E>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Response, E>>,
{
    Ok(newest_pages_and_more(first, prefix, max, get).await?.0)
}

/// [`newest_pages`], and whether the list holds more than the pages
/// read: it runs past `max` of them.
pub(crate) async fn newest_pages_and_more<F, Fut, E>(
    first: String,
    prefix: &str,
    max: usize,
    mut get: F,
) -> Result<(Vec<Response>, bool), E>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Response, E>>,
{
    let on_host = |url: &String| url.starts_with(prefix);
    let response = get(first).await?;
    let link = response.header("link").map(str::to_owned);
    let mut pages = vec![response];
    let last = link
        .as_deref()
        .and_then(|l| link_rel(l, "last"))
        .filter(on_host);
    if let Some(last) = last
        && let Some(count) = page_number(&last)
        && count > max
    {
        for page in (count + 2 - max.max(2))..=count {
            pages.push(get(with_page(&last, page)).await?);
        }
        return Ok((pages, true));
    }
    let mut next = link
        .as_deref()
        .and_then(|l| link_rel(l, "next"))
        .filter(on_host);
    while let Some(url) = next.take() {
        if pages.len() >= max {
            return Ok((pages, true));
        }
        let response = get(url).await?;
        next = response
            .header("link")
            .and_then(|l| link_rel(l, "next"))
            .filter(on_host);
        pages.push(response);
    }
    Ok((pages, false))
}

/// Percent-encodes a URL query value or path segment.
#[must_use]
pub fn percent_encode(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// An `application/x-www-form-urlencoded` body.
#[must_use]
pub fn form_encode(fields: &[(&str, &str)]) -> String {
    fields
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// A `multipart/form-data` body with one file field: the `Content-Type`
/// header (naming the boundary) and the body. The boundary is checked not
/// to appear in the file.
#[must_use]
pub fn multipart_file(
    field: &str,
    file_name: &str,
    content_type: &str,
    bytes: &[u8],
) -> (String, Vec<u8>) {
    // A file can't hold every one of these as distinct 21-byte runs
    // without being far larger than any upload.
    let boundary = (0..u32::MAX)
        .map(|n| format!("BonsaiFormBoundary{n}"))
        .find(|b| !bytes.windows(b.len()).any(|w| w == b.as_bytes()))
        .unwrap_or_default();
    let file_name = form_file_name(file_name);
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{file_name}\"\r\nContent-Type: {content_type}\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// A file name that is safe in a multipart part's quoted `filename`:
/// quotes and line breaks can't appear in a quoted header value, and a
/// backslash would escape the closing quote.
#[must_use]
pub fn form_file_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if matches!(c, '"' | '\\') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{FileBody, Request, Response, multipart_file, retry_at};

    #[test]
    fn a_limited_answer_says_when_to_ask_again() {
        let answer = |headers: &[(&str, &str)]| Response {
            status: 429,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            body: Vec::new(),
        };
        let reset = Some("ratelimit-reset");
        // Seconds from now.
        assert_eq!(
            retry_at(&answer(&[("Retry-After", "30")]), reset, 1_000),
            Some(1_030)
        );
        // A date.
        assert_eq!(
            retry_at(
                &answer(&[("retry-after", "Sun, 06 Nov 1994 08:49:37 GMT")]),
                reset,
                1_000
            ),
            Some(784_111_777)
        );
        // It comes before the quota's reset, which is later.
        assert_eq!(
            retry_at(
                &answer(&[("RateLimit-Reset", "4600"), ("Retry-After", "60")]),
                reset,
                1_000
            ),
            Some(1_060)
        );
        // The reset alone, where the host sends one.
        let quota = answer(&[("RateLimit-Reset", "4600")]);
        assert_eq!(retry_at(&quota, reset, 1_000), Some(4_600));
        assert_eq!(retry_at(&quota, None, 1_000), None);
        // Neither, or one that can't be read.
        assert_eq!(retry_at(&answer(&[]), reset, 1_000), None);
        assert_eq!(
            retry_at(&answer(&[("Retry-After", "soon")]), None, 1_000),
            None
        );
    }

    #[test]
    fn reads_a_file_body_into_memory_for_clients_that_cannot_stream() {
        let path = std::env::temp_dir().join(format!("bonsai-read-file-{}", std::process::id()));
        std::fs::write(&path, b"PK\0\x01").unwrap();
        let raw = Request::post("https://h/a", Vec::new())
            .header("Content-Type", "application/zip")
            .file(FileBody::Raw(path.clone()))
            .read_file()
            .unwrap();
        assert_eq!(raw.body, b"PK\0\x01");
        assert_eq!(raw.file, None);
        let form = Request::post("https://h/a", Vec::new())
            .header("Content-Type", "application/json")
            .file(FileBody::Multipart {
                field: "attachment".to_owned(),
                file_name: "a.zip".to_owned(),
                content_type: "application/zip".to_owned(),
                path: path.clone(),
            })
            .read_file()
            .unwrap();
        assert_eq!(
            form.body,
            multipart_file("attachment", "a.zip", "application/zip", b"PK\0\x01").1
        );
        // Its own Content-Type, naming the boundary, replaces any other.
        assert_eq!(
            form.headers,
            [(
                "Content-Type".to_owned(),
                "multipart/form-data; boundary=BonsaiFormBoundary0".to_owned()
            )]
        );
        std::fs::remove_file(&path).unwrap();
        let gone = Request::post("https://h/a", Vec::new()).file(FileBody::Raw(path));
        assert!(gone.read_file().is_err());
    }

    #[test]
    fn reads_a_long_lists_first_and_newest_pages() {
        use super::{Response, newest_pages};
        let page = |n: usize, last: Option<usize>| {
            let mut headers = Vec::new();
            if let Some(last) = last {
                headers.push((
                    "Link".to_owned(),
                    format!(
                        "<https://api.test/x?per_page=2&page={}>; rel=\"next\", <https://api.test/x?per_page=2&page={last}>; rel=\"last\"",
                        n + 1
                    ),
                ));
            }
            Response {
                status: 200,
                headers,
                body: n.to_string().into_bytes(),
            }
        };
        let read = |last: usize| {
            let mut asked = Vec::new();
            let pages = futures::executor::block_on(newest_pages(
                "https://api.test/x?per_page=2".to_owned(),
                "https://api.test/",
                4,
                |url: String| {
                    asked.push(url.clone());
                    let n = url
                        .rsplit_once("page=")
                        .and_then(|(_, n)| n.parse().ok())
                        .filter(|_| url.contains("&page="))
                        .unwrap_or(1);
                    let more = (n < last).then_some(last);
                    std::future::ready(Ok::<_, ()>(page(n, more)))
                },
            ))
            .unwrap();
            let bodies: Vec<String> = pages
                .iter()
                .map(|p| String::from_utf8(p.body.clone()).unwrap())
                .collect();
            (bodies, asked)
        };
        assert_eq!(read(3).0, ["1", "2", "3"]);
        assert_eq!(read(4).0, ["1", "2", "3", "4"]);
        let (bodies, asked) = read(9);
        assert_eq!(bodies, ["1", "7", "8", "9"]);
        assert_eq!(asked[1], "https://api.test/x?per_page=2&page=7");
    }

    #[test]
    fn builds_a_multipart_file_body() {
        let (content_type, body) =
            multipart_file("attachment", "a\"b\\.zip", "application/zip", b"PK\0\x01");
        assert_eq!(
            content_type,
            "multipart/form-data; boundary=BonsaiFormBoundary0"
        );
        let mut expected = b"--BonsaiFormBoundary0\r\nContent-Disposition: form-data; name=\"attachment\"; filename=\"a_b_.zip\"\r\nContent-Type: application/zip\r\n\r\nPK\0\x01".to_vec();
        expected.extend_from_slice(b"\r\n--BonsaiFormBoundary0--\r\n");
        assert_eq!(body, expected);
        // A file holding the first boundary gets another.
        let (content_type, _) = multipart_file("f", "x", "text/plain", b"BonsaiFormBoundary0");
        assert!(content_type.ends_with("BonsaiFormBoundary1"));
    }
}
