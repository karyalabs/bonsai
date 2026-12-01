//! In-app updates from Bonsai's GitHub releases (CONTEXT.md: Updates).
//!
//! Bonsai checks the releases a little after launch and every few hours,
//! offers a newer version with its notes, and on Install downloads the
//! disk image, checks it against the release's manifest and signature
//! (see [`install`]), and swaps it in when Bonsai relaunches or quits.

pub mod install;
pub mod release;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use bonsai_providers::{HttpClient, Request};
use gpui_kit::{App, AppContext as _, Context, Entity, EventEmitter, Global, SharedString, Task};

use release::{Manifest, newer_releases, parse_manifest, parse_releases};
pub use release::{Release, Version};

/// Where releases are listed.
pub const RELEASES_API: &str = "https://api.github.com/repos/karyalabs/bonsai/releases?per_page=30";
/// The releases page, for people who'd rather download by hand.
pub const RELEASES_PAGE: &str = "https://github.com/karyalabs/bonsai/releases";
/// Where to report a problem.
pub const NEW_ISSUE_PAGE: &str = "https://github.com/karyalabs/bonsai/issues/new";
pub const REPOSITORY_PAGE: &str = "https://github.com/karyalabs/bonsai";

/// The first automatic check waits this long after launch, so it never
/// competes with opening repositories.
const FIRST_CHECK: Duration = Duration::from_secs(8);
/// Automatic checks repeat this often.
const CHECK_EVERY: Duration = Duration::from_hours(6);

/// This build's notes, from the changelog it was built with.
pub const CHANGELOG: &str = include_str!("../../../../CHANGELOG.md");

/// A newer version Bonsai can install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub current: Version,
    /// Every release newer than this one, newest first.
    pub releases: Vec<Release>,
    /// Their notes, newest first.
    pub notes: SharedString,
}

impl Offer {
    #[must_use]
    pub fn latest(&self) -> &Release {
        &self.releases[0]
    }

