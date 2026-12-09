# Changelog

What changed in each Bonsai release, newest first. Every release's GitHub
notes come from its section here, so a version bump must add one (see
docs/releasing.md). Write for people using Bonsai: what they can do now and
what got fixed, grouped by feature, with the pull requests in brackets.

## 0.32.0 (2026-12-09)

History gets new ways to put things right: move a branch's commits onto
another branch, sign commits after the fact, change a commit's author, and
fix a name or email everywhere it appears, test every commit while
editing, and bisect for the commit that fixed something. Conflicts can be
resolved by editing the text by hand, and force pushes no longer
overwrite commits you only fetched. Azure DevOps joins GitHub, GitLab, Bitbucket and
Gitea as a fifth host, CI Runs come to Gitea and Forgejo, and Bitbucket
Cloud gains reviewers, drafts and forks. Pull requests say exactly why
they can't merge yet. Clone works with any Git server URL, a folder can be
split into its own repository, and a repository can be saved as one
bundle file and cloned from it. Big repositories stop stalling:
selecting 10,000 changes went from 953 ms to 3.4 ms, and a 10,000-file
diff from 16 s to 7 ms. Two polish passes over the redesign show the
next step on every screen and bring today's new screens in line.

### History

- **Move Commits from Here onto ›.** Right-click a commit to move it, and
  every later commit on your branch, onto another branch. Earlier commits
  stay where they were. Use it when a branch was started from the wrong
  place, or when the branch yours was stacked on was squash-merged and a
  plain rebase would replay its commits again. Uncommitted changes are
  kept, and ⌘Z undoes the move. (#239)
- **Sign Commits from Here.** Re-creates a commit and every later one on
  your branch, signed with the key Git is set up with (OpenPGP, SSH or
  X.509), so they show as Verified. Use it when signing was off, or when a
  repository starts requiring signed commits. Bonsai checks that signing
  works before anything moves. If it fails partway, the branch is put back
  as it was. Branches stacked on it move along. (#247)
- **Fix Authors in History** (Tools › Rewrite and secure) changes a name
  or email on every commit and tag, such as a work email used in a
  personal project. Pick from every identity in the history, with its
  commit and tag counts, review what will change and type the
  repository's name to confirm. Commits before the first change keep
  their hashes and signatures. A backup is made first, with Restore
  Original History, and pushed branches can be force pushed from the same
  sheet. (#244)
- **Change a commit's author.** Edit Commits (and "Change its message or
  author" in History's menu) has an Author field above the message,
  prefilled with `Name <email>`. Leave it as it is to keep the author.
  (#258)
- **Change a commit's date, or make it yours.** Reword's editor has a
  Date field, which sets both the author and committer date, and a Use
  Mine button that fills in your own name and email. (#285)
- **Search filters.** History's search now says "Search commits". A filter
  button beside it lists `author:`, `path:`, `since:` and `code:`, and
  adds the one you pick to the search. (#253)

- **Cherry-pick with Options** in History's commit menu, for one commit
  or several: Note the Original in the Message (`git cherry-pick -x`), or
  Apply Changes without Committing, which leaves them staged so you can
  commit them your own way. It refuses when you have staged work, so your
  own changes never get mixed in. (#265)

- **Test each commit** in Edit Commits: give a command such as
  `cargo test` and Bonsai runs it after every commit it replays. When it
  fails, the rebase pauses on that commit with the command's output, so
  you can fix it and continue. (#267)
- **Find the Fix.** Bisect can look for the commit that fixed something,
  not just the one that broke it: right-click commits and choose Find the
  Fix › Mark as Fixed or Mark as Broken. The bisect bar and Run Command
  use the same words. (#279)
- **`changed:` search** finds commits whose added or removed lines match a
  regular expression (`git log -G`), which catches edits `code:` misses.
  A broken pattern gets a plain explanation. (#278)
- **Patch series.** Select several commits and copy them as one patch
  series, or save them as numbered patch files. Apply Patch takes several
  files and applies them in order, all or nothing. (#269)
- **Keep merge commits when rebasing.** When a branch merged in work the
  new base doesn't have yet, Rebase keeps those merges, with a Keep merge
  commits checkbox that says what each choice does. (#270)
- **Blame through moved lines.** A Moved lines switch in Blame's header
  (Off, In File, Across Files) credits code to the commit that first wrote
  it, not the one that moved it, and names the file it came from. (#281)
- **Compare picks what's missing.** Compare marks commits the base already
  has under another hash, and Cherry-pick N Missing picks the rest. (#275)
- **Show What the Last Pull Brought In** (Pull menu, Tools and ⌘K) opens
  Compare on the commits your last pull added. (#274)
- **Find Dropped Stashes** in Reflog lists stashes that were dropped or
  cleared but are still in the repository, with Restore. (#266)

### Branches, remotes and worktrees

- **Safer force push.** Bonsai now checks that the remote's commit is in
  your branch (or an earlier version of it) before force pushing, so a
  background fetch can't make you overwrite a colleague's commits you
  never looked at. When it stops a push, Overwrite… says how many commits
  would be deleted and asks first. (#277)
- **Push to other remotes.** The Push menu lists each other remote for
  the current branch, plus Push to All N Remotes for mirrors and backups.
  It reports any remote that refused. (#280)
- **Sync All Tags with a remote** pushes the tags only you have and
  fetches the ones only the remote has. Tags that differ on each side are
  listed and left alone; nothing is forced. (#276)
- **Worktrees:** Move…, Lock and Unlock in a worktree's menu, and Find
  Moved Folder… reconnects one whose folder was moved by hand. (#271)
- **Custom commands.** Add your own shell commands in Settings, for the
  repository, a commit, a branch or a file. They show in a Custom
  Commands submenu and the palette, and get what you chose as
  `$BONSAI_COMMIT`, `$BONSAI_BRANCH` or `$BONSAI_FILE`. (#273)

### Repositories

- **Split Folder into New Repository.** Right-click a folder in Files (or
  use Tools › Rewrite and secure) to make a new repository from it. Its
  history is the current branch's history of just that folder, with the
  folder's contents at the root. The new repository opens in a tab, and
  the original isn't changed. (#261)
- **Clone from any Git server.** Paste a URL and Clone checks it as you
  go: "Found. Default branch main · 12 branches, 4 tags.", or what's wrong
  (not found, credentials refused, SSH key, unreachable). Pick a branch or
  tag, and This branch only clones just that one. Self-hosted, SSH-only
  and plain HTTPS servers all work, with no account needed. (#259)
- **Find repositories anywhere.** On GitHub, GitLab and Gitea/Forgejo the
  repository browser on Welcome switches between Mine, Starred and
  Everywhere (every repository you can see on the host), with an
  Organization menu. Rows show stars and language. (#259)

### Bundles

- **Save as Bundle…** (Tools › Workflow, the Repository menu and ⌘K)
  writes every local branch and tag, with all their history, into one
  `.bundle` file and checks it. Use it for a backup, or to move a
  repository to another Mac without a server. Remote-tracking branches,
  stashes and notes aren't included. (#252)
- **Clone from a bundle.** Clone Repository takes a `.bundle` file as its
  URL, with Choose Bundle… to pick one. (#252)

### Changes and committing

- **Edit a conflict by hand.** When neither side is right, Edit… beside
  Ours, Theirs and Both opens the conflict's text. Use This Text resolves
  it with exactly what you typed, and the region reads "Edited by hand".
  Line endings are kept, and text that still has conflict markers is
  refused. (#255)

- **Commit says what's missing.** The Commit button no longer just greys
  out. Its tooltip says "Stage a file to commit" or "Write a summary to
  commit", and clicking it without a summary takes you to the summary.
  (#253)
- **Stage and Unstage are always on the row.** Discard appears when you
  hover over or select a file. (#253)
- **Secrets files stand out.** An unstaged or untracked file that looks
  like it holds secrets (`.env`, private keys, keystores, credentials
  files, Terraform state) shows a warning shield. An untracked one's menu
  starts with Add to .gitignore. A tracked one's tooltip points to Purge
  from History, in case it was ever pushed. (#254)
- **Stashes you can act on.** A stash's diff says where and when it was
  stashed ("Stashed on main · 49 s ago"), with Apply and Apply and Drop
  buttons. It's titled with the stash's message instead of Git's "On
  main: …". Pop in the stash menu is now called Apply and Drop. (#251,
  #253)
- The icon buttons beside Commit (Absorb, Add co-author, Close an issue
  and Recent messages) now say what they do when you hover over them.
  (#251)

### Diffs

- **Clearer file headers** in History, Compare, stashes and Changes: the
  file's name, its folder, whether it was added, deleted or renamed, and
  its +/− line counts, with the full path on hover. A rename reads old →
  new. A long name is shortened so the counts and file actions stay in
  view. (#254)
- The diff pane shows a focus ring when you reach it with the keyboard.
  (#254)

### Pull requests and hosting

- **Why it can't merge yet.** Instead of "Ready to merge" when the host
  would refuse, a "Before this can merge" box lists each reason with what
  to do: conflicts with the base (Resolve Locally merges the base for you
  so they show in Changes), a branch that's out of date (Update Branch),
  failing or missing required checks by name, missing approvals ("1 of
  2"), changes requested, unresolved conversations, and the host's own
  rules. With a GitHub merge queue, Merge becomes Add to Merge Queue and
  then shows the queue position. GitHub, GitLab, Gitea/Forgejo and Azure
  DevOps. (#264)
- **Reviewers and labels when opening a pull request.** New Pull Request
  has a Reviewers · Assignees · Labels · Milestone row, with code owners
  of the changed files listed first. (#272)
- **Resolve Locally for forks.** Pull requests from forks can be checked
  out and merged with their base locally on GitHub, GitLab and Gitea, with
  a warning when the author hasn't allowed maintainers to push. (#268)
- **Azure DevOps Server.** Connect an on-premises collection (2020 and
  later) as well as dev.azure.com. (#268)
- **GitLab and Gitea reviews catch up:** reactions on comments, GitLab
  comments sent as one review, Request Changes on GitLab 19.2 and later,
  and Attach Files on GitLab releases. (#272)
- **Viewed files stay in step with GitHub.** The Viewed boxes in a
  pull request's Files tab show and save GitHub's own viewed state. Files
  changed since you viewed them unfold and say so, and Changes Since Your
  Last Review opens just what's new. GitHub pull requests now list all
  their changed files, up to GitHub's 3,000, not just the first 100.
  (#259)

- **Azure DevOps.** Connect an organization on dev.azure.com (or
  `{org}.visualstudio.com`) with a personal access token. Browse and clone
  its repositories, and work with pull requests: create (also as drafts),
  review with line comments, approve or request changes, and complete with
  merge, squash or rebase. CI Runs shows Azure Pipelines builds with their
  jobs and logs, and Issues shows Azure Boards work items. `#123` links to
  work item 123. (#257)
- **CI artifacts and annotations.** A run lists its artifacts with their
  size and how long they're kept, and Download saves one and shows it in
  Finder (GitHub and GitLab). A failed GitHub job lists its annotations;
  click one to open the file at that line. (#250)
- **Edit releases.** Change a release's title and notes, and on GitHub
  and Gitea its Draft and Pre-release state, so turning Draft off
  publishes it. Generate Notes fills in the notes, and Attach Files
  uploads files to a GitHub or Gitea release. (#250)

- **CI Runs on Gitea and Forgejo**, including Codeberg and self-hosted
  servers. See runs, their jobs and each job's log, re-run a run, and
  start a workflow on the current branch from the Run menu. Cancel works
  on Forgejo; Gitea has no way to cancel yet. History's CI marks show on
  these hosts too. (#243)
- **Bitbucket Cloud catches up.** Request reviewers from the workspace's
  members, use Convert to Draft and Ready for Review, fork a repository
  into your workspace, and see your pull requests on Welcome. (#245)
- **Keeping up with Bitbucket's changes.** Browsing your Bitbucket
  repositories to clone works again, after Bitbucket retired the API it
  used. Bitbucket removed its issue tracker, so Issues now says the
  repository has none. Review Requests on Welcome and the To Review
  filter are hidden for Bitbucket, which offers no way to list them.
  (#245)

### Performance

- **Selecting all 10,000 changes:** 953 ms → 3.4 ms. In a repository with
  100,000 commits and 10,000 changes, opening went from 78 ms to 64 ms
  and refreshing from 78 ms to 44 ms. (#246, #260)
- **Diff hunks:** working them out for a 10,000-file diff went from about
  16 s to 7 ms (a 500-file diff took 160 ms), and it happens off the main
  thread, so the window stays responsive. (#242)
- **A pull request's Files tab:** 6.9 ms → 0.33 ms a frame for 100 files
  of 500 lines, and 6.5 ms → 0.005 ms for one 50,000-line file. Lists of
  1,000 pull requests or issues: 0.28 ms → 0.0001 ms a frame. (#248)
- **History's ↑ unpushed marks** no longer walk the upstream's whole
  history each time a page loads. With all of a 100,000-commit history
  loaded they take 6 µs. (#246)
- **Less waiting on the main thread.** Selecting many commits in History
  is a lookup instead of a scan of every loaded commit. Typing in the
  Files filter no longer rebuilds the tree in the foreground. Repository
  Settings opens at once, and switching period in Insights is instant.
  (#241)
- The sidebar no longer copies the whole repository state every frame.
  (#240)

### Fixes

- Attaching a large file to a release no longer reads it all into memory
  first. (#264)

- **Staging lines and hunks during a merge** works again for the file
  listed before a conflicted one, whose hunks were hidden. Staging part
  of a file whose type changed, or of swapped renames, picks the right
  part. (#249)
- Git settings such as `diff.noprefix`, `diff.mnemonicPrefix` and
  `diff.submodule` no longer break staging lines, Absorb or the commit
  guard. Absorb skips submodule changes instead of failing, and file
  names with quotes or control characters are read correctly. (#249)
- **Purge from History** refuses a shallow clone, where a force push
  would cut the remote's history short, and no longer offers an Undo that
  points at commits it removed. Its backup is the way back. (#244)
- Requests to hosting services are stricter: a request body is never read
  as a file name, and a token is never sent on to another host when a
  request is redirected. (#250)
- Editing a Bitbucket pull request's title, description, reviewers or
  draft state can no longer clear its other fields. (#245)

### Look and feel

- **A tidier History menu.** The commit menu fits the window again: Copy,
  Export, Cherry-pick and Rewrite are submenus, and every rewrite says
  what it does. (#282)
- **Notices say what happened.** "Moved 2 commits from feature onto main
  · Undo with ⌘Z" instead of the command's name. (#282)
- **Merge only when you can.** While "Before this can merge" lists
  anything, Merge is inactive and says what's left. Merge When Checks
  Pass comes first when only checks or reviews are outstanding, admins
  can still Merge as Admin, and the merge box has one layout everywhere.
  (#284)
- **Pull request diffs match the rest of Bonsai,** with line numbers and
  no raw `@@` lines. Since Your Review opens Compare with a way back to
  the pull request and plain labels. (#284)
- **Editing a conflict by hand** uses the code font, and its buttons are
  Edit Text and Choose Again. (#282)
- **Clone explains itself.** The Branch row is always there, Clone stays
  inactive until the URL is found, and a bundle clones the branch it
  shows as its default. (#282)
- **One inactive look.** Buttons you can't use yet are all grey with a
  reason on hover, including destructive confirms. "Reveal in Finder" is
  now "Show in Finder" everywhere. (#282)
- **Hosted pages line up.** Headings show their count the same way, CI
  wording is consistent ("Re-run Failed Jobs", "Run Workflow…"), Azure
  DevOps work items show their type and state as text, and the remote
  browser's Everywhere tab explains each state. (#284)
- **Settings stays in view.** The title and Done stay put while the
  sections scroll, so the sheet fits short windows, and it's placed like
  Accounts. Settings › Git says which Git Bonsai uses and where it was
  found. (#251, #254)
- **Clearer dark mode.** Menus and the command palette stand apart from
  the window behind them. (#254)
- **One name per page.** Command Log drops its second "Activity" heading
  and shows the command count instead ("No commands yet" when empty, and
  no more "1 commands"). Recover Lost Commits is headed "Everywhere HEAD
  has been", with an "Only lost commits" switch. (#253)
- **Empty panes look alike.** Command Log and Recover Lost Commits say
  what to pick when nothing is selected, the same way Files and diffs do.
  (#251, #253)
- On Welcome, with no account yet, a Connect an Account… button sits
  under the sentence that explains it. (#253)
- The Pull menu marks the chosen mode with a check like other menus, the
  palette's Go to heading is in sentence case, and the Compare summary
  is a quieter card. (#251, #254)

## 0.31.0 (2026-12-03)

A redesign from the ground up. Bonsai has its own look, a sidebar built
around the daily loop of changes, history and sync, and a new Tools page
that names every feature and says what it's for. The command palette now
suggests what to do next, a clean working tree tells you where your
branch stands, and Welcome introduces the things that make Bonsai
different. Why it changed and how: docs/design/redesign-2026-12.md.

### A look of its own

- **Bonsai green.** The logo's foliage green marks primary actions,
  selection and focus, and the greys are tinted to match, in light and
  dark. (#238)
- **Calmer headings.** Section headings across the app use sentence case
  in place of capitals. (#238)

### Finding your way

- **A sidebar for the daily loop.** Changes, History and Files come
  first. Pull Requests, Issues, CI Runs, Releases and Inbox sit under
  your hosting service's name (GitHub, GitLab…). A repository with no
  remote shows Publish Repository there instead. The Worktrees heading
  appears only when there's more than one worktree. (#238)
- **Tools.** One page (⇧⌘K) lists everything beyond committing and
  syncing, grouped as Understand, Recover, Rewrite and secure, Tidy up,
  Workflow, Collaborate and Open elsewhere. Each tool has a line on what
  it does and its shortcut. Compare Branches, Insights, Recover Lost
  Commits (the reflog) and the Command Log (formerly Activity) open from
  here, with a way back. (#238)
- **A palette that suggests what's next.** ⌘K opens on Suggested: what's
  worth doing for the repository right now, such as resolve conflicts,
  commit staged files, pull or push commits, push a new branch or open a
  pull request. Every command after that has an icon, under Go To,
  Actions, Edit, Window, Help and App. A tool's description is also a
  search term, so typing "leak" finds Purge from History. (#238)

### Changes and committing

- **Everything is committed.** With nothing to commit, Changes fills the
  window. It shows where your branch stands against its upstream, with
  Pull and Push buttons (or Push or Publish when the branch isn't on a
  remote yet), and next steps: New Branch, Switch Branch, History and
  Open in Editor. The composer folds into Edit Last Commit… until you
  need it. (#238)
- **Plain words.** Each group says what it means for your next commit:
  Staged is in the next commit, Unstaged isn't yet, and Untracked files
  are new files Git isn't tracking. Stage All, Unstage All and Discard…
  are labeled buttons that are always visible. The summary and
  description fields say what each is for. (#238)

### New repositories, syncing and signing in

- **A repository with no commits says so.** It shows No commits yet and
  how to make a first commit, instead of claiming the work tree matches
  a last commit. With no remote, the title bar offers Publish Repository
  in place of Fetch, Pull and Push. (#238)
- **Publish Branch.** A branch that isn't on the remote yet says Publish
  Branch instead of Push. (#238)
- **A clearer Pull menu.** It starts with Pull from origin/main, then
  Merge or Rebase When Diverged, each with a line on what it does.
  (#238)
- **Toasts say what happened.** For example, "Switched to
  feature/harvest-calendar · Undo with ⌘Z" in place of "Done.". (#238)
- **One Connect page.** Until you sign in, Pull Requests, Issues, CI
  Runs, Releases and Inbox share one page that lists what connecting
  gives you, with a Connect button. In Accounts, Done is the one primary
  button. (#238)
- **Search finds the right thing.** In the palette, Switch Branch and Go
  to File, results are ranked with label matches first. Scattered
  letters match labels only, so "clone" finds Clone Repository. (#238)
- The commit button no longer pushes its menu out of view when the
  branch has a long name. (#238)

### History, branches and pull requests

- **Whole branch names in History.** Ref labels show `origin/main` and
  `fix/age-negative` in full instead of cutting them off; the author
  column is just the avatar, so the summary has room too. (#238)
- **See what you haven't pushed.** Commits a push would send carry an ↑
  in History, for every branch that's ahead of its upstream. (#238)
- **Cleaner diffs.** The raw `@@ -1,2 +1,2 @@` line between hunks is
  gone; line numbers already say where you are. (#238)
- **A branch menu in a sensible order.** Switch and New Branch come
  first, then compare, merge, rebase and reset, then rename and
  describe, with Delete alone at the bottom. (#238)
- **Tidier pull requests and issues.** Lists are titled "Pull requests ·
  3 open" with a clear New Pull Request button, the state and people
  filters share one row, and in a pull request the people and milestone
  sit together while Edit, Convert to Draft and Close step back behind
  Check Out and Open in Browser. (#238)

### Welcome

- **Pick up where you left off.** Recent and pinned repositories come
  first, then Open, Clone and New. (#238)
- **Good to know.** Four cards introduce ⌘K, undoing Git with ⌘Z,
  purging a leaked secret, and pull requests and CI inside the app.
  (#238)

## 0.30.0 (2026-12-03)

A big one. Pull requests can be reviewed, discussed and merged without
leaving Bonsai, with a new Inbox for your notifications. CI runs and
releases get their own views. Git Flow, Absorb and Apply Lines arrive for
shaping history. A commit guard catches secrets before they're committed,
and big repositories get partial clones, sparse checkouts and Git's file
watcher.

### Pull requests and issues

- **Inbox.** A new section lists your unread notifications for the open
  repository: GitHub and Gitea/Forgejo notifications and GitLab to-dos.
  Open one in Bonsai (which marks it read) or in a browser, or mark it
  read. Mark All Read clears them all. The sidebar keeps an unread count,
  refreshed after each fetch. (#200, #201)
- **Review requests on Welcome.** The Welcome screen lists the open pull
  requests waiting for your review, and the ones you opened, across every
  repository on GitHub, GitLab, Gitea and Forgejo. (#162, #163)
- **Reviewing.**
  - Hold line comments back with Add to Review and send them together as
    one review, with or without a verdict. (#209)
  - Mark files Viewed to fold them; a file that changes again unfolds.
    (#206)
  - Changed files show their code owners from CODEOWNERS, and Request
    Review offers those owners first. (#216, #217)
  - Suggested changes show as code. Apply Suggestion writes one into the
    file when the branch is checked out, and Suggest in the line comment
    box starts one. (#191, #214)
- **A pull request at a glance.**
  - A Commits tab, with a jump to each commit in History. (#208)
  - The issues it closes. (#210)
  - Whether it conflicts with its base and how far behind it is, with
    Update Branch. (#186)
  - Its milestone and due date, which you can change. (#192)
  - Labels, assignments, review requests, title changes, merges and force
    pushes appear between the comments. (#215)
- **Merging.** Merge When Checks Pass on GitHub, GitLab and Gitea. Open in
  Worktree checks a pull request out in a folder and tab of its own,
  leaving your branch alone. (#187, #189)
- **Comments.**
  - Edit and delete your own comments and review comments. (#194, #197)
  - Leave and take back reactions on GitHub. (#195)
  - Typing `@` suggests people and `#` suggests pull requests and issues;
    `#123` in any text opens that item in Bonsai. (#213, #221)
  - Save replies you write often. (#207)
  - A half-written comment stays with its own pull request or issue,
    marked Draft in the list. (#212)
- **Starting work.**
  - New Pull Request and New Issue start from the repository's templates.
    (#171)
  - Start Branch on an issue makes a branch whose pull request closes it.
    (#190)
  - Fork a repository and open pull requests from your fork, on GitHub,
    GitLab, Gitea and Bitbucket. (#204, #205)
- **Lists and labels.**
  - Filter by title, number, author, label, branch or `milestone:`.
    (#156, #193)
  - Edit a description in place. (#155)
  - Create a label right from the label editor. (#202)
  - Close a GitHub issue as not planned. (#203)

### CI and releases

- **CI Runs (⌘0).** The latest GitHub Actions runs, GitLab pipelines and
  Bitbucket Pipelines, with their jobs and each job's log inline (the
  first failed one opens by itself). Re-run failed jobs, run everything
  again, cancel a run, or start a workflow on the current branch from the
  Run menu. (#152, #170, #185, #218)
- **CI marks in History.** Each commit shows whether its checks passed,
  failed or are still running. (#154)
- **Releases.** A view of the host's releases with their notes and
  downloads. You can delete a release; its tag stays. (#153)

### Commits and History

- **Absorb.** Folds staged fixes into the unpushed commits whose lines they
  change, showing the plan first. (#219, #220)
- **Apply Lines.** Select lines in any commit's, stash's or comparison's
  diff and bring just those changes into your files. (#198, #199)
- **Commit guard.** Before committing, Bonsai looks for files that usually
  hold secrets (such as `.env`), lines that look like keys or tokens, and
  files over 50 MB, and asks before committing them. (#168)
- **Merge commits.** Revert a merge, or cherry-pick what it brought in,
  from History. (#211)
- **Conventional Commits.** A type menu in the commit box, in repositories
  that use them. (#164)
- **Compare Branch Versions.** After a rebase, amend or force-push, pairs
  each commit with its earlier version and shows how its patch changed.
  (#172)
- **Links and copying.**
  - Copy Link to Lines in a commit's diff, and a link button on each run in
    Blame. (#222, #223)
  - A Copy submenu for a commit's short hash, summary, author, link, full
    message or a reference such as `b24e75b (Add deploy guide link,
    2026-11-25)`. (#233)
- **Commit details.** These show:
  - Co-authors with their avatars. (#178)
  - The first release that includes the commit, and the branches that
    contain it. (#180)
  - Links to the parent commits and that release. (#184)
  - Names from `.mailmap`; `author:` finds commits under an old name too.
    (#196)
- **Hide in History.** Leave a branch, remote branch or tag out of All
  Branches; the scope menu brings hidden ones back. (#224)
- **Blame skips reformatting** listed in `.git-blame-ignore-revs`. (#177)

### Branches, stashes and Git Flow

- **Git Flow** (Repository › Git Flow…) sets up the feature, release and
  hotfix model and starts and finishes branches. It uses plain Git and
  git-flow's own settings, so the git-flow tool needn't be installed.
  Finishing a release or hotfix merges it into production and develop and
  tags it. (#236)
- **Stacked branches.** A rebase can move the branches stacked inside the
  rebased one. Force Push Stack pushes them all at once, and a stacked
  branch's pull request targets the branch below it. (#174, #175, #176)
- **Drag and drop.** Drag a branch onto another in the sidebar to merge,
  squash merge or rebase. (#188)
- **Branch descriptions** show in the sidebar and Switch Branch, and start
  a new pull request's description. (#183)
- **Rename a stash** from its menu. (#234)

### Changes and files

- **Skip Changes** keeps your edits to a tracked file, such as
  machine-specific settings, on disk but out of Changes and commits. A bar
  under the list, and the file's menu in Files, track it again. (#231,
  #232)
- **Go to File (⌘P)** finds any file, changed ones first. (#182)

### Accounts, identities and signing

- **SSH Keys.**
  - Accounts lists your keys and can create one.
  - Add a key to GitHub, GitLab, Gitea or Bitbucket in one click, and test
    whether a host accepts it. (#165, #170)
  - Sign Commits signs with that key, so your commits show as Verified.
    (#167, #173)
- **Signing tags too.** Signing in Repository Settings covers annotated
  tags as well as commits. (#230)
- **Identities.** Settings → Identities sets a name and email for every
  repository inside a folder, such as a work email under `~/work`. (#181)

### Big repositories

- **Partial clone.** Clone can download older file versions only when you
  open them. (#166)
- **Sparse checkout.** Leave folders you don't work in out of the working
  tree. (#157)
- **Faster refreshes.** Turn on Git's file watcher and scheduled
  background maintenance. (#169)

### Cleaning up and recovering

- **Remove Ignored Files** lists build output and caches largest first.
  (#158)
- **Restore Deleted Files** brings back files earlier commits deleted.
  (#160)
- **Remember conflict resolutions** with Git's rerere. (#159)
- **Git LFS locks.** Lock a file from Files; Repository Settings lists and
  unlocks locks. (#161)

### Welcome and tabs

- **Recent repositories** show their branch, uncommitted changes, and how
  far they are ahead of or behind upstream. (#179)
- **Pin repositories** to the top of Welcome. Pins also show in the title
  bar's menu, File › Open Recent and the Dock menu. (#225, #226, #229)
- **Tab menu.** Right-click a tab to close others or those to its right,
  move it, pin it, reveal it in Finder or copy its path. (#228)

### Fixes

- New Tag without a message works when tag signing is on. (#230)
- Branch, tag, remote, worktree and stash dialogs take typing as soon as
  they open. (#234, #235)
- The Welcome screen and the Keyboard Shortcuts list scroll again. (#225,
  #227)
- Pull Requests and Issues opened in a new tab no longer say the
  repository has no hosted remote. (#189)

## 0.29.0 (2026-12-02)

Bonsai can now update itself, and much more of a pull request's
housekeeping happens in the app: reviewers, assignees and drafts. Commits
gain sign-off, notes and a way to close issues.

### Updates and everyday use

- **In-app updates.** Bonsai checks for new versions and shows the
  release notes. One click downloads the update, checks that it is signed
  by the same developer, installs it and relaunches. After an update,
  What's New shows what changed. Settings → Updates turns automatic
  checks off or on and has Check Now. (#131)
- **About Bonsai** and a **Help** menu with every keyboard shortcut (⌘/).
  (#131)
- **Mac window commands.** Hide, Minimize, Zoom and Enter Full Screen are
  in the menus, and Bonsai reopens its window where you left it. (#131)
- **Show in Finder (⇧⌘R), Open in Editor (⇧⌘E)** and **Copy Repository
  Path** for the open repository. (#131)
- **Open Recent.** File → Open Recent and the Dock menu list your recent
  repositories. (#131)

### Commits

- **Sign Off and Skip Git Hooks.** The menu beside Commit has Sign Off,
  which adds a `Signed-off-by` line to every commit in this repository,
  and Skip Git Hooks, which commits once without running your hooks. The
  commit box says when either is on. (#144)
- **Close an issue from a commit.** A new button in the commit box lists
  the repository's open issues. Pick one to add `Fixes #N` to the
  description, so the host closes it when the commit lands. (#143)
- **Commit notes.** A commit's note (`git notes`) shows under its message
  in the commit details. Add Note writes one, and the pencil changes it or
  takes it off. (#150)

### Conflicts and diffs

- **Open in a merge tool.** Resolve a conflicted file in FileMerge, VS
  Code, Kaleidoscope, Beyond Compare, Sublime Merge, P4Merge, DiffMerge or
  Meld, or the tool set in Git's `merge.tool`. Choose one in Settings →
  Merge tool. Changed files have Open in Diff Tool in the diff's More
  menu. (#142)

### Pull requests and issues

- **Mine and To Review.** Pull Requests can show everyone's, only yours,
  or only the ones waiting on your review, with a count. Issues can show
  everyone's, the ones you opened, or the ones assigned to you. (#145,
  #147)
- **Request reviewers.** A pull request lists who has been asked to review
  it, and a menu asks someone else, leaving out the author and anyone
  already asked. Works on GitHub, GitLab, Gitea and Forgejo. (#146)
- **Assignees.** Pull requests and issues show who they're assigned to.
  The menu beside them assigns or unassigns anyone who can be assigned.
  Works on GitHub, GitLab, Gitea and Forgejo. (#147)
- **Drafts.** Mark a draft pull request Ready for Review, or turn an open
  one back into a draft, on GitHub, GitLab, Gitea and Forgejo. (#148)
- The buttons and the merge box in a pull request now wrap in a narrow
  pane instead of running off its edge. (#148)

### Repository

- **Optimize Repository.** Repository → Optimize Repository… shows how
  much room the repository's objects take and packs them with `git gc`.
  Choose Thorough for a slower and smaller pass. Afterwards it shows how
  much space it saved. (#149)

## 0.28.0 (2026-12-01)

More of your pull request work without a trip to the browser, and a fourth
kind of account: Gitea and Forgejo.

### Accounts

- **Gitea and Forgejo.** Connect an account on Codeberg or on your own
  Gitea or Forgejo server with a token. Pull requests, issues, reviews,
  line comments, labels, CI statuses and Open in Browser work there too.
  Replying to and resolving line comment threads isn't available, because
  Gitea has no API for it. (#137)

### Pull requests and CI

- **Pull requests on sidebar branches.** A branch with an open pull
  request shows its number next to it in the sidebar, with a draft icon
  for drafts. Hover for the title, click to open it in Pull Requests.
  (#138)
- **Re-run Failed.** When a commit's or a pull request's checks failed,
  Re-run Failed starts them again: the failed jobs of each GitHub Actions
  run, or the failed pipelines on GitLab. The checks update a few seconds
  later, and a pull request's checks now keep updating while they run.
  (#139)
- **Delete Branch after a merge.** A merged pull request whose branch is
  still on the remote has a Delete Branch button. It deletes the branch
  there, and your local branch of the same name too when it isn't checked
  out and has nothing unpushed. (#140)

## 0.27.0 (2026-12-01)

A release about your hosted repository: see how CI is going and what's
open for your branch without leaving Bonsai.

### Pull requests and CI

- **Your branch's pull request in the title bar.** When the current branch
  has an open pull request, its number shows next to the branch with an
  icon for how its checks are going. Hover for the title and a summary,
  click to open it in Pull Requests. It's read again when you switch
  branches and after a push, pull or fetch. (#135)
- **CI checks on any commit.** Select a commit in History, Compare or
  Reflog to see how its checks went, such as "1 failing check · 5 checks".
  Click the line to list every check, and click a check to open it in the
  browser. Running checks update every 20 seconds. Works with GitHub,
  GitLab and Bitbucket. (#133)

### Releases and exports

- **Create Release.** Right-click a tag and choose Create Release… to
  publish it on GitHub or GitLab. Bonsai pushes the tag if needed and
  drafts the notes from the commits since the previous tag, which you can
  edit. On GitHub you can also mark it as a draft or a pre-release. (#132)
- **Export Files.** Right-click a commit, branch or tag and choose Export
  Files… to save its files as a ZIP, inside a folder named after the
  repository and the revision. Name the file `.tar.gz` or `.tar` for a
  tarball instead. (#134)

## 0.26.0 (2026-12-01)

A release about seeing your project at a glance and getting set up faster.

### Insights

- **Insights view.** A new sidebar view (⌘9) shows who works on the
  current branch, when, and on what, for the last 30 days, the last year
  or all time: totals, contributors and the most changed files ranked
  with bars, a year of activity as a calendar, commits per day, month or
  year, and a weekday-by-hour chart of when commits happen. Click any
  contributor, file, day or bar to see those commits in History. (#130)

### Accounts

- **Connect with one click.** Connect GitHub or Connect GitLab now finds a
  sign-in your Mac already has, from the GitHub CLI, the GitLab CLI or
  Git's own saved HTTPS credentials, and offers it as Use It. Bonsai checks
  it with the host and keeps a copy in your Keychain. Nothing prompts, and
  pasting a token still works. (#130)

### Committing

- **Git's merge message next to your draft.** When a merge or cherry-pick
  prepares a commit message while you have a draft in the commit box,
  Bonsai keeps your draft and offers Git's message beside it, with Use It
  and Keep Mine. This now also works when the merge stops on conflicts or
  was started in a terminal. (#130)

### Changes and sidebar

- **Buttons where you look.** The selected file keeps its stage and discard
  buttons in view, and the Staged, Unstaged and Untracked headings always
  show Stage All, Unstage All and Discard All. (#130)
- **Fold sidebar sections.** Click Branches, Worktrees, Submodules,
  Remotes, Tags or Stashes to fold it away. A folded section shows how many
  items it holds. (#130)

## 0.25.0 (2026-11-28)

A release about making everyday Git feel effortless, from a close look at
how a normal day in Bonsai goes.

### Pull and push

- **Pull with uncommitted changes.** Pulling no longer stops because you
  have edits in progress. Bonsai sets them aside, pulls, and puts them
  back, with what you staged still staged. If your edits touch the same
  lines as what came in, they wait in a "Saved before pull" stash and the
  conflicts show in Changes. (#128)
- **Pull and Push.** When the remote rejects a push because it has commits
  you don't, the message now has a Pull and Push button that does both.
  (#128)
- **Clearer messages.** A pull that stops on conflicts says so instead of
  "git pull failed". Recognized problems show just the explanation, with
  Git's output still in Activity. An error clears itself once a later
  action succeeds, and messages no longer cover the buttons at the bottom
  of the conflict editor. (#128)

### Commit

- **Commit without staging.** With nothing staged, Commit commits every
  changed file Git already tracks, for example "Commit All 3 Files to
  main". New files stay out, so a stray `.env` isn't swept in. (#128)
- **Messages that say what happened.** "Committed to main · a3e498b",
  "Pushed main to origin", "Pulled". (#128)

### History

- **Commit titles always show.** Branch and tag labels shrink, ending in an
  ellipsis, instead of squeezing out the commit's title. Dates are compact
  ("2d", "3w") and the author, date and hash columns line up. (#128)

### Compare

- **Starts somewhere useful.** On your main branch, Compare opens with it
  against its remote: what you haven't pushed and what's waiting to be
  pulled. (#128)

### Sidebar

- **Tidier.** Worktrees doesn't list your only work tree. Stashes read as
  their message, with the branch beside them, instead of "On main: …".
  (#128)

## 0.24.0 (2026-11-25)

### Rewriting commits

- **Split Commit.** Right-click a commit in History to break it into
  smaller ones. Bonsai pauses the rebase with that commit's changes
  unstaged in Changes. Commit them in as many parts as you like, then press
  Continue. (#124)
- **Squash Merge.** Right-click a branch to bring all its changes in as
  staged changes, with no merge commit. Changes fills in a message listing
  the squashed commits, ready to edit and commit. (#123)

### Commit message

- **Prepared messages.** After a merge or squash merge that stops for
  conflicts, or one that waits for you to commit, the message box starts
  with the message Git prepared, not your template. (#123)

### History

- **Combine search filters.** Mix free text with `author:`, `path:` and the
  new `since:` and `until:`, as in `since:2w author:ada login`. Dates take
  Git's forms, like `2026-11-01` or `yesterday`, and short forms like `3d`
  and `2w`. Quote a path with spaces. (#122)
- **Compare with Work Tree.** Right-click a commit to see everything that
  differs between it and the files on disk, including changes you haven't
  committed yet. (#126)

### Files

- **Compare with Work Tree.** While browsing a branch, tag or commit,
  right-click a file to see how your copy differs from that version, for
  example what has changed in README.md since `main`. (#125)

### Stashes

- **Keep staged changes.** The new stash sheet has a "Keep staged changes"
  option. It stashes everything but leaves what you staged in place, so you
  can test or commit just that. (#121)

## 0.23.0 (2026-11-25)

### History

- **First Parent Only.** In the menu beside the search field, follow just
  each merge's first parent: a branch reads as one straight line, with
  every merged branch shown as its single merge commit. (#119)
- **Commit Staged as Fixup.** Right-click a commit to commit what you've
  staged as a `fixup!` of it, without rewriting anything yet. Fold the
  fixes in later with Edit Commits. (#117)
- **Search the history of some lines.** `lines:src/app.rs:10-20` lists the
  commits that changed those lines, following them as they move and as the
  file is renamed. (#118)

### Blame

- **History of these lines.** Each run of lines in Blame has a button that
  shows every commit that changed those lines in History. (#118)
- **Step back past a commit.** Each run of lines also has a button that
  blames the file as it was just before that commit, to see who wrote
  those lines before. Back returns. (#115)

### Edit Commits

- **Fixups line up on their own.** `fixup!` and `squash!` commits move under
  the commits they name and are set to Fixup or Squash when Edit Commits
  opens, just as `git rebase --autosquash` does. You can still change
  anything before rewriting. (#116)

## 0.22.0 (2026-11-24)

### History

- **Show one branch's history.** The menu beside the search field shows
  all branches, just the current one, or any single branch with its
  upstream. (#105)
- **Follow a file past its renames.** A file's history keeps going back
  through the commits from before it was renamed or moved. (#106)
- **Compare two commits.** Select two commits and choose Compare These
  Commits to see everything between them in Compare. (#112)
- **Revert part of a commit.** In a commit's diff, Revert Hunk and Revert
  Lines take just those changes back out of your work tree, ready to
  review. ⌘Z undoes it. (#108)

### Files

- **Restore an earlier version.** Browsing Files at a branch, tag or
  commit, right-click a file and choose Restore This Version to put that
  version in your work tree. A deleted file comes back. (#110)

### Stashes

- **New Branch from Stash.** Turns a stash into a branch that starts where
  the stash was made, so a stash that no longer applies cleanly on top of
  today's work still comes back. (#111)

### Clone

- **Recent history only.** Clone big repositories faster with only the
  latest commit of each branch. History offers Fetch Full History when you
  want the rest. (#113)
- **Include submodules** when cloning. (#113)

### GitHub, GitLab and Bitbucket

- **Open in Browser works with your own servers** too, such as GitHub
  Enterprise or a self-hosted GitLab you have signed in to. (#107)

### Fixes

- Right-clicking a section heading in the sidebar no longer opens an empty
  menu, or the last branch's menu again. (#109)

## 0.21.0 (2026-11-24)

### History

- **Select several commits.** Shift-click a range or ⌘-click commits in
  History, then cherry-pick them onto the current branch, revert them, or
  copy their hashes, each in one step. (#101)
- **Squash several commits.** With a run of commits selected, Squash N
  Commits… opens Edit Commits with them folded into the oldest, ready to
  reword. (#102)
- **Amend an earlier commit.** Stage a fix, then choose Amend with Staged
  Changes on any commit of the current branch. The changes join that
  commit and keep its message, and ⌘Z puts them back as staged. (#100)

### Branches

- **Clean Up Branches.** Repository > Clean Up Branches… lists local
  branches already merged into main and ones deleted on the remote, and
  deletes the ones you tick in one undoable step. Nothing changes on the
  remote. (#99)

### GitHub, GitLab and Bitbucket

- **Open on GitHub.** Commits in History, remote branches in the sidebar
  and files in Files have Open on GitHub (or GitLab, or Bitbucket), and
  Repository > Open in Browser opens the repository's page. (#103)

## 0.20.0 (2026-11-23)

### Commit

- **Co-authors.** A new button in the commit box lists the people who
  recently committed to the repository. Picking one adds a
  `Co-authored-by` trailer, which GitHub and GitLab show on the commit. (#93)
- **Commit templates.** When `commit.template` is set, the commit box starts
  from it and goes back to it after each commit. Commit waits until you
  have filled the template in, as `git commit` does. (#97)
- **Undo Commit keeps your message.** Undoing a commit puts its message back
  in the commit box, ready to commit again. (#92)

### Changes and stashes

- **Stash selected files.** Right-click files in Changes and choose Stash
  This File… or Stash N Files… to put only those changes aside. (#92)

### Files

- **Search inside files.** The new button next to the Files filter searches
  the text of every tracked file, in the work tree or at any branch, tag or
  commit. Results are grouped by file, and clicking a line opens the file
  at that line. (#95)

### Repositories

- **New Repository dialog.** File > New Repository (⌘N) asks for a name,
  folder and first branch, and can add a `.gitignore` for Rust, Node,
  Python, Swift, Go or Java, a README and an MIT or ISC license. Bonsai
  makes the first commit for you. (#94)

### Tags

- **Delete a tag on a remote.** A tag's menu has Delete on origin…, which
  removes it on the server and keeps the local tag. (#96)

### Fixes

- Pushing a tag now asks for credentials when the remote needs them, like
  branch pushes do, instead of failing. (#96)
- The Clone and New Repository dialogs put the cursor in their first field.
  (#94)
- A file's name no longer overlaps its size in the Files viewer when the
  pane is narrow. (#95)

## 0.19.0 (2026-11-23)

### Undo and redo

- **Undo almost anything.** ⌘Z undoes the last commit, branch switch,
  discard, reset, stash, branch deletion or rename, and ⇧⌘Z redoes it, also
  from the new Edit menu. Each finished operation's toast has an Undo
  button. Discarded files are backed up first, so a discard can be undone
  too. (#88)

### Repository settings

- **Repository Settings (⌥⌘,).** Set this repository's own name and email,
  commit signing (off, OpenPGP or SSH) and whether fetching prunes deleted
  branches, all overriding your global Git settings. Hooks are listed and
  can be turned on and off. (#89)

### Git LFS

- **Large files with Git LFS.** LFS files show as a card with their size and
  hash instead of a pointer diff. Store a file, or every file of its type,
  with LFS from Changes, and see the stored patterns and download LFS files
  in Repository Settings. (#90)

### Patches

- **Patches.** Copy a commit as a patch or save it to a file from History,
  and apply a patch file with Repository > Apply Patch…. (#91)

## 0.18.0 (2026-11-23)

### History

- **Find where a line of code came from.** Search History with `code:` to
  find the commits that added or removed some text, or choose Find Where
  This Changed from a diff. (#86)
- **Bisect.** History > Find a Bad Commit walks you through `git bisect`
  with a bar that marks each commit good, bad or skipped, until the commit
  that broke something is found. (#84)

### Purge from History

- **Find secrets and large files.** Purge from History suggests files that
  look like secrets (such as `.env` and keys) or are unusually large, across
  all of history, so you can purge them in one go. (#83)

### Submodules

- **Submodules.** A Submodules section in the sidebar lists them with their
  state. Add, clone, update to the latest from their remote, open in a tab
  or remove them, and see a submodule's commit range in diffs. (#85)

## 0.17.0 (2026-11-22)

### Compare

- **Compare two branches (⌘8).** Pick a base and a branch to see the
  commits only on each side and one diff of everything that changed. (#80)

### Reflog

- **Find lost commits.** The Reflog section lists everywhere HEAD has been,
  including commits no branch points at any more, and restores one as a new
  branch. (#79)

### Conflicts

- **Resolve conflicts region by region.** A conflicted file shows each
  conflict with Use Current, Use Incoming and Use Both buttons. (#81)

### Pull requests and issues

- **Edit titles and labels** of pull requests and issues from Bonsai. (#78)

### App

- **A new logo and app icon.** (#77)

## 0.16.0 (2026-11-17)

### Files

- **Stop Tracking and Ignore.** Right-click a file in Files to stop tracking
  it and add it to `.gitignore` in one step. (#76)

## 0.15.0 (2026-11-16)

### Files

- **Browse files at any branch, tag or commit.** The menu at the top of
  Files switches between the work tree and any revision, and History has
  Browse Files for a commit. (#75)

## 0.14.0 (2026-11-16)

### Files

- **Syntax colors** in the Files viewer, for common languages. (#74)

## 0.13.0 (2026-11-16)

### Files

- **A Files section (⌘6).** Browse every tracked file as a folder tree and
  read it, with Blame, its History, Purge from History, Copy Path and
  Reveal in Finder. (#73)

## 0.12.0 (2026-11-16)

### Pull requests

- Bitbucket pull requests show their changed lines, not only the file
  names. (#72)
- Fixes requests to providers that answer with a redirect. (#72)

## 0.11.0 (2026-11-16)

0.11.0 also carries 0.10.0, which was never published.

### Pull requests

- **Reply to line comment threads.** (#70)
- **Resolve and reopen threads** on GitHub and GitLab. (#71)

## 0.9.0 (2026-11-16)

### Pull requests

- **Comment on a line.** Click a line in a pull request's files to leave a
  comment on it. (#69)

## 0.8.0 (2026-11-16)

### Pull requests

- **Line comments** show under the lines they are about in a pull
  request's files. (#68)

## 0.7.0 (2026-11-16)

### Pull requests

- **Changed files.** A pull request has Conversation and Files tabs, and
  Files shows its diff. (#66)
- **Review.** Approve a pull request or request changes. GitLab supports
  approving only. (#67)

## 0.6.0 (2026-11-16)

### Pull requests and issues

- **Comment, close and reopen** pull requests and issues. (#64)
- **CI checks** show on each pull request. (#65)

## 0.5.0 (2026-11-16)

### Pull requests and issues

- **Read the conversation** on a pull request or issue. (#59)
- **Merge pull requests** from Bonsai, with merge, squash or rebase. (#59)
- **New Issue.** Open an issue without leaving Bonsai. (#59)

## 0.4.0 (2026-11-16)

### Pull requests and issues

- **Pull Requests and Issues** sections for GitHub, GitLab and Bitbucket:
  list them and check a pull request's branch out. (#56)
- **New Pull Request** from the current branch. (#57)

### History and branches

- **Blame** shows who last changed each line of a file. (#53)
- **Worktrees.** Check branches out side by side in their own folders. (#54)
- **Edit Commits.** Reorder, reword, squash and drop commits with an
  interactive rebase you drive from a list. (#55)

## 0.3.0 (2026-11-16)

### Design

- **A new look.** A real title bar with a branch switcher, toasts for
  finished operations, a reworked Changes list and commit box, a diff pane
  with hunk buttons and image previews, History with avatars and a commit
  card, and redesigned Activity, Welcome and sheets. (#46, #47, #48, #49,
  #50, #51)

## 0.2.0 (2026-11-16)

The first release of Bonsai rebuilt in Rust and GPUI. (#14, #45)

- Open, create and clone repositories, in tabs.
- Stage, unstage and discard files or single lines, and commit with amend,
  signing and recent messages.
- A diff pane, and History with the commit graph, fast on large
  repositories.
- Branches, remote branches and tags; fetch, pull and push; merge, rebase,
  cherry-pick, revert, reset and conflict handling; stashes.
- Purge a file, such as `.env`, from all of history, with a backup and a
  force push assistant.
- Sign in to GitHub, GitLab and Bitbucket, browse and clone your remote
  repositories, and publish a local repository.
- An Activity log of every Git command, credentials from the Keychain,
  Settings and a command palette.
