//! Cloning a repository from a URL, with progress and cancellation.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{CancelToken, Error, Git, Repository, Result};

/// One progress update from `git clone --progress`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloneProgress {
    /// Git's name for the phase, such as "Receiving objects".
    pub phase: String,
    /// Percent done in this phase, when Git reports one.
    pub percent: Option<u8>,
    /// Items done and total in this phase, when Git reports them.
    pub done: Option<u64>,
    pub total: Option<u64>,
}

impl CloneProgress {
    /// Parses a progress line such as
    /// `Receiving objects:  45% (450/1000), 1.20 MiB | 2.00 MiB/s` or
    /// `remote: Counting objects: 12, done.`. Other lines give `None`.
    #[must_use]
    pub fn parse(line: &str) -> Option<Self> {
        let line = line.trim().strip_prefix("remote:").unwrap_or(line).trim();
        let (phase, rest) = line.split_once(':')?;
        if phase.is_empty() || !phase.chars().all(|c| c.is_ascii_alphabetic() || c == ' ') {
            return None;
        }
        let rest = rest.trim();
        let mut progress = Self {
            phase: phase.to_owned(),
            percent: None,
            done: None,
            total: None,
        };
        if let Some((percent, after)) = rest.split_once('%') {
            progress.percent = percent.trim().parse::<u8>().ok().filter(|p| *p <= 100);
            if let Some(counts) = after
                .trim()
                .strip_prefix('(')
                .and_then(|c| c.split_once(')'))
                .map(|(c, _)| c)
                && let Some((done, total)) = counts.split_once('/')
            {
                progress.done = done.parse().ok();
                progress.total = total.parse().ok();
            }
        } else {
            let count = rest.split(|c: char| !c.is_ascii_digit()).next()?;
            progress.done = Some(count.parse().ok()?);
        }
        Some(progress)
    }

    /// Progress through the whole clone, from 0.0 to 1.0, weighting the
    /// phases that take most of the time.
    #[must_use]
    pub fn overall(&self) -> Option<f32> {
        let fraction = f32::from(self.percent?) / 100.;
        let (start, span) = match self.phase.as_str() {
            "Counting objects" | "Compressing objects" | "Enumerating objects" => (0., 0.05),
            "Receiving objects" => (0.05, 0.75),
            "Resolving deltas" => (0.8, 0.15),
            "Updating files" | "Checking out files" => (0.95, 0.05),
            _ => return None,
        };
        Some(start + span * fraction)
    }
}

/// The folder name `git clone` would create for `url`: its last path
/// component without `.git`. `None` when the URL has no usable name.
#[must_use]
pub fn clone_name(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    let trimmed = trimmed
        .strip_suffix(".git")
        .or_else(|| trimmed.strip_suffix(".bundle"))
        .unwrap_or(trimmed);
    let trimmed = trimmed.trim_end_matches('/');
    let name = trimmed.rsplit(['/', ':', '\\']).next()?;
    (!name.is_empty() && name != "." && name != "..").then(|| name.to_owned())
}

/// `ext::<command>` URLs run a shell command. Git refuses them unless the
/// user's config allows them; a URL in the Clone sheet can come from a
/// hosting service and is checked without being confirmed, so it never may.
const NO_EXT_TRANSPORT: &str = "protocol.ext.allow=never";

/// Choices for [`Repository::clone_with`].
// Independent switches, one per `git clone` flag.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloneOptions {
    /// Only the latest commit of each branch (`--depth=1`), for big
    /// repositories. [`Repository::fetch_full_history`] fills in the rest.
    pub shallow: bool,
    /// Also clone the repository's submodules.
    pub submodules: bool,
    /// Every commit, but file contents only for the checked-out one
    /// (`--filter=blob:none`); Git downloads older versions when something
    /// reads them. Servers that don't support it send everything.
    pub files_on_demand: bool,
    /// The branch or tag to check out (`--branch`), instead of the remote's
    /// default branch.
    pub branch: Option<String>,
    /// Only the checked-out branch's history and remote branch
    /// (`--single-branch`).
    pub single_branch: bool,
    /// A `.bundle` file, by its absolute path, to read history from first
    /// (`--bundle-uri`, Git 2.38 and later): only what's newer comes from
    /// the server. Git can't then make a shallow clone. If Git can't read
    /// it, the clone downloads everything: see
    /// [`Repository::forget_clone_bundle`].
    pub start_from: Option<String>,
    /// Another clone of the same repository on this Mac to copy objects
    /// from instead of downloading them (`--reference-if-able` with
    /// `--dissociate`): the new clone ends up with its own copy and
    /// doesn't depend on the other afterwards. Skipped if it's gone.
    pub reuse_from: Option<PathBuf>,
}

