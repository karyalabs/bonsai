//! One gate for a host that limits requests: a client that remembers the
//! wait an answer gave (a 429, or GitHub's 403, with `Retry-After` or the
//! quota's reset) and, until it's over, answers every request to that
//! host itself, with a 429 whose `Retry-After` is what's left of it.
//! Every screen sends through one of these, so a limit one of them ran
//! into holds the others back without each asking to find out, and each
//! says the same thing the host said: the providers read the gate's
//! answer as they read the host's.
//!
//! Nothing goes through while the wait lasts, a click no more than a
//! poll. The host would refuse it anyway, the answer comes at once
//! instead of after a round trip, and GitHub counts requests made while
//! limited against the account. The wait is the host's own, never longer
//! than [`MAX_HOLD`], and nothing is held without one.
//!
//! The gate is for one account on one host: the URL's host and the
//! `Authorization` sent, since hosts count by account, and another
//! account, or a request with none (signing in), isn't limited with it.
//! Where the answer names what was limited (`X-RateLimit-Resource`, on
//! GitHub: `core`, `search`, `graphql`…), only requests that count
//! against the same are held: a search limit, 30 a minute, doesn't hold
//! back the pull requests.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use sha2::{Digest as _, Sha256};

use crate::http::{BoxFuture, HttpClient, Request, Response};

/// The longest a host's wait is held for: a clock that's wrong mustn't
/// stop the requests for good.
pub const MAX_HOLD: Duration = Duration::from_hours(1);

/// The header on an answer the gate gave in the host's place.
pub const HELD_HEADER: &str = "X-Bonsai-Rate-Gate";

/// A hash of the host and the credential sent: neither is kept.
type Who = [u8; 32];

/// One wait a host gave.
struct Hold {
    who: Who,
    /// What it limits, where the host said; everything otherwise.
    resource: Option<String>,
    until: Instant,
    /// The same deadline on the wall clock, in seconds since the epoch:
    /// an [`Instant`] stands still while the machine sleeps, the host's
    /// wait doesn't, so the hold ends at whichever comes first.
    until_wall: u64,
}

/// An [`HttpClient`] that holds requests back while their host limits
/// them (see the module).
pub struct RateGate<C> {
    inner: C,
    now: Box<dyn Fn() -> Instant + Send + Sync>,
    /// The wall clock, in seconds since the epoch.
    wall: Box<dyn Fn() -> u64 + Send + Sync>,
    holds: Mutex<Vec<Hold>>,
}

impl<C: HttpClient> RateGate<C> {
    pub fn new(inner: C) -> Self {
        Self::with_clock(inner, Instant::now)
    }

    /// Reads the time from `now`, for a test that moves it by hand.
    pub fn with_clock(inner: C, now: impl Fn() -> Instant + Send + Sync + 'static) -> Self {
        Self::with_clocks(inner, now, crate::token::now)
    }

