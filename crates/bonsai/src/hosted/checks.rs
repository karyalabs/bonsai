//! A pull request's checks: reading them, polling while they run, rerunning
//! failed ones, and how a set of checks is summed up and shown.

use std::time::Duration;

use bonsai_providers::{Check, CheckState};
use gpui_icons::LucideIcon;
use gpui_kit::{App, Context, SharedString};

use crate::ui::theme::UiTheme;

use super::{HostedView, fresh, watch::epoch_now};

/// How often running checks are read again.
pub(super) const CHECKS_POLL: Duration = Duration::from_secs(20);

/// How often a pull request's merge is asked about while its checks run
/// and none of them has changed: a review or a moved base can change it
/// too. On GitHub each ask is a GraphQL query, which is never answered
/// "not modified" and costs a point of the hour's 5,000, so it isn't
/// asked with every read of the checks.
pub(super) const READINESS_EVERY: Duration = Duration::from_mins(5);

/// How long after starting checks again they are read, so the host has
/// queued them by then.
pub(super) const RERUN_SETTLE: Duration = Duration::from_secs(3);

/// How long after that read they are read again, and again, while the
/// host still lists none as running: it may queue them later than that,
/// and checks of which none runs aren't read again by themselves.
pub(crate) const RERUN_AGAIN: [Duration; 3] = [
    Duration::from_secs(6),
    Duration::from_secs(12),
    Duration::from_secs(24),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checks {
    Loading,
    Loaded(Vec<Check>),
    Failed(SharedString),
}

/// One line for a set of checks, and the state it stands for: any failure,
/// else anything pending, else success.
pub(crate) fn checks_summary(checks: &[Check]) -> (CheckState, String) {
    let count = |state| checks.iter().filter(|c| c.state == state).count();
    let (failed, pending, passed) = (
        count(CheckState::Failure),
        count(CheckState::Pending),
        count(CheckState::Success),
    );
    let checks_word = |n: usize| if n == 1 { "check" } else { "checks" };
    if failed > 0 {
        (
            CheckState::Failure,
            format!("{failed} failing {}", checks_word(failed)),
        )
    } else if pending > 0 {
        (
            CheckState::Pending,
            format!("{pending} {} running", checks_word(pending)),
        )
    } else if passed > 0 {
        (CheckState::Success, "All checks passed".to_owned())
    } else if count(CheckState::Manual) > 0 {
        let manual = count(CheckState::Manual);
        (
            CheckState::Manual,
            format!("{manual} {} waiting to be run by hand", checks_word(manual)),
        )
    } else {
        (CheckState::Skipped, "All checks skipped".to_owned())
    }
}

/// What a click on a check opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckTarget {
    /// Its run in CI Runs, with its job's log: a check of the host's
    /// own CI.
    Run {
        run: u64,
        job: crate::runs_view::JobPick,
        url: Option<String>,
    },
    /// Its page, in the browser: a status another service posted, whose
    /// run Bonsai can't read.
    Browser(String),
    /// Nothing: it has no page.
    Nothing,
}

impl CheckTarget {
    /// `check`'s, on a host whose CI runs Bonsai lists, or not.
    #[must_use]
    pub fn of(check: &Check, lists_runs: bool) -> Self {
        match (check.run.filter(|_| lists_runs), &check.url) {
            (Some(run), url) => Self::Run {
                run,
                job: crate::runs_view::JobPick {
                    id: check.job.clone(),
                    name: check.name.clone(),
                    url: url.clone(),
                },
                url: url.clone(),
            },
            (None, Some(url)) => Self::Browser(url.clone()),
            (None, None) => Self::Nothing,
        }
    }
}

pub(crate) fn check_icon(state: CheckState) -> LucideIcon {
    match state {
        CheckState::Success => LucideIcon::CircleCheck,
        CheckState::Failure => LucideIcon::CircleX,
        CheckState::Pending => LucideIcon::CircleDashed,
        CheckState::Skipped => LucideIcon::CircleMinus,
        CheckState::Manual => LucideIcon::CirclePlay,
    }
}

