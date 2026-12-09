//! A pull request's checks: reading them, polling while they run, rerunning
//! failed ones, and how a set of checks is summed up and shown.

use std::time::Duration;

use bonsai_providers::{Check, CheckState};
use gpui_icons::LucideIcon;
use gpui_kit::{App, Context, SharedString};

use crate::ui::theme::UiTheme;

use super::{HostedView, fresh};

/// How often running checks are read again.
const CHECKS_POLL: Duration = Duration::from_secs(20);

/// How long after starting checks again they are read, so the host has
/// queued them by then.
pub(super) const RERUN_SETTLE: Duration = Duration::from_secs(3);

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
            return;
        }
        self.reading(number, fresh::Part::Checks, stamp);
        // Checks already shown stay until the new ones are in.
        if !matches!(self.checks.get(&number), Some(Checks::Loaded(_))) {
            self.checks.insert(number, Checks::Loading);
        }
        self.fetch_checks(number, sha, cx);
    }

    /// Reads a pull request's checks, and again every little while as long
    /// as some are running and it is still selected.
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
                    return;
                }
                // Checks already shown stay when reading them again fails.
                if result.is_err() && matches!(this.checks.get(&number), Some(Checks::Loaded(_))) {
                    return;
                }
                let running = result
                    .as_ref()
                    .is_ok_and(|checks| checks.iter().any(|c| c.state == CheckState::Pending));
                this.checks.insert(
                    number,
                    match result {
                        Ok(checks) => Checks::Loaded(checks),
                        Err(error) => Checks::Failed(error.to_string().into()),
                    },
                );
                if running && this.selected == Some(number) {
                    this.poll_checks(number, sha, CHECKS_POLL, cx);
                }
                cx.notify();
            });
        }));
    }

    fn poll_checks(&mut self, number: u64, sha: String, after: Duration, cx: &mut Context<Self>) {
        self.checks_poll = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            let _ = this.update(cx, |this, cx| {
                if this.selected == Some(number) {
                    this.fetch_checks(number, sha, cx);
                    if this.readiness.contains_key(&number) {
                        this.fetch_readiness(number, cx);
                    }
                }
            });
        }));
    }

    /// Whether the selected pull request's host can start failed checks
    /// again.
    pub(super) fn can_rerun_checks(&self) -> bool {
        self.session()
            .is_ok_and(|(_, _, provider)| provider.can_rerun_checks())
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
            let result = provider
                .rerun_failed_checks(&api, &target.full_name, &sha)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.rerunning = None;
                match result {
                    Ok(_) => this.poll_checks(number, sha, RERUN_SETTLE, cx),
                    Err(error) => this.action_error = Some((number, error.to_string().into())),
                }
                cx.notify();
            });
        }));
    }
}
