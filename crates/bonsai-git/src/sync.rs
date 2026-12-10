//! Fetch, pull and push, and managing remotes (CONTEXT.md: Remote, Sync).

use std::{ffi::OsString, path::Path, sync::Arc};

use crate::{CancelToken, CloneProgress, Error, GitCommand, Repository, Result, branch::short_ref};

/// How `pull` combines the upstream's commits with the current branch's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PullMode {
    #[default]
    Merge,
    Rebase,
    /// Only fast-forward; fails when the branches diverged.
    FastForwardOnly,
}

/// The stash message for changes put aside during a pull.
const PULL_STASH: &str = "Saved before pull";

const PUT_ASIDE_NOTE: &str =
    "Your uncommitted changes wait in the stash \"Saved before pull\"; apply it once you're done.";

/// Why Git refused a push or pull, with what to do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncFailure {
    /// The remote has commits the local branch lacks.
    Rejected,
    /// A force push with lease found the remote moved since the last fetch.
    StaleLease,
    /// A server-side hook or branch protection refused the push.
    RemoteRejected,
    /// The branches diverged and only a fast-forward was allowed.
    Diverged,
    /// A force push stopped because the remote branch has commits this
    /// branch never took in, though they were fetched.
    NotIncluded,
    /// The current branch has no upstream to pull from.
    NoUpstream,
    /// A pull stopped on conflicting changes, which wait in Changes.
    Conflicts,
    /// The remote doesn't accept push options.
    NoPushOptions,
    /// Commits being pushed point at submodule commits no remote has.
    SubmodulesNotPushed,
}

impl SyncFailure {
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::Rejected => {
                "The remote has commits you don't have yet. Pull first, then push again."
            }
            Self::StaleLease => {
                "The remote branch changed since your last fetch, so the force push was stopped to keep someone else's work. Fetch and look at the new commits first."
            }
            Self::NotIncluded => {
                "The remote branch has commits your branch never took in, so the force push was stopped to keep them. Pull them in first, or overwrite them on purpose."
            }
            Self::RemoteRejected => {
                "The server refused the push, usually because of branch protection or a server hook. Its message is below."
            }
            Self::Diverged => {
                "Your branch and its upstream both have new commits. Pull with merge or rebase to combine them."
            }
            Self::NoUpstream => {
                "This branch doesn't track a remote branch yet. Publish it, or set its upstream."
            }
            Self::Conflicts => {
                "Pulled, but some files changed on both sides. Choose what to keep in Changes, then continue."
            }
            Self::SubmodulesNotPushed => {
                "This push points to submodule commits that aren't on the submodule's remote yet, so nobody else could check them out. Nothing was pushed. Push the submodules first."
            }
            Self::NoPushOptions => {
                "This remote doesn't accept push options, so nothing was pushed. Push without them, or ask whoever runs the server to turn on receive.advertisePushOptions."
            }
        }
    }

    /// Recognizes Git's output; conflicts are reported on stdout, so pass
    /// both streams.
    pub(crate) fn classify(stderr: &str) -> Option<Self> {
        if stderr.contains("does not support push options") {
            Some(Self::NoPushOptions)
        } else if stderr.contains("not be found on any remote") {
            Some(Self::SubmodulesNotPushed)
        } else if stderr.contains("(remote ref updated since checkout)") {
            Some(Self::NotIncluded)
        } else if stderr.contains("(stale info)") {
            Some(Self::StaleLease)
        } else if stderr.contains("[remote rejected]") || stderr.contains("hook declined") {
            Some(Self::RemoteRejected)
        } else if stderr.contains("(non-fast-forward)") || stderr.contains("(fetch first)") {
            Some(Self::Rejected)
        } else if stderr.contains("Not possible to fast-forward") {
            Some(Self::Diverged)
        } else if stderr.contains("There is no tracking information") {
            Some(Self::NoUpstream)
        } else if stderr.contains("CONFLICT (") || stderr.contains("could not apply") {
            Some(Self::Conflicts)
        } else {
            None
        }
    }
}

impl Error {
    /// The recognized reason a fetch, pull or push was refused.
    #[must_use]
    pub fn sync_failure(&self) -> Option<SyncFailure> {
        match self {
            Self::Failed { record } => {
                SyncFailure::classify(&format!("{}\n{}", record.stderr, record.stdout))
            }
            Self::Refused(message) if message == SyncFailure::NotIncluded.message() => {
                Some(SyncFailure::NotIncluded)
            }
            _ => None,
        }
    }
}

/// What to push where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushRequest {
    pub remote: String,
    /// The local branch.
    pub branch: String,
    /// The branch name on the remote; the local name when `None`.
    pub remote_branch: Option<String>,
    /// Make the remote branch the local branch's upstream (publishing it).
    pub set_upstream: bool,
    /// Force with a lease, and only when the branch (or an earlier version
    /// of it in its reflog) took in the remote branch's commits, so a
    /// background fetch can't make Bonsai drop someone else's work. Bonsai
    /// has no plain force push.
    pub force: bool,
    /// Overwrite the remote branch only while it is at exactly this commit,
    /// even if the branch never took it in: the user saw what gets lost.
    pub overwrite: Option<String>,
    /// Push options for the server, such as GitLab's `ci.skip` or
    /// `merge_request.create`, each sent with `--push-option`.
    pub options: Vec<String>,
    /// Push even if it points at submodule commits no remote has, after
    /// the user chose to.
    pub skip_submodule_check: bool,
}

impl PushRequest {
    #[must_use]
    pub fn new(remote: impl Into<String>, branch: impl Into<String>) -> Self {
        Self {
            remote: remote.into(),
            branch: branch.into(),
            remote_branch: None,
            set_upstream: false,
            force: false,
            overwrite: None,
            options: Vec::new(),
            skip_submodule_check: false,
        }
    }

