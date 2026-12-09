//! A host that limits requests says when to ask again: every provider
//! reads its `Retry-After`, and its quota's reset where it sends one.

mod recorded;

use std::time::{SystemTime, UNIX_EPOCH};

use bonsai_providers::{
    AzureDevOps, Bitbucket, BoxFuture, Error, GitHub, GitLab, Gitea, HttpClient, Provider, Request,
    Response,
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

/// About `seconds` from now: the clock may tick during the test.
fn about(wait: Option<u64>, seconds: u64) -> bool {
    wait.is_some_and(|wait| (seconds..=seconds + 5).contains(&wait))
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
