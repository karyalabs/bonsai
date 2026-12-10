//! A host that limits requests says when to ask again: every provider
//! reads its `Retry-After`, and its quota's reset where it sends one.

mod recorded;

use std::time::{SystemTime, UNIX_EPOCH};

use bonsai_providers::{
    AzureDevOps, Bitbucket, BoxFuture, Error, GitHub, GitLab, Gitea, HttpClient, Provider,
    RateGate, Request, Response,
};
use futures::executor::block_on;
use recorded::{json, with_header};

/// Answers every request the same.
struct Always(Response);

impl HttpClient for &Always {
    fn send(&self, _: Request) -> BoxFuture<'_, Result<Response, String>> {
        let response = self.0.clone();
        Box::pin(async move { Ok(response) })
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// How many seconds from now the host said to ask again, as the provider
/// read `response`.
fn wait(provider: &dyn Provider) -> Option<u64> {
    let before = now();
    match block_on(provider.current_user("t")) {
        Err(Error::RateLimited(_, at)) => at.map(|at| at.saturating_sub(before)),
        other => panic!("not a rate limit: {other:?}"),
    }
}

/// About `seconds` from now: the clock may tick during the test, either
/// way. A `Retry-After` is counted from when the provider reads it,
/// after [`wait`] looked at the clock, so it can only come out longer;
/// a reset is a time the test worked out before that, so a tick in
/// between makes it a second shorter.
fn about(wait: Option<u64>, seconds: u64) -> bool {
    wait.is_some_and(|wait| (seconds.saturating_sub(5)..=seconds + 5).contains(&wait))
}

fn limited(status: u16) -> Response {
    json(status, r#"{"message":"Too many requests"}"#)
}

#[test]
fn github_waits_for_retry_after_before_the_quotas_reset() {
    // A 429 with requests left is a limit on bursts: over in a minute,
    // though the hour's quota resets much later.
    let reset = (now() + 3_000).to_string();
    let burst = Always(with_header(
        with_header(
            with_header(limited(429), "Retry-After", "60"),
            "X-RateLimit-Remaining",
            "4990",
        ),
        "X-RateLimit-Reset",
        &reset,
    ));
    assert!(about(wait(&GitHub::new(&burst)), 60));
    // With none left, the reset is when.
    let spent = Always(with_header(
        with_header(limited(403), "X-RateLimit-Remaining", "0"),
        "X-RateLimit-Reset",
        &reset,
    ));
    assert!(about(wait(&GitHub::new(&spent)), 3_000));
    // A 429 that says nothing gives no time; the quota's reset isn't
    // this limit's.
    let silent = Always(with_header(
        with_header(limited(429), "X-RateLimit-Remaining", "4990"),
        "X-RateLimit-Reset",
        &reset,
    ));
    assert_eq!(wait(&GitHub::new(&silent)), None);
}

#[test]
fn every_other_host_reads_retry_after() {
    let after = Always(with_header(limited(429), "Retry-After", "120"));
    assert!(about(wait(&GitLab::new(&after)), 120));
    assert!(about(wait(&Gitea::new(&after, "codeberg.org")), 120));
    assert!(about(wait(&Bitbucket::new(&after)), 120));
    assert!(about(
        wait(&AzureDevOps::new(&after, "dev.azure.com/fabrikam")),
        120
    ));
    // GitLab's reset alone, as before.
    let reset = (now() + 900).to_string();
    let quota = Always(with_header(limited(429), "RateLimit-Reset", &reset));
    assert!(about(wait(&GitLab::new(&quota)), 900));
    // Nothing said: no time.
    let silent = Always(limited(429));
    assert_eq!(wait(&Gitea::new(&silent, "codeberg.org")), None);
    assert_eq!(wait(&Bitbucket::new(&silent)), None);
}

/// Answers the first request with a response, and 200s after; counts
/// what it's sent.
struct Once {
    first: std::sync::Mutex<Option<Response>>,
    sent: std::sync::atomic::AtomicUsize,
}

impl Once {
    fn new(first: Response) -> Self {
        Self {
            first: std::sync::Mutex::new(Some(first)),
            sent: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn sent(&self) -> usize {
        self.sent.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl HttpClient for &Once {
    fn send(&self, _: Request) -> BoxFuture<'_, Result<Response, String>> {
        self.sent.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let response = self
            .first
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| json(200, "{}"));
        Box::pin(async move { Ok(response) })
    }
}

#[test]
fn every_host_reads_the_gates_answer_as_the_hosts_own() {
    // One request is limited for ten minutes. The next isn't sent: the
    // gate answers, and each provider says what it said of the host's
    // answer, with the same wait.
    let said = |provider: &dyn Provider| {
        let first = block_on(provider.current_user("t")).unwrap_err();
        let second = block_on(provider.current_user("t")).unwrap_err();
        assert!(about(wait_of(&first), 600), "{first:?}");
        assert!(about(wait_of(&second), 600), "{second:?}");
        assert_eq!(first.to_string(), second.to_string());
        second.to_string()
    };
    let limit = || Once::new(with_header(limited(429), "Retry-After", "600"));
    let host = limit();
    assert_eq!(
        said(&GitHub::new(RateGate::new(&host))),
        "GitHub is rate limiting requests. Try again in 10 minutes."
    );
    assert_eq!(host.sent(), 1);
    let host = limit();
    said(&GitLab::new(RateGate::new(&host)));
    assert_eq!(host.sent(), 1);
    let host = limit();
    said(&Gitea::new(RateGate::new(&host), "codeberg.org"));
    assert_eq!(host.sent(), 1);
    let host = limit();
    said(&Bitbucket::new(RateGate::new(&host)));
    assert_eq!(host.sent(), 1);
    let host = limit();
    said(&AzureDevOps::new(
        RateGate::new(&host),
        "dev.azure.com/fabrikam",
    ));
    assert_eq!(host.sent(), 1);
    // GitHub's quota spent, a 403: held until its reset.
    let reset = (now() + 3_000).to_string();
    let host = Once::new(with_header(
        with_header(limited(403), "X-RateLimit-Remaining", "0"),
        "X-RateLimit-Reset",
        &reset,
    ));
    let github = GitHub::new(RateGate::new(&host));
    for _ in 0..3 {
        let error = block_on(github.current_user("t")).unwrap_err();
        assert!(about(wait_of(&error), 3_000), "{error:?}");
    }
    assert_eq!(host.sent(), 1);
    // A limit that gives no time holds nothing: the next is sent.
    let host = Once::new(limited(429));
    let gitlab = GitLab::new(RateGate::new(&host));
    assert!(block_on(gitlab.current_user("t")).is_err());
    let _ = block_on(gitlab.current_user("t"));
    assert_eq!(host.sent(), 2);
}

/// How many seconds from now `error`, a rate limit, says to ask again.
fn wait_of(error: &Error) -> Option<u64> {
    match error {
        Error::RateLimited(_, at) => at.map(|at| at.saturating_sub(now().saturating_sub(1))),
        other => panic!("not a rate limit: {other:?}"),
    }
}

#[test]
fn the_message_says_how_long() {
    let limited = |after: u64| Error::RateLimited("GitHub".into(), Some(now() + after)).to_string();
    assert_eq!(
        limited(30),
        "GitHub is rate limiting requests. Try again in a minute."
    );
    assert_eq!(
        limited(290),
        "GitHub is rate limiting requests. Try again in 5 minutes."
    );
    assert_eq!(
        limited(7_200),
        "GitHub is rate limiting requests. Try again in about 2 hours."
    );
    assert_eq!(
        Error::RateLimited("GitLab".into(), None).to_string(),
        "GitLab is rate limiting requests. Try again later."
    );
    // A time already past.
    assert_eq!(
        Error::RateLimited("GitLab".into(), Some(5)).to_string(),
        "GitLab is rate limiting requests. Try again in a minute."
    );
}