/// Why a clone can't start from the bundle file at `path`, or `None` when
/// it can: Git uses a bundle's branches (`refs/heads/*`) to start from,
/// and only one that holds whole history (no prerequisite commits).
#[must_use]
pub fn bundle_start_problem(path: &Path) -> Option<&'static str> {
    use std::io::{BufRead as _, Read as _};
    const NOT_A_BUNDLE: &str = "This file isn't a Git bundle.";
    const MAX_LINE: u64 = 64 * 1024;
    let Ok(file) = std::fs::File::open(path) else {
        return Some("Bonsai can't read this file.");
    };
    // The header is text up to a blank line, a line per ref (so long for
    // a big repository); the pack follows.
    let mut header = std::io::BufReader::new(file);
    let mut line = Vec::new();
    let mut first = true;
    let mut branches = 0;
    loop {
        line.clear();
        match (&mut header).take(MAX_LINE).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return Some(NOT_A_BUNDLE),
            // A line this long is no header line.
            Ok(_) if line.last() != Some(&b'\n') => return Some(NOT_A_BUNDLE),
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches('\n');
        if std::mem::take(&mut first) {
            if !matches!(text, "# v2 git bundle" | "# v3 git bundle") {
                return Some(NOT_A_BUNDLE);
            }
            continue;
        }
        if text.is_empty() {
            break;
        }
        // Version 3 capabilities: a bundle without file contents needs a
        // partial clone, and Git refuses any it doesn't know.
        if let Some(capability) = text.strip_prefix('@') {
            if capability.starts_with("filter=") {
                return Some(
                    "This bundle leaves out file contents, so a clone can't start from it.",
                );
            }
            if !capability.starts_with("object-format=") {
                return Some(NOT_A_BUNDLE);
            }
            continue;
        }
        if text.starts_with('-') {
            return Some(
                "This bundle only adds to earlier history, so a clone can't start from it.",
            );
        }
        if text
            .split_once(' ')
            .is_some_and(|(_, name)| name.starts_with("refs/heads/"))
        {
            branches += 1;
        }
    }
    (branches == 0).then_some("This bundle has no branches to start from.")
}

/// The first Git with `clone --bundle-uri`.
pub const CLONE_BUNDLE_URI_SINCE: crate::GitVersion = crate::GitVersion::new(2, 38, 0);

impl CloneOptions {
    fn args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(branch) = &self.branch {
            args.push(format!("--branch={branch}"));
        }
        if self.single_branch {
            args.push("--single-branch".to_owned());
        }
        if let Some(bundle) = &self.start_from {
            args.push(format!("--bundle-uri={bundle}"));
        }
        // Git refuses a shallow clone from a bundle.
        if self.shallow && self.start_from.is_none() {
            args.push("--depth=1".to_owned());
            if !self.single_branch {
                // Shallow clones fetch one branch unless told otherwise, and
                // Bonsai shows every branch.
                args.push("--no-single-branch".to_owned());
            }
        }
        if self.files_on_demand {
            args.push("--filter=blob:none".to_owned());
        }
        // A partial clone's repack leaves out what a promisor remote could
        // send again, so borrowed objects would be downloaded anyway.
        if let Some(other) = self.reuse_from.as_ref().filter(|_| !self.files_on_demand) {
            args.push(format!("--reference-if-able={}", other.display()));
            args.push("--dissociate".to_owned());
        }
        if self.submodules {
            args.push("--recurse-submodules".to_owned());
            if self.shallow && self.start_from.is_none() {
                args.push("--shallow-submodules".to_owned());
            }
        }
        args
    }
}

