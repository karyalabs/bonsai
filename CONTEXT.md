# Bonsai

A native macOS Git client built with Rust, GPUI and gpuicn. Bonsai aims to make
every Git operation, from a first commit to a history rewrite, safe and visible
without a terminal.

## Language

**Repository**:
A local Git repository Bonsai has opened, identified by its canonical work tree
path (or git dir for a bare repository). A repository may have no remotes.
_Avoid_: Project, workspace, repo (in code identifiers)

**Snapshot**:
An immutable, point-in-time read of a repository's state: HEAD, refs, status,
in-progress operation and configuration Bonsai cares about. Views render
snapshots; they never query Git directly.
_Avoid_: State, model

**Change**:
One path in the working tree or index that differs from HEAD, with its index
and work tree status. Changes are grouped as staged, unstaged, untracked and
conflicted.
_Avoid_: File status, modification

**Hunk**:
A contiguous block of a diff with its header range. Hunks and individual lines
are the units of partial staging and discarding.

**Operation**:
A mutation Bonsai runs against a repository (commit, checkout, merge, push,
purge…). Operations run one at a time per repository through the operation
queue, record their commands in the activity log and end with a fresh snapshot.
_Avoid_: Action (reserve for GPUI actions), command (reserve for a Git process)

**Activity log**:
The per-repository record of operations and the exact Git commands they ran,
with output, duration and result.

**Purge**:
Removing one or more paths from every commit reachable from local refs, then
expiring reflogs and pruning so the objects no longer exist locally. Purging
never pushes by itself.
_Avoid_: Remove from history, scrub, filter

**Safety backup**:
A Git bundle of all refs written before a purge or other history rewrite, so
the rewrite can be undone.

**Undo**:
Reversing the newest operation Bonsai ran, from the refs it changed and any
files it saved first: a commit goes back to staged changes, a switch switches
back, a deleted branch, tag or stash comes back, a discard writes the
files back, and an aborted merge, rebase, cherry-pick or revert is in progress
again. Each undo checks the repository is still as the operation left
it, and Redo runs it again. Changes made outside Bonsai aren't undone.
_Avoid_: Revert (a new commit that reverses another)

