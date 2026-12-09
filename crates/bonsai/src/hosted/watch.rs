//! When something that's running is read again: a pull request's checks,
//! the CI runs. Every little while as long as it shows; later and later
//! after reads that fail, and not before the host says to when it limits
//! requests; and not at all once Bonsai has been behind other windows for
//! a while, until it comes back.

use std::time::Duration;

use bonsai_providers::Error;

/// The longest wait after reads that failed, such as while offline.
pub(crate) const MAX_BACKOFF: Duration = Duration::from_mins(5);

/// The longest a host's "try again after" is waited for before asking
/// anyway: a clock that's wrong mustn't stop the reads for good.
pub(crate) const MAX_RETRY_AFTER: Duration = Duration::from_hours(1);

/// How long reads go on while Bonsai is behind other windows, where a
/// run can still be watched beside an editor.
pub(crate) const BEHIND_FOR: Duration = Duration::from_mins(30);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Watch {
    /// Failed reads in a row.
    failures: u32,
    /// How long the host said to wait, at the last failed read.
    retry_after: Option<Duration>,
    /// How long reads have been waited for with the window behind
    /// others; `None` while it's in front.
    behind: Option<Duration>,
    /// A read was due while behind for too long, and wasn't made.
    missed: bool,
}

impl Watch {
    /// How long to wait before the next read, read every `every` when
    /// all is well.
    pub(crate) fn wait(&self, every: Duration) -> Duration {
        let backoff = every
            .saturating_mul(1 << self.failures.min(8))
            .min(MAX_BACKOFF.max(every));
        self.retry_after
            .map_or(backoff, |after| backoff.max(after.min(MAX_RETRY_AFTER)))
    }

    /// A wait of `waited` is over: whether to read now. Not once the
    /// window has been behind others for [`BEHIND_FOR`]; the read is
    /// made as it comes back.
    pub(crate) fn due(&mut self, waited: Duration) -> bool {
        let Some(behind) = &mut self.behind else {
            return true;
        };
        *behind = behind.saturating_add(waited);
        if *behind < BEHIND_FOR {
            return true;
        }
        self.missed = true;
        false
    }

    /// Whether reads are made at all now: see [`Self::due`].
    pub(crate) fn reads(&self) -> bool {
        !self.missed
    }

    /// The window came to the front or went behind others. Returns
    /// whether a read was missed while it was behind, to make now.
    pub(crate) fn set_in_front(&mut self, in_front: bool) -> bool {
        if in_front {
            self.behind = None;
            std::mem::take(&mut self.missed)
        } else {
            self.behind.get_or_insert(Duration::ZERO);
            false
        }
    }

    /// A read worked.
    pub(crate) fn succeeded(&mut self) {
        self.failures = 0;
        self.retry_after = None;
    }

    /// A read failed, at `now` in seconds since the epoch. Returns
    /// whether reading again later can help: it can after the network's
    /// trouble, the host's, or a rate limit, and can't while the sign-in
    /// or what's asked for is refused.
    pub(crate) fn failed(&mut self, error: &Error, now: u64) -> bool {
        self.failures = self.failures.saturating_add(1);
        self.retry_after = error
            .retry_at()
            // A second more, so the read isn't a moment early.
            .map(|at| Duration::from_secs(at.saturating_sub(now) + 1));
        matches!(
            error,
            Error::Network { .. } | Error::RateLimited(..) | Error::Status { .. }
        )
    }
}

/// Seconds since the epoch now.
pub(crate) fn epoch_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY: Duration = Duration::from_secs(20);

    fn offline() -> Error {
        Error::Network {
            host: "github.com".into(),
            message: "Could not resolve host".into(),
        }
    }

    #[test]
    fn failed_reads_wait_longer_each_time_up_to_five_minutes() {
        let mut watch = Watch::default();
        assert_eq!(watch.wait(EVERY), EVERY);
        let mut waits = Vec::new();
        for _ in 0..6 {
            assert!(watch.failed(&offline(), 0));
            waits.push(watch.wait(EVERY).as_secs());
        }
        assert_eq!(waits, [40, 80, 160, 300, 300, 300]);
        watch.succeeded();
        assert_eq!(watch.wait(EVERY), EVERY);
    }

    #[test]
    fn a_rate_limit_waits_until_the_host_says() {
        let mut watch = Watch::default();
        let limited = |at| Error::RateLimited("GitHub".into(), at);
        // Until a second after the time it gave.
        assert!(watch.failed(&limited(Some(1_600)), 1_000));
        assert_eq!(watch.wait(EVERY), Duration::from_secs(601));
        // A time already past, or none: as any failed read.
        assert!(watch.failed(&limited(Some(900)), 1_000));
        assert_eq!(watch.wait(EVERY), Duration::from_secs(80));
        assert!(watch.failed(&limited(None), 1_000));
        assert_eq!(watch.wait(EVERY), Duration::from_secs(160));
        // Never more than an hour, whatever the clocks say.
        assert!(watch.failed(&limited(Some(1_000_000)), 1_000));
        assert_eq!(watch.wait(EVERY), MAX_RETRY_AFTER);
        // The wait is the failed read's, not kept for the next.
        watch.succeeded();
        assert_eq!(watch.wait(EVERY), EVERY);
    }

    #[test]
    fn a_refused_sign_in_is_not_asked_again() {
        let mut watch = Watch::default();
        assert!(!watch.failed(&Error::Unauthorized("github.com".into()), 0));
        assert!(!watch.failed(&Error::NotFound, 0));
        assert!(watch.failed(
            &Error::Status {
                host: "github.com".into(),
                status: 502
            },
            0
        ));
    }

    #[test]
    fn reads_stop_after_half_an_hour_behind_other_windows() {
        let mut watch = Watch::default();
        assert!(watch.due(EVERY));
        assert!(!watch.set_in_front(false));
        // 89 reads of 20 seconds are under half an hour.
        for _ in 0..89 {
            assert!(watch.due(EVERY));
        }
        assert!(watch.reads());
        assert!(!watch.due(EVERY));
        assert!(!watch.reads());
        // Back in front: the missed read is made, and reads go on.
        assert!(watch.set_in_front(true));
        assert!(watch.reads());
        assert!(watch.due(EVERY));
        // Behind for a moment misses nothing.
        assert!(!watch.set_in_front(false));
        assert!(watch.due(EVERY));
        assert!(!watch.set_in_front(true));
    }
}