    #[must_use]
    pub fn to_branch(mut self, remote_branch: impl Into<String>) -> Self {
        self.remote_branch = Some(remote_branch.into());
        self
    }

    #[must_use]
    pub fn set_upstream(mut self) -> Self {
        self.set_upstream = true;
        self
    }

    #[must_use]
    pub fn force_with_lease(mut self) -> Self {
        self.force = true;
        self
    }

    /// Sends `options` to the server with the push.
    /// Push without stopping for submodule commits no remote has.
    #[must_use]
    pub fn skipping_submodule_check(mut self) -> Self {
        self.skip_submodule_check = true;
        self
    }

    #[must_use]
    pub fn with_options(mut self, options: Vec<String>) -> Self {
        self.options = options;
        self
    }

    /// Force push over the remote branch while it is at `oid`, dropping
    /// its commits this branch doesn't have.
    #[must_use]
    pub fn overwriting(mut self, oid: impl Into<String>) -> Self {
        self.force = true;
        self.overwrite = Some(oid.into());
        self
    }
}

/// A remote branch to move from its pre-purge commit to the rewritten one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RewrittenBranch {
    /// The branch name on the remote.
    pub name: String,
    pub old: String,
    pub new: String,
}

/// How a refusal to push a submodule's commits starts, so the app can
/// offer to push without them.
pub const SUBMODULE_PUSH_REFUSED: &str = "The submodules weren't pushed, so nothing was.";

/// Progress callback for network operations.
pub type Progress = Arc<dyn Fn(CloneProgress) + Send + Sync>;

pub(crate) fn with_progress(
    mut command: GitCommand,
    progress: Option<Progress>,
    cancel: Option<CancelToken>,
) -> GitCommand {
    if let Some(progress) = progress {
        command = command.on_stderr(move |line| {
            if let Some(update) = CloneProgress::parse(line) {
                progress(update);
            }
        });
    }
    if let Some(cancel) = cancel {
        command = command.cancel(cancel);
    }
    command
}

/// Tags named per push or fetch, to stay under the argument limit.
const TAG_BATCH: usize = 200;

impl Repository {
    /// The `--force-with-lease` argument for force pushing `request` to
    /// `target`, pinned to the remote-tracking commit. Git's own
    /// `--force-if-includes` misfires on fresh clones, renamed upstreams and
    /// cleared reflogs, so Bonsai checks itself: the remote commit must be
    /// in the branch or in an earlier version of it from its reflog. With no
    /// reflog to tell, the lease alone protects unfetched work.
    fn lease(
        &self,
        request: &PushRequest,
        target: &str,
        cancel: Option<CancelToken>,
    ) -> Result<OsString> {
        if let Some(oid) = &request.overwrite {
            return Ok(format!("--force-with-lease=refs/heads/{target}:{oid}").into());
        }
        let git = self.git();
        let tracking = format!("refs/remotes/{}/{target}", request.remote);
        let Ok(found) = git.run(
            &git.command([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{tracking}^{{commit}}"),
            ])
            .cwd(self.root()),
        ) else {
            return self.lease_without_tracking(request, target, cancel);
        };
        let theirs = found.stdout_lossy().trim().to_owned();
        self.require_included(&request.branch, &theirs)?;
        Ok(format!("--force-with-lease=refs/heads/{target}:{theirs}").into())
    }

    /// The lease when there is no remote-tracking branch to pin it to, as
    /// for a remote whose fetch leaves this branch out: Git's own lease
    /// would then always call the push stale. Asks the remote where the
    /// branch is now, and pins the lease there once the branch took it in;
    /// a branch that isn't there yet must still be missing when the push
    /// lands.
    fn lease_without_tracking(
        &self,
        request: &PushRequest,
        target: &str,
        cancel: Option<CancelToken>,
    ) -> Result<OsString> {
        let git = self.git();
        let refname = format!("refs/heads/{target}");
        // Ask where the push goes: a remote's push URL, when it has one.
        let destination = git
            .run(
                &git.command(["remote", "get-url", "--push", "--", request.remote.as_str()])
                    .cwd(self.root()),
            )
            .ok()
            .and_then(|out| out.stdout_lossy().lines().next().map(str::to_owned))
            .unwrap_or_else(|| request.remote.clone());
        let network = |args: Vec<&str>| {
            git.run(&with_progress(
                git.command(args).cwd(self.root()),
                None,
                cancel.clone(),
            ))
        };
        let listed = network(vec![
            "ls-remote",
            "--",
            destination.as_str(),
            refname.as_str(),
        ])?
        .stdout_lossy();
        let theirs = listed.lines().find_map(|line| {
            let (oid, name) = line.split_once('\t')?;
            (name == refname).then(|| oid.to_owned())
        });
        let Some(theirs) = theirs else {
            return Ok(format!("--force-with-lease={refname}:").into());
        };
        let known = |git: &crate::Git| {
            git.run(
                &git.command(["cat-file", "-e", &format!("{theirs}^{{commit}}")])
                    .cwd(self.root()),
            )
            .is_ok()
        };
        if !known(git) {
            // Bring its commits in (into FETCH_HEAD only), so the check
            // below can tell whether the branch already has them.
            let _ = network(vec![
                "fetch",
                "-q",
                "--no-tags",
                "--no-write-fetch-head",
                "--",
                destination.as_str(),
                refname.as_str(),
            ]);
        }
        if !known(git) {
            return Err(Error::Refused(
                SyncFailure::NotIncluded.message().to_owned(),
            ));
        }
        // The lease is pinned to what was just read, so it can't stand in
        // for a missing reflog here: the branch itself must have it.
        let local = format!("refs/heads/{}", request.branch);
        let has_reflog = git
            .run(
                &git.command(["log", "-g", "-1", "--format=%H", &local])
                    .cwd(self.root()),
            )
            .is_ok_and(|out| !out.stdout_lossy().trim().is_empty());
        if has_reflog {
            self.require_included(&request.branch, &theirs)?;
        } else if git
            .run(
                &git.command(["merge-base", "--is-ancestor", &theirs, &local])
                    .cwd(self.root()),
            )
            .is_err()
        {
            return Err(Error::Refused(
                SyncFailure::NotIncluded.message().to_owned(),
            ));
        }
        Ok(format!("--force-with-lease={refname}:{theirs}").into())
    }

