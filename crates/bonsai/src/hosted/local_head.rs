//! A pull request's commits in the local repository: its head and the
//! tip of its base branch, fetched quietly into hidden refs when the
//! pull request is opened (no branch, nothing checked out), so that a
//! file the host sent no diff for gets one made here, any of its commits
//! opens in History, and what changed since your last review can be
//! compared without checking it out.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bonsai_git::{
    CancelToken, PullFetch, PullLimits, PullPatch, Repository, pull_base_ref, pull_head_ref,
};
use bonsai_providers::{ChangedFile, ItemState, PullCommit};
use gpui_kit::{AppContext as _, Context, Global};

use crate::accounts::account_provider;

use super::{
    Availability, Files, HostedEvent, HostedView, lines::FileFacts, merge_blockers::Readiness,
};

/// Lets pull requests' heads be fetched in the background. Set once as
/// the app starts; without it nothing is fetched, as in tests that
/// don't ask for it, whose remotes name hosts that mustn't be reached.
pub struct FetchPullHeads;

impl Global for FetchPullHeads {}

/// How long a remote may say nothing before a pull request's fetch is
/// stopped, when not Fetch All's [`STALL_LIMIT`]: for tests, which
/// can't wait a minute.
///
/// [`STALL_LIMIT`]: crate::workspace::fetch_all::STALL_LIMIT
pub struct PullFetchStall(pub Duration);

impl Global for PullFetchStall {}

/// A pull request's head is looked for this many times in a session:
/// once as it is first opened, and once more when it is opened again
/// after it couldn't be fetched.
const MOST_TRIES: u8 = 2;

/// The diffs of at most this many files the host sent none for are made
/// here for one pull request.
pub(super) const MOST_LOCAL_FILES: usize = 300;

/// The diffs made here for one pull request are at most this large
/// together: files past that are left to the browser.
pub(super) const MOST_LOCAL_BYTES: usize = 32 * 1024 * 1024;

/// What is known of a pull request's head in the local repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalHead {
    /// It is being looked for, and fetched if it isn't here.
    Fetching,
    /// It is here; `base` names the tip of its base branch, when that
    /// is here too.
    Here { base: Option<String> },
    /// It couldn't be fetched.
    Missing,
}

/// Why a file the host sent no diff for still shows none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoPatch {
    /// Its diff has no lines: a binary file, or one only renamed.
    NoLines,
    /// Git couldn't make its diff.
    Failed,
    /// Its diff is larger than Bonsai makes here.
    TooLarge,
    /// The pull request has more files without a diff, or more lines in
    /// them, than Bonsai makes here: this one was left.
    Skipped,
}

/// A pull request's head as last looked for.
struct Looked {
    /// The head commit.
    sha: String,
    head: LocalHead,
    /// How many times it has been looked for.
    tries: u8,
    /// It couldn't be fetched, and the pull request was opened again
    /// since: looked for once more.
    again: bool,
}

/// The pull requests' heads and what was made from them.
#[derive(Default)]
pub(super) struct LocalHeads {
    /// Each pull request's head commit as last looked for, and what
    /// came of it: looked for once per head, and once more when it
    /// couldn't be fetched and is opened again.
    heads: HashMap<u64, Looked>,
    /// The pull request whose head is being fetched, and what stops
    /// that: one fetch at a time, stopped when another pull request is
    /// chosen or a newer head arrives.
    fetching: Option<(u64, CancelToken)>,
    /// Held by the fetch that runs: the next waits for the one it
    /// cancelled to be gone.
    one_at_a_time: Arc<Mutex<()>>,
    /// The commit each pull request's last review was of, as the host
    /// said, to look for again once the head is here.
    reviewed: HashMap<u64, String>,
    /// A commit clicked while its pull request's head was being
    /// fetched: it opens once that is over.
    commit_waiting: Option<(u64, PullCommit)>,
    /// The head each pull request's missing diffs were made for, or
    /// are being made for.
    patched: HashMap<u64, String>,
    /// Files whose diff was looked for here and not shown, and why.
    without: HashMap<u64, HashMap<String, NoPatch>>,
    /// The pull request whose missing diffs are being made, and what
    /// stops that: when another pull request is chosen.
    patching: Option<(u64, CancelToken)>,
    /// Pull requests seen closed or merged: their refs go with the next
    /// fetch.
    closed: HashSet<u64>,
}