    /// Reads the time from `now` and the wall clock, in seconds since the
    /// epoch, from `wall`: for a test that moves them apart, as a sleep
    /// does.
    pub fn with_clocks(
        inner: C,
        now: impl Fn() -> Instant + Send + Sync + 'static,
        wall: impl Fn() -> u64 + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner,
            now: Box::new(now),
            wall: Box::new(wall),
            holds: Mutex::new(Vec::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Hold>> {
        self.holds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// How much longer `request` is held back, while it is.
    #[must_use]
    pub fn held(&self, request: &Request) -> Option<Duration> {
        self.left(&who(request), resource(&request.url))
    }

    fn left(&self, who: &Who, resource: &str) -> Option<Duration> {
        let now = (self.now)();
        let wall = (self.wall)();
        let mut holds = self.lock();
        holds.retain(|hold| hold.until > now && hold.until_wall > wall);
        holds
            .iter()
            .filter(|hold| {
                hold.who == *who && hold.resource.as_deref().is_none_or(|held| held == resource)
            })
            .map(|hold| {
                hold.until
                    .saturating_duration_since(now)
                    .min(Duration::from_secs(hold.until_wall - wall))
            })
            .max()
    }

    /// Remembers the wait `response` gave, if it limits requests.
    fn learn(&self, who: Who, response: &Response) {
        let wall = (self.wall)();
        let Some(wait) = wait(response, wall) else {
            return;
        };
        let until = (self.now)() + wait;
        // Whole seconds, as the wait is.
        let until_wall = wall + wait.as_secs();
        let resource = response
            .header("x-ratelimit-resource")
            .map(|resource| resource.trim().to_ascii_lowercase())
            .filter(|resource| !resource.is_empty());
        let mut holds = self.lock();
        match holds
            .iter_mut()
            .find(|hold| hold.who == who && hold.resource == resource)
        {
            Some(hold) => {
                hold.until = hold.until.max(until);
                hold.until_wall = hold.until_wall.max(until_wall);
            }
            None => holds.push(Hold {
                who,
                resource,
                until,
                until_wall,
            }),
        }
    }

    /// Sends `request` with `send` unless it's held back, and learns from
    /// the answer.
    async fn pass<'a, F>(
        &'a self,
        request: Request,
        send: impl FnOnce(&'a C, Request) -> F,
    ) -> Result<Response, String>
    where
        F: Future<Output = Result<Response, String>> + 'a,
    {
        let who = who(&request);
        if let Some(left) = self.left(&who, resource(&request.url)) {
            return Ok(held_answer(left));
        }
        let response = send(&self.inner, request).await?;
        self.learn(who, &response);
        Ok(response)
    }
}

impl<C: HttpClient> HttpClient for RateGate<C> {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        Box::pin(self.pass(request, HttpClient::send))
    }

    fn download<'a>(
        &'a self,
        request: Request,
        dest: &'a std::path::Path,
    ) -> BoxFuture<'a, Result<Response, String>> {
        Box::pin(self.pass(request, move |inner, request| inner.download(request, dest)))
    }

    fn upload(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        Box::pin(self.pass(request, HttpClient::upload))
    }
}

/// The answer given in the host's place with `left` of its wait to go:
/// what the host would say, which every provider reads as a rate limit.
fn held_answer(left: Duration) -> Response {
    // Whole seconds, never fewer than are left.
    let seconds = (left.as_secs() + u64::from(left.subsec_nanos() > 0)).max(1);
    Response {
        status: 429,
        headers: vec![
            ("Retry-After".to_owned(), seconds.to_string()),
            (HELD_HEADER.to_owned(), "held".to_owned()),
            ("Content-Type".to_owned(), "application/json".to_owned()),
        ],
        body: br#"{"message":"Not sent: the host is limiting requests."}"#.to_vec(),
    }
}

/// How long `response` says to wait, read at `now` in seconds since the
/// epoch, when it limits requests and says: a 429, or a 403 with a
/// `Retry-After` (GitHub's secondary limit) or with nothing left of the
/// quota. The quota's reset counts only when none of it is left, or the
/// host doesn't say what is: a 429 with requests left is a limit on
/// bursts, over long before then.
fn wait(response: &Response, now: u64) -> Option<Duration> {
    if !matches!(response.status, 403 | 429) {
        return None;
    }
    let header = |names: [&str; 2]| names.into_iter().find_map(|name| response.header(name));
    let remaining = header(["x-ratelimit-remaining", "ratelimit-remaining"]).map(str::trim);
    let spent = remaining == Some("0");
    if response.status == 403 && !spent && response.header("retry-after").is_none() {
        return None;
    }
    let at = crate::http::retry_at(response, None, now).or_else(|| {
        if remaining.is_some() && !spent {
            return None;
        }
        header(["x-ratelimit-reset", "ratelimit-reset"])?
            .trim()
            .parse()
            .ok()
    })?;
    let seconds = at.checked_sub(now).filter(|seconds| *seconds > 0)?;
    Some(Duration::from_secs(seconds).min(MAX_HOLD))
}

/// Who `request` is counted as: its host and the credential it sends.
fn who(request: &Request) -> Who {
    let mut hasher = Sha256::new();
    hasher.update(host(&request.url).to_ascii_lowercase().as_bytes());
    hasher.update([0]);
    hasher.update(
        request
            .header_value("authorization")
            .unwrap_or_default()
            .as_bytes(),
    );
    hasher.finalize().into()
}

/// The host and port of `url`.
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host)
}