pub(crate) fn check_color(state: CheckState, cx: &App) -> gpui_kit::Hsla {
    let c = &UiTheme::read(cx).colors;
    match state {
        CheckState::Success => c.success,
        CheckState::Failure => c.destructive,
        CheckState::Pending => c.warning,
        CheckState::Skipped => c.muted_foreground,
        CheckState::Manual => c.info,
    }
    .into()
}

impl HostedView {
    /// A pull request's CI checks, if they have been asked for.
    #[must_use]
    pub fn checks(&self, number: u64) -> Option<&Checks> {
        self.checks.get(&number)
    }

    /// Why the checks shown for pull request `number` couldn't be read
    /// again, when they couldn't: they stay, as they were last read.
    #[must_use]
    pub fn checks_stale(&self, number: u64) -> Option<&str> {
        self.checks_stale.get(&number).map(SharedString::as_ref)
    }

    /// Loads the selected pull request's checks the first time it is shown.
    pub(super) fn load_checks(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        let Some(sha) = item.pull.as_ref().and_then(|p| p.head_sha.clone()) else {
            return;
        };
        let stamp = self.stamp(item);
        if self.checks.contains_key(&number) && self.is_fresh(number, fresh::Part::Checks, &stamp) {
            // Checks left running are read again as they show again:
            // after another pull request, another screen or tab, or a
            // long while behind other windows.
            if self.checks_watched != Some(number)
                && self.checks_watch.reads()
                && self.checks_running(number)
            {
                // Another pull request's wait for its next read is over:
                // only this one's read stays, so it isn't read twice.
                self.checks_poll = None;
                if let Some(left) = self.checks_watch.held(cx.background_executor().now()) {
                    // A read that failed said to wait: what's left of it.
                    self.poll_checks(number, sha, left, cx);
                } else {
                    self.checks_watch.succeeded();
                    self.checks_watched = Some(number);
                    self.fetch_checks(number, sha, cx);
                }
            }
            return;
        }
        self.reading(number, fresh::Part::Checks, stamp);
        // Checks already shown stay until the new ones are in.
        if !matches!(self.checks.get(&number), Some(Checks::Loaded(_))) {
            self.checks.insert(number, Checks::Loading);
        }
        // Asked for anew: reads that failed before don't hold this one up,
        // and another pull request's wait for its next is over.
        self.checks_watch.succeeded();
        if let Some(waiting) = self.checks_watched.filter(|watched| *watched != number) {
            self.forget_restarted(waiting);
        }
        self.checks_poll = None;
        self.checks_watched = Some(number);
        self.fetch_checks(number, sha, cx);
    }

    /// Checks started again on pull request `number` are no longer
    /// followed until the host lists them as running: it isn't shown, or
    /// its head moved on. Before, the follow-up reads waited, and came
    /// with whatever next read its checks.
    fn forget_restarted(&mut self, number: u64) {
        self.checks_restarted = self
            .checks_restarted
            .take()
            .filter(|(restarted, ..)| *restarted != number);
    }

    /// Whether some of the checks shown for pull request `number` are
    /// still running.
    pub(super) fn checks_running(&self, number: u64) -> bool {
        matches!(self.checks.get(&number), Some(Checks::Loaded(checks))
            if checks.iter().any(|c| c.state == CheckState::Pending))
    }

