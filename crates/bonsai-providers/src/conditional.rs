//! Conditional requests: a client that remembers the `ETag` and
//! `Last-Modified` of each answer to a plain GET and asks again with
//! `If-None-Match` and `If-Modified-Since`, so an unchanged answer comes
//! back as a bodiless 304 and the body kept here stands in for it. GitHub
//! doesn't count an authorized 304 against the rate limit; GitLab, Gitea,
//! Bitbucket and Azure DevOps answer one where they send validators.
//!
//! Every GET still goes to the host, so nothing shown is staler than
//! without it. Identical GETs sent at the same time go out once and share
//! the answer, unless something was written through this client since the
//! first was sent: a read after a write is never answered from before it.
//!
//! An `ETag` is asked about alone. A `Last-Modified` is asked about only
//! where there is no `ETag` and the answer's `Date` is a second or more
//! after it: it counts in seconds, so an answer made in the second it
//! names could change again within it and still look unmodified.
//!
//! Kept in memory only, and keyed by the URL and every header sent, which
//! hold the account's credential: one account never gets another's
//! answer. The bodies kept are bounded by bytes, least recently used out
//! first. A request with a body, or its own conditions, isn't kept; nor
//! is one that says `Cache-Control: no-store`, as one for a file's blob
//! does, which would only take the room of what is asked about again.
//!
//! Answers are kept in two lots, each with its own bound: those to
//! requests that say the most they'll read ([`Request::at_most`]: the
//! images a comment shows) and all the others. A few megabytes of
//! screenshots would otherwise push out thousands of lists, which would
//! each be read whole again.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

use futures::channel::oneshot;
use sha2::{Digest as _, Sha256};

use crate::http::{BoxFuture, HttpClient, Method, Request, Response};

/// How many bytes of answers [`ConditionalClient::new`] keeps, the
/// images apart.
pub const DEFAULT_CAPACITY: usize = 32 * 1024 * 1024;

/// How many bytes of images [`ConditionalClient::new`] keeps: the answers
/// to requests that say the most they'll read.
pub const DEFAULT_IMAGE_CAPACITY: usize = 16 * 1024 * 1024;

/// Which lot an answer is kept in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lot {
    Answers,
    Images,
}

impl Lot {
    /// The lot for `request`'s answer.
    fn of(request: &Request) -> Self {
        if request.max_response.is_some() {
            Self::Images
        } else {
            Self::Answers
        }
    }

    /// The largest answer this lot keeps, when it holds `capacity` bytes:
    /// a quarter of the room for answers, so one doesn't push out most of
    /// the others; half of it for images, so an 8 MB screenshot is still
    /// asked about conditionally in the 16 MB lot.
    fn largest(self, capacity: usize) -> usize {
        match self {
            Self::Answers => capacity / 4,
            Self::Images => capacity / 2,
        }
    }
}

/// What an answer is kept under: a hash of the URL and the headers sent,
/// so no credential is kept.
type Key = [u8; 32];

/// The headers that make a request conditional, or that ask not to be
/// answered from a cache.
const OWN_CONDITIONS: [&str; 6] = [
    "if-none-match",
    "if-modified-since",
    "if-match",
    "if-unmodified-since",
    "range",
    "cache-control",
];

struct Entry {
    response: Arc<Response>,
    size: usize,
    used: u64,
    lot: Lot,
}

/// One lot's entries by when they were last used, oldest first, and
/// their bytes together.
#[derive(Default)]
struct Kept {
    order: BTreeMap<u64, Key>,
    bytes: usize,
}

type Waiters = Vec<oneshot::Sender<Result<Response, String>>>;

/// What a cacheable GET does about one like it already on its way.
enum Turn {
    /// Sends it, for those who ask meanwhile too.
    Lead,
    /// Waits for the one on its way.
    Wait(oneshot::Receiver<Result<Response, String>>),
    /// Sends its own: the one on its way left before a write.
    Alone,
}

#[derive(Default)]
struct State {
    entries: HashMap<Key, Entry>,
    answers: Kept,
    images: Kept,
    clock: u64,
    /// GETs on their way, with the count of `writes` when each left and
    /// whoever is waiting for the same answer.
    in_flight: HashMap<Key, (u64, Waiters)>,
    /// Counts requests that may change what the host answers (anything
    /// but a GET), when each is sent and again when it ends.
    writes: u64,
}