impl LocalHeads {
    /// Stops the fetch and the diffs being made for any pull request
    /// but `number`: nobody is looking at them any more.
    pub(super) fn stop_others(&mut self, number: Option<u64>) {
        if let Some((of, cancel)) = &self.fetching
            && Some(*of) != number
        {
            cancel.cancel();
            self.heads.remove(of);
            self.fetching = None;
        }
        if let Some((of, cancel)) = &self.patching
            && Some(*of) != number
        {
            cancel.cancel();
            // Made again when it is opened again.
            self.patched.remove(of);
            self.patching = None;
        }
        if self
            .commit_waiting
            .as_ref()
            .is_some_and(|(of, _)| Some(*of) != number)
        {
            self.commit_waiting = None;
        }
    }

    /// Pull request `number` was opened again: a head that couldn't be
    /// fetched is looked for once more.
    pub(super) fn opened_again(&mut self, number: u64) {
        if let Some(looked) = self.heads.get_mut(&number)
            && looked.head == LocalHead::Missing
            && looked.tries < MOST_TRIES
        {
            looked.again = true;
        }
    }

    /// Forgets everything, stopping what runs: another repository's or
    /// account's pull requests share these numbers.
    pub(super) fn reset(&mut self) {
        self.stop_others(None);
        *self = Self {
            // A fetch being stopped still holds this.
            one_at_a_time: self.one_at_a_time.clone(),
            ..Self::default()
        };
    }
}

/// What looking for a head brought.
struct Found {
    here: bool,
    base: Option<String>,
    /// The pull requests whose refs were deleted to keep only the
    /// latest.
    pruned: Vec<u64>,
}

/// Looks for commit `sha`, fetching `fetch` when it isn't here or the
/// base hasn't been fetched for it. Runs Git: not for the main thread.
fn find_head(
    repository: &Repository,
    fetch: &PullFetch,
    sha: &str,
    limits: &PullLimits,
    closed: &[u64],
) -> Found {
    let quiet = quiet(repository);
    let head_ref = pull_head_ref(fetch.number);
    let base_ref = pull_base_ref(fetch.number);
    // Fetched before for this very head: nothing to ask the remote.
    let before =
        quiet.commit_of(&head_ref).as_deref() == Some(sha) && quiet.commit_of(&base_ref).is_some();
    let fetched = if before {
        None
    } else {
        Some(quiet.fetch_pull(fetch, limits, closed))
    };
    let here = quiet.has_commit(sha);
    // Only the base as fetched for this head. When it couldn't be
    // fetched, the remote's branch as it was last seen here is no
    // stand-in: a diff from a stale base shows changes that aren't the
    // pull request's.
    let base = (before || fetched.as_ref().is_some_and(|fetched| fetched.base))
        .then_some(base_ref)
        .filter(|rev| quiet.commit_of(rev).is_some());
    Found {
        here,
        base,
        pruned: fetched.map_or_default(|fetched| fetched.pruned),
    }
}

/// `repository` with Git that asks nobody anything: for what Bonsai
/// does on its own account. Runs Git: not for the main thread.
fn quiet(repository: &Repository) -> Repository {
    repository
        .clone()
        .with_git(crate::workspace::fetch_all::unattended_for(
            repository.git(),
            repository.root(),
        ))
}

/// What came of making one file's diff here.
type Made = Result<(String, FileFacts), NoPatch>;

/// Makes the diffs of `wanted` (each a path, and its path before a
/// rename) between `base` and `head`, with Git that asks nobody
/// anything and fetches nothing. The commit the head left its base at
/// is found once; at most [`MOST_LOCAL_FILES`] diffs are made, and
/// [`MOST_LOCAL_BYTES`] of them. `None` when `cancel` stopped it. Runs
/// Git: not for the main thread.
fn make_patches(
    repository: &Repository,
    base: &str,
    head: &str,
    wanted: Vec<(String, Option<String>)>,
    cancel: &CancelToken,
) -> Option<Vec<(String, Made)>> {
    let most = (MOST_LOCAL_FILES, MOST_LOCAL_BYTES);
    make_patches_within(repository, base, head, wanted, cancel, most)
}

