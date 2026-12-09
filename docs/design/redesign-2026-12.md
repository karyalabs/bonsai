# The 0.31 redesign: why Bonsai looks and works the way it does

December 2026. Arya's verdict on 0.30.0 was that the UI and UX were unusable. This page records what was wrong, the principles the redesign follows, and what changed, with before and after screenshots (`docs/screenshots/redesign/`).

## What was wrong

1. **Everything had the same weight.** The sidebar listed 12 places (Changes, History, Files, Compare, Insights, Reflog, Activity, Inbox, Pull Requests, Issues, CI Runs, Releases) as equals above the branch list. The views you use every day were mixed in with ones you open once a month.
2. **No visual identity.** The theme was shadcn's default zinc grey. Primary buttons were near-black, and a disabled Commit button looked dead. Nothing told you where to look.
3. **Features were invisible.** Dozens of features shipped since 0.29 (purge, secret scan, bisect, Git Flow, branch clean-up, restore deleted files, absorb, apply patch...) could only be found in the menu bar or by guessing the right word in the palette.
4. **Dead ends.** A clean work tree showed one grey sentence and an empty diff pane. Compare and Command Log opened to blank panes. The palette opened on "About Bonsai".
5. **Git jargon without help.** Staged, Unstaged and Untracked were shown in shouting capitals with tiny icon buttons that only appeared on hover.

## Principles

- **Daily loop first.** See changes, commit, sync, look at history. These get the top of the sidebar, the largest targets and the shortcuts ⌘1 and ⌘2. Everything else is one click away, not side by side.
- **Always say what's next.** Each state of a repository has an obvious next step, such as pull 2 commits, push 1, commit 3 staged files, or resolve 2 conflicts. Bonsai shows that step as a button where you're looking, and the palette lists it first.
- **Every feature has a home and a description.** If a feature exists, there's a place that names it and says in one line what it's for.
- **One accent colour, used for meaning.** Bonsai green marks primary actions, selection and focus. Everything else stays quiet.
- **Plain words.** Headings say what something means for you ("in the next commit") rather than the Git term alone. Headings use sentence case everywhere.

## What changed

### Look
Bonsai has its own theme. The foliage green from the logo leads, neutrals carry a faint green tint in light and dark mode, and status colours (success, warning, info) are tuned to sit beside it.

### Navigation
The sidebar now has three short groups:
- **Changes, History, Files**: the daily loop.
- **The hosting service, by name** (GitHub, GitLab...): Pull Requests, Issues, CI Runs, Releases, Inbox. A repository with no remote shows **Publish Repository…** in this spot instead, so you can see where that work would go.
- **More › Tools**: one entry in place of Compare, Insights, Reflog and Activity.

The branches, remotes, tags and stashes lists stay below these groups.

| Before | After |
|---|---|
| ![](../screenshots/redesign/before-changes.png) | ![](../screenshots/redesign/after-changes.png) |

### Tools page
This page lists everything beyond the daily loop in seven groups: Understand, Recover, Rewrite and secure, Tidy up, Workflow, Collaborate and Open elsewhere. Each tool shows its icon, one line on what it's for, and its shortcut. A view opened from the page (Compare, Insights, Recover Lost Commits, Command Log) shows a "← Tools ›" strip to get back.

![](../screenshots/redesign/after-tools.png)

### Command palette
The palette opens on **Suggested**: what's worth doing next for this repository right now (resolve, commit, pull, push, publish a branch, open a pull request, switch or start a branch). After that it lists every command with an icon, grouped as Go to, Actions, Edit, Window, Help and App. A tool's description is also a search term, so typing "leak" finds Purge from History.

| Before | After |
|---|---|
| ![](../screenshots/redesign/before-palette.png) | ![](../screenshots/redesign/after-palette.png) |