    /// Reads a pull request's checks, and again every little while as long
    /// as some are running and it is still shown: see [`super::watch::Watch`].
    fn fetch_checks(&mut self, number: u64, sha: String, cx: &mut Context<Self>) {
        let Ok((target, api, provider)) = self.session() else {
            return;
        };
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = provider
                .pull_checks(&api, &target.full_name, number, &sha)
                .await;
            let _ = this.update(cx, |this, cx| {
                // The head moved on meanwhile: these are another commit's
                // checks, and the new head's are read on their own.
                if this.head_of(number).is_some_and(|head| head != sha) {
                    this.forget_restarted(number);
                    return;
                }
                let watched = this.checks_watched == Some(number);
                // Reading again helps after the network's or the host's
                // trouble, later each time; not a sign-in that expired.
                let again = match &result {
                    Ok(_) => {
                        if watched {
                            this.checks_watch.succeeded();
                        }
                        true
                    }
                    Err(error) => {
                        !watched
                            || this.checks_watch.failed(
                                error,
                                CHECKS_POLL,
                                epoch_now(),
                                cx.background_executor().now(),
                            )
                    }
                };
                // Checks that came out otherwise than they were shown may
                // have changed what the host says about the merge.
                let changed = matches!(
                    (&result, this.checks.get(&number)),
                    (Ok(now), Some(Checks::Loaded(were))) if now != were
                );
                // Checks already shown stay when reading them again fails,
                // and say they weren't updated.
                let shown = matches!(this.checks.get(&number), Some(Checks::Loaded(_)));
                match &result {
                    Err(error) if shown => {
                        this.checks_stale.insert(number, error.to_string().into());
                    }
                    _ => {
                        this.checks_stale.remove(&number);
                    }
                }
                if !(result.is_err() && shown) {
                    this.checks.insert(
                        number,
                        match result {
                            Ok(checks) => Checks::Loaded(checks),
                            Err(error) => Checks::Failed(error.to_string().into()),
                        },
                    );
                }
                if !watched {
                    cx.notify();
                    return;
                }
                // The merge is asked about with the checks only when they
                // changed, or it hasn't been for a while.
                if this.shown
                    && this.selected == Some(number)
                    && this.readiness.contains_key(&number)
                    && (changed
                        || this.readiness_asked.is_none_or(|(asked, at)| {
                            asked != number
                                || cx.background_executor().now().saturating_duration_since(at)
                                    >= READINESS_EVERY
                        }))
                {
                    this.fetch_readiness(number, cx);
                }
                let showing = this.shown && this.selected == Some(number);
                // Started again from here, and not listed as running yet.
                // Only the commit whose checks were started: a newer head's
                // weren't.
                let awaited = this
                    .checks_restarted
                    .as_ref()
                    .filter(|(restarted, of, _)| *restarted == number && *of == sha)
                    .and_then(|(.., read)| RERUN_AGAIN.get(*read).copied());
                if this.checks_running(number) || !showing || awaited.is_none() {
                    this.forget_restarted(number);
                }
                if again && showing && this.checks_running(number) {
                    let wait = this.checks_watch.wait(CHECKS_POLL);
                    this.poll_checks(number, sha, wait, cx);
                } else if again
                    && showing
                    && let Some(wait) = awaited
                {
                    if let Some((.., read)) = &mut this.checks_restarted {
                        *read += 1;
                    }
                    this.poll_checks(number, sha, wait, cx);
                } else if again {
                    // Done, or not shown: read as they next show.
                    this.checks_watched = None;
                }
                cx.notify();
            });
        }));
    }

    fn poll_checks(&mut self, number: u64, sha: String, after: Duration, cx: &mut Context<Self>) {
        self.checks_watched = Some(number);
        self.checks_poll = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            let _ = this.update(cx, |this, cx| {
                if this.checks_watched != Some(number) {
                    return;
                }
                if !this.shown || this.selected != Some(number) || !this.checks_watch.due(after) {
                    this.checks_watched = None;
                    this.forget_restarted(number);
                    return;
                }
                this.fetch_checks(number, sha, cx);
            });
        }));
    }

    /// Whether the view shows: the checks of a pull request are read
    /// again every little while only while it does.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        if shown {
            // Checks left running are read as the view draws.
            cx.notify();
        } else {
            self.checks_poll = None;
            self.checks_watched = None;
            self.checks_restarted = None;
            self.unfollow_queue();
            // A list that couldn't be read is read as it shows again.
            self.list_retry = None;
        }
    }

    /// The window came to the front or went behind others: checks that
    /// were running when reads stopped are read now.
    pub fn set_in_front(&mut self, in_front: bool, cx: &mut Context<Self>) {
        if self.checks_watch.set_in_front(in_front) {
            cx.notify();
        }
        // So is a queued pull request left unasked about.
        if self.queue_watch.set_in_front(in_front) {
            cx.notify();
        }
        // A list that couldn't be read while long behind is read as the
        // window comes back.
        if self.list_watch.set_in_front(in_front) && self.shown && !self.loading {
            self.read_unread_list(cx);
        }
        // And a conversation, or where the reviews stand, that couldn't
        // be read: read as the item draws.
        let now = cx.background_executor().now();
        let conversation = self.conversation_retries.set_in_front(in_front, now);
        let reviews = self.reviewer_retries.set_in_front(in_front, now);
        // And its line comments.
        let threads = self.thread_retries.set_in_front(in_front, now);
        if conversation || reviews || threads {
            cx.notify();
        }
    }

    /// What a click on `check` opens: see [`CheckTarget`].
    #[must_use]
    pub fn check_target(&self, check: &Check) -> CheckTarget {
        let lists_runs = self
            .session()
            .is_ok_and(|(_, _, provider)| provider.can_list_runs());
        CheckTarget::of(check, lists_runs)
    }

    /// Opens check `index` of the selected pull request: its run in CI
    /// Runs when Bonsai knows it, else its page in the browser.
    pub fn open_check(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(number) = self.selected else {
            return;
        };
        let Some(Checks::Loaded(checks)) = self.checks.get(&number) else {
            return;
        };
        let Some(check) = checks.get(index) else {
            return;
        };
        match self.check_target(check) {
            CheckTarget::Run { run, job, url } => {
                cx.emit(super::HostedEvent::ShowCiRun { run, job, url });
            }
            CheckTarget::Browser(url) => cx.open_url(&url),
            CheckTarget::Nothing => {}
        }
    }

    /// Whether the selected pull request's host can start failed checks
    /// again.
    pub(crate) fn can_rerun_checks(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_rerun_checks())
    }

    /// What the button that starts failed checks again says on the
    /// selected pull request's host: Bitbucket starts whole pipelines.
    #[must_use]
    pub fn rerun_checks_label(&self) -> &'static str {
        self.session()
            .map_or("Re-run Failed Jobs", |(_, _, provider)| {
                provider.rerun_checks_label()
            })
    }

    /// Starts the selected pull request's failed checks again, then reads
    /// them once the host has queued them.
    pub fn rerun_failed_checks(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected() else {
            return;
        };
        let number = item.number;
        let Some(sha) = item.pull.as_ref().and_then(|p| p.head_sha.clone()) else {
            return;
        };
        if self.rerunning.is_some() {
            return;
        }
        let (target, api, provider) = match self.session() {
            Ok(session) => session,
            Err(error) => {
                self.action_error = Some((number, error));
                cx.notify();
                return;
            }
        };
        self.rerunning = Some(number);
        self.action_error = None;
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            // The pull request's own checks: Azure DevOps builds its
            // merge, which the head commit's checks don't hold.
            let result = provider
                .rerun_failed_pull_checks(&api, &target.full_name, number, &sha)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.rerunning = None;
                // Some started and some didn't: the ones that did are
                // read as they start, under what stopped the rest.
                let started = match &result {
                    Ok(_) => true,
                    Err(error) => error.runs_started() > 0,
                };
                if let Err(error) = result {
                    this.action_error = Some((number, error.to_string().into()));
                }
                if started {
                    this.checks_restarted = Some((number, sha.clone(), 0));
                    this.poll_checks(number, sha, RERUN_SETTLE, cx);
                }
                cx.notify();
            });
        }));
    }
}
