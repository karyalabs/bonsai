# Performance

## Budgets

Arya set these budgets on 2026-11-16 for large repositories:

| What | Budget |
|---|---|
| Scrolling and every main-thread update | 120 fps: 8 ms a frame |
| Opening a repository, to the Changes view | 250 ms |
| Showing History, to the first page | 250 ms |
| Refreshing a work tree with 10,000 changes | 150 ms |
| Memory with 100,000 commits loaded | 300 MB |

## Measuring

`crates/bonsai/tests/perf.rs` generates a repository and times Bonsai against
it. The repository has:

- 100,000 commits, with a merge from a side branch every 25 commits;
- 200 branches and 200 tags spread through the history;
- 10,000 tracked files and a commit-graph file;
- 10,000 changes in the work tree: 5,000 edited files, 5,000 new files, and
  a 50,000-line file with every line changed.

```sh
make perf
# or keep the generated repository between runs:
BONSAI_PERF_REPO=/tmp/bonsai-perf make perf
```

`make perf` runs the tests one at a time, so neither's timings include
the other's work.

The test drives the real views (`RepositoryModel`, `ChangesView`,
`HistoryView`) in GPUI's test context, then times the Git work on its own. It
prints each timing, whether it is within its budget, and the process's
resident memory. The test context runs background work on the same thread,
so a page's main-thread share is the page's total less the time Git takes to
read the same page (about 10 to 18 ms of the 17 ms here, which leaves the
main thread's part within a frame).

Frame times while scrolling need a real window. The views draw only the rows
on screen (gpuicn's Virtual List, Tree and Commit graph), so a frame's cost
doesn't grow with the repository. Check them on a Mac with Instruments'
Animation Hitches template, or with `MTL_HUD_ENABLED=1`, scrolling History and
a 10,000-change Changes tree.

## Results

Run on 2026-11-16 on a 4-core Linux x86-64 cloud machine, release build, Git
2.43:

| What | Before | After | Budget |
|---|---|---|---|
| Open, to the Changes view | 184 ms | 42 ms | 250 ms |
| Show History, first page | 182 ms | 132 ms | 250 ms |
| Refresh with 10,000 changes | 62 ms | 33 ms | 150 ms |
| Slowest History page, Git's read and showing it | 234 ms | 17 ms | 8 ms for the part after Git's read |
| Page through all 104,000 commits | 35.9 s | 0.96 s | none |
| Reload after refs move, with all history loaded | 1.6 s, blocking | 0.6 s, a page at a time | none |
| Memory with all history loaded | 339 MB (see below) | 106 MB | 300 MB |

The first run measured memory after reading the whole history in one go as
well, so its 339 MB overstates the old views; the new figure is for the views
alone, measured first.

Git's own share, for reference: status of the 10,000 changes takes 40 ms, a
diff of the 50,000-line file 48 ms, and a message search across all history
0.6 s, which runs in the background.

## What changed

- **History streams from one `git log`.** `Repository::log_reader` keeps the
  process open and reads a page at a time. Each page used to be a new
  `git log --skip=N`, which walks the N skipped commits again, so the 200th
  page cost as much as reading 100,000 commits.
- **Pages are appended.** History adds each page with gpuicn 0.12.1's
  `CommitGraphState::append_rows` instead of replacing every row, and it no
  longer keeps its own copy of the rows.
- **A reload reads one page, then pages on to the selected commit.** When
  refs move (a fetch, a commit), History used to read the whole loaded
  history in one `git log`, and laid it all out on the main thread.
- **Long lists append without stalling.** gpuicn 0.13.3's Virtual List and
  Commit graph store rows in chunks of 4,096. A few appends used to copy every
  loaded row (a growing `Vec`) or rehash every ID, and on an idle machine the
  slowest page's main-thread work reached 8.8 ms against its 8 ms budget. It
  is now 3.5 to 5.2 ms, the slowest `append_rows` went from 15.9 ms to 2.6 ms,
  and the 100,000-commit run reports no misses.
- **The Changes tree opens its folders at once.** gpuicn 0.12.1's
  `TreeState::expand_folders` rebuilds the visible rows once, not once per
  folder.

## December 2026

Run on 2026-12-08 on the same kind of machine, after the features added
since November. Every budget still holds. Two new measurements found misses:

| What | Before | After | Budget |
|---|---|---|---|
| Read a selection of all 10,000 changes (⌘A, then a render or the context menu) | 953 ms | 17 ms (0.5 ms of it in gpuicn 0.13.26) | 8 ms |
| Find the unpushed commits (↑ marks) with all history loaded | O(all loaded commits) on every page | 6 µs | 8 ms |

- **Selections are sets.** The Changes list checked each row against every
  selected id, and built the commit's target lists with `Vec::contains`:
  10,000 × 10,000 comparisons for a full selection.
- **Rows are shared, not copied.** Each frame of the Changes list copied all
  10,000 rows into its row builder, and the tree built a map of copies.
- **Unpushed commits stop early.** History worked out the ↑ marks by walking
  the upstream's whole loaded history for every page it appended. It now
  paints commits in the order Git lists them and stops once nothing left can
  be unpushed, usually within a few rows.

## January 2027

Run on 2027-01-01 on a 4-core Linux cloud machine whose `git` is a shell
wrapper that adds about 3 ms to each command and 35 ms to some, so compare
the two columns rather than read either as what a Mac takes.

| What | Before | After |
|---|---|---|
| Wait for a Git command that is over at once (`rev-parse HEAD`) | 5.3 ms | 3.7 ms, 3 ms of it the wrapper |
| Snapshot of a repository with 300 branches, each thousands of commits behind its upstream | 427 ms | 47 ms; 245 ms the first time |
| Refresh with 10,000 changes (budget 150 ms) | 80 to 82 ms | 92 to 94 ms (see "Edits are noticed") |
| Stage one file, until it shows (60 times; p50, p95) | 167 to 168 ms, 172 to 174 ms | 151 to 153 ms, 160 to 161 ms |
| Check for secrets, large files and conflict markers before a commit: one file (p50, p95) | 99 to 101 ms, 102 to 103 ms | 39 to 40 ms, 41 to 43 ms |
| The same with 2,000 files staged | 297 to 301 ms, 301 to 305 ms | 177 to 178 ms, 181 to 183 ms |

Run on 2027-01-01 on the Mac that runs the checks (10 cores, macOS's Git
2.54), busy with other work at a load of 22 to 34. A repository with 500
files, the two ways of starting Git in turn, 40 times each, in two runs; p50,
then p95.

| What | `/usr/bin/git` | Xcode's Git |
|---|---|---|
| Start Git (`--version`) | 15 to 16 ms, 18 ms | 8 ms, 10 ms |
| Refresh | 15 to 20 ms, 39 to 42 ms | 8 to 9 ms, 20 to 24 ms |
| Stage one file, until it shows | 49 to 65 ms, 138 to 194 ms | 24 to 37 ms, 68 to 83 ms |
| Commit, until it shows | 50 to 83 ms, 152 to 195 ms | 28 to 37 ms, 68 to 94 ms |
| One file's diff | 10 to 13 ms, 39 ms | 4 to 6 ms, 16 to 22 ms |
| Open a repository, until its first snapshot | 37 to 54 ms, 111 to 140 ms | 16 to 24 ms, 49 to 51 ms |

- **Bonsai starts the Git behind `/usr/bin/git` itself.** That one is a
  launcher: it looks up Xcode's or the command line tools' Git each time and
  starts it. Bonsai asks `xcrun --find git` once per window, which takes
  8 to 9 ms, and goes back to the launcher when that Git is gone. A path set
  in Settings, or another Git first on `PATH`, is used as it is.
- **Waiting for Git follows how long it has run.** Bonsai looked every
  5 ms whether a command had ended, so one that took 1 ms took 5. It now
  waits a tenth of the time the command has run, between 0.1 and 5 ms.
- **Ahead and behind are counted once.** Git walks history to count them,
  for every branch, on every refresh. The counts follow from the two
  commits (and from where a shallow clone stops, grafts and `git replace`),
  so `Repository` keeps them and has Git count only the branches that moved,
  several at a time. The current branch isn't counted a second time by
  `git status`.
- **Undo reads the refs at once.** Five commands ran one after another,
  before and again after every operation.
- **The check before a commit runs its three diffs at once.** The commit
  waits for it, and the diffs only read.
- **After an operation, the refs and the snapshot are read at once.** They
  were read one after the other, though both only read.
- **One refresh at a time.** Each file event started a new read and dropped
  the one going, which still ran to its end: in a repository whose status
  takes longer than the 200 ms between events, a build kept every snapshot
  from showing and left several `git status` running. A refresh asked for
  during another now waits for it, and one more follows.
- **Edits are noticed.** Editing a file that already has changes leaves
  status as it was, so the diff on screen stayed old. A snapshot now notes
  each changed file's size and time, which costs about 10 ms for 10,000
  changes, off the main thread. A diff that reads the same is left alone.

## Hosted requests

Measured on 2026-12-09 by `workspace::tests::hosted::open_requests`, which
counts what a fake host is sent when a pull request opens beside another
in the same list (the repository's menus are already read), with a
`CODEOWNERS` file, so the changed files are read for the reviewer menu:

| What | Before | After |
|---|---|---|
| Open a GitHub pull request | 11 | 8 |
| Open a GitLab merge request | 11 | 9, 1 of them a 304 |
| Reload it, nothing changed (GitHub) | 9 full answers | 6 answers of 304 Not Modified |
| Reload it, nothing changed (GitLab) | 8 full answers | 7 answers of 304 |

A second pass the same day, counted by the same test (which now also
counts what showing Pull Requests itself asks for, the repository already
open):

| What | Before | After |
|---|---|---|
| Show Pull Requests, GitHub (the list and its first pull request) | 13, 1 of them a 304 | 8 |
| Show Pull Requests, GitLab | 12, 1 of them a 304 | 8 |
| Open a GitHub pull request | 8 | 7 |
| Open a GitLab merge request | 9, 1 of them a 304 | 8, 1 of them a 304 |
| Reload it, nothing changed (GitHub) | 6 answers of 304 | 5 |
| Reload it, nothing changed (GitLab) | 7 answers of 304 | 6 |

A third pass, the same test counting what showing Issues asks for (the
list and its first issue, the repository already open):

| What | Before | After |
|---|---|---|
| Show Issues, GitHub | 3, 1 of them a 304 | 2 |
| Show Issues, GitLab | 5, 1 of them a 304 | 4 |

A fourth pass, by `workspace::tests::hosted::open_screens`, which counts
what showing CI Runs, Releases and the Inbox asks for (GitHub, the
repository already open):

| What | Before | After |
|---|---|---|
| Show the Inbox | 1, the list the repository's opening just read, whole | 0 |
| Show the Inbox again within a minute | 1, whole | 0 |
| Show CI Runs (the runs, the workflows, and a failed run's jobs, artifacts, annotations and log) | 6 | the same |
| A poll while a run is going | 2 to 4 answers of 304 | the same |
| Show Releases | 1 | the same |
| Show Releases again | 1 answer of 304 | the same |

CI Runs and Releases already read each thing once: a run's jobs are
asked for twice (for the list and for its annotations), at once, so
they go out once.

- **GETs are conditional.** `ConditionalClient` (bonsai-providers) keeps
  each answer that carries an `ETag` or `Last-Modified` and asks again
  with `If-None-Match`, or `If-Modified-Since` where there is no `ETag`
  and the answer came a second or more after that date; a 304 gets the
  kept body.
  Every GET still goes to the host, so nothing is staler than before.
  GitHub doesn't count an authorized 304 against the rate limit; GitLab
  sends weak ETags and answers 304 to them, as do the others where they
  send validators. The answers are kept in memory, up to 32 MB in all,
  least recently used out first, keyed by the URL and every header sent
  (so by account). The images comments show are kept apart, up to 16 MB
  of them: they were in the same 32 MB, where five screenshots of 7 MB
  pushed out every list and conversation kept, each then read whole
  again. Now an image only ever makes way for another image. Requests with a body, or their own conditions or
  `Cache-Control` (GitHub's notifications, whose "not modified" misses a
  read on its website), go as they are. Identical GETs in flight at once
  go out once: GitLab's merge request, read for its merge and its branch
  setting. A GET sent after a write never shares one sent before it.
- **The Files tab's extras wait for the tab.** Line comments, viewed files
  and your last review (GitHub's reviews a second time) are read when Files
  shows; `CODEOWNERS` only needs the file list.
- **`CODEOWNERS` is read once a repository**, and again on Reload, not for
  every pull request.
- **A load's requests go at once**: GitHub's check runs and statuses, and
  who's asked and who reviewed; GitLab's merge request and approvals, and
  its three event lists.
- **The list is read once.** The branch badges read the open pull
  requests when the repository opens; Pull Requests then asked for the same
  page again. Its first list is now that page when the badges read it
  under a minute ago (the age at which coming back to the window reads
  the list again, counted from the badges' read) and no newer read of
  theirs has started. Reload, another filter and every later read ask the
  host. Issues does the same with the open issues the commit composer
  reads for Close an Issue when the repository opens (and after each
  commit): the same request, so the same page.
- **Menus read what they offer as they open.** Who can review or be
  assigned, the teams and the milestones were read with the first pull
  request or issue shown; each is now read when its menu first opens (the
  people also when `@` is typed in a comment), and kept for the
  repository. A read that failed is tried again the next time the menu
  opens. Where the host gives names with the people (not GitHub), they
  are still read with an item whose assignees have no name yet, so its
  assignees read as before.
- **The Inbox shows what was just read.** The repository's
  notifications are read as it opens, for the sidebar's count, and
  showing the Inbox read them again, whole (GitHub's notifications
  aren't asked about conditionally), dropping a read still on its way
  to start another. It now reads when the last read is a minute old
  (the age at which Pull Requests reads its list again) or failed, and
  leaves a read that's going alone. Reload reads whenever it's asked.
- **Who is asked to review is read in pages.** GitHub's
  `requested_reviewers` was read as one page, GitHub's 30 by default,
  so those asked past it didn't show as asked. It is read 100 at a time
  now, following `Link` as the reviews are.
- **The files for `CODEOWNERS` wait for the reviewer menu.** They put code
  owners first in that menu and nowhere else, so they are read when it
  opens on a pull request (or when Files shows), not with each pull
  request.

## Hosted screens

Measured on 2026-12-09 by `screens::large_hosted_screens` in
`crates/bonsai/tests/perf.rs`, which `make perf` runs after the repository
test. A fake GitHub answers at once, so the times are Bonsai's own work.
The window is 1400 × 900 and shows the list beside the selected pull
request, as the workspace does. A frame is a whole draw of that window
after the wheel moves 90 px; 40 are timed and the median is held to the
budget.

| What | Before | After | Budget |
|---|---|---|---|
| Open a pull request of 500 comments and 100 events | 1.3 s | 80 to 88 ms | 250 ms |
| Scroll that conversation, a frame | 196 ms | 2.2 ms | 8 ms |
| Open Files with 20,000 lines of diff (50 files of 400 lines) | 4.5 s | 34 ms | 250 ms |
| Scroll those files, a frame | 703 ms | 1.8 to 2.6 ms | 8 ms |
| Open Files with one file of 20,000 lines and 200 line comments | not shown past 400 lines | 20 ms | 250 ms |
| Scroll that file, at its top and 12,000 lines down, a frame | the same | 1.4 to 1.7 ms | 8 ms |
| Scroll a list of 1,200 pull requests (12 pages), a frame | 60 ms | 1.6 to 2.1 ms | 8 ms |
| Slowest page of that list, read and drawn | 178 ms | 5 to 8 ms | none |
| Parse a job log of 100,000 lines (off the main thread) | 55 ms | the same | 250 ms |
| Show that log | 6 ms | the same | 250 ms |
| Scroll that log, a frame | 0.8 ms | the same | 8 ms |
| Unfold every group of that log | 1.9 ms | the same | 8 ms |

Opening includes the four draws the test makes while the answers arrive.
The test window measures text with GPUI's test text system, which doesn't
shape glyphs, so a real frame costs more than these; what the figures
guard is that a frame's work follows the rows on screen, not the size of
the pull request. Check real frames on a Mac as for History, above.

- **The detail pane is one list of rows.** It was one scrolling box that
  built and laid out everything in it on every frame: each comment's
  Markdown, and a row for each of a diff's lines. It is now a GPUI `list`
  (`HostedView::render_detail`): the top (title, description, actions, the
  section switch), then a row for each comment and event and the reply
  box, or the review bar and the files. GPUI builds and measures only the
  rows on screen and 300 px either side, so a comment's Markdown is parsed
  when it scrolls into view.
- **A file's diff is a row for every 40 lines.** A file shows every line
  it has, so a file a row would build all of them each frame; in parts it
  builds about 80. The parts join into one bordered box. What a file's
  lines are is worked out once when the files arrive
  (`lines::FileFacts`): each line's numbers, where each line starts in
  the patch, and which row each new and old line is on. A part slices
  its 40 lines from those starts instead of walking the patch from the
  top, and a comment finds its row by looking its line up, so every part
  agrees and a comment is placed once.
- **The list of pull requests or issues is a list too**, with Load More
  as its last row. A page appended keeps the scroll position and the
  heights already measured.
- **Rows stay in step by comparing.** `hosted::rows::Rows` keeps what the
  list last showed. Another pull request or section starts from the top.
  The same one stays where it's scrolled to, whatever a read brought:
  each row says which thing it is (a comment by the host's id, a file by
  its path, a pull request by its number), so rows that came or went
  above are counted out and the row at the top of the pane stays there.
  At its very top, the list shows what comes first instead.
- **A row that changed off screen is measured again.** GPUI measures the
  rows on screen every frame but trusts the heights of those it measured
  before. Each row carries a stamp of what its height follows from (a
  comment's length and reactions, a file's diff and its line comments);
  when the stamp differs, the row is measured again in place. The few
  rows that follow from too much to stamp (the top, the reply box, the
  review bar) are measured again whenever they're within 300 px of the
  screen. A comment's stamp is its length, not its text: reading every
  body on every frame would cost more than the rare edit that keeps the
  length and changes the wrapping, which is put right once it's on
  screen.
- **A row with the keyboard is kept built.** Each row tells the list
  which input it holds (the reply box, a comment's editor, the box under
  a diff line, the title and description being edited), and GPUI builds
  the row whose input has the keyboard even when it's out of view, so
  what's typed reaches it.
- **A comment's Markdown is parsed again when it scrolls back.** GPUI
  Kit's text view keeps its parsed text and selection in state keyed to
  the element, which the window drops once a frame doesn't draw it.
  Keeping it would mean holding a text state for every comment and
  building the view from that state, which gpuicn's `markdown` doesn't
  take: its typography would have to be copied here, and a long
  conversation would hold every parsed body. Parsing is inside the frame
  figures above, so it was left. What it costs the reader: a selection in
  a comment is lost once the comment is 300 px off screen.
- **A conversation's order reads each time once.** Sorting comments and
  events parsed two timestamps for every comparison; it now parses each
  once (`sort_by_cached_key`).
- **The job log needed nothing.** `LogViewer` already draws its lines with
  `uniform_list` and searches off the main thread; the measurements are
  there to keep it so.

### CI Runs, Releases and the Inbox

Measured on 2026-12-09 by `screens::large_other_screens`, the same way:
a fake GitHub, a 1400 × 900 window with the list beside what's selected,
and the median of 40 frames.

| What | Before | After | Budget |
|---|---|---|---|
| Open a failed run of 100 jobs, 1,000 annotations and 300 artifacts | 343 ms | 17 to 40 ms | 250 ms |
| Scroll that run, a frame | 36.7 ms | 1.1 ms | 8 ms |
| Scroll the list of 30 runs beside it, a frame | 35.2 ms | 1.0 ms | 8 ms |
| Open a release of 300 files and 600 lines of notes | 130 ms | 7 to 9 ms | 250 ms |
| Scroll that release's files, a frame | 14.4 ms | 0.8 to 0.9 ms | 8 ms |
| Scroll the list of 30 releases beside them, a frame | 14.1 ms | 0.8 ms | 8 ms |
| Scroll its 600 lines of notes, a frame | 14.4 ms | 7.9 to 8.8 ms | none (see the limits) |
| Open an inbox of 50 notifications | 9.5 ms | the same | 250 ms |
| Scroll that inbox, a frame | 1.1 ms | the same | 8 ms |

- **A run's and a release's detail panes are lists of rows**, as the
  pull request's is, kept in step by the same `hosted::rows::Rows`. Each
  was one scrolling box that built everything in it on every frame, so
  a frame of the whole window cost that even when only the list beside
  it moved. A run is its top (title, facts, approvals, actions), then a
  row for each job, each annotation under its job, and each artifact; a
  release is its top, a row for each file, and its notes. A job's
  annotations were found by comparing every annotation with every job
  on each frame, and the annotations were copied each frame; they are
  now grouped once a frame and read in place.
- **The lists needed nothing.** Hosts give 30 runs, 30 releases and 50
  notifications at most, and none of these lists pages, so each builds
  at most that many rows: about 1 ms a frame.

What this changes for the reader: another run or release starts at the
top (the old box kept the last one's scroll offset).

What this changes for the reader: opening another pull request or
section starts at the top (the old box kept the last one's scroll
offset), and a pull request selected from elsewhere (a `#12` in a
comment, the inbox) has its row in the list scrolled into view.

## Watching what runs

Measured on 2026-12-09 by `workspace::tests::hosted::polls`, which counts
what a fake GitHub is sent while a run is going (CI Runs) or a pull
request's check is running (Pull Requests), over time the test moves by
hand. Both are read again every 20 seconds.

| What | Before | After |
|---|---|---|
| A pull request's checks, five minutes on another screen | 45 requests | 0, and read as it shows again |
| The same, five minutes behind another repository's tab | 45 | 0 |
| The CI runs, five minutes behind another repository's tab, or Welcome | 30 | 0 |
| The CI runs, an hour behind other windows | 180 reads (378 requests) | 89 reads, none after half an hour; read at once on coming back |
| The CI runs, half an hour offline | a failure page after the first read, and none after | 9 reads, the runs kept |
| One failed read of the runs | "Bonsai could not read CI runs" in place of the list and the run; never read again | the runs stay, with why they weren't updated; read again after 40 s |
| One failed read of a pull request's checks | never read again: "1 check running" for good | read again after 40 s |
| A host that says `Retry-After: 600` | 28 reads in those ten minutes (CI Runs stopped at the first) | 0, then one |

- **Only what shows is watched.** The workspace tells each tab's Pull
  Requests, Issues and CI Runs which of them shows
  (`Workspace::sync_hosted_shown`): the active tab's, for the section
  chosen, and none behind Welcome. A pull request's checks were read on
  as long as it stayed selected, whatever was on screen, and a tab's
  runs as long as CI Runs was that tab's section. Each request is a
  `curl` process.
- **A failed read isn't the end of the watch.** `hosted::watch::Watch`
  says when the next read is: twice as long after each failure, up to
  five minutes, and not before the time a host that limits requests
  gave (up to an hour). A sign-in that expired, or anything else the
  host refuses, isn't asked about again until the screen is shown again
  or reloaded.
- **Behind other windows, half an hour.** A run can be watched beside an
  editor, so reads go on there, as the Inbox's do; after 30 minutes they
  stop, and the first thing back in front is a read.
- **Every host's `Retry-After` is read**, as seconds or a date
  (`http::retry_at`). Only GitHub's secondary limit and GitLab's
  `RateLimit-Reset` were. A GitHub 429 with requests left took the
  hour's `X-RateLimit-Reset` for its time; its `Retry-After` comes
  first now. The Inbox's reads wait for that time too, where they tried
  again after 2, 4, 8 and then every 15 minutes.

What this changes for the reader: CI Runs keeps its runs under a line
saying they weren't updated, and why, when a read fails; a rate limit's
message says how long ("Try again in 10 minutes."); Pull Requests and
Issues say when the sign-in has expired, with Sign In Again, where the
list used to stay as it was, and read the list again once the accounts
are closed; and CI Runs and Releases show on a repository's tab that
hadn't shown them yet (they were blank until another section was
chosen and chosen back).

### One gate, and the rest of the watching

Measured on 2026-12-10, the same way: `workspace::tests::hosted::polls`
counts what a fake GitHub is sent, and `rate_gate`'s own tests what a
fake host is.

| What | Before | After |
|---|---|---|
| CI Runs told `Retry-After: 600`; Pull Requests shown a minute later | 8 requests the host had said not to send | 0, each part saying what CI Runs said |
| The same, then Reload | 5 requests | 0, answered at once with the same words |
| The same, the next nine minutes | 79 requests (the checks, every 20 s) | 0; the list is read by itself as the wait ends |
| GitHub's search quota spent | the next search sent; nothing else knew | searches held until its reset; the list and checks read as ever |
| A commit's running checks in History, five minutes behind Releases, Welcome or another tab | 15 reads (30 requests) | 0, and read as it shows again |
| The same, an hour behind other windows | 180 reads | 89, none after half an hour; read at once on coming back |
| One failed read of a commit's checks | the checks gone from the commit; never read again | kept, with why they weren't updated; read again after 40 s |
| A pull request's running check, an hour: GraphQL queries about its merge | 180, one with every read | 12, and one with the read that shows a check changed |
| Pull Requests or Issues read again quietly, and the read fails | the rows left as they were, unsaid; read again when the window is next come back to | "Not updated." and why; read again after 40 s |
| A first read of Pull Requests, Issues, CI Runs or Releases that fails | the failure page until Reload, or the section chosen again | read again after 40 s, 80 s, 160 s, then every 5 min |
| A run starts, or a release is published, while Bonsai is behind another app | 0 reads on coming back: not shown until the section was chosen again | read on coming back, once the last read is a minute old |
| Releases read again, and the read fails | a failure page in place of the releases | the releases stay, with why they weren't updated |

- **One gate for every screen.** `bonsai_providers::RateGate` sits in
  front of the shared client (`http::default_client`). It remembers the
  wait a 429, or GitHub's 403, gave, and until it's over answers every
  request to that host and account itself, with a 429 whose
  `Retry-After` is what's left: the providers read it as the host's
  answer, so each screen says the same thing and `Watch` waits it out.
  It is per account (the host and the `Authorization` sent), since hosts
  count by account; and on GitHub per resource (`X-RateLimit-Resource`),
  so a search limit, 30 a minute, doesn't hold the pull requests back.
- **A click isn't sent either.** The host would refuse it; answering
  here is immediate rather than a round trip; and GitHub counts requests
  made while limited against the account. The wait is the host's own,
  never more than an hour, and nothing is held without one: a limit
  that gives no time is asked again as before.
- **The gate is outside the conditional cache**, so what it holds back
  doesn't drop the answers kept there: after the wait they are asked
  about conditionally again, and an unchanged one is a 304.
- **History's commit checks go by `Watch`.** A wait that ends marks them
  due, and they are read as the pane next draws, which it doesn't
  behind another screen, tab or Welcome.
- **The merge is asked about when the checks change.** On GitHub it is a
  GraphQL query, never answered 304 and a point of the hour's 5,000
  each; with every read of the checks it was 180 an hour. Now with a
  read that shows them changed, or once it's five minutes since the
  last, as a review or a moved base can change it too.
- **A list that couldn't be read is read again**, by the same `Watch`:
  the pull requests, the issues, the CI runs and the releases, whether
  there was nothing to show or rows that stay under "Not updated.".
  What reading again can't mend (a sign-in that expired, a repository
  that's gone) isn't asked about again until the screen is shown again.

## Known limits

- A release's notes are one row, as a comment is, built whole while any
  of it is on screen: 600 lines of them cost 7.9 to 8.8 ms a frame
  in the test window, over the 8 ms a frame is held to. Splitting
  Markdown into rows would have to keep lists, link definitions and
  HTML blocks whole, which the text view doesn't offer.

- The first History page waits on `git log --topo-order` over every branch
  and tag: 130 ms here. With a ref on an old commit, Git has to walk down to
  that commit's generation before it can order anything. A commit-graph file
  (`git commit-graph write --reachable`, which `git gc` and `git maintenance`
  write) keeps this fast. Without one it is several times slower.
- A message or author search reads the whole history in Git (0.6 s here). It
  runs in the background, and the list updates when it finishes.

### After something is done here

Counted on 2026-12-10 by `workspace::tests::hosted::flows`, which drives
the flows against a fake GitHub: what a key or an action sends, and what
shows once the host has answered.

| What | Before | After |
|---|---|---|
| ⌘Enter in a comment box | the app's Commit: Changes shown, the comment unsent | the comment, line comment, reply or edit is sent |
| Approve, close, reopen, merge, draft or ready, labels, assignees, milestone, base | the change, and nothing read: no "closed" or "merged" on the timeline, no approval in the reviewers' row, until Reload | the events read again (1 request), and after a change of state or a review the reviews (2) and the merge's ask |
| Close, reopen, or draft or ready a pull request | the branch's badge as it was until the next fetch | the open pull requests read again (1) |
| Open a pull request or an issue | the list's filter switched to All | listed first at once under the filter chosen; the badge read again |
| A comment, review or resolve that fails, the pane scrolled away from its top | why was said under the merge box, out of view | said over the rows, wherever they're scrolled to |
| Re-run a finished run, the host still listing it as failed | 1 read; "failed" for good | read 4, 12 and 28 s on while none is going, then every 20 s as ever |
| Re-run a pull request's failed checks, the host slow to queue them | 1 read, 3 s on; "failing" for good | read 9, 21 and 45 s on too while none runs |

- **What was done is read, not assumed.** `HostedView::changed_here`
  reads an item's events again after each thing done to it from here,
  keeping the ones shown until the answer is in, and a pull request's
  reviews after its state changes or a review is sent. Each is a
  conditional GET: unchanged, it's a 304.
- **A host queues after it accepts.** A run started again is still
  listed as it ended for a moment. The runs were read once as the host
  accepted, and are read on only while one is going, so the run stayed
  "failed" under "Started again". `RunsView::read_until_queued` reads
  them a few more times (4, 12 and 28 seconds on), then leaves the host
  alone; a pull request's checks do the same after Re-run Failed Jobs.

### Every host, and forks and merge queues

Run on 2026-12-10. `workspace::tests::hosted::parity` drives the same
flows (open a pull request and read its conversation, comment, approve,
approve with a message, merge, a merge the host refuses, checks, the CI
runs and a run's jobs) through the app against a fake of each host:
GitHub, GitLab, Bitbucket, Gitea and Azure DevOps. The fakes are in
`workspace::tests::hosted::hosts`: one `World` per host that answers
reads from its state and changes it on writes, so what the app shows
after a write is what the host would say, not what the app assumed.
`workspace::tests::hosted::forks_and_queues` does the same for a fork's
pull request and a merge queue on GitHub.

| What | Host | Before | After |
|---|---|---|---|
| Approve, not asked to review | GitLab, Bitbucket | the approval sent, the reviewers' row empty | the approver listed as approved |
| Approve with a message | GitHub, Gitea | the message sent and the box cleared, the message nowhere in the conversation | the message in the conversation, by when it was sent |
| A merge the host refuses | GitHub, GitLab | "answered with HTTP 405" | the host's reason, or for GitLab's bare 405 what to look at |
| A run's jobs | GitLab | last stage first | in the order they run |
| Check Out a fork's pull request, then Push | every host with forks | `pr-<number>` with no upstream: Push published it as a new branch of the repository, and the pull request never saw the fix | a branch that follows the fork's: Pull brings what the author pushes, Push goes to the pull request. `pr-<number>` from the host's ref when the fork can't be fetched |
| A fork's pull request | every host that says | whether maintainers can push was said only once it conflicted | said under its branches |
| In a merge queue | GitHub | the button disabled, no way out; queued before it had a place, "Add to Merge Queue" again | "In the merge queue, #n in line" and Remove from Queue |
| A queue change the host refuses | GitHub | its reason, with the button still as it was before | its reason, and the queue read again |
| A pull request whose fork is gone | GitHub, GitLab, Bitbucket, Gitea | taken for the repository's own branch of that name: Check Out switched to that branch, and Delete Branch was offered for it after the merge | still a fork's: `pr-<number>` from the host's ref where there is one, and no branch to delete |
| A fork's pull request | Azure DevOps | the same, for every fork | a fork's, with no Check Out (Azure publishes no ref for it) |

What it costs: a GitHub or Gitea pull request's conversation now reads
its reviews too (GitHub's is the reviewers' row's own request, so the
two are one request, and a 304 on a reload); GitLab's reviewers' row
reads the approvals beside the reviewers (1 more request).