    #[must_use]
    pub fn version(&self) -> &Version {
        &self.latest().version
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Not checked yet.
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading {
        received: u64,
        total: u64,
    },
    Verifying,
    /// Downloaded and checked; installs on relaunch or quit.
    Ready,
    Failed(SharedString),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdaterEvent {
    /// A check finished. `manual` is true when someone asked for it.
    Checked {
        manual: bool,
    },
    /// The update is downloaded and checked.
    Ready,
    Failed {
        manual: bool,
    },
}

pub struct Updater {
    client: Arc<dyn HttpClient>,
    current: Version,
    status: Status,
    offer: Option<Offer>,
    /// The check someone asked for, so its result is shown even when it's
    /// "up to date".
    manual: bool,
    last_check: Option<Instant>,
    staged: Option<PathBuf>,
    /// Relaunch as soon as the update is ready.
    relaunch_when_ready: bool,
    dir: PathBuf,
    task: Option<Task<()>>,
    schedule: Option<Task<()>>,
}

impl EventEmitter<UpdaterEvent> for Updater {}

struct GlobalUpdater(Entity<Updater>);

impl Global for GlobalUpdater {}

/// The app's updater, once [`install_global`] ran.
#[must_use]
pub fn get(cx: &App) -> Option<Entity<Updater>> {
    cx.try_global::<GlobalUpdater>().map(|g| g.0.clone())
}

/// Creates the updater and starts its automatic checks.
pub fn install_global(client: Arc<dyn HttpClient>, cx: &mut App) -> Entity<Updater> {
    let updater = cx.new(|cx| {
        let mut updater = Updater::new(client, Version::current(), install::updates_dir());
        updater.schedule(cx);
        updater
    });
    cx.set_global(GlobalUpdater(updater.clone()));
    updater
}

impl Updater {
    #[must_use]
    pub fn new(client: Arc<dyn HttpClient>, current: Version, dir: PathBuf) -> Self {
        Self {
            client,
            current,
            status: Status::Idle,
            offer: None,
            manual: false,
            last_check: None,
            staged: None,
            relaunch_when_ready: false,
            dir,
            task: None,
            schedule: None,
        }
    }

    #[must_use]
    pub fn status(&self) -> &Status {
        &self.status
    }

    #[must_use]
    pub fn offer(&self) -> Option<&Offer> {
        self.offer.as_ref()
    }

    #[must_use]
    pub fn current(&self) -> &Version {
        &self.current
    }

    /// Whether an update is on offer or under way, for the title bar.
    #[must_use]
    pub fn has_update(&self) -> bool {
        self.offer.is_some()
            && matches!(
                self.status,
                Status::Available
                    | Status::Downloading { .. }
                    | Status::Verifying
                    | Status::Ready
                    | Status::Failed(_)
            )
    }

    /// Why the update can't install itself here, if it can't; the sheet
    /// then offers the download page.
    #[must_use]
    pub fn in_place_blocker(&self) -> Option<String> {
        install::in_place_blocker(install::running_bundle().as_deref())
    }

    /// Download progress, 0 to 1.
    #[must_use]
    pub fn progress(&self) -> Option<f64> {
        match self.status {
            #[allow(clippy::cast_precision_loss)]
            Status::Downloading { received, total } if total > 0 => {
                Some((received as f64 / total as f64).clamp(0., 1.))
            }
            Status::Verifying | Status::Ready => Some(1.),
            _ => None,
        }
    }

    fn schedule(&mut self, cx: &mut Context<Self>) {
        self.schedule = Some(cx.spawn(async move |this, cx| {
            let mut wait = FIRST_CHECK;
            loop {
                cx.background_executor().timer(wait).await;
                wait = Duration::from_secs(60);
                let Ok(()) = this.update(cx, |this, cx| {
                    let due = this.last_check.is_none_or(|at| at.elapsed() >= CHECK_EVERY);
                    if due && crate::settings::get(cx).check_for_updates {
                        this.check(false, cx);
                    }
                }) else {
                    break;
                };
            }
        }));
    }

    /// Looks for a newer release. A manual check also reports "up to date"
    /// and ignores a skipped version.
    pub fn check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if matches!(
            self.status,
            Status::Checking | Status::Downloading { .. } | Status::Verifying | Status::Ready
        ) {
            if manual {
                self.manual = true;
                cx.emit(UpdaterEvent::Checked { manual: true });
            }
            return;
        }
        self.manual = manual;
        self.status = Status::Checking;
        self.last_check = Some(Instant::now());
        cx.notify();
        let client = self.client.clone();
        let current = self.current.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let found = find_offer(client.as_ref(), &current).await;
            let _ = this.update(cx, |this, cx| this.finish_check(found, cx));
        }));
    }

    fn finish_check(&mut self, found: Result<Option<Offer>, String>, cx: &mut Context<Self>) {
        let manual = std::mem::take(&mut self.manual);
        match found {
            Ok(Some(offer)) => {
                let skipped = crate::settings::get(cx).skipped_update;
                let skip = !manual && skipped.as_deref() == Some(&offer.version().to_string());
                if skip {
                    self.offer = None;
                    self.status = Status::UpToDate;
                } else {
                    self.offer = Some(offer);
                    self.status = Status::Available;
                }
                cx.emit(UpdaterEvent::Checked { manual });
            }
            Ok(None) => {
                self.offer = None;
                self.status = Status::UpToDate;
                cx.emit(UpdaterEvent::Checked { manual });
            }
            Err(error) => {
                // A quiet check that fails, say offline, tries again later
                // and says nothing.
                self.status = if manual {
                    Status::Failed(error.into())
                } else {
                    Status::Idle
                };
                if manual {
                    cx.emit(UpdaterEvent::Failed { manual });
                }
            }
        }
        cx.notify();
    }

    /// Remembers not to offer this version again on its own.
    pub fn skip(&mut self, cx: &mut Context<Self>) {
        if let Some(offer) = self.offer.take() {
            let version = offer.version().to_string();
            let _ = crate::settings::update(cx, |s| s.skipped_update = Some(version));
        }
        self.status = Status::UpToDate;
        cx.notify();
    }

    /// Downloads, checks and stages the update; `relaunch` restarts into
    /// it as soon as it's ready.
    pub fn install(&mut self, relaunch: bool, cx: &mut Context<Self>) {
        self.relaunch_when_ready |= relaunch;
        match self.status {
            Status::Ready => {
                if self.relaunch_when_ready {
                    self.relaunch(cx);
                }
                return;
            }
            Status::Downloading { .. } | Status::Verifying => return,
            _ => {}
        }
        let Some(offer) = self.offer.clone() else {
            return;
        };
        let latest = offer.latest().clone();
        let (Some(image), Some(manifest_asset)) = (latest.disk_image, latest.manifest) else {
            return;
        };
        let dir = self.dir.join(latest.version.to_string());
        let client = self.client.clone();
        self.status = Status::Downloading {
            received: 0,
            total: image.size,
        };
        cx.notify();
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = async {
                let response = client
                    .send(Request::get(&manifest_asset.url))
                    .await
                    .map_err(|e| format!("Bonsai couldn't download the release manifest: {e}"))?;
                if !response.is_success() {
                    return Err(format!(
                        "GitHub answered {} for the release manifest.",
                        response.status
                    ));
                }
                let manifest = parse_manifest(&String::from_utf8_lossy(&response.body))?;
                if Version::parse(&manifest.version).as_ref() != Some(&latest.version) {
                    return Err("The release manifest is for another version.".to_owned());
                }
                std::fs::create_dir_all(&dir)
                    .map_err(|e| format!("Bonsai couldn't make {}: {e}", dir.display()))?;
                let dmg = dir.join(release::DISK_IMAGE);
                download(&image.url, &dmg, manifest.archive_size, &this, cx).await?;
                Ok::<_, String>((manifest, dmg))
            }
            .await;
            let (manifest, dmg) = match result {
                Ok(done) => done,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| this.fail(error, cx));
                    return;
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.status = Status::Verifying;
                cx.notify();
            });
            let staged = cx
                .background_spawn(async move { verify_and_stage(&dmg, &manifest, &dir) })
                .await;
            let _ = this.update(cx, |this, cx| match staged {
                Ok(app) => {
                    this.staged = Some(app);
                    this.status = Status::Ready;
                    cx.emit(UpdaterEvent::Ready);
                    cx.notify();
                    if this.relaunch_when_ready {
                        this.relaunch(cx);
                    }
                }
                Err(error) => this.fail(error, cx),
            });
        }));
    }

    fn fail(&mut self, error: String, cx: &mut Context<Self>) {
        self.relaunch_when_ready = false;
        self.status = Status::Failed(error.into());
        cx.emit(UpdaterEvent::Failed { manual: true });
        cx.notify();
    }

    /// Swaps in the staged update and starts it.
    pub fn relaunch(&mut self, cx: &mut Context<Self>) {
        if self.start_swap(true) {
            cx.quit();
        } else {
            self.fail(
                "Bonsai couldn't start the update. Download it from the releases page instead."
                    .to_owned(),
                cx,
            );
        }
    }

    /// Installs a staged update as Bonsai quits, without reopening it.
    /// Returns whether one was started.
    pub fn install_on_quit(&mut self) -> bool {
        self.status == Status::Ready && self.start_swap(false)
    }

    fn start_swap(&mut self, relaunch: bool) -> bool {
        let (Some(app), Some(staged)) = (install::running_bundle(), self.staged.clone()) else {
            return false;
        };
        install::launch_swap(&app, &staged, relaunch).is_ok()
    }

    #[cfg(test)]
    pub fn set_status(&mut self, status: Status, offer: Option<Offer>) {
        self.status = status;
        self.offer = offer;
    }
}