/// What a repository offers before it is cloned, from
/// `git ls-remote --symref`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteRefs {
    /// The branch the remote's `HEAD` points to, which a clone checks out.
    /// `None` for an empty repository or a server that doesn't say.
    pub default_branch: Option<String>,
    /// Whether [`Self::default_branch`] is Bonsai's guess from `HEAD`'s
    /// commit, as for a bundle, rather than the branch `HEAD` names. Git
    /// guesses differently (`init.defaultBranch`, then `master`, then the
    /// first branch there), so a clone must ask for a guessed default by
    /// name to get it: see [`Self::branch_to_clone`].
    pub default_guessed: bool,
    /// Branch names, sorted.
    pub branches: Vec<String>,
    /// Tag names, sorted.
    pub tags: Vec<String>,
}

impl RemoteRefs {
    /// How long [`Self::list`] waits for the server.
    pub const TIMEOUT: Duration = Duration::from_secs(15);

    /// Parses `git ls-remote --symref` output: `ref: refs/heads/main\tHEAD`
    /// for the default branch, then `<oid>\t<ref>` lines. Peeled tags
    /// (`^{}`) and other refs are skipped. A bundle names no branch for
    /// `HEAD`, only its commit, so the branch at that commit stands in, as
    /// `git clone` guesses it: `main` or `master` first when several are.
    #[must_use]
    pub fn parse(output: &str) -> Self {
        let mut refs = Self::default();
        let mut head = None;
        let mut tips = Vec::new();
        let mut symref = false;
        for line in output.lines() {
            let Some((target, name)) = line.split_once('\t') else {
                continue;
            };
            if let Some(target) = target.strip_prefix("ref: ") {
                if name == "HEAD" {
                    symref = true;
                    refs.default_branch = target.strip_prefix("refs/heads/").map(str::to_owned);
                }
            } else if name == "HEAD" {
                head = Some(target);
            } else if let Some(branch) = name.strip_prefix("refs/heads/") {
                tips.push((target, branch));
                refs.branches.push(branch.to_owned());
            } else if let Some(tag) = name.strip_prefix("refs/tags/")
                && !tag.ends_with("^{}")
            {
                refs.tags.push(tag.to_owned());
            }
        }
        if !symref && let Some(head) = head {
            let mut at_head: Vec<&str> = tips
                .iter()
                .filter(|(tip, _)| *tip == head)
                .map(|(_, branch)| *branch)
                .collect();
            at_head.sort_by_key(|branch| (!matches!(*branch, "main" | "master"), *branch));
            refs.default_branch = at_head.first().map(|branch| (*branch).to_owned());
            refs.default_guessed = refs.default_branch.is_some();
        }
        refs.branches.sort();
        refs.branches.dedup();
        refs.tags.sort();
        refs.tags.dedup();
        refs
    }

    /// The branch or tag to pass to `--branch` to check out `chosen`: none
    /// when it is the default branch `HEAD` names, as the clone checks that
    /// out anyway. A guessed default is passed by name, so the clone checks
    /// out the branch shown as the default rather than Git's own guess.
    #[must_use]
    pub fn branch_to_clone(&self, chosen: Option<&str>) -> Option<String> {
        let chosen = chosen?;
        (self.default_guessed || self.default_branch.as_deref() != Some(chosen))
            .then(|| chosen.to_owned())
    }

    /// Asks the server at `url` for its branches and tags without cloning,
    /// failing with [`Error::TimedOut`] after [`Self::TIMEOUT`]. Git never
    /// prompts in a terminal; credentials come from askpass as for a clone.
    pub fn list(git: &Git, url: &str, cancel: Option<CancelToken>) -> Result<Self> {
        let mut command = git
            .command([
                "-c",
                NO_EXT_TRANSPORT,
                "ls-remote",
                "--symref",
                "--",
                url,
                "HEAD",
                "refs/heads/*",
                "refs/tags/*",
            ])
            .timeout(Self::TIMEOUT);
        if let Some(cancel) = cancel {
            command = command.cancel(cancel);
        }
        Ok(Self::parse(&git.run(&command)?.stdout_lossy()))
    }
}