impl State {
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn kept(&mut self, lot: Lot) -> &mut Kept {
        match lot {
            Lot::Answers => &mut self.answers,
            Lot::Images => &mut self.images,
        }
    }

    fn get(&mut self, key: &Key) -> Option<Arc<Response>> {
        let used = self.tick();
        let entry = self.entries.get_mut(key)?;
        let (was, lot) = (entry.used, entry.lot);
        entry.used = used;
        let response = entry.response.clone();
        let kept = self.kept(lot);
        kept.order.remove(&was);
        kept.order.insert(used, *key);
        Some(response)
    }

    fn remove(&mut self, key: &Key) {
        if let Some(entry) = self.entries.remove(key) {
            let kept = self.kept(entry.lot);
            kept.order.remove(&entry.used);
            kept.bytes -= entry.size;
        }
    }

    /// Keeps `response` in `lot`, which holds up to `capacity` bytes:
    /// only that lot's oldest make room for it.
    fn insert(&mut self, key: Key, response: Response, lot: Lot, capacity: usize) {
        self.remove(&key);
        let size = response.body.len()
            + response
                .headers
                .iter()
                .map(|(n, v)| n.len() + v.len())
                .sum::<usize>()
            + 64;
        // One answer may not push out most of the others.
        if size > lot.largest(capacity) {
            return;
        }
        while self.kept(lot).bytes + size > capacity {
            let Some((_, oldest)) = self.kept(lot).order.pop_first() else {
                break;
            };
            if let Some(entry) = self.entries.remove(&oldest) {
                self.kept(lot).bytes -= entry.size;
            }
        }
        let used = self.tick();
        let kept = self.kept(lot);
        kept.order.insert(used, key);
        kept.bytes += size;
        self.entries.insert(
            key,
            Entry {
                response: Arc::new(response),
                size,
                used,
                lot,
            },
        );
    }
}

/// An [`HttpClient`] that sends GETs conditionally (see the module).
pub struct ConditionalClient<C> {
    inner: C,
    capacity: usize,
    image_capacity: usize,
    state: Mutex<State>,
}

impl<C: HttpClient> ConditionalClient<C> {
    /// Keeps up to [`DEFAULT_CAPACITY`] bytes of answers, and
    /// [`DEFAULT_IMAGE_CAPACITY`] of images.
    pub fn new(inner: C) -> Self {
        Self::with_capacities(inner, DEFAULT_CAPACITY, DEFAULT_IMAGE_CAPACITY)
    }

    /// Keeps up to `capacity` bytes of answers, and as many of images.
    pub fn with_capacity(inner: C, capacity: usize) -> Self {
        Self::with_capacities(inner, capacity, capacity)
    }

    /// Keeps up to `capacity` bytes of answers and, apart from them,
    /// `image_capacity` bytes of images.
    pub fn with_capacities(inner: C, capacity: usize, image_capacity: usize) -> Self {
        Self {
            inner,
            capacity,
            image_capacity,
            state: Mutex::new(State::default()),
        }
    }

    /// How many bytes of answers are kept now, the images apart.
    #[must_use]
    pub fn kept_bytes(&self) -> usize {
        self.lock().answers.bytes
    }

