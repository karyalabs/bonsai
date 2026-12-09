//! The HTTP seam: providers build [`Request`]s and the app sends them, so
//! this crate needs no HTTP stack and tests replay recorded responses.

use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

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
        }
    }

    pub fn patch(url: impl Into<String>, body: impl Into<Vec<u8>>) -> Self {
        Self {
            method: Method::Patch,
            url: url.into(),
            headers: Vec::new(),
            body: body.into(),
            file: None,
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
        }
    }

    pub fn post(url: impl Into<String>, body: impl Into<Vec<u8>>) -> Self {
        Self {
            method: Method::Post,
            url: url.into(),
            headers: Vec::new(),
            body: body.into(),
            file: None,
        }
    }

    #[must_use]
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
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
    use super::{FileBody, Request, multipart_file};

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