impl Repository {
    /// Clones `url` into `destination`, which must not exist or be empty, and
    /// opens it. `progress` receives each update. A cancelled clone removes
    /// the folder it created.
    pub fn clone_from(
        git: &Git,
        url: &str,
        destination: &Path,
        progress: impl Fn(CloneProgress) + Send + Sync + 'static,
        cancel: Option<CancelToken>,
    ) -> Result<Self> {
        Self::clone_with(
            git,
            url,
            destination,
            CloneOptions::default(),
            progress,
            cancel,
        )
    }

    /// Like [`Self::clone_from`], with `options`.
    pub fn clone_with(
        git: &Git,
        url: &str,
        destination: &Path,
        options: CloneOptions,
        progress: impl Fn(CloneProgress) + Send + Sync + 'static,
        cancel: Option<CancelToken>,
    ) -> Result<Self> {
        let existed = destination.exists();
        // A bundle file holds whole history and no LFS contents: depth and
        // filters don't apply, and checkout must keep LFS pointers as they
        // are instead of failing to download them. The branch choice still
        // applies.
        let bundle = Path::new(url).is_file();
        let mut args: Vec<std::ffi::OsString> = vec![
            "-c".into(),
            NO_EXT_TRANSPORT.into(),
            "clone".into(),
            "--progress".into(),
        ];
        let options = if bundle {
            CloneOptions {
                shallow: false,
                files_on_demand: false,
                start_from: None,
                reuse_from: None,
                ..options
            }
        } else {
            options
        };
        args.extend(options.args().into_iter().map(Into::into));
        args.extend([
            "--".into(),
            url.to_owned().into(),
            destination.as_os_str().to_owned(),
        ]);
        let mut command = git.command(args).on_stderr(move |line| {
            if let Some(update) = CloneProgress::parse(line) {
                progress(update);
            }
        });
        if let Some(cancel) = cancel {
            command = command.cancel(cancel);
        }
        if bundle {
            command = command.env("GIT_LFS_SKIP_SMUDGE", "1");
        }
        match git.run(&command) {
            Ok(_) if bundle => {
                // Clone brings only branches and tags; a saved bundle also
                // holds notes. A bundle without any matches nothing.
                let notes = git
                    .command([
                        "-c",
                        NO_EXT_TRANSPORT,
                        "fetch",
                        "--no-write-fetch-head",
                        "--",
                        url,
                        "refs/notes/*:refs/notes/*",
                    ])
                    .cwd(destination)
                    .env("GIT_LFS_SKIP_SMUDGE", "1");
                // Notes are a nicety: the clone stands without them.
                let _ = git.run(&notes);
                Self::open(git, destination)
            }
            Ok(_) => Self::open(git, destination),
            Err(error) => {
                if !existed && matches!(error, Error::Cancelled | Error::Failed { .. }) {
                    // Git removes its own partial clone on failure, but not
                    // when it is killed.
                    let _ = std::fs::remove_dir_all(destination);
                }
                Err(error)
            }
        }
    }

    /// After a clone that started from a bundle: deletes the refs Git
    /// keeps for the bundle's branches (`refs/bundles/*`), which nothing
    /// else uses, and says whether there were any, that is, whether Git
    /// could use the bundle.
    #[must_use]
    pub fn forget_clone_bundle(&self) -> bool {
        let git = self.git();
        let Ok(output) = git.run(
            &git.command(["for-each-ref", "--format=%(refname)", "refs/bundles/"])
                .cwd(self.root()),
        ) else {
            return false;
        };
        let refs = output.stdout_lossy();
        let mut input = String::new();
        for name in refs.lines().filter(|line| !line.is_empty()) {
            input.push_str("delete ");
            input.push_str(name);
            input.push('\n');
        }
        if input.is_empty() {
            return false;
        }
        let _ = git.run(
            &git.command(["update-ref", "--stdin"])
                .cwd(self.root())
                .stdin(input.into_bytes()),
        );
        true
    }

    /// Whether this is a partial clone that downloads file contents as
    /// needed (`remote.<name>.promisor`).
    pub fn is_partial(&self) -> Result<bool> {
        let output = self.git().run_unchecked(
            &self
                .git()
                .command(["config", "--get-regexp", r"^remote\..*\.promisor$"])
                .cwd(self.root()),
        )?;
        Ok(output
            .stdout_lossy()
            .lines()
            .any(|line| line.trim_end().ends_with(" true")))
    }