    /// How many bytes of images are kept now.
    #[must_use]
    pub fn kept_image_bytes(&self) -> usize {
        self.lock().images.bytes
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Sends `request` as the one in flight for `key`: conditionally when
    /// an answer is kept, keeping or dropping what comes back.
    async fn lead(&self, key: Key, mut request: Request) -> Result<Response, String> {
        let lot = Lot::of(&request);
        let capacity = match lot {
            Lot::Answers => self.capacity,
            Lot::Images => self.image_capacity,
        };
        let kept = self.lock().get(&key);
        if let Some(kept) = &kept {
            // One validator: a host that looked at the date though the
            // ETag differs would answer 304 for a changed body.
            if let Some(etag) = kept.header("etag") {
                request = request.header("If-None-Match", etag);
            } else if let Some(modified) = kept.header("last-modified") {
                request = request.header("If-Modified-Since", modified);
            }
        }
        let response = self.inner.send(request).await?;
        if response.status == 304
            && let Some(kept) = kept
        {
            return Ok(revalidated(&kept, response));
        }
        let mut state = self.lock();
        if keepable(&response) {
            state.insert(key, response.clone(), lot, capacity);
        } else {
            // Whatever was kept no longer stands.
            state.remove(&key);
        }
        Ok(response)
    }
}

/// The kept answer, with the headers a 304 sent in place of its own
/// (rate limits, a poll interval), as the host would have sent it.
fn revalidated(kept: &Response, not_modified: Response) -> Response {
    let mut response = kept.clone();
    for (name, value) in not_modified.headers {
        if name.eq_ignore_ascii_case("content-length") {
            continue;
        }
        response
            .headers
            .retain(|(kept, _)| !kept.eq_ignore_ascii_case(&name));
        response.headers.push((name, value));
    }
    response
}

/// Whether `request` is a plain GET whose answer can be kept.
fn cacheable(request: &Request) -> bool {
    request.method == Method::Get
        && request.body.is_empty()
        && request.file.is_none()
        && !request
            .headers
            .iter()
            .any(|(name, _)| OWN_CONDITIONS.iter().any(|c| name.eq_ignore_ascii_case(c)))
}

/// Whether `response` can be asked about again: a whole answer with a
/// validator, that the host doesn't forbid keeping.
fn keepable(response: &Response) -> bool {
    response.status == 200
        && (response.header("etag").is_some() || dated_before_sent(response))
        && !response
            .header("cache-control")
            .is_some_and(|c| c.to_ascii_lowercase().contains("no-store"))
}

/// Whether `response`'s `Last-Modified` is a second or more before its
/// `Date`, so a change after this answer has a later one (RFC 9110,
/// 8.8.2.2).
fn dated_before_sent(response: &Response) -> bool {
    let seconds = |name| response.header(name).and_then(http_date);
    match (seconds("last-modified"), seconds("date")) {
        (Some(modified), Some(sent)) => modified < sent,
        _ => false,
    }
}

/// The seconds since 1970 of an HTTP date, `Sun, 06 Nov 1994 08:49:37 GMT`.
pub(crate) fn http_date(text: &str) -> Option<i64> {
    let mut parts = text.split_once(',')?.1.split_whitespace();
    let day: i64 = parts.next()?.parse().ok()?;
    let month = parts.next()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| m.eq_ignore_ascii_case(month))?;
    let month = i64::try_from(month).ok()? + 1;
    let year: i64 = parts.next()?.parse().ok()?;
    let mut clock = parts.next()?.split(':');
    let mut field = || clock.next()?.parse::<i64>().ok();
    let (hour, minute, second) = (field()?, field()?, field()?);
    if parts.next() != Some("GMT")
        || clock.next().is_some()
        || !(1..=31).contains(&day)
        || !(1970..=9999).contains(&year)
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        // 60 for a leap second.
        || !(0..=60).contains(&second)
    {
        return None;
    }
    // Days since 1970 of a date in the Gregorian calendar.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    Some(((days * 24 + hour) * 60 + minute) * 60 + second)
}

/// The key for `request`: its URL and every header, in order of name.
fn key(request: &Request) -> Key {
    let mut headers: Vec<(String, &str)> = request
        .headers
        .iter()
        .map(|(n, v)| (n.to_ascii_lowercase(), v.as_str()))
        .collect();
    headers.sort();
    let mut hasher = Sha256::new();
    hasher.update(request.url.as_bytes());
    hasher.update([0]);
    for (name, value) in headers {
        hasher.update(name.as_bytes());
        hasher.update(b":");
        hasher.update(value.as_bytes());
        hasher.update([0]);
    }
    if let Some(most) = request.max_response {
        hasher.update(most.to_le_bytes());
    }
    hasher.finalize().into()
}

/// Takes `key` out of flight when the leader's request ends, however it
/// ends: those waiting get its answer, or ask themselves if it stopped.
struct Flight<'a, C> {
    client: &'a ConditionalClient<C>,
    key: Key,
}

impl<C> Flight<'_, C> {
    fn land(self, result: &Result<Response, String>) {
        let waiters = self
            .client
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .in_flight
            .remove(&self.key)
            .map_or_default(|(_, waiters)| waiters);
        std::mem::forget(self);
        for waiter in waiters {
            let _ = waiter.send(result.clone());
        }
    }
}

impl<C> Drop for Flight<'_, C> {
    fn drop(&mut self) {
        // Dropping the senders has each waiter send its own.
        self.client
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .in_flight
            .remove(&self.key);
    }
}