/// Asks GitHub for releases and returns the newer ones, if any.
pub async fn find_offer(
    client: &dyn HttpClient,
    current: &Version,
) -> Result<Option<Offer>, String> {
    let request = Request::get(RELEASES_API)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "Bonsai");
    let response = client
        .send(request)
        .await
        .map_err(|e| format!("Bonsai couldn't reach GitHub to check for updates: {e}"))?;
    if !response.is_success() {
        return Err(format!(
            "GitHub answered {} when Bonsai checked for updates.",
            response.status
        ));
    }
    let releases = parse_releases(&response.body)?;
    let newer = newer_releases(&releases, current);
    if newer.is_empty() {
        return Ok(None);
    }
    Ok(Some(Offer {
        current: current.clone(),
        notes: release::combined_notes(&newer).into(),
        releases: newer,
    }))
}

/// Downloads `url` to `dest` with the system curl, reporting progress to
/// the updater as the file grows.
async fn download(
    url: &str,
    dest: &Path,
    total: u64,
    this: &gpui_kit::WeakEntity<Updater>,
    cx: &mut gpui_kit::AsyncApp,
) -> Result<(), String> {
    let partial = dest.with_extension("dmg.part");
    let _ = std::fs::remove_file(&partial);
    let curl = if cfg!(target_os = "macos") {
        "/usr/bin/curl"
    } else {
        "curl"
    };
    let mut child = std::process::Command::new(curl)
        .args(["--silent", "--show-error", "--fail", "--location"])
        .args(["--proto", "=https", "--max-redirs", "5", "--output"])
        .arg(&partial)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl could not start: {e}"))?;
    loop {
        cx.background_executor()
            .timer(Duration::from_millis(200))
            .await;
        let received = std::fs::metadata(&partial).map_or(0, |m| m.len());
        let alive = this
            .update(cx, |this, cx| {
                if matches!(this.status, Status::Downloading { .. }) {
                    this.status = Status::Downloading { received, total };
                    cx.notify();
                }
            })
            .is_ok();
        if !alive {
            let _ = child.kill();
            return Err("Bonsai stopped the download.".to_owned());
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => {
                let mut message = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    use std::io::Read as _;
                    let _ = stderr.read_to_string(&mut message);
                }
                let message = message.trim().trim_start_matches("curl: ").to_owned();
                return Err(format!("The download failed: {message}"));
            }
            Ok(None) => {}
            Err(error) => return Err(format!("The download failed: {error}")),
        }
    }
    std::fs::rename(&partial, dest).map_err(|e| format!("Bonsai couldn't save the download: {e}"))
}