/// [`make_patches`], of at most `most.0` files and `most.1` bytes.
fn make_patches_within(
    repository: &Repository,
    base: &str,
    head: &str,
    wanted: Vec<(String, Option<String>)>,
    cancel: &CancelToken,
    (most_files, most_bytes): (usize, usize),
) -> Option<Vec<(String, Made)>> {
    let quiet = quiet(repository);
    let from = quiet.pull_merge_base(base, head);
    let mut bytes = 0usize;
    let mut made = Vec::with_capacity(wanted.len());
    for (at, (path, old_path)) in wanted.into_iter().enumerate() {
        if cancel.is_cancelled() {
            return None;
        }
        let patch = match &from {
            Err(_) => Err(NoPatch::Failed),
            Ok(_) if at >= most_files || bytes >= most_bytes => Err(NoPatch::Skipped),
            Ok(from) => match quiet.pull_file_patch(from, head, &path, old_path.as_deref(), cancel)
            {
                Ok(PullPatch::Lines(patch)) => Ok(patch),
                Ok(PullPatch::NoLines) => Err(NoPatch::NoLines),
                Ok(PullPatch::TooLarge) => Err(NoPatch::TooLarge),
                Err(bonsai_git::Error::Cancelled) => return None,
                Err(_) => Err(NoPatch::Failed),
            },
        };
        // The facts of the file as it will show, worked out here too.
        let patch = patch.map(|patch| {
            bytes += patch.len();
            let file = ChangedFile {
                path: path.clone(),
                old_path: old_path.clone(),
                change: bonsai_providers::FileChange::Modified,
                additions: 0,
                deletions: 0,
                patch: Some(patch),
            };
            let facts = FileFacts::new(&file);
            (file.patch.unwrap_or_default(), facts)
        });
        made.push((path, patch));
    }
    Some(made)
}

impl HostedView {
    /// What is known of pull request `number`'s head in the local
    /// repository, once it has been looked for.
    #[must_use]
    pub fn local_head(&self, number: u64) -> Option<&LocalHead> {
        self.local.heads.get(&number).map(|looked| &looked.head)
    }

    /// Looks for the selected pull request's head commit in the local
    /// repository, and quietly fetches it and its base branch's tip into
    /// hidden refs when it isn't there: once per head (and once more for
    /// one that couldn't be fetched, when it is opened again), off the
    /// main thread, one fetch at a time, and only from the remote the
    /// pull request was read from (or its fork), which is this
    /// repository's own. The fetch is stopped when the remote stalls,
    /// when another pull request is chosen and when a newer head
    /// arrives.
    pub(super) fn fetch_local_head(&mut self, cx: &mut Context<Self>) {
        if cx.try_global::<FetchPullHeads>().is_none() {
            return;
        }
        let selected = self.selected().map(|item| item.number);
        // What was being fetched or made for another one stops.
        self.local.stop_others(selected);
        let Some((number, sha)) = self.selected().and_then(|item| {
            let sha = item.pull.as_ref()?.head_sha.clone()?;
            (!sha.is_empty()).then_some((item.number, sha))
        }) else {
            return;
        };
        let tries = match self.local.heads.get(&number) {
            Some(looked) if looked.sha == sha => {
                if looked.head != LocalHead::Missing || !looked.again {
                    // Its diffs, stopped when another was chosen, are
                    // made now that it shows again.
                    self.load_local_patches(number, cx);
                    return;
                }
                looked.tries
            }
            _ => 0,
        };
        let Some(item) = self.selected() else {
            return;
        };
        let Some(pull) = &item.pull else {
            return;
        };
        // The remote whose host listed the pull request: a repository
        // with no such remote shows no pull requests to open.
        let Availability::Ready(target) = &self.availability else {
            return;
        };
        let provider = account_provider(&target.connected.account, self.env.client.clone());
        // The host's own ref for the pull request, which outlives its
        // branch; else the branch itself, when it is in this repository.
        let head = provider
            .pull_request_ref(number)
            .map(|name| format!("refs/{name}"))
            .or_else(|| {
                pull.head_fork
                    .is_none()
                    .then(|| format!("refs/heads/{}", pull.head))
            });
        let fork = if head.is_none() {
            // Where the fork is comes with what the host says of the
            // merge: looked for again once that is in
            // ([`Self::readiness_loaded`]).
            if item.state == ItemState::Open
                && !matches!(self.readiness.get(&number), Some(Readiness::Loaded(_)))
            {
                return;
            }
            self.head_branch(item, cx).map(|head| head.source())
        } else {
            None
        };
        let fetch = PullFetch {
            number,
            remote: target.remote.clone(),
            base: pull.base.clone(),
            head,
            fork,
        };
        // Pull requests seen closed or merged lose their refs with this
        // fetch.
        self.local.closed.extend(
            self.items
                .iter()
                .filter(|item| item.pull.is_some() && item.state != ItemState::Open)
                .map(|item| item.number),
        );
        let closed: Vec<u64> = self.local.closed.iter().copied().collect();
        // A fetch for this one's older head stops: the new one is
        // wanted.
        if let Some((_, cancel)) = self.local.fetching.take() {
            cancel.cancel();
        }
        let cancel = CancelToken::new();
        self.local.fetching = Some((number, cancel.clone()));
        self.local.heads.insert(
            number,
            Looked {
                sha: sha.clone(),
                head: LocalHead::Fetching,
                tries: tries + 1,
                again: false,
            },
        );
        let stall = cx
            .try_global::<PullFetchStall>()
            .map_or(crate::workspace::fetch_all::STALL_LIMIT, |stall| stall.0);
        let limits = PullLimits::new(cancel.clone(), stall);
        let repository = self.model.read(cx).repository().clone();
        let one_at_a_time = self.local.one_at_a_time.clone();
        let find = cx.background_spawn({
            let sha = sha.clone();
            async move {
                // After the fetch this one stopped is gone.
                let _running = one_at_a_time.lock();
                find_head(&repository, &fetch, &sha, &limits, &closed)
            }
        });
        self.tasks.push(cx.spawn(async move |this, cx| {
            let found = find.await;
            let _ = this.update(cx, |this, cx| {
                // Refs that went to make room: those pull requests are
                // fetched again when they are next opened.
                for gone in &found.pruned {
                    if *gone != number {
                        this.local.heads.remove(gone);
                        this.local.patched.remove(gone);
                        this.local.closed.remove(gone);
                    }
                }
                // Stopped for another pull request or a newer head,
                // which is looked for on its own.
                if !this
                    .local
                    .fetching
                    .as_ref()
                    .is_some_and(|(_, running)| running.same(&cancel))
                {
                    return;
                }
                this.local.fetching = None;
                let Some(looked) = this.local.heads.get_mut(&number) else {
                    return;
                };
                if looked.sha != sha {
                    return;
                }
                // Stopped because the remote stalled, or failed: it
                // isn't here, and what waited on it goes to the browser.
                looked.head = if found.here {
                    LocalHead::Here { base: found.base }
                } else {
                    LocalHead::Missing
                };
                this.head_looked_for(number, cx);
                cx.notify();
            });
        }));
    }