    /// Refuses unless `theirs` is in `branch` or in an earlier version of
    /// it from its reflog. With no reflog to tell, the lease alone guards.
    fn require_included(&self, branch: &str, theirs: &str) -> Result<()> {
        let git = self.git();
        let local = format!("refs/heads/{branch}");
        let versions = git
            .run(
                &git.command(["log", "-g", "--format=%H", &local])
                    .cwd(self.root()),
            )
            .map_or_default(|out| out.stdout_lossy());
        let mut seen = std::collections::HashSet::new();
        let mut stdin = format!("{theirs}\n^{local}\n");
        for version in versions.lines().filter(|l| !l.is_empty()) {
            if seen.insert(version) {
                stdin.push('^');
                stdin.push_str(version);
                stdin.push('\n');
            }
        }
        if !seen.is_empty() {
            let missing = git.run(
                &git.command(["rev-list", "--count", "--stdin"])
                    .cwd(self.root())
                    .stdin(stdin.into_bytes()),
            )?;
            if missing.stdout_lossy().trim() != "0" {
                return Err(Error::Refused(
                    SyncFailure::NotIncluded.message().to_owned(),
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn network(
        &self,
        args: Vec<OsString>,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let command = with_progress(self.git().command(args).cwd(self.root()), progress, cancel);
        self.git().run(&command)?;
        Ok(())
    }

    /// Fetches one remote, or every remote when `None`.
    pub fn fetch(
        &self,
        remote: Option<&str>,
        prune: bool,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let mut args: Vec<OsString> = vec!["fetch".into(), "--progress".into()];
        // A bundle remote's file may hold only new commits: pruning would
        // take away every branch an earlier bundle brought.
        let bundle = remote.is_some_and(|remote| {
            self.git()
                .run(
                    &self
                        .git()
                        .command(["config", "--bool", &format!("remote.{remote}.bonsaiBundle")])
                        .cwd(self.root()),
                )
                .is_ok_and(|out| out.stdout_lossy().trim() == "true")
        });
        if prune && !bundle {
            args.push("--prune".into());
        }
        match remote {
            Some(remote) => {
                args.push("--".into());
                args.push(remote.into());
            }
            None if prune => {
                // A bundle remote among them mustn't be pruned: fetch the
                // others together, pruning, then each bundle on its own.
                let (bundles, others) = self.fetch_all_remotes_split();
                if !bundles.is_empty() {
                    if !others.is_empty() {
                        let mut together = args.clone();
                        together.push("--multiple".into());
                        together.push("--".into());
                        together.extend(others.iter().map(OsString::from));
                        self.network(together, progress.clone(), cancel.clone())?;
                    }
                    for bundle in &bundles {
                        self.fetch(Some(bundle), true, progress.clone(), cancel.clone())?;
                    }
                    self.refresh_remote_heads(None, cancel);
                    return Ok(());
                }
                args.push("--all".into());
            }
            None => args.push("--all".into()),
        }
        self.network(args, progress, cancel.clone())?;
        if !bundle {
            self.refresh_remote_heads(remote, cancel);
        }
        Ok(())
    }

    /// The remotes `git fetch --all` would fetch (not `skipFetchAll`),
    /// split into bundle remotes and the rest.
    #[must_use]
    pub fn fetch_all_remotes_split(&self) -> (Vec<String>, Vec<String>) {
        let git = self.git();
        let read = |args: &[&str]| {
            git.run_unchecked(&git.command(args.iter().copied()).cwd(self.root()))
                .map_or_default(|output| output.stdout_lossy())
        };
        let flagged = |key: &str| -> Vec<String> {
            let pattern = format!("^remote\\..*\\.{key}$");
            read(&["config", "--bool", "--get-regexp", &pattern])
                .lines()
                .filter_map(|line| {
                    let (name, value) = line.rsplit_once(' ')?;
                    let remote = name.strip_prefix("remote.")?.rsplit_once('.')?.0;
                    (value == "true").then(|| remote.to_owned())
                })
                .collect()
        };
        let bundles = flagged("bonsaibundle");
        let skipped = flagged("skipfetchall");
        let mut split = (Vec::new(), Vec::new());
        for remote in read(&["remote"]).lines().filter(|r| !r.is_empty()) {
            if skipped.iter().any(|s| s == remote) {
                continue;
            }
            if bundles.iter().any(|b| b == remote) {
                split.0.push(remote.to_owned());
            } else {
                split.1.push(remote.to_owned());
            }
        }
        split
    }

    /// Fetches one branch of a remote into its remote-tracking branch,
    /// `refs/remotes/<remote>/<branch>`, and none of the remote's tags:
    /// for a remote that isn't the user's own, such as a pull request's
    /// fork, whose other branches and tags have no business here.
    ///
    /// # Errors
    /// When the fetch fails, such as when the remote has no such branch.
    pub fn fetch_branch(
        &self,
        remote: &str,
        branch: &str,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let args = vec![
            OsString::from("fetch"),
            "--progress".into(),
            "--no-tags".into(),
            "--".into(),
            remote.into(),
            format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}").into(),
        ];
        self.network(args, progress, cancel)
    }

    /// Fetches `source` (such as `refs/pull/7/head`) from a remote into the
    /// local branch `local`, creating it or fast-forwarding it, without
    /// switching to it. A branch that has moved on from the fetched commit
    /// is left alone, and Git says why.
    ///
    /// # Errors
    /// When the fetch fails or would not fast-forward `local`.
    pub fn fetch_to_branch(
        &self,
        remote: &str,
        source: &str,
        local: &str,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let args = vec![
            OsString::from("fetch"),
            "--progress".into(),
            "--".into(),
            remote.into(),
            format!("{source}:refs/heads/{local}").into(),
        ];
        self.network(args, progress, cancel)
    }

    /// Fetches `source` (such as `refs/pull/7/head`) from a remote into the
    /// local branch `local`, then switches to it. When `local` is already
    /// checked out, it fast-forwards instead. A local branch that has moved
    /// on from the fetched commit is left alone, and Git says why.
    pub fn fetch_into_branch(
        &self,
        remote: &str,
        source: &str,
        local: &str,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let head = self.git().run_unchecked(
            &self
                .git()
                .command(["symbolic-ref", "--quiet", "--short", "HEAD"])
                .cwd(self.root()),
        )?;
        let current = head.status.success() && head.stdout_lossy().trim() == local;
        let target = if current {
            source.to_owned()
        } else {
            format!("{source}:refs/heads/{local}")
        };
        let args = vec![
            OsString::from("fetch"),
            "--progress".into(),
            "--".into(),
            remote.into(),
            target.into(),
        ];
        self.network(args, progress, cancel)?;
        let args: Vec<OsString> = if current {
            vec!["merge".into(), "--ff-only".into(), "FETCH_HEAD".into()]
        } else {
            vec!["switch".into(), "--no-guess".into(), local.into()]
        };
        self.git().run(&self.git().command(args).cwd(self.root()))?;
        Ok(())
    }

    /// Pulls the current branch's upstream. Uncommitted changes to tracked
    /// files never block a pull: they're stashed first and put back after,
    /// staged parts staged again. If the pull stops on conflicts, or the
    /// changes clash with what came in, they wait in the stash instead.
    pub fn pull(
        &self,
        mode: PullMode,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let flag = match mode {
            PullMode::Merge => "--no-rebase",
            PullMode::Rebase => "--rebase",
            PullMode::FastForwardOnly => "--ff-only",
        };
        let args = ["pull", "--progress", "--no-edit", flag]
            .iter()
            .map(OsString::from)
            .collect();
        let saved = self.put_aside_for_pull()?;
        let pulled = self.network(args, progress, cancel);
        if !saved {
            return pulled;
        }
        if let Err(error) = pulled {
            if self.in_progress().is_none() {
                // Nothing changed: put the work back as it was.
                self.put_back_after_pull()?;
                return Err(error);
            }
            return Err(match error.sync_failure() {
                Some(SyncFailure::Conflicts) => Error::Refused(format!(
                    "{} {PUT_ASIDE_NOTE}",
                    SyncFailure::Conflicts.message()
                )),
                _ => error,
            });
        }
        if self.put_back_after_pull()? {
            Ok(())
        } else {
            Err(Error::Refused(format!(
                "Pulled, but your uncommitted changes touch the same lines as what came in. Resolve the conflicts in Changes; the stash \"{PULL_STASH}\" keeps a copy."
            )))
        }
    }

    /// Stashes uncommitted changes to tracked files before a pull; returns
    /// whether there were any.
    fn put_aside_for_pull(&self) -> Result<bool> {
        let status = self.git().run(
            &self
                .git()
                .command(["status", "--porcelain", "--untracked-files=no"])
                .cwd(self.root()),
        )?;
        if status.stdout.is_empty() {
            return Ok(false);
        }
        self.git().run(
            &self
                .git()
                .command(["stash", "push", "--quiet", "-m", PULL_STASH])
                .cwd(self.root()),
        )?;
        Ok(true)
    }

    /// Pops the stash [`Self::put_aside_for_pull`] made, restaging what was
    /// staged. Returns false, keeping the stash, when it doesn't apply
    /// cleanly.
    fn put_back_after_pull(&self) -> Result<bool> {
        let pop = |index: bool| {
            let mut args = vec!["stash", "pop", "--quiet"];
            if index {
                args.push("--index");
            }
            self.git()
                .run(&self.git().command(args).cwd(self.root()))
                .is_ok()
        };
        if pop(true) {
            return Ok(true);
        }
        // `--index` refuses when the staged parts no longer apply; a plain
        // pop still brings the work back, unstaged. A pop that conflicts
        // keeps the stash and leaves markers, which Changes shows.
        let conflicted = !self
            .git()
            .run(
                &self
                    .git()
                    .command(["diff", "--name-only", "--diff-filter=U"])
                    .cwd(self.root()),
            )?
            .stdout
            .is_empty();
        Ok(!conflicted && pop(false))
    }

    /// Pushes a local branch (CONTEXT.md: Push).
    pub fn push(
        &self,
        request: &PushRequest,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let mut args: Vec<OsString> = vec!["push".into(), "--progress".into()];
        let target = request.remote_branch.as_deref().unwrap_or(&request.branch);
        if request.set_upstream {
            args.push("--set-upstream".into());
        }
        if request.force {
            args.push(self.lease(request, target, cancel.clone())?);
        }
        if request.skip_submodule_check {
            args.push("--recurse-submodules=no".into());
        } else if self.checks_submodules_on_push() {
            args.push("--recurse-submodules=check".into());
        }
        for option in &request.options {
            if option.contains(['\n', '\0']) {
                return Err(Error::Refused("A push option can't span lines.".to_owned()));
            }
            args.push(format!("--push-option={option}").into());
        }
        args.push("--".into());
        args.push(request.remote.clone().into());
        args.push(format!("refs/heads/{}:refs/heads/{target}", request.branch).into());
        self.network(args, progress, cancel)
    }

    /// Whether a push should stop when it would publish submodule commits
    /// that no remote has: whenever there are submodules, unless
    /// `push.recurseSubmodules` or `submodule.recurse` says otherwise.
    fn checks_submodules_on_push(&self) -> bool {
        let set = |key: &str| {
            self.git()
                .run_unchecked(
                    &self
                        .git()
                        .command(["config", "--get", key])
                        .cwd(self.root()),
                )
                .is_ok_and(|output| output.status.success())
        };
        self.root().join(".gitmodules").is_file()
            && !set("push.recurseSubmodules")
            && !set("submodule.recurse")
    }

    /// Pushes, in each submodule, the commits that `branch`'s unpushed
    /// commits point the submodule at when no remote of the submodule has
    /// them yet, by pushing the submodule's checked-out branch where it
    /// pushes to. Returns the submodules pushed. Never forces.
    ///
    /// # Errors
    /// Refuses, with a message starting [`SUBMODULE_PUSH_REFUSED`], when a
    /// submodule has no branch checked out or its branch lacks a commit,
    /// since then there's no branch to push it on, or when its push fails.
    pub fn push_submodules(
        &self,
        branch: &str,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<Vec<String>> {
        let git = self.git();
        let tip = format!("refs/heads/{branch}");
        let read_in = |folder: &Path, args: &[&str]| -> Result<Option<String>> {
            let output = git.run_unchecked(&git.command(args).cwd(folder))?;
            let text = output.stdout_lossy().trim().to_owned();
            Ok((output.status.success() && !text.is_empty()).then_some(text))
        };
        // Every submodule commit the push points at: the tip's, and those
        // of the commits no remote has yet, which Git checks too.
        let mut wanted: Vec<(String, Vec<String>)> = Vec::new();
        let mut want = |path: &str, oid: &str| match wanted.iter_mut().find(|(p, _)| p == path) {
            Some((_, oids)) if !oids.iter().any(|o| o == oid) => oids.push(oid.to_owned()),
            Some(_) => {}
            None => wanted.push((path.to_owned(), vec![oid.to_owned()])),
        };
        let tree = git.run(&git.command(["ls-tree", "-r", "-z", &tip]).cwd(self.root()))?;
        for entry in tree.stdout_lossy().split('\0') {
            let Some((meta, path)) = entry.split_once('\t') else {
                continue;
            };
            let fields: Vec<&str> = meta.split(' ').collect();
            if let ["160000", _, oid] = fields[..] {
                want(path, oid);
            }
        }
        let changed = git.run(
            &git.command([
                "log",
                "--format=",
                "--raw",
                "-z",
                "--no-renames",
                "--no-abbrev",
                &tip,
                "--not",
                "--remotes",
            ])
            .cwd(self.root()),
        )?;
        let changed = changed.stdout_lossy();
        let mut fields = changed.split('\0').filter(|f| !f.is_empty());
        while let Some(meta) = fields.next() {
            let Some(path) = fields.next() else { break };
            // `:old_mode new_mode old new status`
            let parts: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
            if let [_, "160000", _, oid, _] = parts[..] {
                want(path, oid);
            }
        }
        let mut pushed = Vec::new();
        for (path, oids) in wanted {
            let folder = self.root().join(&path);
            // Not cloned here: nothing to push from.
            let Ok(submodule) = Repository::open(git, &folder) else {
                continue;
            };
            // Git doesn't hold a submodule with no remote to this either.
            if read_in(&folder, &["remote"])?.is_none() {
                continue;
            }
            let refuse = |why: String| Error::Refused(format!("{SUBMODULE_PUSH_REFUSED} {why}"));
            let mut missing = Vec::new();
            for oid in &oids {
                let present = git
                    .run_unchecked(
                        &git.command(["cat-file", "-e", &format!("{oid}^{{commit}}")])
                            .cwd(&folder),
                    )?
                    .status
                    .success();
                // Commits not here were pushed from elsewhere, or Git can't
                // check them either.
                if present
                    && read_in(&folder, &["rev-list", "-n", "1", oid, "--not", "--remotes"])?
                        .is_some()
                {
                    missing.push(oid.clone());
                }
            }
            let Some(first) = missing.first() else {
                continue;
            };
            let short = &first[..first.len().min(7)];
            let Some(current) = read_in(&folder, &["symbolic-ref", "-q", "--short", "HEAD"])?
            else {
                return Err(refuse(format!(
                    "{path} has no branch checked out, so there's no branch to push its commit {short} on. Check out a branch in it, then push again."
                )));
            };
            for oid in &missing {
                let has = git
                    .run_unchecked(
                        &git.command([
                            "merge-base",
                            "--is-ancestor",
                            oid,
                            &format!("refs/heads/{current}"),
                        ])
                        .cwd(&folder),
                    )?
                    .status
                    .success();
                if !has {
                    return Err(refuse(format!(
                        "{path}'s branch {current} doesn't have commit {}, so pushing it wouldn't help. Check out the branch that has it, then push again.",
                        &oid[..oid.len().min(7)]
                    )));
                }
            }
            let config = |key: &str| read_in(&folder, &["config", "--get", key]);
            let upstream = config(&format!("branch.{current}.remote"))?;
            let merge = config(&format!("branch.{current}.merge"))?;
            let push_remote = match config(&format!("branch.{current}.pushRemote"))? {
                Some(remote) => Some(remote),
                None => config("remote.pushDefault")?,
            };
            let request = match (push_remote, upstream, merge) {
                // Where the branch pushes when it has a push remote of its own.
                (Some(remote), _, _) if remote != "." => PushRequest::new(remote, current),
                (None, Some(remote), Some(merge)) if remote != "." => {
                    match merge.strip_prefix("refs/heads/") {
                        Some(name) => PushRequest::new(remote, current).to_branch(name),
                        None => PushRequest::new(remote, current),
                    }
                }
                // Tracks something here or nothing at all: publish it to
                // the first remote, keeping any tracking it has.
                (_, tracking, _) => {
                    let remotes = read_in(&folder, &["remote"])?.unwrap_or_default();
                    let remote = remotes
                        .lines()
                        .find(|r| *r == "origin")
                        .or_else(|| remotes.lines().next())
                        .unwrap_or("origin")
                        .to_owned();
                    let request = PushRequest::new(remote, current);
                    if tracking.is_none() {
                        request.set_upstream()
                    } else {
                        request
                    }
                }
            };
            submodule
                .push(&request, progress.clone(), cancel.clone())
                .map_err(|error| refuse(format!("Pushing {path} failed: {error}")))?;
            pushed.push(path);
        }
        Ok(pushed)
    }

    /// Pushes `branch`'s commits up to and including `oid` to the branch
    /// it tracks, keeping the later ones local: `git push <remote>
    /// <oid>:<upstream>`. Never forces. A pre-push hook sees the commit's
    /// hash as the local ref, not the branch name.
    ///
    /// # Errors
    /// Refuses when the branch tracks nothing on a remote, when `oid`
    /// isn't on the branch, or when the upstream has commits `oid`
    /// doesn't (pull first).
    pub fn push_up_to(
        &self,
        branch: &str,
        oid: &str,
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let git = self.git();
        let read = |args: &[&str]| -> Result<String> {
            Ok(git
                .run_unchecked(&git.command(args.iter().copied()).cwd(self.root()))?
                .stdout_lossy()
                .trim()
                .to_owned())
        };
        let is_ancestor = |a: &str, b: &str| -> Result<bool> {
            Ok(git
                .run_unchecked(
                    &git.command(["merge-base", "--is-ancestor", a, b])
                        .cwd(self.root()),
                )?
                .status
                .success())
        };
        let local = format!("refs/heads/{branch}");
        let remote = read(&["config", "--get", &format!("branch.{branch}.remote")])?;
        let merge = read(&["config", "--get", &format!("branch.{branch}.merge")])?;
        let tracking = read(&["for-each-ref", "--format=%(upstream)", &local])?;
        if remote.is_empty()
            || remote == "."
            || tracking.is_empty()
            || !merge.starts_with("refs/heads/")
        {
            return Err(Error::Refused(format!(
                "{branch} doesn't track a branch on a remote. Push the whole branch to publish it."
            )));
        }
        let commit = read(&[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{oid}^{{commit}}"),
        ])?;
        if commit.is_empty() || !is_ancestor(&commit, &local)? {
            return Err(Error::Refused(format!(
                "That commit isn't on {branch}, so it can't be pushed as part of it."
            )));
        }
        let upstream = short_ref(&tracking);
        let known = !read(&["rev-parse", "--verify", "--quiet", &tracking])?.is_empty();
        if known && is_ancestor(&commit, &tracking)? {
            return Err(Error::Refused(format!(
                "{upstream} already has that commit."
            )));
        }
        if known && !is_ancestor(&tracking, &commit)? {
            return Err(Error::Refused(format!(
                "{upstream} has commits that this one doesn't. Pull first, then push up to here."
            )));
        }
        self.network(
            vec![
                "push".into(),
                "--progress".into(),
                "--".into(),
                remote.into(),
                format!("{commit}:{merge}").into(),
            ],
            progress,
            cancel,
        )
    }

    /// Force pushes several branches to one remote in a single atomic push,
    /// each with its own lease, so either every branch of a stack moves or
    /// none does.
    pub fn push_branches(
        &self,
        requests: &[PushRequest],
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        let Some(first) = requests.first() else {
            return Ok(());
        };
        if requests.iter().any(|r| r.remote != first.remote) {
            return Err(Error::Refused(
                "These branches go to different remotes, so they can't be pushed together."
                    .to_owned(),
            ));
        }
        let mut args: Vec<OsString> = vec!["push".into(), "--progress".into(), "--atomic".into()];
        for request in requests {
            if request.force {
                let target = request.remote_branch.as_deref().unwrap_or(&request.branch);
                args.push(self.lease(request, target, cancel.clone())?);
            }
        }
        args.push("--".into());
        args.push(first.remote.clone().into());
        for request in requests {
            let target = request.remote_branch.as_deref().unwrap_or(&request.branch);
            args.push(format!("refs/heads/{}:refs/heads/{target}", request.branch).into());
        }
        self.network(args, progress, cancel)
    }

    /// The local branches stacked under `branch`: those whose tips are
    /// among its commits that `onto` (such as `origin/main`) lacks, lowest
    /// first, then `branch` itself. The branch `onto` stands for (`main`,
    /// tracking `origin/main`) isn't part of a stack, even when it has
    /// commits `onto` lacks.
    ///
    /// # Errors
    /// When Git can't list the branches.
    pub fn branch_stack(&self, branch: &str, onto: &str) -> Result<Vec<String>> {
        let output = self.git().run(
            &self
                .git()
                .command([
                    "for-each-ref",
                    "--format=%(refname:short)%00%(upstream:short)",
                    &format!("--merged=refs/heads/{branch}"),
                    &format!("--no-merged={onto}"),
                    "refs/heads/",
                ])
                .cwd(self.root()),
        )?;
        let mut stack: Vec<(usize, String)> = Vec::new();
        let text = output.stdout_lossy();
        let names = text.lines().filter_map(|line| {
            let (name, upstream) = line.split_once('\0').unwrap_or((line, ""));
            (!name.is_empty() && name != onto && upstream != onto).then_some(name)
        });
        for name in names {
            let count = self.git().run(
                &self
                    .git()
                    .command([
                        "rev-list",
                        "--count",
                        &format!("{onto}..refs/heads/{name}"),
                        "--",
                    ])
                    .cwd(self.root()),
            )?;
            let count = count.stdout_lossy().trim().parse().unwrap_or(0);
            stack.push((count, name.to_owned()));
        }
        stack.sort();
        Ok(stack.into_iter().map(|(_, name)| name).collect())
    }

    /// Force pushes branches whose history a purge rewrote: each remote
    /// branch moves from `old` (its value before the rewrite) to `new`, and
    /// only if the server still has `old`. One atomic push per call.
    pub fn push_rewritten(
        &self,
        remote: &str,
        branches: &[RewrittenBranch],
        progress: Option<Progress>,
        cancel: Option<CancelToken>,
    ) -> Result<()> {
        if branches.is_empty() {
            return Ok(());
        }
        let mut args: Vec<OsString> = vec!["push".into(), "--progress".into(), "--atomic".into()];
        for branch in branches {
            args.push(
                format!(
                    "--force-with-lease=refs/heads/{}:{}",
                    branch.name, branch.old
                )
                .into(),
            );
        }
        args.push("--".into());
        args.push(remote.into());
        for branch in branches {
            args.push(format!("{}:refs/heads/{}", branch.new, branch.name).into());
        }
        self.network(args, progress, cancel)
    }

    /// Deletes a branch on a remote.
    pub fn delete_remote_branch(&self, remote: &str, branch: &str) -> Result<()> {
        self.network(
            vec![
                "push".into(),
                "--".into(),
                remote.into(),
                format!(":refs/heads/{branch}").into(),
            ],
            None,
            None,
        )
    }

    /// Pushes one tag to a remote.
    pub fn push_tag(&self, remote: &str, name: &str) -> Result<()> {
        self.network(
            vec![
                "push".into(),
                "--".into(),
                remote.into(),
                format!("refs/tags/{name}").into(),
            ],
            None,
            None,
        )
    }

    /// Where `remote`'s tag `name` points, to show before replacing it.
    /// Asks the remote, so it needs the network.
    ///
    /// # Errors
    /// When the remote can't be reached or there's no local tag `name`.
    pub fn remote_tag(&self, remote: &str, name: &str) -> Result<RemoteTag> {
        let refname = format!("refs/tags/{name}");
        let git = self.git();
        let ours = git
            .run(
                &git.command(["rev-parse", "--verify", &refname])
                    .cwd(self.root()),
            )?
            .stdout_lossy()
            .trim()
            .to_owned();
        // The peeled line, for an annotated tag's commit, only comes when
        // asked for by name.
        let peeled = format!("{refname}^{{}}");
        let listed = git.run(
            &git.command(["ls-remote", "--", remote, &refname, &peeled])
                .cwd(self.root()),
        )?;
        let listed = listed.stdout_lossy();
        let find = |wanted: &str| {
            listed.lines().find_map(|line| {
                let (oid, listed) = line.split_once(char::is_whitespace)?;
                (listed.trim() == wanted).then(|| oid.to_owned())
            })
        };
        let theirs = find(&refname);
        let theirs_commit = find(&peeled).or_else(|| theirs.clone());
        Ok(RemoteTag {
            ours,
            theirs,
            theirs_commit,
        })
    }

    /// Pushes tag `name` to `remote` over the tag of that name there, as
    /// after moving it, but only if the remote's tag is still `theirs`
    /// (from [`Self::remote_tag`]; `None` when it had none): a tag someone
    /// else changed since is left alone.
    ///
    /// # Errors
    /// When the remote refuses, has changed, or can't be reached.
    pub fn replace_remote_tag(&self, remote: &str, name: &str, theirs: Option<&str>) -> Result<()> {
        let refname = format!("refs/tags/{name}");
        self.network(
            vec![
                "push".into(),
                // Empty when the remote had no such tag: then it must not
                // have gained one.
                format!(
                    "--force-with-lease={refname}:{}",
                    theirs.unwrap_or_default()
                )
                .into(),
                "--".into(),
                remote.into(),
                format!("{refname}:{refname}").into(),
            ],
            None,
            None,
        )
    }

    /// How this repository's tags and `remote`'s differ. Asks the remote,
    /// so it needs the network.
    ///
    /// # Errors
    /// When the remote can't be reached.
    pub fn tag_sync(&self, remote: &str) -> Result<TagSync> {
        let git = self.git();
        let theirs = git.run(
            &git.command(["ls-remote", "--tags", "--refs", "--", remote])
                .cwd(self.root()),
        )?;
        let ours = git.run(
            &git.command([
                "for-each-ref",
                "--format=%(objectname) %(refname)",
                "refs/tags/",
            ])
            .cwd(self.root()),
        )?;
        let parse = |text: &str| -> std::collections::BTreeMap<String, String> {
            text.lines()
                .filter_map(|line| {
                    let (oid, name) = line.split_once(char::is_whitespace)?;
                    let name = name.trim().strip_prefix("refs/tags/")?;
                    Some((name.to_owned(), oid.to_owned()))
                })
                .collect()
        };
        let theirs = parse(&theirs.stdout_lossy());
        let ours = parse(&ours.stdout_lossy());
        let mut sync = TagSync::default();
        for (name, oid) in &ours {
            match theirs.get(name) {
                None => sync.only_here.push(name.clone()),
                Some(other) if other != oid => sync.different.push(name.clone()),
                Some(_) => {}
            }
        }
        sync.only_there = theirs
            .keys()
            .filter(|name| !ours.contains_key(*name))
            .cloned()
            .collect();
        Ok(sync)
    }

    /// Pushes `push` to `remote` and fetches `fetch` from it, all tags by
    /// name. Tags that exist on both sides with different commits are never
    /// touched: that would move a tag someone may rely on.
    ///
    /// # Errors
    /// When the remote refuses or can't be reached.
    pub fn sync_tags(&self, remote: &str, push: &[String], fetch: &[String]) -> Result<()> {
        let refs = |names: &[String], fetching: bool| -> Vec<OsString> {
            names
                .iter()
                .map(|name| {
                    if fetching {
                        format!("refs/tags/{name}:refs/tags/{name}").into()
                    } else {
                        format!("refs/tags/{name}").into()
                    }
                })
                .collect()
        };
        // Fetch first: a push the remote refuses (no rights, a protected
        // tag) shouldn't also keep the remote's new tags away. Names go in
        // batches so thousands of tags stay under the argument limit.
        let mut failure = None;
        for names in fetch.chunks(TAG_BATCH) {
            let mut args: Vec<OsString> = vec![
                "fetch".into(),
                "--no-tags".into(),
                "--".into(),
                remote.into(),
            ];
            args.extend(refs(names, true));
            if let Err(error) = self.network(args, None, None) {
                failure.get_or_insert(error);
            }
        }
        for names in push.chunks(TAG_BATCH) {
            let mut args: Vec<OsString> = vec!["push".into(), "--".into(), remote.into()];
            args.extend(refs(names, false));
            if let Err(error) = self.network(args, None, None) {
                failure.get_or_insert(error);
            }
        }
        failure.map_or(Ok(()), Err)
    }

    /// Deletes a tag on a remote; the local tag stays.
    pub fn delete_remote_tag(&self, remote: &str, name: &str) -> Result<()> {
        self.network(
            vec![
                "push".into(),
                "--".into(),
                remote.into(),
                format!(":refs/tags/{name}").into(),
            ],
            None,
            None,
        )
    }

    fn config_remote(&self, args: &[&str]) -> Result<()> {
        self.git().run(&self.git().command(args).cwd(self.root()))?;
        Ok(())
    }

    /// Adds a remote. Any URL Git accepts works: HTTPS, SSH, `git://`, a
    /// path or `file://`.
    pub fn add_remote(&self, name: &str, url: &str) -> Result<()> {
        self.config_remote(&["remote", "add", "--", name, url])
    }

    /// Adds a remote whose tags fetching leaves alone (`tagOpt =
    /// --no-tags`): one for somebody else's fork, whose tags would
    /// otherwise land among this repository's.
    pub fn add_remote_without_tags(&self, name: &str, url: &str) -> Result<()> {
        self.config_remote(&["remote", "add", "--no-tags", "--", name, url])
    }

    pub fn set_remote_url(&self, name: &str, url: &str) -> Result<()> {
        self.config_remote(&["remote", "set-url", "--", name, url])
    }

    /// Sets where pushes to a remote go, apart from where fetches come
    /// from (`remote.<name>.pushurl`); `None` pushes to the fetch URL
    /// again. Every push URL the remote had is replaced.
    ///
    /// # Errors
    /// Refused when a push URL comes from outside this repository's own
    /// config (global, system or an included file), which Bonsai can't
    /// change from here.
    pub fn set_remote_push_url(&self, name: &str, url: Option<&str>) -> Result<()> {
        let key = format!("remote.{name}.pushurl");
        let git = self.git();
        let scopes = git.run_unchecked(
            &git.command([
                "config",
                "--show-scope",
                "--show-origin",
                "--get-all",
                key.as_str(),
            ])
            .cwd(self.root()),
        )?;
        let elsewhere = scopes
            .stdout_lossy()
            .lines()
            .find(|line| !line.starts_with("local\t"))
            .and_then(|line| line.split('\t').nth(1))
            .map(|origin| origin.trim_start_matches("file:").to_owned());
        if let Some(origin) = elsewhere {
            return Err(Error::Refused(format!(
                "{name}'s push URL is set in {origin}, outside this repository, so Bonsai can't change it. Edit it there."
            )));
        }
        match url {
            // One write, so a failure leaves the old URLs in place.
            Some(url) => {
                self.config_remote(&["config", "--local", "--replace-all", "--", &key, url])
            }
            None => self.set_local_config(&key, None),
        }
    }

    pub fn rename_remote(&self, old: &str, new: &str) -> Result<()> {
        self.config_remote(&["remote", "rename", "--", old, new])
    }

    pub fn remove_remote(&self, name: &str) -> Result<()> {
        // Git (2.26+) also unsets this repository's `remote.pushDefault`
        // and `branch.*.pushRemote` when they name it.
        self.config_remote(&["remote", "remove", "--", name])
    }

    /// Makes pushes go to `remote` when a branch names no push remote of
    /// its own (`remote.pushDefault`), while pulls still come from each
    /// branch's upstream; `None` pushes to the upstream again.
    ///
    /// # Errors
    /// Refused when turning it off and it is set outside this
    /// repository's own config, which Bonsai leaves alone.
    pub fn set_push_default(&self, remote: Option<&str>) -> Result<()> {
        if let Some(remote) = remote {
            return self.set_local_config("remote.pushDefault", Some(remote));
        }
        // Checked first, so a refusal changes nothing.
        let git = self.git();
        let scopes = git.run_unchecked(
            &git.command(["config", "--show-scope", "--get-all", "remote.pushDefault"])
                .cwd(self.root()),
        )?;
        let elsewhere = scopes
            .stdout_lossy()
            .lines()
            .find(|line| !line.starts_with("local\t"))
            .map(|line| {
                line.split_once('\t')
                    .map_or(line, |(scope, _)| scope)
                    .to_owned()
            });
        if let Some(scope) = elsewhere {
            return Err(Error::Refused(format!(
                "Pushes default to a remote set in your {scope} Git config, outside this repository, so Bonsai can't turn it off here. Pick another remote here, or change it there."
            )));
        }
        self.set_local_config("remote.pushDefault", None)
    }
}

/// Where a remote's tag points next to the local one: see
/// [`Repository::remote_tag`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteTag {
    /// The local tag's object.
    pub ours: String,
    /// The remote's tag object, if it has the tag.
    pub theirs: Option<String>,
    /// The commit the remote's tag points to.
    pub theirs_commit: Option<String>,
}

/// How a repository's tags and a remote's differ: see
/// [`Repository::tag_sync`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TagSync {
    /// Tags only in this repository, by name.
    pub only_here: Vec<String>,
    /// Tags only on the remote.
    pub only_there: Vec<String>,
    /// Tags on both that point at different things.
    pub different: Vec<String>,
}