    /// Whether this is a shallow clone, missing older history.
    pub fn is_shallow(&self) -> Result<bool> {
        let output = self.git().run(
            &self
                .git()
                .command(["rev-parse", "--is-shallow-repository"])
                .cwd(self.root()),
        )?;
        Ok(output.stdout_lossy().trim() == "true")
    }

    /// Fetches about `commits` more commits of the history a shallow clone
    /// left out, behind each branch's oldest (`fetch --deepen`; merges can
    /// bring more), from the remote the current branch tracks, else
    /// `origin`, else the first. Past the first commit, the clone is no
    /// longer shallow.
    ///
    /// # Errors
    /// Refuses when there's no remote to fetch from.
    pub fn fetch_more_history(&self, commits: u32) -> Result<()> {
        let remote = self.history_remote()?;
        self.git().run(
            &self
                .git()
                .command([
                    "fetch",
                    &format!("--deepen={commits}"),
                    "--quiet",
                    "--",
                    &remote,
                ])
                .cwd(self.root()),
        )?;
        Ok(())
    }

    /// The remote a shallow clone's older history comes from: the one the
    /// current branch tracks, else `origin`, else the first.
    pub(crate) fn history_remote(&self) -> Result<String> {
        let git = self.git();
        let read = |args: &[&str]| -> Result<String> {
            Ok(git
                .run_unchecked(&git.command(args).cwd(self.root()))?
                .stdout_lossy()
                .trim()
                .to_owned())
        };
        let branch = read(&["symbolic-ref", "-q", "--short", "HEAD"])?;
        let tracked = if branch.is_empty() {
            String::new()
        } else {
            read(&["config", "--get", &format!("branch.{branch}.remote")])?
        };
        let tracked = (!tracked.is_empty() && tracked != ".").then_some(tracked);
        if let Some(remote) = tracked {
            return Ok(remote);
        }
        let remotes = read(&["remote"])?;
        remotes
            .lines()
            .find(|r| *r == "origin")
            .or_else(|| remotes.lines().next())
            .map(str::to_owned)
            .ok_or_else(|| {
                crate::Error::Refused(
                    "This clone has no remote to fetch its older history from.".to_owned(),
                )
            })
    }

    /// Fetches the history a shallow clone left out (`fetch --unshallow`).
    pub fn fetch_full_history(&self) -> Result<()> {
        self.unshallow(None, None)
    }