    /// What the host says of pull request `number`'s merge is in: where
    /// its fork is comes with it, so a head that is only in a fork
    /// (Bitbucket's and Azure DevOps's keep no ref of their own for a
    /// pull request) is fetched now.
    pub(super) fn readiness_loaded(&mut self, number: u64, cx: &mut Context<Self>) {
        if self.selected == Some(number) && !self.local.heads.contains_key(&number) {
            self.fetch_local_head(cx);
        }
    }

    /// Forgets the pull requests' heads: the repository or the account
    /// changed, and these go by number.
    pub(super) fn forget_local_heads(&mut self) {
        self.local.reset();
    }

    /// Another item was chosen, or this one again.
    pub(super) fn local_head_selected(&mut self, number: u64) {
        self.local.stop_others(Some(number));
        self.local.opened_again(number);
    }

    /// Pull request `number`'s head was looked for: what waited on it
    /// goes on.
    fn head_looked_for(&mut self, number: u64, cx: &mut Context<Self>) {
        if let Some(reviewed) = self.local.reviewed.get(&number).cloned() {
            let head = self.head_of(number).map(str::to_owned);
            self.find_since_review(number, Some(reviewed), head, cx);
        }
        self.load_local_patches(number, cx);
        if let Some((waiting, commit)) = self.local.commit_waiting.take()
            && waiting == number
        {
            self.open_commit(&commit, cx);
        }
    }

    /// Keeps the commit pull request `number`'s last review was of, so
    /// it is looked for again once the head has been fetched.
    pub(super) fn keep_reviewed(&mut self, number: u64, reviewed: Option<&String>) {
        match reviewed {
            Some(reviewed) => self.local.reviewed.insert(number, reviewed.clone()),
            None => self.local.reviewed.remove(&number),
        };
    }

    /// Whether pull request `number`'s head is still being fetched, so
    /// `commit` of it, which isn't here yet, opens once that is over.
    pub(super) fn wait_for_head(&mut self, number: u64, commit: &PullCommit) -> bool {
        if self.local_head(number) != Some(&LocalHead::Fetching) {
            return false;
        }
        self.local.commit_waiting = Some((number, commit.clone()));
        true
    }