**Repository settings**:
Values written to one repository's own config that override the global ones:
the committer name and email, whether and how commits are signed, whether
fetching prunes deleted remote branches, and whether Git remembers how
conflicts were resolved (rerere) to resolve and stage the same conflict that
way when it comes back, whether rebasing a branch also moves the branches
stacked inside it (`rebase.updateRefs`), and whether Git watches the working tree for
changes (`core.fsmonitor`, with the untracked cache) so refreshing a big
repository looks only at changed files. Clearing one falls back to
the global value. Background maintenance adds the repository to Git's
scheduled maintenance (`git maintenance start`), which prefetches, packs
and writes the commit graph on a schedule. Hooks are listed there too, and turned off by removing
their executable bit.
_Avoid_: Preferences (that's Settings, for the whole app)

**LFS**:
Git Large File Storage: files matching patterns in `.gitattributes` are
committed as a small pointer (a size and a SHA-256), and their contents live
on the LFS server. Storing a file with LFS adds its pattern; files already in
history stay as they are until purged or rewritten.
_Avoid_: Large files (any big file), annex

**LFS lock**:
A claim on one file, held on the LFS server, so only its holder can push
changes to it: for files that can't be merged, such as artwork. A file is
locked from its menu in Files; Repository Settings lists every lock with
who holds it, and unlocks one (Force breaks someone else's, if the server
allows it).
_Avoid_: Checkout (other version control systems' word), reservation

**Sparse checkout**:
A working tree with only some of the repository's folders on disk, chosen in
Repository Settings (Git's cone mode: whole folders, plus the files at the
top of the repository). Left-out folders are still in every commit and
come back with Check Out Everything.
_Avoid_: Partial clone (that skips downloading objects), shallow clone

**Git Flow**:
A branching model: feature branches start from a development branch
(`develop`) and merge back into it; release and hotfix branches merge into
the production branch (`main`) as well, tagged with their version there.
Repository › Git Flow sets it up and starts and finishes branches, with
plain Git and the same `gitflow.*` settings as the git-flow tool.
_Avoid_: GitHub Flow (one main branch and pull requests)

**Skipped file**:
A tracked file whose local edits Git leaves out of Changes and every
commit, such as a settings file changed for one machine (Git's
skip-worktree flag). Skip Changes in a file's menu in Changes sets it; the
bar under the list counts skipped files and tracks one or all again. Not
available in a sparse checkout, which uses the same flag.
_Avoid_: Ignored (that's for untracked files), assume-unchanged (a speed
hint Git may overwrite)

**Ignored files**:
Files and folders in the working tree that `.gitignore` keeps out of Git,
such as build output, caches and dependencies. Remove Ignored Files lists
them largest first; a folder holding only ignored files is one entry.
Folders start ticked, single files (often settings or secrets such as
`.env`) don't. Removing them deletes them from disk and can't be undone.
_Avoid_: Clean (Git's command, which also removes untracked files), junk

**Deleted file**:
A file some commit on the current branch removed that isn't in the working
tree now. Restore Deleted Files finds them in history (newest deletion
first, each file once) and writes the chosen ones back as they were just
before that commit, as new changes to commit.
_Avoid_: Lost file, undelete

**Partial clone**:
A clone with every commit but only the checked-out files' contents
(`--filter=blob:none`); Git downloads older versions of a file when
something reads them, such as a diff or blame. Chosen in Clone with
Download file contents as needed. Servers that don't support it send
everything.
_Avoid_: Shallow clone (that skips commits), sparse checkout

**New repository**:
A repository started on this Mac from File > New Repository: a folder, a
first branch, and optional starting files (a `.gitignore` for the project's
language, a README and a license), committed as "Initial commit". It has no
remote until it's published.
_Avoid_: Init (the Git command), template repository

**Content search**:
Finding text inside the tracked files, in the work tree or at a chosen
commit, from the Files view (`git grep`). A query in lowercase matches any
case; one with a capital letter matches exactly. Binary files are skipped.
It can match whole words only, or read the query as a regular expression
(Perl's syntax where Git has PCRE, else POSIX extended with `\d`, `\w`
and `\s` read as Perl reads them).
_Avoid_: Find in files, filter (Files' filter matches names)

**Branch description**:
What a local branch is for, in Git's own `branch.<name>.description`
(the one `git branch --edit-description` writes). It shows when you point
at the branch in the sidebar and in Switch Branch, and starts a new pull
request's description when the repository has no template.

**Folder identity**:
A name and email Git uses for every repository inside a folder, such as
work email under `~/work/`. Bonsai keeps it in its own config file and
includes it from the global config with `includeIf "gitdir:~/work/"`, so
Git and every other tool see it too. A repository's own identity
(Repository settings) still wins. Set in Settings > Identities.

**Co-author**:
Someone else credited on a commit with a `Co-authored-by: Name <email>`
trailer at the end of its message, which GitHub and GitLab show beside the
author. Bonsai offers the people who recently committed to the repository,
and a commit's details show its co-authors beside the author too.
_Avoid_: Pair, contributor

**Commit type**:
The `type(scope):` prefix of a Conventional Commits summary, such as `feat`
or `fix(api)`. When most recent commits use one, the commit composer shows a
type menu (the repository's own types first) that sets or swaps the prefix,
keeping any scope.
_Avoid_: Tag (a Git ref), label, category

**Commit guard**:
A look through what a commit is about to add, run when Commit is pressed:
files whose names usually hold secrets (such as `.env`), added lines that
look like a credential (the same patterns as the history scan), and files
of 50 MB or more. If it finds any, the composer lists them with Commit
Anyway and Cancel instead of committing.
_Avoid_: Pre-commit hook (Git's own, which runs after this), linter

**Amend**:
Folding the staged changes into a commit, keeping its message. For the last
commit that is `git commit --amend`; for an earlier one on the current branch
(History > Amend with Staged Changes), a fixup commit squashed in by an
interactive rebase, which rewrites the commits after it. Undoing it leaves
the changes staged again.
_Avoid_: Fixup (Git's word for the mechanism)

**Branch version**:
What the current branch held before a rebase, amend or reset moved it (from
its reflog), or its upstream once the two have diverged, as after a
force-push. Compare Branch Versions pairs each commit with its counterpart
(`git range-diff`, counted from where each version left the main branch) and
marks it the same, changed, new or dropped; a changed one shows how its
patch changed.
_Avoid_: Range diff, interdiff (Git's mechanisms)

**Stack**:
Branches built one on another, each a pull request into the one below:
the local branches whose tips are among the current branch's own commits
(those the main branch's upstream lacks). Rebasing the top branch can move
the whole stack (Move stacked branches in Repository settings), and Force
Push Stack then pushes every branch of it whose remote copy differs, in one
atomic push with a lease on each. New Pull Request on a stacked branch
starts with the branch below it as the base.
_Avoid_: Chain, train

**Stale branch**:
A local branch Clean Up Branches offers to delete: one merged into the main
branch (`main`, `master`, `trunk` or `develop`), or one whose upstream was
deleted on the remote ("gone"). Merged ones are ticked by default; gone ones
may hold unmerged commits, so they aren't. Deleting is local and undoable.
_Avoid_: Dead branch, old branch

**Bisect**:
A binary search through history for the first commit with a problem. The
person marks one bad and one good commit, then each commit Git checks out as
good, bad or skipped, or lets a command decide, until one commit is left.
_Avoid_: Regression finder

**Submodule**:
Another repository checked out in a folder of this one and pinned at a commit
this repository records. Updating checks out the recorded commit; updating to
latest moves it to the newest commit on its remote, a change to commit.
_Avoid_: Nested repository, dependency

**Provider**:
A Git hosting service Bonsai speaks to over its API: GitHub, GitLab,
Bitbucket, Gitea or Azure DevOps. A remote on any other server is a plain
remote with no provider. An Azure DevOps repository is named
`organization/project/repository`, and its account remembers the
organization it lists repositories from. On Azure DevOps Server (a
company's own, connected with its collection URL such as
`https://tfs.example.com/tfs/DefaultCollection`) the collection stands in
for the organization, and only remotes in a connected collection are its
repositories. Its Issues are the project's
Azure Boards work items, and `#12` there names work item 12. Bitbucket
has no issue tracker, so Bonsai offers no New Issue for it.
_Avoid_: Host, integration, forge

**Account**:
One signed-in identity on one provider host. Tokens live in the macOS Keychain.
Accounts shows what the host says about each token: its kind and scopes,
when it expires (a warning from 14 days out), and what Bonsai can't do
with those scopes and which scope to add. GitHub reports a classic or
OAuth token's scopes and expiry, GitLab an access or OAuth token's, and
Bitbucket a token's scopes; a fine-grained GitHub token, Gitea, Forgejo
and Azure DevOps report none, and Bonsai doesn't guess. A request a host
refuses for a missing scope, permission or SSO authorization says which.

**Remote repository**:
A repository listed by a provider account. It may or may not be cloned
locally. The browser on Welcome lists the account's own (Mine) and, on
GitHub, GitLab and Gitea, its starred ones, a search of every repository
on the host the account can see (Everywhere), or one organization's
(a group's on GitLab, subgroups included).
_Avoid_: Cloud repo, online repo

**Inbox**:
An account's unread notifications (to-dos on GitLab): review requests,
mentions, assignments and the rest, on GitHub, GitLab, Gitea and Forgejo.
Bitbucket and Azure DevOps have no notifications, so Bonsai makes them from
open pull requests: ones that ask the account for a review it hasn't given
yet (no approval or change request on Bitbucket, no vote on Azure DevOps),
and its own ones where someone else commented, approved or asked for
changes, or a build failed, the newest of those its reason. Those hosts
keep no read state, so marking one read is kept on this Mac (by the item
and when it last changed) and it comes back when there's news. Reading
them asks several lists, so they're read every five minutes at most and
look only so far: Bitbucket's first five workspaces and their ten most
recently updated repositories for review requests, Azure DevOps' ten most
recently changed projects, and the builds, comments and votes of the
account's five newest pull requests.
A repository's Inbox lists the ones for that repository (This Repository),
or every connected account's in every repository, grouped by repository
(Everywhere); a repository with no hosted remote shows Everywhere. Welcome
shows the Everywhere list too. Bonsai reads every account's inbox in the
background at the pace the host asks for (at least a minute apart; GitHub's
`X-Poll-Interval`, asking only for changes since the last read), backs off
while a read fails, and stops reading after half an hour in the
background. The Dock icon counts the unread ones, and a new review request
or mention while Bonsai is in the background is a system notification
(from the app bundle only). One cloned here opens in its tab, at the pull
request or issue; one that isn't offers Clone and Open in Browser.
_Avoid_: Notifications (for the view), feed

**Pull request**:
A request on a provider to merge one branch into another; GitLab calls it a
merge request. Bonsai lists a repository's pull requests and issues from the
first remote, `origin` first, on a host with a signed-in account. The
Welcome screen also lists an account's open pull requests across every
repository: Review Requests (waiting for its review) and Your Pull Requests
(ones it opened), on GitHub, GitLab, Gitea and Azure DevOps (across the
organization's projects, where Review Requests are the ones still
waiting for its vote); Open goes to one in a local clone. New Pull Request can also ask for reviewers (the code owners of the
files the branch changes first), assign it, label it and put it in a
milestone, as far as the provider allows; they are set right after it
opens, and any that don't apply are named with Try Again.
A commit's details in History name the pull requests that hold it (ones
it is in or that merged it; on Gitea and Forgejo only the one merged as
that commit), read once the selection rests on it; each opens in Pull
Requests. Open Pull Request from Here in a commit's menu makes a branch at
it, named from its title, pushes it and opens New Pull Request for it.
The list's filter matches the loaded ones at once and, once typing
pauses, searches the host for more of the same state (every host but Azure
DevOps pull requests, which filter only what is loaded).
Merging can set the commit's title and message (a squash starts as the
title and `#number`) and delete the branch (never a fork's). Delete
branch starts as the host's own setting for that pull request would
leave it (GitHub's and Gitea's repository setting, GitLab's merge
request's, Bitbucket's pull request's, Azure DevOps's completion
options), and the merge says either way, so it does what the box shows;
only GitHub's repository setting deletes the branch whatever the merge
says, and the box says so. Merging is only
for the head commit shown: if the branch has moved on since, the host
refuses and Bonsai reads the pull request again. Its base branch can be
changed from the remote's branches in its header.
_Avoid_: PR (in UI text), merge request (except on GitLab)

**Reviewer**:
A person or a team asked to review a pull request, or someone who has
reviewed it. A pull request's Reviewers row shows each with where their
review stands: pending, approved, changes requested, commented, dismissed
(or declined on Azure DevOps). Teams can be asked on GitHub (the teams
with access to the repository) and Gitea and Forgejo (the organization's
teams); Azure DevOps groups show but are asked on the web. A reviewer's
menu takes back a request still pending (every host), asks someone who has reviewed to review again
(GitHub, GitLab, Gitea and Forgejo) and dismisses an approval or a change
request with a message (GitHub, Gitea and Forgejo).
_Avoid_: Approver (one who approved), assignee

**Run input**:
A value a CI workflow or pipeline asks for when it's started by hand,
declared in its file as the branch has it: `on.workflow_dispatch.inputs`
(GitHub, Gitea, Forgejo), `spec:inputs` (GitLab), a custom pipeline's
`variables` (Bitbucket) or runtime `parameters` (Azure DevOps). Run
Workflow asks for each as text, a checkbox, a choice or a number, from its
default; on GitLab it also takes free-form pipeline variables.
_Avoid_: Parameter (except on Azure DevOps), argument

**Manual job**:
A GitLab job that waits for someone to start it (`when: manual`), such as
a deploy. CI Runs shows it as waiting to be run by hand, with Run.
_Avoid_: Skipped, blocked

**Deployment approval**:
A CI run held before it deploys to a protected environment until a
reviewer approves it: a GitHub environment's required reviewers, a
GitLab protected environment's approval rules (Premium) or an Azure
Pipelines approval check. CI Runs shows such a run as "Waiting for
approval: production" with who may approve, and Approve and Deploy or
Reject send the decision with a comment. On GitLab a deploy job that
waits to be run by hand still needs Run afterwards. Gitea, Forgejo and
Bitbucket have no such API.
_Avoid_: Gate, sign-off, review (that's a pull request's)

**CI notification**:
A system notification when CI finishes on a branch pushed from this Mac:
Bonsai remembers each push it makes (the branch, its head commit and
when), and for six hours reads that head's CI runs every minute while the
branch is checked out. When they go from running to failed, or passed
(off unless Settings > Notifications turns it on), it says so once for
that commit and outcome; a run already finished when first read says
nothing unless it started after the push. Clicking it opens CI Runs at
that run, with its first failed job's log.
_Avoid_: Alert, build notification

**Line comment**:
A review comment on a pull request's diff, under the line it's on. On
GitHub, GitLab, Bitbucket and Azure DevOps one can cover several lines of
one hunk ("lines 12–18"): drag across them, Shift-click the last, or
right-click them for Comment on Lines; Suggest then starts a suggested
change from all of them. Gitea and Forgejo take one line, since their API
doesn't say how to send more. Azure DevOps lists a pull request's files
without their lines, so Bonsai makes each file's diff from its two
versions (the one at the commit the branches share, and the source
branch's). Its threads are asked for where they are in the latest push,
and a new one says which push's diff it was made on, so Azure DevOps
follows it through later ones.
_Avoid_: Inline comment, annotation (that's CI's)

**Attachment**:
An image or other file added to a comment, review or description: picked
with the paperclip, dropped on the text or pasted into it. It uploads to the
host, and the Markdown that shows it goes where the caret was ("Uploading
name…" holds the place meanwhile). GitLab and Azure DevOps take them
anywhere; Gitea and Forgejo once the pull request or issue exists; GitHub
and Bitbucket have no API for it, so Bonsai offers none there. Images the
host keeps show in the conversation, read with the account's sign-in;
others show as a link.
_Avoid_: Upload (the act), asset (a release's file)

**Merge blocker**:
One reason the host gives that a pull request can't be merged yet:
conflicts, a branch behind a base that must be up to date, required checks
failing or still running, approvals missing, changes requested,
unresolved conversations, a draft, or a rule or policy in the host's own
words. The merge box lists them with what to do about each. A base branch
with a merge queue (GitHub) takes Add to Merge Queue in place of Merge;
a GitLab project's merge train is its merge queue, and takes Add to Merge
Train. A queued pull request is asked about again while it shows, so the
box says its place, what the queue is doing with it, and that it merged
once the queue has merged it. Until the host has said whether the base
has a queue, the merge button waits.
On Azure DevOps, Merge When Checks Pass sets the pull request to
auto-complete, which waits for every required policy.
_Avoid_: Merge check (Bitbucket's term), merge status

**Viewed file**:
A file of a pull request the reviewer has ticked Viewed in its Files tab,
which folds its diff; the tab counts them ("12 of 40 files viewed"). On
GitHub the marks are GitHub's own, so they match its website; elsewhere
Bonsai keeps them on this Mac. A file that changes after it was viewed
reads as not viewed again ("Changed since you viewed it"). On GitHub,
Changes Since Your Last Review opens Compare from the commit your last
review was of to the head, when both are in the local repository.
_Avoid_: Read, reviewed (that's a review's verdict)

**SSH key**:
A key pair in `~/.ssh` that Git uses for remotes like
`git@github.com:owner/repo`. Accounts > SSH Keys lists the public keys with
their fingerprints, creates `id_ed25519` when there is none, adds a key to a
signed-in GitHub, GitLab, Gitea or Bitbucket account,
and tests whether a host accepts one. Sign Commits makes a key the one Git
signs every commit and tag with (global `gpg.format=ssh`); adding that key
to an account then adds it for signing too, so the host shows its commits
as verified. It also trusts the key for your Git email in Git's allowed
signers file, so History shows your own signed commits as verified too.
_Avoid_: Deploy key (a key for one repository), certificate

**Template**:
A starting description for a new pull request or issue that the
repository keeps in its working tree, where GitHub, GitLab, Gitea and
Bitbucket look (`.github/pull_request_template.md`,
`.github/ISSUE_TEMPLATE/*.md`, `.gitlab/merge_request_templates/*.md` and
the like). New Pull Request and New Issue start from the first and offer
the others; an issue template's front matter can also give a title.
Issue forms (`.yml`) aren't read.
_Avoid_: Commit template (`commit.template`, for commit messages)

**Publish**:
Creating a remote repository on a provider for a local repository that has no
remote, adding it as `origin` and pushing the current branch.

**Update**:
A newer Bonsai release, offered in the app with its notes. Bonsai checks
GitHub's releases for karyalabs/bonsai a few seconds after launch and every
six hours (Settings can turn that off). Installing downloads `Bonsai.dmg`,
checks it against `Bonsai.release.plist` (size and SHA-256), copies the app
out and checks its Developer ID signature, Gatekeeper and Team ID against
the running app, then swaps it in when Bonsai relaunches or quits. A copy
that can't replace itself, such as one in a read-only folder, offers the
download page instead.
_Avoid_: Upgrade, patch