### Changes
- **A clean work tree is a starting point.** It shows "Everything is committed", where the branch stands against its upstream (with Pull or Push buttons, or Push / Publish when the branch isn't on a remote), and next steps: New Branch, Switch Branch, History and Open in Editor. The diff pane steps aside, and the composer folds into **Edit Last Commit…** until you need it.
- **Groups explain themselves.** Staged · in the next commit, Unstaged · not in the next commit yet, Untracked · new files Git isn't tracking yet. Stage All, Unstage All and Discard… are always-visible labeled buttons.
- **The composer's fields say what they're for**: the summary is required and the description is optional.

| Before | After |
|---|---|
| ![](../screenshots/redesign/before-clean.png) | ![](../screenshots/redesign/after-clean.png) |

### A new or empty repository
A repository with no commits says so: **No commits yet**, add files to start your first commit, with Show in Finder and Open in Editor. Before, it said "The work tree matches the last commit" when there was no last commit. With no remote, the title bar shows **Publish Repository** instead of Fetch, Pull and Push, which had nothing to talk to.

| Before | After |
|---|---|
| ![](../screenshots/redesign/before-empty.png) | ![](../screenshots/redesign/after-empty.png) |

### Sync
- A branch that isn't on the remote yet shows **Publish Branch** instead of Push.
- The Pull menu starts with **Pull from origin/main**, then **Merge When Diverged** or **Rebase When Diverged**, each with a line on what it does. Before, it showed a bare "Merge ✓ / Rebase".
- Toasts say what happened, such as "Switched to feature/harvest-calendar · Undo with ⌘Z", instead of the operation's name followed by "Done.".

![](../screenshots/redesign/after-pullmenu.png)
![](../screenshots/redesign/after-switch.png)

### Search that finds the right thing
Search in the palette, Switch Branch and Go to File is ranked. A label that starts with what you typed comes first, then a label with a word that starts with it, then keywords. Letters scattered in order only match labels, so "clone" finds Clone Repository rather than Recover Lost Commits. While you type, the results are one list with the best match first.

| Before | After |
|---|---|
| ![](../screenshots/redesign/before-search.png) | ![](../screenshots/redesign/after-search.png) |

### Pull requests, issues, CI, releases and inbox before signing in
All five pages now share one full-width **Connect GitHub** page (or GitLab, Bitbucket or Gitea). It lists what signing in gives you and has one Connect button. Before, each page said something slightly different, three of them had no button, and an empty detail pane sat beside them. In the Accounts sheet, the per-service buttons are outlined so that Done is the only primary button.

| Before | After |
|---|---|
| ![](../screenshots/redesign/before-connect.png) | ![](../screenshots/redesign/after-connect.png) |

![](../screenshots/redesign/after-accounts.png)

### History and diffs
Ref labels show their whole name (`origin/main`, `fix/age-negative`) instead of `origin/m…`. The author column is now just the avatar, which gives the summary and labels the room they need; the name is in the details. Commits a push would send carry an ↑ beside their summary, for every branch that is ahead of its upstream, so "what haven't I pushed?" is answered at a glance. Diffs no longer show raw `@@ -1,2 +1,2 @@` lines between hunks: the line numbers already say where you are.

| Before | After |
|---|---|
| ![](../screenshots/redesign/before-history.png) | ![](../screenshots/redesign/after-history.png) |

### Branch menu
Right-clicking a branch now lists actions by how often they're used: switch and branch off first, then compare, merge, rebase and reset, then how the branch shows and tracks, then rename and describe, with Delete alone at the bottom. Switch has a switch icon instead of a check mark, which read as "already current".

| Before | After |
|---|---|
| ![](../screenshots/redesign/before-branch-menu.png) | ![](../screenshots/redesign/after-branch-menu.png) |

### Pull requests and issues once signed in
The list is titled "Pull requests · 3 open" instead of repeating the repository name from the title bar, and the button says **New Pull Request** rather than just New. Open/Closed/All and Everyone/Mine/To Review share one row, so the list starts higher. In a pull request, assignees, milestone, linked issues and reviewers sit in one compact block; working actions (Check Out, Open in Worktree, Open in Browser) stay as buttons, and managing actions (Edit, Convert to Draft, Close) are quieter text buttons after them. Behind-base and merge controls are separate boxes, and the description, conversation, commits and files follow.

| Before | After |
|---|---|
| ![](../screenshots/redesign/before-pulls.png) | ![](../screenshots/redesign/after-pulls.png) |

![](../screenshots/redesign/after-pull-review.png)

Issues, CI runs, releases and the inbox follow the same header and layout:

![](../screenshots/redesign/after-hosted-pages.png)

### Checked and kept
Merge conflicts already had a clear flow: a banner with Abort and Continue, and each conflict with Use Current, Use Incoming and Use Both. It now uses the new look. Switching branches with changes carries them over and offers Undo.

![](../screenshots/redesign/after-conflict.png)

### Welcome
Recent repositories come first, because returning is the common case. The Open, Clone and New actions follow. **Good to know** introduces four things that make Bonsai different: ⌘K, ⌘Z undoing Git, purging a leaked secret, and pull requests and CI in the app.

| Before | After |
|---|---|
| ![](../screenshots/redesign/before-welcome.png) | ![](../screenshots/redesign/after-welcome.png) |

### Dark mode

![](../screenshots/redesign/dark-changes.png)
![](../screenshots/redesign/dark-tools.png)