    /// Makes, from the commits here, the diff of each of pull request
    /// `number`'s files the host sent none for: once per head, off the
    /// main thread. Not for a merged pull request, whose base branch
    /// holds its head: there is nothing between the two to show.
    pub(super) fn load_local_patches(&mut self, number: u64, cx: &mut Context<Self>) {
        let Some(Looked {
            sha,
            head: LocalHead::Here { base: Some(base) },
            ..
        }) = self.local.heads.get(&number)
        else {
            return;
        };
        let (sha, base) = (sha.clone(), base.clone());
        let Some(Files::Loaded(files)) = self.files.get(&number) else {
            return;
        };
        // The files of this very head: ones read for an older head are
        // read again, and come here once they are in.
        if self.files_head.get(&number).and_then(Option::as_ref) != Some(&sha) {
            return;
        }
        if self.local.patched.get(&number) == Some(&sha) {
            return;
        }
        let merged = self
            .items
            .iter()
            .any(|item| item.number == number && item.state == ItemState::Merged);
        self.local.patched.insert(number, sha.clone());
        self.local.without.remove(&number);
        let wanted: Vec<(String, Option<String>)> = files
            .iter()
            .filter(|file| file.patch.is_none())
            .map(|file| (file.path.clone(), file.old_path.clone()))
            .collect();
        if merged || wanted.is_empty() {
            return;
        }
        // One pull request's at a time: another's stop.
        if let Some((_, cancel)) = self.local.patching.take() {
            cancel.cancel();
        }
        let cancel = CancelToken::new();
        self.local.patching = Some((number, cancel.clone()));
        let repository = self.model.read(cx).repository().clone();
        let made = cx.background_spawn({
            let (sha, cancel) = (sha.clone(), cancel.clone());
            async move { make_patches(&repository, &base, &sha, wanted, &cancel) }
        });
        self.tasks.push(cx.spawn(async move |this, cx| {
            let made = made.await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .local
                    .patching
                    .as_ref()
                    .is_some_and(|(_, running)| running.same(&cancel))
                {
                    this.local.patching = None;
                }
                // Stopped as another pull request was chosen: made
                // when this one is opened again.
                let Some(made) = made else {
                    return;
                };
                // Made for a head that has moved on, or files read
                // again since: the new ones come here by themselves.
                if this.local.patched.get(&number) != Some(&sha) {
                    return;
                }
                let Some(Files::Loaded(files)) = this.files.get_mut(&number) else {
                    return;
                };
                let mut facts = this.file_facts.remove(&number).unwrap_or_default();
                if facts.len() != files.len() {
                    facts = files.iter().map(FileFacts::new).collect();
                }
                let without = this.local.without.entry(number).or_default();
                for (path, made) in made {
                    let Some(at) = files
                        .iter()
                        .position(|file| file.path == path && file.patch.is_none())
                    else {
                        continue;
                    };
                    match made {
                        Ok((patch, made)) => {
                            files[at].patch = Some(patch);
                            facts[at] = made;
                        }
                        Err(why) => {
                            without.insert(path, why);
                        }
                    }
                }
                this.file_facts.insert(number, facts);
                // Line comments held back on an older commit, on a file
                // whose diff was only now made, follow their lines.
                this.reanchor_drafts(number, cx);
                cx.notify();
            });
        }));
    }

    /// [`Self::load_local_patches`] for files that were just read: ones
    /// read again for the same head are without their diffs again.
    pub(super) fn patch_new_files(&mut self, number: u64, cx: &mut Context<Self>) {
        self.local.patched.remove(&number);
        self.load_local_patches(number, cx);
    }

    /// What a file of pull request `number` with no diff says instead.
    #[must_use]
    pub fn no_diff_note(&self, number: u64, path: &str) -> &'static str {
        let looked = self
            .local
            .without
            .get(&number)
            .and_then(|files| files.get(path));
        let patching = self
            .local
            .patching
            .as_ref()
            .is_some_and(|(of, _)| *of == number);
        match (looked, self.local_head(number)) {
            (Some(NoPatch::NoLines), _) => {
                "No lines to show: a binary file, or one only renamed or with its mode changed."
            }
            (Some(NoPatch::Failed), _) => {
                "Bonsai couldn't make this file's diff. Open in Browser to see it."
            }
            (Some(NoPatch::TooLarge), _) => {
                "This file's diff is too large to show here. Open in Browser to see it."
            }
            (Some(NoPatch::Skipped), _) => {
                "This pull request has more diffs than Bonsai makes here. Open in Browser to see this file."
            }
            (None, Some(LocalHead::Fetching)) => "Fetching this pull request to show this file…",
            (None, _) if patching => "Reading this file's diff…",
            // Its commits are here, but not the branch it goes into as
            // it is now: a diff from an older one would show changes
            // that aren't the pull request's.
            (None, Some(LocalHead::Here { base: None })) => {
                "Bonsai couldn't fetch this pull request's base branch to make this file's diff. Open in Browser to see it."
            }
            (None, _) => "No diff here. Open in Browser to see this file.",
        }
    }

    /// Shows `commit` of the selected pull request in History: a commit
    /// no branch reaches shows there by way of the pull request's
    /// hidden head.
    pub(super) fn show_commit(
        &mut self,
        sha: String,
        from: Option<String>,
        cx: &mut Context<Self>,
    ) {
        cx.emit(HostedEvent::ShowCommit { sha, from });
    }
}