    /// Like [`Self::fetch_full_history`], reporting progress and stopping
    /// when cancelled.
    pub(crate) fn unshallow(
        &self,
        progress: Option<crate::Progress>,
        cancel: Option<crate::CancelToken>,
    ) -> Result<()> {
        let remote = self.history_remote()?;
        let flag = if progress.is_some() {
            "--progress"
        } else {
            "--quiet"
        };
        self.network(
            ["fetch", "--unshallow", flag, "--", remote.as_str()]
                .map(std::ffi::OsString::from)
                .to_vec(),
            progress,
            cancel,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_progress_lines() {
        assert_eq!(
            CloneProgress::parse("Receiving objects:  45% (450/1000), 1.20 MiB | 2.00 MiB/s"),
            Some(CloneProgress {
                phase: "Receiving objects".into(),
                percent: Some(45),
                done: Some(450),
                total: Some(1000),
            })
        );
        assert_eq!(
            CloneProgress::parse("remote: Counting objects: 12, done."),
            Some(CloneProgress {
                phase: "Counting objects".into(),
                percent: None,
                done: Some(12),
                total: None,
            })
        );
        assert_eq!(CloneProgress::parse("Cloning into 'bonsai'..."), None);
        assert_eq!(CloneProgress::parse("fatal: repository not found"), None);
        let resolving = CloneProgress::parse("Resolving deltas: 100% (5/5), done.").unwrap();
        assert!((resolving.overall().unwrap() - 0.95).abs() < 1e-6);
    }

    #[test]
    fn parses_ls_remote_symref_output() {
        let output = "ref: refs/heads/trunk\tHEAD\n\
            6c06ee767ae914d6621670aaafdde5d523542802\tHEAD\n\
            8f2a5a792728a717b3b03a3a909cde3caaa4b160\trefs/heads/release/2.0\n\
            8f2a5a792728a717b3b03a3a909cde3caaa4b160\trefs/heads/develop\n\
            6c06ee767ae914d6621670aaafdde5d523542802\trefs/heads/trunk\n\
            6c06ee767ae914d6621670aaafdde5d523542802\trefs/remotes/origin/HEAD\n\
            8f2a5a792728a717b3b03a3a909cde3caaa4b160\trefs/tags/v1.0\n\
            50904a172cdea2ede955895d056487ad23a1a6a4\trefs/tags/v1.1\n\
            8f2a5a792728a717b3b03a3a909cde3caaa4b160\trefs/tags/v1.1^{}\n";
        assert_eq!(
            RemoteRefs::parse(output),
            RemoteRefs {
                default_branch: Some("trunk".into()),
                default_guessed: false,
                branches: vec!["develop".into(), "release/2.0".into(), "trunk".into()],
                tags: vec!["v1.0".into(), "v1.1".into()],
            }
        );
        // An empty repository, and a server that doesn't report HEAD's target.
        assert_eq!(RemoteRefs::parse(""), RemoteRefs::default());
        assert_eq!(
            RemoteRefs::parse("6c06ee767ae914d6621670aaafdde5d523542802\trefs/heads/main\n"),
            RemoteRefs {
                default_branch: None,
                default_guessed: false,
                branches: vec!["main".into()],
                tags: Vec::new(),
            }
        );
        // A bundle gives HEAD's commit alone: the branch there stands in.
        let bundle = "8f2a5a792728a717b3b03a3a909cde3caaa4b160\tHEAD\n\
            6c06ee767ae914d6621670aaafdde5d523542802\trefs/heads/develop\n\
            8f2a5a792728a717b3b03a3a909cde3caaa4b160\trefs/heads/feature\n\
            8f2a5a792728a717b3b03a3a909cde3caaa4b160\trefs/heads/main\n";
        let guessed = RemoteRefs::parse(bundle);
        assert_eq!(guessed.default_branch.as_deref(), Some("main"));
        assert!(guessed.default_guessed);
        // A guessed default is cloned by name; a named one needs no flag.
        assert_eq!(
            guessed.branch_to_clone(Some("main")).as_deref(),
            Some("main")
        );
        assert_eq!(guessed.branch_to_clone(None), None);
        let named = RemoteRefs::parse(output);
        assert_eq!(named.branch_to_clone(Some("trunk")), None);
        assert_eq!(
            named.branch_to_clone(Some("develop")).as_deref(),
            Some("develop")
        );
        // HEAD pointing at something other than a branch isn't a default branch.
        assert_eq!(
            RemoteRefs::parse("ref: refs/tags/v1\tHEAD\n").default_branch,
            None
        );
    }

    #[test]
    fn clone_options_choose_a_branch_and_single_branch() {
        let args = |options: CloneOptions| options.args();
        assert_eq!(args(CloneOptions::default()), Vec::<String>::new());
        assert_eq!(
            args(CloneOptions {
                branch: Some("develop".into()),
                single_branch: true,
                ..CloneOptions::default()
            }),
            ["--branch=develop", "--single-branch"]
        );
        // Shallow keeps every branch unless only one was asked for.
        assert_eq!(
            args(CloneOptions {
                shallow: true,
                ..CloneOptions::default()
            }),
            ["--depth=1", "--no-single-branch"]
        );
        assert_eq!(
            args(CloneOptions {
                shallow: true,
                single_branch: true,
                ..CloneOptions::default()
            }),
            ["--single-branch", "--depth=1"]
        );
    }

    #[test]
    fn derives_folder_names_like_git() {
        for (url, name) in [
            ("https://github.com/karyalabs/bonsai.git", Some("bonsai")),
            ("https://github.com/karyalabs/bonsai/", Some("bonsai")),
            ("git@github.com:karyalabs/bonsai.git", Some("bonsai")),
            ("ssh://git@host:2222/team/app.git/", Some("app")),
            ("file:///Users/me/work/project", Some("project")),
            ("/Users/me/work/project/.git", Some("project")),
            ("https://", None),
            ("", None),
        ] {
            assert_eq!(clone_name(url).as_deref(), name, "{url}");
        }
    }
}