fn verify_and_stage(dmg: &Path, manifest: &Manifest, dir: &Path) -> Result<PathBuf, String> {
    install::verify_archive(dmg, manifest)?;
    let running = install::running_bundle();
    if let Some(blocker) = install::in_place_blocker(running.as_deref()) {
        return Err(blocker);
    }
    let team = running.as_deref().and_then(install::team_identifier);
    let staged = install::stage(dmg, manifest, team.as_deref(), dir)?;
    let _ = std::fs::remove_file(dmg);
    Ok(staged)
}

/// What's new since `since`, from this build's changelog: shown once after
/// Bonsai updates itself.
#[must_use]
pub fn whats_new(since: Option<&Version>) -> String {
    release::changelog_between(CHANGELOG, since, &Version::current())
}

#[cfg(test)]
mod tests {
    use bonsai_providers::{BoxFuture, Response};
    use gpui_kit::TestAppContext;

    use super::*;

    struct Fixed(&'static str);

    impl HttpClient for Fixed {
        fn send(&self, _: Request) -> BoxFuture<'_, Result<Response, String>> {
            let body = self.0.as_bytes().to_vec();
            Box::pin(async move {
                Ok(Response {
                    status: 200,
                    headers: Vec::new(),
                    body,
                })
            })
        }
    }

    const RELEASES: &str = r#"[
      {"tag_name":"v0.27.0","body":"New things.","html_url":"https://x","assets":[
        {"name":"Bonsai.dmg","browser_download_url":"https://x/27.dmg","size":20},
        {"name":"Bonsai.release.plist","browser_download_url":"https://x/27.plist","size":1}]},
      {"tag_name":"v0.26.0","body":"Old.","assets":[
        {"name":"Bonsai.dmg","browser_download_url":"https://x/26.dmg","size":20},
        {"name":"Bonsai.release.plist","browser_download_url":"https://x/26.plist","size":1}]}
    ]"#;

    fn updater(cx: &mut TestAppContext, current: &str) -> Entity<Updater> {
        cx.update(|cx| {
            crate::settings::install(crate::settings::Settings::default(), None, cx);
        });
        let current = Version::parse(current).unwrap();
        cx.new(|_| Updater::new(Arc::new(Fixed(RELEASES)), current, PathBuf::from("/tmp")))
    }

    #[gpui_kit::test]
    fn a_check_finds_a_newer_release(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let updater = updater(cx, "0.26.0");
        updater.update(cx, |u, cx| u.check(false, cx));
        cx.run_until_parked();
        updater.read_with(cx, |u, _| {
            assert_eq!(u.status(), &Status::Available);
            assert!(u.has_update());
            let offer = u.offer().unwrap();
            assert_eq!(offer.version().to_string(), "0.27.0");
            assert_eq!(offer.notes.as_ref(), "New things.");
        });
    }

    #[gpui_kit::test]
    fn the_latest_version_is_up_to_date(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let updater = updater(cx, "0.27.0");
        updater.update(cx, |u, cx| u.check(true, cx));
        cx.run_until_parked();
        updater.read_with(cx, |u, _| {
            assert_eq!(u.status(), &Status::UpToDate);
            assert!(!u.has_update());
        });
    }

    #[gpui_kit::test]
    fn a_skipped_version_is_offered_only_when_asked(cx: &mut TestAppContext) {
        cx.update(crate::ui::theme::init);
        let updater = updater(cx, "0.26.0");
        updater.update(cx, |u, cx| u.check(false, cx));
        cx.run_until_parked();
        updater.update(cx, Updater::skip);
        cx.update(|cx| {
            assert_eq!(
                crate::settings::get(cx).skipped_update.as_deref(),
                Some("0.27.0")
            );
        });
        updater.update(cx, |u, cx| u.check(false, cx));
        cx.run_until_parked();
        updater.read_with(cx, |u, _| assert_eq!(u.status(), &Status::UpToDate));
        updater.update(cx, |u, cx| u.check(true, cx));
        cx.run_until_parked();
        updater.read_with(cx, |u, _| assert_eq!(u.status(), &Status::Available));
    }

    #[test]
    fn whats_new_covers_this_build() {
        assert!(whats_new(None).starts_with(&format!("## Bonsai {}", Version::current())));
    }
}