/// Where History walks from to show commit `sha` of pull request
/// `number`, when no branch or tag reaches it: the pull request's hidden
/// head, if that does. Runs Git: not for the main thread.
pub(super) fn history_start(repository: &Repository, number: u64, sha: &str) -> Option<String> {
    if repository.is_on_a_branch_or_tag(sha) {
        return None;
    }
    let head = pull_head_ref(number);
    repository.is_ancestor(sha, &head).then_some(head)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use bonsai_git::{CancelToken, Git, Repository};

    use super::{NoPatch, make_patches_within};

    fn git(cwd: &Path, args: &[&str]) -> String {
        let git = Git::locate(None).unwrap();
        let mut full = vec![
            "-c",
            "user.name=Ada",
            "-c",
            "user.email=ada@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        full.extend_from_slice(args);
        git.run(&git.command(full).cwd(cwd))
            .unwrap()
            .stdout_lossy()
            .trim()
            .to_owned()
    }

    /// Before, every file the host sent no diff for had one made,
    /// however many there were and however large together, each from a
    /// merge base found again, and nothing stopped it.
    #[test]
    fn diffs_made_here_are_capped_and_stop_when_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repository = Repository::init(&Git::locate(None).unwrap(), root, Some("main")).unwrap();
        std::fs::write(root.join("start.txt"), "start\n").unwrap();
        git(root, &["add", "--all"]);
        git(root, &["commit", "-qm", "Start"]);
        git(root, &["switch", "-qc", "topic"]);
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            std::fs::write(root.join(name), "line\n".repeat(100)).unwrap();
        }
        git(root, &["add", "--all"]);
        git(root, &["commit", "-qm", "Add four"]);
        let wanted = || -> Vec<(String, Option<String>)> {
            ["a.txt", "b.txt", "c.txt", "d.txt", "gone.txt"]
                .iter()
                .map(|name| ((*name).to_owned(), None))
                .collect()
        };
        let made = |most: (usize, usize)| -> Vec<Option<NoPatch>> {
            make_patches_within(
                &repository,
                "main",
                "topic",
                wanted(),
                &CancelToken::new(),
                most,
            )
            .unwrap()
            .into_iter()
            .map(|(_, made)| made.err())
            .collect()
        };
        let no_lines = Some(NoPatch::NoLines);
        let skipped = Some(NoPatch::Skipped);
        // All of them, with room.
        assert_eq!(made((300, 1 << 20)), [None, None, None, None, no_lines]);
        // So many files and no more.
        assert_eq!(made((2, 1 << 20)), [None, None, skipped, skipped, skipped]);
        // So many bytes: the one that passes the most is the last.
        assert_eq!(made((300, 700)), [None, None, skipped, skipped, skipped]);
        // Stopped: nothing is handed back to show.
        let cancel = CancelToken::new();
        cancel.cancel();
        assert!(
            make_patches_within(
                &repository,
                "main",
                "topic",
                wanted(),
                &cancel,
                (300, 1 << 20)
            )
            .is_none()
        );
        // Commits that aren't here: every file says it failed.
        let failed = make_patches_within(
            &repository,
            "main",
            "nowhere",
            wanted(),
            &CancelToken::new(),
            (300, 1 << 20),
        )
        .unwrap();
        assert!(
            failed
                .iter()
                .all(|(_, made)| matches!(made, Err(NoPatch::Failed)))
        );
    }
}