/// Which of GitHub's limits a request to `url` counts against, by the
/// names its `X-RateLimit-Resource` gives them: GraphQL and the two
/// searches have their own, on github.com and on Enterprise Server
/// (`/api/v3`, `/api/graphql`); everything else is `core`.
fn resource(url: &str) -> &'static str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path = rest.find('/').map_or("", |start| &rest[start..]);
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let path = path.strip_prefix("/api/v3").unwrap_or(path);
    if path == "/graphql" || path == "/api/graphql" {
        "graphql"
    } else if path == "/search/code" {
        "code_search"
    } else if path.starts_with("/search/") {
        "search"
    } else {
        "core"
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    use futures::executor::block_on;

    use super::*;

    /// Answers each path that ends with a key with its response, and 200
    /// otherwise, counting what it's sent.
    struct Host {
        limited: Mutex<Vec<(&'static str, Response)>>,
        sent: Mutex<Vec<String>>,
    }

    impl Host {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                limited: Mutex::new(Vec::new()),
                sent: Mutex::new(Vec::new()),
            })
        }

        fn limit(&self, path: &'static str, response: Response) {
            self.limited.lock().unwrap().push((path, response));
        }

        fn recover(&self) {
            self.limited.lock().unwrap().clear();
        }

        fn sent(&self) -> usize {
            std::mem::take(&mut *self.sent.lock().unwrap()).len()
        }
    }

    impl HttpClient for Host {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
            self.sent.lock().unwrap().push(request.url.clone());
            let path = request.url.split('?').next().unwrap_or_default();
            let response = self
                .limited
                .lock()
                .unwrap()
                .iter()
                .find(|(key, _)| path.ends_with(key))
                .map_or_else(
                    || Response {
                        status: 200,
                        headers: Vec::new(),
                        body: b"{}".to_vec(),
                    },
                    |(_, response)| response.clone(),
                );
            Box::pin(async move { Ok(response) })
        }
    }

    fn answer(status: u16, headers: &[(&str, &str)]) -> Response {
        Response {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            body: Vec::new(),
        }
    }

    /// A gate over `host` whose clock the returned counter moves, in
    /// seconds.
    fn gate(host: &Arc<Host>) -> (RateGate<Arc<Host>>, Arc<AtomicU64>) {
        let start = Instant::now();
        let seconds = Arc::new(AtomicU64::new(0));
        let clock = seconds.clone();
        let gate = RateGate::with_clock(host.clone(), move || {
            start + Duration::from_secs(clock.load(Ordering::SeqCst))
        });
        (gate, seconds)
    }

    fn get(url: &str, token: &str) -> Request {
        Request::get(url).header("Authorization", format!("Bearer {token}"))
    }

    fn status(gate: &RateGate<Arc<Host>>, request: Request) -> (u16, Option<String>) {
        let response = block_on(gate.send(request)).unwrap();
        (
            response.status,
            response.header("retry-after").map(str::to_owned),
        )
    }

    #[test]
    fn holds_every_request_to_the_host_until_its_wait_is_over() {
        let host = Host::new();
        let (gate, clock) = gate(&host);
        host.limit("/runs", answer(429, &[("Retry-After", "600")]));
        let runs = || get("https://gitlab.com/api/v4/runs", "t");
        let pulls = || get("https://gitlab.com/api/v4/pulls", "t");
        // All is well until the host says otherwise.
        assert_eq!(status(&gate, pulls()), (200, None));
        assert_eq!(status(&gate, runs()), (429, Some("600".to_owned())));
        assert_eq!(host.sent(), 2);
        // From then on nothing is sent: another path, a write, a
        // download and an upload get the wait that's left, at once.
        clock.store(100, Ordering::SeqCst);
        assert_eq!(status(&gate, pulls()), (429, Some("500".to_owned())));
        let write = Request::post("https://gitlab.com/api/v4/merge", "{}")
            .header("Authorization", "Bearer t");
        assert_eq!(status(&gate, write.clone()), (429, Some("500".to_owned())));
        let held = block_on(gate.download(pulls(), std::path::Path::new("/nowhere"))).unwrap();
        assert_eq!(held.status, 429);
        assert_eq!(held.header(HELD_HEADER), Some("held"));
        assert_eq!(block_on(gate.upload(write)).unwrap().status, 429);
        assert_eq!(gate.held(&pulls()), Some(Duration::from_secs(500)));
        assert_eq!(host.sent(), 0);
        // Another account on the host, a request with no credential, and
        // another host aren't limited with it.
        assert_eq!(
            status(&gate, get("https://gitlab.com/api/v4/pulls", "u")).0,
            200
        );
        assert_eq!(
            status(&gate, Request::get("https://gitlab.com/oauth/token")).0,
            200
        );
        assert_eq!(
            status(&gate, get("https://api.github.com/pulls", "t")).0,
            200
        );
        assert_eq!(host.sent(), 3);
        // Once it's over they're sent again; a host still limiting says
        // so again.
        clock.store(599, Ordering::SeqCst);
        assert_eq!(status(&gate, pulls()), (429, Some("1".to_owned())));
        clock.store(600, Ordering::SeqCst);
        host.recover();
        assert_eq!(status(&gate, pulls()), (200, None));
        assert_eq!(status(&gate, runs()), (200, None));
        assert_eq!(gate.held(&pulls()), None);
        assert_eq!(host.sent(), 2);
    }

    #[test]
    fn a_github_limit_holds_only_what_counts_against_it() {
        let host = Host::new();
        let (gate, _clock) = gate(&host);
        let reset = (crate::token::now() + 40).to_string();
        // The search quota, 30 a minute, is spent.
        host.limit(
            "/search/issues",
            answer(
                403,
                &[
                    ("X-RateLimit-Remaining", "0"),
                    ("X-RateLimit-Reset", &reset),
                    ("X-RateLimit-Resource", "search"),
                ],
            ),
        );
        let search = || get("https://api.github.com/search/issues?q=a", "t");
        let core = || get("https://api.github.com/repos/ada/search/pulls", "t");
        let graphql = || {
            Request::post("https://api.github.com/graphql", "{}")
                .header("Authorization", "Bearer t")
        };
        assert_eq!(status(&gate, search()).0, 403);
        host.sent();
        // Searches wait; the pull requests of a repository named
        // `search`, and GraphQL, don't.
        assert_eq!(status(&gate, search()).0, 429);
        assert_eq!(host.sent(), 0);
        assert_eq!(status(&gate, core()).0, 200);
        assert_eq!(status(&gate, graphql()).0, 200);
        assert_eq!(host.sent(), 2);
        // GraphQL's points run out: REST goes on.
        host.limit(
            "/graphql",
            answer(
                403,
                &[
                    ("X-RateLimit-Remaining", "0"),
                    ("X-RateLimit-Reset", &reset),
                    ("X-RateLimit-Resource", "graphql"),
                ],
            ),
        );
        assert_eq!(status(&gate, graphql()).0, 403);
        assert_eq!(status(&gate, graphql()).0, 429);
        assert_eq!(status(&gate, core()).0, 200);
        assert_eq!(host.sent(), 2);
        // A limit on core holds core, and still not the others' own.
        host.recover();
        host.limit(
            "/pulls",
            answer(
                429,
                &[("Retry-After", "60"), ("X-RateLimit-Resource", "core")],
            ),
        );
        assert_eq!(status(&gate, core()).0, 429);
        host.sent();
        assert_eq!(
            status(
                &gate,
                get("https://api.github.com/repos/ada/engine/actions/runs", "t")
            )
            .0,
            429
        );
        assert_eq!(host.sent(), 0);
    }

    #[test]
    fn names_githubs_resources_by_url() {
        for (url, named) in [
            ("https://api.github.com/repos/a/b/pulls?state=open", "core"),
            ("https://api.github.com/repos/a/search/issues", "core"),
            ("https://api.github.com/search/issues?q=x", "search"),
            ("https://api.github.com/search/code?q=x", "code_search"),
            ("https://api.github.com/graphql", "graphql"),
            ("https://ghe.test/api/v3/search/issues?q=x", "search"),
            ("https://ghe.test/api/v3/repos/a/b", "core"),
            ("https://ghe.test/api/graphql", "graphql"),
            ("https://api.github.com", "core"),
        ] {
            assert_eq!(resource(url), named, "{url}");
        }
        assert_eq!(host("https://API.github.com/x?y"), "API.github.com");
        assert_eq!(host("https://ghe.test:8443/api/v3"), "ghe.test:8443");
        assert_eq!(host("https://user@ghe.test/x"), "ghe.test");
    }

    #[test]
    fn only_an_answer_that_limits_and_says_how_long_holds() {
        let now = 1_000;
        let wait = |status, headers: &[(&str, &str)]| {
            wait(&answer(status, headers), now).map(|wait| wait.as_secs())
        };
        // A 429 with its wait, in seconds or as the quota's reset.
        assert_eq!(wait(429, &[("Retry-After", "30")]), Some(30));
        assert_eq!(wait(429, &[("RateLimit-Reset", "1900")]), Some(900));
        assert_eq!(
            wait(
                429,
                &[("RateLimit-Remaining", "0"), ("RateLimit-Reset", "1900")]
            ),
            Some(900)
        );
        // GitHub's quota spent, and its secondary limit.
        assert_eq!(
            wait(
                403,
                &[
                    ("X-RateLimit-Remaining", "0"),
                    ("X-RateLimit-Reset", "4000")
                ]
            ),
            Some(3_000)
        );
        assert_eq!(
            wait(
                403,
                &[("Retry-After", "60"), ("X-RateLimit-Remaining", "4990")]
            ),
            Some(60)
        );
        // A limit on bursts with requests left isn't over at the quota's
        // reset: no wait is known, and nothing is held.
        assert_eq!(
            wait(
                429,
                &[
                    ("X-RateLimit-Remaining", "4990"),
                    ("X-RateLimit-Reset", "4000")
                ]
            ),
            None
        );
        // Nothing said, a time already past, or not a limit at all.
        assert_eq!(wait(429, &[]), None);
        assert_eq!(wait(429, &[("RateLimit-Reset", "900")]), None);
        assert_eq!(wait(429, &[("Retry-After", "0")]), None);
        assert_eq!(wait(403, &[]), None);
        assert_eq!(wait(403, &[("X-RateLimit-Remaining", "12")]), None);
        assert_eq!(wait(200, &[("Retry-After", "30")]), None);
        assert_eq!(wait(503, &[("Retry-After", "30")]), None);
        // Never more than an hour, whatever the clocks say.
        assert_eq!(wait(429, &[("Retry-After", "999999")]), Some(3_600));
    }

    #[test]
    fn a_wait_that_passed_while_the_machine_slept_is_over() {
        let host = Host::new();
        let start = Instant::now();
        // The monotonic clock stands still through a sleep; the wall
        // clock doesn't.
        let wall = Arc::new(AtomicU64::new(1_000_000));
        let clock = wall.clone();
        let gate = RateGate::with_clocks(
            host.clone(),
            move || start,
            move || clock.load(Ordering::SeqCst),
        );
        host.limit("/pulls", answer(429, &[("Retry-After", "600")]));
        let pulls = || get("https://gitlab.com/api/v4/pulls", "t");
        assert_eq!(status(&gate, pulls()).0, 429);
        host.recover();
        assert_eq!(gate.held(&pulls()), Some(Duration::from_secs(600)));
        // Asleep for 400 seconds: what's left is what the host has left.
        wall.store(1_000_400, Ordering::SeqCst);
        assert_eq!(gate.held(&pulls()), Some(Duration::from_secs(200)));
        // Asleep past the host's wait: the hold is over, though the
        // monotonic clock hasn't moved.
        wall.store(1_000_600, Ordering::SeqCst);
        assert_eq!(gate.held(&pulls()), None);
        host.sent();
        assert_eq!(status(&gate, pulls()), (200, None));
        assert_eq!(host.sent(), 1);
    }

    #[test]
    fn a_later_answer_never_shortens_the_wait() {
        let host = Host::new();
        let (gate, clock) = gate(&host);
        let who = who(&get("https://gitlab.com/a", "t"));
        gate.learn(who, &answer(429, &[("Retry-After", "600")]));
        // One that was on its way when the first came back.
        gate.learn(who, &answer(429, &[("Retry-After", "30")]));
        clock.store(100, Ordering::SeqCst);
        assert_eq!(
            gate.held(&get("https://gitlab.com/b", "t")),
            Some(Duration::from_secs(500))
        );
    }
}