/// A request that may change what the host answers, counted when it is
/// sent and when it ends, however it ends: a GET sent after either never
/// shares the answer to one sent before.
struct Write<'a, C>(&'a ConditionalClient<C>);

impl<'a, C> Write<'a, C> {
    fn begin(client: &'a ConditionalClient<C>) -> Self {
        let write = Self(client);
        write.count();
        write
    }

    fn count(&self) {
        self.0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .writes += 1;
    }
}

impl<C> Drop for Write<'_, C> {
    fn drop(&mut self) {
        self.count();
    }
}

impl<C: HttpClient> ConditionalClient<C> {
    /// Sends a request that isn't kept, counting it when it may write.
    fn pass<'a>(
        &'a self,
        writes: bool,
        send: impl FnOnce() -> BoxFuture<'a, Result<Response, String>>,
    ) -> BoxFuture<'a, Result<Response, String>> {
        if !writes {
            return send();
        }
        let write = Write::begin(self);
        let answer = send();
        Box::pin(async move {
            let result = answer.await;
            drop(write);
            result
        })
    }
}

impl<C: HttpClient> HttpClient for ConditionalClient<C> {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        if !cacheable(&request) {
            let writes = request.method != Method::Get;
            return self.pass(writes, || self.inner.send(request));
        }
        let key = key(&request);
        Box::pin(async move {
            loop {
                let turn = {
                    let mut state = self.lock();
                    let writes = state.writes;
                    match state.in_flight.get_mut(&key) {
                        Some((since, waiters)) if *since == writes => {
                            let (tx, rx) = oneshot::channel();
                            waiters.push(tx);
                            Turn::Wait(rx)
                        }
                        // Sent before something was written: its answer
                        // may be from before the write.
                        Some(_) => Turn::Alone,
                        None => {
                            state.in_flight.insert(key, (writes, Vec::new()));
                            Turn::Lead
                        }
                    }
                };
                match turn {
                    Turn::Wait(rx) => {
                        if let Ok(result) = rx.await {
                            return result;
                        }
                        // The one sending it stopped: try again.
                    }
                    Turn::Alone => return self.lead(key, request).await,
                    Turn::Lead => break,
                }
            }
            let flight = Flight { client: self, key };
            let result = self.lead(key, request).await;
            flight.land(&result);
            result
        })
    }

    fn download<'a>(
        &'a self,
        request: Request,
        dest: &'a std::path::Path,
    ) -> BoxFuture<'a, Result<Response, String>> {
        self.inner.download(request, dest)
    }

    fn upload(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        self.pass(true, || self.inner.upload(request))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use futures::{FutureExt as _, executor::block_on};

    use super::ConditionalClient;
    use crate::http::{BoxFuture, HttpClient, Request, Response};

    /// A host with one body per URL, an `ETag` for each, that answers 304
    /// when asked with the current one, and counts what it was sent.
    #[derive(Default)]
    struct Host {
        bodies: Mutex<Vec<(String, String)>>,
        seen: Mutex<Vec<Request>>,
        /// Answers carry `Last-Modified` instead of an `ETag`.
        dated: bool,
        /// The `Date` of dated answers, when not well after they changed.
        sent_at: Option<&'static str>,
        /// Answers wait a turn, so others can be sent meanwhile.
        slow: bool,
    }

    impl Host {
        fn set(&self, url: &str, body: &str) {
            let mut bodies = self.bodies.lock().unwrap();
            bodies.retain(|(u, _)| u != url);
            bodies.push((url.to_owned(), body.to_owned()));
        }

        fn seen(&self) -> Vec<Request> {
            std::mem::take(&mut *self.seen.lock().unwrap())
        }
    }

    impl HttpClient for Host {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            self.seen.lock().unwrap().push(request.clone());
            let body = self
                .bodies
                .lock()
                .unwrap()
                .iter()
                .find(|(u, _)| request.url.starts_with(u.as_str()))
                .map_or_else(String::new, |(_, b)| b.clone());
            let validator = if self.dated {
                let second = body.bytes().map(u32::from).sum::<u32>() % 60;
                format!("Sun, 06 Nov 1994 08:49:{second:02} GMT")
            } else {
                format!("\"{}-{}\"", body.len(), &body[..body.len().min(3)])
            };
            let (name, asked) = if self.dated {
                ("Last-Modified", request.header_value("If-Modified-Since"))
            } else {
                ("ETag", request.header_value("If-None-Match"))
            };
            let mut headers = vec![
                (name.to_owned(), validator.clone()),
                ("X-RateLimit-Remaining".to_owned(), "41".to_owned()),
            ];
            if self.dated {
                let sent_at = self.sent_at.unwrap_or("Sun, 06 Nov 1994 08:50:00 GMT");
                headers.push(("Date".to_owned(), sent_at.to_owned()));
            }
            if request.url.contains("page=1") {
                headers.push((
                    "Link".to_owned(),
                    "<https://h/list?page=2>; rel=\"next\"".to_owned(),
                ));
            }
            let response = if asked == Some(validator.as_str()) {
                headers.retain(|(n, _)| n != "Link");
                headers[1].1 = "40".to_owned();
                Response {
                    status: 304,
                    headers,
                    body: Vec::new(),
                }
            } else {
                Response {
                    status: 200,
                    headers,
                    body: body.into_bytes(),
                }
            };
            let slow = self.slow;
            Box::pin(async move {
                if slow {
                    let mut waited = false;
                    futures::future::poll_fn(|cx| {
                        if waited {
                            std::task::Poll::Ready(())
                        } else {
                            waited = true;
                            cx.waker().wake_by_ref();
                            std::task::Poll::Pending
                        }
                    })
                    .await;
                }
                Ok(response)
            })
        }
    }

    fn get(url: &str, token: &str) -> Request {
        Request::get(url).header("Authorization", format!("Bearer {token}"))
    }

    #[test]
    fn reuses_the_kept_body_on_304() {
        for dated in [false, true] {
            let host = Arc::new(Host {
                dated,
                ..Host::default()
            });
            host.set("https://h/pulls/1", "one");
            let client = ConditionalClient::new(host.clone());
            let first = block_on(client.send(get("https://h/pulls/1", "a"))).unwrap();
            assert_eq!((first.status, first.body.as_slice()), (200, &b"one"[..]));
            let again = block_on(client.send(get("https://h/pulls/1", "a"))).unwrap();
            // As the host first sent it, with the 304's newer headers.
            assert_eq!((again.status, again.body.as_slice()), (200, &b"one"[..]));
            assert_eq!(again.header("x-ratelimit-remaining"), Some("40"));
            let seen = host.seen();
            assert_eq!(seen.len(), 2);
            assert_eq!(seen[0].header_value("If-None-Match"), None);
            let asked = if dated {
                seen[1].header_value("If-Modified-Since")
            } else {
                seen[1].header_value("If-None-Match")
            };
            let validator = if dated {
                "Sun, 06 Nov 1994 08:49:22 GMT"
            } else {
                "\"3-one\""
            };
            assert_eq!(asked, Some(validator));
            // A change comes back whole, and is kept in its place.
            host.set("https://h/pulls/1", "two");
            let changed = block_on(client.send(get("https://h/pulls/1", "a"))).unwrap();
            assert_eq!(changed.body, b"two");
            let after = block_on(client.send(get("https://h/pulls/1", "a"))).unwrap();
            assert_eq!(after.body, b"two");
        }
    }

    #[test]
    fn asks_about_a_date_only_when_the_answer_came_after_it() {
        // Sent in the second it changed, or with no date of its own: it
        // could change again in that second and keep its date.
        for sent_at in ["Sun, 06 Nov 1994 08:49:22 GMT", "soon"] {
            let host = Arc::new(Host {
                dated: true,
                sent_at: Some(sent_at),
                ..Host::default()
            });
            host.set("https://h/pulls/1", "one");
            let client = ConditionalClient::new(host.clone());
            for _ in 0..2 {
                block_on(client.send(get("https://h/pulls/1", "a"))).unwrap();
            }
            assert_eq!(host.seen()[1].header_value("If-Modified-Since"), None);
            assert_eq!(client.kept_bytes(), 0);
        }
        assert_eq!(super::http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(
            super::http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(
            super::http_date("Thu, 29 Feb 2024 23:59:59 GMT"),
            Some(1_709_251_199)
        );
        assert_eq!(super::http_date("Sunday, 06-Nov-94 08:49:37 GMT"), None);
        // Out of range: not a time at all.
        for wrong in [
            "Wed, 31 Dec 1969 23:59:59 GMT",
            "Sat, 01 Jan 10000 00:00:00 GMT",
            "Thu, 01 Jan -5000 00:00:00 GMT",
            "Thu, 01 Jan 1970 24:00:00 GMT",
            "Thu, 01 Jan 1970 -1:00:00 GMT",
            "Thu, 01 Jan 1970 00:60:00 GMT",
            "Thu, 01 Jan 1970 00:00:61 GMT",
            "Thu, 01 Jan 1970 00:00:00:00 GMT",
            "Sun, 06 Nov 99999999999999 08:49:37 GMT",
        ] {
            assert_eq!(super::http_date(wrong), None, "{wrong}");
        }
        assert_eq!(
            super::http_date("Fri, 31 Dec 9999 23:59:59 GMT"),
            Some(253_402_300_799)
        );
    }

    #[test]
    fn asks_about_an_etag_alone() {
        struct Both(Mutex<Vec<Request>>);
        impl HttpClient for Both {
            fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
                self.0.lock().unwrap().push(request);
                Box::pin(async {
                    Ok(Response {
                        status: 200,
                        headers: vec![
                            ("ETag".to_owned(), "W/\"1\"".to_owned()),
                            (
                                "Last-Modified".to_owned(),
                                "Sun, 06 Nov 1994 08:49:37 GMT".to_owned(),
                            ),
                        ],
                        body: b"x".to_vec(),
                    })
                })
            }
        }
        let client = ConditionalClient::new(Both(Mutex::new(Vec::new())));
        for _ in 0..2 {
            block_on(client.send(get("https://h/x", "a"))).unwrap();
        }
        // And not at all for a request that asks for the answer itself.
        block_on(client.send(get("https://h/x", "a").header("Cache-Control", "no-cache"))).unwrap();
        let seen = client.inner.0.lock().unwrap();
        assert_eq!(seen[1].header_value("If-None-Match"), Some("W/\"1\""));
        assert_eq!(seen[1].header_value("If-Modified-Since"), None);
        assert_eq!(seen[2].header_value("If-None-Match"), None);
    }

    #[test]
    fn never_shares_an_answer_between_accounts() {
        let host = Arc::new(Host::default());
        host.set("https://h/user", "ada");
        let client = ConditionalClient::new(host.clone());
        block_on(client.send(get("https://h/user", "a"))).unwrap();
        block_on(client.send(get("https://h/user", "b"))).unwrap();
        let seen = host.seen();
        // Grace's token asks afresh: Ada's validator isn't hers to use.
        assert_eq!(seen[1].header_value("If-None-Match"), None);
        // Nor is a request with no credential at all.
        block_on(client.send(Request::get("https://h/user"))).unwrap();
        assert_eq!(host.seen()[0].header_value("If-None-Match"), None);
        // Another Accept is another answer, too.
        block_on(client.send(get("https://h/user", "a").header("Accept", "text/plain"))).unwrap();
        assert_eq!(host.seen()[0].header_value("If-None-Match"), None);
    }

    #[test]
    fn keeps_no_request_with_a_body_or_its_own_conditions() {
        let host = Arc::new(Host::default());
        host.set("https://h/x", "x");
        let client = ConditionalClient::new(host.clone());
        for _ in 0..2 {
            block_on(client.send(Request::post("https://h/x", "{}"))).unwrap();
            block_on(client.send(Request::delete_with("https://h/x", "{}"))).unwrap();
            block_on(client.send(Request {
                body: b"q".to_vec(),
                ..Request::get("https://h/x")
            }))
            .unwrap();
        }
        assert!(host.seen().iter().all(|r| {
            r.header_value("If-None-Match").is_none()
                && r.header_value("If-Modified-Since").is_none()
        }));
        assert_eq!(client.kept_bytes(), 0);
        // A caller's own condition goes as it is, and its 304 comes back.
        block_on(client.send(get("https://h/x", "a"))).unwrap();
        let own = block_on(client.send(get("https://h/x", "a").header("If-None-Match", "\"1-x\"")))
            .unwrap();
        assert_eq!(own.status, 304);
        assert_eq!(
            host.seen()[1].header_value("If-None-Match"),
            Some("\"1-x\"")
        );
    }

    /// A request that says not to keep its answer, as one for a file's
    /// blob does, takes no room: not the answers', and not the images'
    /// though it says the most it will read.
    #[test]
    fn keeps_no_answer_to_a_request_that_says_not_to() {
        let host = Arc::new(Host::default());
        host.set("https://h/blob", "blob");
        let client = ConditionalClient::new(host.clone());
        let request = || {
            get("https://h/blob", "a")
                .at_most(1024)
                .header("Cache-Control", "no-store")
        };
        for _ in 0..2 {
            assert_eq!(block_on(client.send(request())).unwrap().body, b"blob");
        }
        assert_eq!((client.kept_bytes(), client.kept_image_bytes()), (0, 0));
        assert!(
            host.seen()
                .iter()
                .all(|r| r.header_value("If-None-Match").is_none())
        );
    }

    #[test]
    fn evicts_the_least_recently_used_by_bytes() {
        let host = Arc::new(Host::default());
        let body = "x".repeat(300);
        for url in ["a", "b", "c", "d", "e"] {
            host.set(&format!("https://h/{url}"), &body);
        }
        // Room for four answers of about 400 bytes, not five.
        let client = ConditionalClient::with_capacity(host.clone(), 1900);
        let send = |url: &str| block_on(client.send(get(url, "a"))).unwrap();
        for url in ["a", "b", "c", "d", "a", "e"] {
            send(&format!("https://h/{url}"));
        }
        assert!(client.kept_bytes() <= 1900);
        host.seen();
        // B was used least recently, so it went.
        send("https://h/a");
        send("https://h/b");
        let seen = host.seen();
        assert!(seen[0].header_value("If-None-Match").is_some());
        assert_eq!(seen[1].header_value("If-None-Match"), None);
        // One answer larger than a quarter of the room isn't kept at all.
        host.set("https://h/large", &"y".repeat(900));
        send("https://h/large");
        send("https://h/large");
        assert_eq!(host.seen()[1].header_value("If-None-Match"), None);
    }

    #[test]
    fn images_never_push_out_other_answers() {
        let host = Arc::new(Host::default());
        let lists = ["a", "b", "c", "d"].map(|name| format!("https://h/{name}"));
        for url in &lists {
            host.set(url, &"x".repeat(300));
        }
        let images = ["1", "2", "3", "4", "5", "6"].map(|name| format!("https://h/img/{name}"));
        for url in &images {
            host.set(url, &"p".repeat(300));
        }
        // Room for four answers of about 400 bytes, and as much again for
        // four images.
        let client = ConditionalClient::with_capacities(host.clone(), 1900, 1900);
        let send = |request: Request| block_on(client.send(request)).unwrap();
        for url in &lists {
            send(get(url, "a"));
        }
        let kept = client.kept_bytes();
        // Six images, more than their room: the oldest two make way.
        for url in &images {
            send(get(url, "a").at_most(1000));
        }
        assert_eq!(client.kept_bytes(), kept);
        assert!(client.kept_image_bytes() <= 1900);
        host.seen();
        // Every list is still asked about conditionally, and answered 304.
        for url in &lists {
            assert_eq!(send(get(url, "a")).body.len(), 300);
        }
        assert!(
            host.seen()
                .iter()
                .all(|r| r.header_value("If-None-Match").is_some())
        );
        // So are the four newest images, asked for newest first; the two
        // oldest went, and are read whole.
        for url in images.iter().rev() {
            assert_eq!(send(get(url, "a").at_most(1000)).body.len(), 300);
        }
        let conditional: Vec<bool> = host
            .seen()
            .iter()
            .map(|r| r.header_value("If-None-Match").is_some())
            .collect();
        assert_eq!(conditional, [true, true, true, true, false, false]);
        // Lists more than their room push out lists, and no image.
        let kept_images = client.kept_image_bytes();
        host.set("https://h/e", &"x".repeat(300));
        send(get("https://h/e", "a"));
        assert!(client.kept_bytes() <= 1900);
        assert_eq!(client.kept_image_bytes(), kept_images);
    }

    #[test]
    fn keeps_an_image_up_to_half_its_room() {
        let host = Arc::new(Host::default());
        host.set("https://h/img/shot", &"p".repeat(5 * 1024 * 1024));
        host.set("https://h/img/huge", &"q".repeat(9 * 1024 * 1024));
        let client = ConditionalClient::new(host.clone());
        let send =
            |url: &str| block_on(client.send(get(url, "a").at_most(10 * 1024 * 1024))).unwrap();
        // A 5 MB screenshot, more than a quarter of the 16 MB of images,
        // is kept and asked about conditionally.
        for _ in 0..2 {
            assert_eq!(send("https://h/img/shot").body.len(), 5 * 1024 * 1024);
        }
        assert!(client.kept_image_bytes() > 5 * 1024 * 1024);
        assert!(host.seen()[1].header_value("If-None-Match").is_some());
        // One over half the room isn't.
        for _ in 0..2 {
            send("https://h/img/huge");
        }
        assert_eq!(host.seen()[1].header_value("If-None-Match"), None);
        // A list as large is no image: over a quarter of its room, it
        // isn't kept.
        let client = ConditionalClient::with_capacities(host.clone(), 16 * 1024 * 1024, 0);
        for _ in 0..2 {
            block_on(client.send(get("https://h/img/shot", "a"))).unwrap();
        }
        assert_eq!(client.kept_bytes(), 0);
    }

    #[test]
    fn pages_come_back_with_their_links_on_304() {
        let host = Arc::new(Host::default());
        host.set("https://h/list?page=1", "[1]");
        host.set("https://h/list?page=2", "[2]");
        let client = ConditionalClient::new(host.clone());
        let read = || {
            block_on(crate::http::newest_pages(
                "https://h/list?page=1".to_owned(),
                "https://h/",
                5,
                |url| client.send(get(&url, "a")),
            ))
            .unwrap()
        };
        let first = read();
        let again = read();
        let bodies = |pages: &[Response]| {
            pages
                .iter()
                .map(|p| String::from_utf8(p.body.clone()).unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(bodies(&first), ["[1]", "[2]"]);
        assert_eq!(bodies(&again), ["[1]", "[2]"]);
        let seen = host.seen();
        assert_eq!(seen.len(), 4);
        assert!(
            seen[2..]
                .iter()
                .all(|r| r.header_value("If-None-Match").is_some())
        );
    }

    #[test]
    fn sends_identical_gets_at_the_same_time_once() {
        let host = Arc::new(Host {
            slow: true,
            ..Host::default()
        });
        host.set("https://h/pulls/4", "four");
        let client = ConditionalClient::new(host.clone());
        let (a, b) = block_on(futures::future::join(
            client.send(get("https://h/pulls/4", "a")),
            client.send(get("https://h/pulls/4", "a")),
        ));
        assert_eq!(a.unwrap().body, b"four");
        assert_eq!(b.unwrap().body, b"four");
        assert_eq!(host.seen().len(), 1);
        // One that stops before its answer leaves the other to send it.
        let waker = futures::task::noop_waker();
        let mut context = std::task::Context::from_waker(&waker);
        let mut leader = client.send(get("https://h/pulls/5", "a"));
        let mut waiter = client.send(get("https://h/pulls/5", "a"));
        assert!(leader.poll_unpin(&mut context).is_pending());
        assert!(waiter.poll_unpin(&mut context).is_pending());
        drop(leader);
        let waiting = block_on(waiter);
        assert!(waiting.is_ok());
    }

    #[test]
    fn a_get_after_a_write_does_not_share_one_sent_before_it() {
        let host = Arc::new(Host {
            slow: true,
            ..Host::default()
        });
        host.set("https://h/comments", "old");
        let client = ConditionalClient::new(host.clone());
        let waker = futures::task::noop_waker();
        let mut context = std::task::Context::from_waker(&waker);
        // Read before the write, and still on its way after it.
        let mut before = client.send(get("https://h/comments", "a"));
        assert!(before.poll_unpin(&mut context).is_pending());
        block_on(client.send(Request::post("https://h/comments", "{}"))).unwrap();
        host.set("https://h/comments", "new");
        let after = client.send(get("https://h/comments", "a"));
        let (before, after) = block_on(futures::future::join(before, after));
        assert_eq!(before.unwrap().body, b"old");
        assert_eq!(after.unwrap().body, b"new");
        // And the newer answer is what the next read gets.
        let next = block_on(client.send(get("https://h/comments", "a"))).unwrap();
        assert_eq!(next.body, b"new");
        // A write whose answer nobody waits for counts all the same.
        host.seen();
        let mut before = client.send(get("https://h/comments", "a"));
        assert!(before.poll_unpin(&mut context).is_pending());
        drop(client.send(Request::post("https://h/comments", "{}")));
        let mut after = client.send(get("https://h/comments", "a"));
        assert!(after.poll_unpin(&mut context).is_pending());
        assert_eq!(
            host.seen()
                .iter()
                .filter(|r| r.method == crate::http::Method::Get)
                .count(),
            2
        );
    }
}
